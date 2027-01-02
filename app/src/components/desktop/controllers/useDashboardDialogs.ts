import { useState, useEffect, useLayoutEffect, useRef, useCallback } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import type { TelegramFile } from '../../../types';
import { useActionScope } from '../../../hooks/useActionScope';
import { useConfirm } from '../../../context/ConfirmContext';
import { ORGANIZE_FILES_EVENT } from '../../../services/workspace';
import { renameKind } from '../../../services/fileIdentity';
import { markDesktopFrontendReady, markDesktopFrontendUnready, type DesktopNavigationRequest } from '../../../services/desktopLifecycle';
import type { WorkspaceHubTab } from '../../workspace/WorkspaceHub';
import type { SettingsTab } from '../dashboard/SettingsModal';

/** Lazy feature requests and desktop navigation subscriptions, fenced by account. */
export function useDashboardDialogs(accountId: string | null) {
    const { t } = useTranslation();
    const captureMutationScope = useActionScope(accountId);
    const { dismissFileConfirmation } = useConfirm();
    useLayoutEffect(() => dismissFileConfirmation, [accountId, dismissFileConfirmation]);
    const accountIdRef = useRef(accountId);
    accountIdRef.current = accountId;
    const [workspaceKeys, setWorkspaceKeys] = useState<string[] | null>(null);
    const [workspaceInitialTab, setWorkspaceInitialTab] = useState<WorkspaceHubTab>('library');
    const [workspaceInitialTag] = useState<string | undefined>();
    const [workspaceInitialQuery, setWorkspaceInitialQuery] = useState('');
    useEffect(() => {
        const organize = (event: Event) => setWorkspaceKeys((event as CustomEvent<{ keys: string[] }>).detail.keys);
        window.addEventListener(ORGANIZE_FILES_EVENT, organize);
        return () => window.removeEventListener(ORGANIZE_FILES_EVENT, organize);
    }, []);


    const [moveRequest, setMoveRequest] = useState<{ ownerId: string; files: TelegramFile[] } | null>(null);
    const showMoveModal = moveRequest?.ownerId === accountId;
    const [showSettings, setShowSettings] = useState(false);
    const settingsModuleRequested = useRef(false);
    if (showSettings) settingsModuleRequested.current = true;
    const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTab>('general');
    const [transferCenterOpenRequest, setTransferCenterOpenRequest] = useState(0);
    const [showShortcuts, setShowShortcuts] = useState(false);
    const [showHelp, setShowHelp] = useState(false);
    const [createFolderRequest, setCreateFolderRequest] = useState(0);
    const [showRemoteUpload, setShowRemoteUpload] = useState(false);
    const [tagEditorRequest, setTagEditorRequest] = useState<{ ownerId: string; files: TelegramFile[] } | null>(null);
    const [splitRequest, setSplitRequest] = useState<{ ownerId: string; files: TelegramFile[]; mode: 'display' | 'telegram' } | null>(null);
    const [renameFolder, setRenameFolder] = useState<{ id: number; name: string } | null>(null);
    const [renameRequest, setRenameRequest] = useState<{ ownerId: string; file: TelegramFile } | null>(null);
    const renameFileTarget = renameRequest?.ownerId === accountId ? renameRequest.file : null;
    const moveFileTarget = showMoveModal && moveRequest?.files.length === 1 ? moveRequest.files[0] : null;
    useEffect(() => { setMoveRequest(null); setRenameRequest(null); setTagEditorRequest(null); setSplitRequest(null); }, [accountId]);
    useEffect(() => {
        let disposed = false;
        let stop: (() => void) | undefined;
        void listen('vault-locked', () => {
            if (disposed) return;
            dismissFileConfirmation();
            setRenameRequest(request => request && renameKind(request.file) === 'alias' ? null : request);
            setMoveRequest(null);
        }).then(unlisten => { if (disposed) unlisten(); else stop = unlisten; });
        return () => { disposed = true; stop?.(); };
    }, [dismissFileConfirmation]);
    const openTagManager = useCallback((ownerId: string) => setTagEditorRequest({ ownerId, files: [] }), []);
    useEffect(() => {
        let cancelled = false;
        let unlisten: (() => void) | undefined;
        let unlistenBackgroundHint: (() => void) | undefined;
        const initializeBridge = async () => {
            const [disposeNavigation, disposeBackgroundHint] = await Promise.all([
                listen<DesktopNavigationRequest>('desktop-navigation-request', ({ payload }) => {
                    if (payload.target === 'transfers') {
                        setTransferCenterOpenRequest(value => value + 1);
                    } else if (payload.target === 'settings') {
                        setSettingsInitialTab('general');
                        setShowSettings(true);
                    }
                }),
                listen('desktop-background-hint', () => {
                    toast.info(t('settings.desktop_background_hint'));
                }),
            ]);
            if (cancelled) {
                disposeNavigation();
                disposeBackgroundHint();
                return;
            }
            unlisten = disposeNavigation;
            unlistenBackgroundHint = disposeBackgroundHint;
            await markDesktopFrontendReady();
        };
        void initializeBridge().catch(() => {
            // Browser previews do not expose the desktop event or command bridge.
        });
        return () => {
            cancelled = true;
            unlisten?.();
            unlistenBackgroundHint?.();
            void markDesktopFrontendUnready().catch(() => {});
        };
    }, [t]);

    useEffect(() => {
        const openSettings = (event: Event) => {
            const tab = (event as CustomEvent<{ tab?: SettingsTab }>).detail?.tab ?? 'general';
            setSettingsInitialTab(tab);
            setShowSettings(true);
        };
        window.addEventListener('telegram-drive-open-settings', openSettings);
        return () => window.removeEventListener('telegram-drive-open-settings', openSettings);
    }, []);


    return { workspaceKeys, setWorkspaceKeys, workspaceInitialTab, setWorkspaceInitialTab, workspaceInitialTag, workspaceInitialQuery, setWorkspaceInitialQuery,
        moveRequest, setMoveRequest, showMoveModal, moveFileTarget, showSettings, setShowSettings, settingsModuleRequested, settingsInitialTab, setSettingsInitialTab,
        transferCenterOpenRequest, setTransferCenterOpenRequest, showShortcuts, setShowShortcuts, showHelp, setShowHelp, createFolderRequest, setCreateFolderRequest,
        showRemoteUpload, setShowRemoteUpload, tagEditorRequest, setTagEditorRequest, splitRequest, setSplitRequest, renameFolder, setRenameFolder,
        renameRequest, setRenameRequest, renameFileTarget, openTagManager, captureMutationScope, accountIdRef };
}
