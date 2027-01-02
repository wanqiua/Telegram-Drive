import { useState, useEffect, useRef, useMemo, useCallback } from 'react';
import type { DriveGuideAccountProgress, DriveGuideFileRef } from '../../../types';
import type { DriveGuideRecovery } from '../../../services/driveGuide';
import { useSettings } from '../../../context/SettingsContext';
import { driveGuideProgressFor, newDriveGuideProgress, sameDriveGuideFile } from '../../../services/driveGuide';
import { sourceFolder } from '../../../services/fileIdentity';
import type { SettingsTab } from '../dashboard/SettingsModal';
import type { WorkspaceHubTab } from '../../workspace/WorkspaceHub';
import type { useTelegramConnection } from '../../../hooks/useTelegramConnection';
import type { useFileUpload } from '../../../hooks/useFileUpload';
import type { useFileDownload } from '../../../hooks/useFileDownload';
import type { useFileBrowsing } from './useFileBrowsing';
import type { useFilePreview } from './useFilePreview';
import type { useDashboardDialogs } from './useDashboardDialogs';

/** Persisted account guidance follows user-visible transfer and preview outcomes. */
export function useFirstFileGuide(connection: ReturnType<typeof useTelegramConnection>, browsing: ReturnType<typeof useFileBrowsing>,
    preview: ReturnType<typeof useFilePreview>, dialogs: ReturnType<typeof useDashboardDialogs>, uploads: ReturnType<typeof useFileUpload>, downloads: ReturnType<typeof useFileDownload>) {
    const { accountId, activeFolderId, setActiveFolderId } = connection;
    const { activeSmartView, setActiveSmartView, displayedFiles, setSearchTerm } = browsing;
    const { previewFile, playingFile, pdfFile, archiveViewFile, handlePreview } = preview;
    const { setShowHelp, setShowSettings, setSettingsInitialTab, setWorkspaceInitialTab, setWorkspaceInitialQuery, setWorkspaceKeys, setTransferCenterOpenRequest } = dialogs;
    const { uploadQueue, handleManualUpload } = uploads;
    const { downloadQueue, queueDownload } = downloads;
    const { settings, updateSetting, isLoaded: settingsLoaded } = useSettings();
    const driveGuideByAccountRef = useRef(settings.driveGuideByAccount);
    driveGuideByAccountRef.current = settings.driveGuideByAccount;
    const accountIdRef = useRef(accountId);
    accountIdRef.current = accountId;
    const updateDriveGuide = useCallback((ownerId: string, update: (progress: DriveGuideAccountProgress) => DriveGuideAccountProgress) => {
        if (accountIdRef.current !== ownerId) return;
        const previous = driveGuideByAccountRef.current ?? {};
        const progress = previous[ownerId] ?? newDriveGuideProgress();
        const next = { ...previous, [ownerId]: update(progress) };
        driveGuideByAccountRef.current = next;
        updateSetting('driveGuideByAccount', next);
    }, [updateSetting]);
    const guideProgress = accountId ? driveGuideProgressFor(settings, accountId) : undefined;
    const showFirstFileGuide = Boolean(guideProgress && !guideProgress.dismissed);
    const [pendingGuideAction, setPendingGuideAction] = useState<{ ownerId: string; file: DriveGuideFileRef; action: 'open' } | null>(null);
    const [guideActionBusy, setGuideActionBusy] = useState(false);
    useEffect(() => {
        if (!settingsLoaded || !accountId || driveGuideProgressFor(settings, accountId)) return;
        // Before 4.3, driveTourSeen recorded a completed onboarding tour.
        // Preserve those returning profiles without introducing a blocking guide.
        updateDriveGuide(accountId, progress => settings.driveTourSeen ? { ...progress, dismissed: true } : progress);
    }, [settingsLoaded, accountId, settings.driveTourSeen, settings.driveGuideByAccount, updateDriveGuide]);

    useEffect(() => {
        if (!accountId || !guideProgress || guideProgress.uploadedFile) return;
        const upload = uploadQueue
            .filter(item => item.ownerId === accountId && item.status === 'success' && item.origin !== 'folder_sync'
                && Number.isSafeInteger(item.messageId) && (item.messageId ?? 0) > 0 && (item.createdAt ?? 0) >= guideProgress.startedAt)
            .sort((left, right) => (right.createdAt ?? 0) - (left.createdAt ?? 0))[0];
        if (!upload || upload.messageId === undefined) return;
        const file = { folderId: upload.folderId ?? null, messageId: upload.messageId };
        updateDriveGuide(accountId, progress => progress.uploadedFile ? progress : { ...progress, uploadedFile: file });
    }, [accountId, guideProgress?.startedAt, guideProgress?.uploadedFile?.messageId, uploadQueue, updateDriveGuide]);

    useEffect(() => {
        if (!accountId || !guideProgress?.uploadedFile || guideProgress.downloaded) return;
        const downloaded = downloadQueue.some(item => item.ownerId === accountId && item.status === 'success'
            && (item.createdAt ?? 0) >= guideProgress.startedAt
            && sameDriveGuideFile(guideProgress.uploadedFile, { folderId: item.folderId ?? null, messageId: item.messageId }));
        if (downloaded) updateDriveGuide(accountId, progress => progress.downloaded ? progress : { ...progress, downloaded: true });
    }, [accountId, guideProgress?.startedAt, guideProgress?.uploadedFile?.messageId, guideProgress?.downloaded, downloadQueue, updateDriveGuide]);

    useEffect(() => {
        if (!accountId || !guideProgress?.uploadedFile || !guideProgress.downloaded || guideProgress.opened) return;
        const openedFile = previewFile ?? playingFile ?? pdfFile ?? archiveViewFile;
        if (!openedFile) return;
        const opened = { folderId: sourceFolder(openedFile, activeFolderId), messageId: openedFile.id };
        if (sameDriveGuideFile(guideProgress.uploadedFile, opened)) {
            updateDriveGuide(accountId, progress => progress.opened ? progress : { ...progress, opened: true });
            if (guideActionBusy) setGuideActionBusy(false);
        }
    }, [accountId, activeFolderId, guideProgress?.uploadedFile?.messageId, guideProgress?.downloaded, guideProgress?.opened,
        previewFile, playingFile, pdfFile, archiveViewFile, guideActionBusy, updateDriveGuide]);

    const runFirstFileGuideAction = (action: 'download' | 'open') => {
        if (!accountId || !guideProgress?.uploadedFile || guideActionBusy) return;
        const fileRef = guideProgress.uploadedFile;
        setGuideActionBusy(true);
        if (action === 'download') {
            const matchingUpload = uploadQueue.find(item => item.ownerId === accountId && item.messageId === fileRef.messageId
                && (item.folderId ?? null) === fileRef.folderId);
            const filename = matchingUpload?.path.split('\\').join('/').split('/').pop() || `telegram-file-${fileRef.messageId}`;
            void queueDownload(fileRef.messageId, filename, fileRef.folderId, matchingUpload?.totalBytes)
                .finally(() => setGuideActionBusy(false));
            return;
        }
        setPendingGuideAction({ ownerId: accountId, file: fileRef, action });
        setSearchTerm('');
        setActiveSmartView(null);
        setActiveFolderId(fileRef.folderId);
    };

    useEffect(() => {
        if (!pendingGuideAction) return;
        if (pendingGuideAction.ownerId !== accountId) {
            setPendingGuideAction(null);
            setGuideActionBusy(false);
            return;
        }
        if (activeSmartView !== null || activeFolderId !== pendingGuideAction.file.folderId) return;
        const file = displayedFiles.find(candidate => candidate.id === pendingGuideAction.file.messageId
            && sourceFolder(candidate, activeFolderId) === pendingGuideAction.file.folderId);
        if (!file) return;
        handlePreview(file, displayedFiles);
        setPendingGuideAction(null);
    }, [pendingGuideAction, accountId, activeSmartView, activeFolderId, displayedFiles, queueDownload, handlePreview]);

    useEffect(() => {
        setPendingGuideAction(null);
        setGuideActionBusy(false);
    }, [accountId]);

    const guideRecovery = useMemo(() => {
        if (!accountId || !guideProgress) return undefined;
        const issue = [...uploadQueue, ...downloadQueue]
            .filter(item => item.ownerId === accountId && (item.createdAt ?? 0) >= guideProgress.startedAt)
            .sort((left, right) => (right.createdAt ?? 0) - (left.createdAt ?? 0))
            .find(item => ['error', 'cancelled', 'waiting_for_network', 'waiting_for_unlock', 'cooldown'].includes(item.status)
                || (!('filename' in item) && item.status === 'verifying'));
        if (!issue) return undefined;
        const category = issue.errorCategory;
        const recovery: DriveGuideRecovery = issue.status === 'verifying' ? 'verification'
            : issue.status === 'cooldown' || category === 'rate_limit' || (issue.retryAt ?? 0) > Date.now() ? 'backoff'
                : issue.status === 'waiting_for_network' || category === 'network' ? 'network'
                    : issue.status === 'waiting_for_unlock' || category === 'unlock' ? 'unlock'
                        : category === 'source_missing' ? 'source_missing'
                            : category === 'storage' ? 'storage'
                                : category === 'interrupted' ? 'interrupted' : 'other';
        const localName = !('filename' in issue) ? issue.path.split(/[\\/]/).pop() : issue.filename;
        return { kind: recovery, retryAt: issue.retryAt, search: recovery === 'interrupted' ? localName : undefined };
    }, [accountId, guideProgress?.startedAt, uploadQueue, downloadQueue]);

    const dismissFirstFileGuide = () => {
        if (accountId) updateDriveGuide(accountId, progress => ({ ...progress, dismissed: true }));
        updateSetting('driveTourSeen', true);
    };

    const openHelpFromGuide = () => {
        dismissFirstFileGuide();
        setShowHelp(true);
    };

    const openGuideSettings = (tab: SettingsTab) => {
        setGuideActionBusy(true);
        setSettingsInitialTab(tab);
        setShowSettings(true);
    };

    const openGuideWorkspace = (tab: WorkspaceHubTab, query = '') => {
        setGuideActionBusy(true);
        setWorkspaceInitialTab(tab);
        setWorkspaceInitialQuery(query);
        setWorkspaceKeys([]);
    };

    const openGuideTransfers = () => {
        dismissFirstFileGuide();
        setTransferCenterOpenRequest(value => value + 1);
    };

    const handleFirstFileGuideUpload = async () => {
        if (guideActionBusy) return;
        setGuideActionBusy(true);
        try { await handleManualUpload(); }
        finally { setGuideActionBusy(false); }
    };

    const resumeFirstFileGuide = () => {
        if (!accountId) return;
        updateDriveGuide(accountId, progress => ({ ...progress, dismissed: false }));
        updateSetting('driveTourSeen', true);
        setShowHelp(false);
    };


    return { settings, settingsLoaded, updateSetting, guideProgress, showFirstFileGuide, guideActionBusy, setGuideActionBusy, guideRecovery,
        runFirstFileGuideAction, dismissFirstFileGuide, openHelpFromGuide, openGuideSettings, openGuideWorkspace, openGuideTransfers,
        handleFirstFileGuideUpload, resumeFirstFileGuide };
}
