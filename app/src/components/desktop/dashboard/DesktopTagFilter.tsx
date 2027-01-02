import { useQuery } from '@tanstack/react-query';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'react-i18next';
import { useMemo, useState } from 'react';
import type { TelegramFile } from '../../../types';
import type { TagState } from '../../../services/fileTags';

export function DesktopTagFilter({ ownerId, files, selected, any, scope, onChange, onAnyChange, onScopeChange, onManage }: {
  ownerId: string; files: TelegramFile[]; selected: string[]; any: boolean; scope: 'current' | 'all';
  onChange: (tags: string[]) => void; onAnyChange: (value: boolean) => void; onScopeChange: (scope: 'current' | 'all') => void; onManage: () => void;
}) {
  const { t } = useTranslation();
  const [search, setSearch] = useState('');
  const state = useQuery({ queryKey: ['file-tags', ownerId], queryFn: () => invoke<TagState>('cmd_get_tag_state', { ownerId }) });
  const known = useMemo(() => [...new Set([...files.flatMap(file => file.tags ?? []), ...(state.data?.common ?? []).map(tag => tag.name), ...selected.filter(tag => tag !== '__untagged__')])], [files, state.data?.common, selected]);
  const matching = useMemo(() => known.filter(tag => !search || tag.toLowerCase().includes(search.toLowerCase())).slice(0, 12), [known, search]);
  const control = 'quiet-control min-h-8 rounded border border-app-border px-2 text-xs';
  return <div data-testid="desktop-tag-filter" className="flex flex-wrap items-center gap-2 border-b border-app-border-subtle px-3 py-2" aria-label={t('workspace.tags')}>
    <span className="text-xs text-app-text-secondary">{t('workspace.tags')}</span>
    <button className={control} aria-pressed={!selected.length} onClick={() => onChange([])}>{t('common.all')}</button>
    <button className={control} aria-pressed={selected.includes('__untagged__')} onClick={() => onChange(['__untagged__'])}>{t('tag_ui.untagged')}</button>
    <input className={control + ' w-32'} aria-label={t('workspace.tags') + ' ' + t('common.search_placeholder')} placeholder={t('workspace.tags')} value={search} onChange={event => setSearch(event.target.value)} />
    {matching.map(tag => <button key={tag} className={control + (selected.includes(tag) ? ' bg-app-selected text-app-accent' : '')} aria-pressed={selected.includes(tag)} onClick={() => onChange(selected.includes(tag) ? selected.filter(value => value !== tag) : [...selected.filter(value => value !== '__untagged__'), tag])}>#{tag}</button>)}
    {selected.length > 1 && <label className="flex gap-1 text-xs"><input type="checkbox" checked={any} onChange={event => onAnyChange(event.target.checked)} />{t('tag_ui.any')}</label>}
    <select className={control + ' ms-auto'} aria-label={t('tag_ui.filter_scope')} value={scope} onChange={event => onScopeChange(event.target.value as 'current' | 'all')}><option value="current">{t('tag_ui.current_view')}</option><option value="all">{t('workspace.all_folders')}</option></select>
    <button className={control} onClick={onManage}>{t('tag_ui.common')}</button>
  </div>;
}
