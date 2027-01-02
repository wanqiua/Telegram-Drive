import { useState, useEffect, useCallback } from 'react';
import { useStreamingSettings } from './useStreamingSettings';
import type { UseAdaptiveStreamingResult } from './adaptive-streaming/models';
import { isMp4File, shouldUseFallback, mseSupported } from './adaptive-streaming/container';
import { useAdaptiveStreamingRuntime } from './adaptive-streaming/runtime';
import { useMseBuffers } from './adaptive-streaming/buffers';
import { useProgressiveDownload } from './adaptive-streaming/download';
import { useMoovDiscovery } from './adaptive-streaming/discovery';
import { useMp4Segments } from './adaptive-streaming/segments';
import { useMsePipeline } from './adaptive-streaming/pipeline';
import { useMseSeek } from './adaptive-streaming/seek';
import { useAdaptiveBandwidth, useBandwidthThrottle } from './adaptive-streaming/bandwidth';
import { useMseLifecycle } from './adaptive-streaming/lifecycle';

export function useAdaptiveStreaming(
    streamUrl: string,
    fileName: string,
    onProgressiveDetected?: () => void,
): UseAdaptiveStreamingResult {
    const runtime = useAdaptiveStreamingRuntime();
    const { mp4boxRef, mediaSourceRef, abortRef, discoveryAbortRef, playerPhaseRef, mediaSourceOpenTimerRef, videoRef, setState, state } = runtime;
    const { settings, setQuality, setAdaptiveMode } = useStreamingSettings();

    const useFallback = !isMp4File(fileName) || shouldUseFallback(fileName) || !mseSupported();
    // Dynamic fallback: if MSE pipeline fails to init, switch to native <video>
    const [dynamicFallback, setDynamicFallback] = useState(false);
    const effectiveUseFallback = useFallback || dynamicFallback;

    useEffect(() => {
        setDynamicFallback(false);
    }, [streamUrl, fileName]);

    useBandwidthThrottle(runtime, settings);
    // ── Abort helpers ────────────────────────────────────────────────
    const abortFetch = useCallback(() => {
        if (abortRef.current) {
            abortRef.current.abort();
            abortRef.current = null;
        }
    }, []);

    const abortDiscovery = useCallback(() => {
        if (discoveryAbortRef.current) {
            discoveryAbortRef.current.abort();
            discoveryAbortRef.current = null;
        }
    }, []);

    const activateNativeFallback = useCallback((reason: string) => {
        abortFetch();
        abortDiscovery();
        if (mediaSourceOpenTimerRef.current) {
            clearTimeout(mediaSourceOpenTimerRef.current);
            mediaSourceOpenTimerRef.current = null;
        }
        console.warn('[AdaptiveStreaming] Falling back to native video:', reason);
        playerPhaseRef.current = 'ready';
        setState(s => ({ ...s, phase: 'ready', error: null }));
        setDynamicFallback(true);
    }, [abortFetch, abortDiscovery]);

    const { enqueueAppend, waitForBufferRoom, clearSourceBuffer, createSourceBuffer } = useMseBuffers(runtime, activateNativeFallback);
    const { startDownload } = useProgressiveDownload(runtime, { streamUrl, abortFetch, activateNativeFallback, waitForBufferRoom });
    const { discoverMoov, discoverMoovRetry, discoverMoovTail } = useMoovDiscovery(runtime, { streamUrl });
    const { initSegments } = useMp4Segments(runtime, { enqueueAppend, clearSourceBuffer, activateNativeFallback });
    const { buildMsePipeline } = useMsePipeline(runtime, { createSourceBuffer, startDownload, initSegments, activateNativeFallback });
    const { seek } = useMseSeek(runtime, { abortFetch, clearSourceBuffer, createSourceBuffer, initSegments, startDownload });
    useAdaptiveBandwidth(runtime, { useFallback, settings, setQuality });
    useMseLifecycle(runtime, { streamUrl, fileName, effectiveUseFallback, onProgressiveDetected, startDownload, createSourceBuffer, abortFetch, abortDiscovery, clearSourceBuffer, initSegments, discoverMoov, discoverMoovRetry, discoverMoovTail, buildMsePipeline, activateNativeFallback });

    return {
        videoRef,
        phase: state.phase,
        error: state.error,
        tracks: state.tracks,
        loadProgress: state.loadProgress,
        currentQuality: settings.quality,
        setQuality,
        adaptiveMode: settings.adaptiveMode,
        setAdaptiveMode,
        measuredKbps: state.measuredKbps,
        seek,
        useFallback: effectiveUseFallback,
        fallbackUrl: streamUrl,
        abort: () => {
            if (mediaSourceOpenTimerRef.current) {
                clearTimeout(mediaSourceOpenTimerRef.current);
                mediaSourceOpenTimerRef.current = null;
            }
            abortFetch();
            abortDiscovery();
            const mp4boxfile = mp4boxRef.current;
            if (mp4boxfile) {
                try { mp4boxfile.stop(); } catch {}
                try { mp4boxfile.flush(); } catch {}
            }
            if (mediaSourceRef.current) {
                try { clearSourceBuffer(); } catch {}
            }
            playerPhaseRef.current = 'ended';
        },
    };
}
