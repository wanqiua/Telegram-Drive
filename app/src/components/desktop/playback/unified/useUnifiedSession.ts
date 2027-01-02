import { useCallback, useEffect, useRef, useState } from 'react';
import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'react-i18next';
import type { UnifiedPlayerProps } from './types';
import type { useUnifiedRuntime } from './useUnifiedRuntime';
import type { useSegmentTimeline } from './useSegmentTimeline';
import { useSplitHlsSession } from './useSplitHlsSession';

interface StreamInfo { base_url: string; token: string; operation_token?: string | null }

/** Session access, per-part bounded recovery and native unified HLS ownership. */
export function useUnifiedSession(props: UnifiedPlayerProps, runtime: ReturnType<typeof useUnifiedRuntime>, segment: ReturnType<typeof useSegmentTimeline>) {
    const { localPath } = props;
    const { parts, folder, part } = segment;
    const { video, pending, wantsPlay, lastActivity, lastTime, progress, retries, setPhase, setFailure } = runtime;
    const { t } = useTranslation();
    const [attempt, setAttempt] = useState(0);
    const [attempts, setAttempts] = useState<Record<number, number>>({});
    const [streamAttempt, setStreamAttempt] = useState(0);
    const [stream, setStream] = useState<StreamInfo | null>(null);
    const latest = useRef({ segment, runtime }); latest.current = { segment, runtime };
    const retry = useCallback(() => {
        if (latest.current.runtime.accountBlocked.current) return;
        const media = video.current;
        // The global pending position is already retained if a retry has no metadata.
        if (media && media.readyState > 0) pending.current = media.currentTime;
        setFailure(''); setPhase('connecting'); lastActivity.current = Date.now(); setAttempt(value => value + 1);
        const index = latest.current.segment.part;
        setAttempts(previous => ({ ...previous, [index]: (previous[index] ?? 0) + 1 }));
    }, [video, pending, setFailure, setPhase, lastActivity]);
    const hlsSession = useSplitHlsSession(props, runtime, segment);
    const hlsRef = useRef(hlsSession); hlsRef.current = hlsSession;
    useEffect(() => {
        let cancelled = false;
        if (runtime.accountBlocked.current) return;
        if (localPath) { setPhase(wantsPlay.current ? 'loading' : 'paused'); return; }
        if (!stream) setPhase(wantsPlay.current ? 'connecting' : 'paused');
        const timeout = window.setTimeout(() => { if (!cancelled && !stream) { setFailure(t('viewer.stream_timeout')); setPhase('error'); } }, 15_000);
        void invoke<StreamInfo>('cmd_get_stream_info').then(info => {
            if (cancelled || latest.current.runtime.accountBlocked.current) return;
            if (!info.base_url || !info.token) throw new Error('Unavailable stream');
            setStream(info);
            if (latest.current.runtime.streamModeRef.current === 'direct') setPhase(wantsPlay.current ? 'loading' : 'paused');
            lastActivity.current = Date.now();
        }).catch(() => { if (!cancelled && !stream) { setFailure(t('viewer.stream_failed')); setPhase('error'); } }).finally(() => window.clearTimeout(timeout));
        return () => { cancelled = true; window.clearTimeout(timeout); };
    }, [attempt, streamAttempt, localPath]);
    const urls = parts.map(item => localPath ? convertFileSrc(localPath) : stream ? stream.base_url + '/stream/' + (folder ?? 'home') + '/' + item.message_id + '?token=' + encodeURIComponent(stream.token) + (stream.operation_token ? '&credential=' + encodeURIComponent(stream.operation_token) : '') : '');
    useEffect(() => {
        const recover = (code: number) => {
            const state = latest.current;
            if (code !== 2 || state.segment.playback.error === 'playback.account_changed') return false;
            if (state.runtime.streamModeRef.current === 'hls') { hlsRef.current.fallback(); return true; }
            if (retries.current >= 2) return false;
            retries.current++; retry(); return true;
        };
        runtime.recoverMedia.current = recover;
        return () => { if (runtime.recoverMedia.current === recover) runtime.recoverMedia.current = null; };
    }, [retry, retries, runtime.recoverMedia]);
    useEffect(() => {
        const timer = window.setInterval(() => {
            const { segment: current, runtime: state } = latest.current;
            if (state.accountBlocked.current) return;
            const media = video.current, now = Date.now();
            if (media) {
                const sample = progress.current;
                const elapsed = Math.max(0, (now - sample.observedAt) / 1000), advanced = media.currentTime - lastTime.current;
                if (sample.media === media && !media.paused && !media.seeking && wantsPlay.current && media.readyState >= 2 && advanced > 0.01 && advanced <= elapsed * media.playbackRate + 0.5) {
                    sample.advancingSeconds += advanced; lastActivity.current = now;
                    if (sample.advancingSeconds >= 2) {
                        retries.current = 0;
                        if (state.streamModeRef.current === 'hls') hlsRef.current.confirmProgress();
                    }
                    setPhase(previous => previous === 'buffering' || previous === 'loading' ? 'playing' : previous);
                } else sample.advancingSeconds = 0;
                sample.media = media; sample.observedAt = now; lastTime.current = media.currentTime;
                if (current.verifyTail()) return;
            }
            if (state.phase === 'error' || state.phase === 'paused' || state.compatibility || !wantsPlay.current || now - lastActivity.current < 15_000) return;
            if (state.streamModeRef.current === 'hls') { hlsRef.current.fallback(); return; }
            if (retries.current < 2) { retries.current++; retry(); }
            else { setPhase('error'); setFailure(t('viewer.stream_timeout')); media?.pause(); }
        }, 1000);
        return () => window.clearInterval(timer);
    }, [retry, t, video, pending, wantsPlay, lastActivity, lastTime, progress, retries, setPhase, setFailure]);
    const retryManually = () => {
        if (runtime.accountBlocked.current) { setFailure(t('playback.account_changed')); setPhase('error'); return; }
        retries.current = 0; wantsPlay.current = true;
        setFailure(''); setPhase('loading'); lastActivity.current = Date.now();
        if (runtime.streamModeRef.current === 'hls') segment.leaveHls();
        hlsSession.retry();
        if (!stream && !localPath) setStreamAttempt(value => value + 1);
        else retry();
    };
    return { attempt, attempts, urls, currentUrl: urls[part], retryManually, hlsSession };
}
