import { useRef, useState } from 'react';
import type { LocalPlayerOutcome } from '../../../../services/localPlayer';

/** Shared media refs and phase state; domain hooks own session, timeline and window effects. */
export function useUnifiedRuntime() {
    const [phase, setPhase] = useState<'connecting' | 'loading' | 'playing' | 'paused' | 'buffering' | 'error'>('connecting');
    const [failure, setFailure] = useState('');
    const [compatibility, setCompatibility] = useState(false);
    const [streamMode, setStreamMode] = useState<'direct' | 'hls'>('direct');
    const streamModeRef = useRef<'direct' | 'hls'>('direct');
    // Loading a replacement does not decide which already-decoded frame is visible.
    const [displayMode, setDisplayMode] = useState<'direct' | 'hls'>('direct');
    const displayModeRef = useRef<'direct' | 'hls'>('direct');
    const [displayPart, setDisplayPart] = useState(0);
    /** What the last external-player handoff delivered; shown as a player status note. */
    const [handoffNotice, setHandoffNotice] = useState<LocalPlayerOutcome | null>(null);
    const displayPartRef = useRef(0);
    const hlsVideo = useRef<HTMLMediaElement | null>(null);
    const video = useRef<HTMLMediaElement | null>(null);
    const shell = useRef<HTMLDivElement>(null);
    const pending = useRef(0);
    const wantsPlay = useRef(true);
    const retries = useRef(0);
    const lastActivity = useRef(Date.now());
    const lastTime = useRef(0);
    const progress = useRef({ media: null as HTMLMediaElement | null, observedAt: 0, advancingSeconds: 0 });
    const lifecycle = useRef(0);
    const timeline = useRef({ time: 0, duration: NaN, volume: 1, rate: 1, ready: 0 });
    const actions = useRef({ seek: (_time: number) => {}, play: async () => {}, pause: () => {} });
    const recoverMedia = useRef<((code: number) => boolean) | null>(null);
    const accountBlocked = useRef(false);
    const segmentSeek = useRef(new Map<HTMLMediaElement, (time: number) => void>());
    const backgroundRead = useRef({ bytesPerSecond: 0, latencySeconds: 0 });
    return { phase, setPhase, failure, setFailure, compatibility, setCompatibility, streamMode, setStreamMode, streamModeRef, displayMode, displayModeRef, setDisplayMode, displayPart, displayPartRef, setDisplayPart, handoffNotice, setHandoffNotice, hlsVideo, recoverMedia, accountBlocked, segmentSeek, backgroundRead, video, shell, pending, wantsPlay, retries, lastActivity, lastTime, progress, lifecycle, timeline, actions };
}
