import type { TelegramFile } from '../types';

/** null is an explicit Saved Messages location; only undefined needs context. */
export function sourceFolder(file: Pick<TelegramFile, 'folder_id'> | null | undefined, fallback: number | null): number | null {
    return file?.folder_id === undefined ? fallback : file.folder_id;
}

/** Message IDs are scoped to a Telegram peer. */
export function fileLocationKey(file: Pick<TelegramFile, 'id' | 'folder_id'>, fallback: number | null = null): string {
    return `${sourceFolder(file, fallback) ?? 'home'}:${file.id}`;
}

/** Encrypted aliases are local and require a currently unlocked vault row. */
export function renameKind(file: TelegramFile): 'remote' | 'alias' | null {
    if (file.type === 'folder' || file.is_multipart) return null;
    const state = file.encryption_state ?? file.encryption?.state ?? 'plain';
    if (file.encryption && file.encryption.state !== state) return null;
    if (state === 'encrypted_unlocked' && file.encryption?.protection_mode !== 'passphrase') return 'alias';
    return state === 'plain' ? 'remote' : null;
}
