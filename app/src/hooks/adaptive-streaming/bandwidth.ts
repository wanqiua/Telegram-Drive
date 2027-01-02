import { useEffect } from 'react';
import { ADAPTIVE_THRESHOLDS, QUALITY_THROTTLE_MAP } from '../../types';
import type { StreamingSettings, StreamingQuality } from '../../types';
import { debugAdaptiveStreaming, SPEED_CHECK_INTERVAL_MS } from './container';
import type { AdaptiveStreamingRuntime } from './runtime';

/** bandwidth retains the original session resource ownership. */
export function useAdaptiveBandwidth(runtime: AdaptiveStreamingRuntime, options: { useFallback: boolean; settings: StreamingSettings; setQuality: (quality: StreamingQuality) => void }) {
    const { throttleBpsRef, playerPhaseRef, speedSamplesRef, setState } = runtime;
    const { useFallback, settings, setQuality } = options;
    // ── Adaptive speed measurement ───────────────────────────────────
    useEffect(() => {
        if (useFallback) return;
        const interval = setInterval(() => {
            const samples = speedSamplesRef.current;
            if (samples.length < 2) return;
            const oldest = samples[0];
            const newest = samples[samples.length - 1];
            const elapsedSec = (newest.time - oldest.time) / 1000;
            if (elapsedSec <= 0) return;
            const totalBytes = samples.reduce((sum, s) => sum + s.bytes, 0);
            const kbps = Math.round((totalBytes * 8) / elapsedSec / 1000);
            setState(s => ({ ...s, measuredKbps: kbps }));

            // Log measured speed separately from throttle cap
            const throttleBps = throttleBpsRef.current;
            if (throttleBps > 0 || kbps > 0) {
                debugAdaptiveStreaming('[AdaptiveStreaming] speed sample', {
                    measuredKbps: kbps,
                    throttleCapKbps: throttleBps > 0 ? Math.round(throttleBps / 1024) : 0,
                    quality: settings.quality,
                    adaptiveMode: settings.adaptiveMode,
                });
            }

            // Adaptive auto-quality: only when NOT throttled (quality === 'original')
            // This prevents the feedback loop where throttled speed is measured
            // and used to downgrade quality, trapping playback at lower settings.
            if (settings.adaptiveMode && playerPhaseRef.current === 'playing' && settings.quality === 'original') {
                for (const t of ADAPTIVE_THRESHOLDS) {
                    if (kbps >= t.minKbps) {
                        if (settings.quality !== t.quality) {
                            debugAdaptiveStreaming('[AdaptiveStreaming] auto-quality', { from: settings.quality, to: t.quality, measuredKbps: kbps });
                            setQuality(t.quality);
                        }
                        break;
                    }
                }
            }
        }, SPEED_CHECK_INTERVAL_MS);
        return () => clearInterval(interval);
    }, [useFallback, settings.adaptiveMode, settings.quality, setQuality]);

}

export function useBandwidthThrottle(runtime: AdaptiveStreamingRuntime, settings: StreamingSettings) {
    const { throttleBpsRef } = runtime;
    useEffect(() => {
        const kbps = QUALITY_THROTTLE_MAP[settings.quality];
        const bps = kbps > 0 ? kbps * 1024 : 0;
        throttleBpsRef.current = bps;
        debugAdaptiveStreaming('[AdaptiveStreaming] throttle updated', {
            quality: settings.quality,
            throttleBps: bps,
            throttleKbps: kbps,
        });
    }, [settings.quality]);
}
