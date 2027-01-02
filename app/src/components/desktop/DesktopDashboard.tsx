import { lazy, Suspense, useEffect, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { closestCenter, DndContext, DragOverlay } from '@dnd-kit/core';
import { Files } from 'lucide-react';
import { sanitizeDisplayName } from '../../utils/displayName';
import { isWindowsPlatform } from '../../utils/platform';
import { sourceFolder } from '../../services/fileIdentity';
import { copyToClipboard } from '../../utils';
import { useSettings } from '../../context/SettingsContext';
import { useTelegramConnection } from '../../hooks/useTelegramConnection';
import { useFileUpload } from '../../hooks/useFileUpload';
import { useFileDownload } from '../../hooks/useFileDownload';
import { useFileSharing } from '../../hooks/useFileSharing';
import { useFileBrowsing } from './controllers/useFileBrowsing';
import { useFilePreview } from './controllers/useFilePreview';
import { useDashboardDialogs } from './controllers/useDashboardDialogs';
import { useFileSelection } from './controllers/useFileSelection';
import { useFirstFileGuide } from './controllers/useFirstFileGuide';
import { useDesktopDrag } from './controllers/useDesktopDrag';
import { Sidebar } from './dashboard/Sidebar';
import { TopBar } from './dashboard/TopBar';
import { FileExplorer } from './dashboard/FileExplorer';
import { FileSelectionActions } from './dashboard/FileSelectionActions';
import { ExternalDropBlocker } from './dashboard/ExternalDropBlocker';
import { DashboardDialogs } from './dashboard/DashboardDialogs';
import { SyncDashboard } from './sync/SyncDashboard';
import { LazyFeatureBoundary } from '../shared/LazyFeatureBoundary';
import { localPlayerErrorKey, localPlayerPartOnly, openLocalPlayer, type LocalPlayerStreamMode } from '../../services/localPlayer';
import type { DriveFullMovieRequest } from './playback/DriveFullMoviePanel';
import type { TelegramFile } from '../../types';
import i18n from '../../i18n';

const LazyDesktopTagFilter = lazy(() => import('./dashboard/DesktopTagFilter').then(module => ({ default: module.DesktopTagFilter })));
const LazyTransferCenter = lazy(() => import('./dashboard/TransferCenter').then(module => ({ default: module.TransferCenter })));
const LazyDriveFullMoviePanel = lazy(() => import('./playback/DriveFullMoviePanel').then(module => ({ default: module.DriveFullMoviePanel })));

export function Dashboard({ onLogout }: { onLogout: () => void }) {
    const queryClient = useQueryClient();
    const { t } = useTranslation();
    const connection = useTelegramConnection(onLogout);
    const { store, folders, groups, activeFolderId, setActiveFolderId, isSyncing, isConnected, handleLogout, handleCreateFolder,
        handleFolderDelete, handleFolderToggleVisibility, handleExportFolderInvite, handleCreateGroup, handleDeleteGroup,
        handleUpdateGroup, handleAssignFolderToGroup, accountId } = connection;
    const { settings, updateSetting } = useSettings();
    useEffect(() => {
        if (sessionStorage.getItem('telegram-drive-recovered-session') !== 'true') return;
        sessionStorage.removeItem('telegram-drive-recovered-session');
        const timer = window.setTimeout(() => {
            toast.success(t('notifications.session_recovered'));
        }, 500);
        return () => window.clearTimeout(timer);
    }, []);
    const viewMode = settings.viewMode;
    const setViewMode = (mode: 'grid' | 'list') => updateSetting('viewMode', mode);
    const [tagFilterOpen, setTagFilterOpen] = useState(false);


    const dialogs = useDashboardDialogs(accountId);
    const { transferCenterOpenRequest, setWorkspaceInitialTab, setWorkspaceInitialQuery, setWorkspaceKeys, setRenameFolder,
        setShowSettings, setShowRemoteUpload, setShowShortcuts, setShowHelp, createFolderRequest, setCreateFolderRequest,
        setTagEditorRequest, setSplitRequest } = dialogs;
    const browsing = useFileBrowsing(connection, dialogs.openTagManager);
    const { activeSmartView, setActiveSmartView, insightSummary, searchTerm, setSearchTerm, searchFilters, setSearchFilters,
        tagFilters, setTagFilters, tagAny, setTagAny, tagScope, setTagScope, taggedFiles, search, folderSyncProgress, fileLoadScope,
        allFiles, displayedFiles, isLoading, error, filteringFiles, tagFilterFiles, isCrossFolderView, handleManualSync, bandwidth,
        cardScale, setCardScale, sortField, sortDirection, handleSortChange, currentViewName, updateActivityFlag } = browsing;
    const preview = useFilePreview(accountId, activeFolderId, browsing);
    const { handlePreview } = preview;
    const uploads = useFileUpload({ ownerId: accountId, activeFolderId, store });
    const { uploadQueue, handleManualUpload, handleFolderUpload, handleDropUpload, clearFinished: clearUploads, cancelAll: cancelUploads, pauseAll: pauseUploads, resumeAll: resumeUploads, pauseItem: pauseUploadItem, resumeItem: resumeUploadItem, removeItem: removeUploadItem, cancelItem: cancelUploadItem, retryItem: retryUploadItem, retryFailed: retryFailedUploads, retryingFailed: retryingFailedUploads } = uploads;
    const downloads = useFileDownload({ ownerId: accountId, store });
    const { downloadQueue, queueDownload, clearFinished: clearDownloads, cancelAll: cancelDownloads, pauseAll: pauseDownloads, resumeAll: resumeDownloads, pauseItem: pauseDownloadItem, resumeItem: resumeDownloadItem, removeItem: removeDownloadItem, cancelItem: cancelDownloadItem, retryItem: retryDownloadItem } = downloads;
    // Keep the user's sort and expanded state across empty queues. Native
    // navigation can also request the panel before any transfers arrive.
    const transferCenterRequested = useRef(false);
    if (transferCenterOpenRequest || uploadQueue.length || downloadQueue.length) transferCenterRequested.current = true;


    const sharing = useFileSharing(accountId, activeFolderId);
    const { setShareFile } = sharing;
    const guide = useFirstFileGuide(connection, browsing, preview, dialogs, uploads, downloads);
    const selection = useFileSelection(connection, browsing, preview, dialogs, downloads, sharing,
        !preview.previewFile && !preview.pdfFile && !preview.archiveViewFile && !dialogs.showMoveModal && !dialogs.showSettings
        && !dialogs.showShortcuts && !dialogs.showHelp && dialogs.workspaceKeys === null && !dialogs.showRemoteUpload
        && !sharing.shareFile && !sharing.bulkShareLinks && settings.driveTourSeen && !guide.showFirstFileGuide);
    const { selectedFiles, selectionDisabled, selectableRecents, clearSelection,
        handleFileClick, handleFileDoubleClick, handleToggleSelection, handleFileMove,
        handleRename, handleMergeLegacySplit, handleDelete, handleDownloadFolder } = selection;
    const windows = isWindowsPlatform();
    const selectionActions = selectedFiles.length > 0 && <FileSelectionActions selection={selection} compact={windows} />;
    const { internalDrag, setInternalDrag, dragSensors, handleInternalDragStart, handleInternalDragEnd } = useDesktopDrag(connection, browsing, selection);

    const [fullMovieRequest, setFullMovieRequest] = useState<DriveFullMovieRequest | null>(null);
    useEffect(() => { setFullMovieRequest(null); }, [accountId]);
    const launchLocalPlayerFull = (file: TelegramFile) => {
        if (!accountId) return;
        setFullMovieRequest({ id: crypto.randomUUID(), file, ownerId: accountId, folderId: sourceFolder(file, activeFolderId) });
    };
    const launchLocalPlayer = (file: TelegramFile, streamMode: LocalPlayerStreamMode = 'auto') => {
        if (!accountId) return;
        void openLocalPlayer(file, accountId, sourceFolder(file, activeFolderId), undefined, { streamMode })
            .then(outcome => {
                const description = localPlayerPartOnly(outcome) ? t('viewer.local_player_part_only', { part: outcome.targetPart + 1, total: outcome.partCount }) : undefined;
                toast.success(t('viewer.local_player_handed_off'), description ? { description } : undefined);
            })
            .catch(error => toast.error(t(localPlayerErrorKey(error))));
    };

    return (
        <DndContext
            key={accountId ?? 'signed-out'}
            sensors={dragSensors}
            collisionDetection={closestCenter}
            onDragStart={handleInternalDragStart}
            onDragCancel={() => setInternalDrag(null)}
            onDragEnd={handleInternalDragEnd}
        >
            <div className="desktop-shell relative flex h-screen w-full overflow-hidden bg-app-canvas">
                <SyncDashboard />

            <ExternalDropBlocker
                currentFolderName={currentViewName}
                enabled={isConnected}
                onFilesDropped={handleDropUpload}
                onUploadClick={handleManualUpload}
            />

            <Sidebar
                ownerId={accountId}
                folders={folders}
                groups={groups}
                activeFolderId={activeFolderId}
                setActiveFolderId={setActiveFolderId}
                onDelete={handleFolderDelete}
                onRename={(id, name) => setRenameFolder({ id, name })}
                onToggleVisibility={async (id, _name, isPublic) => {
                    try {
                        await handleFolderToggleVisibility(id, !isPublic);
                        queryClient.invalidateQueries({ queryKey: ['folders'] });
                    } catch { /* toast handled in hook */ }
                }}
                onExportInvite={async (id, _name) => {
                    try {
                        const info = await handleExportFolderInvite(id);
                        try {
                            await copyToClipboard(info.link);
                            toast.success(i18n.t('navigation_copy.invite_copied', { link: info.link }));
                        } catch (e) {
                            toast.error(i18n.t('navigation_copy.clipboard_error', { error: String(e) }));
                        }
                    } catch { /* backend error already toasted in hook */ }
                }}
                onCreate={handleCreateFolder}
                isSyncing={isSyncing}
                isConnected={isConnected}
                onSync={() => void handleManualSync()}
                onLogout={handleLogout}
                bandwidth={bandwidth || null}
                onAssignFolderToGroup={handleAssignFolderToGroup}
                onCreateGroup={handleCreateGroup}
                onUpdateGroup={handleUpdateGroup}
                onDeleteGroup={handleDeleteGroup}
                createFolderRequest={createFolderRequest}
                activeSmartView={activeSmartView}
                onSmartViewChange={setActiveSmartView}
                onOpenLibrary={() => { setWorkspaceInitialTab('library'); setWorkspaceInitialQuery(''); setWorkspaceKeys([]); }}
            />

            <div className="flex min-w-0 flex-1 flex-col">
                <TopBar
                    currentFolderName={currentViewName}
                    fileCount={displayedFiles.length}
                    selectionActions={!windows && selectionActions}
                    onDownloadFolder={handleDownloadFolder}
                    onFolderUpload={windows && settings.zipFolders ? handleFolderUpload : undefined}
                    onUploadClick={handleManualUpload}
                    viewMode={viewMode}
                    setViewMode={setViewMode}
                    cardScale={cardScale}
                    onCardScaleChange={setCardScale}
                    sortField={sortField}
                    sortDirection={sortDirection}
                    onSortChange={handleSortChange}
                    searchTerm={searchTerm}
                    onSearchChange={setSearchTerm}
                    searchFilters={searchFilters}
                    onSearchFiltersChange={setSearchFilters}
                    onSettingsClick={() => setShowSettings(true)}
                    onRemoteUploadClick={() => setShowRemoteUpload(true)}
                    onNewFolderClick={() => setCreateFolderRequest((value) => value + 1)}
                    onShowShortcuts={() => setShowShortcuts(true)}
                    onShowHelp={() => setShowHelp(true)}
                    tagFilterOpen={tagFilterOpen}
                    activeTagCount={tagFilters.length}
                    onToggleTagFilter={accountId ? () => setTagFilterOpen(value => !value) : undefined}
                    transferSlot={transferCenterRequested.current ? (
                        <LazyFeatureBoundary nonModal>
                            <LazyTransferCenter
                                openRequest={transferCenterOpenRequest}
                                uploads={uploadQueue}
                                downloads={downloadQueue}
                                folders={folders}
                                onClearUploads={clearUploads}
                                onCancelUploads={cancelUploads}
                                onPauseUploads={pauseUploads}
                                onResumeUploads={resumeUploads}
                                onPauseUpload={pauseUploadItem}
                                onResumeUpload={resumeUploadItem}
                                onRemoveUpload={removeUploadItem}
                                onCancelUpload={cancelUploadItem}
                                onRetryUpload={retryUploadItem}
                                onRetryFailedUploads={() => void retryFailedUploads()}
                                retryingFailedUploads={retryingFailedUploads}
                                onClearDownloads={clearDownloads}
                                onCancelDownloads={cancelDownloads}
                                onPauseDownloads={pauseDownloads}
                                onResumeDownloads={resumeDownloads}
                                onPauseDownload={pauseDownloadItem}
                                onResumeDownload={resumeDownloadItem}
                                onRemoveDownload={removeDownloadItem}
                                onCancelDownload={cancelDownloadItem}
                                onRetryDownload={retryDownloadItem}
                            />
                        </LazyFeatureBoundary>
                    ) : null}
                />
            <section aria-label={currentViewName} className="flex min-h-0 min-w-0 flex-1 flex-col">
                {!search.enabled && filteringFiles && (
                    <div className="px-3 pb-0 pt-3">
                        <h2 className="text-ui font-medium text-app-text-secondary">
                            {searchTerm.trim()
                                ? t('ui_copy.search_results_for', { count: displayedFiles.length.toLocaleString(), query: searchTerm })
                                : t('ui_copy.search_results_count', { count: displayedFiles.length.toLocaleString() })}
                        </h2>
                    </div>
                )}
                {insightSummary?.scope === fileLoadScope && !insightSummary.complete && <p role="status" className="px-3 text-xs text-app-text-secondary">{t('workspace.search_partial', { count: insightSummary.count })}</p>}
                {search.enabled && (
                    <div className="flex items-center gap-2 px-3 text-ui text-app-text-secondary">
                        {search.error ? <span role="alert">{t('workspace.error_operation')}</span> :
                            <span role="status">{search.busy ? t('common.loading') :
                                !displayedFiles.length && search.complete && !search.more ? t('workspace.no_matches') :
                                t(search.complete ? 'workspace.search_complete' : 'workspace.search_partial', { count: search.total }) + (search.offline ? ' · ' + t('settings.offline') : '')}</span>}
                        {(search.more || search.error) && <button type="button" className="quiet-control" disabled={search.busy} onClick={search.request}>
                            {t(search.error ? 'common.retry' : 'workspace.show_more')}
                        </button>}
                    </div>
                )}
                {accountId && (tagFilterOpen || tagFilters.length > 0) && (
                    <LazyFeatureBoundary nonModal>
                        <LazyDesktopTagFilter
                            ownerId={accountId} files={tagFilterFiles} selected={tagFilters} any={tagAny} scope={tagScope}
                            onChange={setTagFilters} onAnyChange={setTagAny} onScopeChange={setTagScope}
                            onManage={() => setTagEditorRequest({ ownerId: accountId, files: [] })}
                        />
                    </LazyFeatureBoundary>
                )}
                {tagScope === 'all' && tagFilters.length > 0 && <p role="status" className="px-3 text-xs text-app-text-secondary">{taggedFiles.isLoading ? t('common.loading') : taggedFiles.error ? t('common.operation_failed') : t('workspace.search_partial', { count: taggedFiles.data?.count ?? 0 })}</p>}
                <FileExplorer
                    key={accountId ?? 'signed-out'}
                    folders={folders}
                    files={displayedFiles}
                    loading={search.enabled ? search.busy && !displayedFiles.length : isLoading && allFiles.length === 0}
                    error={search.enabled ? null : error}
                    showEmptyFolder={!filteringFiles && !search.enabled}
                    viewMode={viewMode}
                    selectedFiles={selectedFiles}
                    selectionHeader={windows ? { actions: selectionActions, selectAll: selection.handleSelectAll, clearSelection } : undefined}
                    activeFolderId={activeFolderId}
                    onFileClick={handleFileClick}
                    onFileDoubleClick={handleFileDoubleClick}
                    onDelete={handleDelete}
                    onDownload={(file) => queueDownload(file.id, file.name, sourceFolder(file, activeFolderId), file.size)}
                    onPreview={handlePreview}
                    onLocalPlayer={file => launchLocalPlayer(file)}
                    onLocalPlayerFull={launchLocalPlayerFull}
                    onManualUpload={handleManualUpload}
                    onFolderUpload={handleFolderUpload}
                    showFolderUpload={settings.zipFolders}
                    showInlineUpload={!selectableRecents}
                    onToggleSelection={handleToggleSelection}
                    onShare={setShareFile}
                    onRename={handleRename}
                    onFileMove={handleFileMove}
                    cardScale={cardScale}
                    sortField={sortField}
                    sortDirection={sortDirection}
                    onSortChange={handleSortChange}
                    onToggleFavorite={(file) => void updateActivityFlag(file, 'favorite')}
                    onTogglePinned={(file) => void updateActivityFlag(file, 'pinned')}
                    onMergeLegacySplit={(file) => void handleMergeLegacySplit(file)}
                    onGroupSplit={files => { if (accountId) setSplitRequest({ ownerId: accountId, files, mode: 'display' }); }}
                    onEditTags={files => { if (accountId) setTagEditorRequest({ ownerId: accountId, files }); }}
                    syncProgress={search.enabled ? undefined : folderSyncProgress}
                    selectionDisabled={selectionDisabled}
                    disableDrag={isCrossFolderView}
                />
            </section>
            </div>

            <DashboardDialogs connection={connection} browsing={browsing} preview={preview} selection={selection} guide={guide} dialogs={dialogs} uploads={uploads} downloads={downloads} sharing={sharing} />
            {fullMovieRequest && <Suspense fallback={null}><LazyDriveFullMoviePanel request={fullMovieRequest} onClose={() => setFullMovieRequest(null)} /></Suspense>}
                <DragOverlay dropAnimation={null}>
                    {internalDrag && internalDrag.ownerId === accountId && (
                        <div className="flex max-w-xs items-center gap-2 rounded-lg border border-app-accent/40 bg-app-surface px-3 py-2 text-sm font-medium text-app-text shadow-2xl">
                            <Files className="h-4 w-4 shrink-0 text-app-accent" />
                            <span className="truncate"><bdi dir="auto">{sanitizeDisplayName(internalDrag.label)}</bdi></span>
                            {internalDrag.fileIds.length > 1 && (
                                <span className="rounded-full bg-app-accent px-1.5 py-0.5 text-[10px] font-bold text-app-accent-contrast">
                                    {internalDrag.fileIds.length}
                                </span>
                            )}
                        </div>
                    )}
                </DragOverlay>
            </div>
        </DndContext>
    );
}
