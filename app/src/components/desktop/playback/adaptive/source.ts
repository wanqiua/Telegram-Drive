import { useEffect } from 'react';
import { TelegramFile } from '../../../../types';
import type { AdaptivePlaybackResources } from './resources';
import type { AdaptivePresentationState } from './presentationState';
import type { ProgressiveRemux } from './progressive';

export function useAdaptiveSourceLifecycle(resources: AdaptivePlaybackResources, options: { file: TelegramFile; activeFolderId: number | null; streamUrl: string; progressive: ProgressiveRemux; ui: AdaptivePresentationState }) {
    const { fmp4RemuxingRef, playbackConfirmedRef, remuxGenerationRef, streamTokenRef, streamBaseRef } = resources;
    const { file, activeFolderId, streamUrl, progressive, ui } = options;
    const STREAM_BASE_KEY = "/stream/";
    const { setFmp4Remuxing, setFmp4StreamUrl, setPlaybackConfirmed, setOriginalPlaybackError } = progressive;
    const { setClearingCache } = ui;
    // Extract stream token and base URL once
    useEffect(() => {
        try {
            const url = new URL(streamUrl);
            const token = url.searchParams.get('token');
            if (token) streamTokenRef.current = token;
            // Store origin for constructing HLS URLs
            const streamIdx = streamUrl.indexOf(STREAM_BASE_KEY);
            if (streamIdx !== -1) {
                streamBaseRef.current = streamUrl.substring(0, streamIdx);
            } else {
                streamBaseRef.current = url.origin;
            }
        } catch { /* ignore */ }

        // Reset fMP4 remux state when switching files.
        // Prevents stale error / loading state from a previous progressive
        // MP4 from leaking into the current file (especially fragmented MP4s
        // that never trigger the remux pipeline).
        // Also bump the generation counter so any in-flight async invokes
        // from the previous file discard their results instead of setting
        // state on the new file.
        setFmp4Remuxing(false);
        setFmp4StreamUrl(null);
        fmp4RemuxingRef.current = false;
        playbackConfirmedRef.current = false;
        setPlaybackConfirmed(false);
        setOriginalPlaybackError(null);
        setClearingCache(false);
        remuxGenerationRef.current += 1;
        return () => { remuxGenerationRef.current += 1; };
    }, [streamUrl, file.id, activeFolderId]);

    return {  };
}
