import i18n from '../i18n';
import { useState, useEffect, useRef } from 'react';
import { useActionScope } from './useActionScope';
import { useDesktopTransferQueue } from './useDesktopTransferQueue';
import { invoke } from '@tauri-apps/api/core';
import { save, open } from '@tauri-apps/plugin-dialog';
import { toast } from 'sonner';
import { DownloadItem, FileEncryptionInfo, TelegramFile, VaultStatus } from '../types';
import { showFileDialogFallback, pickWithFallback, sanitizeFilename } from '../utils';
import { useSettings } from '../context/SettingsContext';
import type { Store } from '@tauri-apps/plugin-store';
import { useTranslation } from 'react-i18next';
import { revealItemInDir } from '@tauri-apps/plugin-opener';
import { useConfirm } from '../context/ConfirmContext';
import { formatBytes } from '../utils';
import { triggerHaptic } from '../services/feedback';
import { restoreDownloadQueue } from '../services/transferQueuePolicy';
import { userFacingError } from '../services/userFacingError';
import { clearTerminalTransfers, downloadItemToTransferRequest, enqueueDesktopTransfers, removeTerminalTransfer, supplyTransferPromptToken, transferBulkAction, transferItemAction, transferJobToDownloadItem, } from '../services/desktopTransferEngine';
interface FileDownloadOptions {
    ownerId: string | null;
    store: Store | null;
    networkAvailable?: boolean;
    waitingReason?: string;
}
export function useFileDownload({ ownerId, store, }: FileDownloadOptions) {
    const { t } = useTranslation();
    const ownerRef = useRef(ownerId);
    ownerRef.current = ownerId;
    const capture = useActionScope(ownerId ?? null);
    const isCurrent = capture();
    const ownsItem = (item: DownloadItem) => isCurrent() && Boolean(ownerId) && item.ownerId === ownerId;
    const requireCurrent = (): string => {
        if (!ownerId || !isCurrent())
            throw new Error('ACCOUNT_CHANGED');
        return ownerId;
    };
    const { queue: downloadQueue, acceptJobs } = useDesktopTransferQueue({
        ownerId, direction: 'download', project: transferJobToDownloadItem,
        onTransition: job => {
            if (job.origin) return;
                if (job.status === 'completed' && job.downloadOutcome === 'skipped') {
                    toast.info(t('downloadCollision.skipped'));
                }
                else if (job.status === 'completed') {
                    triggerHaptic('success');
                    toast.success(i18n.t('transfer_copy.downloaded', { name: job.filename }), job.savePath ? {
                        action: {
                            label: i18n.t('common.show_in_folder'),
                            onClick: () => { void revealItemInDir(job.savePath as string); },
                        },
                    } : undefined);
                    if (!webDavTipShownRef.current) {
                        webDavTipShownRef.current = true;
                        updateSetting('downloadWebdavTipSeen', true);
                        window.setTimeout(() => toast.info(i18n.t('transfer_copy.download_tip'), {
                            action: {
                                label: i18n.t('common.webdav_settings'),
                                onClick: () => window.dispatchEvent(new CustomEvent('telegram-drive-open-settings', { detail: { tab: 'webdav' } })),
                            },
                        }), 900);
                    }
                }
                else if (job.status === 'failed') {
                    toast.error(i18n.t('transfer_copy.download_failed', { name: job.filename }));
                }
                else if (job.status === 'waiting_for_unlock') {
                    toast.warning(t('settings.encryption_mode_passphrase'));
                }
        },
    });
    const [initialized, setInitialized] = useState(false);
    const initializingRef = useRef(false);
    const migrationOwnersRef = useRef(new Set<string>());
    const { settings, updateSetting } = useSettings();
    const { confirm, chooseDownloadCollision, promptSecret } = useConfirm();
    const lastDownloadDirectoryRef = useRef<string | null>(null);
    const webDavTipShownRef = useRef(settings.downloadWebdavTipSeen);
    const pendingDownloadsRef = useRef<Map<string, number>>(new Map());
    const downloadAttemptRef = useRef(0);
    useEffect(() => {
        webDavTipShownRef.current = settings.downloadWebdavTipSeen;
    }, [settings.downloadWebdavTipSeen]);
    const directoryFromPath = (path: string) => {
        const separator = path.includes('\\') ? '\\' : '/';
        const index = path.lastIndexOf(separator);
        return index > 0 ? path.slice(0, index) : path;
    };
    const joinPath = (directory: string, filename: string) => {
        const separator = directory.includes('\\') ? '\\' : '/';
        return directory.endsWith(separator) ? `${directory}${filename}` : `${directory}${separator}${filename}`;
    };
    useEffect(() => {
        setInitialized(false);
        initializingRef.current = false;
        pendingDownloadsRef.current.clear();
    }, [ownerId]);
    useEffect(() => {
        if (!ownerId || !store || initialized || initializingRef.current)
            return;
        if (migrationOwnersRef.current.has(ownerId)) {
            setInitialized(true);
            return;
        }
        let disposed = false;
        const current = () => !disposed && isCurrent();
        initializingRef.current = true;
        const cleanup = () => { disposed = true; initializingRef.current = false; };
        void store.get<DownloadItem[]>('downloadQueue').then(async (saved) => {
            if (!current())
                return;
            const pending = saved ? restoreDownloadQueue(saved.filter(item => item.ownerId === ownerId), false) : [];
            const prepared: DownloadItem[] = [];
            for (const item of pending) {
                if (!current())
                    return;
                if (item.savePath) {
                    prepared.push(item);
                    continue;
                }
                const selected = await save({
                    defaultPath: item.filename,
                    title: `Restore download: ${item.filename}`,
                });
                if (!current())
                    return;
                if (selected)
                    prepared.push({ ...item, savePath: selected });
            }
            if (prepared.length > 0) {
                if (!current())
                    return;
                await enqueueDesktopTransfers(prepared.map(downloadItemToTransferRequest));
                if (!current())
                    return;
                const migrated = new Set(prepared.map(item => item.id));
                const latest = await store.get<DownloadItem[]>('downloadQueue') ?? [];
                if (!current())
                    return;
                await store.set('downloadQueue', latest.filter(item => item.ownerId !== ownerId || !migrated.has(item.id)));
                if (!current())
                    return;
                await store.save();
            }
            if (!current())
                return;
            if (prepared.length > 0) {
                toast.info(i18n.t('transfer_copy.migrated_downloads', { count: prepared.length }));
            }
            migrationOwnersRef.current.add(ownerId);
            setInitialized(true);
        }).catch(error => {
            if (!current())
                return;
            console.error('[Download] Could not migrate the desktop recovery queue:', error);
            toast.error(i18n.t('transfer_copy.download_migrate_failed'));
            setInitialized(true);
        });
        return cleanup;
    }, [store, initialized, ownerId]);
    const enqueueDownloadItems = async (items: DownloadItem[]) => {
        if (items.length === 0)
            return;
        if (!isCurrent() || items.some(item => !ownsItem(item)))
            throw new Error("ACCOUNT_CHANGED");
        const jobs = await enqueueDesktopTransfers(items.map(downloadItemToTransferRequest));
        if (!isCurrent() || ownerRef.current !== ownerId) return;
        acceptJobs(jobs);
    };
    /** Masked request for a per-file passphrase; never uses a native prompt. */
    const requestFilePassphrase = (protectionMode: FileEncryptionInfo['protection_mode']) => promptSecret({
        title: t('settings.encryption_mode_passphrase'),
        message: protectionMode === 'vault_and_passphrase' ? t('settings.vault_is_locked') : undefined,
    });
    /**
     * `batch` lets a multi-file download ask for the passphrase once and reuse
     * it for every protected file; each file still gets its own single-use token.
     */
    const prepareDesktopCredential = async (messageId: number, folderId: number | null, batch?: {
        passphrase?: string;
        declined?: boolean;
    }) => {
        requireCurrent();
        const encryptionInfo = await invoke<FileEncryptionInfo>('cmd_get_file_encryption_info', {
            messageId,
            folderId,
            ownerId,
        });
        requireCurrent();
        const protectionMode = encryptionInfo.protection_mode;
        if (encryptionInfo.state === 'plain') {
            return { protectionMode, promptToken: undefined };
        }
        if (protectionMode === 'vault') {
            const vault = await invoke<VaultStatus>('cmd_get_vault_status').catch(() => null);
            requireCurrent();
            if (!vault?.is_unlocked) {
                toast.warning(t('settings.vault_is_locked'));
                return null;
            }
            return { protectionMode, promptToken: undefined };
        }
        let needsPassphrase = protectionMode === 'passphrase';
        if (protectionMode === 'vault_and_passphrase') {
            const vault = await invoke<VaultStatus>('cmd_get_vault_status').catch(() => null);
            requireCurrent();
            needsPassphrase = !vault?.is_unlocked;
        }
        if (!needsPassphrase)
            return { protectionMode, promptToken: undefined };
        if (batch?.declined)
            return null;
        const passphrase = batch?.passphrase ?? await requestFilePassphrase(protectionMode);
        if (!passphrase) {
            if (batch)
                batch.declined = true;
            return null;
        }
        if (batch)
            batch.passphrase = passphrase;
        requireCurrent();
        const promptToken = await invoke<number>('cmd_stage_file_passphrase', { passphrase });
        requireCurrent();
        return { protectionMode, promptToken };
    };
    const queueDownload = async (messageId: number, filename: string, folderId: number | null, fileSize?: number) => {
        requireCurrent();
        const actionOwnerId = requireCurrent();
        const downloadKey = `${actionOwnerId}:${folderId ?? 'home'}:${messageId}`;
        if (pendingDownloadsRef.current.has(downloadKey))
            return;
        const attemptId = ++downloadAttemptRef.current;
        pendingDownloadsRef.current.set(downloadKey, attemptId);
        const cleanName = sanitizeFilename(filename);
        try {
            let savePath: string | undefined;
            if (lastDownloadDirectoryRef.current) {
                const destination = lastDownloadDirectoryRef.current;
                const accepted = await confirm({
                    title: i18n.t('transfer_copy.download_file'),
                    message: i18n.t('transfer_copy.selection_summary', { count: 1, size: formatBytes(fileSize || 0), destination }),
                    confirmText: i18n.t('files.download'),
                    cancelText: i18n.t('transfer_copy.choose_location'),
                    variant: 'info',
                });
                if (accepted === null)
                    return;
                if (accepted)
                    savePath = joinPath(destination, cleanName);
            }
            if (!savePath) {
                const selected = await pickWithFallback(
                    () => save({ defaultPath: cleanName }),
                    () => {
                        if (pendingDownloadsRef.current.get(downloadKey) === attemptId)
                            pendingDownloadsRef.current.delete(downloadKey);
                        void queueDownload(messageId, filename, folderId, fileSize);
                    },
                    { errorTitle: 'Save dialog failed' },
                );
                if (!selected)
                    return;
                const accepted = await confirm({
                    title: i18n.t('transfer_copy.confirm_download'),
                    message: i18n.t('transfer_copy.selection_summary', { count: 1, size: formatBytes(fileSize || 0), destination: directoryFromPath(selected) }),
                    confirmText: i18n.t('files.download'),
                    variant: 'info',
                });
                if (!accepted)
                    return;
                savePath = selected;
                lastDownloadDirectoryRef.current = directoryFromPath(selected);
            }
            if (!isCurrent() || ownerRef.current !== actionOwnerId)
                throw new Error("ACCOUNT_CHANGED");
            const collisionPolicy = await chooseDownloadCollision();
            if (!collisionPolicy)
                return;
            if (!isCurrent() || ownerRef.current !== actionOwnerId)
                throw new Error("ACCOUNT_CHANGED");
            const credential = await prepareDesktopCredential(messageId, folderId);
            if (!credential)
                return;
            const newItem: DownloadItem = {
                id: crypto.randomUUID(),
                ownerId: actionOwnerId,
                messageId,
                filename: cleanName,
                folderId,
                status: 'pending',
                totalBytes: fileSize,
                savePath,
                collisionPolicy,
                protectionMode: credential?.protectionMode,
                promptToken: credential?.promptToken,
            };
            await enqueueDownloadItems([newItem]);
        } finally {
            if (pendingDownloadsRef.current.get(downloadKey) === attemptId)
                pendingDownloadsRef.current.delete(downloadKey);
        }
    };
    const queueBulkDownload = async (files: TelegramFile[], folderId: number | null) => {
        requireCurrent();
        const actionOwnerId = requireCurrent();
        const enqueueFiles = async (dir: string) => {
            if (!isCurrent() || ownerRef.current !== actionOwnerId)
                throw new Error("ACCOUNT_CHANGED");
            const collisionPolicy = await chooseDownloadCollision();
            if (!collisionPolicy)
                return;
            if (!isCurrent() || ownerRef.current !== actionOwnerId)
                throw new Error("ACCOUNT_CHANGED");
            const separator = dir.includes('\\') ? '\\' : '/';
            const newItems: DownloadItem[] = files.map(file => {
                const sanitizedName = sanitizeFilename(file.name);
                return {
                    id: crypto.randomUUID(),
                    ownerId: actionOwnerId,
                    messageId: file.id,
                    filename: sanitizedName,
                    folderId: file.folder_id === undefined ? folderId : file.folder_id,
                    status: 'pending' as const,
                    collisionPolicy,
                    savePath: dir.endsWith(separator) ? `${dir}${sanitizedName}` : `${dir}${separator}${sanitizedName}`
                };
            });
            const prepared: DownloadItem[] = [];
            const batch: {
                passphrase?: string;
                declined?: boolean;
            } = {};
            for (const item of newItems) {
                if (!isCurrent() || ownerRef.current !== actionOwnerId)
                    throw new Error("ACCOUNT_CHANGED");
                const credential = await prepareDesktopCredential(item.messageId, item.folderId, batch);
                requireCurrent();
                if (credential)
                    prepared.push({
                        ...item,
                        protectionMode: credential.protectionMode,
                        promptToken: credential.promptToken,
                    });
            }
            batch.passphrase = undefined;
            await enqueueDownloadItems(prepared);
            toast.info(i18n.t('transfer_copy.queued_downloads', { count: prepared.length }));
        };
        const totalSize = files.reduce((sum, file) => sum + (file.size || 0), 0);
        if (lastDownloadDirectoryRef.current) {
            const destination = lastDownloadDirectoryRef.current;
            const accepted = await confirm({
                title: i18n.t('transfer_copy.download_files'),
                message: i18n.t('transfer_copy.selection_summary', { count: files.length, size: formatBytes(totalSize), destination }),
                confirmText: i18n.t('files.download'),
                cancelText: i18n.t('transfer_copy.choose_location'),
                variant: 'info',
            });
            if (accepted === null)
                return;
            if (accepted) {
                await enqueueFiles(destination);
                return;
            }
        }
        const dirPath = await pickWithFallback(() => open({ directory: true, multiple: false, title: i18n.t('common.download_destination') }), () => queueBulkDownload(files, folderId), {
            errorTitle: 'Folder picker failed',
            onBrowserPicker: async () => {
                const paths = await showFileDialogFallback({ directory: true, multiple: false });
                if (paths.length === 0)
                    return null;
                const sep = paths[0].includes('\\') ? '\\' : '/';
                return paths[0].substring(0, paths[0].lastIndexOf(sep));
            },
        });
        if (!dirPath)
            return;
        const accepted = await confirm({
            title: i18n.t('transfer_copy.confirm_download'),
            message: i18n.t('transfer_copy.selection_summary', { count: files.length, size: formatBytes(totalSize), destination: dirPath }),
            confirmText: i18n.t('files.download'),
            variant: 'info',
        });
        if (!accepted)
            return;
        lastDownloadDirectoryRef.current = dirPath;
        await enqueueFiles(dirPath);
    };
    const clearFinished = () => {
        if (!ownerId || !isCurrent())
            return;
        void clearTerminalTransfers('download', true, ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        return;
    };
    const cancelAll = () => {
        if (!ownerId || !isCurrent())
            return;
        void transferBulkAction('cancel', 'download', ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        toast.info(i18n.t('transfer_copy.downloads_cancelled'));
        return;
    };
    const pauseAll = () => {
        if (!ownerId || !isCurrent())
            return;
        void transferBulkAction('pause', 'download', ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        toast.info(i18n.t('transfer_copy.downloads_paused'));
        return;
    };
    const resumeAll = () => {
        if (!ownerId || !isCurrent())
            return;
        void transferBulkAction('resume', 'download', ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        toast.info(i18n.t('transfer_copy.downloads_resumed'));
        return;
    };
    const cancelItem = (id: string) => {
        if (!ownerId || !isCurrent())
            return;
        void transferItemAction('cancel', id, ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        return;
    };
    const retryItem = async (id: string) => {
        if (!ownerId || !isCurrent())
            return;
        const item = downloadQueue.find(candidate => ownsItem(candidate) && candidate.id === id);
        if (!item)
            return;
        if (item.status === 'waiting_for_unlock') {
            const credential = await prepareDesktopCredential(item.messageId, item.folderId);
            requireCurrent();
            if (!credential)
                return;
            if (credential.promptToken) {
                await supplyTransferPromptToken(id, credential.promptToken);
                requireCurrent();
            }
        }
        await transferItemAction('retry', id, ownerId);
        return;
    };
    const pauseItem = (id: string) => {
        if (!ownerId || !isCurrent())
            return;
        void transferItemAction('pause', id, ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        return;
    };
    const resumeItem = (id: string) => {
        if (!ownerId || !isCurrent())
            return;
        void transferItemAction('resume', id, ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        return;
    };
    const removeItem = (id: string) => {
        if (!ownerId || !isCurrent())
            return;
        void removeTerminalTransfer(id, ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        return;
    };
    return {
        downloadQueue,
        queueDownload,
        queueBulkDownload,
        clearFinished,
        cancelAll,
        pauseAll,
        resumeAll,
        cancelItem,
        retryItem,
        pauseItem,
        resumeItem,
        removeItem,
    };
}
