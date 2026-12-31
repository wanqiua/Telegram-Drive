import i18n from '../i18n';
import { searchLocal } from '../services/localSearch';
import { renameKind, sourceFolder } from '../services/fileIdentity';
import { useCallback, useRef, type Dispatch, type SetStateAction } from 'react';
import { useActionScope } from './useActionScope';
import { showFileDialogFallback, pickWithFallback, sanitizeFilename } from '../utils';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { useQueryClient } from '@tanstack/react-query';
import { toast } from 'sonner';
import { useConfirm } from '../context/ConfirmContext';
import { TelegramFile } from '../types';
import { updateFileQueryData, invalidateOwnedFileQueries } from '../services/fileListRefresh';
import { userFacingError } from '../services/userFacingError';
import { useTranslation } from 'react-i18next';
import { isWindowsPlatform } from '../utils/platform';

// Switching accounts remounts the dashboard while a native move can still be in flight.
const movingOwners = new Set<string>();

export function useFileOperations<Key extends string | number>(
    activeFolderId: number | null,
    selectedIds: Key[],
    setSelectedIds: Dispatch<SetStateAction<Key[]>>,
    displayedFiles: TelegramFile[],
    queueBulkDownload?: (files: TelegramFile[], folderId: number | null) => void,
    ownerId: string | null = null,
    getSelectionKey?: (file: TelegramFile) => Key,
) {
    const queryClient = useQueryClient();
    const { confirm, promptSecret } = useConfirm();
    const { t } = useTranslation();
    const capture = useActionScope(ownerId);
    const selectionKey = useCallback((file: TelegramFile) => getSelectionKey ? getSelectionKey(file) : file.id, [getSelectionKey]);

    // Callbacks read current selection data without being recreated for every click.
    const selectedIdsRef = useRef(selectedIds);
    selectedIdsRef.current = selectedIds;
    const displayedFilesRef = useRef(displayedFiles);
    displayedFilesRef.current = displayedFiles;

    const deleteTarget = useCallback(async (file: TelegramFile, isCurrent: () => boolean) => {
        if (!ownerId || !isCurrent()) return false;
        const source = { ownerId, messageId: file.id, folderId: sourceFolder(file, activeFolderId) };
        if (file.is_multipart) {
            const { manage } = await import('../services/multipart');
            return manage(source, null, 'delete', promptSecret, isCurrent);
        }
        await invoke('cmd_delete_file', source);
        return isCurrent();
    }, [activeFolderId, ownerId, promptSecret]);

    const handleDelete = useCallback(async (target: TelegramFile | number) => {
        const isCurrent = capture();
        if (!ownerId || !isCurrent()) return;
        // Resolve the original target before confirmation. Reading current
        // lists afterwards can reinterpret the same message ID in another account.
        const file = typeof target === 'number'
            ? displayedFilesRef.current.find(candidate => candidate.id === target)
            : target;
        if (!file) { toast.error(t('common.operation_failed')); return; }
        const id = file.id;
        const sourceFolderId = sourceFolder(file, activeFolderId);
        if (!await confirm({
            title: t('operations.delete_file'), message: t('operations.delete_file_question'),
            fileNames: isWindowsPlatform() ? [file.name] : undefined,
            confirmText: i18n.t('files.delete'), variant: 'danger',
        }) || !isCurrent()) return;
        try {
            if (!await deleteTarget(file, isCurrent)) return;
            if (!isCurrent()) return;
            updateFileQueryData(queryClient, sourceFolderId, new Set([id]), () => null, ownerId);
            void invalidateOwnedFileQueries(queryClient, ownerId);
            toast.success(t('operations.file_deleted'));
        } catch (error) {
            if (isCurrent()) toast.error(userFacingError(error, t));
        }
    }, [activeFolderId, capture, confirm, deleteTarget, ownerId, queryClient, t]);

    const handleBulkDelete = useCallback(async () => {
        const isCurrent = capture();
        if (!ownerId || !isCurrent()) return;
        const keys = selectedIdsRef.current;
        if (keys.length === 0) return;
        const filesByKey = new Map(displayedFilesRef.current.map(file => [selectionKey(file), file]));
        const targets = keys.map(key => filesByKey.get(key))
            .filter((file): file is TelegramFile => Boolean(file))
            .sort((a, b) => Number(Boolean(b.is_multipart)) - Number(Boolean(a.is_multipart)))
            .map(file => ({ file, id: file.id, folderId: sourceFolder(file, activeFolderId) }));
        if (targets.length !== keys.length) { toast.error(t('common.operation_failed')); return; }
        if (!await confirm({
            title: t('operations.delete_files'), message: t('operations.delete_files_question', { count: targets.length }),
            fileNames: isWindowsPlatform() ? targets.map(target => target.file.name) : undefined,
            confirmText: t('operations.delete_all'), variant: 'danger',
        }) || !isCurrent()) return;
        let success = 0;
        let fail = 0;
        const deleted = new Set<string | number>();
        const deletedByFolder = new Map<number | null, number[]>();
        for (const target of targets) {
            if (!isCurrent()) return;
            try {
                if (!await deleteTarget(target.file, isCurrent)) break;
                if (!isCurrent()) return;
                success++;
                deleted.add(selectionKey(target.file));
                deletedByFolder.set(target.folderId, [...(deletedByFolder.get(target.folderId) ?? []), target.id]);
            } catch (error) {
                if (!isCurrent()) return;
                if (target.file.is_multipart) {
                    toast.error(userFacingError(error, t));
                    break;
                }
                fail++;
            }
        }
        if (!isCurrent()) return;
        setSelectedIds(current => current.filter(key => !deleted.has(key)));
        for (const [folderId, deletedIds] of deletedByFolder) {
            updateFileQueryData(queryClient, folderId, new Set(deletedIds), () => null, ownerId);
        }
        void invalidateOwnedFileQueries(queryClient, ownerId);
        if (success > 0) toast.success(t('operations.deleted_count',{count:success}));
        if (fail > 0) toast.error(t('operations.delete_failed_count',{count:fail}));
    }, [activeFolderId, capture, confirm, deleteTarget, ownerId, queryClient, selectionKey, setSelectedIds, t]);

    const handleRenameFile = useCallback(async (file: TelegramFile, newName: string) => {
        const isCurrent = capture();
        if (!ownerId || !isCurrent()) return false;
        const id = file.id;
        const folderId = sourceFolder(file, activeFolderId);
        try {
            const kind = renameKind(file);
            if (!kind) return false;
            await invoke('cmd_rename_file', { ownerId, messageId: id, folderId, newName, localOnly: kind === 'alias' });
            if (!isCurrent()) return false;
            // A vault lock can arrive before this IPC reply. Only a fresh,
            // authenticated listing may publish a protected display name.
            if (kind === 'remote') {
                updateFileQueryData(queryClient, folderId, new Set([id]), item => ({ ...item, name: newName }), ownerId);
                toast.success(t('operations.renamed', { name: newName }));
            }
            void invalidateOwnedFileQueries(queryClient, ownerId);
            return true;
        } catch (error) {
            if (isCurrent()) toast.error(userFacingError(error, t));
            return false;
        }
    }, [activeFolderId, capture, ownerId, queryClient, t]);

    const handleMoveFiles = useCallback(async (files: TelegramFile[], targetFolderId: number | null, onSuccess?: () => void, confirmLarge = false, copy = false) => {
        const isCurrent = capture();
        if (!ownerId || !isCurrent() || !files.length || movingOwners.has(ownerId)) return false;
        if (copy && (files.length !== 1 || !files[0].is_multipart)) return false;
        const bySource = new Map<number | null, Map<number, TelegramFile>>();
        for (const file of files) {
            const from = sourceFolder(file, activeFolderId);
            if (from === targetFolderId) continue;
            const group = bySource.get(from) ?? new Map<number, TelegramFile>();
            group.set(file.id, file);
            bySource.set(from, group);
        }
        const count = [...bySource.values()].reduce((total, group) => total + group.size, 0);
        if (count === 0) { toast.info(t('operations.already_in_folder')); return false; }
        const publishMove = (from: number | null, moved: TelegramFile[]) => {
            updateFileQueryData(queryClient, from, new Set(moved.map(file => file.id)), () => null, ownerId);
            const movedKeys = new Set(moved.map(selectionKey));
            setSelectedIds(current => current.filter(key => !movedKeys.has(key)));
        };
        let moved = 0;
        let attempted = false;
        movingOwners.add(ownerId);
        try {
            if (confirmLarge && count >= 10) {
                const accepted = await confirm({ title: t('operations.bulk_move'), message: t('operations.move_question', { count }), confirmText: t('operations.move_action', { count }), variant: 'info' });
                if (!accepted || !isCurrent()) return false;
            }
            // Resolve protected files before starting the ordinary batches.
            const multipart = files.filter(file => file.is_multipart && sourceFolder(file, activeFolderId) !== targetFolderId);
            if (multipart.length) {
                const { manage } = await import('../services/multipart');
                for (const file of multipart) {
                    if (!isCurrent()) return false;
                    const from = sourceFolder(file, activeFolderId);
                    const source = { ownerId, messageId: file.id, folderId: from };
                    attempted = true;
                    if (!await manage(source, targetFolderId, copy ? 'copy' : 'move', promptSecret, isCurrent)) return false;
                    if (!isCurrent()) return false;
                    if (!copy) {
                        publishMove(from, [file]);
                        moved++;
                    }
                }
            }
            for (const [sourceFolderId, group] of bySource) {
                const ordinary = [...group.values()].filter(file => !file.is_multipart);
                if (!ordinary.length) continue;
                if (!isCurrent()) return false;
                attempted = true;
                await invoke('cmd_move_files', { ownerId, messageIds: ordinary.map(file => file.id), sourceFolderId, targetFolderId });
                if (!isCurrent()) return false;
                publishMove(sourceFolderId, ordinary);
                moved += ordinary.length;
            }
            if (copy) toast.success(t('settings.done'));
            onSuccess?.();
            return true;
        } catch (error) {
            if (isCurrent()) toast.error(userFacingError(error, t));
            return false;
        } finally {
            movingOwners.delete(ownerId);
            if (attempted) void invalidateOwnedFileQueries(queryClient, ownerId);
            if (moved && isCurrent()) toast.success(t('operations.moved_count', { count: moved }));
        }
    }, [activeFolderId, capture, confirm, ownerId, promptSecret, queryClient, selectionKey, setSelectedIds, t]);

    const handleBulkDownload = useCallback(async () => {
        const keys = new Set<string | number>(selectedIdsRef.current);
        if (keys.size === 0) return;
        const targetFiles = displayedFilesRef.current.filter(file => keys.has(selectionKey(file)));
        if (targetFiles.length === 0) return;
        if (queueBulkDownload) {
            queueBulkDownload(targetFiles, activeFolderId);
            setSelectedIds([]);
            return;
        }
        const downloadToDir = async (dirPath: string) => {
            let successCount = 0;
            const sep = dirPath.includes('\\') ? '\\' : '/';
            for (const file of targetFiles) {
                const sanitizedName = sanitizeFilename(file.name);
                const filePath = dirPath.endsWith(sep) ? `${dirPath}${sanitizedName}` : `${dirPath}${sep}${sanitizedName}`;
                try {
                    await invoke('cmd_download_file', { req: { message_id: file.id, save_path: filePath, folder_id: sourceFolder(file, activeFolderId) } });
                    successCount++;
                } catch { }
            }
            toast.success(t('operations.downloaded_count',{count:successCount}));
            setSelectedIds([]);
        };
        try {
            const dirPath = await pickWithFallback(
                () => open({ directory: true, multiple: false, title: i18n.t('common.download_destination') }),
                () => handleBulkDownload(),
                {
                    errorTitle: 'Folder picker failed',
                    onBrowserPicker: async () => {
                        const paths = await showFileDialogFallback({ directory: true, multiple: false });
                        if (paths.length === 0) return null;
                        const sep = paths[0].includes('\\') ? '\\' : '/';
                        return paths[0].substring(0, paths[0].lastIndexOf(sep));
                    },
                },
            );
            if (!dirPath) return;
            await downloadToDir(dirPath);
        } catch (e) {
            toast.error(t('operations.bulk_download_failed',{error:String(e)}));
        }
    }, [activeFolderId, setSelectedIds, queueBulkDownload, selectionKey, t]);

    const handleBulkMove = useCallback(async (targetFolderId: number | null, onSuccess?: () => void) => {
        const keys = new Set<string | number>(selectedIdsRef.current);
        const files = displayedFilesRef.current.filter(file => keys.has(selectionKey(file)));
        if (files.length !== keys.size) return;
        await handleMoveFiles(files, targetFolderId, () => { setSelectedIds([]); onSuccess?.(); });
    }, [handleMoveFiles, selectionKey, setSelectedIds]);

    const handleDownloadFolder = useCallback(async () => {
        const files = displayedFilesRef.current;
        if (files.length === 0) {
            toast.info(t('operations.folder_empty'));
            return;
        }
        if (queueBulkDownload) {
            queueBulkDownload(files, activeFolderId);
            return;
        }
        const downloadToDir = async (dirPath: string) => {
            let successCount = 0;
            toast.info(t('operations.folder_downloading',{count:files.length}));
            const sep = dirPath.includes('\\') ? '\\' : '/';
            for (const file of files) {
                const sanitizedName = sanitizeFilename(file.name);
                const filePath = dirPath.endsWith(sep) ? `${dirPath}${sanitizedName}` : `${dirPath}${sep}${sanitizedName}`;
                try {
                    await invoke('cmd_download_file', { req: { message_id: file.id, save_path: filePath, folder_id: sourceFolder(file, activeFolderId) } });
                    successCount++;
                } catch { }
            }
            toast.success(t('operations.folder_download_complete',{count:successCount}));
        };
        try {
            const dirPath = await pickWithFallback(
                () => open({
                    directory: true, multiple: false, title: i18n.t('common.download_folder_to')
                }),
                () => handleDownloadFolder(),
                {
                    errorTitle: 'Folder picker failed',
                    onBrowserPicker: async () => {
                        const paths = await showFileDialogFallback({ directory: true, multiple: false });
                        if (paths.length === 0) return null;
                        const sep = paths[0].includes('\\') ? '\\' : '/';
                        return paths[0].substring(0, paths[0].lastIndexOf(sep));
                    },
                },
            );
            if (!dirPath) return;
            await downloadToDir(dirPath);
        } catch (e) {
            toast.error(userFacingError(e, t));
        }
    }, [activeFolderId, queueBulkDownload, t]);

    const handleGlobalSearch = useCallback(async (query: string) => {
        const isCurrent = capture();
        if (!ownerId || !isCurrent()) return [];
        try {
            const result = await searchLocal(ownerId, { query }, isCurrent);
            return isCurrent() ? result.files : [];
        } catch {
            return [];
        }
    }, [capture, ownerId]);

    return {
        handleDelete,
        handleBulkDelete,
        handleBulkDownload,
        handleBulkMove,
        handleMoveFiles,
        handleRenameFile,
        handleDownloadFolder,
        handleGlobalSearch,
    };
}
