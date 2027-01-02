import { useRef, useState } from 'react';
import type { ISOFile } from 'mp4box';
import type { VideoTrackInfo } from '../../types';
import type { PlayerPhase, PlayerState } from './models';

/** One MSE session owns its parser, buffers, fetches and discovery bytes. */
export function useAdaptiveStreamingRuntime() {
    // ── Ref-based mutable state ──────────────────────────────────────
    const mp4boxRef = useRef<ISOFile | null>(null);
    const mediaSourceRef = useRef<MediaSource | null>(null);
    const sourceBuffersRef = useRef<{ [trackId: number]: SourceBuffer }>({});
    const abortRef = useRef<AbortController | null>(null);
    const discoveryAbortRef = useRef<AbortController | null>(null);
    const fetchOffsetRef = useRef(0);
    const totalFetchedRef = useRef(0);
    const throttleBpsRef = useRef(0);
    const playerPhaseRef = useRef<PlayerPhase>('initializing');
    const isSeekingRef = useRef(false);
    const pendingSeekTimeRef = useRef<number | null>(null);
    const speedSamplesRef = useRef<{ time: number; bytes: number }[]>([]);
    const fileSizeRef = useRef<number>(0);
    const appendQueuesRef = useRef<{ [trackId: number]: ArrayBuffer[] }>({});
    const lastSampleNumRef = useRef<number>(0);
    const tracksRef = useRef<VideoTrackInfo[]>([]);
    const onReadyCalledRef = useRef(false);
    const moovEndOffsetRef = useRef(0);
    // Original discovery bytes — fed to the fresh playback file so it
    // boots with real source MP4 data, not generated fMP4 init segment.
    const discoveryPrefixRef = useRef<ArrayBuffer | null>(null);
    const discoveryNextOffsetRef = useRef(0);
    // Tail data for moov-at-end files (stored separately with correct offset)
    const discoverySuffixRef = useRef<ArrayBuffer | null>(null);
    const discoverySuffixOffsetRef = useRef(0);
    // Flag set synchronously by initSegments when initializeSegmentation crashes,
    // allowing the onReady caller to bail out before calling startDownload.
    const segmentationFailedRef = useRef(false);
    const mediaSourceOpenTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    // ── React state (UI-relevant only) ───────────────────────────────
    const videoRef = useRef<HTMLVideoElement>(null);
    const [state, setState] = useState<PlayerState>({
        phase: 'initializing',
        error: null,
        tracks: [],
        loadProgress: 0,
        measuredKbps: 0,
    });

    return { mp4boxRef, mediaSourceRef, sourceBuffersRef, abortRef, discoveryAbortRef, fetchOffsetRef, totalFetchedRef, throttleBpsRef, playerPhaseRef, isSeekingRef, pendingSeekTimeRef, speedSamplesRef, fileSizeRef, appendQueuesRef, lastSampleNumRef, tracksRef, onReadyCalledRef, moovEndOffsetRef, discoveryPrefixRef, discoveryNextOffsetRef, discoverySuffixRef, discoverySuffixOffsetRef, segmentationFailedRef, mediaSourceOpenTimerRef, videoRef, state, setState };
}
export type AdaptiveStreamingRuntime = ReturnType<typeof useAdaptiveStreamingRuntime>;
