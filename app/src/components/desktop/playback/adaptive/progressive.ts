import { useState, useCallback, useMemo } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { TelegramFile } from '../../../../types';
import i18n from '../../../../i18n';
import type { AdaptivePlaybackResources } from './resources';

export function useProgressiveRemux(resources: AdaptivePlaybackResources, options: { file: TelegramFile; activeFolderId: number | null; streamUrl: string }) {
    const { fmp4RemuxingRef, playbackConfirmedRef, remuxGenerationRef, abortMseRef, logRef, transcodeCapsRef, streamTokenRef, streamBaseRef } = resources;
    const { file, activeFolderId, streamUrl } = options;
    // ── Restart counter for MSE pipeline reinit ──────────────────────
    // Must be declared BEFORE restartStreamUrl useMemo
    const [restartNonce, setRestartNonce] = useState(0);

    // ── fMP4 remux state ────────────────────────────────────────────
    const [fmp4Remuxing, setFmp4Remuxing] = useState(false);
    const [fmp4StreamUrl, setFmp4StreamUrl] = useState<string | null>(null);

    const [playbackConfirmed, setPlaybackConfirmed] = useState(false);

    const [originalPlaybackError, setOriginalPlaybackError] = useState<string | null>(null);
    // Generation counter bumped on source change so stale async IIFEs
    // from a previous file don't set state on the current file.


    // ── Effective stream URL: use fMP4 URL when available ────────────
    const effectiveStreamUrl = fmp4StreamUrl || streamUrl;

    // ── Original MSE streaming (for "original" quality) ──────────────
    // Changing restartNonce forces the hook to reinitialize by altering the streamUrl
    const restartStreamUrl = useMemo(() => {
        if (restartNonce > 0) {
            const sep = effectiveStreamUrl.includes('?') ? '&' : '?';
            return `${effectiveStreamUrl}${sep}_r=${restartNonce}`;
        }
        return effectiveStreamUrl;
    }, [effectiveStreamUrl, restartNonce]);

    // ── Refs for late-bound values needed by progressive handler ─────




    // ── Handle progressive MP4 detection — trigger fMP4 remux ──────
    const handleProgressiveDetected = useCallback(() => {
        if (fmp4RemuxingRef.current) return;

        // Don't attempt fMP4 remux if FFmpeg is not available — silently
        // fall back to native <video> without showing an error overlay.
        if (!transcodeCapsRef.current?.available) {
            logRef.current?.('Progressive MP4 detected, but FFmpeg unavailable — using native video');
            return;
        }

        fmp4RemuxingRef.current = true;
        setFmp4Remuxing(true);

        // Capture the generation counter so the async IIFE can bail out
        // if the user navigates to a different file before the remux
        // completes (prevents stale errors from leaking onto the wrong file).
        const gen = remuxGenerationRef.current;

        logRef.current?.('Progressive MP4 detected — triggering fMP4 remux...');

        (async () => {
            try {
                const remuxPreparation = await invoke<{ url: string; output_file_key: string; status: string }>(
                    'cmd_prepare_fmp4_stream',
                    {
                        messageId: file.id,
                        folderId: activeFolderId,
                    },
                );

                if (gen !== remuxGenerationRef.current) {
                    logRef.current?.('fMP4 remux: source changed, discarding stale result');
                    fmp4RemuxingRef.current = false;
                    return;
                }

                if (remuxPreparation.status === 'ready') {
                    if (playbackConfirmedRef.current) {
                        logRef.current?.('fMP4 cached while original playback is active; keeping current source');
                        setFmp4Remuxing(false);
                        fmp4RemuxingRef.current = false;
                        return;
                    }
                    const fullUrl = `${streamBaseRef.current}${remuxPreparation.url}?token=${streamTokenRef.current}`;
                    logRef.current?.('fMP4 already cached, switching to:', fullUrl);
                    abortMseRef.current?.();
                    setFmp4StreamUrl(fullUrl);
                    setFmp4Remuxing(false);
                    fmp4RemuxingRef.current = false;
                    setRestartNonce(n => n + 1);
                    return;
                }

                logRef.current?.('fMP4 remux started in background, polling status...');
                const fileKey = remuxPreparation.output_file_key;
                const fmp4Url = remuxPreparation.url;

                const poll = async (): Promise<void> => {
                    for (let i = 0; i < 600; i++) { // max 10 minutes
                        await new Promise(r => setTimeout(r, 1000));
                        if (gen !== remuxGenerationRef.current) {
                            logRef.current?.('fMP4 poll: source changed, stopping');
                            fmp4RemuxingRef.current = false;
                            return;
                        }

                        const status = await invoke<{ status: string; error: string | null }>(
                            'cmd_get_fmp4_status',
                            { fileKey },
                        );

                        if (status.status === 'ready') {
                            if (playbackConfirmedRef.current) {
                                logRef.current?.('fMP4 remux completed during playback; keeping current source');
                                setFmp4Remuxing(false);
                                fmp4RemuxingRef.current = false;
                                return;
                            }
                            const fullUrl = `${streamBaseRef.current}${fmp4Url}?token=${streamTokenRef.current}`;
                            logRef.current?.('fMP4 remux complete, switching to:', fullUrl);
                            abortMseRef.current?.();
                            setFmp4StreamUrl(fullUrl);
                            setFmp4Remuxing(false);
                            fmp4RemuxingRef.current = false;
                            setRestartNonce(n => n + 1);
                            return;
                        }

                        if (status.status === 'error') {
                            throw new Error(status.error || 'fMP4 remux failed');
                        }

                    }
                    throw new Error('fMP4 remux timed out after 10 minutes');
                };

                await poll();
            } catch (error: unknown) {
                // Don't show error if the user already moved to another file.
                if (gen !== remuxGenerationRef.current) {
                    fmp4RemuxingRef.current = false;
                    return;
                }
                logRef.current?.('fMP4 remux failed:', String(error));
                setFmp4Remuxing(false);
                fmp4RemuxingRef.current = false;
                // The hook will fall back to native video since we
                // didn't provide a new URL
            }
        })();
    }, [file.id, activeFolderId]);

    // ── progressive callback for useAdaptiveStreaming ────────────────
    const progressiveCallback = useMemo(
        () => handleProgressiveDetected,
        [handleProgressiveDetected],
    );

    const markPlaybackConfirmed = useCallback(() => {
        playbackConfirmedRef.current = true;
        setPlaybackConfirmed(true);
        setOriginalPlaybackError(null);
    }, []);

    const handleOriginalPlaybackError = useCallback((event: React.SyntheticEvent<HTMLVideoElement>) => {
        playbackConfirmedRef.current = false;
        setPlaybackConfirmed(false);
        setOriginalPlaybackError(event.currentTarget.error?.message || i18n.t('transfer_copy.unknown_error'));
    }, []);

    return { restartNonce, setRestartNonce, fmp4Remuxing, setFmp4Remuxing, fmp4StreamUrl, setFmp4StreamUrl, playbackConfirmed, setPlaybackConfirmed, originalPlaybackError, setOriginalPlaybackError, effectiveStreamUrl, restartStreamUrl, handleProgressiveDetected, progressiveCallback, markPlaybackConfirmed, handleOriginalPlaybackError };
}
export type ProgressiveRemux = ReturnType<typeof useProgressiveRemux>;
