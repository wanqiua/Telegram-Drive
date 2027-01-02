/** The playable range at the cursor; a later range cannot bridge a buffer gap. */
export function bufferedEndAt(media: HTMLMediaElement): number {
    const time = media.currentTime;
    const leadTolerance = time < 0.05 ? 0.15 : 0.01;
    for (let index = 0; index < media.buffered.length; index++) {
        if (media.buffered.start(index) <= time + leadTolerance && media.buffered.end(index) >= time) return media.buffered.end(index);
    }
    return time;
}

export function hasPlayableBuffer(media: HTMLMediaElement): boolean {
    return media.readyState >= 2 && bufferedEndAt(media) - media.currentTime > 0.25;
}

export interface BufferedMediaRange { start: number; end: number }

export function mediaRanges(media: HTMLMediaElement, offset = 0): BufferedMediaRange[] {
    return Array.from({ length: media.buffered.length }, (_, index) => ({
        start: offset + media.buffered.start(index), end: offset + media.buffered.end(index),
    }));
}

/** Only overlapping ranges merge; a later range never fills a gap. */
export function mergeMediaRanges(ranges: BufferedMediaRange[]): BufferedMediaRange[] {
    const merged: BufferedMediaRange[] = [];
    for (const range of [...ranges].sort((left, right) => left.start - right.start)) {
        if (!Number.isFinite(range.start) || !Number.isFinite(range.end) || range.end <= range.start) continue;
        const previous = merged[merged.length - 1];
        if (previous && range.start <= previous.end) previous.end = Math.max(previous.end, range.end);
        else merged.push({ ...range });
    }
    return merged;
}

export function bufferedFrom(ranges: BufferedMediaRange[], time: number): number {
    const leadTolerance = time < 0.05 ? 0.15 : 0.01;
    const range = ranges.find(value => value.start <= time + leadTolerance && value.end > time);
    return range ? Math.max(0, range.end - time) : 0;
}
