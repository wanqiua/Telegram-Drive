import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { TelegramFile } from '../types';
import { loadAppStore } from './appStore';

export type LocalPlayerMode = 'online' | 'download' | 'download-player';
export type LocalPlayerStreamMode = 'auto' | 'direct' | 'full';
/** Result of a completed handoff. `kind` describes what the player received. */
export interface LocalPlayerOutcome {
    kind: 'single' | 'part' | 'playlist' | 'movie' | string;
    targetPart: number;
    partCount: number;
}
/** True when only the target part was handed over for a multi-part movie. */
export function localPlayerPartOnly(outcome: LocalPlayerOutcome | null | undefined) {
    return Boolean(outcome && outcome.kind === 'part' && outcome.partCount > 1);
}
export interface LocalPlayerProgressCopy {
    key: string;
    options?: Record<string, number>;
}
/** Localized copy for a preparation progress event. */
export function localPlayerProgressText(progress: LocalPlayerProgress | null | undefined, fullMovie: boolean): LocalPlayerProgressCopy {
    if (!progress) return { key: 'viewer.local_prepare_validate' };
    if (progress.stage === 'download') {
        return { key: 'viewer.local_prepare_download', options: {
            current: Math.max(1, (progress.partIndex ?? 0) + 1), total: Math.max(1, progress.partCount ?? 1),
        } };
    }
    if (progress.stage === 'merge') return { key: 'viewer.local_prepare_merge' };
    if (progress.stage === 'launch') return { key: 'viewer.local_prepare_launch' };
    if (progress.stage === 'prepare' || progress.stage === 'stream') {
        if (fullMovie) {
            if (typeof progress.partIndex === 'number' && typeof progress.partCount === 'number' && progress.partCount > 0) {
                return { key: 'viewer.local_prepare_full_part', options: {
                    current: Math.min(progress.partCount, progress.partIndex + 1), total: progress.partCount,
                } };
            }
            return { key: 'viewer.local_prepare_full' };
        }
        return { key: 'viewer.local_prepare_stream' };
    }
    return { key: 'viewer.local_prepare_validate' };
}
export interface LocalPlayerProgress {
    ownerId: string;
    requestId: string;
    stage: string;
    partIndex?: number | null;
    partCount?: number | null;
}
export interface LocalPlayerOptions {
    mode?: LocalPlayerMode;
    positionSecs?: number;
    durations?: number[];
    currentPart?: number;
    partPositionSecs?: number;
    requestId?: string;
    signal?: AbortSignal;
    /** The default hands off the remaining MP4 parts as a plain playlist. */
    streamMode?: LocalPlayerStreamMode;
    onProgress?: (progress: LocalPlayerProgress) => void;
}

// Only recognized error codes reach user-facing copy; native details may contain
// a private capability URL and must never be displayed or persisted here.
export function localPlayerErrorKey(error: unknown): string {
    let failure = error;
    if (typeof failure === 'string') {
        try { failure = JSON.parse(failure); } catch { failure = null; }
    }
    const code = failure && typeof failure === 'object' && 'code' in failure ? String(failure.code) : '';
    const messages: Record<string, string> = {
        PLAYER_PATH_INVALID: 'viewer.local_player_path_invalid',
        PLAYER_NOT_SELECTED: 'viewer.local_player_not_selected',
        STREAM_UNAVAILABLE: 'viewer.local_player_stream_unavailable',
        PLAYER_START_FAILED: 'viewer.local_player_start_failed',
        PLAYER_EXITED: 'viewer.local_player_exited',
        SEGMENT_POSITION_UNKNOWN: 'viewer.local_player_position_unknown',
        INSUFFICIENT_SPACE: 'viewer.local_player_space',
        CACHE_LIMIT: 'viewer.local_player_cache_limit',
        FILE_OPEN_REFUSED: 'viewer.local_player_file_refused',
        FFMPEG_REQUIRED: 'viewer.local_player_ffmpeg_required',
        ACCOUNT_CHANGED: 'playback.account_changed',
        CANCELLED: 'viewer.local_player_cancelled',
        VIRTUAL_FRAGMENTED: 'viewer.virtual_fragmented',
        VIRTUAL_TRACKS_UNSUPPORTED: 'viewer.virtual_tracks_unsupported',
        VIRTUAL_CODEC_UNSUPPORTED: 'viewer.virtual_codec_unsupported',
        VIRTUAL_CONFIG_MISMATCH: 'viewer.virtual_config_mismatch',
        VIRTUAL_STRUCTURE_UNSUPPORTED: 'viewer.virtual_structure_unsupported',
        VIRTUAL_TOO_LARGE: 'viewer.virtual_too_large',
        VIRTUAL_TIMEOUT: 'viewer.virtual_timeout',
        VIRTUAL_SOURCE_CHANGED: 'viewer.virtual_source_changed',
        VIRTUAL_UNAVAILABLE: 'viewer.virtual_unavailable',
        VIRTUAL_BUSY: 'viewer.virtual_busy',
    };
    return messages[code] ?? 'viewer.local_player_failure_unknown';
}

