import { invoke } from '@tauri-apps/api/core';

interface TemporaryFileError { entry: string; code: string }
export interface SplitTemporaryStatus {
    directory: string;
    total_bytes: number;
    reclaimable_bytes: number;
    retained_bytes: number;
    entry_count: number;
    reclaimable_entries: number;
    retained_entries: number;
    errors: TemporaryFileError[];
}
export interface SplitTemporaryClearResult {
    freed_bytes: number;
    removed_entries: number;
    skipped_entries: number;
    failed_entries: number;
    remaining_bytes: number;
    errors: TemporaryFileError[];
}

function validReply(value: unknown, fields: string[]): value is Record<string, unknown> {
    if (!value || typeof value !== 'object') return false;
    const reply = value as Record<string, unknown>;
    return fields.every(field => Number.isSafeInteger(reply[field]) && (reply[field] as number) >= 0)
        && Array.isArray(reply.errors) && reply.errors.every(error => error && typeof error.entry === 'string' && typeof error.code === 'string');
}

export async function readSplitTemporaryStatus(ownerId: string): Promise<SplitTemporaryStatus> {
    const reply = await invoke<unknown>('cmd_media_split_temp_status', { ownerId });
    if (!validReply(reply, ['total_bytes', 'reclaimable_bytes', 'retained_bytes', 'entry_count', 'reclaimable_entries', 'retained_entries']) || typeof reply.directory !== 'string') throw new Error('TEMPORARY_STATUS_INVALID');
    return reply as unknown as SplitTemporaryStatus;
}

export async function clearSplitTemporaryFiles(ownerId: string): Promise<SplitTemporaryClearResult> {
    const reply = await invoke<unknown>('cmd_media_split_temp_clear', { ownerId });
    if (!validReply(reply, ['freed_bytes', 'removed_entries', 'skipped_entries', 'failed_entries', 'remaining_bytes'])) throw new Error('TEMPORARY_RESULT_INVALID');
    return reply as unknown as SplitTemporaryClearResult;
}
