import { useEffect, useState, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { TelegramFile, StreamingQuality, TranscodePrepareResult, TranscodeJobPhase, TranscodeCapabilities, HLS_QUALITIES } from '../../../../types';
import { buildAuthenticatedHlsUrl } from '../../../../services/hlsPlayback';
import type { DesktopPlayback } from '../../../../hooks/useDesktopPlayback';
import type { AdaptivePlaybackResources } from './resources';
import type { ProgressiveRemux } from './progressive';
import { useHlsAttachment } from './hlsAttachment';

export function useHlsPlayback(resources: AdaptivePlaybackResources, options: { file: TelegramFile; activeFolderId: number | null; streamUrl: string; playback: DesktopPlayback | undefined; mseVideoRef: React.RefObject<HTMLVideoElement | null>; abortMse: () => void; setQuality: (quality: StreamingQuality) => void; progressive: ProgressiveRemux; setSourceResolution: React.Dispatch<React.SetStateAction<{ w: number; h: number } | null>>; log: (message: string, ...args: unknown[]) => void }) {
    const { playbackConfirmedRef, transcodeCapsRef, hlsRef, hlsVideoRef, pollTimerRef, savedTimeRef, hlsQualityRef, currentJobIdRef } = resources;
    const { file, activeFolderId, streamUrl, playback, mseVideoRef, abortMse, setQuality, progressive, setSourceResolution, log } = options;
    const { setRestartNonce, setPlaybackConfirmed, setOriginalPlaybackError } = progressive;
    const identity = JSON.stringify([file.id, activeFolderId, streamUrl]);
    const scopeRef = useRef({ identity, generation: 0, mounted: false });
    if (scopeRef.current.identity !== identity) scopeRef.current = { identity, generation: scopeRef.current.generation + 1, mounted: false };
    const cancelJob = useCallback((jobId: string | null) => jobId
        ? invoke<void>('cmd_cancel_transcode', { jobId }).catch(() => {}) : Promise.resolve(), []);
    const invalidateOperation = useCallback(() => {
        scopeRef.current.generation++;
        const jobId = currentJobIdRef.current;
        currentJobIdRef.current = null;
        if (pollTimerRef.current) { clearInterval(pollTimerRef.current); pollTimerRef.current = null; }
        return jobId;
    }, []);
    // ── HLS transcode state ──────────────────────────────────────────
    // playbackMode is the single source of truth: 'original' or 'hls'
    const [playbackMode, setPlaybackMode] = useState<'original' | 'hls'>('original');
    const [hlsQuality, setHlsQuality] = useState<StreamingQuality | null>(null);
    const [hlsPhase, setHlsPhase] = useState<TranscodeJobPhase>('idle');
    const [hlsProgress, setHlsProgress] = useState(0);
    const [hlsError, setHlsError] = useState<string | null>(null);
    const [hlsPlaylistUrl, setHlsPlaylistUrl] = useState<string | null>(null);
    const [transcodeCapabilities, setTranscodeCapabilities] = useState<TranscodeCapabilities | null>(null);
    const [hlsVariantStates, setHlsVariantStates] = useState<Record<string, TranscodeJobPhase>>({});
    // HLS video ready flag for retry-safe attach
    const [hlsVideoReady, setHlsVideoReady] = useState(false);
    // Callback ref: fires when HLS video element mounts
    const hlsVideoCallbackRef = useCallback((el: HTMLVideoElement | null) => {
        (hlsVideoRef as React.MutableRefObject<HTMLVideoElement | null>).current = el;
        setHlsVideoReady(!!el);
        playback?.attachMedia(el);
    }, [playback?.attachMedia]);
    // ── Fetch transcode capabilities ──────────────────────────────────
    useEffect(() => {
        let disposed = false;
        invoke<TranscodeCapabilities>('cmd_get_transcode_capabilities')
            .then(caps => {
                if (disposed) return;
                log('transcodeCapabilities', caps);
                setTranscodeCapabilities(caps);
                transcodeCapsRef.current = caps;
            })
            .catch(() => {
                if (disposed) return;
                const fallback = { available: false, variants: [], mode: 'original' as const };
                setTranscodeCapabilities(fallback);
                transcodeCapsRef.current = fallback;
            });
        return () => { disposed = true; };
    }, []);

    // ── Poll transcode status ────────────────────────────────────────
    const pollTranscodeStatus = useCallback((jobId: string, quality: StreamingQuality, generation = scopeRef.current.generation) => {
        if (pollTimerRef.current) clearInterval(pollTimerRef.current);
        const scope = scopeRef.current;
        const isCurrent = () => scope === scopeRef.current && scope.mounted && scope.generation === generation
            && currentJobIdRef.current === jobId && hlsQualityRef.current === quality;
        const stop = () => { clearInterval(timer); if (pollTimerRef.current === timer) pollTimerRef.current = null; };
        let checking = false;
        const timer = setInterval(async () => {
            if (!isCurrent()) { stop(); return; }
            if (checking) return;
            checking = true;
            try {
                const status = await invoke<{
                    job_id: string;
                    status: string;
                    progress: number;
                    error: string | null;
                    playlist_url: string | null;
                }>('cmd_get_transcode_status', { jobId });
                if (!isCurrent() || status.job_id !== jobId) return;
                log('cmd_get_transcode_status result', { jobId, status: status.status, progress: status.progress });

                const q = quality;
                switch (status.status) {
                    case 'caching':
                        setHlsPhase('caching');
                        setHlsProgress(status.progress);
                        break;
                    case 'transcoding':
                        setHlsPhase('transcoding');
                        setHlsProgress(status.progress);
                        break;
                    case 'ready':
                        stop();
                        setHlsPhase('ready');
                        setHlsProgress(1);
                        if (status.playlist_url) {
                            const fullUrl = buildAuthenticatedHlsUrl(streamUrl, status.playlist_url);
                            setHlsPlaylistUrl(fullUrl);
                        } else {
                            setHlsPhase('failed');
                            setHlsError('The transcode completed without a playable HLS playlist');
                            setHlsVariantStates(prev => ({ ...prev, [q]: 'failed' }));
                            break;
                        }
                        setHlsVariantStates(prev => ({ ...prev, [q]: 'ready' }));
                        break;
                    case 'error':
                        stop();
                        setHlsPhase('failed');
                        setHlsError(status.error || 'Transcode failed');
                        setHlsVariantStates(prev => ({ ...prev, [q]: 'failed' }));
                        break;
                    case 'cancelled':
                        stop();
                        setHlsPhase('idle');
                        break;
                }
            } catch {
                // Status check failed, will retry
            } finally { checking = false; }
        }, 1000);
        pollTimerRef.current = timer;
    }, [log, streamUrl, identity]);

    // ── Start HLS transcode for a quality ───────────────────────────
    const startTranscode = useCallback(async (quality: StreamingQuality) => {
        if (quality === 'original' || !HLS_QUALITIES.includes(quality)) return;
        if (!scopeRef.current.mounted || scopeRef.current.identity !== identity) return;
        const previousJob = invalidateOperation();
        void cancelJob(previousJob);
        const scope = scopeRef.current;
        const generation = scope.generation;
        const isCurrent = () => scope === scopeRef.current && scope.mounted && scope.generation === generation
            && hlsQualityRef.current === quality;
        log('startTranscode', { quality, activeFolderId, messageId: file.id });

        // Save current playback time
        const video = mseVideoRef.current || hlsVideoRef.current;
        if (video) savedTimeRef.current = video.currentTime;

        hlsQualityRef.current = quality;
        playbackConfirmedRef.current = false;
        setPlaybackConfirmed(false);
        setPlaybackMode('hls');
        setHlsQuality(quality);
        setHlsPhase('preparing');
        setHlsProgress(0);
        setHlsError(null);
        setHlsPlaylistUrl(null);

        // Abort the original MSE download to save bandwidth
        abortMse();

        // Destroy existing HLS instance
        if (hlsRef.current) {
            hlsRef.current.destroy();
            hlsRef.current = null;
        }

        try {
            // Use activeFolderId instead of file.folder_id so we resolve the correct peer
            const transcodePreparation = await invoke<TranscodePrepareResult>('cmd_prepare_transcoded_stream', {
                messageId: file.id,
                folderId: activeFolderId,
                quality,
            });
            if (!isCurrent()) {
                if (['started', 'pending', 'caching', 'transcoding'].includes(transcodePreparation.status)) void cancelJob(transcodePreparation.job_id);
                return;
            }
            log('cmd_prepare_transcoded_stream result', transcodePreparation);

            if (transcodePreparation.status === 'ready') {
                setHlsPhase('ready');
                setHlsProgress(1);
                setHlsVariantStates(prev => ({ ...prev, [quality]: 'ready' }));
                if (transcodePreparation.playlist_url) {
                    const fullUrl = buildAuthenticatedHlsUrl(streamUrl, transcodePreparation.playlist_url);
                    log('hlsPlaylistUrl', fullUrl);
                    setHlsPlaylistUrl(fullUrl);
                } else {
                    setHlsPhase('failed');
                    setHlsError('The cached transcode has no playable HLS playlist');
                    setHlsVariantStates(prev => ({ ...prev, [quality]: 'failed' }));
                }
            } else if (transcodePreparation.status === 'error') {
                setHlsPhase('failed');
                setHlsError(transcodePreparation.error || 'Transcode failed to start');
                setHlsVariantStates(prev => ({ ...prev, [quality]: 'failed' }));
            } else {
                currentJobIdRef.current = transcodePreparation.job_id;
                setHlsVariantStates(prev => ({ ...prev, [quality]: 'preparing' }));
                pollTranscodeStatus(transcodePreparation.job_id, quality, generation);
            }
        } catch (error: unknown) {
            if (!isCurrent()) return;
            log('startTranscode error', String(error));
            setHlsPhase('failed');
            setHlsError(String(error));
            setHlsVariantStates(prev => ({ ...prev, [quality]: 'failed' }));
        }
    }, [file.id, activeFolderId, mseVideoRef, pollTranscodeStatus, abortMse, log, streamUrl, identity, invalidateOperation, cancelJob]);

    // ── Handle quality change ────────────────────────────────────────
    const handleQualityChange = useCallback((quality: StreamingQuality) => {
        log('handleQualityChange', { quality, currentPlaybackMode: playbackMode, transcodeAvailable: transcodeCapabilities?.available });

        // Always update quality first for immediate UI feedback
        setQuality(quality);

        if (quality === 'original') {
            void cancelJob(invalidateOperation());
            // Clean up HLS if switching back from transcode mode
            if (hlsRef.current) {
                hlsRef.current.destroy();
                hlsRef.current = null;
            }
            if (pollTimerRef.current) {
                clearInterval(pollTimerRef.current);
                pollTimerRef.current = null;
            }
            hlsQualityRef.current = null;
            currentJobIdRef.current = null;
            playbackConfirmedRef.current = false;
            setPlaybackConfirmed(false);
            setOriginalPlaybackError(null);
            setPlaybackMode('original');
            setHlsPhase('idle');
            setHlsQuality(null);
            setHlsPlaylistUrl(null);
            setHlsError(null);
            setHlsVideoReady(false);
            // Force re-init of the MSE pipeline by bumping restartNonce.
            // This causes useAdaptiveStreaming to reinitialize with a new streamUrl.
            log('Switching back to original — restarting MSE pipeline');
            setRestartNonce(n => n + 1);
        } else if (transcodeCapabilities?.available) {
            // FFmpeg available — start real transcode for HLS playback
            startTranscode(quality);
        } else {
            // FFmpeg not available — log and fall through to throttle mode
            log('FFmpeg unavailable, using throttle mode for', quality);
        }
        // If FFmpeg not available: setQuality already applied the bandwidth throttle
    }, [setQuality, startTranscode, transcodeCapabilities, playbackMode, log, invalidateOperation, cancelJob]);

    // ── Cancel ongoing transcode ─────────────────────────────────────
    const cancelTranscode = useCallback(async () => {
        log('cancelTranscode');
        const jobId = invalidateOperation();
        const scope = scopeRef.current;
        const generation = scope.generation;
        await cancelJob(jobId);
        if (scope !== scopeRef.current || !scope.mounted || scope.generation !== generation) return;
        if (pollTimerRef.current) {
            clearInterval(pollTimerRef.current);
            pollTimerRef.current = null;
        }
        if (hlsRef.current) {
            hlsRef.current.destroy();
            hlsRef.current = null;
        }
        hlsQualityRef.current = null;
        playbackConfirmedRef.current = false;
        setPlaybackConfirmed(false);
        setOriginalPlaybackError(null);
        setPlaybackMode('original');
        setHlsPhase('idle');
        setHlsQuality(null);
        setHlsPlaylistUrl(null);
        setHlsError(null);
        setHlsVideoReady(false);
        setQuality('original');
        // Force re-init of the MSE pipeline
        log('cancelTranscode — restarting MSE pipeline');
        setRestartNonce(n => n + 1);
    }, [setQuality, log, invalidateOperation, cancelJob]);

    // ── Retry failed transcode ───────────────────────────────────────
    const retryTranscode = useCallback(() => {
        if (hlsQuality) startTranscode(hlsQuality);
    }, [hlsQuality, startTranscode]);

    // ── Cleanup ──────────────────────────────────────────────────────
    useEffect(() => {
        const scope = scopeRef.current;
        scope.mounted = true;
        return () => {
            scope.mounted = false;
            scope.generation++;
            const jobId = currentJobIdRef.current;
            currentJobIdRef.current = null;
            hlsQualityRef.current = null;
            void cancelJob(jobId);
            if (hlsRef.current) {
                hlsRef.current.destroy();
                hlsRef.current = null;
            }
            if (pollTimerRef.current) {
                clearInterval(pollTimerRef.current);
                pollTimerRef.current = null;
            }
        };
    }, [identity, cancelJob]);
    useHlsAttachment(resources, { state: { playbackMode, hlsPlaylistUrl, hlsPhase, hlsVideoReady, setHlsError, setHlsPhase }, setSourceResolution, log });
    return { playbackMode, setPlaybackMode, hlsQuality, setHlsQuality, hlsPhase, setHlsPhase, hlsProgress, setHlsProgress, hlsError, setHlsError, hlsPlaylistUrl, setHlsPlaylistUrl, transcodeCapabilities, setTranscodeCapabilities, hlsVariantStates, setHlsVariantStates, hlsVideoReady, setHlsVideoReady, hlsVideoCallbackRef, pollTranscodeStatus, startTranscode, handleQualityChange, cancelTranscode, retryTranscode };
}
export type HlsPlayback = ReturnType<typeof useHlsPlayback>;
