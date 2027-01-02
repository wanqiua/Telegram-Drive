import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { HardDrive, RefreshCw, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useConfirm } from '../../../../../context/ConfirmContext';
import { useActionScope } from '../../../../../hooks/useActionScope';
import { getCurrentAccountId } from '../../../../../services/currentAccount';
import { SPLIT_STORAGE_CHANGED } from '../../../../../services/mediaSplitStorage';
import { clearSplitTemporaryFiles, readSplitTemporaryStatus } from '../../../../../services/mediaSplitTemporary';
import type { SplitTemporaryClearResult, SplitTemporaryStatus } from '../../../../../services/mediaSplitTemporary';
import { formatBytes } from '../../../../../utils';
import { useSettingsSession } from './SettingsSession';

const protectedReasons = new Set(['TASK_IN_USE', 'RESUME_DATA', 'UNKNOWN_OWNER', 'SOURCE_MISSING', 'IN_USE']);

export function SplitTemporaryFilesSection() {
    const { t } = useTranslation();
    const { confirm } = useConfirm();
    const { active } = useSettingsSession();
    const capture = useActionScope(active ? 'split-temporary' : null);
    const title = useId();
    const request = useRef(0);
    const working = useRef(false);
    const [ownerId, setOwnerId] = useState<string | null>(null);
    const [status, setStatus] = useState<SplitTemporaryStatus | null>(null);
    const [result, setResult] = useState<SplitTemporaryClearResult | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [loading, setLoading] = useState(false);
    const [clearing, setClearing] = useState(false);

    const fetchStatus = useCallback(async (keepResult = false) => {
        const current = capture();
        if (!current()) return;
        const revision = ++request.current;
        setLoading(true); setError(null);
        if (!keepResult) setResult(null);
        try {
            const owner = await getCurrentAccountId();
            if (!current() || revision !== request.current) return;
            const measured = await readSplitTemporaryStatus(owner);
            if (!current() || revision !== request.current) return;
            const latestOwner = await getCurrentAccountId();
            if (!current() || revision !== request.current) return;
            if (latestOwner !== owner) throw new Error('ACCOUNT_CHANGED');
            setOwnerId(owner); setStatus(measured);
        } catch (reason) {
            if (current() && revision === request.current) {
                setOwnerId(null); setStatus(null);
                setError(String(reason).includes('ACCOUNT_') ? 'split_temporary.account_changed' : 'split_temporary.load_failed');
            }
        } finally { if (current() && revision === request.current) setLoading(false); }
    }, [capture]);
    useEffect(() => { void fetchStatus(); }, [fetchStatus]);
    useEffect(() => { const refresh = () => { void fetchStatus(); }; window.addEventListener(SPLIT_STORAGE_CHANGED, refresh); return () => window.removeEventListener(SPLIT_STORAGE_CHANGED, refresh); }, [fetchStatus]);

    const clear = async () => {
        const current = capture();
        if (!current() || working.current || !ownerId || !status || !status.reclaimable_entries) return;
        working.current = true; setClearing(true); setError(null);
        const expectedOwner = ownerId;
        try {
            const approved = await confirm({ title: t('split_temporary.confirm_title'), message: t('split_temporary.confirm'), confirmText: t('split_temporary.clean'), variant: 'danger' });
            if (!approved || !current()) return;
            if (await getCurrentAccountId() !== expectedOwner) throw new Error('ACCOUNT_CHANGED');
            if (!current()) return;
            setResult(null);
            const removed = await clearSplitTemporaryFiles(expectedOwner);
            if (!current()) return;
            const latestOwner = await getCurrentAccountId();
            if (!current()) return;
            if (latestOwner !== expectedOwner) throw new Error('ACCOUNT_CHANGED');
            setResult(removed);
            await fetchStatus(true);
        } catch (reason) {
            if (current()) {
                const changed = String(reason).includes('ACCOUNT_');
                if (changed) { setOwnerId(null); setStatus(null); setResult(null); }
                setError(changed ? 'split_temporary.account_changed' : 'split_temporary.clear_failed');
            }
        } finally { working.current = false; if (current()) setClearing(false); }
    };
    const incomplete = (result?.failed_entries ?? 0) > 0;
    const inspectionFailed = status?.errors.some(item => !protectedReasons.has(item.code.split(':', 1)[0].trim()));
    return <section role="region" aria-labelledby={title} className="space-y-3 rounded-lg bg-telegram-hover/50 p-3">
        <div className="flex items-start gap-2"><HardDrive className="mt-0.5 h-4 w-4 shrink-0 text-telegram-subtext" aria-hidden="true" /><div className="min-w-0"><h4 id={title} className="text-sm font-medium text-telegram-text">{t('split_temporary.title')}</h4><p className="mt-1 text-xs leading-relaxed text-telegram-subtext">{t('split_temporary.description')}</p></div></div>
        <p className="text-xs leading-relaxed text-telegram-subtext">{t('split_temporary.protected')}</p>
        {status && <>
            <p className="break-all text-xs text-telegram-subtext">{t('split_temporary.directory')}: <bdi dir="auto">{status.directory}</bdi></p>
            <div className="flex flex-wrap gap-x-4 gap-y-1 text-xs tabular-nums"><span>{t('split_temporary.total', { size: formatBytes(status.total_bytes) })}</span><span className="text-telegram-primary">{t('split_temporary.reclaimable', { size: formatBytes(status.reclaimable_bytes) })}</span><span>{t('split_temporary.retained', { size: formatBytes(status.retained_bytes) })}</span><span>{t('split_temporary.folders', { number: status.entry_count })}</span></div>
            {status.entry_count === 0 && !status.errors.length && <p className="text-xs text-telegram-subtext">{t('split_temporary.empty')}</p>}
            {inspectionFailed && <p role="alert" className="text-xs text-amber-300">{t('split_temporary.inspection_warning')}</p>}
        </>}
        {loading && <p role="status" className="text-xs text-telegram-subtext">{t('common.loading')}</p>}
        {error && <p role="alert" className="text-xs text-red-400">{t(error)}</p>}
        {result && <div role={incomplete ? 'alert' : 'status'} aria-label={t('split_temporary.result_label')} className="space-y-1 rounded-md bg-telegram-bg/50 p-2 text-xs">
            <p className={incomplete ? 'font-medium text-amber-300' : 'font-medium text-telegram-text'}>{t(incomplete ? 'split_temporary.incomplete' : 'split_temporary.complete')}</p>
            <p>{t('split_temporary.freed', { size: formatBytes(result.freed_bytes) })}</p>
            <p>{t('split_temporary.removed', { number: result.removed_entries })} · {t('split_temporary.skipped', { number: result.skipped_entries })} · {t('split_temporary.failed', { number: result.failed_entries })}</p>
            <p>{t('split_temporary.remaining', { size: formatBytes(result.remaining_bytes) })}</p>
            {incomplete && <p className="text-amber-300">{t('split_temporary.delete_warning')}</p>}
        </div>}
        <div className="flex flex-wrap items-center justify-end gap-2">
            <button type="button" aria-label={t('split_temporary.refresh')} title={t('split_temporary.refresh')} onClick={() => void fetchStatus()} disabled={!active || loading || clearing} className="rounded-md p-1.5 text-telegram-subtext transition hover:bg-telegram-hover hover:text-telegram-text disabled:opacity-50"><RefreshCw className="h-4 w-4" aria-hidden="true" /></button>
            <button type="button" onClick={() => void clear()} disabled={!active || loading || clearing || !ownerId || !status?.reclaimable_entries} className="flex items-center gap-1.5 rounded-lg bg-red-500/10 px-3 py-1.5 text-xs font-medium text-red-400 transition hover:bg-red-500/20 disabled:cursor-not-allowed disabled:opacity-50"><Trash2 className="h-3.5 w-3.5" aria-hidden="true" />{t(clearing ? 'settings.clearing' : 'split_temporary.clean')}</button>
        </div>
    </section>;
}
