import { useEffect } from 'react';
import { createFile } from 'mp4box';
import type { ISOFile } from 'mp4box';
import type { VideoTrackInfo } from '../../types';
import type { Mp4BoxInternalFile, Mp4MovieInfo } from './models';
import { debugAdaptiveStreaming, MOOV_FALLBACK_TIMEOUT_MS, warmProgressiveMoovCache } from './container';
import { getCachedMoov, setCachedMoov, extractCacheKey } from '../moovCache';
import type { AdaptiveStreamingRuntime } from './runtime';

/** lifecycle retains the original session resource ownership. */
export function useMseLifecycle(runtime: AdaptiveStreamingRuntime, options: { streamUrl: string; fileName: string; effectiveUseFallback: boolean; onProgressiveDetected: (() => void) | undefined; startDownload: (fromOffset: number) => void; createSourceBuffer: (codec: string, trackId: number, isAudio: boolean) => SourceBuffer | null; abortFetch: () => void; abortDiscovery: () => void; clearSourceBuffer: () => void; initSegments: (mp4boxfile: ISOFile) => void; discoverMoov: (mp4boxfile: ISOFile, signal: AbortSignal) => Promise<void>; discoverMoovRetry: (mp4boxfile: ISOFile, signal: AbortSignal) => Promise<void>; discoverMoovTail: (mp4boxfile: ISOFile, signal: AbortSignal) => Promise<void>; buildMsePipeline: (mp4boxfile: ISOFile, tracks: VideoTrackInfo[]) => void; activateNativeFallback: (reason: string) => void }) {
    const { mp4boxRef, mediaSourceRef, sourceBuffersRef, discoveryAbortRef, fetchOffsetRef, playerPhaseRef, fileSizeRef, appendQueuesRef, tracksRef, onReadyCalledRef, moovEndOffsetRef, discoveryPrefixRef, discoverySuffixRef, segmentationFailedRef, mediaSourceOpenTimerRef, videoRef, setState } = runtime;
    const { streamUrl, fileName, effectiveUseFallback, onProgressiveDetected, startDownload, createSourceBuffer, abortFetch, abortDiscovery, clearSourceBuffer, initSegments, discoverMoov, discoverMoovRetry, discoverMoovTail, buildMsePipeline, activateNativeFallback } = options;
    // ── Main initialization effect ───────────────────────────────────
    useEffect(() => {
        if (effectiveUseFallback || !streamUrl) {
            debugAdaptiveStreaming('[AdaptiveStreaming] 🚫 Skipping MSE: useFallback=', effectiveUseFallback, 'streamUrl=', !!streamUrl);
            return;
        }

        debugAdaptiveStreaming('[AdaptiveStreaming] 🚀 Starting initialization for:', fileName);
        playerPhaseRef.current = 'loading';
        onReadyCalledRef.current = false;
        moovEndOffsetRef.current = 0;
        setState(s => ({ ...s, phase: 'loading', error: null, loadProgress: 0 }));
        fileSizeRef.current = 0;
        appendQueuesRef.current = {};
        tracksRef.current = [];
        segmentationFailedRef.current = false;
        let fallbackTimer: ReturnType<typeof setTimeout> | null = null;

        const mp4boxfile = createFile();
        mp4boxRef.current = mp4boxfile;

        mp4boxfile.onError = (_module: string, message: string) => {
            console.error('[AdaptiveStreaming] mp4box error:', message);
            if (playerPhaseRef.current !== 'error') {
                activateNativeFallback(message);
            }
        };

        mp4boxfile.onReady = (info: unknown) => {
            debugAdaptiveStreaming('[AdaptiveStreaming] 📦 onReady FIRED!');
            if (onReadyCalledRef.current) { debugAdaptiveStreaming('[AdaptiveStreaming] 📦 onReady already called, ignoring'); return; }
            onReadyCalledRef.current = true;
            if (fallbackTimer) { clearTimeout(fallbackTimer); fallbackTimer = null; }
            abortDiscovery();

            const movieInfo = info as Mp4MovieInfo;
            debugAdaptiveStreaming('[AdaptiveStreaming] 📦 movieInfo:', movieInfo ? `tracks=${movieInfo.tracks?.length} duration=${movieInfo.duration}/${movieInfo.timescale}` : 'NULL');
            if (!movieInfo || !Array.isArray(movieInfo.tracks)) {
                console.error('[AdaptiveStreaming] 📦 Unexpected mp4box response — falling back to native video');
                activateNativeFallback('Unexpected mp4box response');
                return;
            }

            const tracks: VideoTrackInfo[] = [];
            for (const track of movieInfo.tracks) {
                tracks.push({
                    id: track.id,
                    type: track.video ? 'video' : 'audio',
                    width: track.video?.width,
                    height: track.video?.height,
                    bitrate: track.bitrate,
                    codec: track.codec,
                    duration: movieInfo.duration / movieInfo.timescale,
                });
            }
            debugAdaptiveStreaming('[AdaptiveStreaming] 📦 parsed', tracks.length, 'tracks:', tracks.map(t => `${t.type}:${t.codec}`).join(', '));
            tracksRef.current = tracks;
            setState(s => ({ ...s, tracks, loadProgress: 100 }));

            // Progressive (non-fragmented) MP4: mp4box can't segment these files
            // (initializeSegmentation crashes on missing mvex/mehd). Use native <video>.
            if (!movieInfo.isFragmented) {
                debugAdaptiveStreaming('[AdaptiveStreaming] 📦 Progressive MP4 detected — warming moov cache, then falling back to native <video>');
                // Pre-fetch tail to warm the browser's HTTP cache so the native
                // <video> element finds the moov atom instantly.
                if (fileSizeRef.current > 0) {
                    warmProgressiveMoovCache(streamUrl, fileSizeRef.current);
                }
                // Notify parent so it can trigger fMP4 remux in the background.
                // Always fall back to native video — the parent can override
                // later by providing a new stream URL once remux completes.
                if (onProgressiveDetected) {
                    onProgressiveDetected();
                }
                activateNativeFallback('Progressive MP4 detected');
                return;
            }

            // Fragmented MP4 missing mehd box: mp4box v2.3.0 crashes in
            // initializeSegmentation because it accesses
            // this.moov.mvex.mehd.fragment_duration without null-checking.
            // Fix: inject a stub mehd so initializeSegmentation succeeds.
            // Duration of 0 is safe — MSE computes actual duration from
            // segment timestamps (same as DASH/CMAF live streams).
            const moov: Mp4BoxInternalFile['moov'] = mp4boxfile.moov;
            if (moov?.mvex && !moov.mvex.mehd) {
                debugAdaptiveStreaming('[AdaptiveStreaming] 📦 Patching missing mehd on fragmented MP4');
                moov.mvex.mehd = { fragment_duration: 0 };
            }

            // Capture accurate resume offset if discovery didn't set one (moov-at-end)
            if (moovEndOffsetRef.current === 0 && fetchOffsetRef.current > 0) {
                moovEndOffsetRef.current = fetchOffsetRef.current;
            }

            // Cache for future replays
            const cacheKey = extractCacheKey(streamUrl);
            if (cacheKey) setCachedMoov(cacheKey, tracks).catch(() => {});

            // Build MSE pipeline
            buildMsePipeline(mp4boxfile, tracks);
        };

        // ── Try cache, then discovery ──────────────────────────────
        const cacheKey = extractCacheKey(streamUrl);
        const onCacheResult = (cachedTracks: VideoTrackInfo[] | null) => {
            if (onReadyCalledRef.current) return;

            if (cachedTracks && cachedTracks.length > 0) {
                // Show cached metadata immediately, then discover moov for real data
                tracksRef.current = cachedTracks;
                setState(s => ({ ...s, tracks: cachedTracks }));
            }
            beginMoovDiscovery();
        };

        // ── Global safety net: if nothing works after 10s, fall back to native <video> ──
        const safetyTimer = setTimeout(() => {
            if (onReadyCalledRef.current) return;
            console.error('[AdaptiveStreaming] ⏰ Global safety timer fired — no successful MSE init after 10s, falling back to native video');
            if (playerPhaseRef.current !== 'error') {
                activateNativeFallback('MSE initialization timed out');
            }
            abortFetch();
            abortDiscovery();
        }, 10000);

        function beginMoovDiscovery() {
            const ctrl = new AbortController();
            discoveryAbortRef.current = ctrl;
            discoverMoov(mp4boxfile, ctrl.signal);

            fallbackTimer = setTimeout(async () => {
                debugAdaptiveStreaming('[AdaptiveStreaming] ⏰ Fallback timer fired! onReadyCalled=', onReadyCalledRef.current, 'fileSize=', fileSizeRef.current);
                if (onReadyCalledRef.current) return;

                // Stage 1: Retry with larger range (512KB) before giving up on the header
                const retryCtrl = new AbortController();
                discoveryAbortRef.current = retryCtrl;
                await discoverMoovRetry(mp4boxfile, retryCtrl.signal);
                debugAdaptiveStreaming('[AdaptiveStreaming] ⏰ Retry complete, onReadyCalled=', onReadyCalledRef.current);
                if (onReadyCalledRef.current) return;

                // Stage 2: Try tail for moov-at-end files
                const tailCtrl = new AbortController();
                discoveryAbortRef.current = tailCtrl;
                await discoverMoovTail(mp4boxfile, tailCtrl.signal);
                debugAdaptiveStreaming('[AdaptiveStreaming] ⏰ Tail discovery complete, onReadyCalled=', onReadyCalledRef.current);
                if (!onReadyCalledRef.current) {
                    // An unrecognized or oversized tail should not be pushed
                    // through MP4Box as media data. Let the browser's native
                    // range loader handle it instead.
                    activateNativeFallback('MP4 metadata discovery did not complete');
                }
            }, MOOV_FALLBACK_TIMEOUT_MS);
        }

        if (cacheKey) {
            getCachedMoov(cacheKey).then(onCacheResult).catch(() => beginMoovDiscovery());
        } else {
            beginMoovDiscovery();
        }

        // ── Cleanup ─────────────────────────────────────────────────
        return () => {
            if (safetyTimer) clearTimeout(safetyTimer);
            if (fallbackTimer) clearTimeout(fallbackTimer);
            if (mediaSourceOpenTimerRef.current) {
                clearTimeout(mediaSourceOpenTimerRef.current);
                mediaSourceOpenTimerRef.current = null;
            }
            abortFetch();
            abortDiscovery();
            try { mp4boxfile.stop(); } catch { /* ignore */ }
            try { mp4boxfile.flush(); } catch { /* ignore */ }
            const ms = mediaSourceRef.current;
            if (ms) {
                if (ms.readyState === 'open') {
                    try { ms.endOfStream(); } catch { /* ignore */ }
                }
                try { clearSourceBuffer(); } catch { /* ignore */ }
            }
            if (videoRef.current) {
                try {
                    const url = videoRef.current.src;
                    videoRef.current.src = "";
                    videoRef.current.load();
                    if (url?.startsWith('blob:')) URL.revokeObjectURL(url);
                } catch { /* ignore */ }
            }
            mp4boxRef.current = null;
            mediaSourceRef.current = null;
            sourceBuffersRef.current = {};
            appendQueuesRef.current = {};
            discoveryPrefixRef.current = null;
            discoverySuffixRef.current = null;
        };
    }, [streamUrl, effectiveUseFallback, startDownload, createSourceBuffer, abortFetch, abortDiscovery,
        clearSourceBuffer, initSegments, discoverMoov, discoverMoovRetry, discoverMoovTail, buildMsePipeline,
        fileName, activateNativeFallback]);
}
