import { useCallback, useRef } from 'react';
import { getErrorName } from './container';
import { APPEND_QUEUE_HIGH_BYTES, APPEND_QUEUE_LOW_BYTES, APPEND_QUEUE_MAX_BYTES, BUFFER_AHEAD_HIGH_SECONDS, BUFFER_AHEAD_LOW_SECONDS, bufferedAhead, queuedBytes, waitWithAbort } from './flow';
import type { AdaptiveStreamingRuntime } from './runtime';

/** FIFO append admission, bounded buffering and cancellation share one session. */
export function useMseBuffers(runtime: AdaptiveStreamingRuntime, activateNativeFallback: (reason: string) => void) {
    const { mediaSourceRef, sourceBuffersRef, appendQueuesRef, segmentationFailedRef, videoRef } = runtime;
    const retries = useRef(new WeakMap<ArrayBuffer, number>());
    const retryTimers = useRef(new Map<number, ReturnType<typeof setTimeout>>());
    const clearRetry = useCallback((trackId: number) => {
        const timer = retryTimers.current.get(trackId);
        if (timer !== undefined) clearTimeout(timer);
        retryTimers.current.delete(trackId);
    }, []);
    const stopMse = useCallback((reason: string) => {
        if (segmentationFailedRef.current) return;
        segmentationFailedRef.current = true;
        for (const timer of retryTimers.current.values()) clearTimeout(timer);
        retryTimers.current.clear();
        activateNativeFallback(reason);
    }, [activateNativeFallback]);

    const drainAppendQueue = useCallback((trackId: number) => {
        const sb = sourceBuffersRef.current[trackId];
        const queue = appendQueuesRef.current[trackId];
        if (!sb || sb.updating || !queue?.length || segmentationFailedRef.current || mediaSourceRef.current?.readyState !== 'open') return;
        clearRetry(trackId);
        const buffer = queue[0];
        try {
            sb.appendBuffer(buffer);
            queue.shift();
            retries.current.delete(buffer);
        } catch (error: unknown) {
            if (getErrorName(error) !== 'QuotaExceededError') { stopMse('Media buffer append failed'); return; }
            const attempts = (retries.current.get(buffer) ?? 0) + 1;
            retries.current.set(buffer, attempts);
            if (attempts >= 3) { stopMse('Media buffer could not admit the next segment'); return; }
            // Keep the current frame and a 30 second back buffer. A successful
            // removal produces updateend, which retries the same FIFO head.
            const cutoff = (videoRef.current?.currentTime ?? 0) - BUFFER_AHEAD_LOW_SECONDS;
            if (cutoff > 0 && sb.buffered.length && sb.buffered.start(0) < cutoff) {
                try { sb.remove(0, cutoff); return; } catch { /* retry without discarding data */ }
            }
            retryTimers.current.set(trackId, setTimeout(() => {
                retryTimers.current.delete(trackId);
                if (sourceBuffersRef.current[trackId] === sb) drainAppendQueue(trackId);
            }, 250));
        }
    }, [clearRetry, stopMse]);

    const enqueueAppend = useCallback((trackId: number, buffer: ArrayBuffer) => {
        if (segmentationFailedRef.current) return false;
        if (queuedBytes(appendQueuesRef.current) + buffer.byteLength > APPEND_QUEUE_MAX_BYTES) { stopMse('Media append queue reached its bounded capacity'); return false; }
        const queue = appendQueuesRef.current[trackId] ?? (appendQueuesRef.current[trackId] = []);
        queue.push(buffer);
        drainAppendQueue(trackId);
        return !segmentationFailedRef.current;
    }, [drainAppendQueue, stopMse]);

    const waitForBufferRoom = useCallback(async (signal: AbortSignal) => {
        let blocked = false;
        while (!signal.aborted) {
            if (segmentationFailedRef.current) throw new DOMException('Media session ended', 'AbortError');
            const video = videoRef.current;
            const ahead = bufferedAhead(video);
            const bytes = queuedBytes(appendQueuesRef.current);
            const paused = Boolean(video?.paused && video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA && ahead >= 5);
            if (!blocked && !paused && ahead < BUFFER_AHEAD_HIGH_SECONDS && bytes < APPEND_QUEUE_HIGH_BYTES) return;
            blocked = true;
            if (!paused && ahead <= BUFFER_AHEAD_LOW_SECONDS && bytes <= APPEND_QUEUE_LOW_BYTES) return;
            await waitWithAbort(250, signal);
        }
        throw new DOMException('Media read cancelled', 'AbortError');
    }, []);

    const clearSourceBuffer = useCallback(() => {
        for (const timer of retryTimers.current.values()) clearTimeout(timer);
        retryTimers.current.clear();
        retries.current = new WeakMap();
        const ms = mediaSourceRef.current;
        if (ms && ms.readyState === 'open') {
            for (const idStr in sourceBuffersRef.current) {
                const sb = sourceBuffersRef.current[Number(idStr)];
                if (!sb) continue;
                try { sb.abort(); } catch { /* already ended */ }
                if (sb.updating) sb.addEventListener('updateend', () => { try { ms.removeSourceBuffer(sb); } catch { /* removed */ } }, { once: true });
                else { try { ms.removeSourceBuffer(sb); } catch { /* removed */ } }
            }
        }
        sourceBuffersRef.current = {};
        appendQueuesRef.current = {};
    }, []);

    const createSourceBuffer = useCallback((codec: string, trackId: number, isAudio: boolean): SourceBuffer | null => {
        const ms = mediaSourceRef.current;
        if (!ms || ms.readyState !== 'open') return null;
        try {
            const container = isAudio ? 'audio/mp4' : 'video/mp4';
            const mimeType = codec.includes('/') ? codec : `${container}; codecs="${codec}"`;
            const sb = ms.addSourceBuffer(mimeType);
            sb.addEventListener('updateend', () => { if (sourceBuffersRef.current[trackId] === sb) drainAppendQueue(trackId); });
            sb.addEventListener('error', () => { if (sourceBuffersRef.current[trackId] === sb) stopMse('Media SourceBuffer failed'); });
            return sb;
        } catch {
            return null;
        }
    }, [drainAppendQueue, stopMse]);

    return { drainAppendQueue, enqueueAppend, waitForBufferRoom, clearSourceBuffer, createSourceBuffer };
}
