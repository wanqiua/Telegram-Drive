import { useCallback } from 'react';
import { MP4BoxBuffer } from 'mp4box';
import { debugAdaptiveStreaming, getErrorName, SPEED_WINDOW_MS } from './container';
import { waitWithAbort, withReadDeadline } from './flow';
import type { AdaptiveStreamingRuntime } from './runtime';

/** Byte offsets describe the actual HTTP data, not the parser's preferred seek. */
export function useProgressiveDownload(runtime: AdaptiveStreamingRuntime, options: { streamUrl: string; abortFetch: () => void; activateNativeFallback: (reason: string) => void; waitForBufferRoom: (signal: AbortSignal) => Promise<void> }) {
    const { mp4boxRef, abortRef, fetchOffsetRef, totalFetchedRef, throttleBpsRef, playerPhaseRef, speedSamplesRef, fileSizeRef, videoRef, setState } = runtime;
    const { streamUrl, abortFetch, activateNativeFallback, waitForBufferRoom } = options;
    const startDownload = useCallback((fromOffset: number) => {
        if (!streamUrl || !mp4boxRef.current) return;
        abortFetch();
        const mp4boxfile = mp4boxRef.current;
        const controller = new AbortController();
        abortRef.current = controller;
        fetchOffsetRef.current = fromOffset;
        const current = () => abortRef.current === controller && mp4boxRef.current === mp4boxfile;

        void (async () => {
            let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
            let completed = false;
            try {
                const response = await withReadDeadline(fetch(streamUrl, { headers: { Range: `bytes=${fromOffset}-` }, signal: controller.signal }), controller, () => videoRef.current);
                if (!current() || controller.signal.aborted) return;
                if (!response.ok || !response.body) throw new Error('Media stream request failed');
                let expectedBytes: number;
                let totalBytes: number;
                if (response.status === 206) {
                    const range = /^bytes (\d+)-(\d+)\/(\d+)$/u.exec(response.headers.get('content-range') ?? '');
                    if (!range) throw new Error('Media stream returned no valid byte range');
                    const start = Number(range[1]), end = Number(range[2]), total = Number(range[3]);
                    if (![start, end, total].every(Number.isSafeInteger) || start !== fromOffset || end < start || end >= total || end !== total - 1) throw new Error('Media stream returned a different byte range');
                    expectedBytes = end - start + 1; totalBytes = total;
                } else {
                    if (response.status !== 200 || fromOffset !== 0) throw new Error('Media stream did not honor the requested byte offset');
                    totalBytes = Number(response.headers.get('content-length'));
                    if (!Number.isSafeInteger(totalBytes) || totalBytes <= 0) throw new Error('Media stream returned no valid length');
                    expectedBytes = totalBytes;
                }
                const declaredLength = response.headers.get('content-length');
                if (declaredLength !== null && Number(declaredLength) !== expectedBytes) throw new Error('Media stream length disagrees with its byte range');
                if (fileSizeRef.current !== 0 && fileSizeRef.current !== totalBytes) throw new Error('Media source size changed');
                fileSizeRef.current = totalBytes;
                reader = response.body.getReader();
                const downloadStartTime = performance.now();
                totalFetchedRef.current = 0; speedSamplesRef.current = [];
                let received = 0;
                while (current() && !controller.signal.aborted) {
                    await waitForBufferRoom(controller.signal);
                    const { done, value } = await withReadDeadline(reader.read(), controller, () => videoRef.current);
                    if (done) { completed = true; break; }
                    if (!current() || controller.signal.aborted) return;
                    if (!value.byteLength) continue;
                    received += value.byteLength;
                    if (received > expectedBytes) throw new Error('Media stream exceeded its declared byte range');
                    const chunk = value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength);
                    totalFetchedRef.current += value.byteLength;
                    const throttle = throttleBpsRef.current;
                    if (throttle > 0) {
                        const wait = totalFetchedRef.current / throttle * 1000 - (performance.now() - downloadStartTime);
                        if (wait > 0) await waitWithAbort(wait, controller.signal);
                    }
                    if (!current() || controller.signal.aborted) return;
                    const fileStart = fromOffset + received - value.byteLength;
                    mp4boxfile.appendBuffer(MP4BoxBuffer.fromArrayBuffer(chunk, fileStart));
                    fetchOffsetRef.current = fileStart + value.byteLength;
                    if (playerPhaseRef.current === 'loading') setState(state => ({ ...state, loadProgress: Math.min(99, Math.round(fetchOffsetRef.current / totalBytes * 100)) }));
                    const now = performance.now();
                    speedSamplesRef.current.push({ time: now, bytes: value.byteLength });
                    speedSamplesRef.current = speedSamplesRef.current.filter(sample => now - sample.time < SPEED_WINDOW_MS);
                }
                if (!current() || controller.signal.aborted) return;
                if (!completed || received !== expectedBytes) throw new Error('Media stream ended before its declared byte range');
                if (playerPhaseRef.current !== 'seeking' && playerPhaseRef.current !== 'error') {
                    try { mp4boxfile.flush(); } catch { /* final parser callbacks decide fallback */ }
                    debugAdaptiveStreaming('[AdaptiveStreaming] download completed with verified byte range');
                    setState(state => ({ ...state, loadProgress: 100 }));
                }
            } catch (error: unknown) {
                if (!current() || getErrorName(error) === 'AbortError') return;
                console.warn('[AdaptiveStreaming] Media read failed:', error);
                if (playerPhaseRef.current !== 'error') activateNativeFallback(String(error));
            } finally {
                if (!completed) { controller.abort(); if (reader) await reader.cancel().catch(() => undefined); }
                reader?.releaseLock();
                if (abortRef.current === controller) abortRef.current = null;
            }
        })();
    }, [streamUrl, abortFetch, activateNativeFallback, waitForBufferRoom]);
    return { startDownload };
}
