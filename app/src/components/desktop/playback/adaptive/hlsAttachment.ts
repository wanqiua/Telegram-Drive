import { useEffect } from 'react';
import { TranscodeJobPhase } from '../../../../types';
import type { AdaptivePlaybackResources } from './resources';

export function useHlsAttachment(resources: AdaptivePlaybackResources, options: { state: { playbackMode: 'original' | 'hls'; hlsPlaylistUrl: string | null; hlsPhase: TranscodeJobPhase; hlsVideoReady: boolean; setHlsError: React.Dispatch<React.SetStateAction<string | null>>; setHlsPhase: React.Dispatch<React.SetStateAction<TranscodeJobPhase>> }; setSourceResolution: React.Dispatch<React.SetStateAction<{ w: number; h: number } | null>>; log: (message: string, ...args: unknown[]) => void }) {
    const { hlsRef, hlsVideoRef, savedTimeRef, streamTokenRef } = resources;
    const { state, setSourceResolution, log } = options;
    const { playbackMode, hlsPlaylistUrl, hlsPhase, hlsVideoReady, setHlsError, setHlsPhase } = state;
    // ── Initialize hls.js when playlist is ready ─────────────────────
    useEffect(() => {
        if (playbackMode !== 'hls' || !hlsPlaylistUrl || hlsPhase !== 'ready') return;
        if (!hlsVideoReady) {
            log('hlsVideoRef not ready yet, waiting for callback ref...');
            return;
        }
        const video = hlsVideoRef.current;
        if (!video) return;

        log('Initializing HLS playback', { playlistUrl: hlsPlaylistUrl });

        // Seek to saved position
        const savedTime = savedTimeRef.current;

        const onHlsMetadata = () => {
            const v = hlsVideoRef.current;
            if (v) {
                log('HLS metadata', {
                    width: v.videoWidth,
                    height: v.videoHeight,
                    src: v.currentSrc,
                });
                // Capture source resolution for the badge
                if (v.videoWidth > 0 && v.videoHeight > 0) {
                    setSourceResolution(prev => prev || { w: v.videoWidth, h: v.videoHeight });
                }
            }
        };

        let disposed = false;
        let removeNativeListeners: (() => void) | null = null;

        void import('hls.js').then(({ default: HlsRuntime }) => {
            if (disposed) return;
            if (HlsRuntime.isSupported()) {
                const token = streamTokenRef.current;
                const hls = new HlsRuntime({
                    enableWorker: true,
                    lowLatencyMode: false,
                    backBufferLength: 90,
                    // ── Token propagation: append ?token=... to every /hls/ request ──
                    // Guard against URLs that already have a token param
                    xhrSetup: (xhr, url) => {
                        if (token && url.includes('/hls/') && !/[?&]token=/.test(url)) {
                            const sep = url.includes('?') ? '&' : '?';
                            xhr.open('GET', `${url}${sep}token=${encodeURIComponent(token)}`, true);
                        }
                    },
                });
                hlsRef.current = hls;
                let networkRecoveryAttempted = false;
                let mediaRecoveryAttempted = false;

                // WebView2 is more reliable when the MediaSource is attached before
                // the manifest request starts.
                hls.on(HlsRuntime.Events.MEDIA_ATTACHED, () => {
                    hls.loadSource(hlsPlaylistUrl);
                });

                hls.on(HlsRuntime.Events.MANIFEST_PARSED, () => {
                    log('HLS MANIFEST_PARSED, seeking to', savedTime);
                    onHlsMetadata();
                    if (savedTime > 0) video.currentTime = savedTime;
                    video.play().catch(() => {});
                });

                hls.on(HlsRuntime.Events.ERROR, (_event, data) => {
                    if (data.fatal) {
                        log('HLS fatal error', data.type, data.details);
                        console.error('[HLS] Fatal error:', data.type, data.details);

                        if (data.type === HlsRuntime.ErrorTypes.NETWORK_ERROR && !networkRecoveryAttempted) {
                            networkRecoveryAttempted = true;
                            hls.startLoad();
                            return;
                        }
                        if (data.type === HlsRuntime.ErrorTypes.MEDIA_ERROR && !mediaRecoveryAttempted) {
                            mediaRecoveryAttempted = true;
                            hls.recoverMediaError();
                            return;
                        }

                        setHlsError(`HLS playback error: ${data.details}`);
                        setHlsPhase('failed');
                    } else {
                        log('HLS non-fatal error', data.type, data.details);
                    }
                });
                hls.attachMedia(video);
            } else if (video.canPlayType('application/vnd.apple.mpegurl')) {
                // Native HLS fallback for engines without MediaSource support.
                const handleLoadedMetadata = () => {
                    onHlsMetadata();
                    if (savedTime > 0) video.currentTime = savedTime;
                    video.play().catch(() => {});
                };
                const handleNativeError = () => {
                    setHlsError(`Native HLS playback error${video.error?.message ? `: ${video.error.message}` : ''}`);
                    setHlsPhase('failed');
                };
                video.addEventListener('loadedmetadata', handleLoadedMetadata, { once: true });
                video.addEventListener('error', handleNativeError, { once: true });
                video.src = hlsPlaylistUrl;
                removeNativeListeners = () => {
                    video.removeEventListener('loadedmetadata', handleLoadedMetadata);
                    video.removeEventListener('error', handleNativeError);
                };
            } else {
                log('HLS not supported in this browser');
                setHlsError('HLS playback not supported in this browser');
                setHlsPhase('failed');
            }
        }).catch(() => {
            if (disposed) return;
            setHlsError('HLS playback module could not be loaded');
            setHlsPhase('failed');
        });

        return () => {
            disposed = true;
            removeNativeListeners?.();
            const activeHls = hlsRef.current;
            if (activeHls) {
                hlsRef.current = null;
                activeHls.destroy();
            }
        };
    }, [playbackMode, hlsPlaylistUrl, hlsPhase, hlsVideoReady, log]);

    return {  };
}
