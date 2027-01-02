import { sanitizeDisplayName } from '../../../utils/displayName';
import { useTranslation } from 'react-i18next';
import { lazy, useCallback } from 'react';
import { X, ChevronLeft, ChevronRight, AlertTriangle, Loader2, RefreshCw, StopCircle, Maximize2, Minimize2, Zap } from 'lucide-react';
import { StreamingQuality, qualityLabel } from '../../../types';
import { useAdaptiveStreaming } from '../../../hooks/useAdaptiveStreaming';
import { LazyFeatureBoundary } from '../../shared/LazyFeatureBoundary';
import i18n from '../../../i18n';
import type { AdaptiveMediaPlayerProps } from '../playback/adaptive/models';
import { useAdaptivePlaybackResources } from '../playback/adaptive/resources';
import { useAdaptivePresentationState } from '../playback/adaptive/presentationState';
import { useProgressiveRemux } from '../playback/adaptive/progressive';
import { useHlsPlayback } from '../playback/adaptive/hls';
import { useAdaptivePresentation } from '../playback/adaptive/presentation';
import { useAdaptiveSourceLifecycle } from '../playback/adaptive/source';
import { AdaptivePlayerControls } from '../playback/adaptive/AdaptivePlayerControls';

const QualitySelector = lazy(() => import('../../shared/QualitySelector').then(module => ({
    default: module.QualitySelector,
})));
const MediaPlayerStats = lazy(() => import('./MediaPlayerStats'));

