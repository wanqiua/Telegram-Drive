import { useState, useEffect, useLayoutEffect, useRef, useMemo, useCallback } from 'react';
import { listen } from '@tauri-apps/api/event';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import type { TelegramFile, SmartView } from '../../../types';
import type { useTelegramConnection } from '../../../hooks/useTelegramConnection';
import { useSettings } from '../../../context/SettingsContext';
import { useGlobalFileSearch } from '../../../hooks/useGlobalFileSearch';
import { useFileTagValues } from '../../../hooks/useFileTagValues';
import { DEFAULT_SEARCH_FILTERS, filterAndRankFiles, type FileSearchFilters } from '../../../services/fileSearch';
import { fileQueryKey, invalidateFolderFileQueries, refreshFolderFiles, updateFileQueryData } from '../../../services/fileListRefresh';
import { fileTagKey, projectFileTags, refreshFileTagInventory, invalidateFileTagValues, readTaggedFiles } from '../../../services/fileTags';
import { touchFileInventory, readOfflineFiles, readStorageInsight, readFileActivity, readBandwidth, setFileActivityFlag } from '../../../services/desktopFiles';
import { sourceFolder } from '../../../services/fileIdentity';
import { clearImageMemoryCaches } from '../../../services/imagePreviewCache';
import { sanitizeDisplayName } from '../../../utils/displayName';
import { formatBytes } from '../../../utils';
import type { SortDirection, SortField } from '../dashboard/FileExplorer';
import i18n from '../../../i18n';

const EMPTY_FILES: TelegramFile[] = [];

