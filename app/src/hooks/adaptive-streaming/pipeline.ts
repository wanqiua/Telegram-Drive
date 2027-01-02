import { useCallback } from 'react';
import { createFile, MP4BoxBuffer } from 'mp4box';
import type { ISOFile } from 'mp4box';
import type { VideoTrackInfo } from '../../types';
import type { Mp4BoxInternalFile } from './models';
import { debugAdaptiveStreaming, extractMoovAtom } from './container';
import type { AdaptiveStreamingRuntime } from './runtime';

/** pipeline retains the original session resource ownership. */
export function useMsePipeline(runtime: AdaptiveStreamingRuntime, options: { createSourceBuffer: (codec: string, trackId: number, isAudio: boolean) => SourceBuffer | null; startDownload: (fromOffset: number) => void; initSegments: (mp4boxfile: ISOFile) => void; activateNativeFallback: (reason: string) => void }) {
    const { mp4boxRef, mediaSourceRef, sourceBuffersRef, playerPhaseRef, discoveryPrefixRef, discoveryNextOffsetRef, discoverySuffixRef, discoverySuffixOffsetRef, segmentationFailedRef, mediaSourceOpenTimerRef, videoRef, setState } = runtime;
    const { createSourceBuffer, startDownload, initSegments, activateNativeFallback } = options;
    // ── Build MSE pipeline (shared by onReady and cache-hit paths) ───
    const buildMsePipeline = useCallback((mp4boxfile: ISOFile, tracks: VideoTrackInfo[]) => {
        debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ buildMsePipeline: creating MediaSource, videoRef.current=', !!videoRef.current);
        const ms = new MediaSource();
        mediaSourceRef.current = ms;

        if (mediaSourceOpenTimerRef.current) clearTimeout(mediaSourceOpenTimerRef.current);
        mediaSourceOpenTimerRef.current = setTimeout(() => {
            mediaSourceOpenTimerRef.current = null;
            console.error('[AdaptiveStreaming] 🏗️ MediaSource failed to open within 15s — falling back to native video');
            if (playerPhaseRef.current === 'loading') {
                activateNativeFallback('MediaSource failed to open (timeout)');
            }
        }, 15000);

        ms.addEventListener('sourceopen', () => {
            debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ sourceopen fired!');
            if (mediaSourceOpenTimerRef.current) {
                clearTimeout(mediaSourceOpenTimerRef.current);
                mediaSourceOpenTimerRef.current = null;
            }
            const videoTrack = tracks.find(t => t.type === 'video');
            debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ videoTrack:', videoTrack ? `id=${videoTrack.id} codec=${videoTrack.codec}` : 'NOT FOUND');
            if (!videoTrack?.codec) {
                console.error('[AdaptiveStreaming] 🏗️ No video codec!');
                activateNativeFallback('No supported video codec');
                return;
            }

            // ── Create a FRESH mp4boxfile for playback ───────────────
            // The scout file already consumed discovery bytes. We create a
            // brand-new file and feed it the ORIGINAL raw MP4 bytes (not a
            // generated fMP4 init segment which would crash mp4box).
            try { mp4boxfile.stop(); } catch {}
            try { mp4boxfile.flush(); } catch {}

            const playbackFile = createFile();
            mp4boxRef.current = playbackFile;

            playbackFile.onError = (_module: string, message: string) => {
                console.error('[AdaptiveStreaming] Playback mp4box error:', message);
                if (playerPhaseRef.current !== 'error') {
                    activateNativeFallback(message);
                }
            };

            // Recreate all source buffers (both video and audio if present)
            let createdCount = 0;
            for (const track of tracks) {
                if (track.codec) {
                    const isAudio = track.type === 'audio';
                    const sb = createSourceBuffer(track.codec, track.id, isAudio);
                    if (sb) {
                        sourceBuffersRef.current[track.id] = sb;
                        createdCount++;
                    }
                }
            }

            const videoSb = sourceBuffersRef.current[videoTrack.id];
            if (!videoSb) {
                activateNativeFallback('Failed to create video SourceBuffer');
                return;
            }

            const prefix = discoveryPrefixRef.current;
            const suffix = discoverySuffixRef.current;
            const suffixOffset = discoverySuffixOffsetRef.current;
            const isMoovInTail = suffix !== null;

            // Must have at least one data source to proceed
            if (!prefix && !suffix) {
                console.error('[AdaptiveStreaming] 🏗️ No discovery data — falling back to native video');
                activateNativeFallback('Missing discovery data');
                return;
            }

            // Set onReady BEFORE feeding data — mp4box may fire it synchronously
            // during appendBuffer, so the callback must be registered first.
            playbackFile.onReady = () => {
                debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ fresh file onReady — setting up segmentation');
                // Patch missing mehd on the *playback* file (the scout file
                // was patched earlier, but this is a fresh mp4box instance
                // with its own moov parsed from the discovery bytes).
                const pbMoov: Mp4BoxInternalFile['moov'] = playbackFile.moov;
                if (pbMoov?.mvex && !pbMoov.mvex.mehd) {
                    debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ Patching missing mehd on playback file');
                    pbMoov.mvex.mehd = { fragment_duration: 0 };
                }
                initSegments(playbackFile);
                // If initSegments triggered fallback (e.g. initializeSegmentation crash),
                // don't start the download — native <video> will handle playback.
                if (segmentationFailedRef.current) {
                    console.warn('[AdaptiveStreaming] 🏗️ segmentation failed — skipping startDownload');
                    return;
                }
                playerPhaseRef.current = 'playing';
                setState(s => ({ ...s, phase: 'playing' }));
                // For moov-at-end: resume from byte 0 to fill contiguously.
                // For moov-in-header: resume from where the prefix ended.
                const resumeOffset = isMoovInTail ? 0 : (discoveryNextOffsetRef.current || (prefix?.byteLength ?? 0));
                debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ starting download from offset=', resumeOffset, 'isMoovInTail=', isMoovInTail);
                startDownload(resumeOffset);
            };

            if (isMoovInTail) {
                // ── Moov-at-end: extract ONLY the moov atom from suffix ──
                // Feeding the entire suffix (which includes mid-mdat media bytes) at a
                // non-contiguous offset triggers mp4box parsing errors like:
                //   "Invalid data found while parsing box of type 't] X'"
                // on platforms with different WebView fetch behavior (e.g. Windows).
                const moovAtom = extractMoovAtom(suffix, suffixOffset);
                if (moovAtom) {
                    debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ moov-at-end: feeding moov atom at offset', moovAtom.moovOffset, 'size', moovAtom.moovData.byteLength);
                    playbackFile.appendBuffer(MP4BoxBuffer.fromArrayBuffer(moovAtom.moovData, moovAtom.moovOffset));
                } else {
                    // Never feed an unaligned tail into MP4Box. Native playback
                    // can issue its own byte ranges without parsing media payload
                    // as container metadata.
                    activateNativeFallback('The MP4 movie metadata could not be isolated safely');
                    return;
                }
                discoverySuffixRef.current = null;
            } else if (prefix) {
                // ── Moov-in-header: feed contiguous prefix bytes ──────
                debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ feeding', prefix.byteLength, 'original bytes at offset 0');
                playbackFile.appendBuffer(MP4BoxBuffer.fromArrayBuffer(prefix.slice(0), 0));
            }

            discoveryPrefixRef.current = null; // free memory
        });

        ms.addEventListener('sourceended', () => {
            playerPhaseRef.current = 'ended';
            setState(s => ({ ...s, phase: 'ended' }));
        });

        if (videoRef.current) {
            videoRef.current.src = URL.createObjectURL(ms);
            // Listen for native video ended event — download completion ≠ playback done
            videoRef.current.addEventListener('ended', () => {
                if (playerPhaseRef.current !== 'error') {
                    playerPhaseRef.current = 'ended';
                    setState(s => ({ ...s, phase: 'ended' }));
                }
            });
            debugAdaptiveStreaming('[AdaptiveStreaming] 🏗️ MediaSource blob URL set on video element');
        } else {
            console.error('[AdaptiveStreaming] 🏗️ videoRef.current is NULL — cannot set MediaSource src!');
        }
    }, [createSourceBuffer, startDownload, initSegments, activateNativeFallback]);

    return { buildMsePipeline };
}
