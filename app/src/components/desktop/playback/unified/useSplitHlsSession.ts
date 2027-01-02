import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type Hls from 'hls.js';
import type { UnifiedPlayerProps } from './types';
import type { useUnifiedRuntime } from './useUnifiedRuntime';
import type { useSegmentTimeline } from './useSegmentTimeline';
import { bufferedEndAt } from './mediaBuffer';

export interface SplitHlsInfo { session_id: string; playlist_url: string; duration_secs: number; part_offsets: number[]; part_durations: number[] }
const PREPARE_TIMEOUT_MS = 15_000;
const OPEN_EXTRA_PER_PART_MS = 10_000;
const MAX_OPEN_EXTRA_MS = 45_000;
const OPEN_TIMEOUT_GRACE_MS = 2_000;
const AUTOMATIC_ATTEMPTS = 2;

function hlsOpenTimeoutMs(partCount: number): number {
    const extraMs = Math.min(Math.max(0, partCount - 1) * OPEN_EXTRA_PER_PART_MS, MAX_OPEN_EXTRA_MS);
    return PREPARE_TIMEOUT_MS + extraMs + OPEN_TIMEOUT_GRACE_MS;
}

/** Prepare one bounded account-scoped candidate before releasing the current frame. */
export function useSplitHlsSession(props: UnifiedPlayerProps, runtime: ReturnType<typeof useUnifiedRuntime>, segment: ReturnType<typeof useSegmentTimeline>) {
    const [info, setInfo] = useState<SplitHlsInfo | null>(null);
    const [version, setVersion] = useState(0);
    const hls = useRef<Hls | null>(null);
    const latest = useRef({ segment, runtime, info }); latest.current = { segment, runtime, info };
    const released = useRef(new Set<string>());
    const failures = useRef(0);
    const failed = useRef(false);
    const recovery = useRef<ReturnType<typeof setTimeout> | null>(null);
    const transient = useRef({ network: false, media: false });
    const close = useCallback((sessionId: string) => {
        if (released.current.has(sessionId)) return;
        released.current.add(sessionId);
        void invoke('cmd_media_hls_close', { sessionId }).catch(() => {});
    }, []);
    const clearRecovery = useCallback(() => { if (recovery.current !== null) clearTimeout(recovery.current); recovery.current = null; }, []);
    const scheduleRecovery = useCallback(() => {
        const state = latest.current;
        if (recovery.current !== null || failures.current > AUTOMATIC_ATTEMPTS || state.runtime.accountBlocked.current
            || !state.runtime.wantsPlay.current || state.runtime.displayModeRef.current === 'hls') return;
        recovery.current = setTimeout(() => {
            recovery.current = null;
            const current = latest.current;
            if (current.runtime.accountBlocked.current || !current.runtime.wantsPlay.current || current.runtime.compatibility) return;
            setInfo(null); setVersion(value => value + 1);
        }, Math.max(1, failures.current) * 750);
    }, []);
    const ownerId = props.ownerId ?? segment.playback.ownerId;
    const eligible = Boolean(ownerId && !props.localPath && (props.file.encryption_state ?? 'plain') === 'plain' && segment.parts.length > 1);
    const identity = JSON.stringify([ownerId, segment.folder, segment.parts.map(item => item.message_id), props.localPath]);
    useEffect(() => {
        if (!eligible || runtime.accountBlocked.current || runtime.compatibility) return;
        let cancelled = false, opened: SplitHlsInfo | null = null;
        const expired = () => { cancelled = true; if (opened) close(opened.session_id); };
        const messageIds = latest.current.segment.parts.map(item => item.message_id);
        const timeout = setTimeout(() => {
            expired();
            if (!latest.current.runtime.accountBlocked.current) { failures.current++; scheduleRecovery(); }
        }, hlsOpenTimeoutMs(messageIds.length));
        void invoke<SplitHlsInfo>('cmd_media_hls_open', {
            ownerId, folderId: latest.current.segment.folder,
            messageIds, durations: latest.current.segment.durations,
        }).then(value => {
            opened = value;
            if (cancelled || latest.current.runtime.accountBlocked.current) { if (value.session_id) close(value.session_id); return; }
            const playlist = new URL(value.playlist_url);
            if (!value.session_id || !['127.0.0.1', 'localhost', '[::1]'].includes(playlist.hostname) || playlist.protocol !== 'http:'
                || playlist.username || playlist.password || playlist.pathname !== '/media-hls/' + value.session_id + '/index.m3u8'
                || !playlist.searchParams.get('token') || value.part_durations.length !== latest.current.segment.parts.length
                || value.part_offsets.length !== value.part_durations.length
                || value.part_durations.some(duration => !Number.isFinite(duration) || duration <= 0)
                || value.part_offsets.some((offset, index) => !Number.isFinite(offset) || Math.abs(offset - value.part_durations.slice(0, index).reduce((sum, duration) => sum + duration, 0)) > 0.05)
                || !Number.isFinite(value.duration_secs) || Math.abs(value.duration_secs - value.part_durations.reduce((sum, duration) => sum + duration, 0)) > 0.05) {
                close(value.session_id); return;
            }
            failed.current = false; transient.current = { network: false, media: false };
            // Returning an index does not prove that a single frame can be decoded.
            setInfo(value);
        }).catch(error => {
            if (cancelled || latest.current.runtime.accountBlocked.current) return;
            if (opened?.session_id) close(opened.session_id);
            const reason = String(error);
            // Unsupported sources keep direct playback; transient source failures
            // share a bounded retry budget and can always be retried manually.
            if (!/UNSUPPORTED|INVALID|PROTECTED|ACCOUNT_|FFMPEG_UNAVAILABLE/u.test(reason)) { failures.current++; scheduleRecovery(); }
        }).finally(() => clearTimeout(timeout));
        window.addEventListener('pagehide', expired);
        return () => { cancelled = true; clearTimeout(timeout); window.removeEventListener('pagehide', expired); if (opened) close(opened.session_id); };
    }, [identity, eligible, version, runtime.compatibility, close, scheduleRecovery]);

    const fallback = useCallback(() => {
        const state = latest.current;
        if (state.runtime.accountBlocked.current || failed.current || !state.info) return;
        failed.current = true; failures.current++;
        const media = state.runtime.hlsVideo.current;
        console.warn('[MediaHls] Candidate stopped', { position: state.runtime.timeline.current.time, active: state.runtime.streamModeRef.current === 'hls',
            readyState: media?.readyState ?? 0, error: media?.error?.code ?? null, bufferedAhead: media ? bufferedEndAt(media) - media.currentTime : 0 });
        hls.current?.stopLoad(); media?.pause(); close(state.info.session_id);
        state.segment.leaveHls();
        if (state.runtime.displayModeRef.current !== 'hls') { hls.current?.destroy(); hls.current = null; setInfo(null); }
        scheduleRecovery();
    }, [close, scheduleRecovery]);
    const candidateReady = useCallback((media: HTMLMediaElement) => {
        const state = latest.current;
        if (!state.info || failed.current || state.runtime.accountBlocked.current || media !== state.runtime.hlsVideo.current || media.error) return;
        if (state.runtime.streamModeRef.current === 'hls') { state.segment.metadata(media, state.segment.part, 'hls'); return; }
        let target = Math.max(0, Math.min(state.runtime.timeline.current.time, state.info.duration_secs - 0.05));
        if (!media.readyState || media.seeking) return;
        // AAC priming can leave the first decodable sample a few milliseconds
        // after a chapter start. Seek to that sample; never bridge a larger gap.
        for (let index = 0; index < media.buffered.length; index++) {
            const start = media.buffered.start(index);
            if (start > target && start - target <= 0.05) { target = start; break; }
        }
        const playable = bufferedEndAt(media) > media.currentTime + 0.02;
        if (Math.abs(media.currentTime - target) > 0.08 || !playable && Math.abs(media.currentTime - target) > 0.001) {
            try { media.currentTime = target; } catch { return; }
            return;
        }
        if (media.readyState >= 2 && playable) state.segment.enterHls(state.info.part_durations, media);
    }, []);
    const attachMedia = useCallback((media: HTMLMediaElement | null) => latest.current.segment.attach(media), []);
    useEffect(() => {
        if (!info || runtime.accountBlocked.current || runtime.compatibility) return;
        const media = runtime.hlsVideo.current;
        if (!media) return;
        let disposed = false;
        const playlist = new URL(info.playlist_url);
        const prefix = playlist.pathname.slice(0, playlist.pathname.lastIndexOf('/') + 1);
        const ready = () => candidateReady(media);
        media.muted = true; media.volume = 0;
        media.addEventListener('loadedmetadata', ready); media.addEventListener('canplay', ready); media.addEventListener('seeked', ready);
        // The paused candidate has no timeupdate when the active source moves.
        // Readiness events alone cannot keep its position aligned with the movie.
        const align = setInterval(() => {
            if (!disposed && !failed.current && latest.current.runtime.streamModeRef.current === 'direct') ready();
        }, 100);
        const timeout = setTimeout(() => { if (!disposed && latest.current.runtime.streamModeRef.current !== 'hls') fallback(); }, PREPARE_TIMEOUT_MS);
        void import('hls.js').then(({ default: HlsRuntime }) => {
            if (disposed || latest.current.runtime.accountBlocked.current) return;
            if (HlsRuntime.isSupported()) {
                const retry = { maxNumRetry: 1, retryDelayMs: 250, maxRetryDelayMs: 1000 };
                const playlistPolicy = { maxTimeToFirstByteMs: PREPARE_TIMEOUT_MS, maxLoadTimeMs: PREPARE_TIMEOUT_MS, timeoutRetry: retry, errorRetry: retry };
                const instance = new HlsRuntime({
                    enableWorker: true, lowLatencyMode: false, maxBufferLength: 45, maxMaxBufferLength: 60,
                    startPosition: latest.current.runtime.timeline.current.time, maxBufferSize: 32 * 1024 * 1024, backBufferLength: 30,
                    manifestLoadPolicy: { default: playlistPolicy }, playlistLoadPolicy: { default: playlistPolicy },
                    fragLoadPolicy: { default: { ...playlistPolicy, maxLoadTimeMs: 30_000 } },
                    xhrSetup(xhr, requestUrl) {
                        const target = new URL(requestUrl, playlist);
                        if (target.origin !== playlist.origin || !target.pathname.startsWith(prefix)) throw new Error('Invalid media session URL');
                        const token = playlist.searchParams.get('token');
                        if (token && !target.searchParams.has('token')) { target.searchParams.set('token', token); xhr.open('GET', target.toString(), true); }
                    },
                });
                hls.current = instance;
                instance.on(HlsRuntime.Events.MEDIA_ATTACHED, () => { if (!disposed && !latest.current.runtime.accountBlocked.current) instance.loadSource(info.playlist_url); });
                instance.on(HlsRuntime.Events.MANIFEST_PARSED, ready);
                instance.on(HlsRuntime.Events.FRAG_BUFFERED, () => {
                    if (disposed || latest.current.runtime.accountBlocked.current) return;
                    latest.current.segment.updateBuffered(media, latest.current.segment.part, 'hls'); ready();
                });
                instance.on(HlsRuntime.Events.ERROR, (_event, error) => {
                    if (disposed || latest.current.runtime.accountBlocked.current || !error.fatal || failed.current) return;
                    // A failed manifest cannot be repaired by startLoad: there is
                    // no level to restart. Release and reopen the native session.
                    if (error.type === HlsRuntime.ErrorTypes.NETWORK_ERROR && instance.levels.length && !transient.current.network) {
                        transient.current.network = true; instance.startLoad(media.currentTime); return;
                    }
                    if (error.type === HlsRuntime.ErrorTypes.MEDIA_ERROR && !transient.current.media) {
                        transient.current.media = true; instance.recoverMediaError(); return;
                    }
                    fallback();
                });
                instance.attachMedia(media);
            } else if (media.canPlayType('application/vnd.apple.mpegurl')) { media.src = info.playlist_url; media.load(); }
            else fallback();
        }).catch(() => { if (!disposed) fallback(); });
        return () => {
            disposed = true; clearTimeout(timeout); clearInterval(align);
            media.removeEventListener('loadedmetadata', ready); media.removeEventListener('canplay', ready); media.removeEventListener('seeked', ready);
            hls.current?.destroy(); hls.current = null;
        };
    }, [info, runtime.compatibility, candidateReady, fallback]);
    useEffect(() => {
        if (failed.current && runtime.displayMode === 'direct') {
            hls.current?.destroy(); hls.current = null; setInfo(null); scheduleRecovery();
        }
    }, [runtime.displayMode, scheduleRecovery]);
    useEffect(() => {
        if (segment.playback.error !== 'playback.account_changed') return;
        clearRecovery(); hls.current?.destroy(); hls.current = null;
        if (info) close(info.session_id);
        setInfo(null);
    }, [segment.playback.error, info, close, clearRecovery]);
    useEffect(() => { if (runtime.compatibility) { clearRecovery(); setInfo(null); } }, [runtime.compatibility, clearRecovery]);
    useEffect(() => () => clearRecovery(), [clearRecovery]);
    const retry = () => {
        if (!eligible || runtime.accountBlocked.current || runtime.compatibility) return false;
        clearRecovery(); failures.current = 0; failed.current = false;
        if (info) close(info.session_id);
        hls.current?.destroy(); hls.current = null;
        setInfo(null); setVersion(value => value + 1);
        return true;
    };
    const confirmProgress = () => { failures.current = 0; transient.current = { network: false, media: false }; };
    return { info, fallback, retry, version, attachMedia, candidateReady, confirmProgress };
}
