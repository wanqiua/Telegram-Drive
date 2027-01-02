import { fileLocationKey, sourceFolder } from '../../../services/fileIdentity';
import { useState, useMemo, useCallback, useRef, useEffect } from 'react';
import { Plus, ArrowUpDown, ArrowUp, ArrowDown, FolderUp } from 'lucide-react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { useTranslation } from 'react-i18next';
import { useSettings } from '../../../context/SettingsContext';
import { FileCard } from './FileCard';
import { EmptyState } from './EmptyState';
import { TelegramFile, TelegramFolder } from '../../../types';
import { ContextMenu } from './ContextMenu';
import { isSplitMediaCandidate } from './fileActionDescriptors';
import { FileListItem } from './FileListItem';
import { Skeleton } from '../../ui';
import { quietMetrics } from '../../../design/contracts';

export type SortField = 'name' | 'size' | 'date';
export type SortDirection = 'asc' | 'desc';

const GRID_GAP = quietMetrics.fileGrid.gap;
const MIN_CARD_WIDTH = quietMetrics.fileGrid.minimumCardWidth;
const MIN_CARD_HEIGHT = quietMetrics.fileGrid.minimumCardHeight;
const LIST_ROW_HEIGHT = quietMetrics.listRowHeight.desktop;

interface FileExplorerProps {
    files: TelegramFile[];
    loading: boolean;
    showEmptyFolder?: boolean;
    error: Error | null;
    viewMode: 'grid' | 'list';
    selectedFiles: TelegramFile[];
    activeFolderId: number | null;
    onFileClick: (e: React.MouseEvent, file: TelegramFile, orderedFiles: TelegramFile[]) => void;
    onFileDoubleClick: (e: React.MouseEvent, file: TelegramFile, orderedFiles: TelegramFile[]) => void;
    onDelete: (file: TelegramFile) => void;
    onDownload: (file: TelegramFile) => void;
    onPreview: (file: TelegramFile, orderedFiles?: TelegramFile[]) => void;
    onLocalPlayer?: (file: TelegramFile) => void;
    onLocalPlayerFull?: (file: TelegramFile) => void;
    onManualUpload: () => void;
    onFolderUpload: () => void;
    showFolderUpload: boolean;
    showInlineUpload?: boolean;
    onToggleSelection: (file: TelegramFile) => void;
    selectionHeader?: {
        actions: React.ReactNode;
        selectAll: () => void;
        clearSelection: () => void;
    };
    onShare?: (file: TelegramFile) => void;
    onRename?: (file: TelegramFile) => void;
    onFileMove?: (file: TelegramFile) => void;
    folders?: TelegramFolder[];
    cardScale: number;
    sortField: SortField;
    sortDirection: SortDirection;
    onSortChange: (field: SortField) => void;
    onToggleFavorite?: (file: TelegramFile) => void;
    onTogglePinned?: (file: TelegramFile) => void;
    onMergeLegacySplit?: (file: TelegramFile) => void;
    onGroupSplit?: (files: TelegramFile[]) => void;
    onEditTags?: (files: TelegramFile[]) => void;
    syncProgress?: { active: boolean; count: number };
    selectionDisabled?: boolean;
    disableDrag?: boolean;
}


function useGridColumns(containerRef: React.RefObject<HTMLDivElement | null>) {
    const [columns, setColumns] = useState(4);
    const [containerWidth, setContainerWidth] = useState(800);

    useEffect(() => {
        if (!containerRef.current) return;

        const updateColumns = () => {
            const el = containerRef.current;
            if (!el) return;
            // clientWidth includes padding — subtract it so card size
            // calculations match the actual grid content area.
            const cs = getComputedStyle(el);
            const padX = parseFloat(cs.paddingLeft) + parseFloat(cs.paddingRight);
            const width = el.clientWidth - padX;
            setContainerWidth(width > 0 ? width : 800);
            if (width < 640) setColumns(2);
            else if (width < 768) setColumns(3);
            else if (width < 1024) setColumns(4);
            else if (width < 1280) setColumns(5);
            else setColumns(6);
        };

        updateColumns();
        const observer = new ResizeObserver(updateColumns);
        observer.observe(containerRef.current);
        return () => observer.disconnect();
    }, [containerRef]);

    return { columns, containerWidth };
}

