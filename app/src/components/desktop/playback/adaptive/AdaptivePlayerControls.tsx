import { sanitizeDisplayName } from '../../../../utils/displayName';
import { X, Minimize2, Volume2, VolumeX, Volume1, Play } from 'lucide-react';
import { StreamingQuality, qualityLabel } from '../../../../types';
import { useAdaptiveStreaming } from '../../../../hooks/useAdaptiveStreaming';
import { FfmpegInstallNotice } from '../../../shared/FfmpegInstallNotice';
import { PlaybackControls } from '../PlaybackControls';
import i18n from '../../../../i18n';
import type { AdaptivePresentationState } from './presentationState';
import type { HlsPlayback } from './hls';
import type { AdaptivePresentation } from './presentation';
import type { ReactNode } from 'react';
import type { AdaptiveMediaPlayerProps } from './models';

export function AdaptivePlayerControls(props: { media: AdaptiveMediaPlayerProps; ui: AdaptivePresentationState; presentation: AdaptivePresentation; hls: HlsPlayback; streaming: ReturnType<typeof useAdaptiveStreaming>; qualitySelector: ReactNode; displayPhase: string; effectiveQuality: StreamingQuality; isHlsMode: boolean; hasVideoTrack: boolean }) {
    const { media, ui, presentation, hls, streaming, qualitySelector, displayPhase, effectiveQuality, isHlsMode, hasVideoTrack } = props;
    const { file, onClose, currentIndex, totalItems, playback } = media;
    const { isFullscreen, volume, isMuted, showVolumeSlider, setShowVolumeSlider } = ui;
    const { getActiveVideo, handleVolumeChange, toggleMute, exitFullscreen } = presentation;
    const { hlsQuality, transcodeCapabilities } = hls;
    const { tracks } = streaming;
    return <>
                {/* Fullscreen overlay toolbar */}
                {isFullscreen && (displayPhase !== 'error' && displayPhase !== 'failed') && (
                    <div className="pointer-events-none absolute inset-x-0 bottom-0 z-30 bg-gradient-to-t from-black/90 via-black/60 to-transparent p-4 pt-12">
                        <div className="flex items-center justify-between pointer-events-auto">
                            <div className="flex items-center gap-3">
                                {/* Play/Pause */}
                                <button
                                    onClick={() => {
                                        const video = getActiveVideo();
                                        if (video) video.paused ? video.play().catch(() => {}) : video.pause();
                                    }}
                                    className="viewer-control text-white/80"
                                    title={i18n.t('viewer.play_pause_shortcut')}
                                >
                                    <Play className="w-5 h-5" />
                                </button>

                                {/* Volume */}
                                <div className="flex items-center gap-1.5"
                                    onMouseEnter={() => setShowVolumeSlider(true)}
                                    onMouseLeave={() => setShowVolumeSlider(false)}
                                >
                                    <button onClick={toggleMute} className="viewer-control text-white/60" title={isMuted ? i18n.t('viewer.unmute') : i18n.t('viewer.mute')}>
                                        {isMuted || volume === 0 ? <VolumeX className="w-4 h-4" /> : volume < 0.5 ? <Volume1 className="w-4 h-4" /> : <Volume2 className="w-4 h-4" />}
                                    </button>
                                    <div className={`overflow-hidden transition-all duration-200 ${showVolumeSlider ? 'w-20 opacity-100' : 'w-0 opacity-0'}`}>
                                        <input
                                            type="range"
                                            min={0} max={1} step={0.05}
                                            value={isMuted ? 0 : volume}
                                            onChange={(e) => handleVolumeChange(parseFloat(e.target.value))}
                                            className="w-20 h-1 appearance-none bg-white/20 rounded-full cursor-pointer [&::-webkit-slider-thumb]:appearance-none [&::-webkit-slider-thumb]:w-3 [&::-webkit-slider-thumb]:h-3 [&::-webkit-slider-thumb]:rounded-full [&::-webkit-slider-thumb]:bg-white"
                                        />
                                    </div>
                                </div>

                                {/* File name */}
                                <span className="text-sm text-white/80 truncate max-w-[200px]"><bdi dir="auto">{sanitizeDisplayName(file.name)}</bdi></span>
                            </div>

                            <div className="flex items-center gap-2">
                                {/* Quality selector in fullscreen */}
                                {qualitySelector}

                                {/* Exit fullscreen */}
                                <button
                                    onClick={exitFullscreen}
                                    className="viewer-control"
                                    title={i18n.t('viewer.exit_fullscreen_shortcut')}
                                    aria-label={i18n.t("workspace.exit_fullscreen")}
                                >
                                    <Minimize2 className="w-5 h-5" />
                                </button>

                                {/* Close */}
                                <button
                                    onClick={onClose}
                                    className="viewer-control"
                                    title={i18n.t('viewer.close_shortcut')}
                                    aria-label={i18n.t('viewer.close_player')}
                                >
                                    <X className="w-5 h-5" />
                                </button>
                            </div>
                        </div>
                    </div>
                )}

                {/* Bottom bar: file info + volume + quality selector (non-fullscreen) */}
                {!isFullscreen && <div className="media-viewer-file-info w-full flex items-center justify-between gap-3">
                    <div className="min-w-0 flex-1 text-start">
                        <h3 className="truncate text-ui font-medium text-white" title={sanitizeDisplayName(file.name)}><bdi dir="auto">{sanitizeDisplayName(file.name)}</bdi></h3>
                        <p className="flex items-center gap-2 text-badge text-white/40">
                            {isHlsMode && hlsQuality && (
                                <span className="text-telegram-primary">{qualityLabel(hlsQuality, i18n.t('settings.original'))}</span>
                            )}
                            {hasVideoTrack && !isHlsMode && tracks.find(t => t.type === 'video') && (
                                <span>
                                    {tracks.find(t => t.type === 'video')?.width}p

                                </span>
                            )}
                            {typeof currentIndex === 'number' && typeof totalItems === 'number' && totalItems > 0 && (
                                <span>{currentIndex + 1}/{totalItems}</span>
                            )}
                        </p>
                    </div>

                    {/* Mode indicator + Quality selector */}
                    <div className="flex items-center gap-2">
                        {/* Playback mode badge */}
                        <span className={`text-[10px] font-medium px-1.5 py-0.5 rounded border ${
                            isHlsMode
                                ? 'text-emerald-400 bg-emerald-500/10 border-emerald-500/20'
                                : effectiveQuality !== 'original' && !transcodeCapabilities?.available
                                    ? 'text-amber-400 bg-amber-500/10 border-amber-500/20'
                                    : 'text-white/40 bg-white/5 border-white/10'
                        }`}>
                            {isHlsMode ? 'HLS' : effectiveQuality !== 'original' && !transcodeCapabilities?.available ? 'Throttled' : i18n.t("settings.original")}
                        </span>
                        {qualitySelector}
                    </div>
                </div>}

                {!isFullscreen && (
                    <FfmpegInstallNotice available={transcodeCapabilities?.available} variant="player" />
                )}

                {!isFullscreen && playback && <PlaybackControls playback={playback} />}

                {/* Keyboard shortcut hints */}
                {!isFullscreen && <div className="media-viewer-shortcuts flex flex-wrap items-center justify-center text-[10px] text-white/40 select-none">
                    <span className="flex items-center gap-1">
                        <kbd className="px-1 py-0.5 rounded bg-white/10 text-white/40 text-[9px] font-mono">← →</kbd> {i18n.t('viewer.navigate')}
                    </span>
                    <span className="flex items-center gap-1">
                        <kbd className="px-1 py-0.5 rounded bg-white/10 text-white/40 text-[9px] font-mono">{i18n.t('viewer.space')}</kbd> {i18n.t('viewer.play_pause')}
                    </span>
                    <span className="flex items-center gap-1">
                        <kbd className="px-1 py-0.5 rounded bg-white/10 text-white/40 text-[9px] font-mono">F</kbd> {i18n.t("workspace.fullscreen")}
                    </span>
                    <span className="flex items-center gap-1">
                        <kbd className="px-1 py-0.5 rounded bg-white/10 text-white/40 text-[9px] font-mono">Esc</kbd> {i18n.t("common.close")}
                    </span>
                    <span className="flex items-center gap-1">
                        <kbd className="px-1 py-0.5 rounded bg-white/10 text-white/40 text-[9px] font-mono">M</kbd> {i18n.t('viewer.mute')}
                    </span>
                    <span className="flex items-center gap-1">
                        <kbd className="px-1 py-0.5 rounded bg-white/10 text-white/40 text-[9px] font-mono">D</kbd> {i18n.t('viewer.debug')}
                    </span>
                </div>}
    </>;
}
