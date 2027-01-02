import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { useSettings } from '../../../context/SettingsContext';
import { applyProxySettings, clearProxyPassword } from '../../../services/networkSettings';
import { useModalFocus } from '../../../hooks/useModalFocus';

export function ConnectionSettings({ onClose, onApplied }: { onClose: () => void; onApplied: () => void }) {
  const { t } = useTranslation();
  const { settings, updateSettings } = useSettings();
  const [draft, setDraft] = useState({ ...settings, proxyPassword: '' });
  const [mode, setMode] = useState(!settings.proxyEnabled ? 'direct' : settings.proxyType === 'system' ? 'system' : 'manual');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const dialog = useRef<HTMLDivElement>(null);
  useModalFocus(dialog, onClose, true, saving);
  const save = async (event: React.FormEvent) => {
    event.preventDefault();
    setSaving(true); setError('');
    const next = { ...draft, proxyEnabled: mode !== 'direct', proxyType: mode === 'manual' ? (draft.proxyType === 'system' ? 'socks5' : draft.proxyType) : 'system' } as typeof settings;
    try {
      if (mode === 'manual' && !next.proxyPassword && (settings.proxyHost !== next.proxyHost || settings.proxyType !== next.proxyType || settings.proxyUsername !== next.proxyUsername || settings.proxyPort !== next.proxyPort)) await clearProxyPassword();
      await applyProxySettings(next);
      await invoke('cmd_reset_proxy_connection');
      updateSettings({ proxyEnabled: next.proxyEnabled, proxyType: next.proxyType, proxyHost: next.proxyHost, proxyPort: next.proxyPort, proxyUsername: next.proxyUsername, proxyPassword: '' });
      onApplied(); onClose();
    } catch { setError(t('connection.failed')); } finally { setSaving(false); }
  };
  const input = 'quiet-control w-full border border-app-border bg-app-surface-sunken px-3 py-2 text-sm text-app-text';
  return <div className="fixed inset-0 z-[200] flex items-center justify-center bg-app-overlay p-4" onClick={() => !saving && onClose()}>
    <div ref={dialog} role="dialog" aria-modal="true" aria-labelledby="connection-title" tabIndex={-1} className="quiet-raised w-full max-w-md max-h-[90dvh] overflow-y-auto p-5" onClick={e => e.stopPropagation()}>
      <div className="mb-4 flex items-center justify-between"><h2 id="connection-title" className="text-app-title font-semibold">{t('connection.title')}</h2><button type="button" onClick={onClose} disabled={saving} aria-label={t('common.close')} className="quiet-control px-3 py-1">×</button></div>
      <form onSubmit={save} className="space-y-3">
        <label className="block text-sm">{t('connection.mode')}<select aria-label={t('connection.mode')} value={mode} onChange={e => setMode(e.target.value)} className={input} disabled={saving}><option value="system">{t('connection.system')}</option><option value="manual">{t('connection.manual')}</option><option value="direct">{t('connection.direct')}</option></select></label>
        {mode === 'system' && <p className="text-xs text-app-text-secondary">{t('connection.system_note')}</p>}
        {mode === 'manual' && <>
          <label className="block text-sm">{t('common.proxy_type')}<select aria-label={t('common.proxy_type')} value={draft.proxyType === 'system' ? 'socks5' : draft.proxyType} onChange={e => setDraft(v => ({ ...v, proxyType: e.target.value as typeof v.proxyType }))} className={input}><option value="socks5">SOCKS5</option><option value="http">HTTP</option><option value="https">HTTPS</option></select></label>
          <label className="block text-sm">{t('common.host')}<input required aria-label={t('common.host')} value={draft.proxyHost} onChange={e => setDraft(v => ({ ...v, proxyHost: e.target.value }))} placeholder="127.0.0.1" className={input}/></label>
          <label className="block text-sm">{t('common.port')}<input required type="number" min="1" max="65535" aria-label={t('common.port')} value={draft.proxyPort} onChange={e => setDraft(v => ({ ...v, proxyPort: Number(e.target.value) }))} className={input}/></label>
          <label className="block text-sm">{t('common.username')}<input autoComplete="off" aria-label={t('common.username')} value={draft.proxyUsername} onChange={e => setDraft(v => ({ ...v, proxyUsername: e.target.value }))} className={input}/></label>
          <label className="block text-sm">{t('common.password')}<input type="password" autoComplete="new-password" aria-label={t('common.password')} value={draft.proxyPassword} onChange={e => setDraft(v => ({ ...v, proxyPassword: e.target.value }))} className={input}/></label>
        </>}
        {error && <p role="alert" className="text-sm text-app-danger">{error}</p>}
        <button type="submit" disabled={saving} className="quiet-control w-full bg-app-accent px-3 py-2 text-sm text-app-accent-contrast">{saving ? t('common.loading') : t('connection.save')}</button>
      </form>
    </div>
  </div>;
}
