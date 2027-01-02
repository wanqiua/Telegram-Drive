import { useCallback } from 'react';
import type { ISOFile } from 'mp4box';
import { debugAdaptiveStreaming } from './container';
import type { AdaptiveStreamingRuntime } from './runtime';

/** segments retains the original session resource ownership. */
export function useMp4Segments(runtime: AdaptiveStreamingRuntime, options: { enqueueAppend: (trackId: number, buffer: ArrayBuffer) => boolean; clearSourceBuffer: () => void; activateNativeFallback: (reason: string) => void }) {
    const { mediaSourceRef, sourceBuffersRef, lastSampleNumRef, tracksRef, segmentationFailedRef } = runtime;
    const { enqueueAppend, clearSourceBuffer, activateNativeFallback } = options;
    // ── Initialize segments callback ─────────────────────────────────
    const initSegments = useCallback((mp4boxfile: ISOFile) => {
        const tracks = tracksRef.current;
        debugAdaptiveStreaming('[AdaptiveStreaming] 📐 initSegments starting for tracks:', tracks.map(t => t.id));

        // ── Register onSegment BEFORE initializeSegmentation ──────────
        // mp4box docs require onSegment to be set before segmentation starts.
        mp4boxfile.onSegment = (id: number, _user: unknown, buffer: ArrayBuffer, sampleNum: number, _last: boolean) => {
            lastSampleNumRef.current = sampleNum;
            const currentSb = sourceBuffersRef.current[id];
            if (!currentSb || mediaSourceRef.current?.readyState !== 'open') {
                console.warn('[AdaptiveStreaming] 📐 onSegment dropped — SourceBuffer not ready for track', id);
                return;
            }

            debugAdaptiveStreaming('[AdaptiveStreaming] 📐 onSegment: track=', id, 'sample=', sampleNum, 'bytes=', buffer.byteLength);

            if (!enqueueAppend(id, buffer)) { try { mp4boxfile.stop(); } catch { /* already stopped */ } return; }

            try { mp4boxfile.releaseUsedSamples(id, sampleNum); } catch { /* best-effort */ }
        };

        const initBuffers: { [trackId: number]: ArrayBuffer } = {};
        let hasInitializedAny = false;

        // Loop through all tracks to generate track-specific isolated initialization segments
        for (const track of tracks) {
            const sb = sourceBuffersRef.current[track.id];
            if (!sb) continue;

            // Clear any other track options to keep this one isolated
            for (const t of tracks) {
                try { mp4boxfile.unsetSegmentOptions(t.id); } catch {}
            }
            mp4boxfile.isFragmentationInitialized = false;

            debugAdaptiveStreaming('[AdaptiveStreaming] 📐 initSegments: generating isolated options for track id=', track.id);
            mp4boxfile.setSegmentOptions(track.id, sb, {
                nbSamples: 30,
                rapAlignement: true,
            });

            try {
                const segmentationResult = mp4boxfile.initializeSegmentation();
                if (segmentationResult && segmentationResult.buffer) {
                    initBuffers[track.id] = segmentationResult.buffer;
                    hasInitializedAny = true;
                }
            } catch (e) {
                console.warn(`[AdaptiveStreaming] 📐 Failed to generate init segment for track ${track.id}:`, e);
            }
        }

        // Now restore/set segment options for ALL active tracks together so mp4box segments them during playback
        for (const t of tracks) {
            try { mp4boxfile.unsetSegmentOptions(t.id); } catch {}
        }
        mp4boxfile.isFragmentationInitialized = false;

        for (const track of tracks) {
            const sb = sourceBuffersRef.current[track.id];
            if (sb) {
                mp4boxfile.setSegmentOptions(track.id, sb, {
                    nbSamples: 30,
                    rapAlignement: true,
                });
            }
        }

        if (!hasInitializedAny) {
            console.error('[AdaptiveStreaming] 📐 initSegments: failed to initialize any track segmentation');
            segmentationFailedRef.current = true;
            try { mp4boxfile.stop(); } catch {}
            clearSourceBuffer();
            activateNativeFallback('MP4 segmentation could not be initialized');
            return;
        }

        // Initialize multi-track segmentation state on the file
        try {
            mp4boxfile.initializeSegmentation();
        } catch (e) {
            console.error('[AdaptiveStreaming] 📐 Final initializeSegmentation crashed:', e);
            segmentationFailedRef.current = true;
            try { mp4boxfile.stop(); } catch {}
            clearSourceBuffer();
            activateNativeFallback('MP4 segmentation failed');
            return;
        }

        // Append the isolated track-specific init segments to their respective SourceBuffers
        for (const trackIdStr in initBuffers) {
            const trackId = parseInt(trackIdStr, 10);
            const buf = initBuffers[trackId];
            const sb = sourceBuffersRef.current[trackId];
            if (sb && buf) {
                if (!enqueueAppend(trackId, buf)) return;
            }
        }

        // ── mp4box.start() is REQUIRED for segmentation callbacks to fire ──
        mp4boxfile.start();
    }, [enqueueAppend, clearSourceBuffer, activateNativeFallback]);

    return { initSegments };
}
