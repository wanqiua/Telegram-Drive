import type { TelegramFile } from '../../../../types';

export interface UnifiedPlayerProps {
    file: TelegramFile; activeFolderId: number | null; ownerId?: string; localPath?: string; restart?: boolean;
    onClose: () => void; onNext?: () => void; onPrev?: () => void;
    onPlayFile?: (file: TelegramFile) => void; currentIndex?: number; totalItems?: number;
    registerBeforeClose?: (save: () => Promise<unknown>) => void;
}