export function AdaptiveMediaPlayer({
    file,
    activeFolderId,
    onClose,
    onNext,
    onPrev,
    currentIndex,
    totalItems,
    streamUrl,
    playback,
}: AdaptiveMediaPlayerProps) {
    useTranslation();
    const media = { file, activeFolderId, onClose, onNext, onPrev, currentIndex, totalItems, streamUrl, playback };
    const resources = useAdaptivePlaybackResources();
    const ui = useAdaptivePresentationState();
    const progressive = useProgressiveRemux(resources, { file, activeFolderId, streamUrl });
    const streaming = useAdaptiveStreaming(progressive.restartStreamUrl, file.name, progressive.progressiveCallback);
    const { videoRef: mseVideoRef, phase: msePhase, error: mseError, tracks, loadProgress, currentQuality, setQuality, adaptiveMode, setAdaptiveMode, measuredKbps, useFallback, fallbackUrl, abort: abortMse } = streaming;
    const log = useCallback((msg: string, ...args: unknown[]) => {
        if (import.meta.env.DEV) console.debug(`[AdaptivePlayer] ${msg}`, ...args);
    }, []);
    // Wire late-bound refs for the progressive handler
    resources.logRef.current = log;
    resources.abortMseRef.current = abortMse;
    const hls = useHlsPlayback(resources, { file, activeFolderId, streamUrl, playback, mseVideoRef, abortMse, setQuality, progressive, setSourceResolution: ui.setSourceResolution, log });
    const presentation = useAdaptivePresentation(resources, { file, activeFolderId, playback, onClose, onNext, onPrev, streaming, hls, ui, log });
    useAdaptiveSourceLifecycle(resources, { file, activeFolderId, streamUrl, progressive, ui });
    const { hlsVideoRef, containerRef } = resources;
    const { isFullscreen, sourceResolution, playingResolution, debugOverlay, clearingCache } = ui;
    const { fmp4Remuxing, playbackConfirmed, originalPlaybackError, markPlaybackConfirmed, handleOriginalPlaybackError } = progressive;
    const { playbackMode, hlsQuality, hlsPhase, hlsProgress, hlsError, transcodeCapabilities, hlsVariantStates, hlsVideoCallbackRef, handleQualityChange, cancelTranscode, retryTranscode } = hls;
    const { sourceHeight, handleClearTranscodeCache, toggleFullscreen } = presentation;
    const originalVideoCallbackRef = useCallback((el: HTMLVideoElement | null) => {
        mseVideoRef.current = el;
        playback?.attachMedia(el);
    }, [mseVideoRef, playback?.attachMedia]);

    // ── Determine current display state ──────────────────────────────
    const isHlsMode = playbackMode === 'hls';
    const hasVideoTrack = tracks.some(t => t.type === 'video');
    const isMseLoading = msePhase === 'loading' || msePhase === 'initializing';
    const isHlsLoading = hlsPhase === 'preparing' || hlsPhase === 'caching' || hlsPhase === 'transcoding';
    const originalDisplayPhase: string = originalPlaybackError
        ? 'error'
        : useFallback
            ? (playbackConfirmed ? 'playing' : 'loading')
            : (isMseLoading ? 'loading' : msePhase);
    const displayPhase: string = isHlsMode ? hlsPhase : originalDisplayPhase;
    const displayError: string | null = isHlsMode ? hlsError : (originalPlaybackError || mseError);
    const showOriginalVideo = !isHlsMode && !useFallback;

    // Build the effective quality label
    const effectiveQuality: StreamingQuality = isHlsMode ? (hlsQuality || 'original') : currentQuality;

    // Suspend only the controls. Switching layouts or opening diagnostics
    // must not suspend the playing media element.
    const qualitySelector = !useFallback && displayPhase !== 'error' && displayPhase !== 'failed' && (
        <LazyFeatureBoundary nonModal>
            <QualitySelector
                currentQuality={effectiveQuality}
                onChange={handleQualityChange}
                adaptiveMode={adaptiveMode}
                onToggleAdaptive={() => setAdaptiveMode(!adaptiveMode)}
                measuredSpeedKbps={measuredKbps}
                transcodeCapabilities={transcodeCapabilities}
                variantStates={hlsVariantStates}
                sourceHeight={sourceHeight}
            />
        </LazyFeatureBoundary>
    );

    return (
        <div
            className={`viewer-overlay fixed inset-0 z-[200] animate-in fade-in duration-150 ${isFullscreen ? 'p-0' : 'flex items-center justify-center p-4'}`}
            onClick={onClose}
        >
            <div ref={containerRef} role="dialog" aria-modal="true" aria-label={sanitizeDisplayName(file.name)} tabIndex={-1} className={`relative ${isFullscreen ? 'fixed inset-0 w-screen h-screen max-w-none' : 'media-viewer-shell w-full max-w-6xl flex flex-col items-center'}`} onClick={e => e.stopPropagation()}>
                {/* Nav buttons */}
                <button onClick={onPrev} className={`viewer-navigation absolute start-2 top-1/2 z-10 -translate-y-1/2 ${isFullscreen ? 'start-4' : ''}`} title={i18n.t('viewer.previous_shortcut')} aria-label={i18n.t('viewer.previous_file')}>
                    <ChevronLeft className="h-5 w-5 rtl:rotate-180" />
                </button>
                <button onClick={onNext} className={`viewer-navigation absolute end-2 top-1/2 z-10 -translate-y-1/2 ${isFullscreen ? 'end-4' : ''}`} title={i18n.t('viewer.next_shortcut')} aria-label={i18n.t('viewer.next_file')}>
                    <ChevronRight className="h-5 w-5 rtl:rotate-180" />
                </button>
                <div className={`viewer-toolbar z-30 ${isFullscreen ? 'absolute end-4 top-4' : 'relative mb-2 self-end shrink-0'}`}>
                    <button
                        onClick={toggleFullscreen}
                        className="viewer-control"
                        title={isFullscreen ? i18n.t('viewer.exit_fullscreen_shortcut') : i18n.t('viewer.fullscreen_shortcut')}
                        aria-label={isFullscreen ? i18n.t("workspace.exit_fullscreen") : i18n.t('viewer.enter_fullscreen')}
                    >
                        {isFullscreen ? <Minimize2 className="w-5 h-5" /> : <Maximize2 className="w-5 h-5" />}
                    </button>
                    <button
                        data-modal-autofocus
                        onClick={onClose}
                        className="viewer-control"
                        title={i18n.t('viewer.close_shortcut')}
                        aria-label={i18n.t('viewer.close_player')}
                    >
                        <X className="w-5 h-5" />
                    </button>
                </div>

                {/* Video container */}
                <div className={`relative flex items-center justify-center overflow-hidden bg-black ${isFullscreen ? 'h-full w-full rounded-none shadow-none' : 'viewer-panel media-viewer-stage aspect-video w-full'}`}>
                    {/* fMP4 remux loading overlay */}
                    {fmp4Remuxing && !useFallback && !playbackConfirmed && (
                        <div className="flex flex-col items-center gap-4 text-white absolute inset-0 bg-black/80 z-10">
                            <Zap className="w-10 h-10 text-telegram-primary animate-pulse" />
                            <div className="flex flex-col items-center gap-1">
                                <p className="text-sm font-medium">{i18n.t('viewer.loading_video')}</p>
                                <p className="text-[11px] text-white/30 mt-1">
                                    {i18n.t('common.loading')}
                                </p>
                            </div>
                        </div>
                    )}

                    {/* Error display */}
                    {(isHlsMode || !playbackConfirmed) && (displayPhase === 'error' || displayPhase === 'failed') && (
                        <div className="flex flex-col items-center gap-3 text-white px-8">
                            <AlertTriangle className="w-10 h-10 text-red-400" />
                            <p className="text-sm text-red-400 font-medium">{i18n.t('viewer.playback_error')}</p>
                            <p className="text-xs text-white/40 text-center max-w-md">{displayError || i18n.t('transfer_copy.unknown_error')}</p>
                            {isHlsMode && (
                                <button onClick={retryTranscode} className="mt-2 flex items-center gap-2 px-3 py-1.5 bg-white/10 hover:bg-white/20 rounded-lg text-xs font-medium transition-colors">
                                    <RefreshCw className="w-3.5 h-3.5" />
                                    {i18n.t("common.retry")}
                                </button>
                            )}
                        </div>
                    )}

                    {/* Loading overlay */}
                    {isHlsLoading && (
                        <div className="flex flex-col items-center gap-4 text-white absolute inset-0 bg-black/80 z-10">
                            <Loader2 className="w-10 h-10 text-telegram-primary animate-spin" />
                            <div className="flex flex-col items-center gap-1">
                                <p className="text-sm font-medium">
                                    {hlsPhase === 'preparing' ? i18n.t('common.loading') + ' ' + hlsQuality :
                                     hlsPhase === 'caching' ? i18n.t('activity.status_downloading') :
                                     hlsPhase === 'transcoding' ? i18n.t('viewer.loading_video') + ' ' + hlsQuality : ''}
                                </p>
                                {hlsProgress > 0 && (
                                    <div className="flex items-center gap-2">
                                        <div className="w-32 h-1.5 bg-white/10 rounded-full overflow-hidden">
                                            <div className="h-full bg-telegram-primary rounded-full transition-all duration-300" style={{ width: `${Math.round(hlsProgress * 100)}%` }} />
                                        </div>
                                        <span className="text-[11px] text-white/40">{Math.round(hlsProgress * 100)}%</span>
                                    </div>
                                )}
                                {hlsPhase === 'preparing' && <p className="text-[11px] text-white/30 mt-1">{i18n.t('common.loading')}</p>}
                            </div>
                            <button
                                onClick={cancelTranscode}
                                className="mt-3 flex items-center gap-1.5 px-3 py-1.5 bg-white/10 hover:bg-red-500/20 text-white/60 hover:text-red-400 rounded-lg text-xs font-medium transition-all border border-white/10 hover:border-red-500/30"
                                title={i18n.t('common.cancel')}
                            >
                                <StopCircle className="w-3.5 h-3.5" />
                                {i18n.t("common.cancel")}
                            </button>
                        </div>
                    )}

                    {/* MSE loading overlay (original mode) */}
                    {showOriginalVideo && isMseLoading && (
                        <div className="flex flex-col items-center gap-4 text-white absolute inset-0 bg-black/80 z-10">
                            <Loader2 className="w-10 h-10 text-telegram-primary animate-spin" />
                            <div className="flex flex-col items-center gap-1">
                                <p className="text-sm font-medium">{i18n.t('viewer.loading_video')}</p>
                                {loadProgress > 0 && (
                                    <div className="flex items-center gap-2">
                                        <div className="w-32 h-1.5 bg-white/10 rounded-full overflow-hidden">
                                            <div className="h-full bg-telegram-primary rounded-full transition-all duration-300" style={{ width: `${loadProgress}%` }} />
                                        </div>
                                        <span className="text-[11px] text-white/40">{loadProgress}%</span>
                                    </div>
                                )}
                                <p className="text-[11px] text-white/30 mt-1">
                                    {i18n.t('common.loading')}
                                </p>
                            </div>
                        </div>
                    )}

                    {/* Fallback: native <video> (non-MP4 or no MSE support) */}
                    {useFallback && !isHlsMode && (
                        <video
                            ref={playback?.attachMedia}
                            src={fallbackUrl}
                            controls
                            controlsList="nodownload"
                            autoPlay
                            className="w-full h-full object-contain"
                            onLoadedData={markPlaybackConfirmed}
                            onCanPlay={markPlaybackConfirmed}
                            onPlaying={markPlaybackConfirmed}
                            onError={handleOriginalPlaybackError}
                        />
                    )}

                    {/* HLS video element — rendered as soon as HLS mode is active so attachMedia works */}
                    {isHlsMode && (
                        <video
                            ref={hlsVideoCallbackRef}
                            controls={hlsPhase === 'ready'}
                            controlsList="nodownload"
                            autoPlay
                            onLoadedData={markPlaybackConfirmed}
                            onPlaying={markPlaybackConfirmed}
                            className={`w-full h-full object-contain ${hlsPhase === 'ready' ? 'opacity-100' : 'opacity-0 absolute inset-0 pointer-events-none'}`}
                        />
                    )}

                    {/* MSE video element (original mode, hidden during loading/error/HLS) */}
                    {showOriginalVideo && (
                        <video
                            ref={originalVideoCallbackRef}
                            controls
                            controlsList="nodownload"
                            autoPlay
                            onLoadedData={markPlaybackConfirmed}
                            onCanPlay={markPlaybackConfirmed}
                            onPlaying={markPlaybackConfirmed}
                            className={`w-full h-full object-contain ${(isMseLoading || msePhase === 'error') ? 'opacity-0' : 'opacity-100'}`}
                        />
                    )}

                    {/* Quality and diagnostics stay anchored to the video stage. */}
                    {(displayPhase === 'playing' || displayPhase === 'ready') && (
                        <div className={`absolute ${isFullscreen ? 'bottom-16 left-4' : 'top-3 end-3'} z-20 flex max-w-[calc(100%_-_1.5rem)] flex-wrap items-center justify-end gap-2`}>
                            {/* Quality / mode badge */}
                            <div className="px-2.5 py-1 rounded-full bg-black/60 backdrop-blur-sm border border-white/10 text-xs font-medium text-white/90 shadow-lg pointer-events-none">
                                {isHlsMode && hlsQuality ? qualityLabel(hlsQuality, i18n.t('settings.original')) : `${qualityLabel(effectiveQuality, i18n.t('settings.original'))}${measuredKbps > 0 && effectiveQuality !== 'original' ? ` · ${(measuredKbps / 1000).toFixed(0)}k` : ''}`}
                            </div>
                            {/* Resolution badge */}
                            {(sourceResolution || playingResolution) && (
                                <div className="px-2.5 py-1 rounded-full bg-black/60 backdrop-blur-sm border border-white/10 text-[10px] font-medium text-white/70 shadow-lg pointer-events-none flex items-center gap-1.5">
                                    {sourceResolution && (
                                        <span>{i18n.t('viewer.source')} {sourceResolution.w}×{sourceResolution.h}</span>
                                    )}
                                    {playingResolution && (!sourceResolution || playingResolution.w !== sourceResolution.w || playingResolution.h !== sourceResolution.h) && (
                                        <span>{i18n.t('viewer.playing')} {playingResolution.w}×{playingResolution.h}</span>
                                    )}
                                </div>
                            )}
                        </div>
                    )}

                    {/* Debug overlay (lower-left, toggle with D key) */}
                    {debugOverlay && (
                        <LazyFeatureBoundary nonModal>
                            <MediaPlayerStats
                                videoRef={isHlsMode ? hlsVideoRef : mseVideoRef}
                                isFullscreen={isFullscreen}
                                isHlsMode={isHlsMode}
                                measuredKbps={measuredKbps}
                                effectiveQuality={effectiveQuality}
                                canTranscode={!!transcodeCapabilities?.available}
                                playingResolution={playingResolution}
                                sourceResolution={sourceResolution}
                                fileName={file.name}
                                clearingCache={clearingCache}
                                onClearCache={handleClearTranscodeCache}
                            />
                        </LazyFeatureBoundary>
                    )}

                </div>

                <AdaptivePlayerControls media={media} ui={ui} presentation={presentation} hls={hls} streaming={streaming} qualitySelector={qualitySelector} displayPhase={displayPhase} effectiveQuality={effectiveQuality} isHlsMode={isHlsMode} hasVideoTrack={hasVideoTrack} />
            </div>
        </div>
    );
}
