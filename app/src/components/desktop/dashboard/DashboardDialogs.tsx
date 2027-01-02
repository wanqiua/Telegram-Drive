import { lazy } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { LazyFeatureBoundary } from '../../shared/LazyFeatureBoundary';
import { sourceFolder, renameKind } from '../../../services/fileIdentity';
import { previewFileKey } from '../../../services/previewNavigation';
import { BrowserMediaWindow } from '../playback/BrowserMediaWindow';
import type { useTelegramConnection } from '../../../hooks/useTelegramConnection';
import type { useFileUpload } from '../../../hooks/useFileUpload';
import type { useFileDownload } from '../../../hooks/useFileDownload';
import type { useFileSharing } from '../../../hooks/useFileSharing';
import type { useFileBrowsing } from '../controllers/useFileBrowsing';
import type { useFilePreview } from '../controllers/useFilePreview';
import type { useFileSelection } from '../controllers/useFileSelection';
import type { useFirstFileGuide } from '../controllers/useFirstFileGuide';
import type { useDashboardDialogs } from '../controllers/useDashboardDialogs';

const LazyTagEditor = lazy(() => import('./TagEditor').then(module => ({ default: module.TagEditor })));
const LazySplitMediaDialog = lazy(() => import('./SplitMediaDialog').then(module => ({ default: module.SplitMediaDialog })));
const LazyBulkShareResults = lazy(() => import('./BulkShareResults').then(module => ({ default: module.BulkShareResults })));
const LazyRenameFolderModal = lazy(() => import('./RenameFolderModal').then(module => ({ default: module.RenameFolderModal })));
const LazyShareDialog = lazy(() => import('./ShareDialog').then(module => ({ default: module.ShareDialog })));
const RemoteUploadModal = lazy(() => import('./RemoteUploadModal').then(module => ({ default: module.RemoteUploadModal })));
const LazyPreviewModal = lazy(() => import('./PreviewModal').then((module) => ({ default: module.PreviewModal })));
const LazyMediaPlayer = lazy(() => import('../playback/UnifiedMediaPlayer').then((module) => ({ default: module.UnifiedMediaPlayer })));
const LazyPdfViewer = lazy(() => import('./PdfViewer').then((module) => ({ default: module.PdfViewer })));
const LazyArchiveViewerModal = lazy(() => import('./ArchiveViewerModal').then((module) => ({ default: module.ArchiveViewerModal })));
const LazySettingsModal = lazy(() => import('./SettingsModal').then((module) => ({ default: module.SettingsModal })));
const LazyHelpCenterDialog = lazy(() => import('./HelpCenterDialog').then((module) => ({ default: module.HelpCenterDialog })));
const LazyWorkspaceHub = lazy(() => import('../../workspace/WorkspaceHub').then(module => ({ default: module.WorkspaceHub })));
const LazyMoveToFolderModal = lazy(() => import('./MoveToFolderModal').then(module => ({ default: module.MoveToFolderModal })));
const LazyRenameFileModal = lazy(() => import('./RenameFileModal').then(module => ({ default: module.RenameFileModal })));
const LazyKeyboardShortcutsDialog = lazy(() => import('./KeyboardShortcutsDialog').then(module => ({ default: module.KeyboardShortcutsDialog })));
const LazyDriveConceptTour = lazy(() => import('./DriveConceptTour').then(module => ({ default: module.DriveConceptTour })));
const LazyFirstFileGuide = lazy(() => import('./FirstFileGuide').then(module => ({ default: module.FirstFileGuide })));


interface Props {
    connection: ReturnType<typeof useTelegramConnection>;
    browsing: ReturnType<typeof useFileBrowsing>;
    preview: ReturnType<typeof useFilePreview>;
    selection: ReturnType<typeof useFileSelection>;
    guide: ReturnType<typeof useFirstFileGuide>;
    dialogs: ReturnType<typeof useDashboardDialogs>;
    uploads: ReturnType<typeof useFileUpload>;
    downloads: ReturnType<typeof useFileDownload>;
    sharing: ReturnType<typeof useFileSharing>;
}

