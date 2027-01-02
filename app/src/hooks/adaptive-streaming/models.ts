import type { ISOFile } from 'mp4box';
import type { StreamingQuality, VideoTrackInfo } from '../../types';

type FragmentHeader = NonNullable<ISOFile['moov']['mvex']>['mehd'];
export interface Mp4BoxInternalFile {
    moov?: { mvex?: { mehd?: Pick<FragmentHeader, 'fragment_duration'> } };
}

interface Mp4Track {
    id: number;
    type: string;
    codec: string;
    timescale: number;
    duration: number;
    bitrate: number;
    video?: { width: number; height: number };
    audio?: { sample_rate: number; channel_count: number };
}

export interface Mp4MovieInfo {
    tracks: Mp4Track[];
    duration: number;
    timescale: number;
    isFragmented: boolean;
    isProgressive: boolean;
    hasIOD: boolean;
    brands: string[];
}

export type PlayerPhase =
    | 'initializing'
    | 'loading'
    | 'ready'
    | 'playing'
    | 'seeking'
    | 'ended'
    | 'error';

export interface PlayerState {
    phase: PlayerPhase;
    error: string | null;
    tracks: VideoTrackInfo[];
    loadProgress: number;
    measuredKbps: number;
}

export interface UseAdaptiveStreamingResult {
    videoRef: React.RefObject<HTMLVideoElement | null>;
    phase: PlayerPhase;
    error: string | null;
    tracks: VideoTrackInfo[];
    loadProgress: number;
    currentQuality: StreamingQuality;
    setQuality: (q: StreamingQuality) => void;
    adaptiveMode: boolean;
    setAdaptiveMode: (enabled: boolean) => void;
    measuredKbps: number;
    seek: (time: number) => void;
    useFallback: boolean;
    fallbackUrl: string;
    abort: () => void;
}
