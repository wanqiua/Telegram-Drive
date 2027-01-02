import { lazy, Suspense } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertCircle, Music, RotateCcw } from 'lucide-react';
import { sanitizeDisplayName } from '../../../../utils/displayName';
import { localPlayerPartOnly } from '../../../../services/localPlayer';
import type { UnifiedPlayerProps } from './types';
import type { useUnifiedRuntime } from './useUnifiedRuntime';
import type { useSegmentTimeline } from './useSegmentTimeline';
import type { useUnifiedSession } from './useUnifiedSession';
import type { useUnifiedWindow } from './useUnifiedWindow';
import { DirectMediaSlot } from './DirectMediaSlot';
import { LocalPlayerButton } from '../LocalPlayerButton';

const CompatibilityPlayer = lazy(() => import('../../dashboard/AdaptiveMediaPlayer').then(module => ({ default: module.AdaptiveMediaPlayer })));

interface Props { props: UnifiedPlayerProps; runtime: ReturnType<typeof useUnifiedRuntime>; segment: ReturnType<typeof useSegmentTimeline>; session: ReturnType<typeof useUnifiedSession>; playerWindow: ReturnType<typeof useUnifiedWindow> }
export function UnifiedPlayerStage({ props, runtime, segment, session, playerWindow }: Props) {
    const { file } = props;
    const { phase, failure, compatibility, setCompatibility, streamMode, displayMode, displayPart, wantsPlay } = runtime;
    const { folder, part, parts, playback, prefetch, Media, metadata, updateTime, updateBuffered, markPlaying, markWaiting, markSeeking, markPaused, ended, togglePlay } = segment;
    const { attempts, urls, currentUrl, hlsSession } = session;
    const { t } = useTranslation();
    const slotIndices = [...new Set([displayPart, part, part + 1])].filter(index => index >= 0 && index < parts.length);
    const isAudio = Media === 'audio';
    const audioPlaying = wantsPlay.current && phase === 'playing';
    return (
        <div className="media-window-stage" data-media-kind={isAudio ? 'audio' : 'video'} onDoubleClick={event => {
            if (!compatibility && !(event.target as HTMLElement).closest('button, input, select, .media-playback-recovery')) playerWindow.toggleFullscreen();
        }}>
            {isAudio && !compatibility && (
                <div className="media-audio-stage" data-playing={audioPlaying} onClick={togglePlay}>
                    <div className="media-audio-disc" aria-hidden="true"><Music size={42} strokeWidth={1.6} /></div>
                    <div className="media-audio-bars" aria-hidden="true"><span /><span /><span /><span /><span /></div>
                    <p className="media-audio-title" title={sanitizeDisplayName(file.name)}><bdi dir="auto">{sanitizeDisplayName(file.name)}</bdi></p>
                </div>
            )}
            {!compatibility && slotIndices.map(index => urls[index] && <DirectMediaSlot key={index} index={index} url={urls[index]} version={attempts[index] ?? 0} segment={segment} runtime={runtime} />)}
            {!compatibility && streamMode === 'direct' && prefetch >= 0 && urls[prefetch] && <Media key={'metadata:' + prefetch} src={urls[prefetch]} preload="metadata" aria-hidden="true" style={{ display: 'none' }} onLoadedMetadata={event => segment.probeMetadata(event.currentTarget, prefetch)} />}
            {!compatibility && hlsSession.info && <Media key={'hls:' + hlsSession.info.session_id} ref={hlsSession.attachMedia} playsInline preload="auto" className="h-full w-full object-contain"
                aria-hidden={displayMode === 'hls' ? undefined : true} style={displayMode === 'hls' ? undefined : { display: 'none' }}
                data-message-id={parts[part].message_id} data-part-index={part} data-active={streamMode === 'hls' ? 'true' : 'false'}
                onLoadedMetadata={event => { hlsSession.candidateReady(event.currentTarget); metadata(event.currentTarget, part, 'hls'); }}
                onCanPlay={event => { hlsSession.candidateReady(event.currentTarget); metadata(event.currentTarget, part, 'hls'); }}
                onTimeUpdate={event => updateTime(event.currentTarget, part, 'hls')}
                onProgress={event => updateBuffered(event.currentTarget, part, 'hls')}
                onWaiting={event => markWaiting(event.currentTarget, false, part, 'hls')}
                onStalled={event => markWaiting(event.currentTarget, true, part, 'hls')}
                onSeeking={event => markSeeking(event.currentTarget, part, 'hls')}
                onSeeked={event => { hlsSession.candidateReady(event.currentTarget); markSeeking(event.currentTarget, part, 'hls'); metadata(event.currentTarget, part, 'hls'); }}
                onPlaying={event => { hlsSession.candidateReady(event.currentTarget); markPlaying(event.currentTarget, part, 'hls'); }}
                onPause={event => markPaused(event.currentTarget, part, 'hls')}
                onEnded={event => ended(event.currentTarget, part, 'hls')}
                onError={hlsSession.fallback}
                onClick={togglePlay} />}
            {compatibility && currentUrl && <Suspense fallback={<div className="media-window-status" role="status"><div className="media-buffer-pill"><span className="media-buffer-spinner" aria-hidden="true" /><span>{t('viewer.preparing_stream')}</span></div></div>}><CompatibilityPlayer file={file} streamUrl={currentUrl} activeFolderId={folder} onClose={() => setCompatibility(false)} playback={playback} /></Suspense>}
            <div className={'media-player-hud' + (playerWindow.hud ? ' is-visible' : '')} aria-live="polite">{playerWindow.hud}</div>
            {!compatibility && runtime.handoffNotice && <p className="media-handoff-note" role="status">{t('viewer.local_player_handed_off')}{localPlayerPartOnly(runtime.handoffNotice) ? ' ' + t('viewer.local_player_part_only', { part: runtime.handoffNotice.targetPart + 1, total: runtime.handoffNotice.partCount }) : ''}</p>}
            {!compatibility && ['connecting', 'loading', 'buffering'].includes(phase) && <div className="media-window-status" role="status"><div className="media-buffer-pill"><span className="media-buffer-spinner" aria-hidden="true" /><span>{t(phase === 'buffering' ? 'viewer.buffering' : 'viewer.preparing_stream')}</span></div></div>}
            {phase === 'error' && !compatibility && <div className="media-window-status">
                <div className="media-playback-recovery" role="alert">
                    <div className="media-recovery-badge" aria-hidden="true"><AlertCircle size={20} strokeWidth={1.8} /></div>
                    <p className="media-recovery-text">{failure || t('viewer.playback_error')}</p>
                    <div className="media-recovery-actions"><button className="viewer-control" onClick={session.retryManually}><RotateCcw size={15} strokeWidth={1.8} aria-hidden="true" /><span>{t('common.retry')}</span></button>
                        <LocalPlayerButton file={file} ownerId={props.ownerId ?? playback.ownerId ?? undefined} folderId={folder} localPath={props.localPath}
                            getPosition={() => runtime.timeline.current.time} primaryOnly onOpened={segment.pause} />
                    </div>
                </div>
            </div>}
        </div>
    );
}
