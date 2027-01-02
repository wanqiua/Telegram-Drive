import type { TelegramFile, TelegramFolder } from '../../../types';
import { renameKind } from '../../../services/fileIdentity';
import { isMediaFile, isPdfFile } from '../../../utils';

type FilePreviewAction = 'open' | 'play' | 'view_pdf' | 'preview';

interface FileActionDescriptor {
  isFolder: boolean;
  canShare: boolean;
  canMove: boolean;
  canRename: boolean;
  previewAction: FilePreviewAction;
}

export function describeFileActions(file: TelegramFile): FileActionDescriptor {
  const isFolder = file.type === 'folder';
  return {
    isFolder,
    canShare: !isFolder && !file.is_multipart,
    canMove: !isFolder,
    canRename: renameKind(file) !== null,
    previewAction: isFolder
      ? 'open'
      : isMediaFile(file.name)
        ? 'play'
        : isPdfFile(file.name)
          ? 'view_pdf'
          : 'preview',
  };
}

export function isSplitMediaCandidate(file: TelegramFile): boolean {
  return file.type !== 'folder' && !file.is_multipart && (file.encryption_state ?? 'plain') === 'plain'
    && Boolean(file.split_media || /(?: - \d+ of \d+|_\d+_of_\d+)\.(mp4|m4v|mov|mkv|webm|mp3|m4a|aac|flac|ogg|wav)$/i.test(file.name));
}

type FolderWithLegacyPeer = TelegramFolder & {
  chat?: { username?: string };
  channel?: { username?: string };
};

export function resolvePublicFolderUsername(
  file: TelegramFile,
  folders: TelegramFolder[] | undefined,
  activeFolderId: number | null | undefined,
): string | null {
  const folder = folders?.find(candidate => candidate.id === file.folder_id)
    ?? folders?.find(candidate => candidate.id === activeFolderId);
  const legacyFolder = folder as FolderWithLegacyPeer | undefined;
  return folder?.username ?? legacyFolder?.chat?.username ?? legacyFolder?.channel?.username ?? null;
}
