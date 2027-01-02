import { useState, useEffect } from 'react';
import { listen } from '@tauri-apps/api/event';
import { KeyboardSensor, PointerSensor, useSensor, useSensors, type DragStartEvent, type DragEndEvent } from '@dnd-kit/core';
import { arrayMove, sortableKeyboardCoordinates } from '@dnd-kit/sortable';
import type { TelegramFile } from '../../../types';
import { sourceFolder } from '../../../services/fileIdentity';
import { useActionScope } from '../../../hooks/useActionScope';
import type { useTelegramConnection } from '../../../hooks/useTelegramConnection';
import type { useFileBrowsing } from './useFileBrowsing';
import type { useFileSelection } from './useFileSelection';

/** Pointer/keyboard drag state and folder/group mutations. */
export function useDesktopDrag(connection: ReturnType<typeof useTelegramConnection>, browsing: ReturnType<typeof useFileBrowsing>, selection: ReturnType<typeof useFileSelection>) {
    const { accountId, activeFolderId, folders, groups, handleAssignFolderToGroup, handleReorderFolders, handleUpdateGroupOrder } = connection;
    const { displayedFiles, isCrossFolderView } = browsing;
    const { handleMoveFiles, clearSelection } = selection;
    const captureMutationScope = useActionScope(accountId);
    const [internalDrag, setInternalDrag] = useState<{ ownerId: string; fileIds: number[]; files: TelegramFile[]; label: string; isCurrent: () => boolean } | null>(null);
    const dragSensors = useSensors(
        useSensor(PointerSensor, { activationConstraint: { distance: 8 } }),
        useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
    );

    useEffect(() => { setInternalDrag(null); }, [accountId]);
    useEffect(() => {
        let disposed = false;
        let stop: (() => void) | undefined;
        void listen('vault-locked', () => { if (!disposed) setInternalDrag(null); }).then(unlisten => { if (disposed) unlisten(); else stop = unlisten; });
        return () => { disposed = true; stop?.(); };
    }, []);
    const handleInternalDragStart = (event: DragStartEvent) => {
        const isCurrent = captureMutationScope();
        if (!accountId || !isCurrent() || isCrossFolderView || event.active.data.current?.kind !== 'telegram-files') return;
        const fileIds = event.active.data.current.fileIds;
        if (!Array.isArray(fileIds) || fileIds.length === 0) return;
        const ids = fileIds.filter((id): id is number => typeof id === 'number');
        const files = displayedFiles.filter(file => ids.includes(file.id))
            .map(file => ({ ...file, folder_id: sourceFolder(file, activeFolderId) }));
        if (files.length !== ids.length) return;
        setInternalDrag({ ownerId: accountId, fileIds: ids, files, isCurrent, label: String(event.active.data.current.label || '') });
    };

    const handleInternalDragEnd = async (event: DragEndEvent) => {
        const { active, over } = event;
        const drag = internalDrag;
        setInternalDrag(null);
        if (!over || !captureMutationScope()()) return;

        const activeKind = active.data.current?.kind;
        const overKind = over.data.current?.kind;

        if (activeKind === 'telegram-files') {
            if (!drag || drag.ownerId !== accountId || !drag.isCurrent()) return;
            const fileIds = drag.fileIds;
            const targetFolderId = over.data.current?.folderId;
            const isFolderTarget = overKind === 'sidebar-folder' || overKind === 'content-folder';
            if (isFolderTarget && Array.isArray(fileIds) && (targetFolderId === null || typeof targetFolderId === 'number')) {
                if (!isCrossFolderView) await handleMoveFiles(drag.files, targetFolderId, clearSelection, true);
            }
            return;
        }

        if (activeKind === 'sidebar-folder') {
            const draggedFolderId = active.data.current?.folderId;
            if (typeof draggedFolderId !== 'number') return;

            if (overKind === 'sidebar-group') {
                const groupId = over.data.current?.groupId;
                await handleAssignFolderToGroup(draggedFolderId, typeof groupId === 'number' ? groupId : null);
                return;
            }

            if (overKind === 'sidebar-folder') {
                const overFolderId = over.data.current?.folderId;
                if (typeof overFolderId !== 'number' || draggedFolderId === overFolderId) return;
                const oldIndex = folders.findIndex(folder => folder.id === draggedFolderId);
                const newIndex = folders.findIndex(folder => folder.id === overFolderId);
                if (oldIndex !== -1 && newIndex !== -1) {
                    await handleReorderFolders(arrayMove(folders, oldIndex, newIndex));
                }
            }
            return;
        }

        if (activeKind === 'sidebar-group' && overKind === 'sidebar-group') {
            const draggedGroupId = active.data.current?.groupId;
            const overGroupId = over.data.current?.groupId;
            if (typeof draggedGroupId !== 'number' || typeof overGroupId !== 'number' || draggedGroupId === overGroupId) return;
            const oldIndex = groups.findIndex(group => group.id === draggedGroupId);
            const newIndex = groups.findIndex(group => group.id === overGroupId);
            if (oldIndex !== -1 && newIndex !== -1) {
                await handleUpdateGroupOrder(arrayMove(groups, oldIndex, newIndex));
            }
        }
    };


    return { internalDrag, setInternalDrag, dragSensors, handleInternalDragStart, handleInternalDragEnd };
}
