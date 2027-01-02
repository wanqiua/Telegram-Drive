import { TelegramFile } from '../../../../types';
import type { DesktopPlayback } from '../../../../hooks/useDesktopPlayback';
export interface AdaptiveMediaPlayerProps {
    file: TelegramFile;
    activeFolderId: number | null;
    onClose: () => void;
    onNext?: () => void;
    onPrev?: () => void;
    currentIndex?: number;
    totalItems?: number;
    streamUrl: string;
    playback?: DesktopPlayback;
}
