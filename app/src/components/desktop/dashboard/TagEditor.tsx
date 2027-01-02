import { useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'react-i18next';
import { useModalFocus } from '../../../hooks/useModalFocus';
import type { TelegramFile } from '../../../types';
import { editFileTags, normalizeTags, refreshFileTags, type CommonTag, type TagState } from '../../../services/fileTags';
import { sanitizeDisplayName } from '../../../utils/displayName';

export function TagEditor({ ownerId, files, folderId, onClose }: {
  ownerId: string; files: TelegramFile[]; folderId: number | null; onClose: () => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const panel = useRef<HTMLDivElement>(null);
  useModalFocus(panel, onClose);
  const state = useQuery({ queryKey: ['file-tags', ownerId], queryFn: () => invoke<TagState>('cmd_get_tag_state', { ownerId }) });
  const [input, setInput] = useState('');
  const [publish, setPublish] = useState(true);
  const [allowProtected, setAllowProtected] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [applied, setApplied] = useState<string[]>([...new Set(files.flatMap(file => file.tags ?? []))]);
  const [managing, setManaging] = useState(files.length === 0);
  const [color, setColor] = useState('#3b82f6');
  const common = state.data?.common ?? [];
  const control = 'quiet-control min-h-9 rounded border border-app-border px-3 text-sm';
  const run = async (work: () => Promise<void>) => {
    setBusy(true); setError('');
    try { await work(); } catch { setError(t('common.operation_failed')); } finally { setBusy(false); }
  };
  const apply = (tags: string[], remove: boolean) => void run(async () => {
    const results = await editFileTags(ownerId, files, tags, remove, publish, allowProtected, folderId);
    await refreshFileTags(client, ownerId, results);
    if (results.some(result => result.status === 'failed')) { setError(t('tag_ui.failed')); return; }
    setApplied(current => remove ? current.filter(tag => !tags.includes(tag)) : [...new Set([...current, ...tags])]);
    setInput('');
  });
  const saveCommon = (tags: CommonTag[]) => void run(async () => {
    await invoke('cmd_save_common_tags', { ownerId, tags });
    await refreshFileTags(client, ownerId, [], []);
    setInput('');
  });
  return <div className="viewer-overlay fixed inset-0 z-[220] flex items-center justify-center p-4" onClick={onClose}>
    <div ref={panel} role="dialog" aria-modal="true" aria-label={t('tag_ui.edit')} tabIndex={-1} className="max-h-[85vh] w-full max-w-xl space-y-4 overflow-auto rounded-xl border border-app-border bg-app-surface p-5" onClick={event => event.stopPropagation()}>
      <div className="flex items-center justify-between gap-2"><h2 className="font-semibold">{t('tag_ui.edit')}</h2><button className={control} onClick={onClose}>{t('common.close')}</button></div>
      {files.length > 0 && <><p className="text-sm text-app-text-secondary">{files.length === 1 ? sanitizeDisplayName(files[0].name) : t('workspace.selected_count', { count: files.length })}</p>
        <div className="flex flex-wrap gap-2">{applied.map(tag => <button key={tag} className={control} disabled={busy} onClick={() => apply([tag], true)} aria-label={t('workspace.remove_tag') + ' #' + tag}>#{tag} ×</button>)}</div>
        <label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={publish} onChange={event => setPublish(event.target.checked)} />{t('tag_ui.sync')}</label>
        {files.some(file => (file.encryption_state ?? 'plain') !== 'plain') && <label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={allowProtected} onChange={event => setAllowProtected(event.target.checked)} />{t('tag_ui.protected_sync')}</label>}
      </>}
      <div className="flex gap-2"><input aria-label={t('tag_ui.input')} placeholder={t('tag_ui.input')} className={control + ' min-w-0 flex-1'} value={input} onChange={event => setInput(event.target.value)} />
        <button className={control} disabled={busy || !input.trim()} onClick={() => {
          try { const tags = normalizeTags(input); if (managing) saveCommon([...common, ...tags.map(name => ({ name, color }))]); else apply(tags, false); } catch { setError(t('common.operation_failed')); }
        }}>{t('workspace.add_tag')}</button>
      </div>
      <div className="flex items-center gap-2"><button className={control} aria-expanded={managing} onClick={() => setManaging(current => !current)}>{t('tag_ui.common')}</button>{managing && <input type="color" value={color} aria-label={t('tag_ui.color')} onChange={event => setColor(event.target.value)} />}</div>
      <div className="flex flex-wrap gap-2">{common.map((tag, index) => <span key={tag.name} className="flex items-center gap-1 rounded border border-app-border p-1">
        <button className={control} style={{ color: tag.color }} disabled={busy || files.length === 0} onClick={() => apply([tag.name], false)}>#{tag.name}</button>
        {managing && <><button className={control} disabled={busy || index === 0} aria-label={t('tag_ui.move_up', { tag: tag.name })} onClick={() => { const next = [...common]; [next[index - 1], next[index]] = [next[index], next[index - 1]]; saveCommon(next); }}>↑</button><button className={control} disabled={busy} aria-label={t('tag_ui.delete_common', { tag: tag.name })} onClick={() => saveCommon(common.filter(value => value.name !== tag.name))}>×</button></>}
      </span>)}</div>
      <p className="text-xs text-app-text-secondary">{t(managing ? 'tag_ui.common_note' : 'tag_ui.caption_note')}</p>
      {busy && <p role="status">{t('common.loading')}</p>}{error && <p role="alert" className="text-sm text-app-danger">{error}</p>}
    </div>
  </div>;
}
