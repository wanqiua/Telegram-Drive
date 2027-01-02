import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { HardDrive, FolderOpen } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useActionScope } from '../../../../../hooks/useActionScope';
import { getCurrentAccountId } from '../../../../../services/currentAccount';
import { readSplitStorage, saveSplitStorage, SPLIT_STORAGE_CHANGED } from '../../../../../services/mediaSplitStorage';
import type { SplitStorageConfig } from '../../../../../services/mediaSplitStorage';
import { useSettingsSession } from './SettingsSession';

export function SplitStorageSettingsSection() {
    const { t } = useTranslation();
    const { active } = useSettingsSession();
    const capture = useActionScope(active ? 'split-storage' : null);
    const title = useId();
    const request = useRef(0);
    const working = useRef(false);
    const [config, setConfig] = useState<SplitStorageConfig | null>(null);
    const [ownerId, setOwnerId] = useState<string | null>(null);
    const [directory, setDirectory] = useState<string | null>(null);
    const [maximum, setMaximum] = useState('8');
    const [reserve, setReserve] = useState('2');
    const [loading, setLoading] = useState(false);
    const [saving, setSaving] = useState(false);
    const [choosing, setChoosing] = useState(false);
    const [saved, setSaved] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const apply = (value: SplitStorageConfig) => { setConfig(value); setDirectory(value.uses_system_temp ? null : value.directory); setMaximum(String(value.max_cache_bytes / 1024 ** 3)); setReserve(String(value.reserve_bytes / 1024 ** 3)); };
    const load = useCallback(async () => {
        const current = capture(); if (!current()) return;
        const revision = ++request.current;
        setLoading(true); setError(null); setSaved(false);
        try {
            const owner = await getCurrentAccountId(); if (!current() || revision !== request.current) return;
            const value = await readSplitStorage(owner); if (!current() || revision !== request.current) return;
            const latest = await getCurrentAccountId(); if (!current() || revision !== request.current) return;
            if (owner !== latest) throw new Error('ACCOUNT_CHANGED');
            setOwnerId(owner); apply(value);
        } catch (reason) { if (current() && revision === request.current) { setOwnerId(null); setConfig(null); setError(String(reason).includes('ACCOUNT_') ? 'split_storage.account_changed' : 'split_storage.load_failed'); } }
        finally { if (current() && revision === request.current) setLoading(false); }
    }, [capture]);
    useEffect(() => { void load(); }, [load]);
    const choose = async () => {
        const current = capture(); if (!current() || choosing || saving || !ownerId) return;
        setChoosing(true); setError(null);
        try {
            const selected = await open({ multiple: false, directory: true, title: t('split_storage.choose') });
            if (!current()) return;
            const latest = await getCurrentAccountId(); if (!current()) return;
            if (latest !== ownerId) throw new Error('ACCOUNT_CHANGED');
            if (typeof selected === 'string' && selected) { setDirectory(selected); setSaved(false); }
        } catch (reason) { if (current()) setError(String(reason).includes('ACCOUNT_') ? 'split_storage.account_changed' : 'split_storage.save_failed'); }
        finally { if (current()) setChoosing(false); }
    };
    const valid = Number.isInteger(Number(maximum)) && Number(maximum) >= 4 && Number(maximum) <= 128 && Number.isInteger(Number(reserve)) && Number(reserve) >= 1 && Number(reserve) <= 32;
    const save = async () => {
        const current = capture(); if (!current() || working.current || !ownerId || !config || !valid) return;
        working.current = true; setSaving(true); setError(null); setSaved(false);
        const owner = ownerId;
        try {
            if (await getCurrentAccountId() !== owner) throw new Error('ACCOUNT_CHANGED'); if (!current()) return;
            const value = await saveSplitStorage(owner, directory, Number(maximum), Number(reserve)); if (!current()) return;
            const latest = await getCurrentAccountId(); if (!current()) return;
            if (latest !== owner) throw new Error('ACCOUNT_CHANGED');
            apply(value); setSaved(true); window.dispatchEvent(new Event(SPLIT_STORAGE_CHANGED));
        } catch (reason) { if (current()) { const changed = String(reason).includes('ACCOUNT_'); if (changed) { setOwnerId(null); setConfig(null); } setError(changed ? 'split_storage.account_changed' : 'split_storage.save_failed'); } }
        finally { working.current = false; if (current()) setSaving(false); }
    };
    const busy = loading || saving || choosing || !active;
    return <section role="region" aria-labelledby={title} className="space-y-3 rounded-lg bg-telegram-hover/50 p-3">
        <div className="flex items-start gap-2"><HardDrive className="mt-0.5 h-4 w-4 shrink-0 text-telegram-subtext" aria-hidden="true" /><div className="min-w-0"><h4 id={title} className="text-sm font-medium text-telegram-text">{t('split_storage.title')}</h4><p className="mt-1 text-xs leading-relaxed text-telegram-subtext">{t('split_storage.description')}</p></div></div>
        <p className="text-xs text-telegram-subtext">{t('split_storage.device_only')}</p>
        <p className="break-all text-xs text-telegram-subtext">{t('split_storage.directory')}: <bdi dir="auto">{directory ?? t('split_storage.system')}</bdi>{directory === null && config && <bdi dir="auto" className="mt-1 block">{config.directory}</bdi>}</p>
        <div className="flex flex-wrap gap-2"><button type="button" onClick={() => void choose()} disabled={busy || !ownerId} className="flex items-center gap-1.5 rounded-md bg-telegram-bg/50 px-3 py-1.5 text-xs text-telegram-text disabled:opacity-50"><FolderOpen className="h-3.5 w-3.5" aria-hidden="true" />{t('split_storage.choose')}</button><button type="button" onClick={() => { setDirectory(null); setSaved(false); setError(null); }} disabled={busy || !ownerId} className="rounded-md bg-telegram-bg/50 px-3 py-1.5 text-xs text-telegram-text disabled:opacity-50">{t('split_storage.use_system')}</button></div>
        <p className="text-xs leading-relaxed text-telegram-subtext">{t('split_storage.folder_note')}</p>
        <div className="flex flex-wrap gap-3"><label className="text-xs text-telegram-text">{t('split_storage.maximum')}<input aria-label={t('split_storage.maximum')} type="number" min={4} max={128} step={1} value={maximum} disabled={busy || !config} onChange={event => { setMaximum(event.target.value); setSaved(false); }} className="ms-2 w-20 rounded-md border border-telegram-border bg-telegram-bg px-2 py-1" /></label><label className="text-xs text-telegram-text">{t('split_storage.reserve')}<input aria-label={t('split_storage.reserve')} type="number" min={1} max={32} step={1} value={reserve} disabled={busy || !config} onChange={event => { setReserve(event.target.value); setSaved(false); }} className="ms-2 w-20 rounded-md border border-telegram-border bg-telegram-bg px-2 py-1" /></label></div>
        <p className="text-xs leading-relaxed text-telegram-subtext">{t('split_storage.limits')}</p>
        {loading && <p role="status" className="text-xs text-telegram-subtext">{t('common.loading')}</p>}
        {saved && <p role="status" className="text-xs text-telegram-text">{t('split_storage.saved')}</p>}
        {error && <p role="alert" className="text-xs text-red-400">{t(error)}</p>}
        <div className="flex justify-end gap-2">{!config && !loading && <button type="button" onClick={() => void load()} disabled={busy} className="quiet-control px-3 py-1.5 text-xs">{t('common.retry')}</button>}<button type="button" onClick={() => void save()} disabled={busy || !ownerId || !config || !valid} className="rounded-lg bg-telegram-primary/10 px-3 py-1.5 text-xs font-medium text-telegram-primary disabled:cursor-not-allowed disabled:opacity-50">{t(saving ? 'common.loading' : 'split_storage.save')}</button></div>
    </section>;
}
