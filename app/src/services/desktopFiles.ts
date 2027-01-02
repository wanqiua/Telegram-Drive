import { invoke } from '@tauri-apps/api/core';
import type { BandwidthStats, SmartView, StorageInsightResult, TelegramFile } from '../types';
import { sourceFolder } from './fileIdentity';

export const touchFileInventory = (ownerId: string, folderId: number | null) =>
  invoke<boolean>('cmd_touch_file_inventory', { ownerId, folderId });

export const readOfflineFiles = (ownerId: string) =>
  invoke<TelegramFile[]>('cmd_get_offline_files', { ownerId, limit: 250 });

export const readStorageInsight = (ownerId: string, view: 'large' | 'old' | 'duplicates') =>
  invoke<StorageInsightResult>('cmd_get_storage_insight', { ownerId, view, largeThresholdBytes: 100 * 1024 * 1024, oldFileDays: 365 });

export const readFileActivity = (ownerId: string, view: SmartView) =>
  invoke<TelegramFile[]>('cmd_get_file_activity', { ownerId, view, limit: 250 });

export const readBandwidth = () => invoke<BandwidthStats>('cmd_get_bandwidth');

const activityMetadata = (ownerId: string, file: TelegramFile, folderId: number | null) => ({
  ownerId,
  folderId: sourceFolder(file, folderId),
  messageId: file.id,
  fileName: file.name,
  fileSize: file.size,
  mimeType: file.mime_type ?? null,
  fileExt: file.file_ext ?? null,
  createdAt: file.created_at ?? null,
  encryptionState: file.encryption_state ?? 'plain',
});

export const recordFileOpened = (ownerId: string, file: TelegramFile, folderId: number | null) =>
  invoke<void>('cmd_record_file_opened', activityMetadata(ownerId, file, folderId));

export const setFileActivityFlag = (ownerId: string, file: TelegramFile, folderId: number | null, flag: 'favorite' | 'pinned', value: boolean) =>
  invoke<void>('cmd_set_file_activity_flag', { ...activityMetadata(ownerId, file, folderId), flag, value });

export const openExternalFile = (path: string) => invoke<void>('cmd_open_file_externally', { path });
