import { sanitizeDisplayName } from '../../../utils/displayName';
import { useCallback } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, Download, Eye, Folder, MoreVertical, Play } from 'lucide-react';
import { useDraggable, useDroppable } from '@dnd-kit/core';
import { TelegramFile } from '../../../types';
import { FileTypeIcon } from '../../shared/FileTypeIcon';
import { useVideoMetadata } from '../../../hooks/useVideoMetadata';
import { useCachedVariants } from '../../../hooks/useCachedVariants';
import { VideoMetaBadge } from '../../shared/VideoMetaBadge';
import { EncryptionBadge } from '../../shared/EncryptionBadge';
import { FileTags } from '../../shared/FileTags';
import { describeFileActions } from './fileActionDescriptors';


interface FileListItemProps {
    file: TelegramFile;
    isSelected: boolean;
    hasSelection: boolean;
    dragIds: number[];
    onToggleSelection?: () => void;
    onFileClick: (e: React.MouseEvent, file: TelegramFile) => void;
    onFileDoubleClick: (e: React.MouseEvent, file: TelegramFile) => void;
    onPreview?: () => void;
    onDownload?: () => void;
    handleContextMenu: (e: React.MouseEvent, file: TelegramFile) => void;
    disableDrag?: boolean;
}

export function FileListItem({
    file, isSelected, hasSelection, dragIds, onFileClick, onFileDoubleClick, onToggleSelection, onPreview, onDownload, handleContextMenu, disableDrag = false
}: FileListItemProps) {
    const { t, i18n } = useTranslation();
    const name = sanitizeDisplayName(file.name);
    const splitPartCount = file.split_media?.parts?.length ?? 0;
    const timestamp = Date.parse(file.created_at || '');
    const dateLabel = Number.isFinite(timestamp) ? new Date(timestamp).toLocaleDateString(i18n.resolvedLanguage, { month: 'short', day: 'numeric', year: 'numeric' }) : (file.created_at || '—');
    const { isFolder, previewAction } = describeFileActions(file);
    const fileIds = isSelected ? dragIds : [file.id];
    const {
        attributes,
        listeners,
        setNodeRef: setDraggableNodeRef,
        isDragging,
    } = useDraggable({
        id: `telegram-file-${file.folder_id ?? 'home'}-${file.id}`,
        disabled: isFolder || disableDrag,
        data: { kind: 'telegram-files', fileIds, label: name },
    });
    const {
        setNodeRef: setDroppableNodeRef,
        isOver,
        active: dragActive,
    } = useDroppable({
        id: `content-folder-${file.id}`,
        disabled: !isFolder || disableDrag,
        data: { kind: 'content-folder', folderId: file.id },
    });
    const setNodeRef = useCallback((node: HTMLDivElement | null) => {
        setDraggableNodeRef(node);
        setDroppableNodeRef(node);
    }, [setDraggableNodeRef, setDroppableNodeRef]);
    const isFileDragOver = isFolder && isOver && dragActive?.data.current?.kind === 'telegram-files';

    // Lazy video metadata badge (.mp4 only)
    const { data: videoMeta, isLoading: videoMetaLoading } = useVideoMetadata(
        file.id,
        file.folder_id ?? null,
        file.name,
    );

    // Cached HLS variants
    const { data: cachedVariants } = useCachedVariants(
        file.id,
        file.folder_id ?? null,
        file.name,
    );
    const cachedQualities = (cachedVariants || []).filter(v => v.available).map(v => v.quality);
    const fileIcon = isFolder ? <Folder className="h-4 w-4 text-app-accent" /> : <FileTypeIcon filename={file.name} className="h-4 w-4" />;

    return (
        <div
            ref={setNodeRef}
            data-file-row
            onClick={(e) => onFileClick(e, file)}
            onDoubleClick={event => { if (!(event.target as HTMLElement).closest('button')) onFileDoubleClick(event, file); }}
            onContextMenu={(e) => handleContextMenu(e, file)}
            style={{ opacity: isDragging ? 0.45 : undefined }}
            {...(!isFolder ? attributes : {})}
            {...(!isFolder ? listeners : {})}
            onKeyDown={event => { if (!isFolder && event.target === event.currentTarget) listeners?.onKeyDown?.(event); }}
            aria-disabled={undefined}
            role="group"
            aria-label={name}
            className={`group grid h-10 cursor-pointer grid-cols-[1.75rem_minmax(0,1fr)_5.5rem] items-center gap-3 border-b border-app-border-subtle px-3 transition-colors hover:bg-app-hover sm:grid-cols-[1.75rem_minmax(0,2fr)_6rem_7.5rem_5.5rem]
                ${isSelected ? 'bg-app-selected' : ''}
                ${isFileDragOver ? 'bg-app-selected ring-2 ring-inset ring-app-accent' : ''}
            `}
        >
            <div className="flex justify-center">
                {onToggleSelection ? (
                    <button type="button" aria-pressed={isSelected}
                        aria-label={t(isSelected ? 'ui_copy.deselect_file_label' : 'ui_copy.select_file_label', { name })}
                        className={`quiet-control flex h-7 w-7 items-center justify-center group-hover:opacity-100 group-focus-within:opacity-100 ${hasSelection ? '' : 'opacity-0'}`}
                        onPointerDown={event => event.stopPropagation()}
                        onClick={event => { event.stopPropagation(); onToggleSelection(); }}>
                        <span className={`flex h-4 w-4 items-center justify-center rounded border ${isSelected ? 'border-app-accent bg-app-accent text-app-accent-contrast' : 'border-app-text-tertiary'}`}>
                            {isSelected && <Check className="h-3 w-3" />}
                        </span>
                    </button>
                ) : fileIcon}
            </div>
            <div className="min-w-0 truncate text-ui font-medium text-app-text">
                {onToggleSelection && <span className="me-2 inline-flex align-middle">{fileIcon}</span>}
                <bdi dir="auto" title={name}>{name}</bdi>
                <EncryptionBadge state={file.encryption_state ?? 'plain'} className="ms-1.5 align-middle" />
                {splitPartCount >= 2 && (
                    <span className="ms-1.5 inline-flex items-center rounded bg-app-accent/10 px-1 py-0.5 align-middle text-badge font-medium text-app-accent">
                        {t('files.multipart_count', { count: splitPartCount })}
                    </span>
                )}
                <VideoMetaBadge metadata={videoMeta} isLoading={videoMetaLoading} />
                <span className="ms-1.5 inline-flex align-middle sm:hidden"><FileTags tags={file.tags} /></span>
                {cachedQualities.length > 0 && (
                    <span className="inline-flex items-center gap-0.5 ml-1.5">
                        {cachedQualities.map(q => (
                            <span key={q} className="inline-flex items-center gap-0.5 rounded bg-emerald-500/10 px-1 py-0.5 text-badge font-medium text-emerald-400">
                                <Check className="w-2.5 h-2.5" />
                                {q}
                            </span>
                        ))}
                    </span>
                )}
            </div>
            <div className="hidden truncate text-end text-metadata text-app-text-secondary sm:block"><FileTags tags={file.tags}/>{file.sizeStr}</div>
            <div className="hidden truncate text-end text-metadata tabular-nums text-app-text-tertiary sm:block" title={file.created_at}>{dateLabel}</div>

            <div className="flex items-center justify-end gap-0.5">
                {!isFolder && onPreview && (
                    <button
                        type="button"
                        onClick={(e) => { e.stopPropagation(); onPreview(); }}
                        className={`quiet-control flex h-7 w-7 items-center justify-center text-app-text-secondary transition-opacity hover:text-app-accent ${isSelected ? 'opacity-100' : 'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100'}`}
                        aria-label={`${t('files.preview')}: ${name}`}
                        title={t('files.preview')}
                    >
                        {previewAction === 'play' ? <Play className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
                    </button>
                )}
                {!isFolder && onDownload && (
                    <button
                        type="button"
                        onClick={(e) => { e.stopPropagation(); onDownload(); }}
                        className={`quiet-control flex h-7 w-7 items-center justify-center text-app-text-secondary transition-opacity hover:text-app-accent ${isSelected ? 'opacity-100' : 'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100'}`}
                        aria-label={`${t('files.download')}: ${name}`}
                        title={t('files.download')}
                    >
                        <Download className="h-3.5 w-3.5" />
                    </button>
                )}
                <button
                    type="button"
                    onClick={(e) => {
                        e.stopPropagation();
                        handleContextMenu(e, file);
                    }}
                    className="quiet-control flex h-7 w-7 items-center justify-center border border-transparent text-app-text-secondary hover:border-app-border hover:text-app-text"
                    aria-label={t('workspace.file_actions', { name })}
                >
                    <MoreVertical className="h-3.5 w-3.5" />
                </button>
            </div>
        </div>
    );
}
