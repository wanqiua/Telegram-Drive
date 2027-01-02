import type { EncryptionState, FileEncryptionInfo } from './encryption';

interface SplitMediaPart {
  message_id: number;
  part_index: number;
  size: number;
  duration_secs?: number | null;
  name: string;
}

interface SplitMediaMetadata {
  kind: 'video' | 'audio' | string;
  parts: SplitMediaPart[];
  total_duration_secs?: number | null;
  grouped_id?: number | null;
  caption_message_id: number;
  is_legacy_ungrouped: boolean;
}

export interface TelegramFile {
  id: number;
  name: string;
  tags?: string[];
  size: number;
  sizeStr: string;
  created_at?: string;
  type?: 'folder' | 'file';
  folder_id?: number | null;
  encryption?: FileEncryptionInfo;
  encryption_state?: EncryptionState;
  is_multipart?: boolean;
  part_count?: number;
  split_media?: SplitMediaMetadata;
  mime_type?: string;
  file_ext?: string;
  is_favorite?: boolean;
  is_pinned?: boolean;
  last_opened_at?: number;
  offline_available?: boolean;
}

export type SmartView = 'recents' | 'favorites' | 'pinned' | 'offline' | 'large' | 'old' | 'duplicates';

export interface OfflineCacheStatus {
  file_count: number;
  total_bytes: number;
  max_files: number;
  max_bytes: number;
}

export interface StorageInsightResult {
  files: TelegramFile[];
  complete: boolean;
  scanned_count: number;
  duplicate_groups: number;
}

export interface TelegramFolder {
  id: number;
  name: string;
  parent_id?: number;
  username?: string;
  /** Whether the channel has a public username set. */
  is_public?: boolean;
  group_id?: number | null;
  display_order?: number;
}

export interface FolderGroup {
  id: number;
  name: string;
  color_hex: string;
  display_order: number;
}

export interface FolderInviteInfo {
  link: string;
  is_public: boolean;
  username?: string;
}

export interface BandwidthStats {
  date: string;
  up_bytes: number;
  down_bytes: number;
  limit_bytes: number;
  period: 'weekly';
}
