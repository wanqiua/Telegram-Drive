import { useEffect } from 'react';
import { useTranslation } from 'react-i18next';
import { ExternalLink, FolderOpen, MonitorPlay, Play, X } from 'lucide-react';
import type { TelegramFile } from '../../../types';
import { localPlayerPartOnly, localPlayerProgressText, type LocalPlayerMode, type LocalPlayerOptions, type LocalPlayerOutcome, type LocalPlayerStreamMode } from '../../../services/localPlayer';
import { useLocalPlayerHandoff } from '../../../hooks/useLocalPlayerHandoff';
import { playbackTime } from '../../../services/playbackHistory';
export { openLocalPlayer } from '../../../services/localPlayer';

interface Props {
    file: TelegramFile;
    ownerId?: string;
    folderId: number | null;
    localPath?: string;
    getPosition?: () => number;
    menuItems?: boolean;
    primaryOnly?: boolean;
    /** Explicit Drive "open as full movie" panel starts this request once on mount. */
    autoStreamMode?: LocalPlayerStreamMode;
    getTimeline?: () => Pick<LocalPlayerOptions, 'positionSecs' | 'durations' | 'currentPart' | 'partPositionSecs'>;
    onOpened?: (outcome: LocalPlayerOutcome, mode: LocalPlayerMode) => void;
}

export function LocalPlayerButton({ file, ownerId, folderId, localPath, getPosition, getTimeline, menuItems = false, primaryOnly = false, autoStreamMode, onOpened }: Props) {
    const { t } = useTranslation();
    const { busy, error, progress, handedOff, chosen, defaultPosition, failedFull, activeFull, choose, run, cancel } = useLocalPlayerHandoff({
        file, ownerId, folderId, localPath, getPosition, getTimeline, onOpened,
    });
    const parts = file.split_media?.parts;
    // Full-movie preparation only has a distinct meaning for multi-part movies.
    const multiPart = (parts?.length ?? 0) > 1;
    useEffect(() => {
        if (!autoStreamMode) return;
        void run('online', autoStreamMode);
        // Identity changes reset the handoff state above; the Drive panel mounts once per request.
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [autoStreamMode, ownerId, file.id, folderId, localPath]);
    const itemClass = menuItems ? 'media-menu-item' : 'viewer-control';
    const noteClass = menuItems ? 'media-menu-note' : 'media-playback-note';
    const step = localPlayerProgressText(progress, activeFull);
    const handedOffText = handedOff ? t('viewer.local_player_handed_off') + (localPlayerPartOnly(handedOff)
        ? ' ' + t('viewer.local_player_part_only', { part: handedOff.targetPart + 1, total: handedOff.partCount }) : '') : '';
    const extraActions = !primaryOnly || !chosen || error === 'viewer.local_player_path_invalid' || error === 'viewer.local_player_not_selected';
    return <>
        <button role={menuItems ? 'menuitem' : undefined} className={menuItems ? 'media-menu-item media-local-player-primary' : 'viewer-control media-local-player-primary'} disabled={busy || !ownerId} onClick={() => void run('online')}>
            <ExternalLink size={17} aria-hidden="true" /><span>{t('viewer.use_local_player')}</span>
        </button>
        {multiPart && <button role={menuItems ? 'menuitem' : undefined} className={itemClass} disabled={busy || !ownerId} onClick={() => void run('online', 'full')}>
            <ExternalLink size={17} aria-hidden="true" /><span>{t('viewer.open_full_movie')}</span>
        </button>}
        {extraActions && <button role={menuItems ? 'menuitem' : undefined} className={itemClass} disabled={busy} onClick={() => void choose()}>
            <FolderOpen size={17} aria-hidden="true" /><span>{t('viewer.choose_local_player')}</span>
        </button>}
        {!primaryOnly && <button role={menuItems ? 'menuitem' : undefined} className={itemClass} disabled={busy || !ownerId} onClick={() => void run(multiPart ? 'download-player' : 'download')}>
            <MonitorPlay size={17} aria-hidden="true" /><span>{t(multiPart ? 'viewer.download_merge_play' : 'viewer.download_open_default')}</span>
        </button>}
        {busy && <><span className={noteClass} role="status">{step.options ? t(step.key, step.options) : t(step.key)}</span>
            <button role={menuItems ? 'menuitem' : undefined} className={itemClass} onClick={cancel}><X size={17} aria-hidden="true" /><span>{t('viewer.cancel_local_prepare')}</span></button></>}
        {error && <>
            <span className={menuItems ? 'media-menu-error' : 'media-playback-note'} role="status">{t(error)}</span>
            {failedFull && <>
                <button role={menuItems ? 'menuitem' : undefined} className={itemClass} disabled={busy} onClick={() => void run('online')}>
                    <Play size={17} aria-hidden="true" /><span>{t('viewer.local_player_play_parts')}</span>
                </button>
                {primaryOnly && <button role={menuItems ? 'menuitem' : undefined} className={itemClass} disabled={busy} onClick={() => void run('download-player')}>
                    <MonitorPlay size={17} aria-hidden="true" /><span>{t('viewer.download_merge_play')}</span>
                </button>}
            </>}
        </>}
        {handedOff && <span className={noteClass} role="status">{handedOffText}</span>}
        {defaultPosition !== null && <span className={noteClass} role="status">{t('viewer.local_player_default_position', { time: playbackTime(defaultPosition * 1000) })}</span>}
    </>;
}
