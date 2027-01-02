import { useModalFocus } from '../../../../hooks/useModalFocus';
import { useEffect, useCallback, useMemo } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { toast } from 'sonner';
import { TelegramFile, MasterPlaylistInfo } from '../../../../types';
import { useAdaptiveStreaming } from '../../../../hooks/useAdaptiveStreaming';
import { shouldHandleMediaShortcut } from '../../../../services/mediaKeyboard';
import type { DesktopPlayback } from '../../../../hooks/useDesktopPlayback';
import i18n from '../../../../i18n';
import type { AdaptivePlaybackResources } from './resources';
import type { AdaptivePresentationState } from './presentationState';
import type { HlsPlayback } from './hls';

export function useAdaptivePresentation(resources: AdaptivePlaybackResources, options: { file: TelegramFile; activeFolderId: number | null; playback: DesktopPlayback | undefined; onClose: () => void; onNext: (() => void) | undefined; onPrev: (() => void) | undefined; streaming: ReturnType<typeof useAdaptiveStreaming>; hls: HlsPlayback; ui: AdaptivePresentationState; log: (message: string, ...args: unknown[]) => void }) {
    const { remuxGenerationRef, abortMseRef, hlsVideoRef, containerRef, isFullscreenRef, volumeBeforeMute } = resources;
    const { file, activeFolderId, playback, onClose, onNext, onPrev, streaming, hls, ui, log } = options;
    const { isFullscreen, setIsFullscreen, volume, setVolume, isMuted, setIsMuted, sourceResolution, setSourceResolution, setPlayingResolution, setDebugOverlay, setClearingCache } = ui;
    const { videoRef: mseVideoRef, phase: msePhase, tracks, useFallback, abort: abortMse } = streaming;
    const { playbackMode, hlsPhase } = hls;
    const getActiveVideo = useCallback(() => containerRef.current?.querySelector('video') ?? null, []);


    // HLS video ready flag for retry-safe attach
    // ── Volume state ─────────────────────────────────────────────────





    // ── Source / playing resolution tracking ──────────────────────────



    // ── Source height for upscale prevention ──────────────────────────
    const sourceHeight = useMemo(() => {
        // From MSE tracks (mp4box metadata)
        const videoTrack = tracks.find(t => t.type === 'video');
        if (videoTrack?.height) return videoTrack.height;
        // From resolution badge (HLS metadata or video element)
        if (sourceResolution?.h) return sourceResolution.h;
        return null;
    }, [tracks, sourceResolution]);

    // ── Debug overlay ───────────────────────────────────────────────


    const toggleDebugOverlay = useCallback(() => {
        setDebugOverlay(prev => {
            const next = !prev;
            try { localStorage.setItem('debug_overlay', next ? '1' : '0'); } catch {}
            return next;
        });
    }, []);

    // Clear transcode cache for current file


    const handleClearTranscodeCache = useCallback(async () => {
        const generation = remuxGenerationRef.current;
        const isCurrent = () => generation === remuxGenerationRef.current;
        setClearingCache(true);
        try {
            // Cache identity includes the account. Keep the backend authoritative
            // so a retry cannot silently target a legacy, unscoped cache entry.
            const playlist = await invoke<MasterPlaylistInfo>('cmd_get_master_playlist_info', {
                messageId: file.id,
                folderId: activeFolderId,
            });
            if (!isCurrent()) return;
            const fileKey = playlist?.file_key;
            // Omitting fileKey means "clear every file", so fail closed if the
            // lookup did not provide a usable identity.
            if (!fileKey?.trim()) throw new Error('The transcode cache identity is unavailable');
            if (playback?.ownerId && !fileKey.startsWith(`${playback.ownerId}_`)) throw new Error('ACCOUNT_CHANGED');
            await invoke<string>('cmd_clear_transcode_cache', { fileKey });
            if (!isCurrent()) return;
            toast.success(i18n.t('common.done'));
            log('cleared transcode cache for', fileKey);
        } catch (e) {
            if (isCurrent()) toast.error(i18n.t('common.operation_failed'));
        } finally {
            if (isCurrent()) setClearingCache(false);
        }
    }, [file.id, activeFolderId, playback?.ownerId, log]);

    // Track resolution from MSE track info
    useEffect(() => {
        const videoTrack = tracks.find(t => t.type === 'video');
        if (videoTrack?.width && videoTrack?.height && !sourceResolution) {
            setSourceResolution({ w: videoTrack.width, h: videoTrack.height });
        }
    }, [tracks, sourceResolution]);

    // Poll active video element for current playing resolution
    useEffect(() => {
        const interval = setInterval(() => {
            const video = (playbackMode === 'hls' ? hlsVideoRef.current : mseVideoRef.current);
            if (video && video.videoWidth > 0 && video.videoHeight > 0) {
                const pw = video.videoWidth;
                const ph = video.videoHeight;
                setPlayingResolution(prev => {
                    if (!prev || prev.w !== pw || prev.h !== ph) return { w: pw, h: ph };
                    return prev;
                });
            }
        }, 2000);
        return () => clearInterval(interval);
    }, [playbackMode]);

    // Sync volume to active video element
    const applyVolume = useCallback((v: number, muted: boolean) => {
        const video = getActiveVideo();
        if (video) {
            video.volume = muted ? 0 : v;
            video.muted = muted;
        }
    }, [getActiveVideo]);

    const handleVolumeChange = useCallback((newVolume: number) => {
        const clamped = Math.max(0, Math.min(1, newVolume));
        setVolume(clamped);
        setIsMuted(clamped === 0);
        applyVolume(clamped, clamped === 0);
        if (clamped > 0) volumeBeforeMute.current = clamped;
    }, [applyVolume]);

    // Wire abortMse ref for progressive handler
    abortMseRef.current = abortMse;

    const toggleMute = useCallback(() => {
        if (isMuted) {
            setIsMuted(false);
            setVolume(volumeBeforeMute.current);
            applyVolume(volumeBeforeMute.current, false);
        } else {
            volumeBeforeMute.current = volume || 1;
            setIsMuted(true);
            setVolume(volume);
            applyVolume(volume, true);
        }
    }, [isMuted, volume, applyVolume]);

    // Re-apply volume when video element changes (HLS <-> MSE)
    useEffect(() => {
        const video = getActiveVideo();
        if (video) {
            video.volume = isMuted ? 0 : volume;
            video.muted = isMuted;
        }
    }, [getActiveVideo, isMuted, volume, hlsPhase, msePhase]);

    // Native controls and restored playback preferences also change volume.
    // Keep the custom mute control in sync with the actual active element.
    useEffect(() => {
        const video = getActiveVideo();
        if (!video) return;
        const sync = () => {
            setIsMuted(video.muted || video.volume === 0);
            setVolume(video.volume);
            if (!video.muted && video.volume > 0) volumeBeforeMute.current = video.volume;
        };
        video.addEventListener('volumechange', sync);
        return () => video.removeEventListener('volumechange', sync);
    }, [getActiveVideo, playbackMode, hlsPhase, msePhase, useFallback]);

    // ── Fullscreen helpers (DOM/video fullscreen first, Tauri fallback) ──
    const enterFullscreen = useCallback(async () => {
        // Try DOM/video fullscreen first
        let fullscreenSuccess = false;
        try {
            const video = getActiveVideo();
            if (video && typeof video.requestFullscreen === 'function') {
                await video.requestFullscreen({ navigationUI: 'hide' });
                fullscreenSuccess = true;
            } else if (containerRef.current) {
                await containerRef.current.requestFullscreen({ navigationUI: 'hide' });
                fullscreenSuccess = true;
            }
        } catch { /* DOM fullscreen not supported or denied */ }
        // Fall back to Tauri window fullscreen if DOM fullscreen failed
        if (!fullscreenSuccess) {
            try {
                await getCurrentWindow().setFullscreen(true);
            } catch {}
        }
        setIsFullscreen(true);
    }, [getActiveVideo]);

    const exitFullscreen = useCallback(async () => {
        if (document.fullscreenElement) {
            await document.exitFullscreen().catch(() => {});
        }
        try {
            await getCurrentWindow().setFullscreen(false);
        } catch {}
        setIsFullscreen(false);
    }, []);

    const toggleFullscreen = useCallback(async () => {
        if (isFullscreenRef.current) {
            await exitFullscreen();
        } else {
            await enterFullscreen();
        }
    }, [enterFullscreen, exitFullscreen]);

    // Sync isFullscreen ref (avoids re-registering event listeners on every toggle)
    useEffect(() => {
        isFullscreenRef.current = isFullscreen;
    }, [isFullscreen]);

    // Sync isFullscreen from both Tauri window + DOM fullscreen sources.
    // isFullscreen is true if EITHER source reports fullscreen.
    useEffect(() => {
        let mounted = true;
        let unlistenFn: (() => void) | undefined;

        // Track each source independently so we can OR them
        let tauriFs = false;
        let domFs = false;
        const sync = () => { if (mounted) setIsFullscreen(tauriFs || domFs); };

        const attach = async () => {
            const dispose = await getCurrentWindow().onResized(async () => {
                if (!mounted) return;
                try {
                    tauriFs = await getCurrentWindow().isFullscreen();
                    sync();
                } catch {}
            });
            if (mounted) unlistenFn = dispose;
            else dispose();
        };
        void attach().catch(() => {});

        const onFsChange = () => {
            domFs = !!document.fullscreenElement;
            sync();
        };
        document.addEventListener('fullscreenchange', onFsChange);

        return () => {
            mounted = false;
            unlistenFn?.();
            document.removeEventListener('fullscreenchange', onFsChange);
        };
    }, []);

    useModalFocus(containerRef, () => isFullscreenRef.current ? toggleFullscreen() : onClose());

    // ── Keyboard shortcuts ───────────────────────────────────────────
    useEffect(() => {
        const handleKeyDown = (e: KeyboardEvent) => {
            if (!shouldHandleMediaShortcut(e)) return;
            const key = e.key.toLowerCase();
            if (e.key === 'ArrowRight' || key === 'l') { e.preventDefault(); onNext?.(); }
            else if (e.key === 'ArrowLeft' || key === 'j') { e.preventDefault(); onPrev?.(); }
            else if (key === 'f') { e.preventDefault(); toggleFullscreen(); }
            else if (key === 'm') { e.preventDefault(); toggleMute(); }
            else if (key === 'd') { e.preventDefault(); toggleDebugOverlay(); }
            else if (e.key === ' ') {
                e.preventDefault();
                const video = getActiveVideo();
                if (video) {
                    video.paused ? video.play().catch(() => {}) : video.pause();
                }
            }
        };
        window.addEventListener('keydown', handleKeyDown);
        return () => window.removeEventListener('keydown', handleKeyDown);
    }, [getActiveVideo, onNext, onPrev, toggleFullscreen, toggleMute, toggleDebugOverlay]);

    return { getActiveVideo, sourceHeight, toggleDebugOverlay, handleClearTranscodeCache, applyVolume, handleVolumeChange, toggleMute, enterFullscreen, exitFullscreen, toggleFullscreen };
}
export type AdaptivePresentation = ReturnType<typeof useAdaptivePresentation>;
