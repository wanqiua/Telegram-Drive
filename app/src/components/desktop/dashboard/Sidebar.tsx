import { appLogo } from '../../../config/distribution';
import { sanitizeDisplayName } from '../../../utils/displayName';
import i18n from '../../../i18n';
import { isWindowsPlatform } from '../../../utils/platform';
import { lazy, Suspense, useEffect, useRef, useState } from 'react';
import { BarChart3, CalendarClock, Check, Clock3, Copy, Database, Eye, EyeOff, Files, FileWarning, Folder, FolderPlus, HardDrive, Hash, LogOut, PanelLeftClose, PanelLeftOpen, Pin, Plus, RefreshCw, Search, Settings2, Star, Trash2, X, type LucideIcon } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { SidebarItem } from './SidebarItem';
import { BandwidthWidget } from './BandwidthWidget';
import { TelegramFolder, BandwidthStats, FolderGroup, type SmartView } from '../../../types';
import { useSettings } from '../../../context/SettingsContext';
import {
    SortableContext,
    verticalListSortingStrategy,
    horizontalListSortingStrategy,
    useSortable,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import { CreateFolderDialog } from './CreateFolderDialog';
import { SyncStatusBadge } from '../sync/SyncStatusBadge';

const AccountTrigger = lazy(() => import('./AccountTrigger').then(module => ({ default: module.AccountTrigger })));
type SidebarPane = 'folders' | 'favorites' | 'insights';

const PRESET_COLORS = [
    '#3B82F6', // Blue
    '#10B981', // Green
    '#8B5CF6', // Purple
    '#EC4899', // Pink
    '#F59E0B', // Orange
    '#14B8A6', // Teal
    '#06B6D4', // Cyan
    '#EF4444', // Red
];

interface GroupTabProps {
    id: string;
    groupId: number | null | 'all';
    label: string;
    colorHex?: string;
    active: boolean;
    onClick: () => void;
    onEdit?: () => void;
    isSortable?: boolean;
}

function GroupTab({ id, groupId, label, colorHex, active, onClick, onEdit, isSortable = true }: GroupTabProps) {
    const {
        attributes,
        listeners,
        setNodeRef,
        transform,
        transition,
        isDragging,
    } = useSortable({
        id,
        data: { kind: 'sidebar-group', groupId },
        disabled: !isSortable ? { draggable: true, droppable: false } : false,
    });

    const style = {
        transform: CSS.Transform.toString(transform),
        transition,
        opacity: isDragging ? 0.5 : undefined,
    };

    return (
        <div
            ref={setNodeRef}
            style={style}
            {...attributes}
            {...listeners}
            onClick={onClick}
            className={`quiet-control flex h-7 flex-shrink-0 cursor-pointer select-none items-center gap-1.5 border px-2 text-badge font-medium ${
                active
                    ? 'border-app-accent/30 bg-app-selected text-app-accent'
                    : 'border-app-border bg-app-surface text-app-text-secondary hover:border-app-border-strong hover:text-app-text'
            }`}
        >
            {colorHex && (
                <span
                    className="w-2 h-2 rounded-full flex-shrink-0"
                    style={{ backgroundColor: colorHex }}
                />
            )}
            <span className="truncate max-w-[80px]"><bdi dir="auto">{label}</bdi></span>
            {onEdit && active && groupId !== 'all' && groupId !== null && (
                <button
                    onClick={(e) => {
                        e.stopPropagation();
                        onEdit();
                    }}
                    className="rounded p-0.5 text-app-text-secondary hover:bg-app-hover hover:text-app-text"
                >
                    <Settings2 className="w-3 h-3" />
                </button>
            )}
        </div>
    );
}

interface SidebarProps {
    ownerId: string | null;
    folders: TelegramFolder[];
    groups: FolderGroup[];
    activeFolderId: number | null;
    setActiveFolderId: (id: number | null) => void;
    onDelete: (id: number, name: string) => void;
    onRename: (id: number, name: string) => void;
    onToggleVisibility: (id: number, name: string, isPublic: boolean) => void;
    onExportInvite: (id: number, name: string) => void;
    onCreate: (name: string) => Promise<void>;
    isSyncing: boolean;
    isConnected: boolean;
    onSync: () => void;
    onLogout: () => void;
    bandwidth: BandwidthStats | null;
    onAssignFolderToGroup: (folderId: number, groupId: number | null) => Promise<void>;
    onCreateGroup: (name: string, colorHex: string) => Promise<void>;
    onUpdateGroup: (groupId: number, name: string, colorHex: string) => Promise<void>;
    onDeleteGroup: (groupId: number) => Promise<void>;
    createFolderRequest?: number;
    activeSmartView?: SmartView | null;
    onSmartViewChange?: (view: SmartView | null) => void;
    onOpenLibrary?: () => void;
}

export function Sidebar({
    folders, groups = [], activeFolderId, setActiveFolderId, onDelete, onRename, onToggleVisibility, onExportInvite, onCreate,
    isSyncing, isConnected, onSync, onLogout, ownerId, bandwidth,
    onAssignFolderToGroup, onCreateGroup, onUpdateGroup, onDeleteGroup, createFolderRequest = 0, activeSmartView = null, onSmartViewChange, onOpenLibrary
}: SidebarProps) {
    const [showNewFolderInput, setShowNewFolderInput] = useState(false);
    const [pane, setPane] = useState<SidebarPane>('folders');
    const [folderQuery, setFolderQuery] = useState('');
    const [showAccountMenu, setShowAccountMenu] = useState(false);
    const accountMenuRef = useRef<HTMLDivElement>(null);
    const { t } = useTranslation();
    const { settings, updateSetting } = useSettings();

    // Grouping States
    const [activeGroupId, setActiveGroupId] = useState<number | null | 'all'>('all');
    const [showGroupEditor, setShowGroupEditor] = useState(false);
    const [editingGroup, setEditingGroup] = useState<FolderGroup | null>(null); // null means creating
    const [groupName, setGroupName] = useState("");
    const [groupColor, setGroupColor] = useState("#3B82F6");

    useEffect(() => {
        if (createFolderRequest > 0) setShowNewFolderInput(true);
    }, [createFolderRequest]);

    useEffect(() => {
        if (!showAccountMenu) return;
        const onPointerDown = (event: MouseEvent) => {
            if (!accountMenuRef.current?.contains(event.target as Node)) setShowAccountMenu(false);
        };
        const onKeyDown = (event: KeyboardEvent) => {
            if (event.key === 'Escape') setShowAccountMenu(false);
        };
        document.addEventListener('mousedown', onPointerDown);
        document.addEventListener('keydown', onKeyDown);
        return () => {
            document.removeEventListener('mousedown', onPointerDown);
            document.removeEventListener('keydown', onKeyDown);
        };
    }, [showAccountMenu]);

    const handleSaveGroup = async () => {
        if (!groupName.trim()) return;
        if (editingGroup) {
            await onUpdateGroup(editingGroup.id, groupName, groupColor);
        } else {
            await onCreateGroup(groupName, groupColor);
        }
        setShowGroupEditor(false);
        setEditingGroup(null);
        setGroupName("");
        setGroupColor("#3B82F6");
    };

    const handleDeleteGroupClick = async (groupId: number) => {
        await onDeleteGroup(groupId);
        if (activeGroupId === groupId) {
            setActiveGroupId('all');
        }
        setShowGroupEditor(false);
        setEditingGroup(null);
        setGroupName("");
        setGroupColor("#3B82F6");
    };

    const filteredFolders = folders.filter(folder => {
        const matchesGroup = settings.hideGroups || activeGroupId === 'all'
            ? true
            : activeGroupId === null
                ? folder.group_id === null || folder.group_id === undefined
                : folder.group_id === activeGroupId;
        if (!matchesGroup) return false;
        const query = folderQuery.trim().toLowerCase();
        return !query || sanitizeDisplayName(folder.name).toLowerCase().includes(query);
    });

    const renderSmartViewButton = ([view, Icon, label]: readonly [SmartView, LucideIcon, string]) => (
        <button
            key={view}
            type="button"
            onClick={() => onSmartViewChange?.(view)}
            title={label}
            aria-current={activeSmartView === view ? 'page' : undefined}
            className={`quiet-control flex h-8 w-full items-center gap-2 px-2.5 text-ui font-medium ${activeSmartView === view ? 'bg-app-selected text-app-accent' : 'text-app-text-secondary hover:text-app-text'}`}
        >
            <Icon className="h-4 w-4 shrink-0" />
            <span>{label}</span>
        </button>
    );

    const selectPane = (nextPane: SidebarPane) => {
        setPane(nextPane);
        if (settings.sidebarCollapsed) updateSetting('sidebarCollapsed', false);
    };

    const isInsightsView = activeSmartView === 'large' || activeSmartView === 'old' || activeSmartView === 'duplicates';
    const isFavoritesView = activeSmartView === 'favorites' || activeSmartView === 'pinned';

    return (
        <aside
            aria-label={t('common.folders')}
            className="flex shrink-0 border-e border-app-border-subtle bg-app-sidebar"
            onClick={e => e.stopPropagation()}
        >
            <div className="desktop-rail flex shrink-0 flex-col items-center border-e border-app-border-subtle py-2" data-compact={isWindowsPlatform() || undefined}>
                {!isWindowsPlatform() && (
                    <div className="mb-2 flex h-8 w-8 items-center justify-center" title={t('common.app_title')}>
                        <img src={appLogo} className="h-6 w-6" alt={t('common.app_title')} />
                    </div>
                )}

                <div className="flex flex-1 flex-col items-center gap-1">
                    <button
                        type="button"
                        className="desktop-rail-btn"
                        data-active={pane === 'folders' && !activeSmartView ? 'true' : undefined}
                        aria-label={t('common.folders')}
                        title={t('common.folders')}
                        onClick={() => {
                            selectPane('folders');
                            if (activeSmartView) onSmartViewChange?.(null);
                        }}
                    >
                        <Folder className="h-[18px] w-[18px]" />
                    </button>
                    <button
                        type="button"
                        className="desktop-rail-btn"
                        data-active={activeSmartView === 'recents' ? 'true' : undefined}
                        aria-current={activeSmartView === 'recents' ? 'page' : undefined}
                        aria-label={t('common.recents')}
                        title={t('common.recents')}
                        onClick={() => onSmartViewChange?.('recents')}
                    >
                        <Clock3 className="h-[18px] w-[18px]" />
                    </button>
                    <button
                        type="button"
                        className="desktop-rail-btn"
                        data-active={pane === 'favorites' || isFavoritesView ? 'true' : undefined}
                        aria-current={activeSmartView === 'favorites' ? 'page' : undefined}
                        aria-label={t('common.favorites')}
                        title={t('common.favorites')}
                        onClick={() => {
                            selectPane('favorites');
                            onSmartViewChange?.('favorites');
                        }}
                    >
                        <Star className="h-[18px] w-[18px]" />
                    </button>
                    <button
                        type="button"
                        className="desktop-rail-btn"
                        data-active={activeSmartView === 'offline' ? 'true' : undefined}
                        aria-current={activeSmartView === 'offline' ? 'page' : undefined}
                        aria-label={t('common.offline_files')}
                        title={t('common.offline_files')}
                        onClick={() => onSmartViewChange?.('offline')}
                    >
                        <Database className="h-[18px] w-[18px]" />
                    </button>
                    <button
                        type="button"
                        className="desktop-rail-btn"
                        aria-label={t('workspace.tags')}
                        title={t('workspace.tags')}
                        onClick={() => window.dispatchEvent(new CustomEvent('workspace-open-tags'))}
                    >
                        <Hash className="h-[18px] w-[18px]" />
                    </button>
                    <button
                        type="button"
                        className="desktop-rail-btn"
                        data-active={pane === 'insights' || isInsightsView ? 'true' : undefined}
                        aria-label={t('common.storage_insights')}
                        title={t('common.storage_insights')}
                        onClick={() => selectPane('insights')}
                    >
                        <BarChart3 className="h-[18px] w-[18px]" />
                    </button>
                    {onOpenLibrary && (
                        <button
                            type="button"
                            className="desktop-rail-btn"
                            aria-label={t('workspace.title')}
                            title={t('workspace.title')}
                            onClick={onOpenLibrary}
                        >
                            <Files className="h-[18px] w-[18px]" />
                        </button>
                    )}
                </div>

                <div className="flex flex-col items-center gap-1 pt-2">
                    {ownerId && (
                        <div className="desktop-rail-account w-9">
                            <Suspense fallback={null}>
                                <AccountTrigger key={ownerId} ownerId={ownerId} collapsed onLogout={onLogout} />
                            </Suspense>
                        </div>
                    )}
                    <button
                        type="button"
                        onClick={onSync}
                        disabled={isSyncing}
                        className={`desktop-rail-btn sidebar-sync-action text-app-accent ${isSyncing ? 'cursor-not-allowed opacity-50' : ''}`}
                        aria-label={isSyncing ? t('common.syncing') : t('common.sync')}
                        title={isSyncing ? t('common.syncing') : t('common.sync')}
                    >
                        <RefreshCw className={`h-4 w-4 ${isSyncing ? 'animate-spin' : ''}`} />
                    </button>
                    <div className="w-9">
                        <SyncStatusBadge collapsed />
                    </div>
                    <button
                        type="button"
                        onClick={() => updateSetting('sidebarCollapsed', !settings.sidebarCollapsed)}
                        className="desktop-rail-btn"
                        aria-label={settings.sidebarCollapsed ? t('common.expand_sidebar') : t('common.collapse_sidebar')}
                        title={settings.sidebarCollapsed ? t('common.expand_sidebar') : t('common.collapse_sidebar')}
                    >
                        {settings.sidebarCollapsed ? <PanelLeftOpen className="h-4 w-4" /> : <PanelLeftClose className="h-4 w-4" />}
                    </button>
                    <div className="relative" ref={accountMenuRef}>
                        <button
                            type="button"
                            onClick={() => setShowAccountMenu(value => !value)}
                            className="desktop-rail-btn relative"
                            data-active={showAccountMenu ? 'true' : undefined}
                            aria-label={t('common.sign_out')}
                            aria-haspopup="dialog"
                            aria-expanded={showAccountMenu}
                            title={isConnected ? t('common.connected_telegram') : t('common.disconnected_telegram')}
                        >
                            <LogOut className="h-4 w-4" />
                            <span className={`absolute bottom-1.5 end-1.5 h-2 w-2 rounded-full ring-2 ring-app-sidebar ${isConnected ? 'bg-app-success' : 'bg-app-danger'}`} />
                        </button>
                        {showAccountMenu && (
                            <div
                                role="dialog"
                                aria-label={t('common.sign_out')}
                                className="quiet-menu absolute bottom-0 start-full z-50 ms-2 flex w-60 flex-col gap-2.5 p-3"
                            >
                                <div className="flex items-center gap-2 text-metadata text-app-text-secondary">
                                    <span className={`h-2 w-2 shrink-0 rounded-full ${isConnected ? 'bg-app-success' : 'bg-app-danger'}`} />
                                    <span className="truncate">{isConnected ? t('common.connected_telegram') : t('common.disconnected_telegram')}</span>
                                </div>
                                {bandwidth && <BandwidthWidget bandwidth={bandwidth} />}
                                <button
                                    type="button"
                                    onClick={() => { setShowAccountMenu(false); onLogout(); }}
                                    className="quiet-control sidebar-logout-action flex h-8 w-full items-center justify-center gap-1.5 px-2.5 text-badge font-medium text-app-danger"
                                    title={i18n.t('common.sign_out')}
                                >
                                    <LogOut className="h-3.5 w-3.5" />
                                    {t('common.logout')}
                                </button>
                            </div>
                        )}
                    </div>
                </div>
            </div>

            {!settings.sidebarCollapsed && (
                <div className="flex w-[208px] shrink-0 flex-col">
                    {pane === 'folders' && (
                        <>
                            <div className="desktop-chrome-row justify-between px-3">
                                <span className="truncate text-ui font-semibold text-app-text">{t('common.folders')}</span>
                                <div className="flex items-center gap-0.5">
                                    <button
                                        type="button"
                                        onClick={() => updateSetting('hideGroups', !settings.hideGroups)}
                                        className="quiet-control flex h-7 w-7 items-center justify-center text-app-text-tertiary hover:text-app-text"
                                        aria-label={settings.hideGroups ? t('common.show_groups') : t('common.hide_groups')}
                                        title={settings.hideGroups ? t('common.show_groups') : t('common.hide_groups')}
                                    >
                                        {settings.hideGroups ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
                                    </button>
                                    {!settings.hideGroups && (
                                        <button
                                            type="button"
                                            onClick={() => {
                                                setEditingGroup(null);
                                                setGroupName("");
                                                setGroupColor("#3B82F6");
                                                setShowGroupEditor(true);
                                            }}
                                            className="quiet-control flex h-7 w-7 items-center justify-center text-app-text-tertiary hover:text-app-text"
                                            aria-label={t('common.create_group')}
                                            title={t('common.create_group')}
                                        >
                                            <Plus className="h-3.5 w-3.5" />
                                        </button>
                                    )}
                                    <button
                                        type="button"
                                        onClick={() => setShowNewFolderInput(true)}
                                        className="quiet-control flex h-7 w-7 items-center justify-center text-app-accent hover:bg-app-hover"
                                        aria-label={t('common.create_folder')}
                                        title={t('common.create_folder')}
                                    >
                                        <FolderPlus className="h-3.5 w-3.5" />
                                    </button>
                                </div>
                            </div>

                            <div className="px-2.5 pb-1.5 pt-2">
                                <div className="flex h-7 items-center gap-1.5 rounded-control border border-app-border-subtle bg-app-surface-sunken/50 px-2 focus-within:border-app-accent/60">
                                    <Search className="h-3 w-3 shrink-0 text-app-text-tertiary" aria-hidden="true" />
                                    <input
                                        type="text"
                                        value={folderQuery}
                                        onChange={event => setFolderQuery(event.target.value)}
                                        placeholder={t('common.folders')}
                                        aria-label={t('common.folders')}
                                        className="min-w-0 flex-1 bg-transparent text-xs text-app-text outline-none placeholder:text-app-text-tertiary"
                                    />
                                    {folderQuery && (
                                        <button
                                            type="button"
                                            onClick={() => setFolderQuery('')}
                                            aria-label={t('common.clear')}
                                            className="text-app-text-tertiary hover:text-app-text"
                                        >
                                            <X className="h-3 w-3" />
                                        </button>
                                    )}
                                </div>
                            </div>

                            {!settings.hideGroups && showGroupEditor && (
                                <div className="quiet-surface mx-2.5 mb-2 flex flex-col gap-2.5 p-2.5 ui-enter">
                                    <div>
                                        <label className="mb-1 block text-badge font-medium text-app-text-secondary">
                                            {editingGroup ? t('common.edit_group_name') : t('common.new_group_name')}
                                        </label>
                                        <input
                                            autoFocus
                                            type="text"
                                            className="quiet-control h-8 w-full border border-app-border bg-app-surface-sunken/50 px-2 text-ui text-app-text outline-none"
                                            placeholder={t('common.enter_group_name')}
                                            value={sanitizeDisplayName(groupName)}
                                            onChange={e => setGroupName(e.target.value)}
                                        />
                                    </div>

                                    <div>
                                        <label className="mb-1 block text-badge font-medium text-app-text-secondary">
                                            {t('common.theme_color')}
                                        </label>
                                        <div className="flex flex-wrap gap-1.5">
                                            {PRESET_COLORS.map(color => (
                                                <button
                                                    key={color}
                                                    type="button"
                                                    onClick={() => setGroupColor(color)}
                                                    className={`h-5 w-5 rounded-full border transition-all ${
                                                        groupColor === color
                                                            ? 'scale-110 border-white shadow-md ring-1 ring-telegram-primary'
                                                            : 'border-transparent hover:scale-105'
                                                    }`}
                                                    style={{ backgroundColor: color }}
                                                />
                                            ))}
                                        </div>
                                    </div>

                                    <div className="mt-1 flex justify-end gap-2">
                                        {editingGroup && (
                                            <button
                                                type="button"
                                                onClick={() => handleDeleteGroupClick(editingGroup.id)}
                                                className="mr-auto rounded p-1.5 text-red-500 transition-colors hover:bg-red-500/10"
                                                title={t('common.delete_group')}
                                            >
                                                <Trash2 className="h-3.5 w-3.5" />
                                            </button>
                                        )}
                                        <button
                                            type="button"
                                            onClick={() => {
                                                setShowGroupEditor(false);
                                                setEditingGroup(null);
                                            }}
                                            className="quiet-control flex h-7 items-center gap-1 px-2 text-badge font-medium text-app-text-secondary hover:text-app-text"
                                        >
                                            <X className="h-3 w-3" />
                                            {t('common.cancel')}
                                        </button>
                                        <button
                                            type="button"
                                            onClick={handleSaveGroup}
                                            disabled={!groupName.trim()}
                                            className="quiet-control flex h-7 items-center gap-1 bg-app-accent px-2.5 text-badge font-medium text-app-accent-contrast hover:bg-app-accent-hover disabled:opacity-50"
                                        >
                                            <Check className="h-3 w-3" />
                                            {t('common.save')}
                                        </button>
                                    </div>
                                </div>
                            )}

                            {!settings.hideGroups && (
                                <div
                                    className="group-tabs-scroll flex items-center gap-1.5 overflow-x-auto px-2.5 pb-2 pt-0.5"
                                    style={{ scrollbarWidth: 'none', msOverflowStyle: 'none' }}
                                >
                                    <GroupTab
                                        id="group-tab-all"
                                        groupId="all"
                                        label={t('common.all')}
                                        active={activeGroupId === 'all'}
                                        onClick={() => setActiveGroupId('all')}
                                        isSortable={false}
                                    />
                                    <GroupTab
                                        id="group-tab-unassigned"
                                        groupId={null}
                                        label={t('common.unassigned')}
                                        active={activeGroupId === null}
                                        onClick={() => setActiveGroupId(null)}
                                        isSortable={false}
                                    />
                                    <SortableContext
                                        items={groups.map(g => `group-tab-${g.id}`)}
                                        strategy={horizontalListSortingStrategy}
                                    >
                                        {groups.map(group => (
                                            <GroupTab
                                                key={group.id}
                                                id={`group-tab-${group.id}`}
                                                groupId={group.id}
                                                label={sanitizeDisplayName(group.name)}
                                                colorHex={group.color_hex}
                                                active={activeGroupId === group.id}
                                                onClick={() => setActiveGroupId(group.id)}
                                                onEdit={() => {
                                                    setEditingGroup(group);
                                                    setGroupName(group.name);
                                                    setGroupColor(group.color_hex || "#3B82F6");
                                                    setShowGroupEditor(true);
                                                }}
                                            />
                                        ))}
                                    </SortableContext>
                                </div>
                            )}

                            <nav className="custom-scrollbar min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 pb-2">
                                <SidebarItem
                                    icon={HardDrive}
                                    label={t('common.saved_messages')}
                                    active={activeFolderId === null && !activeSmartView}
                                    onClick={() => { onSmartViewChange?.(null); setActiveFolderId(null); }}
                                    folderId={null}
                                    collapsed={false}
                                />
                                <SortableContext
                                    items={filteredFolders.map(folder => `folder-${folder.id}`)}
                                    strategy={verticalListSortingStrategy}
                                >
                                    {filteredFolders.map(folder => (
                                        <SidebarItem
                                            key={folder.id}
                                            icon={Folder}
                                            label={sanitizeDisplayName(folder.name)}
                                            active={activeFolderId === folder.id && !activeSmartView}
                                            onClick={() => { onSmartViewChange?.(null); setActiveFolderId(folder.id); }}
                                            onDelete={() => onDelete(folder.id, folder.name)}
                                            onRename={() => onRename(folder.id, folder.name)}
                                            onToggleVisibility={() => onToggleVisibility(folder.id, folder.name, !!(folder.is_public || folder.username))}
                                            onExportInvite={() => onExportInvite(folder.id, folder.name)}
                                            folderId={folder.id}
                                            isPublic={!!(folder.is_public || folder.username)}
                                            collapsed={false}
                                            groups={groups}
                                            onAssignFolderToGroup={onAssignFolderToGroup}
                                        />
                                    ))}
                                </SortableContext>
                            </nav>
                            {!isConnected && (
                                <div className="flex shrink-0 items-center gap-2 border-t border-app-border-subtle px-3 py-1.5 text-metadata text-app-danger" role="status">
                                    <span className="h-2 w-2 shrink-0 rounded-full bg-app-danger" />
                                    <span className="truncate">{t('common.disconnected_telegram')}</span>
                                </div>
                            )}
                        </>
                    )}

                    {pane === 'favorites' && (
                        <>
                            <div className="desktop-chrome-row justify-between px-3">
                                <span className="truncate text-ui font-semibold text-app-text">{t('common.favorites')}</span>
                            </div>
                            <nav className="min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 py-2">
                                {([
                                    ['favorites', Star, t('common.favorites')],
                                    ['pinned', Pin, t('common.pinned')],
                                ] as const).map(renderSmartViewButton)}
                            </nav>
                        </>
                    )}

                    {pane === 'insights' && (
                        <>
                            <div className="desktop-chrome-row justify-between px-3">
                                <span className="truncate text-ui font-semibold text-app-text">{t('common.storage_insights')}</span>
                            </div>
                            <nav className="min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 py-2">
                                {([
                                    ['large', FileWarning, t('common.large_files')],
                                    ['old', CalendarClock, t('common.old_files')],
                                    ['duplicates', Copy, t('common.duplicates')],
                                ] as const).map(renderSmartViewButton)}
                            </nav>
                        </>
                    )}
                </div>
            )}

            {showNewFolderInput && (
                <CreateFolderDialog onClose={() => setShowNewFolderInput(false)} onCreate={onCreate} />
            )}
        </aside>
    );
}
