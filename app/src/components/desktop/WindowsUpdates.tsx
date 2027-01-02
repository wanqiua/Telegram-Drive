import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-shell';
import { ArrowUpCircle, ExternalLink, Loader2, X } from 'lucide-react';
import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { toast } from 'sonner';
import { forkReleases } from '../../config/distribution';

const preference = 'windows.checkForUpdates';
const interval = 6 * 60 * 60 * 1000;
type Phase = 'idle' | 'checking' | 'current' | 'available' | 'installing' | 'checkFailed' | 'installFailed' | 'busy';
interface UpdateControls {
  phase: Phase;
  message: string;
  automatic: boolean;
  toggle: () => void;
  check: () => void;
  install: () => void;
  dismiss: () => void;
}
const Updates = createContext<UpdateControls | null>(null);

function automaticChecks() {
  try { return localStorage.getItem(preference) !== 'off'; }
  catch { return true; }
}

export function WindowsUpdates({ children }: { children: ReactNode }) {
  const { t } = useTranslation();
  const [automatic, setAutomatic] = useState(automaticChecks);
  const [phase, setPhase] = useState<Phase>('idle');
  const [version, setVersion] = useState('');
  const [progress, setProgress] = useState(0);
  const [banner, setBanner] = useState(false);
  const dismissed = useRef('');
  const pending = useRef(false);

  function toggle() {
    try {
      localStorage.setItem(preference, automatic ? 'off' : 'on');
      setAutomatic(!automatic);
    } catch { toast.error(t('common.operation_failed')); }
  }
  function dismiss() {
    dismissed.current = version;
    setBanner(false);
  }
  async function check(manual = true) {
    if (pending.current) return;
    pending.current = true;
    if (manual) {
      setBanner(false);
      setPhase('checking');
    }
    try {
      const latest = await invoke<string | null>('cmd_check_windows_update');
      setVersion(latest ?? '');
      setPhase(latest ? 'available' : 'current');
      setBanner(!manual && !!latest && latest !== dismissed.current);
    } catch {
      if (manual) setPhase('checkFailed');
    } finally { pending.current = false; }
  }
  useEffect(() => {
    if (!automatic) return;
    const first = window.setTimeout(() => void check(false), 1200);
    const recurring = window.setInterval(() => void check(false), interval);
    return () => { window.clearTimeout(first); window.clearInterval(recurring); };
  }, [automatic]);

  async function install() {
    if (!version || pending.current) return;
    pending.current = true;
    setProgress(0);
    setPhase('installing');
    const stop = await listen<number>('windows-update-progress', event => setProgress(event.payload)).catch(() => undefined);
    try {
      await invoke('cmd_install_windows_update', { version });
    } catch (reason) {
      pending.current = false;
      setPhase(reason === 'transfers' ? 'busy' : 'installFailed');
    } finally { stop?.(); }
  }
  const messages: Record<Phase, string> = {
    idle: '', checking: t('settings.checking'), current: t('settings.latest_version_toast'),
    available: t('runtime.update_available', { version }),
    installing: progress < 100 ? t('runtime.update_downloading', { percent: progress }) : t('runtime.update_installing'),
    checkFailed: t('settings.update_check_failed_toast', { error: 'GitHub · ' + t('first_file_guide.recovery_network') }),
    installFailed: t('settings.update_failed_toast', { error: t('common.operation_failed') }),
    busy: t('settings.update_failed_toast', { error: t('settings.window_pause') }),
  };
  const message = messages[phase];
  return (
    <Updates.Provider value={{ phase, message, automatic, toggle, check, install, dismiss }}>
      {children}
      {banner && (
        <div role="status" className="fixed inset-x-4 bottom-5 z-[400] mx-auto flex max-w-xl items-center gap-3 rounded-xl border border-app-border bg-app-surface-raised p-3 text-sm text-app-text shadow-xl">
          <ArrowUpCircle aria-hidden="true" className="size-5 shrink-0 text-app-accent" />
          <span className="flex-1">{message}</span>
          <InstallButton />
          <button type="button" aria-label={t('common.close')} onClick={dismiss} className="quiet-control p-2"><X className="size-4" /></button>
        </div>
      )}
    </Updates.Provider>
  );
}

function InstallButton() {
  const { t } = useTranslation();
  const update = useContext(Updates);
  if (!update || !['available', 'installFailed', 'busy'].includes(update.phase)) return null;
  return <button type="button" className="shrink-0 rounded-control bg-app-accent px-3 py-2 text-xs font-medium text-app-accent-contrast" onClick={update.install}>{t('settings.update_restart')}</button>;
}

export function WindowsUpdateSettings() {
  const { t } = useTranslation();
  const update = useContext(Updates);
  if (!update) return null;
  const working = update.phase === 'checking' || update.phase === 'installing';
  return (
    <section className="flex flex-col items-center gap-3 text-sm" aria-label={t('settings.updates')}>
      <div className="flex flex-wrap items-center justify-center gap-3">
        <button type="button" className="quiet-control flex items-center gap-2 px-3 py-2 text-telegram-primary" disabled={working} onClick={() => update.check()}>
          {working && <Loader2 aria-hidden="true" className="size-4 animate-spin" />}{t('settings.check_for_updates')}
        </button>
        <button type="button" className="flex items-center gap-1 text-telegram-primary hover:underline" onClick={() => void open(forkReleases).catch(() => toast.error(t('common.operation_failed')))}>
          GitHub <ExternalLink aria-hidden="true" className="size-3.5" />
        </button>
      </div>
      <label className="flex cursor-pointer items-center gap-2 text-xs text-telegram-subtext">
        <input type="checkbox" checked={update.automatic} onChange={update.toggle} />
        {t('settings.auto')} · {t('settings.check_for_updates')}
      </label>
      {update.message && <p role="status" className="max-w-sm text-center text-xs text-telegram-subtext">{update.message}</p>}
      <InstallButton />
    </section>
  );
}