export function FileExplorer({
    files, loading, showEmptyFolder = true, error, viewMode, selectedFiles, activeFolderId, selectionHeader,
    onFileClick, onFileDoubleClick, onDelete, onDownload, onPreview, onLocalPlayer, onLocalPlayerFull, onManualUpload, onFolderUpload, showFolderUpload, showInlineUpload = true, onToggleSelection, onShare, onRename, onFileMove,
    folders, cardScale, sortField, sortDirection, onSortChange, onToggleFavorite, onTogglePinned, onMergeLegacySplit, onGroupSplit, onEditTags, syncProgress, selectionDisabled = false, disableDrag = false
}: FileExplorerProps) {
    const [contextMenu, setContextMenu] = useState<{ x: number; y: number; file: TelegramFile } | null>(null);
    const { t } = useTranslation();
    const { settings } = useSettings();
    const selectionKey = useCallback((file: TelegramFile) => fileLocationKey(file, activeFolderId), [activeFolderId]);
    const selectedKeys = useMemo(() => new Set(selectedFiles.map(selectionKey)), [selectedFiles, selectionKey]);
    const dragIds = useMemo(() => disableDrag ? [] : selectedFiles.map(file => file.id), [disableDrag, selectedFiles]);

    const parentRef = useRef<HTMLDivElement>(null);
    const { columns: baseColumns, containerWidth } = useGridColumns(parentRef);

    // Scale columns by cardScale: higher scale = fewer columns = larger cards.
    // Keep a compact protected footprint so 50–75% zoom can add columns while
    // long names, metadata, thumbnails, and actions remain clipped per card.
    const desiredColumns = Math.max(1, Math.round(baseColumns / cardScale));
    const safeColumns = Math.max(1, Math.floor((containerWidth + GRID_GAP) / (MIN_CARD_WIDTH + GRID_GAP)));
    const columns = Math.min(desiredColumns, safeColumns);

    const cardWidth = (containerWidth - (GRID_GAP * (columns - 1))) / columns;
    const cardHeight = Math.max(MIN_CARD_HEIGHT, cardWidth * 0.75); // 4:3 until the protected minimum

    const handleContextMenu = useCallback((e: React.MouseEvent, file: TelegramFile) => {
        e.preventDefault();
        e.stopPropagation();
        setContextMenu({ x: e.clientX, y: e.clientY, file });
    }, []);

    // Drop stale actions (and any decrypted name) when a vault lock or
    // inventory refresh removes the row that opened the menu, without closing
    // when background polling or transfer updates merely recreate object refs.
    const activeContextFile = useMemo(() => {
        if (!contextMenu) return null;
        return files.find(candidate =>
            candidate.id === contextMenu.file.id
            && (candidate.folder_id ?? null) === (contextMenu.file.folder_id ?? null)
            && (candidate.type ?? 'file') === (contextMenu.file.type ?? 'file')
            && (candidate.encryption_state ?? 'plain') === (contextMenu.file.encryption_state ?? 'plain')
        ) ?? null;
    }, [contextMenu, files]);
    if (contextMenu && !activeContextFile) setContextMenu(null);

    const collator = useMemo(() => new Intl.Collator(settings.language, { numeric: true, sensitivity: 'base' }), [settings.language]);
    const sortedCache = useRef<{ files: TelegramFile[]; order: number[]; sorted: TelegramFile[]; collator: Intl.Collator; field: SortField; direction: SortDirection; folder: number | null } | null>(null);
    const sortedFiles = useMemo(() => {
        const previous = sortedCache.current;
        const sortValue = (file: TelegramFile) => sortField === 'name' ? file.name : sortField === 'size' ? file.size || 0 : file.created_at || '';
        const sameOrder = previous && previous.collator === collator && previous.field === sortField && previous.direction === sortDirection && previous.folder === activeFolderId
            && previous.files.length === files.length && files.every((file, index) => {
                const old = previous.files[index];
                return file === old || file.id === old.id && file.folder_id === old.folder_id && file.type === old.type && sortValue(file) === sortValue(old);
            });
        let sorted: TelegramFile[];
        let order: number[];
        if (sameOrder) {
            order = previous.order;
            sorted = files.every((file, index) => file === previous.files[index]) ? previous.sorted : order.map(index => files[index]);
        } else {
            order = Array.from({ length: files.length }, (_, index) => index).sort((left, right) => {
            const a = files[left], b = files[right];
            let comparison = 0;
            switch (sortField) {
                case 'name':
                    comparison = collator.compare(a.name, b.name);
                    break;
                case 'size':
                    comparison = (a.size || 0) - (b.size || 0);
                    break;
                case 'date':
                    comparison = (a.created_at || '').localeCompare(b.created_at || '');
                    break;
            }
            return sortDirection === 'asc' ? comparison : -comparison;
        });
            sorted = order.map(index => files[index]);
        }
        sortedCache.current = { files, order, sorted, collator, field: sortField, direction: sortDirection, folder: activeFolderId };
        return sorted;
    }, [files, collator, sortField, sortDirection, activeFolderId]);

    const handlePreviewRequest = useCallback((file: TelegramFile) => {
        onPreview(file, sortedFiles);
    }, [onPreview, sortedFiles]);


    const itemsWithUpload = useMemo(() => {
        if (!showInlineUpload) return sortedFiles;
        const tail: ('upload' | 'upload-folder')[] = ['upload'];
        if (showFolderUpload) tail.push('upload-folder');
        return [...sortedFiles, ...tail];
    }, [sortedFiles, showInlineUpload, showFolderUpload]);

    const gridRows = useMemo(() => {
        const rows: (TelegramFile | 'upload' | 'upload-folder')[][] = [];
        for (let i = 0; i < itemsWithUpload.length; i += columns) {
            rows.push(itemsWithUpload.slice(i, i + columns));
        }
        return rows;
    }, [itemsWithUpload, columns]);


    const gridVirtualizer = useVirtualizer({
        count: gridRows.length,
        getScrollElement: () => parentRef.current,
        estimateSize: useCallback(() => cardHeight, [cardHeight]),
        overscan: 2,
        gap: GRID_GAP,
    });

    const listVirtualizer = useVirtualizer({
        count: itemsWithUpload.length,
        getScrollElement: () => parentRef.current,
        estimateSize: () => LIST_ROW_HEIGHT,
        overscan: 5,
    });

    useEffect(() => {
        if (parentRef.current) {
            parentRef.current.scrollTop = 0;
        }
        gridVirtualizer.scrollToOffset(0);
        listVirtualizer.scrollToOffset(0);
    }, [activeFolderId, gridVirtualizer, listVirtualizer]);

    // Remeasure the grid virtualizer when columns or cardHeight changes to prevent overlapping
    useEffect(() => {
        gridVirtualizer.measure();
    }, [columns, cardHeight, gridVirtualizer]);

    const SortIcon = ({ field }: { field: SortField }) => {
        if (sortField !== field) return <ArrowUpDown className="h-3 w-3 opacity-40" />;
        return sortDirection === 'asc'
            ? <ArrowUp className="h-3 w-3 text-app-accent" />
            : <ArrowDown className="h-3 w-3 text-app-accent" />;
    };

    if (loading || (!error && syncProgress?.active && files.length === 0)) {
        return (
            <div className="custom-scrollbar flex-1 overflow-hidden p-3" aria-label={t('common.loading')}>
                {viewMode === 'grid' ? (
                    <div className="grid grid-cols-[repeat(auto-fill,minmax(120px,1fr))] gap-3">
                        {Array.from({ length: 12 }, (_, index) => (
                            <div key={index} className="h-[90px] overflow-hidden rounded-container border border-app-border-subtle bg-app-surface/35 p-3">
                                <Skeleton className="h-12 w-12" />
                                <Skeleton className="mt-5 h-3 w-4/5" />
                                <Skeleton className="mt-2 h-2.5 w-2/5" />
                            </div>
                        ))}
                    </div>
                ) : (
                    <div className="border-y border-app-border-subtle">
                        {Array.from({ length: 10 }, (_, index) => (
                            <div key={index} className="flex h-10 items-center gap-3 border-b border-app-border-subtle px-3 last:border-b-0">
                                <Skeleton className="h-4 w-4" />
                                <Skeleton className="h-3 w-[min(22rem,55%)]" />
                                <Skeleton className="ms-auto h-3 w-16" />
                            </div>
                        ))}
                    </div>
                )}
            </div>
        );
    }

    if (error) {
        return <div className="flex flex-1 items-center justify-center p-3 text-ui text-app-danger">{t('ui_copy.error_loading_files')}</div>;
    }

    if (files.length === 0) {
        if (!showEmptyFolder) return null;
        return (
            <div className="flex-1 overflow-auto p-3">
                <EmptyState onUpload={showInlineUpload ? onManualUpload : undefined} />
            </div>
        );
    }

    const hasSelection = selectedKeys.size > 0;
    const allSelected = hasSelection && files.every(file => selectedKeys.has(selectionKey(file)));
    const showActions = Boolean(selectionHeader && hasSelection);
    const gridSelectAll = selectionHeader && viewMode === 'grid' && !selectionDisabled;
    const contextSelection = activeContextFile && selectedKeys.has(selectionKey(activeContextFile)) ? selectedFiles : null;
    const splitSelection = contextSelection?.every(file => sourceFolder(file, activeFolderId) === sourceFolder(activeContextFile, activeFolderId)) ? contextSelection : null;
    const header = (
        <div className={selectionHeader ? 'bg-app-canvas' : undefined} data-file-header>
            <div className={`grid items-center gap-3 border-b border-app-border-subtle px-3 text-metadata font-medium text-app-text-secondary select-none ${selectionHeader ? 'h-[38px]' : 'h-8'}
                ${showActions ? 'grid-cols-[1.75rem_minmax(0,1fr)] bg-app-selected' : 'grid-cols-[1.75rem_minmax(0,1fr)_5.5rem] sm:grid-cols-[1.75rem_minmax(0,2fr)_6rem_7.5rem_5.5rem] bg-app-surface-sunken/20'}`}>
                {selectionHeader && !selectionDisabled ? (
                    <input type="checkbox" aria-label={t('shortcut_labels.select_all')} title={t('shortcut_labels.select_all')}
                        className="h-4 w-4 cursor-pointer justify-self-center accent-app-accent"
                        checked={allSelected} ref={node => { if (node) node.indeterminate = hasSelection && !allSelected; }}
                        onChange={event => event.target.checked ? selectionHeader.selectAll() : selectionHeader.clearSelection()} />
                ) : <div aria-hidden="true" />}
                {showActions && selectionHeader?.actions}
                {!showActions && gridSelectAll && (
                    <button type="button" className="col-start-2 col-end-[-1] justify-self-start hover:text-app-text" onClick={selectionHeader.selectAll}>
                        {t('shortcut_labels.select_all')}
                    </button>
                )}
                {!showActions && !gridSelectAll && <>
                    <button onClick={() => onSortChange('name')} className="flex items-center gap-1 transition-colors hover:text-app-text">
                        {t('common.name')} <SortIcon field="name" />
                    </button>
                    <button onClick={() => onSortChange('size')} className="hidden sm:flex items-center justify-end gap-1 transition-colors hover:text-app-text">
                        {t('common.size')} <SortIcon field="size" />
                    </button>
                    <button onClick={() => onSortChange('date')} className="hidden sm:flex items-center justify-end gap-1 transition-colors hover:text-app-text">
                        {t('common.date')} <SortIcon field="date" />
                    </button>
                    <div aria-hidden="true" />
                </>}
            </div>
        </div>
    );

    return (
        <div
            ref={parentRef}
            data-testid="file-explorer"
            className="custom-scrollbar flex-1 overflow-auto p-3"
            onClick={event => {
                if (selectionHeader && hasSelection && !(event.target as Element).closest('[data-file-header], [role="group"], button, [role="status"]')) {
                    selectionHeader.clearSelection();
                }
            }}
        >
            <div className={selectionHeader ? 'sticky -top-3 z-20 bg-app-canvas' : 'sticky top-0 z-10'}>
                {syncProgress?.active && syncProgress.count > 0 && (
                    <div className="mx-auto mb-3 flex w-fit items-center gap-2 rounded-full border border-app-accent/20 bg-app-surface-raised px-3 py-1.5 text-xs text-app-text-secondary shadow-lg" role="status" aria-live="polite">
                        <span className="h-2 w-2 animate-pulse rounded-full bg-app-accent" />
                        {t('ui_copy.syncing_messages', { count: syncProgress.count.toLocaleString() })}
                    </div>
                )}
                {selectionHeader && header}
            </div>
            {viewMode === 'grid' ? (
                <>
                    <div
                        className={selectionHeader ? 'relative mt-2 w-full' : 'relative w-full'}
                        style={{ height: `${gridVirtualizer.getTotalSize()}px` }}
                    >
                        {gridVirtualizer.getVirtualItems().map((virtualRow) => {
                            const row = gridRows[virtualRow.index];
                            return (
                                <div
                                    key={virtualRow.key}
                                    className="absolute top-0 left-0 w-full grid"
                                    style={{
                                        height: `${cardHeight}px`,
                                        transform: `translateY(${virtualRow.start}px)`,
                                        gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))`,
                                        gap: `${GRID_GAP}px`,
                                    }}
                                >
                                    {row.map(item => {
                                        if (item === 'upload') {
                                            return (
                                                <button
                                                    key="upload"
                                                    onClick={(e) => { e.stopPropagation(); onManualUpload(); }}
                                                    className="quiet-control group flex min-w-0 flex-col items-center justify-center overflow-hidden border border-dashed border-app-border-subtle bg-app-surface/25 text-app-text-secondary hover:border-app-accent/45 hover:bg-app-surface/50 hover:text-app-accent"
                                                    style={{ height: `${cardHeight}px` }}
                                                >
                                                    <Plus className="mb-1.5 h-6 w-6" />
                                                    <span className="text-ui font-medium">{t('common.upload_file')}</span>
                                                </button>
                                            );
                                        }
                                        if (item === 'upload-folder') {
                                            return (
                                                <button
                                                    key="upload-folder"
                                                    onClick={(e) => { e.stopPropagation(); onFolderUpload(); }}
                                                    className="quiet-control group flex min-w-0 flex-col items-center justify-center overflow-hidden border border-dashed border-app-border-subtle bg-app-surface/25 text-app-text-secondary hover:border-app-accent/45 hover:bg-app-surface/50 hover:text-app-accent"
                                                    style={{ height: `${cardHeight}px` }}
                                                >
                                                    <FolderUp className="mb-1.5 h-6 w-6" />
                                                    <span className="text-ui font-medium">{t('common.upload_folder')}</span>
                                                </button>
                                            );
                                        }
                                        const file = item;
                                        return (
                                            <FileCard
                                                key={selectionKey(file)}
                                                file={file}
                                                isSelected={selectedKeys.has(selectionKey(file))}
                                                onClick={(e) => onFileClick(e, file, sortedFiles)}
                                                onDoubleClick={e => onFileDoubleClick(e, file, sortedFiles)}
                                                onContextMenu={(e) => handleContextMenu(e, file)}
                                                onDelete={() => onDelete(file)}
                                                onDownload={() => onDownload(file)}
                                                onPreview={() => handlePreviewRequest(file)}
                                                activeFolderId={sourceFolder(file, activeFolderId)}
                                                height={cardHeight}
                                                onToggleSelection={selectionDisabled ? undefined : () => onToggleSelection(file)}
                                                onShare={onShare ? () => onShare(file) : undefined}
                                                dragIds={dragIds}
                                                disableDrag={disableDrag}
                                            />
                                        );
                                    })}
                                </div>
                            );
                        })}
                    </div>
                </>
            ) : (
                <div className="flex w-full flex-col overflow-hidden border-y border-app-border-subtle">
                    {!selectionHeader && header}

                    <div
                        className="relative w-full"
                        style={{ height: `${listVirtualizer.getTotalSize()}px` }}
                    >
                        {listVirtualizer.getVirtualItems().map((virtualItem) => {
                            const item = itemsWithUpload[virtualItem.index];
                            if (item === 'upload') {
                                return (
                                    <div
                                        key="upload"
                                        className="absolute top-0 left-0 w-full"
                                        style={{ transform: `translateY(${virtualItem.start}px)` }}
                                    >
                                        <button
                                            onClick={(e) => { e.stopPropagation(); onManualUpload(); }}
                                        className="flex h-10 w-full cursor-pointer items-center gap-3 border-b border-dashed border-app-border-subtle px-3 text-app-text-secondary hover:bg-app-hover hover:text-app-text"
                                        >
                                            <div className="flex h-5 w-5 items-center justify-center"><Plus className="h-3.5 w-3.5" /></div>
                                            <span className="text-ui font-medium">{t('common.upload_file')}...</span>
                                        </button>
                                    </div>
                                );
                            }
                            if (item === 'upload-folder') {
                                return (
                                    <div
                                        key="upload-folder"
                                        className="absolute top-0 left-0 w-full"
                                        style={{ transform: `translateY(${virtualItem.start}px)` }}
                                    >
                                        <button
                                            onClick={(e) => { e.stopPropagation(); onFolderUpload(); }}
                                        className="flex h-10 w-full cursor-pointer items-center gap-3 border-b border-dashed border-app-border-subtle px-3 text-app-text-secondary hover:bg-app-hover hover:text-app-text"
                                        >
                                            <div className="flex h-5 w-5 items-center justify-center"><FolderUp className="h-3.5 w-3.5" /></div>
                                            <span className="text-ui font-medium">{t('common.upload_folder')}...</span>
                                        </button>
                                    </div>
                                );
                            }
                            const file = item;
                            return (
                                <div
                                    key={selectionKey(file)}
                                    className="absolute top-0 left-0 w-full"
                                    style={{ transform: `translateY(${virtualItem.start}px)` }}
                                >
                                    <FileListItem
                                        file={file}
                                        isSelected={selectedKeys.has(selectionKey(file))}
                                        hasSelection={hasSelection}
                                        dragIds={dragIds}
                                        onToggleSelection={selectionHeader && !selectionDisabled ? () => onToggleSelection(file) : undefined}
                                        onFileClick={(e, clickedFile) => onFileClick(e, clickedFile, sortedFiles)}
                                        onFileDoubleClick={(e, clickedFile) => onFileDoubleClick(e, clickedFile, sortedFiles)}
                                        onPreview={() => handlePreviewRequest(file)}
                                        onDownload={() => onDownload(file)}
                                        handleContextMenu={handleContextMenu}
                                        disableDrag={disableDrag}
                                    />
                                </div>
                            );
                        })}
                    </div>
                </div>
            )}

            {contextMenu && activeContextFile && (
                <ContextMenu
                    x={contextMenu.x}
                    y={contextMenu.y}
                    file={activeContextFile}
                    onClose={() => setContextMenu(null)}
                    onLocalPlayer={onLocalPlayer ? () => { onLocalPlayer(activeContextFile); setContextMenu(null); } : undefined}
                    onLocalPlayerFull={onLocalPlayerFull ? () => { onLocalPlayerFull(activeContextFile); setContextMenu(null); } : undefined}
                    onDownload={() => {
                        onDownload(activeContextFile);
                        setContextMenu(null);
                    }}
                    onDelete={() => {
                        onDelete(activeContextFile);
                        setContextMenu(null);
                    }}
                    onPreview={() => {
                        if (activeContextFile.type === 'folder') {
                            onFileDoubleClick({} as React.MouseEvent, activeContextFile, sortedFiles);
                        } else {
                            handlePreviewRequest(activeContextFile);
                        }
                        setContextMenu(null);
                    }}
                    onShare={onShare ? () => {
                        onShare(activeContextFile);
                        setContextMenu(null);
                    } : undefined}
                    onRename={onRename ? () => {
                        onRename(activeContextFile);
                        setContextMenu(null);
                    } : undefined}
                    onMove={onFileMove ? () => {
                        onFileMove(activeContextFile);
                        setContextMenu(null);
                    } : undefined}
                    folders={folders}
                    activeFolderId={activeFolderId}
                    onToggleFavorite={onToggleFavorite ? () => {
                        onToggleFavorite(activeContextFile);
                        setContextMenu(null);
                    } : undefined}
                    onTogglePinned={onTogglePinned ? () => {
                        onTogglePinned(activeContextFile);
                        setContextMenu(null);
                    } : undefined}
                    onMergeLegacySplit={onMergeLegacySplit ? () => {
                        onMergeLegacySplit(activeContextFile);
                        setContextMenu(null);
                    } : undefined}
                    onGroupSplit={onGroupSplit && (isSplitMediaCandidate(activeContextFile) || (splitSelection?.length ?? 0) > 1) ? () => {
                        onGroupSplit(splitSelection ? sortedFiles.filter(file => selectedKeys.has(selectionKey(file))) : [activeContextFile]);
                        setContextMenu(null);
                    } : undefined}
                    onEditTags={onEditTags ? () => {
                        onEditTags(contextSelection ?? [activeContextFile]);
                        setContextMenu(null);
                    } : undefined}
                />
            )}
        </div>
    )
}
