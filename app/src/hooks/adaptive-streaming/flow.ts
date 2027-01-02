/** MSE read limits and abortable waits belong to the active media session. */
export const BUFFER_AHEAD_HIGH_SECONDS = 60;
export const BUFFER_AHEAD_LOW_SECONDS = 30;
export const APPEND_QUEUE_HIGH_BYTES = 8 * 1024 * 1024;
export const APPEND_QUEUE_LOW_BYTES = 4 * 1024 * 1024;
export const APPEND_QUEUE_MAX_BYTES = 32 * 1024 * 1024;
const READ_IDLE_TIMEOUT_MS = 15_000;

export function bufferedAhead(media: HTMLMediaElement | null): number {
    if (!media) return 0;
    const time = media.currentTime;
    for (let index = 0; index < media.buffered.length; index++) {
        if (media.buffered.start(index) <= time + 0.05 && media.buffered.end(index) > time) {
            return Math.max(0, media.buffered.end(index) - time);
        }
    }
    return 0;
}

export function queuedBytes(queues: Record<number, ArrayBuffer[]>): number {
    return Object.values(queues).reduce((bytes, queue) => bytes + queue.reduce((sum, buffer) => sum + buffer.byteLength, 0), 0);
}

export function waitWithAbort(milliseconds: number, signal: AbortSignal): Promise<void> {
    return new Promise((resolve, reject) => {
        if (signal.aborted) { reject(new DOMException('Media read cancelled', 'AbortError')); return; }
        const finish = () => { signal.removeEventListener('abort', abort); resolve(); };
        const timer = setTimeout(finish, milliseconds);
        const abort = () => { clearTimeout(timer); signal.removeEventListener('abort', abort); reject(new DOMException('Media read cancelled', 'AbortError')); };
        signal.addEventListener('abort', abort, { once: true });
    });
}

/** Only a pending network operation is timed; buffer/throttle waits are outside. */
export function withReadDeadline<T>(operation: Promise<T>, controller: AbortController, media: () => HTMLMediaElement | null): Promise<T> {
    return new Promise((resolve, reject) => {
        const signal = controller.signal;
        if (signal.aborted) { reject(new DOMException('Media read cancelled', 'AbortError')); return; }
        let settled = false;
        let activeSince = Date.now();
        const finish = (complete: () => void) => {
            if (settled) return;
            settled = true; clearInterval(timer); signal.removeEventListener('abort', abort); complete();
        };
        const abort = () => finish(() => reject(new DOMException('Media read cancelled', 'AbortError')));
        const timer = setInterval(() => {
            const video = media();
            if (video?.paused && video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA) { activeSince = Date.now(); return; }
            if (Date.now() - activeSince < READ_IDLE_TIMEOUT_MS) return;
            finish(() => reject(new Error('Media stream made no byte progress')));
            controller.abort();
        }, 250);
        signal.addEventListener('abort', abort, { once: true });
        operation.then(value => finish(() => resolve(value)), reason => finish(() => reject(reason)));
    });
}
