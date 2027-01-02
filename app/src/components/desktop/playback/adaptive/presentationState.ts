import { useState } from 'react';

export function useAdaptivePresentationState() {
const [isFullscreen, setIsFullscreen] = useState(false);
const [volume, setVolume] = useState(1);
const [isMuted, setIsMuted] = useState(false);
const [showVolumeSlider, setShowVolumeSlider] = useState(false);
const [sourceResolution, setSourceResolution] = useState<{ w: number; h: number } | null>(null);
const [playingResolution, setPlayingResolution] = useState<{ w: number; h: number } | null>(null);
const [debugOverlay, setDebugOverlay] = useState(() => {
        try { return localStorage.getItem('debug_overlay') === '1'; } catch { return false; }
    });
const [clearingCache, setClearingCache] = useState(false);
return { isFullscreen, setIsFullscreen, volume, setVolume, isMuted, setIsMuted, showVolumeSlider, setShowVolumeSlider, sourceResolution, setSourceResolution, playingResolution, setPlayingResolution, debugOverlay, setDebugOverlay, clearingCache, setClearingCache };
}
export type AdaptivePresentationState = ReturnType<typeof useAdaptivePresentationState>;