/** Account/view-scoped inventory, queries, tag projection and browsing preferences. */
export function useFileBrowsing(connection: ReturnType<typeof useTelegramConnection>, onManageTags: (ownerId: string) => void) {
    const { store, accountId, activeFolderId, folders, handleSyncFolders } = connection;
    const queryClient = useQueryClient();
    const { t } = useTranslation();
    const { settings, updateSettings } = useSettings();
    useEffect(() => {
        let closed = false;
        let stop: (() => void) | undefined;
        void listen<{ ownerId: string; folderId: number | null }>('file-inventory-changed', ({ payload }) => {
            if (closed || payload.ownerId !== accountId) return;
            clearImageMemoryCaches();
            void queryClient.invalidateQueries({ queryKey: fileQueryKey(payload.ownerId, payload.folderId), exact: true });
        }).then(unlisten => { if (closed) unlisten(); else stop = unlisten; });
        return () => { closed = true; stop?.(); };
    }, [accountId, queryClient]);

    useEffect(() => {
        if (!accountId) return;
        let closed = false;
        let stop: (() => void) | undefined;
        void listen<{ ownerId: string; keys: string[] }>('file-tag-values-changed', ({ payload }) => {
            if (closed || payload.ownerId !== accountId) return;
            void invalidateFileTagValues(queryClient, accountId, payload.keys).catch(() => undefined);
        }).then(unlisten => { if (closed) unlisten(); else stop = unlisten; });
        return () => { closed = true; stop?.(); };
    }, [accountId, queryClient]);

    const [activeSmartView, setActiveSmartView] = useState<SmartView | null>('recents');
    const [insightSummary, setInsightSummary] = useState<{ scope: string; count: number; complete: boolean } | null>(null);
    const [searchTerm, setSearchTerm] = useState("");
    const [searchFilters, setSearchFilters] = useState<FileSearchFilters>(DEFAULT_SEARCH_FILTERS);
    const [tagFilters, setTagFilters] = useState<string[]>([]);
    const [tagAny, setTagAny] = useState(true);
    const [tagScope, setTagScope] = useState<'current' | 'all'>('current');
    useEffect(() => { setTagFilters([]); }, [accountId]);
    useEffect(() => {
        const filter = (event: Event) => { const tag = (event as CustomEvent<{ tag: string }>).detail?.tag; if (tag) setTagFilters([tag]); };
        const manage = (event: Event) => { const tag = (event as CustomEvent<{ tag?: string }>).detail?.tag; if (tag) setTagFilters([tag]); else if (accountId) onManageTags(accountId); };
        window.addEventListener('desktop-filter-tag', filter);
        window.addEventListener('workspace-open-tags', manage);
        return () => { window.removeEventListener('desktop-filter-tag', filter); window.removeEventListener('workspace-open-tags', manage); };
    }, [accountId, onManageTags]);
    const taggedFiles = useQuery({
        queryKey: ['tagged-files', accountId, tagFilters.join('|'), tagAny],
        enabled: !!accountId && tagScope === 'all' && tagFilters.length > 0,
        queryFn: () => { if (!accountId) throw new Error('ACCOUNT_REQUIRED'); return readTaggedFiles(accountId, tagFilters, tagAny); },
    });
    const search = useGlobalFileSearch(searchTerm, searchFilters, accountId);
    const searchResults = search.enabled ? search.results : EMPTY_FILES;
    const [folderSyncProgress, setFolderSyncProgress] = useState({ active: false, count: 0 });
    const fileLoadSequenceRef = useRef(0);
    const fileLoadScope = JSON.stringify([accountId, activeSmartView, activeFolderId]);
    const fileLoadScopeRef = useRef({ key: fileLoadScope, generation: 0 });
    if (fileLoadScopeRef.current.key !== fileLoadScope) {
        fileLoadScopeRef.current = { key: fileLoadScope, generation: fileLoadScopeRef.current.generation + 1 };
    }
    useEffect(() => {
        setFolderSyncProgress({ active: false, count: 0 });
        return () => { fileLoadSequenceRef.current++; };
    }, [fileLoadScope]);
    useEffect(() => {
        if (!accountId || activeSmartView) return;
        let disposed = false;
        const touch = () => {
            void touchFileInventory(accountId, activeFolderId).then(present => {
                if (!present && !disposed) void invalidateFolderFileQueries(queryClient, activeFolderId, accountId);
            }).catch(() => {});
        };
        touch();
        const timer = window.setInterval(touch, 60_000);
        return () => { disposed = true; window.clearInterval(timer); };
    }, [accountId, activeFolderId, activeSmartView, queryClient]);
    useLayoutEffect(() => { setSearchTerm(''); }, [accountId, activeFolderId, activeSmartView]);
    useEffect(() => {
        let disposed = false;
        let stop: (() => void) | undefined;
        void listen('vault-locked', () => {
            if (disposed) return;
            fileLoadScopeRef.current.generation++;
            fileLoadSequenceRef.current++;
            setFolderSyncProgress({ active: false, count: 0 });
            void queryClient.cancelQueries({ queryKey: ['files'] }).then(() => {
                if (disposed) return;
                queryClient.setQueriesData<TelegramFile[]>({ queryKey: ['files'] }, files =>
                    files?.filter(file => file.encryption_state !== 'encrypted_unlocked'));
                void queryClient.invalidateQueries({ queryKey: ['files'] });
            });
        }).then(unlisten => { if (disposed) unlisten(); else stop = unlisten; });
        return () => { disposed = true; stop?.(); };
    }, [queryClient]);
    const { data: allFiles = EMPTY_FILES, isLoading, error } = useQuery({
        queryKey: fileQueryKey(accountId, activeFolderId, activeSmartView ?? 'folder'),
        queryFn: async ({ signal }) => {
            if (!accountId) throw new Error('ACCOUNT_REQUIRED');
            const requestSequence = ++fileLoadSequenceRef.current;
            const generation = fileLoadScopeRef.current.generation;
            const isCurrent = () => !signal.aborted
                && fileLoadScopeRef.current.generation === generation
                && fileLoadSequenceRef.current === requestSequence;
            const check = () => { if (!isCurrent()) throw new DOMException('File refresh was cancelled', 'AbortError'); };
            const previous = queryClient.getQueryData<TelegramFile[]>(fileQueryKey(accountId, activeFolderId, activeSmartView ?? 'folder'));
            const complete = async (files: TelegramFile[]) => {
                check();
                await refreshFileTagInventory(queryClient, accountId, activeFolderId, previous, files);
                check();
                return files;
            };
            if (activeSmartView) {
                let localFiles: TelegramFile[];
                if (activeSmartView === 'offline') {
                    localFiles = await readOfflineFiles(accountId);
                } else if (activeSmartView === 'large' || activeSmartView === 'old' || activeSmartView === 'duplicates') {
                    const insight = await readStorageInsight(accountId, activeSmartView);
                    check();
                    setInsightSummary({ scope: fileLoadScope, count: insight.scanned_count, complete: insight.complete });
                    localFiles = insight.files;
                } else {
                    localFiles = await readFileActivity(accountId, activeSmartView);
                }
                check();
                return complete(localFiles.map((file) => ({ ...file, sizeStr: formatBytes(file.size), type: 'file' as const })));
            }
            const queryKey = fileQueryKey(accountId, activeFolderId);
            const files = await refreshFolderFiles({
                ownerId: accountId,
                folderId: activeFolderId,
                requestId: `desktop-${crypto.randomUUID()}`,
                signal,
                isCurrent,
                cachedFiles: queryClient.getQueryData<TelegramFile[]>(queryKey),
                onFiles: files => queryClient.setQueryData(queryKey, files),
                onProgress: setFolderSyncProgress,
            });
            return complete(files);
        },
        enabled: !!store && !!accountId,
        staleTime: 5 * 60_000,
        refetchOnWindowFocus: false,
        refetchOnReconnect: false,
    });

    const filteringFiles = tagFilters.length > 0 || searchTerm.trim().length > 0 || searchFilters.type !== 'all' || searchFilters.size !== 'any' || searchFilters.date !== 'any';
    const taggedResults = taggedFiles.data?.files ?? EMPTY_FILES;
    const tagSources = useMemo(() => !searchResults.length && !taggedResults.length ? allFiles : [...allFiles, ...searchResults, ...taggedResults], [allFiles, searchResults, taggedResults]);
    const tagKeys = useMemo(() => [...new Set(tagSources.filter(file => file.type !== 'folder').map(file => fileTagKey(file, activeFolderId)))], [tagSources, activeFolderId]);
    const tagReadScope = JSON.stringify([activeFolderId, activeSmartView, searchFilters.scope, tagScope]);
    const fileTags = useFileTagValues(accountId, tagReadScope, tagKeys);
    const projection = useMemo(() => ({ cache: new WeakMap<TelegramFile, TelegramFile>(), panel: EMPTY_FILES, display: EMPTY_FILES }), [accountId, tagReadScope]);
    const tagFilterFiles = useMemo(() => projection.panel = projectFileTags(tagSources, fileTags, activeFolderId, projection.cache, projection.panel), [tagSources, fileTags, activeFolderId, projection]);
    const baseFiles = tagScope === 'all' && tagFilters.length ? taggedResults : searchFilters.scope === 'all' ? searchResults : allFiles;
    const filesWithTags = useMemo(() => projection.display = baseFiles === tagSources ? tagFilterFiles : projectFileTags(baseFiles, fileTags, activeFolderId, projection.cache, projection.display), [baseFiles, tagSources, tagFilterFiles, fileTags, activeFolderId, projection]);
    const displayedFiles = useMemo(() => {
        const filtering = searchTerm.trim() || searchFilters.type !== 'all' || searchFilters.size !== 'any' || searchFilters.date !== 'any'
            || searchFilters.protection && searchFilters.protection !== 'any';
        const matches = filtering ? filterAndRankFiles(filesWithTags, searchTerm, searchFilters) : filesWithTags;
        return !tagFilters.length ? matches : matches.filter(file => tagFilters.includes('__untagged__') ? !(file.tags ?? []).length : tagAny ? tagFilters.some(tag => (file.tags ?? []).includes(tag)) : tagFilters.every(tag => (file.tags ?? []).includes(tag)));
    }, [filesWithTags, searchTerm, searchFilters, tagFilters, tagAny]);
    const isCrossFolderView = activeSmartView !== null || (tagScope === 'all' && tagFilters.length > 0)
        || searchFilters.scope === 'all';

    const handleManualSync = useCallback(async () => {
        await handleSyncFolders();
        if (activeSmartView === null) {
            await queryClient.invalidateQueries({
                queryKey: fileQueryKey(accountId, activeFolderId),
                exact: true,
            });
        }
    }, [accountId, activeFolderId, activeSmartView, handleSyncFolders, queryClient]);

    const { data: bandwidth } = useQuery({
        queryKey: ['bandwidth'],
        queryFn: readBandwidth,
        refetchInterval: 5000,
        enabled: !!store
    });


    const [cardScale, setCardScale] = useState(1.0);
    const sortField: SortField = settings.fileSortField;
    const sortDirection: SortDirection = settings.fileSortDirection;
    const handleSortChange = (field: SortField) => {
        if (field === sortField) {
            updateSettings({
                fileSortField: field,
                fileSortDirection: sortDirection === 'asc' ? 'desc' : 'asc',
            });
            return;
        }
        updateSettings({ fileSortField: field, fileSortDirection: 'asc' });
    };
    const currentFolderName = activeFolderId === null
        ? t('common.saved_messages')
        : folders.find(f => f.id === activeFolderId)?.name || t('common.folders');
    const currentViewName = activeSmartView
        ? ({
            recents: t('common.recents'),
            favorites: t('common.favorites'),
            pinned: t('common.pinned'),
            offline: t('common.offline_files'),
            large: t('common.large_files'),
            old: t('common.old_files'),
            duplicates: t('common.duplicates'),
        } as const)[activeSmartView]
        : sanitizeDisplayName(currentFolderName);

    const updateActivityFlag = useCallback(async (file: TelegramFile, flag: 'favorite' | 'pinned') => {
        if (!accountId) return;
        const generation = fileLoadScopeRef.current.generation;
        const nextValue = flag === 'favorite' ? !file.is_favorite : !file.is_pinned;
        try {
        await setFileActivityFlag(accountId, file, activeFolderId, flag, nextValue);
        if (generation !== fileLoadScopeRef.current.generation) return;
        updateFileQueryData(
            queryClient,
            sourceFolder(file, activeFolderId),
            new Set([file.id]),
            current => ({
                ...current,
                [flag === 'favorite' ? 'is_favorite' : 'is_pinned']: nextValue,
            }),
            accountId,
        );
        await queryClient.invalidateQueries({
            queryKey: ['files', flag === 'favorite' ? 'favorites' : 'pinned'],
            predicate: query => query.queryKey[query.queryKey.length - 1] === accountId,
        });
        toast.success(flag === 'favorite'
            ? (nextValue ? i18n.t('navigation_copy.favorite_added') : i18n.t('navigation_copy.favorite_removed'))
            : (nextValue ? i18n.t("common.pinned") : i18n.t('navigation_copy.unpinned')));
        } catch {
            if (generation === fileLoadScopeRef.current.generation) toast.error(t('common.operation_failed'));
        }
    }, [accountId, activeFolderId, queryClient, t]);



    return { activeSmartView, setActiveSmartView, insightSummary, searchTerm, setSearchTerm, searchFilters, setSearchFilters,
        tagFilters, setTagFilters, tagAny, setTagAny, tagScope, setTagScope, taggedFiles, search, folderSyncProgress,
        fileLoadScope, fileLoadScopeRef, allFiles, displayedFiles, isLoading, error, filteringFiles, tagFilterFiles,
        isCrossFolderView, handleManualSync, bandwidth, cardScale, setCardScale, sortField, sortDirection, handleSortChange,
        currentViewName, updateActivityFlag };
}
