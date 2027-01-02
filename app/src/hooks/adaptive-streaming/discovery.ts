import { useCallback } from 'react';
import { MP4BoxBuffer } from 'mp4box';
import type { ISOFile } from 'mp4box';
import { debugAdaptiveStreaming, getErrorName, MOOV_DISCOVERY_BYTES, MOOV_RETRY_BYTES, MOOV_TAIL_BYTES, extractMoovAtom } from './container';
import type { AdaptiveStreamingRuntime } from './runtime';

/** discovery retains the original session resource ownership. */
export function useMoovDiscovery(runtime: AdaptiveStreamingRuntime, options: { streamUrl: string }) {
    const { fileSizeRef, onReadyCalledRef, moovEndOffsetRef, discoveryPrefixRef, discoveryNextOffsetRef, discoverySuffixRef, discoverySuffixOffsetRef } = runtime;
    const { streamUrl } = options;
    // ── Quick moov discovery: fetch first 128KB to trigger onReady fast ──
    const discoverMoov = useCallback(async (mp4boxfile: ISOFile, signal: AbortSignal) => {
        debugAdaptiveStreaming('[AdaptiveStreaming] 🔍 discoverMoov: fetching first 128KB...');
        try {
            const resp = await fetch(streamUrl, {
                headers: { Range: `bytes=0-${MOOV_DISCOVERY_BYTES - 1}` },
                signal,
            });
            debugAdaptiveStreaming('[AdaptiveStreaming] 🔍 discoverMoov: response status=', resp.status, 'ok=', resp.ok);
            if (!resp.ok || !resp.body || signal.aborted) return;

            // Extract file size from Content-Range header
            if (fileSizeRef.current === 0) {
                const cr = resp.headers.get('content-range');
                if (cr) {
                    const m = cr.match(/\/(\d+)/);
                    if (m) fileSizeRef.current = parseInt(m[1], 10);
                }
                if (fileSizeRef.current === 0) {
                    const cl = resp.headers.get('content-length');
                    if (cl) fileSizeRef.current = parseInt(cl, 10);
                }
            }

            const data = await resp.arrayBuffer();
            if (signal.aborted || onReadyCalledRef.current) return;

            debugAdaptiveStreaming('[AdaptiveStreaming] 🔍 discoverMoov: got', data.byteLength, 'bytes, feeding to mp4box...');
            const mp4boxBuffer = MP4BoxBuffer.fromArrayBuffer(data, 0);
            const nextOffset = mp4boxfile.appendBuffer(mp4boxBuffer);
            debugAdaptiveStreaming('[AdaptiveStreaming] 🔍 discoverMoov: mp4box nextOffset=', nextOffset);
            moovEndOffsetRef.current = nextOffset > 0 ? nextOffset : MOOV_DISCOVERY_BYTES;
            // Save original bytes for the fresh playback file
            discoveryPrefixRef.current = data.slice(0);
            discoveryNextOffsetRef.current = nextOffset || data.byteLength;
        } catch (error: unknown) {
            if (getErrorName(error) !== 'AbortError') {
                console.warn('[AdaptiveStreaming] Moov discovery error:', error);
            }
        }
    }, [streamUrl]);

    // ── Retry moov discovery: extend to 512KB when first 128KB fails ──
    const discoverMoovRetry = useCallback(async (mp4boxfile: ISOFile, signal: AbortSignal) => {
        debugAdaptiveStreaming('[AdaptiveStreaming] 🔄 discoverMoovRetry: extending range from 128KB to 512KB...');
        if (fileSizeRef.current > 0 && fileSizeRef.current <= MOOV_DISCOVERY_BYTES) {
            debugAdaptiveStreaming('[AdaptiveStreaming] 🔄 discoverMoovRetry: file too small for retry, skipping');
            return;
        }
        try {
            const resp = await fetch(streamUrl, {
                headers: { Range: `bytes=${MOOV_DISCOVERY_BYTES}-${MOOV_RETRY_BYTES - 1}` },
                signal,
            });
            debugAdaptiveStreaming('[AdaptiveStreaming] 🔄 discoverMoovRetry: response status=', resp.status, 'ok=', resp.ok);
            if (!resp.ok || signal.aborted || onReadyCalledRef.current) return;

            const data = await resp.arrayBuffer();
            if (signal.aborted || onReadyCalledRef.current) return;

            debugAdaptiveStreaming('[AdaptiveStreaming] 🔄 discoverMoovRetry: got', data.byteLength, 'gap bytes, feeding to mp4box at offset', MOOV_DISCOVERY_BYTES);
            const mp4boxBuffer = MP4BoxBuffer.fromArrayBuffer(data, MOOV_DISCOVERY_BYTES);
            mp4boxfile.appendBuffer(mp4boxBuffer);

            // Extend discovery prefix: combine old 128KB + gap data → full 512KB range
            const oldPrefix = discoveryPrefixRef.current;
            if (oldPrefix) {
                const combined = new Uint8Array(MOOV_DISCOVERY_BYTES + data.byteLength);
                combined.set(new Uint8Array(oldPrefix), 0);
                combined.set(new Uint8Array(data), MOOV_DISCOVERY_BYTES);
                discoveryPrefixRef.current = combined.buffer;
            }
            discoveryNextOffsetRef.current = MOOV_RETRY_BYTES;
        } catch (error: unknown) {
            if (getErrorName(error) !== 'AbortError') {
                console.warn('[AdaptiveStreaming] Moov retry error:', error);
            }
        }
    }, [streamUrl]);

    // ── Tail moov discovery: fetch last 512KB to find moov-at-end ───
    const discoverMoovTail = useCallback(async (mp4boxfile: ISOFile, signal: AbortSignal) => {
        debugAdaptiveStreaming('[AdaptiveStreaming] 🦊 discoverMoovTail: fileSize=', fileSizeRef.current);
        if (fileSizeRef.current <= MOOV_DISCOVERY_BYTES + MOOV_TAIL_BYTES) {
            debugAdaptiveStreaming('[AdaptiveStreaming] 🦊 discoverMoovTail: file too small, skipping');
            return;
        }
        try {
            const tailStart = Math.max(0, fileSizeRef.current - MOOV_TAIL_BYTES);
            debugAdaptiveStreaming('[AdaptiveStreaming] 🦊 discoverMoovTail: fetching bytes', tailStart, '- end');
            const resp = await fetch(streamUrl, {
                headers: { Range: `bytes=${tailStart}-` },
                signal,
            });
            debugAdaptiveStreaming('[AdaptiveStreaming] 🦊 discoverMoovTail: response status=', resp.status, 'ok=', resp.ok);
            if (!resp.ok || !resp.body || signal.aborted || onReadyCalledRef.current) return;

            const data = await resp.arrayBuffer();
            if (signal.aborted || onReadyCalledRef.current) return;

            const moovAtom = extractMoovAtom(data, tailStart);
            if (!moovAtom) {
                console.warn('[AdaptiveStreaming] 🦊 discoverMoovTail: no complete, validated moov box found');
                return;
            }

            debugAdaptiveStreaming('[AdaptiveStreaming] 🦊 discoverMoovTail: feeding isolated moov at offset', moovAtom.moovOffset, 'size', moovAtom.moovData.byteLength);
            // Store discovery state before appendBuffer because MP4Box may invoke
            // onReady synchronously from inside appendBuffer.
            discoverySuffixRef.current = moovAtom.moovData.slice(0);
            discoverySuffixOffsetRef.current = moovAtom.moovOffset;
            moovEndOffsetRef.current = 0;
            mp4boxfile.appendBuffer(MP4BoxBuffer.fromArrayBuffer(moovAtom.moovData, moovAtom.moovOffset));
        } catch (error: unknown) {
            if (getErrorName(error) !== 'AbortError') {
                console.warn('[AdaptiveStreaming] Moov tail discovery error:', error);
            }
        }
    }, [streamUrl]);

    return { discoverMoov, discoverMoovRetry, discoverMoovTail };
}
