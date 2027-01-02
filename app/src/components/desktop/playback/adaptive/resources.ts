import { useRef } from 'react';
import type Hls from 'hls.js';
import type { StreamingQuality, TranscodeCapabilities } from '../../../../types';

/** Live media, jobs, timers and source generations belong to this one player. */
export function useAdaptivePlaybackResources() {
const fmp4RemuxingRef = useRef(false);
const playbackConfirmedRef = useRef(false);
const remuxGenerationRef = useRef(0);
const abortMseRef = useRef<(() => void) | null>(null);
const logRef = useRef<((msg: string, ...args: unknown[]) => void) | null>(null);
const transcodeCapsRef = useRef<TranscodeCapabilities | null>(null);
const hlsRef = useRef<Hls | null>(null);
const hlsVideoRef = useRef<HTMLVideoElement>(null);
const pollTimerRef = useRef<ReturnType<typeof setInterval> | null>(null);
const savedTimeRef = useRef<number>(0);
const hlsQualityRef = useRef<StreamingQuality | null>(null);
const streamTokenRef = useRef<string>('');
const currentJobIdRef = useRef<string | null>(null);
const streamBaseRef = useRef<string>('');
const containerRef = useRef<HTMLDivElement>(null);
const isFullscreenRef = useRef(false);
const volumeBeforeMute = useRef(1);
return { fmp4RemuxingRef, playbackConfirmedRef, remuxGenerationRef, abortMseRef, logRef, transcodeCapsRef, hlsRef, hlsVideoRef, pollTimerRef, savedTimeRef, hlsQualityRef, streamTokenRef, currentJobIdRef, streamBaseRef, containerRef, isFullscreenRef, volumeBeforeMute };
}
export type AdaptivePlaybackResources = ReturnType<typeof useAdaptivePlaybackResources>;
