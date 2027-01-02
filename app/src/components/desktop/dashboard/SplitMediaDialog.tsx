import { useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'react-i18next';
import { useModalFocus } from '../../../hooks/useModalFocus';
import { sourceFolder } from '../../../services/fileIdentity';
import type { TelegramFile } from '../../../types';
import { formatBytes } from '../../../utils';
import { sanitizeDisplayName } from '../../../utils/displayName';

export function SplitMediaDialog({ ownerId, files, folderId, mode, onClose, onMerged }: {
  ownerId: string; files: TelegramFile[]; folderId: number | null; mode: 'display' | 'telegram'; onClose: () => void; onMerged: () => void;
}) {
  const { t } = useTranslation();
  const panel = useRef<HTMLDivElement>(null);
  useModalFocus(panel, onClose);
  const [orderedFiles, setOrderedFiles] = useState(files);
  const source = sourceFolder(orderedFiles[0], folderId);
  const ids = orderedFiles.map(file => file.id);
  const inspection = useQuery({ queryKey: ['split-inspection', ownerId, source, ids.join('|')], retry: false,
    queryFn: () => {
      if (files.some(file => sourceFolder(file, folderId) !== source)) throw new Error('SPLIT_FOLDER_MISMATCH');
      return invoke<TelegramFile>('cmd_inspect_split_media', { ownerId, folderId: source, messageId: ids[0], messageIds: ids.length > 1 ? ids : null });
    },
  });
  const [keepOriginals, setKeepOriginals] = useState(true);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const title = t(mode === 'display' ? 'files.group_split_display' : 'files.merge_legacy_split');
  const control = 'quiet-control min-h-9 rounded border border-app-border px-3 text-sm';
  const apply = async () => {
    setBusy(true); setFailed(false);
    try {
      await invoke(mode === 'display' ? 'cmd_group_split_media' : 'cmd_merge_legacy_split_video', {
        ownerId, folderId: source, messageId: inspection.data?.id ?? ids[0], messageIds: ids.length > 1 ? ids : null, removeOriginals: !keepOriginals,
      });
      onMerged();
    } catch { setFailed(true); } finally { setBusy(false); }
  };
  return <div className="viewer-overlay fixed inset-0 z-[220] flex items-center justify-center p-4" onClick={busy ? undefined : onClose}>
    <div ref={panel} role="dialog" aria-modal="true" aria-label={title} tabIndex={-1} className="max-h-[85vh] w-full max-w-xl space-y-4 overflow-auto rounded-xl border border-app-border bg-app-surface p-5" onClick={event => event.stopPropagation()}>
      <h2 className="font-semibold">{title}</h2>
      {inspection.isLoading && <p role="status">{t('common.loading')}</p>}
      {inspection.error && <p role="alert" className="text-app-danger">{t('files.split_unavailable')}</p>}
      {mode === 'display' && orderedFiles.length > 1 && <ol className="space-y-1 text-sm">{orderedFiles.map((file, index) => <li className="flex items-center gap-2" key={file.id}><span className="min-w-0 flex-1 truncate">{index + 1}. {sanitizeDisplayName(file.name)}</span><button className={control} disabled={index === 0 || busy} aria-label={t('tag_ui.move_up', { tag: sanitizeDisplayName(file.name) })} onClick={() => setOrderedFiles(current => { const next = [...current]; [next[index-1], next[index]] = [next[index], next[index-1]]; return next; })}>↑</button></li>)}</ol>}
      {inspection.data?.split_media && <><p className="text-sm">{sanitizeDisplayName(inspection.data.name)} · {formatBytes(inspection.data.size)}</p><ol className="space-y-1 text-xs text-app-text-secondary">{inspection.data.split_media.parts.map(part => <li key={part.message_id}>{part.part_index}. {sanitizeDisplayName(part.name)} · {formatBytes(part.size)}</li>)}</ol>
        {mode === 'telegram' && <><p className="text-sm text-app-text-secondary">{t('files.split_group_limit')}</p><label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={keepOriginals} onChange={event => setKeepOriginals(event.target.checked)} />{t('files.keep_originals')}</label></>}
      </>}
      {failed && <p role="alert" className="text-app-danger">{t('files.merge_legacy_failed')}</p>}
      <div className="flex justify-end gap-2"><button className={control} disabled={busy} onClick={onClose}>{t('common.cancel')}</button><button className={control + ' bg-app-accent text-app-accent-contrast'} disabled={busy || !inspection.data?.split_media} onClick={() => void apply()}>{busy ? t('common.loading') : title}</button></div>
    </div>
  </div>;
}
