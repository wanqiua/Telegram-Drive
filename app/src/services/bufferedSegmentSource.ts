import type { DataStream, ISOFile } from 'mp4box';
import { extractMoovAtom } from '../hooks/adaptive-streaming/container';
import { waitWithAbort } from '../hooks/adaptive-streaming/flow';

const READ_BYTES = 512 * 1024;
const METADATA_BYTES = 4 * 1024 * 1024;
const MIN_BACKGROUND_BYTES = 16 * 1024 * 1024;
const MAX_BACKGROUND_BYTES = 32 * 1024 * 1024;
const QUEUE_BYTES = 16 * 1024 * 1024;
const READ_TIMEOUT_MS = 15_000;
type Failure = 'unsupported' | 'network' | 'integrity';

function hasLeadingMoovHeader(buffer: ArrayBuffer): boolean {
    const view = new DataView(buffer);
    let cursor = 0;
    while (cursor + 8 <= view.byteLength) {
        const rawSize = view.getUint32(cursor, false);
        const boxType = String.fromCharCode(
            view.getUint8(cursor + 4),
            view.getUint8(cursor + 5),
            view.getUint8(cursor + 6),
            view.getUint8(cursor + 7),
        );
        if (boxType === 'moov') return true;
        if (boxType === 'mdat') return false;
        let boxSize = rawSize;
        if (rawSize === 1 && cursor + 16 <= view.byteLength) {
            const high = view.getUint32(cursor + 8, false);
            const low = view.getUint32(cursor + 12, false);
            boxSize = high * 4294967296 + low;
        }
        if (boxSize < 8 || !Number.isFinite(boxSize)) return false;
        cursor += boxSize;
    }
    return false;
}
interface Options {
    size: number; duration: number; bufferSeconds?: () => number; canReadBackground: () => boolean;
    onRead?: (bytes: number, seconds: number) => void; onProgress: () => void; onFailure: (kind: Failure) => void;
}

