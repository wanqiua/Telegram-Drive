import { useTranslation } from 'react-i18next';
import { X, Pin, Minus, Square, Copy, Send } from 'lucide-react';
import { sanitizeDisplayName } from '../../../../utils/displayName';
import type { UnifiedPlayerProps } from './types';
import type { useSegmentTimeline } from './useSegmentTimeline';
import type { useUnifiedWindow } from './useUnifiedWindow';
import type { useUnifiedRuntime } from './useUnifiedRuntime';

interface Props { props: UnifiedPlayerProps; runtime: ReturnType<typeof useUnifiedRuntime>; segment: ReturnType<typeof useSegmentTimeline>; playerWindow: ReturnType<typeof useUnifiedWindow> }
export function UnifiedPlayerHeader({ props, runtime, segment, playerWindow }: Props) {
    const { file, localPath } = props;
    const { parts, part } = segment;
    const { native, nativeChrome, pinned, maximized, fullscreen, close, startDragging, toggleMaximize } = playerWindow;
    const { t } = useTranslation();
    return (
        <header className="media-window-header" data-player-chrome inert={runtime.compatibility} aria-hidden={runtime.compatibility || undefined}>
            <div className="media-window-titlebar" onPointerDown={event => { if (event.button === 0 && event.detail < 2) startDragging(); }} onDoubleClick={() => { if (nativeChrome && !fullscreen) toggleMaximize(); }}>
                <span className="media-window-brand-mark" aria-hidden="true"><Send size={14} strokeWidth={2} /></span>
                <h1 className="media-window-title" title={sanitizeDisplayName(file.name)}><bdi dir="auto">{sanitizeDisplayName(file.name)}</bdi></h1>
                {parts.length > 1 && <span className="media-part-pill">{t('viewer.part', { current: part + 1, total: parts.length })}</span>}
            </div>
            <p className="sr-only">{t(localPath ? 'playback.offline_source' : 'playback.remote_source')}{parts.length > 1 && ' · ' + t('viewer.part', { current: part + 1, total: parts.length })}</p>
            <nav className="media-window-actions" aria-label={t('player.window_controls')} hidden={fullscreen || (native && !nativeChrome)}>
                {nativeChrome && <button className="media-icon-button media-window-pin" aria-label={t('viewer.keep_on_top')} title={t('viewer.keep_on_top')} aria-pressed={pinned} onClick={playerWindow.togglePin}><Pin size={17} aria-hidden="true" /></button>}
                {nativeChrome && <span className="media-win-sep" aria-hidden="true" />}
                {nativeChrome && <><button className="media-icon-button" aria-label={t('player.minimize')} title={t('player.minimize')} onClick={playerWindow.minimize}><Minus size={17} aria-hidden="true" /></button>
                    <button className="media-icon-button" aria-label={t(maximized ? 'player.restore' : 'player.maximize')} title={t(maximized ? 'player.restore' : 'player.maximize')} onClick={toggleMaximize}>{maximized ? <Copy size={16} aria-hidden="true" /> : <Square size={16} aria-hidden="true" />}</button></>}
                <button className="media-icon-button media-window-close" aria-label={t('viewer.close_player')} title={t('viewer.close_player')} onClick={close}><X size={18} aria-hidden="true" /></button>
            </nav>
            {playerWindow.windowError && <p className="media-window-action-error" role="status">{t('player.window_failed')}</p>}
        </header>
    );
}
