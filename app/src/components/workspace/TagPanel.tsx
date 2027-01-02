import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'react-i18next';
import { ArrowUp, Settings2, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import type { WorkspaceFile } from '../../services/workspace';
import { refreshFileTags } from '../../services/fileTags';

interface CommonTag { name: string; color: string }
interface Edit { key: string; add: string[]; remove: string[]; sync: boolean; allowProtected: boolean }
interface Status { key: string; tags: string[]; status: string; error?: string; pending?: Edit }
interface State { ownerId: string; common: CommonTag[]; files: Status[] }
const control = 'quiet-control min-h-9 border border-app-border px-3 text-sm';
export function TagPanel({ ownerId, files, selected, filter, setFilter }: {
  ownerId: string; files: WorkspaceFile[]; selected: WorkspaceFile[]; filter: string[]; setFilter: (tags: string[]) => void;
}) {
  const { t } = useTranslation(); const client = useQueryClient();
  const state = useQuery({ queryKey: ['file-tags', ownerId], queryFn: () => invoke<State>('cmd_get_tag_state', { ownerId }) });
  const [text, setText] = useState(''); const [sync, setSync] = useState(false);
  const [publish, setPublish] = useState(true);
  const [busy, setBusy] = useState(false); const [error, setError] = useState('');
  const [managing, setManaging] = useState(false); const [name, setName] = useState(''); const [color, setColor] = useState('#3b82f6');
  const known = [...new Set([...files.flatMap(f => f.tags), ...(state.data?.common ?? []).map(v => v.name)])].sort();
  const run = async (work: () => Promise<unknown>) => { setBusy(true); setError(''); try { await work(); await refreshFileTags(client, ownerId); return true; } catch { setError(t('common.operation_failed')); return false; } finally { setBusy(false); } };
  const edit = (remove: boolean) => {
    const tags = text.split(/[\s,，]+/).map(v => v.replace(/^#+/, '').toLowerCase()).filter(Boolean);
    const edits = selected.map(f => ({ key: f.key, add: remove ? [] : tags, remove: remove ? tags : [], sync: publish && (sync || (!f.encryption_state || f.encryption_state === 'plain')), allowProtected: sync }));
    void run(async () => { const result = await invoke<Status[]>('cmd_edit_file_tags', { ownerId, edits }); if (result.some(v => v.status === 'failed')) setError(t('tag_ui.failed')); });
  };
  const common = state.data?.common ?? [];
  const save = (tags: CommonTag[]) => run(() => invoke('cmd_save_common_tags', { ownerId, tags }));
  const deleteCommonTag = (tagName: string) => {
    void save(common.filter(v => v.name !== tagName)).then(saved => {
      if (saved) toast.success(t('tag_ui.delete_common', { tag: tagName }));
    });
  };
  return <section aria-label={t('workspace.tags')} className="space-y-3 rounded-xl border border-app-border p-3">
    <div className="flex flex-wrap items-center gap-2">
      <h2 className="font-semibold">{t('workspace.tags')}</h2>
      <button type="button" className={control} onClick={() => setFilter([])}>{t('common.all')}</button>
      <button type="button" className={control} onClick={() => setFilter(['__untagged__'])}>{t('tag_ui.untagged')}</button>
      <button
        type="button"
        aria-expanded={managing}
        className={`${control} inline-flex items-center gap-1.5 ${managing ? 'border-app-accent bg-app-selected text-app-accent' : ''}`}
        onClick={() => setManaging(v => !v)}
      >
        <Settings2 className="h-3.5 w-3.5" aria-hidden="true" />
        {t('tag_ui.common')}
      </button>
    </div>
    <div className="flex flex-wrap gap-2">{known.map(tag => <button key={tag} aria-pressed={filter.includes(tag)} className={control} onClick={() => setFilter(filter.includes(tag) ? filter.filter(v => v !== tag) : [...filter.filter(v => v !== '__untagged__'), tag])}><span style={{ color: common.find(v => v.name === tag)?.color }}>#{tag}</span> <span className="text-app-text-secondary">{files.filter(f => f.tags.includes(tag)).length}</span></button>)}</div>
    {common.length > 0 && !managing && (
      <div className="flex flex-wrap items-center gap-2 border-t border-app-border-subtle pt-2">
        <span className="text-xs font-medium text-app-text-secondary">{t('tag_ui.common')}:</span>
        {common.map(tag => (
          <span key={tag.name} className="inline-flex items-center overflow-hidden rounded-control border border-app-border bg-app-surface-sunken/30 text-sm">
            <button type="button" className="px-2.5 py-1 hover:bg-app-hover" onClick={() => setFilter(filter.includes(tag.name) ? filter.filter(v => v !== tag.name) : [...filter.filter(v => v !== '__untagged__'), tag.name])}>
              <span style={{ color: tag.color }}>#{tag.name}</span>
            </button>
            <button
              type="button"
              disabled={busy}
              title={t('tag_ui.delete_common', { tag: tag.name })}
              aria-label={t('tag_ui.delete_common', { tag: tag.name })}
              onClick={() => deleteCommonTag(tag.name)}
              className="border-s border-app-border px-1.5 py-1 text-app-danger hover:bg-app-danger/10 disabled:opacity-40"
            >
              <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
            </button>
          </span>
        ))}
      </div>
    )}
    {managing && <div className="space-y-2 rounded-lg border border-app-border-subtle bg-app-surface-sunken/20 p-3">
      <div className="flex flex-wrap items-center gap-2">
        <input aria-label={t('workspace.tag_name')} placeholder={t('workspace.tag_name')} value={name} maxLength={40} onChange={e => setName(e.target.value)} className={control} />
        <input type="color" aria-label={t('tag_ui.color')} value={color} onChange={e => setColor(e.target.value)} />
        <button type="button" disabled={busy || !name.trim()} className={control} onClick={() => void save([...common, { name: name.trim().replace(/^#+/, ''), color }]).then(() => setName(''))}>{t('workspace.add_tag')}</button>
      </div>
      {common.map((tag, i) => <div key={tag.name} className="flex items-center gap-2 rounded-control border border-app-border-subtle bg-app-surface px-2.5 py-1.5">
        <span className="flex-1 font-medium" style={{ color: tag.color }}>#{tag.name}</span>
        <button type="button" className={`${control} inline-flex items-center gap-1`} disabled={busy || i === 0} aria-label={t('tag_ui.move_up', { tag: tag.name })} onClick={() => { const next = [...common]; [next[i-1],next[i]] = [next[i],next[i-1]]; void save(next); }}><ArrowUp className="h-3.5 w-3.5" aria-hidden="true" /></button>
        <button type="button" className={`${control} inline-flex items-center gap-1 border-app-danger/40 text-app-danger hover:bg-app-danger/10`} disabled={busy} aria-label={t('tag_ui.delete_common', { tag: tag.name })} onClick={() => deleteCommonTag(tag.name)}><Trash2 className="h-3.5 w-3.5" aria-hidden="true" /><span>{t('common.delete')}</span></button>
      </div>)}
      <p className="text-xs text-app-text-secondary">{t('tag_ui.common_note')}</p>
    </div>}
    {selected.length > 0 && <div className="space-y-2"><p className="text-sm">{t('workspace.selected_count', { count: selected.length })}</p><div className="flex flex-wrap gap-2"><input aria-label={t('tag_ui.input')} placeholder={t('tag_ui.input')} value={text} onChange={e => setText(e.target.value)} className={control + ' flex-1'}/><button disabled={busy || !text.trim()} className={control} onClick={() => edit(false)}>{t('workspace.add_tag')}</button><button disabled={busy || !text.trim()} className={control} onClick={() => edit(true)}>{t('workspace.remove_tag')}</button></div><div className="flex flex-wrap gap-2">{common.map(tag => <button className={control} key={tag.name} onClick={() => setText(value => [...new Set([...value.split(/\s+/).filter(Boolean), '#' + tag.name])].join(' '))}>#{tag.name}</button>)}</div><label className="flex gap-2 text-xs"><input type="checkbox" checked={sync} onChange={e => setSync(e.target.checked)}/>{t('tag_ui.protected_sync')}</label><button disabled={busy} className={control} onClick={() => void run(() => invoke('cmd_refresh_file_tags', { ownerId, keys: selected.map(v => v.key) }))}>{t('tag_ui.refresh')}</button><p className="text-xs text-app-text-secondary">{t('tag_ui.caption_note')}</p></div>}
    {state.data?.files.filter(v => selected.some(f => f.key === v.key)).map(v => <div key={v.key} className="flex items-center justify-between text-xs"><span>{t('tag_ui.' + v.status)}</span>{v.pending && <button className={control} disabled={busy} onClick={() => void run(() => invoke('cmd_edit_file_tags', { ownerId, edits: [v.pending] }))}>{t('common.retry')}</button>}</div>)}
    {selected.length > 0 && <label className="flex gap-2 text-xs"><input type="checkbox" checked={publish} onChange={event => setPublish(event.target.checked)}/>{t('workspace.tags')} → Telegram</label>}
    {error && <p role="alert" className="text-sm text-app-danger">{error}</p>}
  </section>;
}
