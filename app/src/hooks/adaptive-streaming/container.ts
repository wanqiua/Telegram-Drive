export function debugAdaptiveStreaming(...args: unknown[]): void {
    if (import.meta.env.DEV) console.debug(...args);
}

export function getErrorName(error: unknown): string | undefined {
    if (typeof error !== 'object' || error === null || !('name' in error)) return undefined;
    return typeof error.name === 'string' ? error.name : undefined;
}
const FALLBACK_EXTENSIONS = ['webm', 'ogg', 'mov', 'mkv', 'avi'];
export const SPEED_WINDOW_MS = 3000;
export const SPEED_CHECK_INTERVAL_MS = 2000;
export const SEEK_DEBOUNCE_MS = 300;
export const MOOV_DISCOVERY_BYTES = 131072;   // 128KB — covers ftyp + moov for most files
export const MOOV_RETRY_BYTES = 524288;       // 512KB — retry with larger range before tail lookup
export const MOOV_TAIL_BYTES = 524288;        // 512KB — tail fetch for moov-at-end files
export const MOOV_FALLBACK_TIMEOUT_MS = 3000;
const PROGRESSIVE_CACHE_WARM_BYTES = 3145728; // 3MB — pre-warm HTTP cache for native <video> moov discovery

// When a progressive (non-fragmented) MP4 is detected and we fall back to
// native <video>, the native player must make a Range request to the end
// of the file to find the moov atom. This round-trip through the backend
// to Telegram is slow, causing buffering delays on large files.
//
// By pre-fetching the tail ourselves before triggering the fallback, we
// populate the browser's HTTP cache. When the native player requests the
// same range moments later, it's a cache hit and playback initializes
// almost instantly.
export function warmProgressiveMoovCache(streamUrl: string, fileSize: number): void {
    const warmBytes = Math.min(PROGRESSIVE_CACHE_WARM_BYTES, fileSize);
    const tailStart = Math.max(0, fileSize - warmBytes);

    debugAdaptiveStreaming('[AdaptiveStreaming] 🔥 warmProgressiveMoovCache: pre-fetching last', warmBytes, 'bytes from offset', tailStart);

    fetch(streamUrl, {
        headers: { Range: `bytes=${tailStart}-` },
        // This request exists only to populate the browser cache before the
        // native video element asks for the same tail range.
        cache: 'default',
    }).then(() => {
        debugAdaptiveStreaming('[AdaptiveStreaming] 🔥 warmProgressiveMoovCache: cache warmed successfully');
    }).catch(() => {
        // Native playback can still perform its own range request.
    });
}

// Scans for the 'moov' box fourcc, validates its size, and returns
// the isolated box data with its absolute file offset. Used for
// moov-at-end files to avoid feeding non-contiguous mdat fragments
// that cause mp4box parsing errors on Windows WebView2.
const MAX_MOOV_BOX_BYTES = 64 * 1024 * 1024;

function readBoxSize(
    view: DataView,
    offset: number,
    limit: number,
): { size: number; headerSize: number } | null {
    if (offset < 0 || offset + 8 > limit) return null;

    const size32 = view.getUint32(offset);
    if (size32 === 0) return { size: limit - offset, headerSize: 8 };
    if (size32 !== 1) {
        return size32 >= 8 ? { size: size32, headerSize: 8 } : null;
    }

    if (offset + 16 > limit) return null;
    const size64 = view.getBigUint64(offset + 8);
    if (size64 > BigInt(Number.MAX_SAFE_INTEGER)) return null;
    const size = Number(size64);
    return size >= 16 ? { size, headerSize: 16 } : null;
}

function boxTypeAt(view: DataView, offset: number): string {
    return String.fromCharCode(
        view.getUint8(offset + 4),
        view.getUint8(offset + 5),
        view.getUint8(offset + 6),
        view.getUint8(offset + 7),
    );
}

function hasMovieHeaderChild(view: DataView, start: number, end: number): boolean {
    let childOffset = start;
    while (childOffset + 8 <= end) {
        const child = readBoxSize(view, childOffset, end);
        if (!child || childOffset + child.size > end) return false;
        if (boxTypeAt(view, childOffset) === 'mvhd') return true;
        childOffset += child.size;
    }
    return false;
}

export function extractMoovAtom(
    data: ArrayBuffer,
    dataOffset: number,
): { moovData: ArrayBuffer; moovOffset: number } | null {
    const view = new DataView(data);
    // A suffix range normally starts in the middle of mdat payload, so it is
    // not box-aligned. Search byte-by-byte for a candidate type instead of
    // interpreting arbitrary media bytes as box sizes and jumping through them.
    for (let typeOffset = 4; typeOffset + 4 <= data.byteLength; typeOffset++) {
        if (
            view.getUint8(typeOffset) !== 0x6d ||
            view.getUint8(typeOffset + 1) !== 0x6f ||
            view.getUint8(typeOffset + 2) !== 0x6f ||
            view.getUint8(typeOffset + 3) !== 0x76
        ) {
            continue;
        }

        const boxOffset = typeOffset - 4;
        const box = readBoxSize(view, boxOffset, data.byteLength);
        if (!box || box.size > MAX_MOOV_BOX_BYTES || boxOffset + box.size > data.byteLength) {
            continue;
        }
        if (!hasMovieHeaderChild(view, boxOffset + box.headerSize, boxOffset + box.size)) {
            continue;
        }

        return {
            moovData: data.slice(boxOffset, boxOffset + box.size),
            moovOffset: dataOffset + boxOffset,
        };
    }
    return null;
}

export function isMp4File(name: string): boolean {
    return name.toLowerCase().endsWith('.mp4');
}

export function shouldUseFallback(name: string): boolean {
    const lower = name.toLowerCase();
    return FALLBACK_EXTENSIONS.some(ext => lower.endsWith(`.${ext}`));
}

export function mseSupported(): boolean {
    return typeof MediaSource !== 'undefined' && MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E,mp4a.40.2"');
}
