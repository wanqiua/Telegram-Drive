import { useCallback, useEffect, useRef, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useTranslation } from 'react-i18next';
import { sanitizeDisplayName } from '../../../../utils/displayName';
import { shouldHandleMediaShortcut } from '../../../../services/mediaKeyboard';
import { hasNativeWindows } from '../../../../services/mediaWindow';
import type { UnifiedPlayerProps } from './types';
import type { useUnifiedRuntime } from './useUnifiedRuntime';
import type { useSegmentTimeline } from './useSegmentTimeline';

/** Window actions and idle controls use the document that owns the player. */
export function useUnifiedWindow(props: UnifiedPlayerProps, runtime: ReturnType<typeof useUnifiedRuntime>, segment: ReturnType<typeof useSegmentTimeline>) {
    const { file, onClose, onNext, onPrev } = props;
    const { video, shell, actions, timeline, lifecycle, phase, compatibility } = runtime;
    const { playback, pause, play, togglePlay, volume } = segment;
    const { t } = useTranslation();
    const [pinned, setPinned] = useState(false);
    const [maximized, setMaximized] = useState(false);
    const [fullscreen, setFullscreen] = useState(false);
    const [idle, setIdle] = useState(false);
    const [menuOpen, setMenuOpen] = useState(false);
    const [controlFocus, setControlFocus] = useState(false);
    const [windowError, setWindowError] = useState(false);
    const [nativeChrome, setNativeChrome] = useState(false);
    const [hud, setHud] = useState<string | null>(null);
    const hudTimer = useRef<number | undefined>(undefined);
    const lastVolumeRef = useRef(1);
    const native = hasNativeWindows() && getCurrentWindow().label === 'media-player';
    const saveRef = useRef(playback.save);
    saveRef.current = playback.save;
    if (volume > 0) lastVolumeRef.current = volume;
    const showHud = useCallback((message: string) => {
        const view = shell.current?.ownerDocument.defaultView ?? window;
        view.clearTimeout(hudTimer.current);
        setHud(message);
        hudTimer.current = view.setTimeout(() => setHud(null), 1100);
    }, [shell]);
    useEffect(() => () => {
        const view = shell.current?.ownerDocument.defaultView ?? window;
        view.clearTimeout(hudTimer.current);
    }, [shell]);
    const close = useCallback(() => {
        pause();
        if (!native) void saveRef.current().catch(() => {});
        onClose();
    }, [native, pause, onClose]);
    useEffect(() => { props.registerBeforeClose?.(() => { pause(); return saveRef.current(); }); }, [props.registerBeforeClose, pause]);
    useEffect(() => {
        const doc = shell.current?.ownerDocument;
        if (!doc) return;
        doc.title = sanitizeDisplayName(file.name) + ' — Telegram Drive';
        const key = (event: KeyboardEvent) => {
            if (!shouldHandleMediaShortcut(event)) return;
            if (menuOpen || compatibility) return;
            if (event.key === 'Escape') {
                if (doc.fullscreenElement) void doc.exitFullscreen().catch(() => {});
                else close();
            } else if (event.key === ' ') {
                event.preventDefault();
                const willPause = runtime.wantsPlay.current && runtime.phase !== 'paused' && runtime.phase !== 'error';
                togglePlay();
                showHud(t(willPause ? 'viewer.pause' : 'viewer.play'));
            }
            else if (event.key === 'ArrowRight') {
                event.preventDefault();
                if (event.shiftKey) onNext?.();
                else { actions.current.seek(timeline.current.time + 10); showHud('+10s'); }
            }
            else if (event.key === 'ArrowLeft') {
                event.preventDefault();
                if (event.shiftKey) onPrev?.();
                else { actions.current.seek(timeline.current.time - 10); showHud('-10s'); }
            }
            else if (event.key === 'ArrowUp') {
                event.preventDefault();
                const next = Math.min(1, Math.round((timeline.current.volume + 0.1) * 20) / 20);
                playback.setVolume(next);
                showHud(`${Math.round(next * 100)}%`);
            }
            else if (event.key === 'ArrowDown') {
                event.preventDefault();
                const next = Math.max(0, Math.round((timeline.current.volume - 0.1) * 20) / 20);
                playback.setVolume(next);
                showHud(`${Math.round(next * 100)}%`);
            }
            else if (event.key.toLowerCase() === 'm') {
                event.preventDefault();
                const muted = timeline.current.volume > 0;
                playback.setVolume(muted ? 0 : lastVolumeRef.current);
                showHud(t(muted ? 'viewer.mute' : 'viewer.unmute'));
            }
            else if (event.key.toLowerCase() === 'f') {
                if (doc.fullscreenElement) void doc.exitFullscreen().catch(() => {});
                else void shell.current?.requestFullscreen().catch(() => {});
            }
        };
        doc.addEventListener('keydown', key);
        return () => doc.removeEventListener('keydown', key);
    }, [file.name, close, onNext, onPrev, pause, play, togglePlay, menuOpen, compatibility, playback, runtime, showHud, t]);
    useEffect(() => {
        const host = shell.current;
        const doc = host?.ownerDocument;
        const view = doc?.defaultView;
        if (!host || !doc || !view) return;
        let timer: number | undefined;
        const canHide = phase === 'playing' && !compatibility && !menuOpen && !controlFocus;
        const reveal = () => {
            setIdle(false);
            view.clearTimeout(timer);
            if (canHide) timer = view.setTimeout(() => setIdle(true), 2500);
        };
        const focus = () => setControlFocus(Boolean(doc.activeElement?.closest('[data-player-chrome]')));
        const focusOut = () => queueMicrotask(focus);
        reveal();
        host.addEventListener('pointermove', reveal);
        host.addEventListener('pointerdown', reveal);
        host.addEventListener('focusin', focus);
        host.addEventListener('focusout', focusOut);
        doc.addEventListener('keydown', reveal);
        return () => {
            view.clearTimeout(timer);
            host.removeEventListener('pointermove', reveal);
            host.removeEventListener('pointerdown', reveal);
            host.removeEventListener('focusin', focus);
            host.removeEventListener('focusout', focusOut);
            doc.removeEventListener('keydown', reveal);
        };
    }, [phase, compatibility, menuOpen, controlFocus]);
    useEffect(() => {
        const doc = shell.current?.ownerDocument;
        if (!doc) return;
        const changed = () => setFullscreen(Boolean(doc.fullscreenElement));
        changed();
        doc.addEventListener('fullscreenchange', changed);
        return () => doc.removeEventListener('fullscreenchange', changed);
    }, []);
    useEffect(() => {
        if (!native) return;
        let live = true;
        const current = getCurrentWindow();
        const sync = () => {
            void current.isDecorated().then(value => { if (live) setNativeChrome(value === false); }).catch(() => { if (live) { setNativeChrome(false); setWindowError(true); } });
            void current.isMaximized().then(value => { if (live) setMaximized(value); }).catch(() => {});
            void current.isAlwaysOnTop().then(value => { if (live) setPinned(value); }).catch(() => {});
        };
        sync();
        const subscribed = current.onResized(sync);
        return () => { live = false; void subscribed.then(stop => stop()).catch(() => {}); };
    }, [native]);
    useEffect(() => {
        const generation = ++lifecycle.current;
        return () => {
            const media = video.current;
            queueMicrotask(() => { if (lifecycle.current === generation && media) { media.pause(); media.removeAttribute('src'); media.load(); } });
        };
    }, []);
    const togglePin = () => {
        if (!native) return;
        setWindowError(false);
        void getCurrentWindow().setAlwaysOnTop(!pinned).then(() => setPinned(!pinned)).catch(() => setWindowError(true));
    };
    const minimize = () => {
        if (!native) return;
        setWindowError(false);
        void getCurrentWindow().minimize().catch(() => setWindowError(true));
    };
    const toggleMaximize = () => {
        if (!native) return;
        setWindowError(false);
        const current = getCurrentWindow();
        void current.toggleMaximize().then(() => current.isMaximized()).then(setMaximized).catch(() => setWindowError(true));
    };
    const startDragging = () => { if (nativeChrome && !fullscreen) void getCurrentWindow().startDragging().catch(() => {}); };
    const toggleFullscreen = () => {
        const doc = shell.current?.ownerDocument;
        setWindowError(false);
        if (doc?.fullscreenElement) void doc.exitFullscreen().catch(() => setWindowError(true));
        else void shell.current?.requestFullscreen().catch(() => setWindowError(true));
    };
    const chromeVisible = !idle || phase !== 'playing' || compatibility || menuOpen || controlFocus;
    return { close, native, nativeChrome, pinned, maximized, fullscreen, windowError, chromeVisible, hud, showHud, setMenuOpen, togglePin, minimize, toggleMaximize, startDragging, toggleFullscreen };
}
