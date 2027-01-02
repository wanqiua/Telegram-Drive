import { invoke, isTauri } from '@tauri-apps/api/core';
import type { TelegramFile } from '../types';

export interface MediaWindowRequest {
    ownerId: string;
    file: TelegramFile;
    activeFolderId: number | null;
    files: TelegramFile[];
    localPath?: string;
}
// Browser journeys use an actual second browser window. Installed desktops
// create a WebviewWindow in Rust; no credentials appear in the window URL.
export const hasNativeWindows = () => isTauri();
export async function openNativeMediaWindow(request: MediaWindowRequest) {
    await invoke('cmd_media_window_open', { request });
}

/** A window may finish its final save, but an unavailable store cannot trap it. */
export async function saveBeforeMediaClose(save: () => Promise<unknown>, close: () => void, view: Window = window) {
    let timeout: number | undefined;
    try {
        await Promise.race([
            Promise.resolve().then(save).catch(() => undefined),
            new Promise<void>(resolve => { timeout = view.setTimeout(resolve, 2000); }),
        ]);
    } finally {
        view.clearTimeout(timeout);
        close();
    }
}