/** Feature boundaries preserve lazy loading and dialog focus/escape ownership. */
export function DashboardDialogs({ connection, browsing, preview, selection, guide, dialogs, uploads, downloads, sharing }: Props) {
    const queryClient = useQueryClient();
    const { accountId, activeFolderId, setActiveFolderId, folders, handleFolderRename } = connection;
    const { setActiveSmartView } = browsing;
    const { previewFile, setPreviewFile, playingFile, pdfFile, setPdfFile, archiveViewFile, setArchiveViewFile, localPreview,
        mediaPopup, closeMediaPopup, previewContextFiles, previewContextIndex, handlePreview, handleNextPreview, handlePrevPreview, previewNeighbors } = preview;
    const { handleMoveFiles, handleRenameSubmit } = selection;
    const { settings, settingsLoaded, updateSetting, guideProgress, guideActionBusy, setGuideActionBusy, guideRecovery, runFirstFileGuideAction,
        dismissFirstFileGuide, openHelpFromGuide, openGuideSettings, openGuideWorkspace, openGuideTransfers, handleFirstFileGuideUpload, resumeFirstFileGuide } = guide;
    const { workspaceKeys, setWorkspaceKeys, workspaceInitialTab, workspaceInitialQuery, workspaceInitialTag, moveRequest, setMoveRequest,
        showMoveModal, moveFileTarget, settingsModuleRequested, showSettings, setShowSettings, settingsInitialTab, setSettingsInitialTab,
        showShortcuts, setShowShortcuts, showHelp, setShowHelp, showRemoteUpload, setShowRemoteUpload, tagEditorRequest, setTagEditorRequest,
        splitRequest, setSplitRequest, renameFolder, setRenameFolder, renameRequest, setRenameRequest, renameFileTarget, captureMutationScope, accountIdRef } = dialogs;
    const { handleUrlUpload } = uploads;
    const { queueDownload } = downloads;
    const { shareFile, shareOwnerId, setShareFile, bulkShareLinks, bulkShareLoading, bulkShareCopied, setBulkShareLinks, handleCopyBulkLink, handleNativeShareBulkLink } = sharing;
    return <>
                {showMoveModal && moveRequest && (
                    <LazyFeatureBoundary><LazyMoveToFolderModal
                        folders={folders}
                        fileName={moveFileTarget?.name}
                        onClose={() => setMoveRequest(current => current === moveRequest ? null : current)}
                        canCopy={moveFileTarget?.is_multipart}
                        onSelect={(targetFolderId, copy) => {
                            if (moveRequest.ownerId !== accountId || !captureMutationScope()()) return;
                            setMoveRequest(current => current === moveRequest ? null : current);
                            void handleMoveFiles(moveRequest.files, targetFolderId, undefined, false, copy);
                        }}
                        sourceFolders={new Set(moveRequest.files.map(file => sourceFolder(file, activeFolderId)))}
                        key={`move:${moveRequest.ownerId}`}
                    /></LazyFeatureBoundary>
                )}
                {playingFile && mediaPopup && (
                    <BrowserMediaWindow target={mediaPopup} onClose={closeMediaPopup}>
                    <LazyFeatureBoundary key={`media:${previewFileKey(playingFile)}`}>
                        <LazyMediaPlayer
                            file={playingFile}
                            ownerId={accountId ?? undefined}
                            onClose={closeMediaPopup}
                            onPlayFile={file => handlePreview(file, previewContextFiles)}
                            onNext={handleNextPreview}
                            onPrev={handlePrevPreview}
                            currentIndex={previewContextIndex}
                            totalItems={previewContextFiles.length}
                            activeFolderId={sourceFolder(playingFile, activeFolderId)}
                            localPath={localPreview?.key === previewFileKey(playingFile) ? localPreview.path : undefined}
                        />
                    </LazyFeatureBoundary>
                    </BrowserMediaWindow>
                )}
                {pdfFile && (
                    <LazyFeatureBoundary key={`pdf:${previewFileKey(pdfFile)}`}>
                        <LazyPdfViewer
                            file={pdfFile}
                            onClose={() => setPdfFile(null)}
                            onNext={handleNextPreview}
                            onPrev={handlePrevPreview}
                            currentIndex={previewContextIndex}
                            totalItems={previewContextFiles.length}
                            activeFolderId={sourceFolder(pdfFile, activeFolderId)}
                            localPath={localPreview?.key === previewFileKey(pdfFile) ? localPreview.path : undefined}
                        />
                    </LazyFeatureBoundary>
                )}
                {showRemoteUpload && (
                    <LazyFeatureBoundary>
                        <RemoteUploadModal
                            isOpen={showRemoteUpload}
                            onClose={() => setShowRemoteUpload(false)}
                            folders={folders}
                            onUpload={handleUrlUpload}
                            key="remote-upload-modal"
                        />
                    </LazyFeatureBoundary>
                )}

            {workspaceKeys !== null && <LazyFeatureBoundary><LazyWorkspaceHub folders={folders} initialKeys={workspaceKeys} initialTab={workspaceInitialTab} initialQuery={workspaceInitialQuery} initialTag={workspaceInitialTag}
                onClose={() => { setWorkspaceKeys(null); setGuideActionBusy(false); }}
                onOpen={(file, orderedFiles, localPath) => handlePreview(file, orderedFiles, localPath)}
                onFolder={id => { setWorkspaceKeys(null); setGuideActionBusy(false); setActiveSmartView(null); setActiveFolderId(id); }} /></LazyFeatureBoundary>}

            {previewFile && (
                <LazyFeatureBoundary key={`preview:${previewFileKey(previewFile)}`}>
                    <LazyPreviewModal
                        file={previewFile}
                        onDownload={() => queueDownload(previewFile.id, previewFile.name, sourceFolder(previewFile, activeFolderId), previewFile.size)}
                        activeFolderId={sourceFolder(previewFile, activeFolderId)}
                        localPath={localPreview?.key === previewFileKey(previewFile) ? localPreview.path : undefined}
                        onClose={() => setPreviewFile(null)}
                        onNext={handleNextPreview}
                        onPrev={handlePrevPreview}
                        currentIndex={previewContextIndex}
                        totalItems={previewContextFiles.length}
                        nextFile={previewNeighbors.nextFile}
                        prevFile={previewNeighbors.prevFile}
                    />
                </LazyFeatureBoundary>
            )}

            {archiveViewFile && (
                <LazyFeatureBoundary key={`archive:${previewFileKey(archiveViewFile)}`}>
                    <LazyArchiveViewerModal
                        file={archiveViewFile}
                        activeFolderId={sourceFolder(archiveViewFile, activeFolderId)}
                        folders={folders}
                        onClose={() => setArchiveViewFile(null)}
                        onNext={handleNextPreview}
                        onPrev={handlePrevPreview}
                        currentIndex={previewContextIndex}
                        totalItems={previewContextFiles.length}
                        nextFile={previewNeighbors.nextFile}
                        prevFile={previewNeighbors.prevFile}
                    />
                </LazyFeatureBoundary>
            )}


            {settingsModuleRequested.current && (
                <LazyFeatureBoundary>
                    <LazySettingsModal
                        ownerId={accountId}
                        isOpen={showSettings}
                        onClose={() => { setShowSettings(false); setGuideActionBusy(false); }}
                        initialTab={settingsInitialTab}
                    />
                </LazyFeatureBoundary>
            )}

            {showShortcuts && <LazyFeatureBoundary><LazyKeyboardShortcutsDialog onClose={() => setShowShortcuts(false)} /></LazyFeatureBoundary>}

            {settingsLoaded && !settings.driveTourSeen && (
                <LazyFeatureBoundary>
                    <LazyDriveConceptTour
                        onFinish={() => updateSetting('driveTourSeen', true)}
                        onSkip={dismissFirstFileGuide}
                        onOpenHelp={openHelpFromGuide}
                    />
                </LazyFeatureBoundary>
            )}

            {settingsLoaded && settings.driveTourSeen && accountId && guideProgress && !guideProgress.dismissed && !guideActionBusy && (
                <LazyFeatureBoundary>
                    <LazyFirstFileGuide
                        progress={guideProgress}
                        recovery={guideRecovery?.kind}
                        retryAt={guideRecovery?.retryAt}
                        actionPending={guideActionBusy}
                        onUpload={handleFirstFileGuideUpload}
                        onDownload={() => runFirstFileGuideAction('download')}
                        onOpen={() => runFirstFileGuideAction('open')}
                        onDismiss={dismissFirstFileGuide}
                        onHelp={openHelpFromGuide}
                        onOpenProxySettings={() => openGuideSettings('proxy')}
                        onOpenEncryptionSettings={() => openGuideSettings('encryption')}
                        onOpenDeviceStorage={() => openGuideWorkspace('storage')}
                        onReviewLibrary={() => openGuideWorkspace('library', guideRecovery?.search ?? '')}
                        onOpenTransfers={openGuideTransfers}
                    />
                </LazyFeatureBoundary>
            )}

            {tagEditorRequest && tagEditorRequest.ownerId === accountId && <LazyFeatureBoundary><LazyTagEditor key={accountId} ownerId={tagEditorRequest.ownerId} files={tagEditorRequest.files} folderId={activeFolderId} onClose={() => setTagEditorRequest(null)} /></LazyFeatureBoundary>}
            {splitRequest && splitRequest.ownerId === accountId && <LazyFeatureBoundary><LazySplitMediaDialog ownerId={splitRequest.ownerId} files={splitRequest.files} folderId={activeFolderId} mode={splitRequest.mode} onClose={() => setSplitRequest(null)} onMerged={() => { if (accountIdRef.current !== splitRequest.ownerId) return; void queryClient.invalidateQueries({ queryKey: ['files'], predicate: query => query.queryKey[query.queryKey.length - 1] === splitRequest.ownerId }); void queryClient.invalidateQueries({ queryKey: ['workspace', splitRequest.ownerId] }); setSplitRequest(null); }} /></LazyFeatureBoundary>}
            {showHelp && <LazyFeatureBoundary><LazyHelpCenterDialog onClose={() => setShowHelp(false)} onResumeGuide={resumeFirstFileGuide} /></LazyFeatureBoundary>}

            {shareFile && shareOwnerId && (
                <LazyFeatureBoundary>
                    <LazyShareDialog
                        ownerId={shareOwnerId}
                        file={shareFile}
                        onClose={() => setShareFile(null)}
                        folders={folders}
                        activeFolderId={activeFolderId}
                        onOpenSettings={() => { setShareFile(null); setSettingsInitialTab('webdav'); setShowSettings(true); }}
                    />
                </LazyFeatureBoundary>
            )}

            {renameFolder && (
                <LazyFeatureBoundary>
                    <LazyRenameFolderModal
                        folderId={renameFolder.id}
                        currentName={renameFolder.name}
                        onRename={handleFolderRename}
                        onClose={() => setRenameFolder(null)}
                    />
                </LazyFeatureBoundary>
            )}

            {renameFileTarget && (
                <LazyFeatureBoundary><LazyRenameFileModal
                    fileName={renameFileTarget.name}
                    localOnly={renameKind(renameFileTarget) === 'alias'}
                    onRename={handleRenameSubmit}
                    onClose={() => setRenameRequest(current => current === renameRequest ? null : current)}
                /></LazyFeatureBoundary>
            )}

            {bulkShareLinks && (
                <LazyFeatureBoundary>
                    <LazyBulkShareResults
                        links={bulkShareLinks}
                        loading={bulkShareLoading}
                        copied={bulkShareCopied}
                        onClose={() => setBulkShareLinks(null)}
                        onCopy={handleCopyBulkLink}
                        onShare={handleNativeShareBulkLink}
                    />
                </LazyFeatureBoundary>
            )}
    </>;
}
