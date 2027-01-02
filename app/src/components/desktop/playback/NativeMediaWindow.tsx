import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useTranslation } from 'react-i18next';
import { ThemeProvider } from '../../../context/ThemeContext';
import { SettingsProvider } from '../../../context/SettingsContext';
import { saveBeforeMediaClose, type MediaWindowRequest } from '../../../services/mediaWindow';
import { UnifiedMediaPlayer } from './UnifiedMediaPlayer';
import { previewFileKey } from '../../../services/previewNavigation';

export default function NativeMediaWindow() {
    return <ThemeProvider><SettingsProvider><Player /></SettingsProvider></ThemeProvider>;
}
function Player() {
    const { t } = useTranslation();
    const [request, setRequest] = useState<MediaWindowRequest | null>(null);
    const beforeClose = useRef<() => Promise<unknown>>(async () => {});
    const closing = useRef<Promise<void> | null>(null);
    const destroying = useRef(false);
    const registerBeforeClose = useCallback((save: () => Promise<unknown>) => { beforeClose.current = save; }, []);
    const forceClose = useCallback(() => {
        if (closing.current) return;
        closing.current = saveBeforeMediaClose(() => beforeClose.current(), () => {
            destroying.current = true;
            void getCurrentWindow().destroy().catch(() => getCurrentWindow().close());
        });
    }, []);
    useEffect(() => {
        const subscribed = getCurrentWindow().onCloseRequested(event => {
            if (destroying.current) return;
            event.preventDefault();
            forceClose();
        });
        return () => { void subscribed.then(stop => stop()); };
    }, [forceClose]);
    useEffect(() => {
        let live = true;
        let received = false;
        const subscribed = listen<MediaWindowRequest>('media-player-request', ({ payload }) => { if (live) { received = true; setRequest(payload); } });
        void subscribed.then(() => invoke<MediaWindowRequest>('cmd_media_window_snapshot')).then(payload => { if (live && !received) setRequest(payload); }).catch(() => { if (live) forceClose(); });
        return () => { live = false; void subscribed.then(stop => stop()); };
    }, [forceClose]);
    if (!request) return <div className="standalone-media-player"><div className="media-window-status" role="status"><div className="media-buffer-pill"><span className="media-buffer-spinner" aria-hidden="true" /><span>{t('viewer.preparing_stream')}</span></div></div></div>;
    const index = request.files.findIndex(file => previewFileKey(file) === previewFileKey(request.file));
    const switchTo = (offset: number) => { const file = request.files[index + offset]; if (file) setRequest({ ...request, file, localPath: undefined }); };
    return <UnifiedMediaPlayer key={request.ownerId + ':' + previewFileKey(request.file)} {...request} registerBeforeClose={registerBeforeClose}
        currentIndex={index} totalItems={request.files.length} onClose={forceClose}
        onPrev={index > 0 ? () => switchTo(-1) : undefined} onNext={index + 1 < request.files.length ? () => switchTo(1) : undefined}
        onPlayFile={file => setRequest({ ...request, file, localPath: undefined })} />;
}
