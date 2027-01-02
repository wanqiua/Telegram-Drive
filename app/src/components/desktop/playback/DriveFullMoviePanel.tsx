import { useTranslation } from 'react-i18next';
import { X } from 'lucide-react';
import type { TelegramFile } from '../../../types';
import type { LocalPlayerOutcome } from '../../../services/localPlayer';
import { LocalPlayerButton } from './LocalPlayerButton';

export interface DriveFullMovieRequest {
    id: string;
    file: TelegramFile;
    ownerId: string;
    folderId: number | null;
}

/** Drive context-menu "open as full movie": shows preparation progress, cancel and failure recovery. */
export function DriveFullMoviePanel({ request, onClose, onOpened }: {
    request: DriveFullMovieRequest;
    onClose: () => void;
    onOpened?: (outcome: LocalPlayerOutcome) => void;
}) {
    const { t } = useTranslation();
    return (
        <div role="dialog" aria-label={t('viewer.open_full_movie')} className="media-full-movie-panel">
            <div className="media-full-movie-head">
                <strong>{t('viewer.open_full_movie')}</strong>
                <button type="button" className="quiet-control" aria-label={t('common.close')} onClick={onClose}><X size={16} aria-hidden="true" /></button>
            </div>
            <div className="media-full-movie-actions">
                <LocalPlayerButton file={request.file} ownerId={request.ownerId} folderId={request.folderId} getPosition={() => 0} autoStreamMode="full" onOpened={onOpened} />
            </div>
        </div>
    );
}
