import { useEffect, useRef, useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { useTranslation } from 'react-i18next';
import type { TelegramFile } from '../types';
import {
    detectedLocalPlayers, localPlayerErrorKey, localPlayerExecutable, openLocalPlayer, selectLocalPlayer,
    type LocalPlayerMode, type LocalPlayerOptions, type LocalPlayerOutcome, type LocalPlayerProgress, type LocalPlayerStreamMode,
} from '../services/localPlayer';

export interface LocalPlayerHandoffOptions {
    file: TelegramFile;
    ownerId?: string;
    folderId: number | null;
    localPath?: string;
    getPosition?: () => number;
    getTimeline?: () => Pick<LocalPlayerOptions, 'positionSecs' | 'durations' | 'currentPart' | 'partPositionSecs'>;
    onOpened?: (outcome: LocalPlayerOutcome, mode: LocalPlayerMode) => void;
}

export function useLocalPlayerHandoff({ file, ownerId, folderId, localPath, getPosition, getTimeline, onOpened }: LocalPlayerHandoffOptions) {
    const { t } = useTranslation();
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState('');
    const [progress, setProgress] = useState<LocalPlayerProgress | null>(null);
    const [handedOff, setHandedOff] = useState<LocalPlayerOutcome | null>(null);
    const [chosen, setChosen] = useState(false);
    const [defaultPosition, setDefaultPosition] = useState<number | null>(null);
    // A failed full-movie request offers the remaining playlist and download.
    const [failedFull, setFailedFull] = useState(false);
    const [activeFull, setActiveFull] = useState(false);
    const request = useRef<AbortController | null>(null);
    const generation = useRef(0);

    useEffect(() => {
        let live = true;
        void localPlayerExecutable().then(value => { if (live) setChosen(Boolean(value)); }).catch(() => undefined);
        // Results from a previous file or account must never reach the new view.
        setHandedOff(null);
        setError('');
        setFailedFull(false);
        setActiveFull(false);
        setDefaultPosition(null);
        setBusy(false);
        setProgress(null);
        return () => { live = false; generation.current++; request.current?.abort(); request.current = null; };
    }, [ownerId, file.id, folderId, localPath]);

    const choose = async () => {
        try {
            const path = await open({ multiple: false, directory: false, title: t('viewer.choose_local_player'),
                ...(navigator.userAgent.includes('Windows') ? { filters: [{ name: t('viewer.choose_local_player'), extensions: ['exe'] }] } : {}) });
            if (typeof path !== 'string') return false;
            await selectLocalPlayer(path); setChosen(true); setError('');
            return true;
        } catch (failure) {
            setError(localPlayerErrorKey(failure));
            return false;
        }
    };

    const run = async (mode: LocalPlayerMode, streamMode: LocalPlayerStreamMode = 'auto') => {
        if (!ownerId || request.current) return;
        // Capture the full logical timeline when the action is requested.
        const timing = getTimeline?.();
        const position = Math.max(0, timing?.positionSecs ?? getPosition?.() ?? 0);
        const controller = new AbortController();
        request.current = controller;
        const version = generation.current;
        const current = () => version === generation.current && request.current === controller;
        const fullMovie = mode === 'online' && streamMode === 'full';
        setBusy(true); setError(''); setHandedOff(null); setFailedFull(false); setActiveFull(fullMovie);
        setDefaultPosition(mode === 'download' ? position : null);
        setProgress({ ownerId, requestId: '', stage: 'validate' });
        try {
            if (mode !== 'download' && !await localPlayerExecutable()) {
                const detected = await detectedLocalPlayers();
                if (!current() || controller.signal.aborted) return;
                if (detected.length === 1) { await selectLocalPlayer(detected[0]); setChosen(true); }
                else if (!await choose()) return;
            }
            if (!current() || controller.signal.aborted) return;
            const outcome = await openLocalPlayer(file, ownerId, folderId, localPath, {
                ...timing, mode, positionSecs: position, signal: controller.signal, streamMode,
                onProgress: value => { if (current()) setProgress(value); },
            });
            if (!current() || controller.signal.aborted) return;
            setHandedOff(outcome);
            onOpened?.(outcome, mode);
        } catch (failure) {
            if (current()) {
                setDefaultPosition(null);
                const key = localPlayerErrorKey(failure);
                setError(key);
                setFailedFull(fullMovie && key !== 'viewer.local_player_cancelled' && key !== 'playback.account_changed');
            }
        } finally {
            if (current()) { request.current = null; setBusy(false); setProgress(null); setActiveFull(false); }
        }
    };

    return {
        busy, error, progress, handedOff, chosen, defaultPosition, failedFull, activeFull,
        choose, run, cancel: () => request.current?.abort(),
    };
}
