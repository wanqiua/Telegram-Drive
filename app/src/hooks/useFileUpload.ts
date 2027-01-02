import { transferError } from '../services/transferError';
import i18n from '../i18n';
import { useState, useEffect, useLayoutEffect, useRef } from 'react';
import { useActionScope } from './useActionScope';
import { useDesktopTransferQueue } from './useDesktopTransferQueue';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { useQueryClient } from '@tanstack/react-query';
import { toast } from 'sonner';
import { DropUploadResult, DroppedPathValidation, QueueItem, UploadProtectionIntent } from '../types';
import { showFileDialogFallback, pickWithFallback } from '../utils';
import { useSettings } from '../context/SettingsContext';
import type { Store } from '@tauri-apps/plugin-store';
import { useTranslation } from 'react-i18next';
import { useUploadChoice } from '../context/UploadChoiceContext';
import { useConfirm } from '../context/ConfirmContext';
import { triggerHaptic } from '../services/feedback';
import { restoreUploadQueue } from '../services/transferQueuePolicy';
import { userFacingError } from '../services/userFacingError';
import { invalidateFolderFileQueries } from '../services/fileListRefresh';
import { effectiveVideoUploadMode } from '../services/videoUploadMode';
import { clearTerminalTransfers, configureDesktopTransferLimits, enqueueDesktopTransfers, removeTerminalTransfer, retryFailedUpload, supplyTransferPromptToken, transferBulkAction, transferItemAction, transferJobToUploadItem, uploadItemToTransferRequest, } from '../services/desktopTransferEngine';
interface RetryFailedSummary {
    queued: number;
    skipped: number;
    failed: number;
    remaining: number;
}
type RetryOutcome = 'queued' | 'skipped' | 'stopped';
interface FileUploadOptions {
    ownerId: string | null;
    activeFolderId: number | null;
    store: Store | null;
    networkAvailable?: boolean;
    waitingReason?: string;
}
export function useFileUpload({ ownerId, activeFolderId, store, }: FileUploadOptions) {
    const { t } = useTranslation();
    const ownerRef = useRef(ownerId);
    ownerRef.current = ownerId;
    const capture = useActionScope(ownerId ?? null);
    const isCurrent = capture();
    const ownsItem = (item: QueueItem) => isCurrent() && Boolean(ownerId) && item.ownerId === ownerId;
    const requireCurrent = (): string => {
        if (!ownerId || !isCurrent())
            throw new Error('ACCOUNT_CHANGED');
        return ownerId;
    };
    const queryClient = useQueryClient();
    const { settings, hasStoredSettings } = useSettings();
    const { chooseUploadProtection } = useUploadChoice();
    const protectionScopeRef = useRef<AbortController | null>(null);
    useLayoutEffect(() => {
        const controller = new AbortController();
        protectionScopeRef.current = controller;
        return () => {
            controller.abort();
            if (protectionScopeRef.current === controller)
                protectionScopeRef.current = null;
        };
    }, [ownerId]);
    const { confirm, promptSecret } = useConfirm();
    const { queue: uploadQueue, acceptJobs } = useDesktopTransferQueue({
        ownerId, direction: 'upload', project: transferJobToUploadItem,
        onTransition: job => {
                // Folder Sync reports its own outcomes in the Sync panel; its
                // transfers only refresh the folder they changed.
                if (job.origin) {
                    if (job.status === 'completed') {
                        void invalidateFolderFileQueries(queryClient, job.folderId, job.ownerId);
                    }
                }
                else if (job.status === 'completed') {
                    triggerHaptic('success');
                    void invalidateFolderFileQueries(queryClient, job.folderId, job.ownerId);
                }
                else if (job.status === 'failed') {
                    toast.error(t('transfer_copy.upload_failed', { name: job.filename, error: transferError(job, t) }));
                }
                else if (job.status === 'waiting_for_unlock') {
                    toast.warning(t('settings.encryption_mode_passphrase'));
                }
        },
    });
    const [initialized, setInitialized] = useState(false);
    const [retryingFailed, setRetryingFailed] = useState(false);
    const retryingItemsRef = useRef(new Map<string, () => boolean>());
    const retryBatchRef = useRef<{
        ownerId: string;
        stopped: boolean;
        done: Promise<void>;
    } | null>(null);
    const initializingRef = useRef(false);
    const migrationOwnersRef = useRef(new Set<string>());
    const uploadQueueRef = useRef(uploadQueue);
    uploadQueueRef.current = uploadQueue;
    useEffect(() => {
        setRetryingFailed(false);
        return () => {
            const batch = retryBatchRef.current;
            if (batch && batch.ownerId === ownerId) {
                batch.stopped = true;
                retryBatchRef.current = null;
            }
        };
    }, [ownerId]);
    useEffect(() => {
        setInitialized(false);
        initializingRef.current = false;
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
        void store.get<QueueItem[]>('uploadQueue').then(async (saved) => {
            if (!current())
                return;
            const pending = saved ? restoreUploadQueue(saved.filter(item => item.ownerId === ownerId), false) : [];
            if (pending.length > 0) {
                await enqueueDesktopTransfers(pending.map(uploadItemToTransferRequest));
                if (!current())
                    return;
                const migrated = new Set(pending.map(item => item.id));
                const latest = await store.get<QueueItem[]>('uploadQueue') ?? [];
                if (!current())
                    return;
                await store.set('uploadQueue', latest.filter(item => item.ownerId !== ownerId || !migrated.has(item.id)));
                if (!current())
                    return;
                await store.save();
                if (!current())
                    return;
                toast.info(i18n.t('transfer_copy.migrated_uploads', { count: pending.length }));
            }
            if (current()) {
                migrationOwnersRef.current.add(ownerId);
                setInitialized(true);
            }
        }).catch(error => {
            if (!current())
                return;
            console.error('[Upload] Could not migrate the desktop recovery queue:', error);
            toast.error(i18n.t('transfer_copy.upload_migrate_failed'));
            setInitialized(true);
        });
        return cleanup;
    }, [store, initialized, ownerId]);
    useEffect(() => {
        if (!ownerId || !hasStoredSettings)
            return;
        void configureDesktopTransferLimits(settings.maxConcurrentUploads || 1, settings.maxConcurrentDownloads || 1, settings.strictUploadOrder).catch(error => console.error('[Transfer] Could not update concurrency limits:', error));
    }, [ownerId, hasStoredSettings, settings.maxConcurrentDownloads, settings.maxConcurrentUploads, settings.strictUploadOrder]);
    const enqueueUploadItems = async (items: QueueItem[]) => {
        if (items.length === 0)
            return;
        if (!isCurrent() || items.some(item => !ownsItem(item)))
            throw new Error("ACCOUNT_CHANGED");
        // Capture the policy for new uploads only. Queue migration and retries
        // must preserve the original intent, even if settings have since changed.
        const requests = items.map(item => uploadItemToTransferRequest({ ...item, dedupMode: settings.dedupMode }));
        const jobs = await enqueueDesktopTransfers(requests);
        if (!isCurrent() || ownerRef.current !== ownerId) return;
        acceptJobs(jobs);
    };
    const cleanupResumableSource = async (item: QueueItem) => {
        if (item.tempZipPath) {
            try {
                await invoke('cmd_delete_temp_zip', { path: item.tempZipPath });
            }
            catch {
            }
        }

    };
    const stageProtectionForFiles = async (count: number, requestedMode = settings.encryptionDefaultMode, throwOnFailure = false, protectMetadata = settings.encryptionProtectMetadata): Promise<UploadProtectionIntent[] | null> => {
        requireCurrent();
        const mode = requestedMode;
        const base: UploadProtectionIntent = {
            mode,
            protectMetadata,
        };
        if (mode !== 'passphrase' && mode !== 'vault_and_passphrase') {
            return Array.from({ length: count }, () => ({ ...base }));
        }
        const accepted = await confirm({
            title: t('settings.encryption_disclaimer_title'),
            message: t('settings.encryption_disclaimer_body'),
            variant: 'info',
        });
        if (!accepted)
            return null;
        requireCurrent();
        // One masked request covers the whole batch; the value stays in memory
        // only long enough to stage a single-use token per file.
        const passphrase = await promptSecret({
            title: t('settings.encryption_mode_passphrase'),
            message: t('settings.min_passphrase_length'),
            confirmEntry: true,
            minBytes: 8,
        });
        if (!passphrase)
            return null;
        requireCurrent();
        try {
            const tokens = await Promise.all(Array.from({ length: count }, () => invoke<number>('cmd_stage_file_passphrase', { passphrase })));
            requireCurrent();
            return tokens.map(promptToken => ({ ...base, promptToken }));
        }
        catch (error) {
            requireCurrent();
            if (throwOnFailure)
                throw error;
            toast.error(userFacingError(error, t));
            return null;
        }
    };
    const chooseAndStageProtection = async (count: number): Promise<UploadProtectionIntent[] | null> => {
        requireCurrent();
        const controller = protectionScopeRef.current;
        if (!controller)
            return null;
        const selection = await chooseUploadProtection(count, { signal: controller.signal, isCurrent });
        if (!isCurrent() || !selection)
            return null;
        return stageProtectionForFiles(count, selection.mode, false, selection.protectMetadata);
    };
    /** Queues a set of file paths with an explicit, non-secret protection intent. */
    const queueFiles = async (paths: string[], destinationFolderId: number | null = activeFolderId, actionOwnerId: string = requireCurrent()): Promise<number> => {
        if (!paths || paths.length === 0)
            return 0;
        if (!isCurrent() || !actionOwnerId || ownerRef.current !== actionOwnerId)
            throw new Error("ACCOUNT_CHANGED");
        const protection = await chooseAndStageProtection(paths.length);
        if (!protection)
            return 0;
        const newItems: QueueItem[] = paths.map((path, index) => ({
            id: crypto.randomUUID(), ownerId: actionOwnerId, path,
            folderId: destinationFolderId, status: 'pending', protection: protection[index],
            videoUploadMode: effectiveVideoUploadMode(path, protection[index], settings.videoUploadMode),
            videoFilenameCaption: settings.videoFilenameCaption,
        }));
        requireCurrent();
        await enqueueUploadItems(newItems);
        toast.info(t('notifications.uploads_queued', { count: paths.length }));
        return paths.length;
    };
    const handleManualUpload = async () => {
        requireCurrent();
        const actionOwnerId = requireCurrent();
        const destinationFolderId = activeFolderId;
        const paths = await pickWithFallback(async () => {
            const selected = await open({ multiple: true, directory: false });
            if (!selected)
                return null;
            return Array.isArray(selected) ? selected : [selected];
        }, () => handleManualUpload(), {
            errorTitle: 'File picker failed',
            onBrowserPicker: async () => {
                const fallbackPaths = await showFileDialogFallback({ directory: false, multiple: true });
                return fallbackPaths.length > 0 ? fallbackPaths : null;
            },
        });
        requireCurrent();
        if (paths && paths.length > 0) {
            await queueFiles(paths, destinationFolderId, actionOwnerId);
        }
    };
    /** Queue files dropped from the OS file manager (drag-and-drop upload) */
    const handleDropUpload = async (paths: string[]): Promise<DropUploadResult> => {
        requireCurrent();
        const actionOwnerId = requireCurrent();
        if (!paths || paths.length === 0)
            return { queued: 0, rejected: [] };
        // Snapshot the destination before validation or an encryption prompt can yield.
        const destinationFolderId = activeFolderId;
        let validation: DroppedPathValidation;
        try {
            validation = await invoke<DroppedPathValidation>('cmd_validate_dropped_paths', { paths });
            requireCurrent();
        }
        catch (error) {
            requireCurrent();
            toast.error(userFacingError(error, t));
            return { queued: 0, rejected: [] };
        }
        if (validation.rejected.length > 0) {
            toast.warning(t('notifications.drop_rejected', { count: validation.rejected.length }));
        }
        const queued = await queueFiles(validation.accepted, destinationFolderId, actionOwnerId);
        return {
            queued,
            rejected: validation.rejected,
            cancelled: validation.accepted.length > 0 && queued === 0,
        };
    };
    const handleFolderUpload = async () => {
        requireCurrent();
        const actionOwnerId = requireCurrent();
        const destinationFolderId = activeFolderId;
        const folderPath = await pickWithFallback(async () => {
            const selected = await open({ multiple: false, directory: true, title: i18n.t('common.upload_folder_picker') });
            if (!selected)
                return null;
            const fp = Array.isArray(selected) ? selected[0] : selected;
            return fp || null;
        }, () => handleFolderUpload(), {
            errorTitle: 'Folder picker failed',
            onBrowserPicker: async () => {
                const fallbackPaths = await showFileDialogFallback({ directory: true, multiple: true });
                if (fallbackPaths.length > 0) {
                    // HTML folder picker returns individual file paths, not a folder path.
                    // We can't zip without a folder path, so files upload individually.
                    toast.info(t('notifications.folder_zip_browser_fallback'));
                    await queueFiles(fallbackPaths, destinationFolderId, actionOwnerId);
                }
                return null; // Already handled via queueFiles — signal that the main flow should stop
            },
        });
        requireCurrent();
        if (!folderPath)
            return;
        const folderName = folderPath.split('/').pop() || folderPath.split('\\').pop() || 'folder';
        if (settings.zipFolders) {
            toast.info(t('notifications.zipping_folder', { name: folderName }));
            try {
                const zipPath = await invoke<string>('cmd_zip_folder', { folderPath });
                if (!isCurrent()) {
                    await invoke('cmd_delete_temp_zip', { path: zipPath }).catch(() => undefined);
                    return;
                }
                const protection = await chooseAndStageProtection(1);
                if (!protection) {
                    await invoke('cmd_delete_temp_zip', { path: zipPath }).catch(() => { });
                    return;
                }
                const item: QueueItem = {
                    id: crypto.randomUUID(),
                    ownerId: actionOwnerId,
                    path: zipPath,
                    folderId: destinationFolderId,
                    status: 'pending',
                    tempZipPath: zipPath,
                    protection: protection[0],
                };
                if (!isCurrent()) {
                    await cleanupResumableSource(item);
                    return;
                }
                await enqueueUploadItems([item]);
                toast.success(t('notifications.queued_zip_upload', { name: folderName }));
            }
            catch (e) {
                if (!ownerId || !isCurrent())
                    return;
                console.error('[Upload] Zip error:', e);
                toast.error(userFacingError(e, t));
            }
        }
        else {
            toast.info(t('notifications.folder_upload_requires_zip'));
        }
    };
    const stopRetryBatch = async () => {
        const batch = retryBatchRef.current;
        if (batch)
            batch.stopped = true;
        if (batch)
            await batch.done;
    };
    const cancelAll = async () => {
        if (!ownerId || !isCurrent())
            return;
        await stopRetryBatch();
        if (!ownerId || !isCurrent())
            return;
        void transferBulkAction('cancel', 'upload', ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        toast.info(i18n.t('transfer_copy.uploads_cancelled'));
        return;
    };
    const pauseAll = async () => {
        if (!ownerId || !isCurrent())
            return;
        await stopRetryBatch();
        if (!ownerId || !isCurrent())
            return;
        void transferBulkAction('pause', 'upload', ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        toast.info(i18n.t('transfer_copy.uploads_paused'));
        return;
    };
    const resumeAll = () => {
        if (!ownerId || !isCurrent())
            return;
        void transferBulkAction('resume', 'upload', ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        toast.info(i18n.t('transfer_copy.uploads_resumed'));
        return;
    };
    const clearFinished = () => {
        if (!ownerId || !isCurrent())
            return;
        void clearTerminalTransfers('upload', true, ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        return;
    };
    const cancelItem = (id: string) => {
        if (!ownerId || !isCurrent())
            return;
        void transferItemAction('cancel', id, ownerId).catch(error => { if (isCurrent())
            toast.error(userFacingError(error, t)); });
        return;
    };
    const runRetry = async (id: string, failedOnly = false, stopped?: () => boolean): Promise<RetryOutcome> => {
        const retryable = (item: QueueItem) => failedOnly ? item.status === 'error' : ['error', 'cancelled', 'waiting_for_unlock'].includes(item.status);
        const eligible = () => uploadQueueRef.current.find(item => ownsItem(item) && item.id === id && retryable(item));
        if (!isCurrent() || stopped?.())
            return 'stopped';
        if (retryingItemsRef.current.get(id)?.())
            return 'skipped';
        const item = eligible();
        if (!item)
            return 'skipped';
        retryingItemsRef.current.set(id, isCurrent);
        try {
            let protection = item.protection;
            let promptToken: number | undefined;
            if (protection?.mode === 'passphrase' || protection?.mode === 'vault_and_passphrase') {
                const staged = await stageProtectionForFiles(1, protection.mode, failedOnly);
                requireCurrent();
                if (!staged)
                    return failedOnly ? 'stopped' : 'skipped';
                protection = { ...staged[0], protectMetadata: protection.protectMetadata };
                promptToken = protection.promptToken;
            }
            requireCurrent();
            if (stopped?.())
                return 'stopped';
            if (!eligible())
                return 'skipped';
            if (failedOnly) {
                const result = await retryFailedUpload(id, ownerId!, promptToken);
                return result.retried ? 'queued' : 'skipped';
            }
            if (protection?.promptToken) {
                await supplyTransferPromptToken(id, protection.promptToken);
                requireCurrent();
            }
            await transferItemAction('retry', id, requireCurrent());
            return 'queued';
        }
        finally {
            if (retryingItemsRef.current.get(id) === isCurrent)
                retryingItemsRef.current.delete(id);
        }
    };
    const retryItem = async (id: string) => {
        if (retryBatchRef.current)
            return;
        try {
            await runRetry(id);
        }
        catch (error) {
            if (isCurrent() && !String(error).includes('ACCOUNT_CHANGED'))
                toast.error(userFacingError(error, t));
        }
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
    const retryFailed = async (): Promise<RetryFailedSummary | undefined> => {
        if (!isCurrent() || !ownerId || retryBatchRef.current)
            return;
        const ids = uploadQueueRef.current.filter(item => ownsItem(item) && item.status === 'error').map(item => item.id);
        if (!ids.length)
            return;
        let finish!: () => void;
        const batch = { ownerId, stopped: false, done: new Promise<void>(resolve => { finish = resolve; }) };
        const summary: RetryFailedSummary = { queued: 0, skipped: 0, failed: 0, remaining: ids.length };
        retryBatchRef.current = batch;
        setRetryingFailed(true);
        let accountChanged = false;
        try {
            for (const id of ids) {
                if (!isCurrent() || batch.stopped)
                    break;
                try {
                    const result = await runRetry(id, true, () => batch.stopped);
                    if (!isCurrent() || result === 'stopped')
                        break;
                    summary[result]++;
                }
                catch (error) {
                    if (!isCurrent() || String(error).includes('ACCOUNT_CHANGED')) {
                        accountChanged = true;
                        break;
                    }
                    if (String(error).includes('Transfer was not found') || !uploadQueueRef.current.some(item => ownsItem(item) && item.id === id && item.status === 'error'))
                        summary.skipped++;
                    else
                        summary.failed++;
                }
                summary.remaining--;
            }
            if (isCurrent() && !accountChanged)
                toast.info(t('activity.retry_failed_summary', { ...summary }));
            return summary;
        }
        finally {
            if (retryBatchRef.current === batch) {
                retryBatchRef.current = null;
                if (isCurrent())
                    setRetryingFailed(false);
            }
            finish();
        }
    };
    const handleUrlUpload = async (url: string, folderId: number | null) => {
        requireCurrent();
        const actionOwnerId = requireCurrent();
        if (!url || !url.trim())
            return;
        let filename: string;
        try {
            filename = new URL(url).pathname.split('/').pop() || 'remote_file';
        }
        catch {
            filename = url.split('/').pop() || 'remote_file';
        }
        const protection = await chooseAndStageProtection(1);
        if (!protection)
            return;
        const item: QueueItem = {
            id: crypto.randomUUID(),
            ownerId: actionOwnerId,
            path: filename,
            url: url.trim(),
            folderId: folderId,
            status: 'pending' as const,
            protection: protection[0],
            // The response may reveal a video filename via Content-Disposition
            // even when the URL itself has no extension. Rust applies this
            // preference only after it knows the downloaded file's real name.
            videoUploadMode: protection[0].mode === 'standard' ? settings.videoUploadMode : 'file',
            videoFilenameCaption: settings.videoFilenameCaption,
        };
        await enqueueUploadItems([item]);
        toast.info(i18n.t('transfer_copy.remote_upload_queued'));
    };
    return {
        uploadQueue,
        enqueueUploadItems,
        handleManualUpload,
        handleFolderUpload,
        handleDropUpload,
        handleUrlUpload,
        cancelAll,
        pauseAll,
        resumeAll,
        clearFinished,
        cancelItem,
        retryItem,
        retryFailed,
        retryingFailed,
        pauseItem,
        resumeItem,
        removeItem,
    };
}
