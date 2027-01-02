import { useCallback } from 'react';
import type { ISOFile } from 'mp4box';
import { SEEK_DEBOUNCE_MS } from './container';
import type { AdaptiveStreamingRuntime } from './runtime';

/** seek retains the original session resource ownership. */
export function useMseSeek(runtime: AdaptiveStreamingRuntime, options: { abortFetch: () => void; clearSourceBuffer: () => void; createSourceBuffer: (codec: string, trackId: number, isAudio: boolean) => SourceBuffer | null; initSegments: (mp4boxfile: ISOFile) => void; startDownload: (fromOffset: number) => void }) {
    const { mp4boxRef, mediaSourceRef, sourceBuffersRef, playerPhaseRef, isSeekingRef, pendingSeekTimeRef, tracksRef, videoRef, setState } = runtime;
    const { abortFetch, clearSourceBuffer, createSourceBuffer, initSegments, startDownload } = options;
    // ── Seek ─────────────────────────────────────────────────────────
    const seek = useCallback((time: number) => {
        const mp4boxfile = mp4boxRef.current;
        const ms = mediaSourceRef.current;
        if (!mp4boxfile || !ms || ms.readyState !== 'open') return;

        pendingSeekTimeRef.current = time;
        if (isSeekingRef.current) return;
        isSeekingRef.current = true;
        playerPhaseRef.current = 'seeking';
        setState(s => ({ ...s, phase: 'seeking' }));

        setTimeout(() => {
            const targetTime = pendingSeekTimeRef.current;
            if (targetTime === null) { isSeekingRef.current = false; return; }
            pendingSeekTimeRef.current = null;

            abortFetch();

            // Unset old segment options before clearing buffer to prevent stale refs
            for (const track of tracksRef.current) {
                try { mp4boxfile.unsetSegmentOptions(track.id); } catch { /* ignore */ }
            }

            clearSourceBuffer();
            const seekInfo = mp4boxfile.seek(targetTime, true);

            // Recreate all source buffers
            for (const track of tracksRef.current) {
                if (track.codec) {
                    const isAudio = track.type === 'audio';
                    const sb = createSourceBuffer(track.codec, track.id, isAudio);
                    if (sb) {
                        sourceBuffersRef.current[track.id] = sb;
                    }
                }
            }

            initSegments(mp4boxfile);

            if (videoRef.current) videoRef.current.currentTime = seekInfo.time;
            startDownload(seekInfo.offset);
            playerPhaseRef.current = 'playing';
            setState(s => ({ ...s, phase: 'playing' }));
            isSeekingRef.current = false;
        }, SEEK_DEBOUNCE_MS);
    }, [abortFetch, clearSourceBuffer, createSourceBuffer, initSegments, startDownload]);

    return { seek };
}
