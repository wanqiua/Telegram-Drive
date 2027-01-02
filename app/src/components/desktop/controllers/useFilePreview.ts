import { useState, useEffect, useLayoutEffect, useRef, useCallback } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import type { TelegramFile } from '../../../types';
import type { useFileBrowsing } from './useFileBrowsing';
import { isMediaFile, isPdfFile, isArchiveFile, isImageFile } from '../../../utils';
import { sourceFolder } from '../../../services/fileIdentity';
import { getAdjacentPreview, previewFileKey, samePreviewFile as sameFile } from '../../../services/previewNavigation';
import { hasNativeWindows, openNativeMediaWindow } from '../../../services/mediaWindow';
import { recordFileOpened, openExternalFile } from '../../../services/desktopFiles';

/** Preview sessions, adjacent navigation and the independent media window. */
export function useFilePreview(accountId: string | null, activeFolderId: number | null, browsing: ReturnType<typeof useFileBrowsing>) {
    const { activeSmartView, displayedFiles, fileLoadScopeRef } = browsing;
    const queryClient = useQueryClient();
    const { t } = useTranslation();
    const [previewFile, setPreviewFile] = useState<TelegramFile | null>(null);
    const [playingFile, setPlayingFile] = useState<TelegramFile | null>(null);
    const [pdfFile, setPdfFile] = useState<TelegramFile | null>(null);
    const [archiveViewFile, setArchiveViewFile] = useState<TelegramFile | null>(null);
    const [localPreview, setLocalPreview] = useState<{ key: string; path: string } | null>(null);
    const [previewContextFiles, setPreviewContextFiles] = useState<TelegramFile[]>([]);
    const [previewContextIndex, setPreviewContextIndex] = useState(-1);
    const [mediaPopup, setMediaPopup] = useState<Window | null>(null);
    const closeMediaPopup = useCallback(() => { setMediaPopup(null); setPlayingFile(null); }, []);
    const mediaOwner = useRef<string | null>(null);
    const clearPreviews = useCallback(() => { setPreviewFile(null); setPlayingFile(null); setPdfFile(null); setArchiveViewFile(null); }, []);
    useLayoutEffect(() => {
        setPreviewFile(null);
        if (!mediaPopup) setPlayingFile(null);
        setPdfFile(null);
        if (!mediaPopup) { setPreviewContextFiles([]); setPreviewContextIndex(-1); }
        setArchiveViewFile(null);
    }, [accountId, activeFolderId, activeSmartView]);
    useLayoutEffect(() => {
        if (mediaOwner.current && mediaOwner.current !== accountId) closeMediaPopup();
        mediaOwner.current = accountId;
    }, [accountId, closeMediaPopup]);
    useEffect(() => {
        let disposed = false;
        let stop: (() => void) | undefined;
        void listen('vault-locked', () => {
            if (disposed) return;
            const keepPlain = (file: TelegramFile | null) => file?.encryption_state === 'encrypted_unlocked' ? null : file;
            setPreviewFile(keepPlain); setPlayingFile(keepPlain); setPdfFile(keepPlain); setArchiveViewFile(keepPlain);
            setPreviewContextFiles(files => files.some(file => !keepPlain(file)) ? [] : files);
        }).then(unlisten => { if (disposed) unlisten(); else stop = unlisten; });
        return () => { disposed = true; stop?.(); };
    }, []);
    const handlePreview = (file: TelegramFile, orderedFiles?: TelegramFile[], localPath?: string) => {
        setLocalPreview(localPath ? { key: previewFileKey(file), path: localPath } : null);
        if (localPath && !isMediaFile(file.name) && !isPdfFile(file.name) && !isImageFile(file.name)) {
            setPlayingFile(null); setPreviewFile(null); setPdfFile(null); setArchiveViewFile(null);
            void openExternalFile(localPath).catch(() => toast.error(t('workspace.preview_failed')));
            return;
        }
        const sourceFolderId = sourceFolder(file, activeFolderId);
        const openedOwner = accountId;
        const openedGeneration = fileLoadScopeRef.current.generation;
        if (openedOwner) void recordFileOpened(openedOwner, file, sourceFolderId).then(() => {
            if (fileLoadScopeRef.current.generation === openedGeneration) return queryClient.invalidateQueries({
                queryKey: ['files', 'recents'], predicate: query => query.queryKey[query.queryKey.length - 1] === openedOwner,
            });
        }).catch(() => {});
        const contextFiles = (localPath ? [file] : orderedFiles || displayedFiles).filter((f) => f.type !== 'folder');
        const contextIndex = contextFiles.findIndex((candidate) => sameFile(candidate, file));

        setPreviewContextFiles(contextFiles);
        setPreviewContextIndex(contextIndex);

        const isMedia = isMediaFile(file.name);
        const isPdf = isPdfFile(file.name);
        const isArchive = isArchiveFile(file.name);

        if (isArchive) {
            setArchiveViewFile(file);
            setPreviewFile(null);
            setPlayingFile(null);
            setPdfFile(null);
        } else if (isMedia) {
            if (openedOwner && hasNativeWindows()) {
                void openNativeMediaWindow({ ownerId: openedOwner, file, activeFolderId: sourceFolderId, files: contextFiles.filter(candidate => isMediaFile(candidate.name)), localPath })
                    .catch(() => toast.error(t('workspace.preview_failed')));
            } else {
                const popup = mediaPopup && !mediaPopup.closed ? mediaPopup : window.open('/media-window.html', 'telegram-drive-media', 'popup,width=1000,height=720');
                if (!popup) { toast.error(t('viewer.window_blocked')); return; }
                popup.focus();
                setMediaPopup(popup);
                setPlayingFile(file);
            }
            setPreviewFile(null);
            setPdfFile(null);
            setArchiveViewFile(null);
        } else if (isPdf) {
            setPdfFile(file);
            setPreviewFile(null);
            setPlayingFile(null);
            setArchiveViewFile(null);
        } else {
            setPreviewFile(file);
            setPlayingFile(null);
            setPdfFile(null);
            setArchiveViewFile(null);
        }
    };

    const navigatePreview = useCallback((step: 1 | -1) => {
        const next = getAdjacentPreview(
            previewContextFiles,
            previewFile ?? playingFile ?? pdfFile ?? archiveViewFile,
            step,
        );
        if (!next) return;
        const nextFile = next.file;
        setPreviewContextIndex(next.index);

        const isMedia = isMediaFile(nextFile.name);
        const isPdf = isPdfFile(nextFile.name);
        const isArchive = isArchiveFile(nextFile.name);

        if (isArchive) {
            setArchiveViewFile(nextFile);
            setPreviewFile(null);
            setPlayingFile(null);
            setPdfFile(null);
        } else if (isMedia) {
            setPlayingFile(nextFile);
            setPreviewFile(null);
            setPdfFile(null);
            setArchiveViewFile(null);
        } else if (isPdf) {
            setPdfFile(nextFile);
            setPreviewFile(null);
            setPlayingFile(null);
            setArchiveViewFile(null);
        } else {
            setPreviewFile(nextFile);
            setPlayingFile(null);
            setPdfFile(null);
            setArchiveViewFile(null);
        }
    }, [previewContextFiles, previewFile, playingFile, pdfFile, archiveViewFile]);

    const handleNextPreview = useCallback(() => {
        navigatePreview(1);
    }, [navigatePreview]);

    const handlePrevPreview = useCallback(() => {
        navigatePreview(-1);
    }, [navigatePreview]);

    const previewNeighborFiles = useCallback(() => {
        if (previewContextFiles.length === 0) {
            return { nextFile: null as TelegramFile | null, prevFile: null as TelegramFile | null };
        }

        const currentFile = previewFile ?? playingFile ?? pdfFile ?? archiveViewFile;
        if (!currentFile) {
            return { nextFile: null as TelegramFile | null, prevFile: null as TelegramFile | null };
        }

        const currentIdx = previewContextFiles.findIndex((file) => sameFile(file, currentFile));
        if (currentIdx === -1) {
            return { nextFile: null as TelegramFile | null, prevFile: null as TelegramFile | null };
        }

        const nextIdx = (currentIdx + 1) % previewContextFiles.length;
        const prevIdx = (currentIdx - 1 + previewContextFiles.length) % previewContextFiles.length;

        return {
            nextFile: previewContextFiles[nextIdx] || null,
            prevFile: previewContextFiles[prevIdx] || null,
        };
    }, [previewContextFiles, previewFile, playingFile, pdfFile, archiveViewFile]);


    const previewNeighbors = previewNeighborFiles();
    return { previewFile, setPreviewFile, playingFile, pdfFile, setPdfFile, archiveViewFile, setArchiveViewFile, localPreview, previewContextFiles,
        previewContextIndex, mediaPopup, closeMediaPopup, clearPreviews, handlePreview, handleNextPreview, handlePrevPreview, previewNeighbors };
}
