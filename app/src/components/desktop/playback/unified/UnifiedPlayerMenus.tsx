import { useEffect, useRef } from 'react';
import type { KeyboardEvent, RefObject } from 'react';
import { useTranslation } from 'react-i18next';
import { Bookmark, Check, ExternalLink, RotateCcw, SkipBack, SkipForward, X } from 'lucide-react';
import { playbackTime } from '../../../../services/playbackHistory';
import { LocalPlayerButton } from '../LocalPlayerButton';
import { PlaybackControls } from '../PlaybackControls';
import type { UnifiedPlayerProps } from './types';
import type { useUnifiedRuntime } from './useUnifiedRuntime';
import type { useSegmentTimeline } from './useSegmentTimeline';

export type PlayerPanel = 'more' | 'chapters' | 'details' | null;
interface Props {
    props: UnifiedPlayerProps;
    runtime: ReturnType<typeof useUnifiedRuntime>;
    segment: ReturnType<typeof useSegmentTimeline>;
    panel: PlayerPanel;
    id: string;
    trigger: RefObject<HTMLButtonElement | null>;
    onPanelChange: (panel: PlayerPanel) => void;
    onClose: (restoreFocus?: boolean) => void;
}

export function UnifiedPlayerMenus({ props, runtime, segment, panel, id, trigger, onPanelChange, onClose }: Props) {
    const host = useRef<HTMLDivElement>(null);
    const { t } = useTranslation();
    const { file, ownerId, localPath, onPrev, onNext } = props;
    const { parts, part, offsets, folder, selectPart, playback, pause } = segment;
    useEffect(() => {
        const element = host.current;
        const doc = element?.ownerDocument;
        if (!panel || !element || !doc) return;
        const target = element.querySelector<HTMLElement>('[aria-checked="true"], button:not([disabled]), input:not([disabled])');
        target?.focus();
        const outside = (event: Event) => {
            if (!element.contains(event.target as Node) && !trigger.current?.contains(event.target as Node)) onClose(false);
        };
        doc.addEventListener('pointerdown', outside);
        doc.addEventListener('focusin', outside);
        return () => { doc.removeEventListener('pointerdown', outside); doc.removeEventListener('focusin', outside); };
    }, [panel, onClose, trigger]);
    if (!panel) return null;
    const keyDown = (event: KeyboardEvent<HTMLDivElement>) => {
        if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); onClose(); return; }
        if (panel === 'details') return;
        if (!['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
        event.preventDefault(); event.stopPropagation();
        if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') return;
        const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('button:not([disabled])'));
        const index = items.indexOf(event.currentTarget.ownerDocument.activeElement as HTMLButtonElement);
        if (!items.length) return;
        const next = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1 : (index + (event.key === 'ArrowUp' ? -1 : 1) + items.length) % items.length;
        items[next]?.focus();
    };
    if (panel === 'details') return <div ref={host} id={id} className="media-details-panel" role="dialog" aria-label={t('playback.details')} onKeyDown={keyDown}>
        <header className="media-details-heading"><h2>{t('playback.details')}</h2><button className="media-icon-button" aria-label={t('player.close_details')} title={t('player.close_details')} onClick={() => onClose()}><X size={18} aria-hidden="true" /></button></header>
        <PlaybackControls playback={playback} detailsOnly panelOnly />
    </div>;
    return <div ref={host} id={id} className={'media-popup-menu' + (panel === 'chapters' ? ' media-chapters-menu' : '')} role="menu" aria-label={t(panel === 'chapters' ? 'player.chapters' : 'player.more')} onKeyDown={keyDown}>
        {panel === 'chapters' ? <><p className="media-menu-heading">{t('player.chapters')}</p>{parts.map((piece, index) => <button key={piece.message_id} className="media-menu-item media-chapter-item" role="menuitemradio" aria-label={t('player.chapter', { number: index + 1 }) + ' · ' + (Number.isFinite(offsets[index]) ? playbackTime(offsets[index] * 1000) : '—')} aria-checked={index === part} disabled={!Number.isFinite(offsets[index])} onClick={() => { selectPart(index); onClose(); }}>
            <span className="media-chapter-number" aria-hidden="true">{String(index + 1).padStart(2, '0')}</span><span>{t('player.chapter', { number: index + 1 })}</span><time dir="ltr">{Number.isFinite(offsets[index]) ? playbackTime(offsets[index] * 1000) : '—'}</time>{index === part && <Check size={15} aria-hidden="true" />}
        </button>)}</> : <>
            <LocalPlayerButton file={file} ownerId={ownerId} folderId={folder} localPath={localPath} getPosition={() => runtime.timeline.current.time} getTimeline={() => ({
                positionSecs: runtime.timeline.current.time, durations: segment.durations, currentPart: part,
                partPositionSecs: Math.max(0, runtime.timeline.current.time - (offsets[part] || 0)),
            })} menuItems onOpened={(outcome, mode) => { if (mode !== 'online') pause(); runtime.setHandoffNotice(outcome); onClose(); }} />
            {!localPath && parts.length === 1 && !file.is_multipart && <button className="media-menu-item" role="menuitem" onClick={() => { pause(); runtime.setCompatibility(value => !value); onClose(); }}><ExternalLink size={17} aria-hidden="true" /><span>{t('viewer.compatibility_playback')}</span></button>}
            <div className="media-menu-rule" role="separator" />
            <button className="media-menu-item" role="menuitem" disabled={!playback.historyAvailable} onClick={() => { void playback.restart(); onClose(); }}><RotateCcw size={17} aria-hidden="true" /><span>{t('playback.restart')}</span></button>
            <button className="media-menu-item" role="menuitem" onClick={() => onPanelChange('details')}><Bookmark size={17} aria-hidden="true" /><span>{t('playback.details')}</span></button>
            <button className="media-menu-item" role="menuitem" disabled={!playback.historyAvailable || playback.completed} onClick={() => { void playback.finish(); onClose(); }}><Check size={17} aria-hidden="true" /><span>{t(playback.completed ? 'playback.finished' : 'playback.mark_finished')}</span></button>
            {(onPrev || onNext) && <><div className="media-menu-rule" role="separator" />{onPrev && <button className="media-menu-item" role="menuitem" onClick={() => { onClose(false); onPrev(); }}><SkipBack size={17} aria-hidden="true" /><span>{t('viewer.previous_file')}</span></button>}{onNext && <button className="media-menu-item" role="menuitem" onClick={() => { onClose(false); onNext(); }}><SkipForward size={17} aria-hidden="true" /><span>{t('viewer.next_file')}</span></button>}</>}
        </>}
    </div>;
}
