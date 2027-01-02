import { useCallback, useEffect, useId, useRef, useState } from 'react';
import type { CSSProperties, PointerEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { Play, Pause, Volume2, VolumeX, RotateCcw, RotateCw, ListVideo, MoreHorizontal, ChevronDown, Expand, Minimize } from 'lucide-react';
import { playbackTime } from '../../../../services/playbackHistory';
import { UnifiedPlayerMenus } from './UnifiedPlayerMenus';
import type { PlayerPanel } from './UnifiedPlayerMenus';
import type { UnifiedPlayerProps } from './types';
import type { useUnifiedRuntime } from './useUnifiedRuntime';
import type { useSegmentTimeline } from './useSegmentTimeline';
import type { useUnifiedWindow } from './useUnifiedWindow';

interface Props { props: UnifiedPlayerProps; runtime: ReturnType<typeof useUnifiedRuntime>; segment: ReturnType<typeof useSegmentTimeline>; playerWindow: ReturnType<typeof useUnifiedWindow> }
export function UnifiedPlayerControls({ props, runtime, segment, playerWindow }: Props) {
    const { phase, wantsPlay } = runtime;
    const { parts, position, volume, rate, playback, duration, durationKnown, seek, togglePlay, offsets, bufferedRanges } = segment;
    const { t } = useTranslation();
    const [panel, setPanel] = useState<PlayerPanel>(null);
    const [preview, setPreview] = useState<{ fraction: number; time: number } | null>(null);
    const [inputModality, setInputModality] = useState<'pointer' | 'keyboard'>('pointer');
    const trigger = useRef<HTMLButtonElement | null>(null);
    const lastVolume = useRef(1);
    const panelId = useId();
    const playing = wantsPlay.current && phase !== 'paused' && phase !== 'error';
    const total = durationKnown && Number.isFinite(duration) && duration > 0 ? duration : 0;
    const cursor = Math.max(0, Math.min(position, total || 0));
    const percent = total ? cursor / total * 100 : 0;
    const closePanel = useCallback((restoreFocus = true) => { setPanel(null); if (restoreFocus) queueMicrotask(() => trigger.current?.focus()); }, []);
    const togglePanel = (next: Exclude<PlayerPanel, null>, button: HTMLButtonElement) => { trigger.current = button; setPanel(current => current === next ? null : next); };
    useEffect(() => { playerWindow.setMenuOpen(panel !== null); return () => playerWindow.setMenuOpen(false); }, [panel, playerWindow.setMenuOpen]);
    useEffect(() => { if (volume > 0) lastVolume.current = volume; }, [volume]);
    useEffect(() => {
        const doc = runtime.shell.current?.ownerDocument;
        if (!doc) return;
        const pointer = () => setInputModality('pointer');
        const keyboard = () => setInputModality('keyboard');
        doc.addEventListener('pointerdown', pointer, true);
        doc.addEventListener('keydown', keyboard, true);
        return () => { doc.removeEventListener('pointerdown', pointer, true); doc.removeEventListener('keydown', keyboard, true); };
    }, [runtime.shell]);
    const showPreview = (event: PointerEvent<HTMLDivElement>) => {
        if (!total) return;
        const bounds = event.currentTarget.getBoundingClientRect();
        const fraction = Math.max(0, Math.min(1, (event.clientX - bounds.left) / bounds.width));
        setPreview({ fraction, time: fraction * total });
    };
    const previewPart = preview && parts.length > 1
        ? offsets.reduce((current, offset, index) => (Number.isFinite(offset) && preview.time >= offset ? index : current), 0)
        : -1;
    return (
        <section className="media-window-controls" aria-label={t('player.controls')} data-player-chrome data-input-modality={inputModality} inert={runtime.compatibility} aria-hidden={runtime.compatibility || undefined}>
            {playback.error && <p className="media-playback-note" role="status">{t(playback.error)}</p>}
            {!playback.error && playback.loading && <p className="media-playback-note" role="status">{t('playback.loading_position')}</p>}
            {!playback.error && !playback.loading && playback.sleepRemaining > 0 && <p className="media-playback-note" role="status">{t('playback.timer_remaining', { time: playbackTime(playback.sleepRemaining) })}</p>}
            <div className="media-seek-track" dir="ltr" onPointerMove={showPreview} onPointerDown={showPreview} onPointerLeave={() => setPreview(null)}>
                <div className="media-seek-line" aria-hidden="true">
                    {bufferedRanges.map((range, index) => <span key={index} className="media-buffer-track" style={{ left: (total ? range.start / total * 100 : 0) + '%', width: (total ? Math.max(0, Math.min(range.end, total) - range.start) / total * 100 : 0) + '%' }} />)}
                    <span className="media-played-track" style={{ width: percent + '%' }} />
                    {total > 0 && offsets.slice(1).map((offset, index) => Number.isFinite(offset) && offset > 0 && offset < total ? <span key={index} className="media-segment-mark" style={{ left: offset / total * 100 + '%' }} /> : null)}
                    <span className="media-playhead" style={{ left: percent + '%' }} />
                </div>
                <input aria-label={t('player.progress')} aria-valuetext={playbackTime(cursor * 1000) + ' / ' + playbackTime(total * 1000)} type="range" min={0} max={total || 1} step={0.1} value={cursor} disabled={!total}
                    onChange={event => { const time = Number(event.target.value); seek(time); setPreview({ fraction: total ? time / total : 0, time }); }}
                    onFocus={() => setPreview({ fraction: total ? cursor / total : 0, time: cursor })} onBlur={() => setPreview(null)} />
                {preview && total > 0 && <span className="media-time-tooltip" style={{ left: Math.max(4, Math.min(96, preview.fraction * 100)) + '%' }}>{previewPart >= 0 && <em>{t('player.chapter', { number: previewPart + 1 })}</em>}<span>{playbackTime(preview.time * 1000)}</span></span>}
            </div>
            <div className="media-player-toolbar">
                <button className="media-play-button" aria-label={t(playing ? 'viewer.pause' : 'viewer.play')} title={t('viewer.play_pause_shortcut')} onClick={() => { togglePlay(); playerWindow.showHud(t(playing ? 'viewer.pause' : 'viewer.play')); }}>{playing ? <Pause size={18} fill="currentColor" strokeWidth={1} aria-hidden="true" /> : <Play size={18} fill="currentColor" strokeWidth={1} className="media-play-icon-shift" aria-hidden="true" />}</button>
                <button className="media-icon-button media-skip-button" aria-label={t('playback.skip_back')} title={t('playback.skip_back')} onClick={() => { seek(position - 10); playerWindow.showHud('-10s'); }}><RotateCcw size={20} strokeWidth={1.6} aria-hidden="true" /><span aria-hidden="true">10</span></button>
                <button className="media-icon-button media-skip-button" aria-label={t('playback.skip_forward')} title={t('playback.skip_forward')} onClick={() => { seek(position + 10); playerWindow.showHud('+10s'); }}><RotateCw size={20} strokeWidth={1.6} aria-hidden="true" /><span aria-hidden="true">10</span></button>
                <span className="media-player-time" dir="ltr"><span className="media-time-current">{playbackTime(position * 1000)}</span><span className="media-time-slash">/</span><span className="media-time-total">{total ? playbackTime(total * 1000) : '—'}</span></span>
                <span className="media-toolbar-spacer" />
                <div className="media-player-volume"><button className="media-icon-button" aria-label={t(volume === 0 ? 'viewer.unmute' : 'viewer.mute')} title={t(volume === 0 ? 'viewer.unmute' : 'viewer.mute')} onClick={() => { const next = volume === 0 ? lastVolume.current : 0; playback.setVolume(next); playerWindow.showHud(t(next === 0 ? 'viewer.mute' : 'viewer.unmute')); }}>{volume === 0 ? <VolumeX size={20} strokeWidth={1.6} aria-hidden="true" /> : <Volume2 size={20} strokeWidth={1.6} aria-hidden="true" />}</button>
                    <input aria-label={t('playback.volume_label')} dir="ltr" className="media-volume-slider" style={{ '--media-volume': volume * 100 + '%' } as CSSProperties} type="range" min={0} max={1} step={0.05} value={volume} onChange={event => playback.setVolume(Number(event.target.value))} />
                </div>
                <span className="media-speed-select"><select aria-label={t('playback.speed_label')} value={rate} onChange={event => { const next = Number(event.target.value); playback.setSpeed(next); playerWindow.showHud(`${next}×`); }}>{[0.5, 0.75, 1, 1.25, 1.5, 1.75, 2].map(value => <option key={value} value={value}>{value}×</option>)}</select><ChevronDown size={12} aria-hidden="true" /></span>
                <span className="media-toolbar-divider" aria-hidden="true" />
                {parts.length > 1 && <button className="media-chapters-button" aria-label={t('player.chapters')} title={t('player.chapters')} aria-haspopup="menu" aria-controls={panel === 'chapters' ? panelId : undefined} aria-expanded={panel === 'chapters'} onClick={event => togglePanel('chapters', event.currentTarget)}><ListVideo size={18} strokeWidth={1.6} aria-hidden="true" /><span>{t('player.chapters')}</span></button>}
                <button className="media-icon-button" aria-label={t('player.more')} title={t('player.more')} aria-haspopup="menu" aria-expanded={panel === 'more'} aria-controls={panel === 'more' ? panelId : undefined} onClick={event => togglePanel('more', event.currentTarget)}><MoreHorizontal size={20} aria-hidden="true" /></button>
                <button className="media-icon-button" aria-label={t(playerWindow.fullscreen ? 'viewer.exit_fullscreen_shortcut' : 'viewer.enter_fullscreen')} title={t(playerWindow.fullscreen ? 'viewer.exit_fullscreen_shortcut' : 'viewer.fullscreen_shortcut')} onClick={playerWindow.toggleFullscreen}>{playerWindow.fullscreen ? <Minimize size={18} strokeWidth={1.6} aria-hidden="true" /> : <Expand size={18} strokeWidth={1.6} aria-hidden="true" />}</button>
            </div>
            <UnifiedPlayerMenus props={props} runtime={runtime} segment={segment} panel={panel} id={panelId} trigger={trigger} onPanelChange={setPanel} onClose={closePanel} />
        </section>
    );
}
