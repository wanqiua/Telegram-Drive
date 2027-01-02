import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { isAudioFile } from '../../../../utils';
import { useDesktopPlayback, type PlaybackMedia } from '../../../../hooks/useDesktopPlayback';
import type { UnifiedPlayerProps } from './types';
import type { useUnifiedRuntime } from './useUnifiedRuntime';
import { bufferedEndAt, bufferedFrom, hasPlayableBuffer, mediaRanges, mergeMediaRanges, type BufferedMediaRange } from './mediaBuffer';

export const NEXT_BUFFER_SECONDS = 12;
const MIN_PREFETCH_SECONDS = 45;
const MAX_PREFETCH_SECONDS = 180;
type StreamMode = 'direct' | 'hls';

/** The full-file timeline stays attached while stable media slots change roles. */
export function useSegmentTimeline(props: UnifiedPlayerProps, runtime: ReturnType<typeof useUnifiedRuntime>) {
    const { file, ownerId, localPath } = props;
    const { video, pending, wantsPlay, lastActivity, lastTime, progress, timeline, actions, setPhase, setFailure, compatibility, streamMode, streamModeRef, setStreamMode, retries, accountBlocked } = runtime;
    const { t } = useTranslation();
    const folder = file.folder_id === undefined ? props.activeFolderId : file.folder_id;
    const parts = useMemo(() => !localPath && file.split_media?.parts.length ? file.split_media.parts : [{ message_id: file.id, duration_secs: 0, name: file.name, size: file.size }], [file, localPath]);
    const [durations, setDurations] = useState(() => parts.map(item => item.duration_secs ?? 0));
    const [part, setPart] = useState(0);
    const partRef = useRef(0);
    const [position, setPosition] = useState(0);
    const [buffered, setBuffered] = useState(0);
    const [bufferedRanges, setBufferedRanges] = useState<BufferedMediaRange[]>([]);
    const [volume, setVolume] = useState(1);
    const [rate, setRate] = useState(1);
    const [prefetchPart, setPrefetchPart] = useState(-1);
    const [prefetchError, setPrefetchError] = useState(-1);
    const slots = useRef(new Map<number, HTMLMediaElement>());
    const activation = useRef(0);
    const applied = useRef(new WeakMap<HTMLMediaElement, number>());
    const completed = useRef(false);
    const advanced = useRef(new WeakSet<HTMLMediaElement>());
    const timeEvent = useRef({ media: null as HTMLMediaElement | null, time: 0, changedAt: Date.now() });
    const [bridge] = useState(() => {
        const target = new EventTarget();
        Object.defineProperties(target, {
            currentTime: { get: () => timeline.current.time, set: (time: number) => actions.current.seek(time) },
            duration: { get: () => timeline.current.duration },
            volume: { get: () => timeline.current.volume, set: (value: number) => { timeline.current.volume = value; setVolume(value); if (video.current) video.current.volume = value; target.dispatchEvent(new Event('volumechange')); } },
            muted: { get: () => timeline.current.volume === 0, set: (value: boolean) => { if (value) { timeline.current.volume = 0; setVolume(0); } if (video.current) video.current.muted = value; } },
            playbackRate: { get: () => timeline.current.rate, set: (value: number) => { timeline.current.rate = value; setRate(value); if (video.current) video.current.playbackRate = value; target.dispatchEvent(new Event('ratechange')); } },
            readyState: { get: () => timeline.current.ready },
            play: { value: () => actions.current.play() },
            pause: { value: () => actions.current.pause() },
        });
        return target as unknown as PlaybackMedia & EventTarget;
    });
    const playback = useDesktopPlayback(file, folder, ownerId, props.restart, props.onPlayFile);
    if (playback.error === 'playback.account_changed') accountBlocked.current = true;
    useEffect(() => {
        if (!accountBlocked.current) return;
        wantsPlay.current = false;
        for (const media of new Set([video.current, runtime.hlsVideo.current, ...slots.current.values()])) { if (media) { media.pause(); media.removeAttribute('src'); media.load(); } }
        streamModeRef.current = 'direct'; setStreamMode('direct');
        runtime.displayModeRef.current = 'direct'; runtime.setDisplayMode('direct');
        runtime.displayPartRef.current = partRef.current; runtime.setDisplayPart(partRef.current);
        video.current = slots.current.get(partRef.current) ?? null;
        setFailure(t('playback.account_changed')); setPhase('error');
    }, [playback.error, accountBlocked, wantsPlay, video, setFailure, setPhase, t]);
    useEffect(() => { if (!compatibility) playback.attachMedia(bridge); }, [bridge, playback.attachMedia, compatibility]);
    useEffect(() => () => playback.attachMedia(null), [bridge, playback.attachMedia]);
    const offsets = useMemo(() => { let offset = 0; return durations.map(value => { const start = offset; offset += value; return start; }); }, [durations]);
    const duration = durations.reduce((sum, value) => sum + value, 0);
    const durationKnown = durations.every(value => Number.isFinite(value) && value > 0);
    timeline.current.duration = durationKnown ? duration : NaN;
    timeline.current.ready = durationKnown ? video.current?.readyState ?? 0 : 0;
    useEffect(() => { if (durationKnown) bridge.dispatchEvent(new Event('loadedmetadata')); }, [durationKnown, duration, bridge]);

    const isActive = (media: HTMLMediaElement, index: number, mode: StreamMode) => !accountBlocked.current && media === video.current && streamModeRef.current === mode && (mode === 'hls' || index === partRef.current && slots.current.get(index) === media);
    const resetProgress = (media: HTMLMediaElement | null, time: number) => {
        timeEvent.current = { media, time, changedAt: Date.now() };
        progress.current = { media, observedAt: Date.now(), advancingSeconds: 0 };
        lastTime.current = time; lastActivity.current = Date.now();
    };
    const play = useCallback(async () => {
        if (accountBlocked.current) { wantsPlay.current = false; video.current?.pause(); setFailure(t('playback.account_changed')); setPhase('error'); return; }
        wantsPlay.current = true; lastActivity.current = Date.now();
        setPhase(previous => previous === 'paused' ? 'loading' : previous);
        const media = video.current;
        if (!media) return;
        try { await media.play(); } catch (error) {
            if (media !== video.current || String(error).includes('AbortError')) return;
            wantsPlay.current = false; setPhase('paused');
            if (!String(error).includes('NotAllowedError')) { setFailure(t('viewer.playback_error')); setPhase('error'); }
        }
    }, [t, setPhase, setFailure, video, wantsPlay, lastActivity, accountBlocked]);
    const pause = useCallback(() => {
        const media = video.current;
        // timeupdate is throttled. Sample the applied active source before pause
        // dispatches the final save, while retaining an unready seek/retry target.
        if (!accountBlocked.current && media && media.readyState > 0 && !media.seeking && applied.current.get(media) === activation.current
            && (streamModeRef.current === 'hls' ? media === runtime.hlsVideo.current : slots.current.get(partRef.current) === media)) {
            const time = (streamModeRef.current === 'hls' ? 0 : offsets[partRef.current]) + media.currentTime;
            if (Number.isFinite(time)) { timeline.current.time = time; setPosition(time); bridge.dispatchEvent(new Event('timeupdate')); }
        }
        wantsPlay.current = false; media?.pause(); setPhase('paused'); bridge.dispatchEvent(new Event('pause'));
    }, [bridge, setPhase, video, wantsPlay, accountBlocked, streamModeRef, runtime.hlsVideo, offsets, timeline]);
    const indexAt = (time: number) => { const index = durations.findIndex((value, i) => time < offsets[i] + value); return index >= 0 ? index : parts.length - 1; };
    const activate = (index: number, localTime: number, userSeek = false) => {
        if (accountBlocked.current || index < 0 || index >= parts.length) return;
        const previous = video.current;
        const changed = partRef.current !== index;
        partRef.current = index; activation.current++;
        pending.current = localTime;
        if (changed) { retries.current = 0; setPrefetchPart(-1); setPrefetchError(-1); }
        video.current = streamModeRef.current === 'direct' ? slots.current.get(index) ?? null : previous;
        if (previous && previous !== video.current) previous.pause();
        const time = offsets[index] + localTime;
        timeline.current.time = time; setPosition(time); setPart(index); setFailure('');
        setPhase(wantsPlay.current ? 'loading' : 'paused'); resetProgress(video.current, localTime);
        const media = video.current;
        if (media) advanced.current.delete(media);
        if (media?.readyState && streamModeRef.current === 'direct') {
            media.volume = timeline.current.volume; media.muted = timeline.current.volume === 0; media.playbackRate = timeline.current.rate;
            if (userSeek) runtime.segmentSeek.current.get(media)?.(localTime);
            try { if (Math.abs(media.currentTime - localTime) > 0.001 || userSeek) media.currentTime = localTime; applied.current.set(media, activation.current); } catch { /* metadata will apply the pending position */ }
            if (wantsPlay.current) void play();
        }
        bridge.dispatchEvent(new Event('timeupdate'));
    };
    const seek = (time: number) => {
        if (accountBlocked.current || !Number.isFinite(time)) return;
        const target = Math.max(0, Math.min(time, durationKnown ? Math.max(0, duration - 0.05) : Infinity));
        completed.current = false;
        if (video.current) advanced.current.delete(video.current);
        if (streamModeRef.current === 'hls') {
            pending.current = target; timeline.current.time = target; setPosition(target);
            const index = durationKnown ? indexAt(target) : partRef.current;
            if (index !== partRef.current) retries.current = 0;
            partRef.current = index; setPart(index); activation.current++;
            if (video.current?.readyState) { video.current.currentTime = target; applied.current.set(video.current, activation.current); }
            resetProgress(video.current, target);
            if (!wantsPlay.current) setPhase('paused');
        } else {
            const index = durationKnown ? indexAt(target) : partRef.current;
            activate(index, Math.max(0, target - offsets[index]), true);
        }
    };
    actions.current = { seek, play, pause };
    const setPartDuration = (index: number, value: number) => {
        if (Number.isFinite(value) && value > 0) setDurations(previous => Math.abs(previous[index] - value) < 0.001 ? previous : previous.map((duration, i) => i === index ? value : duration));
    };
    const showDirectFrame = (media: HTMLMediaElement, index: number) => {
        if (!isActive(media, index, 'direct') || media.error || media.seeking || media.readyState < 2
            || bufferedEndAt(media) <= media.currentTime + 0.02) return;
        runtime.displayPartRef.current = index; runtime.setDisplayPart(index);
        runtime.displayModeRef.current = 'direct'; runtime.setDisplayMode('direct');
    };
    const metadata = (media: HTMLMediaElement, index: number, mode: StreamMode = 'direct') => {
        if (mode === 'direct' && slots.current.get(index) === media) setPartDuration(index, media.duration);
        if (!isActive(media, index, mode)) return;
        if (media.readyState === 0) return;
        timeline.current.ready = durationKnown ? media.readyState : 0;
        media.volume = timeline.current.volume; media.muted = timeline.current.volume === 0; media.playbackRate = timeline.current.rate;
        if (applied.current.get(media) !== activation.current) {
            try { if (Math.abs(media.currentTime - pending.current) > 0.001) media.currentTime = pending.current; applied.current.set(media, activation.current); } catch { return; }
            resetProgress(media, pending.current);
        }
        if (mode === 'direct') showDirectFrame(media, index);
        if (durationKnown) bridge.dispatchEvent(new Event('loadedmetadata'));
        if (completed.current) return;
        if (wantsPlay.current) { if (media.paused) void play(); }
        else { media.pause(); setPhase('paused'); }
    };
    const probeMetadata = (media: HTMLMediaElement, index: number) => setPartDuration(index, media.duration);
    const next = part + 1 < parts.length ? part + 1 : -1;
    const probe = durations.findIndex((value, index) => value <= 0 && index !== part && index !== next);
    const prefetch = probe;
    const Media: 'audio' | 'video' = isAudioFile(file.name) || file.split_media?.kind === 'audio' ? 'audio' : 'video';
    const attachSlot = useCallback((index: number, node: HTMLMediaElement | null, detached?: HTMLMediaElement | null) => {
        if (node) slots.current.set(index, node);
        else if (!detached || slots.current.get(index) === detached) slots.current.delete(index);
        if (streamModeRef.current === 'direct' && index === partRef.current) {
            if (node) video.current = node;
            else if (!detached || video.current === detached) video.current = null;
        }
    }, [video, streamModeRef]);
    const attach = useCallback((node: HTMLMediaElement | null) => {
        const previous = runtime.hlsVideo.current; runtime.hlsVideo.current = node;
        if (streamModeRef.current === 'hls' && (node || video.current === previous)) video.current = node;
    }, [video, streamModeRef, runtime.hlsVideo]);
    const refreshBuffers = () => {
        const media = video.current;
        const ranges = streamModeRef.current === 'hls' ? media ? mediaRanges(media) : [] : [...slots.current].flatMap(([index, node]) => mediaRanges(node, offsets[index]));
        const merged = mergeMediaRanges(ranges);
        setBufferedRanges(previous => previous.length === merged.length && previous.every((range, index) => range.start === merged[index].start && range.end === merged[index].end) ? previous : merged);
        if (media) setBuffered((streamModeRef.current === 'hls' ? 0 : offsets[partRef.current]) + bufferedEndAt(media));
    };
    const prepareNext = (media: HTMLMediaElement) => {
        const index = partRef.current;
        if (index + 1 >= parts.length || !wantsPlay.current || media.seeking || media.error || media.readyState < 2) return;
        const end = streamModeRef.current === 'hls' ? offsets[index] + durations[index] : media.duration;
        const remaining = end - media.currentTime;
        const ahead = bufferedEndAt(media) - media.currentTime;
        const speed = Math.max(0.25, media.playbackRate);
        const nextBytesPerSecond = parts[index + 1].size / Math.max(1, durations[index + 1]);
        const measured = runtime.backgroundRead.current;
        const downloadBytesPerSecond = measured.bytesPerSecond || parts[index].size / Math.max(1, durations[index]) || nextBytesPerSecond;
        const target = Math.min(30, Math.max(NEXT_BUFFER_SECONDS, NEXT_BUFFER_SECONDS * speed));
        const prepareSeconds = (nextBytesPerSecond * target + 4 * 1024 * 1024) / Math.max(1, downloadBytesPerSecond) + measured.latencySeconds * 3;
        const lead = Math.min(MAX_PREFETCH_SECONDS, Math.max(MIN_PREFETCH_SECONDS, prepareSeconds * 2 + 10));
        if (Number.isFinite(end) && remaining >= 0 && remaining / speed <= lead && ahead >= Math.min(3 * speed, Math.max(0.25, remaining))) setPrefetchPart(index + 1);
    };
    const updateTime = (media: HTMLMediaElement, index = part, mode: StreamMode = 'direct') => {
        if (!isActive(media, index, mode)) return;
        const previous = timeEvent.current;
        const advancing = previous.media === media && media.currentTime > previous.time + 0.01 && !media.paused && !media.seeking && wantsPlay.current && media.readyState >= 2;
        if (advancing) setPhase(value => value === 'buffering' || value === 'loading' ? 'playing' : value);
        if (advancing && mode === 'direct') showDirectFrame(media, index);
        timeEvent.current = { media, time: media.currentTime, changedAt: media.currentTime !== previous.time ? Date.now() : previous.changedAt };
        const time = (mode === 'hls' ? 0 : offsets[index]) + media.currentTime;
        timeline.current.time = time; setPosition(time);
        if (mode === 'hls' && durationKnown) {
            const nextIndex = indexAt(time);
            if (nextIndex !== partRef.current) { partRef.current = nextIndex; setPart(nextIndex); retries.current = 0; setPrefetchError(-1); }
        }
        refreshBuffers(); prepareNext(media); bridge.dispatchEvent(new Event('timeupdate'));
    };
    const updateBuffered = (media: HTMLMediaElement, index = part, mode: StreamMode = 'direct') => {
        if (mode === 'direct' && slots.current.get(index) !== media || mode === 'hls' && media !== video.current) return;
        refreshBuffers(); if (isActive(media, index, mode)) prepareNext(media);
    };
    const markPlaying = (media: HTMLMediaElement, index = part, mode: StreamMode = 'direct') => {
        if (!isActive(media, index, mode) || !wantsPlay.current) { media.pause(); return; }
        if (mode === 'direct') showDirectFrame(media, index);
        setPhase(previous => previous === 'error' ? previous : 'playing'); lastActivity.current = Date.now(); prepareNext(media); bridge.dispatchEvent(new Event('play'));
    };
    const markWaiting = (media: HTMLMediaElement, stalled = false, index = part, mode: StreamMode = 'direct') => {
        if (!isActive(media, index, mode) || media.ended) return;
        if (!wantsPlay.current) { setPhase(previous => previous === 'error' ? previous : 'paused'); return; }
        if (media.paused || stalled && hasPlayableBuffer(media)) return;
        setPhase(previous => previous === 'error' ? previous : 'buffering');
    };
    const markSeeking = (media: HTMLMediaElement, index = part, mode: StreamMode = 'direct') => {
        if (!isActive(media, index, mode)) return;
        resetProgress(media, media.currentTime);
        if (!wantsPlay.current) setPhase('paused');
        else if (!media.seeking && hasPlayableBuffer(media)) setPhase(previous => previous === 'error' ? previous : 'playing');
    };
    const markPaused = (media: HTMLMediaElement, index = part, mode: StreamMode = 'direct') => { if (isActive(media, index, mode) && !wantsPlay.current) setPhase('paused'); };
    const ended = (media: HTMLMediaElement, index = part, mode: StreamMode = 'direct', verifiedTail = false) => {
        if (!isActive(media, index, mode) || media.error || media.seeking || !media.ended && !verifiedTail || advanced.current.has(media)) return;
        advanced.current.add(media);
        if (mode === 'direct' && index + 1 < parts.length) activate(index + 1, 0);
        else if (!completed.current) {
            completed.current = true; wantsPlay.current = false;
            timeline.current.time = durationKnown ? duration : (mode === 'hls' ? media.currentTime : offsets[index] + media.currentTime);
            setPosition(timeline.current.time); setPhase('paused'); bridge.dispatchEvent(new Event('timeupdate')); bridge.dispatchEvent(new Event('ended'));
        }
    };
    const verifyTail = () => {
        const media = video.current;
        if (!media || !wantsPlay.current || media.error || media.seeking || media.paused || !Number.isFinite(media.duration) || media.readyState < 2 || Date.now() - timeEvent.current.changedAt < 1500) return false;
        // A network stall, an incomplete tail or a missing half-second must never discard media.
        if (media.duration - media.currentTime > 0.004 || bufferedEndAt(media) < media.duration - 0.004) return false;
        ended(media, partRef.current, streamModeRef.current, true); return true;
    };
    const mediaError = (media: HTMLMediaElement, index = part, mode: StreamMode = 'direct') => {
        if (!isActive(media, index, mode)) { if (mode === 'direct' && slots.current.get(index) === media) setPrefetchError(index); return; }
        if ([2, 4].includes(media.error?.code ?? 0) && runtime.recoverMedia.current?.(2)) return;
        setFailure(t(media.error?.code === 4 ? 'viewer.unsupported_codec' : 'viewer.playback_error')); setPhase('error');
    };
    const markPrefetchError = (index: number) => setPrefetchError(index);
    const togglePlay = () => { if (wantsPlay.current && runtime.phase !== 'paused' && runtime.phase !== 'error') pause(); else void play(); };
    const selectPart = (index: number) => { if (Number.isInteger(index) && index >= 0 && index < parts.length) { completed.current = false; if (streamModeRef.current === 'hls') seek(offsets[index]); else activate(index, 0, true); } };
    const enterHls = (values: number[], media: HTMLMediaElement) => {
        if (accountBlocked.current || completed.current || media !== runtime.hlsVideo.current || media.error || media.seeking || media.readyState < 2
            || values.length !== parts.length || values.some(value => !Number.isFinite(value) || value <= 0)) return false;
        const previous = video.current, time = media.currentTime;
        streamModeRef.current = 'hls'; activation.current++; video.current = media; pending.current = time;
        if (previous && previous !== media) previous.pause();
        applied.current.set(media, activation.current); resetProgress(media, time);
        media.volume = timeline.current.volume; media.muted = timeline.current.volume === 0; media.playbackRate = timeline.current.rate;
        timeline.current.time = time; setPosition(time); setDurations(values); setStreamMode('hls'); setFailure('');
        runtime.displayModeRef.current = 'hls'; runtime.setDisplayMode('hls');
        let end = 0, index = values.length - 1;
        for (let i = 0; i < values.length; i++) { end += values[i]; if (time < end) { index = i; break; } }
        partRef.current = index; setPart(index);
        if (wantsPlay.current) void play(); else { media.pause(); setPhase('paused'); }
        bridge.dispatchEvent(new Event('timeupdate'));
        return true;
    };
    const leaveHls = () => {
        if (streamModeRef.current !== 'hls') return;
        const time = timeline.current.time; streamModeRef.current = 'direct'; video.current?.pause(); video.current = null;
        // displayMode remains HLS until the fallback actually decodes at this position.
        setStreamMode('direct'); const index = durationKnown ? indexAt(time) : partRef.current; activate(index, Math.max(0, time - offsets[index]));
    };
    const nextBuffer = next >= 0 ? bufferedFrom(bufferedRanges, offsets[next]) : 0;
    const nextBufferTarget = Math.min(30, Math.max(NEXT_BUFFER_SECONDS, NEXT_BUFFER_SECONDS * rate));
    const nextReady = next >= 0 && nextBuffer >= Math.min(nextBufferTarget, Math.max(0.1, durations[next] - 0.05));
    const preparingNext = next >= 0 && prefetchPart === next && !nextReady && prefetchError !== next;
    const nextPartStatus: 'idle' | 'preparing' | 'ready' | 'error' = nextReady ? 'ready' : next >= 0 && prefetchError === next ? 'error' : preparingNext ? 'preparing' : 'idle';
    const canPrefetch = streamMode === 'direct' && next >= 0 && prefetchPart === next && wantsPlay.current && runtime.phase !== 'buffering' && runtime.phase !== 'error';
    const slotStates = [part, next].filter(index => index >= 0).map(index => ({ index, active: index === part, bufferedSeconds: bufferedFrom(bufferedRanges, offsets[index]), status: index === next ? nextPartStatus : runtime.phase }));
    return { folder, parts, part, position, buffered, bufferedRanges, volume, rate, playback, duration, durationKnown, durations, offsets, next, prefetch, nextBuffer, nextBufferTarget, nextReady, preparingNext, nextPartStatus, canPrefetch, slotStates, streamMode, Media, attach, attachSlot, metadata, probeMetadata, play, pause, seek, updateTime, updateBuffered, markPlaying, markWaiting, markSeeking, markPaused, ended, verifyTail, mediaError, markPrefetchError, togglePlay, selectPart, enterHls, leaveHls };
}
