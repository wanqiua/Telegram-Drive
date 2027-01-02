import { useState, useEffect, useLayoutEffect, useMemo, useRef, useCallback } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import type { TelegramFile } from '../../../types';
import { fileLocationKey, sourceFolder, renameKind } from '../../../services/fileIdentity';
import { isVideoFile } from '../../../utils';
import { isWindowsPlatform } from '../../../utils/platform';
import { useActionScope } from '../../../hooks/useActionScope';
import { useFileOperations } from '../../../hooks/useFileOperations';
import { useKeyboardShortcuts } from '../../../hooks/useKeyboardShortcuts';
import type { useTelegramConnection } from '../../../hooks/useTelegramConnection';
import type { useFileDownload } from '../../../hooks/useFileDownload';
import type { useFileSharing } from '../../../hooks/useFileSharing';
import type { useFileBrowsing } from './useFileBrowsing';
import type { useFilePreview } from './useFilePreview';
import type { useDashboardDialogs } from './useDashboardDialogs';

/** Selection, keyboard entry points and scoped bulk operations. */
export function useFileSelection(connection: ReturnType<typeof useTelegramConnection>, browsing: ReturnType<typeof useFileBrowsing>,
    preview: ReturnType<typeof useFilePreview>, dialogs: ReturnType<typeof useDashboardDialogs>,
    downloads: ReturnType<typeof useFileDownload>, sharing: ReturnType<typeof useFileSharing>, shortcutsEnabled: boolean) {
    const { accountId, activeFolderId, setActiveFolderId } = connection;
    const { activeSmartView, setActiveSmartView, displayedFiles, isCrossFolderView, setSearchTerm } = browsing;
    const { clearPreviews, handlePreview } = preview;
    const { setMoveRequest, setRenameRequest, renameRequest, setSplitRequest, setShowShortcuts } = dialogs;
    const { createBulkShares } = sharing;
    const { queueBulkDownload } = downloads;
    const captureMutationScope = useActionScope(accountId);
    const { t } = useTranslation();
    const windows = isWindowsPlatform();
    const selectableRecents = windows && activeSmartView === 'recents'
        && browsing.searchFilters.scope !== 'all' && !(browsing.tagScope === 'all' && browsing.tagFilters.length > 0);
    const selectionDisabled = isCrossFolderView && !selectableRecents;
    const [selectedKeys, setSelectedKeys] = useState<string[]>([]);
    const selectionKey = useCallback((file: TelegramFile) => fileLocationKey(file, activeFolderId), [activeFolderId]);
    const lastClickedKeyRef = useRef<string | null>(null);
    const filesByKey = useMemo(() => new Map(displayedFiles.map(file => [selectionKey(file), file])), [displayedFiles, selectionKey]);
    const selectedFiles = useMemo(() => selectedKeys.flatMap(key => {
        const file = filesByKey.get(key);
        return file ? [file] : [];
    }), [filesByKey, selectedKeys]);
    const clearSelection = useCallback(() => {
        lastClickedKeyRef.current = null;
        setSelectedKeys(keys => keys.length ? [] : keys);
    }, []);
    useLayoutEffect(() => {
        if (windows) clearSelection();
    }, [browsing.searchTerm, browsing.searchFilters, browsing.tagFilters, browsing.tagAny, browsing.tagScope, clearSelection, windows]);
    useLayoutEffect(() => {
        clearSelection();
        setMoveRequest(null);
    }, [accountId, activeFolderId, activeSmartView, isCrossFolderView, clearSelection, setMoveRequest]);
    useEffect(() => {
        let disposed = false;
        const subscription = listen('vault-locked', () => { if (!disposed) clearSelection(); });
        return () => {
            disposed = true;
            void subscription.then(unlisten => unlisten(), () => {});
        };
    }, [clearSelection]);
    useLayoutEffect(() => {
        setSelectedKeys(keys => keys.every(key => filesByKey.has(key)) ? keys : keys.filter(key => filesByKey.has(key)));
    }, [filesByKey]);
    const {
        handleDelete, handleBulkDelete, handleBulkDownload,
        handleMoveFiles, handleRenameFile: renameOwnedFile, handleDownloadFolder

    } = useFileOperations(activeFolderId, selectedKeys, setSelectedKeys, displayedFiles, selectionKey, queueBulkDownload, accountId);

    const handleBulkShare = useCallback(() => createBulkShares(
        selectedFiles.filter(file => file.type !== 'folder'),
        () => setSelectedKeys(current => current.filter(key => !selectedKeys.includes(key))),
    ), [createBulkShares, selectedFiles, selectedKeys]);

    const handleSelectAll = useCallback(() => {
        if (selectionDisabled) {
            toast.info(t('notifications.select_in_folder_only'));
            return;
        }
        setSelectedKeys([...filesByKey.keys()]);
    }, [filesByKey, selectionDisabled, t]);

    const handleKeyboardDelete = useCallback(() => {
        if (selectedKeys.length > 0 && !selectionDisabled) {
            handleBulkDelete();
        }
    }, [selectedKeys.length, selectionDisabled, handleBulkDelete]);

    const handleEscape = useCallback(() => {
        clearSelection();
        if (windows && selectedKeys.length > 0) return;
        setSearchTerm("");
        clearPreviews();
    }, [clearSelection, selectedKeys.length, clearPreviews, setSearchTerm, windows]);

    const handleFocusSearch = useCallback(() => {
        const searchInput = document.querySelector('input[data-file-search]') as HTMLInputElement;
        if (searchInput) {
            searchInput.focus();
            searchInput.select();
        }
    }, []);

    const handleEnter = useCallback(() => {
        if (selectedFiles.length !== 1) return;
        const [selected] = selectedFiles;
        if (selected.type === 'folder') {
            setActiveSmartView(null);
            setActiveFolderId(selected.id);
        } else {
            handlePreview(selected, displayedFiles);
        }
    }, [selectedFiles, displayedFiles, setActiveSmartView, setActiveFolderId, handlePreview]);


    const handleFileClick = (e: React.MouseEvent, file: TelegramFile, orderedFiles: TelegramFile[] = []) => {
        e.stopPropagation();
        const filesSource = orderedFiles.length > 0 ? orderedFiles : displayedFiles;
        const key = selectionKey(file);
        if (selectionDisabled) {
            if (file.type === 'folder') {
                clearSelection();
                setActiveSmartView(null);
                setActiveFolderId(file.id);
            } else if (isVideoFile(file.name, file.mime_type)) {
                setSelectedKeys([key]);
            } else {
                clearSelection();
                handlePreview(file, filesSource);
            }
            return;
        }

        if (e.shiftKey && lastClickedKeyRef.current !== null) {
            const start = filesSource.findIndex(candidate => selectionKey(candidate) === lastClickedKeyRef.current);
            const end = filesSource.findIndex(candidate => selectionKey(candidate) === key);
            if (start >= 0 && end >= 0) {
                const range = filesSource.slice(Math.min(start, end), Math.max(start, end) + 1);
                setSelectedKeys([...new Set(range.map(selectionKey))]);
                return;
            }
        }
        if (e.metaKey || e.ctrlKey) handleToggleSelection(file);
        else {
            lastClickedKeyRef.current = key;
            setSelectedKeys([key]);
        }
    }

    const handleFileDoubleClick = (_event: React.MouseEvent, file: TelegramFile, orderedFiles: TelegramFile[] = []) => {
        if (file.type === 'folder') {
            setActiveSmartView(null);
            setActiveFolderId(file.id);
            return;
        }
        handlePreview(file, orderedFiles.length > 0 ? orderedFiles : displayedFiles);
    };

    const handleToggleSelection = useCallback((file: TelegramFile) => {
        const key = selectionKey(file);
        lastClickedKeyRef.current = key;
        setSelectedKeys(keys => keys.includes(key) ? keys.filter(value => value !== key) : [...keys, key]);
    }, [selectionKey]);

    const handleFileMove = useCallback((file: TelegramFile) => {
        if (!accountId || !captureMutationScope()()) return;
        setMoveRequest({ ownerId: accountId, files: [{ ...file, folder_id: sourceFolder(file, activeFolderId) }] });
    }, [accountId, activeFolderId, captureMutationScope]);

    const handleOpenBulkMove = useCallback(() => {
        if (!accountId || !captureMutationScope()()) return;
        const files = selectedFiles
            .map(file => ({ ...file, folder_id: sourceFolder(file, activeFolderId) }));
        if (files.length && files.length === selectedKeys.length) setMoveRequest({ ownerId: accountId, files });
    }, [accountId, activeFolderId, captureMutationScope, selectedFiles, selectedKeys.length, setMoveRequest]);

    const handleRename = useCallback((file: TelegramFile) => {
        if (!accountId || !captureMutationScope()()) return;
        if (!renameKind(file)) return;
        setRenameRequest({ ownerId: accountId, file: { ...file, folder_id: sourceFolder(file, activeFolderId) } });
    }, [accountId, activeFolderId, captureMutationScope]);

    const handleMergeLegacySplit = useCallback(async (file: TelegramFile) => {
        if (!accountId || !captureMutationScope()()) return;
        const sameSource = selectedFiles.every(candidate => sourceFolder(candidate, activeFolderId) === sourceFolder(file, activeFolderId));
        const files = sameSource && selectedKeys.includes(selectionKey(file)) ? selectedFiles : [file];
        setSplitRequest({ ownerId: accountId, files, mode: 'telegram' });
    }, [accountId, activeFolderId, captureMutationScope, selectedFiles, selectedKeys, selectionKey, setSplitRequest]);

    const handleRenameSubmit = useCallback(async (newName: string) => {
        if (!renameRequest || renameRequest.ownerId !== accountId || !captureMutationScope()()) return;
        if (!await renameOwnedFile(renameRequest.file, newName)) throw new Error('ACCOUNT_CHANGED');
    }, [accountId, captureMutationScope, renameOwnedFile, renameRequest]);

    const handleKeyboardDownload = useCallback(() => {
        if (selectedKeys.length > 0) {
            handleBulkDownload();
        }
    }, [selectedKeys.length, handleBulkDownload]);

    const handleKeyboardShare = useCallback(() => {
        if (selectedKeys.length > 0) {
            handleBulkShare();
        }
    }, [selectedKeys.length, handleBulkShare]);

    const handleKeyboardRename = useCallback(() => {
        const [selected] = selectedFiles;
        if (selectedFiles.length === 1 && selected.type !== 'folder') handleRename(selected);
    }, [selectedFiles, handleRename]);

    useKeyboardShortcuts({
        onSelectAll: handleSelectAll,
        onDelete: handleKeyboardDelete,
        onEscape: handleEscape,
        onSearch: handleFocusSearch,
        onEnter: handleEnter,
        onDownload: handleKeyboardDownload,
        onShare: handleKeyboardShare,
        onRename: handleKeyboardRename,
        onShowShortcuts: () => setShowShortcuts(true),
        enabled: shortcutsEnabled
    });


    return { selectedFiles, selectionDisabled, selectableRecents, clearSelection,
        handleSelectAll, handleFileClick, handleFileDoubleClick, handleToggleSelection,
        handleFileMove, handleOpenBulkMove, handleRename, handleMergeLegacySplit, handleRenameSubmit, handleBulkShare,
        handleDelete, handleBulkDelete, handleBulkDownload, handleMoveFiles, handleDownloadFolder };
}