export async function localPlayerExecutable() {
    const store = await loadAppStore('local-player.json');
    return store.get<string>('executable');
}

export async function detectedLocalPlayers() {
    return invoke<string[]>('cmd_media_player_detect');
}

export async function cancelLocalPlayer(ownerId: string, requestId: string) {
    await invoke('cmd_media_external_cancel', { ownerId, requestId });
}

export async function openLocalPlayer(file: TelegramFile, ownerId: string, folderId: number | null, localPath?: string, options: LocalPlayerOptions = {}): Promise<LocalPlayerOutcome> {
    const mode = options.mode ?? 'online';
    const streamMode = options.streamMode ?? 'auto';
    const positionSecs = Number.isFinite(options.positionSecs) ? Math.max(0, options.positionSecs!) : 0;
    const parts = file.split_media?.parts;
    // Hint only: native code validates the real part order and document identity.
    const messageIds = parts?.length ? parts.map(part => part.message_id) : [file.id];
    const durations = parts?.length ? parts.map((part, index) => {
        const detected = options.durations?.[index];
        return typeof detected === 'number' && Number.isFinite(detected) && detected > 0 ? detected
            : typeof part.duration_secs === 'number' && part.duration_secs > 0 ? part.duration_secs : 0;
    }) : undefined;
    const requestId = options.requestId ?? crypto.randomUUID();
    const signal = options.signal;
    if (signal?.aborted) throw { stage: 'prepare', code: 'CANCELLED' };
    // Download/default-player action never reuses a selected streaming executable.
    const executable = mode === 'download' ? null : await localPlayerExecutable();
    if (signal?.aborted) throw { stage: 'prepare', code: 'CANCELLED' };
    let stopListening: (() => void) | undefined;
    let started = false;
    const cancel = () => { if (started) void cancelLocalPlayer(ownerId, requestId).catch(() => undefined); };
    signal?.addEventListener('abort', cancel, { once: true });
    try {
        if (options.onProgress) stopListening = await listen<LocalPlayerProgress>('media-external-progress', event => {
            if (event.payload.ownerId === ownerId && event.payload.requestId === requestId && !signal?.aborted) options.onProgress?.(event.payload);
        });
        if (signal?.aborted) throw { stage: 'prepare', code: 'CANCELLED' };
        started = true;
        const outcome = await invoke<LocalPlayerOutcome | null | undefined>('cmd_media_external_open', {
            ownerId, folderId, messageIds,
            executable: executable || null, localPath: localPath ?? null, mode, positionSecs, requestId,
            streamMode, durations, currentPart: options.currentPart, partPositionSecs: options.partPositionSecs,
        });
        if (signal?.aborted) throw { stage: 'prepare', code: 'CANCELLED' };
        return outcome ?? { kind: streamMode === 'full' || (mode !== 'online' && messageIds.length > 1) ? 'movie' : messageIds.length > 1 ? 'playlist' : 'single', targetPart: 0, partCount: messageIds.length };
    } finally {
        started = false;
        signal?.removeEventListener('abort', cancel);
        stopListening?.();
    }
}

export async function selectLocalPlayer(executable: string) {
    await invoke('cmd_media_player_validate', { executable });
    const store = await loadAppStore('local-player.json');
    await store.set('executable', executable);
    await store.save();
}

export async function useSystemLocalPlayer() {
    const store = await loadAppStore('local-player.json');
    await store.delete('executable');
    await store.save();
}
