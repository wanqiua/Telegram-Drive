import { useEffect, useRef, useState } from 'react';
import { bufferedSegmentSource } from '../../../../services/bufferedSegmentSource';
import { bufferedEndAt } from './mediaBuffer';
import type { useSegmentTimeline } from './useSegmentTimeline';
import type { useUnifiedRuntime } from './useUnifiedRuntime';

interface Props { index: number; url: string; version: number; segment: ReturnType<typeof useSegmentTimeline>; runtime: ReturnType<typeof useUnifiedRuntime> }

/** This component's key is the source part, so preparing-to-active never remounts its media. */
export function DirectMediaSlot({ index, url, version, segment, runtime }: Props) {
    const { Media, part, parts, attachSlot } = segment;
    const active = index === part && runtime.streamMode === 'direct';
    const visible = index === runtime.displayPart && runtime.displayMode === 'direct';
    const node = useRef<HTMLMediaElement | null>(null);
    const source = useRef<ReturnType<typeof bufferedSegmentSource> | null>(null);
    const latest = useRef({ segment, runtime, active });
    latest.current = { segment, runtime, active };
    const [sourceFailed, setSourceFailed] = useState(false);
    const [started, setStarted] = useState(false);
    const initialActive = useRef(active);
    const ref = useRef<((element: HTMLMediaElement | null) => void) | null>(null);
    if (!ref.current) ref.current = element => {
        const previous = node.current; node.current = element;
        attachSlot(index, element, previous);
    };
    useEffect(() => {
        const media = node.current;
        if (!media || !url || runtime.accountBlocked.current) return;
        source.current?.destroy(); source.current = null; setStarted(false); setSourceFailed(false);
        // The current native source stays unchanged; only supported next MP4s use MSE.
        media.src = url; media.preload = initialActive.current ? 'auto' : 'metadata'; media.load();
        return () => {
            runtime.segmentSeek.current.delete(media);
            source.current?.destroy(); source.current = null;
            media.pause(); media.removeAttribute('src'); media.load();
        };
    }, [url, version]);
    useEffect(() => {
        const media = node.current;
        if (!media) return;
        if (runtime.accountBlocked.current) { source.current?.destroy(); source.current = null; media.pause(); media.removeAttribute('src'); media.load(); return; }
        if (active) {
            source.current?.setActive(true);
            media.preload = 'auto';
            if (media.readyState && media.currentTime < 0.05 && media.buffered.length > 0) {
                const firstStart = media.buffered.start(0);
                if (firstStart > media.currentTime && firstStart <= 0.15) {
                    try { media.currentTime = firstStart; } catch { /* ignore until ready */ }
                }
            }
            if (media.readyState) latest.current.segment.metadata(media, index);
        } else { source.current?.setActive(false); media.preload = 'metadata'; media.pause(); }
    }, [active, index, version, url, segment.playback.error]);
    useEffect(() => {
        const media = node.current;
        if (!media || runtime.accountBlocked.current || index !== segment.next || active || initialActive.current || started || sourceFailed || !segment.canPrefetch || !url) return;
        const item = parts[index];
        if (!item.name.toLowerCase().endsWith('.mp4') || !Number.isSafeInteger(item.size) || item.size <= 0) return;
        setStarted(true);
        const created = bufferedSegmentSource(media, url, {
            size: item.size, duration: segment.durations[index],
            bufferSeconds: () => latest.current.segment.nextBufferTarget,
            canReadBackground: () => {
                const current = latest.current.runtime.video.current;
                return latest.current.segment.canPrefetch && Boolean(current && !current.error && !current.seeking && current.readyState >= 2 && bufferedEndAt(current) - current.currentTime >= Math.min(3 * Math.max(0.25, current.playbackRate), Math.max(0.25, current.duration - current.currentTime)));
            },
            onRead: (bytes, seconds) => {
                const measured = latest.current.runtime.backgroundRead.current;
                const speed = bytes / seconds;
                measured.bytesPerSecond = measured.bytesPerSecond ? measured.bytesPerSecond * 0.75 + speed * 0.25 : speed;
                measured.latencySeconds = measured.latencySeconds ? measured.latencySeconds * 0.75 + seconds * 0.25 : seconds;
            },
            onProgress: () => latest.current.segment.updateBuffered(media, index),
            onFailure: kind => {
                setSourceFailed(true);
                const now = latest.current;
                if (now.runtime.accountBlocked.current) { source.current?.destroy(); source.current = null; return; }
                if (kind !== 'unsupported') now.segment.markPrefetchError(index);
                // Structural/codec failures retain the direct playback fallback. A
                // network/integrity failure never skips the source or marks it ready.
                if (now.active) {
                    if (kind === 'network') {
                        if (!now.runtime.recoverMedia.current?.(2)) { now.runtime.setFailure(''); now.runtime.setPhase('error'); }
                    } else if (kind === 'integrity') { now.runtime.setFailure(''); now.runtime.setPhase('error'); }
                }
                source.current?.destroy(); source.current = null;
                runtime.segmentSeek.current.delete(media);
                if (now.active && kind !== 'unsupported') return;
                const position = now.active && media.readyState > 0 ? media.currentTime : now.active ? now.runtime.pending.current : 0;
                media.src = url; media.preload = now.active ? 'auto' : 'metadata';
                if (now.active) now.runtime.pending.current = position;
                media.load();
            },
        });
        source.current = created;
        runtime.segmentSeek.current.set(media, created.seek);
    }, [active, started, sourceFailed, segment.canPrefetch, segment.durations, index, parts, url]);
    const eventError = (media: HTMLMediaElement) => {
        if (source.current && !latest.current.active) {
            source.current.destroy(); source.current = null; setSourceFailed(true); runtime.segmentSeek.current.delete(media);
            segment.markPrefetchError(index);
            media.src = url; media.preload = 'metadata'; media.load();
            return;
        }
        segment.mediaError(media, index);
    };
    return <Media key={version} ref={ref.current} playsInline preload={active ? 'auto' : 'metadata'}
        data-message-id={parts[index].message_id} data-part-index={index} data-active={active ? 'true' : 'false'}
        aria-hidden={visible ? undefined : true} className="h-full w-full object-contain"
        style={visible ? undefined : { display: 'none' }}
        onLoadedMetadata={event => segment.metadata(event.currentTarget, index)}
        onCanPlay={event => segment.metadata(event.currentTarget, index)}
        onTimeUpdate={event => segment.updateTime(event.currentTarget, index)}
        onProgress={event => segment.updateBuffered(event.currentTarget, index)}
        onWaiting={event => segment.markWaiting(event.currentTarget, false, index)}
        onStalled={event => segment.markWaiting(event.currentTarget, true, index)}
        onSeeking={event => segment.markSeeking(event.currentTarget, index)}
        onSeeked={event => { segment.markSeeking(event.currentTarget, index); segment.metadata(event.currentTarget, index); }}
        onPlaying={event => segment.markPlaying(event.currentTarget, index)}
        onPause={event => segment.markPaused(event.currentTarget, index)}
        onEnded={event => segment.ended(event.currentTarget, index)}
        onError={event => eventError(event.currentTarget)}
        onClick={active ? segment.togglePlay : undefined} />;
}