/** A retained next-slot MSE source. Reads are finite ranges, never a full-file preload. */
export function bufferedSegmentSource(media: HTMLMediaElement, url: string, options: Options) {
    const controller = new AbortController();
    const signal = controller.signal;
    let active = false, disposed = false, offset = 0, fetched = 0, seekVersion = 0, eof = false;
    let requestedSeek: number | null = null;
    let parser: ISOFile | undefined, source: MediaSource | undefined, buffer: SourceBuffer | undefined;
    let newSegmentStream: (() => DataStream) | undefined;
    let objectUrl = '', readController: AbortController | undefined;
    const queue: ArrayBuffer[] = [];
    let queued = 0, appendFailures = 0;
    const backgroundTarget = () => Math.min(30, Math.max(12, options.bufferSeconds?.() ?? 12));
    const backgroundBudget = () => Math.min(MAX_BACKGROUND_BYTES, Math.max(MIN_BACKGROUND_BYTES,
        options.size / Math.max(1, options.duration) * backgroundTarget() * 1.25 + METADATA_BYTES + READ_BYTES));
    const fail = (kind: Failure) => {
        if (disposed) return;
        disposed = true; controller.abort(); readController?.abort(); queue.length = 0; queued = 0;
        try { parser?.stop(); } catch { /* already stopped */ }
        console.warn('[SegmentBuffer] Source stopped', { kind, active, offset, fetched, queued, eof, readyState: media.readyState, mediaError: media.error?.code ?? null });
        options.onFailure(kind);
    };
    const ahead = () => {
        for (let index = 0; index < media.buffered.length; index++) if (media.buffered.start(index) <= media.currentTime + 0.01 && media.buffered.end(index) > media.currentTime) return media.buffered.end(index) - media.currentTime;
        return 0;
    };
    const admission = async () => {
        while (!signal.aborted && !active && !options.canReadBackground()) await waitWithAbort(250, signal);
        if (signal.aborted) throw new DOMException('Cancelled', 'AbortError');
    };
    const readRange = async (start: number, bytes: number): Promise<ArrayBuffer> => {
        await admission();
        if (signal.aborted) throw new DOMException('Cancelled', 'AbortError');
        const end = Math.min(options.size - 1, start + bytes - 1);
        const request = new AbortController(); readController = request;
        const abort = () => request.abort(); signal.addEventListener('abort', abort, { once: true });
        const startedAt = performance.now();
        let timeout = setTimeout(() => request.abort(), READ_TIMEOUT_MS);
        const madeProgress = () => { clearTimeout(timeout); timeout = setTimeout(() => request.abort(), READ_TIMEOUT_MS); };
        let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
        try {
            const response = await fetch(url, { headers: { Range: 'bytes=' + start + '-' + end }, signal: request.signal });
            if (!response.ok || !response.body) throw new Error('network');
            madeProgress();
            const contentRange = response.headers.get('content-range');
            if (response.status === 206 && contentRange !== 'bytes ' + start + '-' + end + '/' + options.size) throw new Error('integrity');
            if (response.status !== 206 && !(response.status === 200 && start === 0 && end + 1 === options.size)) throw new Error('integrity');
            const expected = end - start + 1;
            const length = response.headers.get('content-length');
            if (length !== null && Number(length) !== expected) throw new Error('integrity');
            reader = response.body.getReader();
            const result = new Uint8Array(expected); let received = 0;
            while (!request.signal.aborted) {
                const chunk = await reader.read(); if (chunk.done) break;
                if (received + chunk.value.byteLength > expected) throw new Error('integrity');
                result.set(chunk.value, received); received += chunk.value.byteLength;
                if (chunk.value.byteLength) madeProgress();
            }
            if (request.signal.aborted) throw new Error('network');
            if (received !== expected) throw new Error('integrity');
            fetched += received; options.onRead?.(received, Math.max(0.001, (performance.now() - startedAt) / 1000)); return result.buffer;
        } finally {
            clearTimeout(timeout); signal.removeEventListener('abort', abort);
            request.abort(); await reader?.cancel().catch(() => undefined); reader?.releaseLock();
            if (readController === request) readController = undefined;
        }
    };
    const block = async (start: number, bytes: number): Promise<ArrayBuffer> => {
        for (let attempt = 0; ; attempt++) {
            try { return await readRange(start, bytes); }
            catch (error) {
                if (signal.aborted || String(error).includes('integrity') || attempt >= 2) throw error;
                // Retries re-enter background admission and retain the exact byte range.
                await waitWithAbort(attempt ? 1000 : 300, signal);
            }
        }
    };
    const range = async (start: number, bytes: number): Promise<ArrayBuffer> => {
        if (bytes <= READ_BYTES) return block(start, bytes);
        const result = new Uint8Array(bytes);
        // Metadata is also admitted in finite windows so a tail lookup yields
        // to the current source whenever its playable buffer becomes low.
        for (let offset = 0; offset < bytes; offset += READ_BYTES) {
            const data = await block(start + offset, Math.min(READ_BYTES, bytes - offset));
            result.set(new Uint8Array(data), offset);
        }
        return result.buffer;
    };
    const drain = () => {
        if (disposed || !buffer || buffer.updating || !source || source.readyState === 'closed') return;
        if (!queue.length) {
            if (eof && source.readyState === 'open') {
                try { source.endOfStream(); } catch { /* another update will retry */ }
            }
            return;
        }
        const chunk = queue[0];
        try { buffer.appendBuffer(chunk); queue.shift(); queued -= chunk.byteLength; appendFailures = 0; }
        catch (error) {
            if (!(error instanceof DOMException) || error.name !== 'QuotaExceededError' || ++appendFailures >= 3) { fail('unsupported'); return; }
            const cutoff = media.currentTime - 30;
            if (cutoff > 0 && buffer.buffered.length && buffer.buffered.start(0) < cutoff) { try { buffer.remove(0, cutoff); return; } catch { /* retry below */ } }
            void waitWithAbort(250, signal).then(drain).catch(() => undefined);
        }
    };
    const append = (data: ArrayBuffer) => {
        if (disposed) return;
        if (queued + data.byteLength > QUEUE_BYTES) { fail('unsupported'); return; }
        queue.push(data); queued += data.byteLength; drain();
    };
    void (async () => {
        if (!Number.isSafeInteger(options.size) || options.size <= 0 || typeof MediaSource === 'undefined') { fail('unsupported'); return; }
        const { createFile, MP4BoxBuffer, DataStream: Mp4DataStream } = await import('mp4box');
        newSegmentStream = () => new Mp4DataStream();
        if (signal.aborted) return;
        const scout = createFile();
        let movie: Parameters<NonNullable<ISOFile['onReady']>>[0] | undefined;
        scout.onReady = info => { movie = info; };
        scout.onError = () => fail('unsupported');
        const prefix = await range(0, Math.min(128 * 1024, options.size));
        scout.appendBuffer(MP4BoxBuffer.fromArrayBuffer(prefix.slice(0), 0)); offset = prefix.byteLength;
        let extension: ArrayBuffer | null = null, tailMoov: ReturnType<typeof extractMoovAtom> = null;
        if (!movie && options.size > offset) {
            if (hasLeadingMoovHeader(prefix) && offset < METADATA_BYTES) {
                extension = await range(offset, Math.min(METADATA_BYTES - offset, options.size - offset));
                scout.appendBuffer(MP4BoxBuffer.fromArrayBuffer(extension.slice(0), offset)); offset += extension.byteLength;
            }
            if (!movie && options.size > offset) {
                const tailStart = Math.max(offset, options.size - METADATA_BYTES);
                const tail = await range(tailStart, options.size - tailStart);
                tailMoov = extractMoovAtom(tail, tailStart);
                if (tailMoov) scout.appendBuffer(MP4BoxBuffer.fromArrayBuffer(tailMoov.moovData.slice(0), tailMoov.moovOffset));
                else if (!extension && offset < METADATA_BYTES) {
                    extension = await range(offset, Math.min(METADATA_BYTES - offset, options.size - offset));
                    scout.appendBuffer(MP4BoxBuffer.fromArrayBuffer(extension.slice(0), offset)); offset += extension.byteLength;
                }
            }
        }
        if (!movie || signal.aborted) { if (!signal.aborted) fail('unsupported'); return; }
        const info = movie as Parameters<NonNullable<ISOFile['onReady']>>[0];
        const tracks = info.tracks.filter(track => track.video || track.audio);
        if (!tracks.length || tracks.some(track => !track.codec)) { fail('unsupported'); return; }
        const mime = (tracks.some(track => track.video) ? 'video/mp4' : 'audio/mp4') + '; codecs="' + tracks.map(track => track.codec).join(',') + '"';
        if (!MediaSource.isTypeSupported(mime)) { fail('unsupported'); return; }
        const ms = new MediaSource(); source = ms; objectUrl = URL.createObjectURL(ms);
        ms.addEventListener('sourceclose', () => { if (import.meta.env.DEV && !disposed) console.debug('[SegmentBuffer] Source detached', { active, connected: media.isConnected, queued, offset }); });
        await new Promise<void>((resolve, reject) => {
            const timeout = setTimeout(() => reject(new Error('unsupported')), READ_TIMEOUT_MS);
            ms.addEventListener('sourceopen', () => { clearTimeout(timeout); resolve(); }, { once: true });
            signal.addEventListener('abort', () => { clearTimeout(timeout); reject(new DOMException('Cancelled', 'AbortError')); }, { once: true });
            media.src = objectUrl; media.load();
        });
        if (signal.aborted) return;
        buffer = ms.addSourceBuffer(mime);
        buffer.addEventListener('updateend', () => { options.onProgress(); drain(); });
        buffer.addEventListener('error', () => fail('unsupported'));
        const declaredDuration = options.duration > 0 ? options.duration : info.timescale > 0 ? info.duration / info.timescale : 0;
        if (declaredDuration > 0) ms.duration = declaredDuration;
        scout.stop();
        // Discovery can consume a complete small file. Configure the fresh
        // playback parser before appendBuffer processes any media samples.
        const file = createFile(true); parser = file;
        let segmentCount = 0, initialized = false;
        file.onError = () => fail('unsupported');
        file.onSegment = (id, _user, data, sample) => { segmentCount++; append(data); try { file.releaseUsedSamples(id, sample); } catch { /* released on close */ } };
        file.onReady = () => {
            if (initialized || signal.aborted) return;
            initialized = true;
            if (file.moov.mvex && !file.moov.mvex.mehd) file.moov.mvex.mehd = { fragment_duration: 0 } as NonNullable<typeof file.moov.mvex>['mehd'];
            for (const track of tracks) file.setSegmentOptions(track.id, buffer, { nbSamples: 30, rapAlignement: true });
            append(file.initializeSegmentation().buffer); file.start();
        };
        file.appendBuffer(MP4BoxBuffer.fromArrayBuffer(prefix, 0));
        if (extension) file.appendBuffer(MP4BoxBuffer.fromArrayBuffer(extension, prefix.byteLength));
        if (tailMoov) file.appendBuffer(MP4BoxBuffer.fromArrayBuffer(tailMoov.moovData, tailMoov.moovOffset));
        if (!initialized || signal.aborted) { if (!signal.aborted) fail('unsupported'); return; }
        while (!signal.aborted) {
            if (offset >= options.size) {
                if (!eof) {
                    file.flush(); eof = true; drain();
                    if (!segmentCount) { fail('unsupported'); return; }
                    if (import.meta.env.DEV) console.debug('[SegmentBuffer] Complete byte ranges', { active, offset, queued, ranges: Array.from({ length: media.buffered.length }, (_, index) => [media.buffered.start(index), media.buffered.end(index)]) });
                }
                // A retained MediaSource can later evict a range. Keep its byte
                // reader dormant until an actual seek gives it another offset.
                await waitWithAbort(250, signal);
                continue;
            }
            await admission();
            while (!signal.aborted && (queued >= QUEUE_BYTES / 2 || ahead() >= (active ? 45 : backgroundTarget()) || !active && fetched >= backgroundBudget() || active && media.paused && ahead() >= 5)) await waitWithAbort(250, signal);
            if (signal.aborted) return;
            const version = seekVersion, from = offset;
            try {
                const data = await range(from, Math.min(READ_BYTES, options.size - from));
                if (signal.aborted) return;
                if (version !== seekVersion) continue;
                file.appendBuffer(MP4BoxBuffer.fromArrayBuffer(data, from)); offset = from + data.byteLength;
                if (requestedSeek !== null && ahead() > 0.1) requestedSeek = null;
            } catch (error) { if (version !== seekVersion && !signal.aborted) continue; throw error; }
        }
    })().catch(error => { if (!signal.aborted) fail(String(error).includes('integrity') ? 'integrity' : String(error).includes('unsupported') ? 'unsupported' : 'network'); });

    const seek = (time: number) => {
        if (!active || !parser || !buffer || !newSegmentStream || signal.aborted || !Number.isFinite(time)) return;
        for (let index = 0; index < media.buffered.length; index++) if (media.buffered.start(index) <= time + 0.01 && media.buffered.end(index) > time) return;
        if (requestedSeek !== null && Math.abs(requestedSeek - time) < 0.01) return;
        requestedSeek = time;
        seekVersion++; readController?.abort(); eof = false; queue.length = 0; queued = 0;
        try {
            // MP4Box adjusts seek() past byte ranges it still retains. A browser
            // may have evicted those decoded samples, so the sample table is
            // authoritative for fetching the required bytes again.
            parser.stop(); parser.seek(time, true);
            let from = options.size;
            for (const fragment of parser.fragmentedTracks) {
                const track = fragment.trak, sample = track.samples[track.nextSample];
                if (!sample) continue;
                from = Math.min(from, sample.offset);
                fragment.segmentStream = newSegmentStream();
                fragment.state.lastFragmentSampleNumber = track.nextSample;
                fragment.state.lastSegmentSampleNumber = track.nextSample;
                fragment.state.accumulatedSize = 0;
                // Release reconsumed sample bytes before the range fetch. The
                // original metadata and sample offsets remain unchanged.
                for (let index = track.nextSample; index < track.samples.length; index++) parser.releaseSample(track, index);
                track.lastValidSample = track.nextSample;
            }
            if (!Number.isSafeInteger(from) || from < 0 || from >= options.size) { fail('unsupported'); return; }
            offset = from; parser.start();
        } catch { fail('unsupported'); }
    };
    return {
        setActive(value: boolean) {
            if (import.meta.env.DEV && value && !active) console.debug('[SegmentBuffer] Promoted source', { state: source?.readyState, ready: media.readyState, offset, queued, ranges: Array.from({ length: media.buffered.length }, (_, index) => [media.buffered.start(index), media.buffered.end(index)]) });
            active = value;
        },
        seek,
        destroy() {
            disposed = true; controller.abort(); readController?.abort(); queue.length = 0; queued = 0;
            try { parser?.stop(); } catch { /* already stopped */ }
            if (objectUrl) URL.revokeObjectURL(objectUrl);
        },
    };
}
