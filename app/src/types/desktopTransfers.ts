import type { DownloadCollisionPolicy, DownloadOutcome } from './transfers';
import type { UploadDedupMode, VideoUploadMode } from './settings';

export type TransferErrorCategory = 'network' | 'rate_limit' | 'unlock' | 'source_missing' | 'storage' | 'integrity' | 'account' | 'interrupted' | 'persistence' | 'cancelled' | 'other';

export type TransferDirection = 'upload' | 'download';
export type TransferKind = 'local_upload' | 'url_upload' | 'download';
export type TransferStatus =
    | 'pending'
    | 'paused'
    | 'waiting_for_network'
    | 'cooldown'
    | 'downloading'
    | 'uploading'
    | 'encrypting'
    | 'decrypting'
    | 'verifying'
    | 'waiting_for_unlock'
    | 'completed'
    | 'failed'
    | 'cancelled';

export interface DesktopTransferJob {
    id: string;
    ownerId?: string | null;
    direction: TransferDirection;
    kind: TransferKind;
    status: TransferStatus;
    path?: string;
    url?: string;
    folderId: number | null;
    messageId?: number;
    filename: string;
    savePath?: string;
    collisionPolicy?: DownloadCollisionPolicy;
    downloadOutcome?: DownloadOutcome;
    protectionMode?: string;
    protectMetadata?: boolean;
    dedupMode?: UploadDedupMode;
    videoUploadMode?: VideoUploadMode;
    videoFilenameCaption?: boolean;
    tempZipPath?: string;
    /** Set when another part of the app, such as Folder Sync, runs the transfer. */
    origin?: string;
    progress: number;
    transferredBytes: number;
    totalBytes: number;
    speedBytesPerSec: number;
    error?: string;
    errorCategory?: TransferErrorCategory | null;
    retryAt?: number;
    queuePosition: number;
    revision: number;
    createdAt: number;
    updatedAt: number;
}

export interface DesktopTransferRequest {
    id: string;
    ownerId?: string | null;
    direction: TransferDirection;
    kind: TransferKind;
    path?: string;
    url?: string;
    folderId: number | null;
    messageId?: number;
    filename: string;
    savePath?: string;
    collisionPolicy?: DownloadCollisionPolicy;
    protectionMode?: string;
    promptToken?: number;
    protectMetadata?: boolean;
    dedupMode?: UploadDedupMode;
    videoUploadMode?: VideoUploadMode;
    videoFilenameCaption?: boolean;
    tempZipPath?: string;
    totalBytes?: number;
    initialStatus?: TransferStatus;
    retryAt?: number;
}
