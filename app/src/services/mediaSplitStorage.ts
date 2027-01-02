import { invoke } from '@tauri-apps/api/core';

export const SPLIT_STORAGE_CHANGED = 'media-split-storage-changed';
export interface SplitStorageConfig { directory: string; uses_system_temp: boolean; max_cache_bytes: number; reserve_bytes: number }
function checked(value: unknown): SplitStorageConfig {
    if (!value || typeof value !== 'object') throw new Error('SPLIT_STORAGE_INVALID');
    const config = value as SplitStorageConfig;
    if (typeof config.directory !== 'string' || typeof config.uses_system_temp !== 'boolean' || !Number.isSafeInteger(config.max_cache_bytes) || !Number.isSafeInteger(config.reserve_bytes)
        || config.max_cache_bytes < 4 * 1024 ** 3 || config.max_cache_bytes > 128 * 1024 ** 3 || config.reserve_bytes < 1024 ** 3 || config.reserve_bytes > 32 * 1024 ** 3) throw new Error('SPLIT_STORAGE_INVALID');
    return config;
}
export async function readSplitStorage(ownerId: string): Promise<SplitStorageConfig> { return checked(await invoke<unknown>('cmd_media_split_storage_get', { ownerId })); }
export async function saveSplitStorage(ownerId: string, directory: string | null, maxCacheGb: number, reserveGb: number): Promise<SplitStorageConfig> {
    return checked(await invoke<unknown>('cmd_media_split_storage_set', { ownerId, directory, maxCacheGb, reserveGb }));
}
