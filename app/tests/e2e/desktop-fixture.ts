import type { Page } from '@playwright/test';
import type { SyncPair, SyncStatus } from '../../src/types/sync';

/** Real application entry point and providers; only the native/service boundary is simulated.
 * These browser journeys do not validate SQLite, Keychain, or Telegram cryptography.
 */
export async function desktopFixture(page: Page, options: {
  windowsUpdate?: { version: string | null; failCheck?: boolean; failInstall?: boolean };
  exerciseFolderMutations?: boolean;
  pickedUploadPaths?: string[];
  syncPairs?: SyncPair[];
  syncStatus?: SyncStatus;
  accountFailures?: number;
  holdAccount?: boolean;
  holdTransferLists?: boolean;
  legacyUploadQueue?: Array<Record<string, unknown>>;
  legacyDownloadQueue?: Array<Record<string, unknown>>;
  holdLegacyQueues?: boolean;
  holdSaveDialog?: boolean;
  multipleProfiles?: boolean;
  searchJourney?: boolean;
  holdFiles?: boolean;
  holdStartupHealth?: boolean;
  signedOut?: boolean;
  credentialRestart?: 'cmd_get_startup_health' | 'cmd_connect' | 'cmd_check_connection' | 'unauthorized';
  /** Loopback port reported by the native startup check; defaults to the preferred port. */
  streamingPort?: number;
  /** Extra persisted application settings merged over the fixture defaults. */
  settings?: Record<string, unknown>;
  legacyNativeProxyPassword?: string;
  /** Base64 PDF listed as "Fixture report.pdf" and served through the preview command. */
  pdfBase64?: string;
  pdfName?: string;
  rejectPdfStream?: boolean;
  heicBase64?: string;
  heicJpegBase64?: string;
  heicDecoderMissing?: boolean;
  video?: boolean;
  multipart?: boolean;
  rejectFirstStream?: boolean;
  holdStream?: boolean;
  holdPlaybackSave?: boolean;
  /** Controlled native transcode replies; media bytes still travel over real HTTP. */
  transcode?: { holdPrepare?: boolean; holdStatus?: boolean; prepareStatus?: string; status?: string; failPreparations?: number };
  /** Controlled logical-media session; its HLS bytes use a real HTTP server. */
  mediaHls?: { sessionId: string; playlistUrl: string; durationSecs: number; partDurations: number[] };
  /** Controlled external process boundary; internal media still decodes real HTTP bytes. */
  localPlayer?: { executable?: string; pickedExecutable?: string | null; holdOpen?: boolean; error?: { stage: string; code: string }; outcome?: { kind: string; targetPart: number; partCount: number } };
  protectedVideo?: boolean;
  extraPhoto?: boolean;
  holdThumbnails?: boolean;
  encryptionReady?: boolean;
  vaultState?: 'none' | 'locked' | 'unlocked';
  transfers?: Array<Record<string, unknown>>;
  workspaceFiles?: Array<Record<string, unknown>>;
  desktopFiles?: Array<Record<string, unknown>>;
  desktopFolders?: Array<{ id: number; name: string }>;
  failFirstMoveFrom?: number;
  holdFirstMove?: boolean;
  /** Generate synthetic large-directory records inside the browser fixture. */
  tagDirectorySize?: number;
  tagDirectoryDensity?: number;
  /** Explicit synthetic per-account file sources for tag isolation journeys. */
  tagFilesByOwner?: Record<string, Array<Record<string, unknown>>>;
  holdTagValues?: boolean;
  populatedTransfers?: boolean;
  /** Controlled desktop activity snapshot for support-summary journeys. */
  activityJobs?: any[];
  /** Persist the controlled native queue and its call history through document reload. */
  persistTransfersAcrossReload?: boolean;
  networkEnabled?: boolean;
  protectedAlias?: boolean;
  platform?: 'windows' | 'android';
  isTelevision?: boolean;
  /** Split-upload temporary cleanup replies; filesystem ownership is exercised by native E2Es. */
  splitTemporary?: {
    status?: { directory: string; total_bytes: number; reclaimable_bytes: number; retained_bytes: number; entry_count: number; reclaimable_entries: number; retained_entries: number; errors: Array<{ entry: string; code: string }> };
    clearResult?: { freed_bytes: number; removed_entries: number; skipped_entries: number; failed_entries: number; remaining_bytes: number; errors: Array<{ entry: string; code: string }> };
    statusError?: boolean; clearError?: boolean; holdClear?: boolean;
  };
  splitStorage?: { directory?: string; usesSystemTemp?: boolean; maxCacheGb?: number; reserveGb?: number; pickedDirectory?: string | null; getError?: boolean; setError?: boolean; holdSet?: boolean };
} = {}) {
  await page.route(`http://localhost:${options.streamingPort ?? 14201}/**`, route => route.fulfill({ status: 200, contentType: 'text/html', body: '<!doctype html><p>Offline media fixture</p>' }));
  await page.addInitScript(options => {
    const stores = JSON.parse(localStorage.getItem('desktop-e2e-stores') || 'null') ?? {
      'config.json': { api_id: options.signedOut ? undefined : '12345', foldersLastSyncedAt: Date.now(), activeFolderId: 9, uploadQueue: options.legacyUploadQueue ?? [], downloadQueue: options.legacyDownloadQueue ?? [] },
      'settings.json': { settings: { driveTourSeen: true, language: 'en', viewMode: 'list', ...(options.settings ?? {}) } },
      'local-player.json': options.localPlayer?.executable ? { executable: options.localPlayer.executable } : {},
    };
    const persist = () => localStorage.setItem('desktop-e2e-stores', JSON.stringify(stores));
    const searchAttempts = new Set<number>();
    const callbacks = new Map<number, (value: any) => void>();
    const listeners = new Map<number, { event: string; handler: number }>();
    let nextId = 1;
    let releaseAccount: (() => void) | undefined;
    const accountGate = new Promise<void>(resolve => { releaseAccount = resolve; });
    let releaseLegacyQueues: (() => void) | undefined;
    const legacyQueueGate = new Promise<void>(resolve => { releaseLegacyQueues = resolve; });
    const heldSaveDialogs: Array<() => void> = [];
    const heldTransferLists: Array<{ owner: string; snapshot: any[]; release: () => void }> = [];
    const heldSplitClears: Array<() => void> = [];
    const heldSplitStorage: Array<() => void> = [];
    const controlledDesktopFiles = options.desktopFiles !== undefined || options.tagDirectorySize !== undefined || options.tagFilesByOwner !== undefined;
    let failMoveFrom = options.failFirstMoveFrom;
    let holdMove = options.holdFirstMove;
    let releaseMove: (() => void) | undefined;
    const directoryFiles = options.tagDirectorySize === undefined ? [] : Array.from({ length: options.tagDirectorySize }, (_, index) => ({
      id: index + 1, key: '9:' + (index + 1), folder_id: 9, folderName: 'Photos',
      name: 'Directory ' + String(index + 1).padStart(6, '0') + '.bin', size: index + 100,
      file_ext: 'bin', mime_type: 'application/octet-stream', type: 'file',
      tags: options.tagDirectoryDensity === undefined ? index % 20 === 0 ? ['sample'] : [] : index % 100 < options.tagDirectoryDensity * 100 ? ['sample'] : [], encryption_state: 'plain', ownerId: '101',
    }));
    const tagValueRequests: Array<{ ownerId: string; keys: string[]; values: Record<string, string[]>; startedAt: number; completedAt?: number; release?: () => void }> = [];
    const importedTagOverrides = new Map<string, string>();
    let releaseStream: (() => void) | undefined;
    const streamGate = new Promise<void>(resolve => { releaseStream = resolve; });
    let streamAttempts = 0;
    let releaseFiles: (() => void) | undefined;
    const fileGate = new Promise<void>(resolve => { releaseFiles = resolve; });
    let releaseThumbnails: (() => void) | undefined;
    const thumbnailGate = new Promise<void>(resolve => { releaseThumbnails = resolve; });
    let releaseSearch:(()=>void)|undefined;const searchGate=new Promise<void>(resolve=>{releaseSearch=resolve;});
    let releaseStartupHealth: (()=>void) | undefined;
    const startupHealthGate=new Promise<void>(resolve=>{releaseStartupHealth=resolve;});
    let releasePlaybackSave: (() => void) | undefined;
    const playbackSaveGate = new Promise<void>(resolve => { releasePlaybackSave = resolve; });
    const transcode = {
      holdPrepare: options.transcode?.holdPrepare ?? false,
      holdStatus: options.transcode?.holdStatus ?? false,
      prepareStatus: options.transcode?.prepareStatus ?? 'started',
      status: options.transcode?.status ?? 'ready',
      failPreparations: options.transcode?.failPreparations ?? 0,
      nextId: 0,
      jobs: [] as Array<Record<string, any>>,
      heldPreparations: [] as Array<{ jobId: string; quality: string; release: (status: string) => void }>,
      heldStatuses: [] as Array<{ jobId: string; release: (status: string) => void }>,
      releasedPreparations: 0, releasedStatuses: 0,
      releasePreparations: (status = 'started', quality?: string) => {
        for (let at = transcode.heldPreparations.length - 1; at >= 0; at--) {
          const request = transcode.heldPreparations[at];
          if (!quality || request.quality === quality) { transcode.heldPreparations.splice(at, 1); request.release(status); transcode.releasedPreparations++; }
        }
      },
      releaseStatuses: (status = 'ready', jobId?: string) => {
        for (let at = transcode.heldStatuses.length - 1; at >= 0; at--) {
          const request = transcode.heldStatuses[at];
          if (!jobId || request.jobId === jobId) { transcode.heldStatuses.splice(at, 1); request.release(status); transcode.releasedStatuses++; }
        }
      },
    };
    const savedTransfers = options.persistTransfersAcrossReload ? JSON.parse(sessionStorage.getItem('desktop-e2e-native-transfers') || 'null') : null;
    const state = {
      transcode,
      localPlayer: {
        holdOpen: options.localPlayer?.holdOpen ?? false,
        error: options.localPlayer?.error ?? null as { stage: string; code: string } | null,
        outcome: options.localPlayer?.outcome ?? null as { kind: string; targetPart: number; partCount: number } | null,
        pending: new Map<string, { resolve: () => void; reject: (error: unknown) => void }>(),
        releaseOpen: () => { state.localPlayer.holdOpen = false; for (const request of state.localPlayer.pending.values()) request.resolve(); state.localPlayer.pending.clear(); },
      },
      folderServiceOnline: false, releaseStream,
      holdAccount: options.holdAccount ?? false,
      releaseAccount: () => { state.holdAccount = false; releaseAccount?.(); },
      holdTransferLists: options.holdTransferLists ?? false, heldTransferLists,
      releaseTransferLists: (owner: string) => { for (let at = heldTransferLists.length - 1; at >= 0; at--) if (heldTransferLists[at].owner === owner) heldTransferLists.splice(at, 1)[0].release(); },
      holdLegacyQueues: options.holdLegacyQueues ?? false,
      releaseLegacyQueues: () => { state.holdLegacyQueues = false; releaseLegacyQueues?.(); },
      holdSaveDialog: options.holdSaveDialog ?? false,
      heldSaveDialogs,
      releaseSaveDialog: () => { heldSaveDialogs.shift()?.(); },
      tagValues: {
        hold: options.holdTagValues ?? false, active: 0, maxActive: 0, requests: tagValueRequests,
        overrides: {} as Record<string, Record<string, string[]>>,
        omitted: {} as Record<string, string[]>,
        releaseAll: () => { for (const request of tagValueRequests) request.release?.(); },
      },
      vaultExists:options.vaultState !== undefined && options.vaultState !== 'none',
      jobs: savedTransfers?.jobs ?? (options.transfers ?? (options.populatedTransfers ? [
        {id:'upload-active',direction:'upload',kind:'local_upload',status:'uploading',filename:'Fixture upload.bin',path:'/fixture/Fixture upload.bin'},
        {id:'upload-error',direction:'upload',kind:'local_upload',status:'failed',filename:'Fixture retry.bin',path:'/fixture/Fixture retry.bin',error:'Controlled transport failure'},
        {id:'download-active',direction:'download',kind:'download',status:'downloading',filename:'Fixture download.bin',messageId:42},
        {id:'download-done',direction:'download',kind:'download',status:'completed',filename:'Fixture finished.bin',messageId:43,downloadOutcome:'saved'},
      ] as any[] : [])).map((job,index)=>({ownerId:'101',folderId:9,progress:40,transferredBytes:400,totalBytes:1000,speedBytesPerSec:128,queuePosition:index,revision:1,createdAt:Date.now(),updatedAt:Date.now(),...job})) as any[],
      holdStartupHealth:options.holdStartupHealth??false,
      releaseStartupHealth:()=>{state.holdStartupHealth=false;releaseStartupHealth?.();},
      holdPlaybackSave: options.holdPlaybackSave ?? false,
      releasePlaybackSave: () => { state.holdPlaybackSave = false; releasePlaybackSave?.(); },
      searchHold:false, searchFails:false, searchPageSize:256, searchBuilding:0, searchDuplicateIds:false, releaseSearch:()=>{state.searchHold=false;releaseSearch?.();},
      proxySaveError: '', nativeProxyPassword: options.legacyNativeProxyPassword ?? '',
      activeProxy: null as Record<string, unknown> | null,
      quotaSaveFails:false, weeklyQuota:Number(localStorage.getItem('desktop-e2e-weekly-quota') ?? 250 * 1024 ** 3),
      owner: '101', accountFailures: options.accountFailures ?? 0, holdFiles: options.holdFiles ?? false,
      rejectReceiptAck: false, settleCheckout: false,
      logoutFails: false, remoteSignOutUnconfirmed: false, saveFails: false,
      splitTemporary: {
        status: structuredClone(options.splitTemporary?.status ?? { directory: 'C:/fixture/telegram-drive-staging', total_bytes: 0, reclaimable_bytes: 0, retained_bytes: 0, entry_count: 0, reclaimable_entries: 0, retained_entries: 0, errors: [] }),
        clearResult: structuredClone(options.splitTemporary?.clearResult ?? { freed_bytes: 0, removed_entries: 0, skipped_entries: 0, failed_entries: 0, remaining_bytes: 0, errors: [] }),
        statusError: options.splitTemporary?.statusError ?? false, clearError: options.splitTemporary?.clearError ?? false,
        holdClear: options.splitTemporary?.holdClear ?? false, releaseClear: () => { state.splitTemporary.holdClear = false; for (const release of heldSplitClears.splice(0)) release(); },
      },
      splitStorage: {
        value: JSON.parse(localStorage.getItem('desktop-e2e-split-storage') || 'null') ?? { directory: options.splitStorage?.directory ?? 'C:/fixture/telegram-drive-staging', uses_system_temp: options.splitStorage?.usesSystemTemp ?? true, max_cache_bytes: (options.splitStorage?.maxCacheGb ?? 8) * 1024 ** 3, reserve_bytes: (options.splitStorage?.reserveGb ?? 2) * 1024 ** 3 },
        getError: options.splitStorage?.getError ?? false, setError: options.splitStorage?.setError ?? false, holdSet: options.splitStorage?.holdSet ?? false,
        releaseSet: () => { state.splitStorage.holdSet = false; for (const release of heldSplitStorage.splice(0)) release(); },
      },
      stores, calls: (savedTransfers?.calls ?? []) as { command: string; args: any }[],
      sync: { settings: { enabled: options.syncStatus?.enabled ?? false, debounceMs: 2000, encryption: 'inherit', scanner: 'full' } as Record<string, unknown>, pairs: options.syncPairs ?? [] as SyncPair[] },
      syncStatus: options.syncStatus,
      holdThumbnails: options.holdThumbnails ?? false, thumbnailVersion: 0,
      releaseThumbnails: () => { state.holdThumbnails = false; releaseThumbnails?.(); },
      inventoryName: null as string | null, inventoryFailure: false, inventoryBuilding: 0, inventoryPresent: true, protectedInterrupted: false, vaultLocked: options.vaultState === 'locked',
      remoteFiles: structuredClone(options.tagFilesByOwner?.['101'] ?? options.desktopFiles ?? directoryFiles),
      releaseMove: () => releaseMove?.(),
      completedFileRequests: [] as { ownerId: string; requestId: string }[],
      extraFiles: [] as any[],
      releaseFiles: () => { state.holdFiles = false; releaseFiles?.(); },
      emit: (event: string, payload: any) => {
        for (const [id, listener] of listeners) if (listener.event === event) callbacks.get(listener.handler)?.({ id, event, payload });
      },
    };
    // Omit the new flag until a user opts in, like a pre-upgrade settings file.
    const webdav = {
      enabled: options.networkEnabled ?? false, running: options.networkEnabled ?? false,
      port: 14202, supported: true, token_set: true, write_enabled: true, last_error: null,
    };
    let alias = 'original-secret.txt';
    let releaseAlias: (() => void) | undefined;
    const aliasGate = new Promise<void>(resolve => { releaseAlias = resolve; });
    const aliasControl = { hold: false, release: releaseAlias };
    if (options.protectedAlias) Object.assign(state, { aliasControl });
    const profiles = {
      primary_owner: 101, active_owner: 101 as number | null,
      profiles: [
        { owner_id: 101, display_name: 'Alice', username: 'alice', api_id: 12345 },
        { owner_id: 202, display_name: 'B\u202Eob', username: 'b\u2066ob', api_id: 54321 },
      ],
    };
    let releaseSwitch: (() => void) | undefined;
    let releaseFilesB: (() => void) | undefined;
    const switchGate = new Promise<void>(resolve => { releaseSwitch = resolve; });
    const filesGate = new Promise<void>(resolve => { releaseFilesB = resolve; });
    const accountControl = {
      holdSwitch: false, releaseSwitch, holdFilesB: false, releaseFilesB,
      select: (id: number | null) => {
        profiles.active_owner = id;
        state.owner = id ? String(id) : '';
        if (options.tagFilesByOwner) state.remoteFiles = structuredClone(options.tagFilesByOwner[state.owner] ?? []);
        state.vaultLocked = true;
        state.emit('vault-locked', 'account_switch');
        state.emit('account-switched', structuredClone(profiles));
        return structuredClone(profiles);
      },
    };
    if (options.multipleProfiles) {
      Object.assign(state, { accountControl });
      stores['config.json'].folders = options.desktopFolders ?? [{ id: 9, name: 'Private A folder' }];
    }
    const file = (id: number, folder: number | null, owner = state.owner) => ({
      id, folder_id: folder, ownerId: owner, name: `${owner === '101' ? 'Holiday' : 'Work'} ${folder === null ? 'saved' : 'folder'} ${options.heicBase64 ? 'photo.HEIC' : options.video ? 'video.mp4' : 'photo.jpg'}`,
      size: 1024, mime_type: options.heicBase64 ? 'image/heic' : options.video ? 'video/mp4' : 'image/jpeg', file_ext: options.heicBase64 ? 'heic' : options.video ? 'mp4' : 'jpg', created_at: '2026-09-07T12:00:00Z', folderName: folder === null ? 'Saved Messages' : 'Photos',
      encryption_state: options.protectedVideo && !state.vaultLocked ? 'encrypted_unlocked' : 'plain',
      is_multipart: options.multipart, is_favorite: false, type: 'image',
    });
    Object.assign(state, {
      completeTransfer: (id: string, messageId: number) => {
        const job = state.jobs.find(candidate => candidate.id === id);
        if (!job) throw new Error(`Unknown fixture transfer ${id}`);
        job.status = 'completed';
        job.messageId = messageId;
        job.revision = (job.revision ?? 0) + 1;
        job.updatedAt = Date.now();
        if (job.direction === 'upload') {
          state.extraFiles = state.extraFiles.filter((candidate: any) => !(candidate.ownerId === job.ownerId && candidate.folder_id === job.folderId && candidate.id === messageId));
          state.extraFiles.push({ ...file(messageId, job.folderId, job.ownerId), name: job.filename, file_ext: job.filename.split('.').pop()?.toLowerCase() ?? 'bin', type: 'file' });
        }
        state.emit('transfer-upserted', { ...job });
      },
    });
    const image = `data:image/svg+xml,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="640" height="480"><rect width="640" height="480" fill="#284b63"/><circle cx="320" cy="240" r="150" fill="#98d8ea"/></svg>')}`;
    Object.assign(window, {
      __desktopTest: state,
      __TAURI_OS_PLUGIN_INTERNALS__: { os_type: options.platform ?? 'windows', platform: options.platform ?? 'windows', arch: 'x86_64', version: '11', family: options.platform === 'android' ? 'unix' : 'windows' },
      __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: (id: number) => listeners.delete(id) },
      __TAURI_INTERNALS__: {
        metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main' } },
        transformCallback: (callback: (value: any) => void) => { const id = nextId++; callbacks.set(id, callback); return id; },
        unregisterCallback: (id: number) => callbacks.delete(id),
        convertFileSrc: (path: string) => path,
        invoke: async (command: string, args: any = {}) => {
          state.calls.push({ command, args });
          if (command === 'cmd_check_windows_update') {
            if (options.windowsUpdate?.failCheck) throw new Error('GitHub unavailable');
            return options.windowsUpdate?.version ?? null;
          }
          if (command === 'cmd_install_windows_update') {
            if (options.windowsUpdate?.failInstall) throw new Error('Integrity check failed');
            return;
          }
          try {
          if (command === 'plugin:event|listen') { const id = nextId++; listeners.set(id, { event: args.event, handler: args.handler }); return id; }
          if (command === 'plugin:event|unlisten') { listeners.delete(args.eventId); return; }
          if (command === 'plugin:store|load') { stores[args.path] ??= {}; return args.path; }
          const store = stores[args.rid];
          if (command === 'plugin:store|get') {
            const value = structuredClone(store?.[args.key]);
            if (state.holdLegacyQueues && ['uploadQueue', 'downloadQueue'].includes(args.key)) await legacyQueueGate;
            return [value, args.key in (store ?? {})];
          }
          if (command === 'plugin:store|set') { store[args.key] = args.value; return; }
          if (command === 'plugin:store|delete') { delete store[args.key]; return true; }
          if (command === 'plugin:store|save') { if (state.saveFails) throw new Error('Storage unavailable'); persist(); return; }
          if (command === 'cmd_media_player_detect') return options.localPlayer?.executable ? [options.localPlayer.executable] : [];
          if (command === 'cmd_media_player_validate') {
            if (state.localPlayer.error?.stage === 'validate') throw structuredClone(state.localPlayer.error);
            return;
          }
          if (command === 'cmd_media_external_open') {
            if (args.ownerId !== state.owner) throw { stage: 'prepare', code: 'ACCOUNT_CHANGED' };
            const requestId = args.requestId ?? 'legacy';
            state.emit('media-external-progress', { ownerId: args.ownerId, requestId, stage: args.mode !== 'online' ? 'download' : args.streamMode === 'full' ? 'prepare' : 'stream', partIndex: args.streamMode === 'full' ? null : 0, partCount: args.messageIds.length });
            if (state.localPlayer.holdOpen) await new Promise<void>((resolve, reject) => { state.localPlayer.pending.set(requestId, { resolve, reject }); });
            if (args.ownerId !== state.owner) throw { stage: 'prepare', code: 'ACCOUNT_CHANGED' };
            if (state.localPlayer.error) throw structuredClone(state.localPlayer.error);
            state.emit('media-external-progress', { ownerId: args.ownerId, requestId, stage: 'launch' });
            // Mirror the native outcome shape: what the external player received.
            const partCount = args.messageIds.length;
            const durations: number[] | undefined = Array.isArray(args.durations) && args.durations.length >= partCount ? args.durations : undefined;
            const position = Number(args.positionSecs) || 0;
            let targetPart = 0;
            if (position > 0 && durations?.slice(0, partCount).every(value => typeof value === 'number' && value > 0)) {
              let offset = 0;
              for (let index = 0; index < partCount; index++) { offset += durations[index]; if (position < offset) { targetPart = index; break; } }
              if (position >= offset) targetPart = partCount - 1;
            }
            if (state.localPlayer.outcome) return structuredClone(state.localPlayer.outcome);
            if (partCount < 2) return { kind: 'single', targetPart: 0, partCount: 1 };
            if (args.mode !== 'online') return { kind: 'movie', targetPart: 0, partCount };
            if (args.streamMode === 'full') return { kind: 'movie', targetPart: 0, partCount };
            return { kind: targetPart < partCount - 1 ? 'playlist' : 'part', targetPart, partCount };
          }
          if (command === 'cmd_media_external_cancel') {
            const request = state.localPlayer.pending.get(args.requestId);
            if (request) { state.localPlayer.pending.delete(args.requestId); request.reject({ stage: 'prepare', code: 'CANCELLED' }); }
            return;
          }
          if (command === 'cmd_get_settings_sync_status') return {available:true,updated_at:1_790_000_000,device_id:'other-fixture-device',current_device:false};
          if (command === 'cmd_upload_settings_sync') return {available:true,updated_at:1_790_000_001,device_id:'this-fixture-device',current_device:true};
          if (options.credentialRestart) {
            if (command === 'cmd_store_api_hash') {
              sessionStorage.setItem('fixture-secure-api-hash', args.apiHash);
              return;
            }
            if (command === 'cmd_load_api_hash') return sessionStorage.getItem('fixture-secure-api-hash');
            if (sessionStorage.getItem('fixture-interrupt-restore') === 'true') {
              if (command === options.credentialRestart) throw new Error('Session restore is unavailable');
              if (command === 'cmd_check_connection' && options.credentialRestart === 'unauthorized') return false;
            }
          }
          if (command === 'cmd_get_startup_health') {if(state.holdStartupHealth)await startupHealthGate;return { ready: true, streaming_port: options.streamingPort ?? 14201, streaming_port_is_fallback: (options.streamingPort ?? 14201) !== 14201 };}
          if (command === 'cmd_auth_qr_login') return 'tg://login?token=browser-fixture-only';
          if (command === 'cmd_auth_qr_poll') return { success: false };
          if (command === 'cmd_auth_request_code') return { status: 'code_required', delivery: 'telegram_app', codeLength: 5, numericCode: true };
          if (command === 'cmd_auth_sign_in') return { success: false, next_step: 'password' };
          if (command === 'cmd_auth_check_password') {
            // Counterfactual response to exercise the defensive UI; current native code never returns false.
            if (args.password === 'unsupported-false-response-fixture') return { success: false };
            // Same message the native command returns for a rejected password.
            if (args.password === 'incorrect-fixture-password') throw new Error('That two-step verification password is incorrect. Check it and try again.');
            return { success: true };
          }
          if (command === 'cmd_get_android_transfer_environment') return {isTelevision: options.isTelevision ?? false};
          if (command === 'cmd_check_connection') return true;
          if (command === 'cmd_is_network_available') return options.exerciseFolderMutations ? state.folderServiceOnline : true;
          if (command === 'cmd_search_local' && options.searchJourney) {
            const query = args.query.query;
            const offset = args.query.offset ?? 0;
            const match = query.toLowerCase() === 'match';
            if (match && !searchAttempts.has(offset)) {
              searchAttempts.add(offset);
              throw new Error('Fixture search interrupted');
            }
            // Different source peers can have the same Telegram message number on consecutive pages.
            const rows = match ? [{ ...file(81, offset === 0 ? 9 : null), name: offset === 0 ? 'Match first.pdf' : 'Match second.pdf', file_ext: 'pdf' }] : [];
            const next = match && offset === 0;
            return { files: rows, total: match ? 2 : 0, indexed: true, complete: query.toLowerCase() !== 'partial', offline: false, indexId: 'fixture-search', nextOffset: next ? 1 : null };
          }
          if (command === 'cmd_search_local') {
            const owner=state.owner;
            if(args.ownerId!==owner)throw new Error('ACCOUNT_CHANGED');
            if(state.searchFails)throw new Error('SEARCH_INDEX_UNAVAILABLE');
            if(state.searchBuilding>0){state.searchBuilding--;throw new Error('INVENTORY_BUILDING');}
            const files=[{...file(42,9),key:'9:42',tags:[],collectionIds:[]}, {...file(state.searchDuplicateIds?42:43,null),key:'saved:43',tags:[],collectionIds:[]}].filter(value=>value.name.toLowerCase().includes(args.query.query.toLowerCase()) && (!args.query.type || args.query.type==='all' || args.query.type==='image'));
            const offset=args.query.offset??0; const limit=Math.min(args.query.limit??256,state.searchPageSize);
            if(state.searchHold)await searchGate;
            return {files:files.slice(offset,offset+limit),total:files.length,indexId:`search-${owner}`,nextOffset:offset+limit<files.length?offset+limit:null,indexed:true,complete:false,offline:true};
          }
          if (options.multipleProfiles) {
            if (command === 'cmd_get_enriched_folders' || command === 'cmd_scan_folders') {
              return options.desktopFolders ?? (state.owner === '101' ? [{ id: 9, name: 'Private A folder' }] : []);
            }
            if (command === 'cmd_get_file_activity') {
              const owner = state.owner;
              if (accountControl.holdFilesB && owner === '202') await filesGate;
              if (options.tagFilesByOwner) return structuredClone(state.remoteFiles);
              return [{ ...file(77, null, owner), name: owner === '101' ? 'secret-a.pdf' : 'work-b.pdf',
                mime_type: 'application/pdf', file_ext: 'pdf', type: 'document' }];
            }
            if (command === 'cmd_list_profiles') return structuredClone(profiles);
            if (command === 'cmd_switch_profile') {
              if (accountControl.holdSwitch) await switchGate;
              return accountControl.select(Number(args.ownerId));
            }
            if (command === 'cmd_begin_add_profile') return accountControl.select(null);
            if (command === 'cmd_remove_profile') {
              profiles.profiles = profiles.profiles.filter(profile => String(profile.owner_id) !== args.ownerId);
              return structuredClone(profiles);
            }
            if (command === 'cmd_transfer_list') {
              const owner = state.owner;
              const snapshot = structuredClone(state.jobs.filter(job => job.ownerId === owner));
              if (state.holdTransferLists) await new Promise<void>(release => { heldTransferLists.push({ owner, snapshot, release }); });
              return snapshot;
            }
            if (['cmd_cleanup_list', 'cmd_cleanup_duplicates', 'cmd_pending_multipart'].includes(command)) return [];
            if (command === 'cmd_offline_packs_list') return {
              ownerId: state.owner, packs: [], freeBytes: 8192, reserveBytes: 0,
              network: { known: true, connected: true, wifi: true },
            };
          }
          if (command === 'cmd_workspace_account') {
            if (state.holdAccount) await accountGate;
            if (state.accountFailures-- > 0) throw new Error('ACCOUNT_UNAVAILABLE: Session temporarily busy');
            return state.owner;
          }
          if (command === 'cmd_workspace_read') {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            const files = JSON.parse(sessionStorage.getItem('fixture-tag-files-' + state.owner) || 'null') ?? options.workspaceFiles ?? [];
            return { ownerId: state.owner, files, collections: [], searches: [], scans: [] };
          }
          if (command === 'cmd_get_tag_state') return { ownerId: state.owner, common: JSON.parse(sessionStorage.getItem('fixture-common-tags-' + state.owner) || '[]'), files: JSON.parse(sessionStorage.getItem('fixture-tag-status-' + state.owner) || '[]') };
          if (command === 'cmd_save_common_tags') { if (args.ownerId !== state.owner) throw 'ACCOUNT_CHANGED'; if ((state as any).commonTagSaveFails) throw 'TAG_SAVE_FAILED'; sessionStorage.setItem('fixture-common-tags-' + state.owner, JSON.stringify(args.tags)); return; }
          if (command === 'cmd_get_file_tag_values') {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            const owner = args.ownerId;
            const files = JSON.parse(sessionStorage.getItem('fixture-tag-files-' + owner) || 'null') ?? (controlledDesktopFiles ? state.remoteFiles : options.workspaceFiles ?? []);
            const wanted = new Set<string>(args.keys);
            const values: Record<string, string[]> = {};
            for (const item of files) {
              const key = item.key ?? (item.folder_id ?? 'saved') + ':' + item.id;
              if (wanted.has(key) && !(state.tagValues.omitted[owner] ?? []).includes(key)) values[key] = [...(state.tagValues.overrides[owner]?.[key] ?? item.tags ?? [])];
            }
            const request = { ownerId: owner, keys: [...args.keys], values, startedAt: performance.now() } as typeof tagValueRequests[number];
            tagValueRequests.push(request);
            state.tagValues.active++;
            state.tagValues.maxActive = Math.max(state.tagValues.maxActive, state.tagValues.active);
            try {
              // Capture the response before the gate: a late IPC can carry an
              // old snapshot even after the remote source or account changes.
              if (state.tagValues.hold) await new Promise<void>(resolve => { request.release = resolve; });
              return structuredClone(values);
            } finally {
              request.completedAt = performance.now();
              request.release = undefined;
              state.tagValues.active--;
            }
          }
          if (command === 'cmd_edit_file_tags') {
            if (args.ownerId !== state.owner) throw 'ACCOUNT_CHANGED';
            const files = JSON.parse(sessionStorage.getItem('fixture-tag-files-' + state.owner) || 'null') ?? structuredClone(controlledDesktopFiles ? state.remoteFiles : options.workspaceFiles ?? []);
            const result = args.edits.map((edit: any) => { const file = files.find((f: any) => f.key === edit.key); const tags = [...new Set([...(file?.tags ?? []).filter((v: string) => !edit.remove.includes(v)), ...edit.add])]; if (file) file.tags = tags; return { key: edit.key, tags, status: edit.sync ? 'synced' : 'local', pending: null }; });
            sessionStorage.setItem('fixture-tag-files-' + state.owner, JSON.stringify(files)); sessionStorage.setItem('fixture-tag-status-' + state.owner, JSON.stringify(result)); return result;
          }
          if (command === 'cmd_refresh_file_tags') return;
          if (command === 'cmd_playback_read' || command === 'cmd_playback_mutate') {
            if (args.ownerId !== state.owner) throw 'ACCOUNT_CHANGED';
            if (command === 'cmd_playback_mutate' && args.mutation.type === 'progress' && state.holdPlaybackSave) await playbackSaveGate;
            const key = 'fixture-playback-' + state.owner;
            const snapshot = JSON.parse(sessionStorage.getItem(key) || 'null') ?? { ownerId: state.owner, items: [], queue: [], preferences: { volume: 1, speed: 1 } };
            if (command === 'cmd_playback_mutate' && args.mutation.file) {
              const mutation = args.mutation;
              const mediaId = state.owner + ':' + (mutation.file.folderId ?? 'saved') + ':' + mutation.file.messageId;
              const item = snapshot.items.find((value: any) => value.mediaId === mediaId) ?? { ...mutation.file, ownerId: state.owner, mediaId, bookmarks: [], positionMs: 0, durationMs: 0 };
              Object.assign(item, { positionMs: mutation.positionMs ?? item.positionMs, durationMs: mutation.durationMs ?? item.durationMs, volume: mutation.volume ?? 1, speed: mutation.speed ?? 1, completed: mutation.type === 'finish' });
              snapshot.items = [...snapshot.items.filter((value: any) => value.mediaId !== mediaId), item];
              sessionStorage.setItem(key, JSON.stringify(snapshot));
            }
            return snapshot;
          }
          if (command === 'cmd_get_tagged_files') {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            const files = JSON.parse(sessionStorage.getItem('fixture-tag-files-' + state.owner) || 'null') ?? (controlledDesktopFiles ? state.remoteFiles : options.workspaceFiles ?? []);
            const matched = files.filter((file: any) => args.untagged ? !(file.tags ?? []).length : !args.tags.length || (args.matchAny ? args.tags.some((tag: string) => (file.tags ?? []).includes(tag)) : args.tags.every((tag: string) => (file.tags ?? []).includes(tag))));
            return { files: matched, count: matched.length, complete: true };
          }
          if (command === 'cmd_inspect_split_media') {
            const files = structuredClone(options.desktopFiles ?? []);
            const existing = files.find(file => file.split_media && (file.id === args.messageId || (file.split_media as any).parts.some((part: any) => part.message_id === args.messageId)));
            if (existing) return existing;
            const source = files.find(file => file.id === args.messageId);
            if (!source) throw 'SPLIT_PART_MISSING';
            if (args.messageIds?.length > 1 && files.every(file => !/ - \d+ of \d+\./.test(String(file.name)))) {
              const members = args.messageIds.map((id: number) => files.find(file => file.id === id));
              if (members.some((file: any) => !file)) throw 'SPLIT_PART_MISSING';
              return { ...members[0], size: members.reduce((sum: number, file: any) => sum + Number(file.size), 0), split_media: { kind: 'video', parts: members.map((file: any, index: number) => ({ message_id: file.id, part_index: index + 1, size: file.size, name: file.name })), caption_message_id: members[0].id, is_legacy_ungrouped: true } };
            }
            const stem = String(source.name).replace(/ - \d+ of \d+\.mp4$/, '');
            const members = files.filter(file => String(file.name).startsWith(stem + ' - ')).sort((first, second) => String(first.name).localeCompare(String(second.name)));
            const parts = members.map((file, index) => ({ message_id: file.id, part_index: index + 1, size: file.size, name: file.name }));
            return { ...members[0], name: stem + '.mp4', size: members.reduce((total, file) => total + Number(file.size), 0), part_count: parts.length, split_media: { kind: 'video', parts, caption_message_id: members[0].id, is_legacy_ungrouped: true } };
          }
          if (command === 'cmd_merge_legacy_split_video' || command === 'cmd_group_split_media') return args.messageId;
          if (options.exerciseFolderMutations && ['cmd_create_folder', 'cmd_rename_folder', 'cmd_delete_folder', 'cmd_scan_folders', 'cmd_get_enriched_folders'].includes(command)) {
            if (args.ownerId != null && args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            const key = 'fixture-telegram-folders-' + state.owner;
            const remote: { id: number; name: string }[] = JSON.parse(sessionStorage.getItem(key) ?? '[{"id":9,"name":"Photos"}]');
            if (command === 'cmd_get_enriched_folders') return remote;
            if (!state.folderServiceOnline) throw new Error('[FOLDER_OFFLINE] Telegram is disconnected');
            if (command === 'cmd_scan_folders') return remote;
            const created = { id: 10, name: args.name };
            const next = command === 'cmd_create_folder' ? [...remote, created]
              : command === 'cmd_rename_folder' ? remote.map(f => f.id === args.folderId ? { ...f, name: args.newName } : f)
                : remote.filter(f => f.id !== args.folderId);
            sessionStorage.setItem(key, JSON.stringify(next));
            return command === 'cmd_create_folder' ? created : true;
          }
          if (command === 'cmd_get_enriched_folders' || command === 'cmd_scan_folders') return options.desktopFolders ?? [{ id: 9, name: 'Photos', file_count: 1 }];
          // Folder Sync: settings and mappings are kept by this fixture; the
          // plan a preview returns is a stand-in for the native planner.
          if (command === 'cmd_get_sync_settings') return state.sync.settings;
          if (command === 'cmd_set_sync_scanner') { state.sync.settings = { ...state.sync.settings, scanner: args.scanner }; return state.sync.settings; }
          if (command === 'cmd_get_sync_pairs') return state.sync.pairs;
          if (command === 'cmd_get_sync_status') return state.syncStatus ?? { enabled: state.sync.settings.enabled, running: false, activePairs: 0, pendingOps: 0, conflicts: 0, lastError: null, pairs: [] };
          if (command === 'plugin:dialog|save') { if (state.holdSaveDialog) await new Promise<void>(resolve => heldSaveDialogs.push(resolve)); return '/synthetic/Downloads/photo.jpg'; }
          if (command === 'plugin:dialog|open') { if (options.splitStorage && args.options?.directory) return options.splitStorage.pickedDirectory ?? null; if (options.localPlayer && !args.options?.directory) return options.localPlayer.pickedExecutable ?? null; return options.pickedUploadPaths ?? '/synthetic/Library'; }
          if (command === 'cmd_preview_sync_pair') return {
            request: args.request, generatedAt: 1_790_000_000, reviewToken: 'fixture-review-token', accountOwner: args.ownerId, localFiles: 2, remoteFiles: 2,
            counts: { uploads: 0, downloads: 0, deleteLocal: 0, deleteRemote: 0, conflicts: args.request.preferences.adoptMatchingFiles ? 0 : 2, skipped: args.request.preferences.adoptMatchingFiles ? 2 : 0 },
            operations: [], pauseReasons: [], warnings: [],
          };
          if (command === 'cmd_add_sync_pair') {
            const pair = { id: state.sync.pairs.length + 1, localPath: args.localPath, channelId: args.channelId, folderKey: String(args.channelId), label: args.label ?? null, syncDirection: args.syncDirection, isActive: args.isActive, createdAt: 1_790_000_000, accountOwner: args.ownerId, preferences: args.preferences };
            state.sync.pairs.push(pair);
            return pair;
          }
          if (command === 'cmd_get_cached_files' && controlledDesktopFiles) return state.remoteFiles.filter((file: any) => file.folder_id === args.folderId);
          if (['cmd_get_groups', 'cmd_get_cached_files', 'cmd_get_sync_jobs', 'cmd_list_shares', 'cmd_list_cached_files'].includes(command)) return [];
          if (options.protectedAlias) {
            if (command === 'cmd_get_file_activity') return [{
              ...file(71, null), type: 'file', mime_type: 'text/plain', file_ext: 'txt',
              name: state.vaultLocked ? 'Protected file.tdenc' : alias,
              encryption_state: state.vaultLocked ? 'encrypted_locked' : 'encrypted_unlocked',
            }];
            if (command === 'cmd_rename_file') {
              if (state.vaultLocked) throw new Error('VAULT_LOCKED');
              alias = args.newName;
              if (aliasControl.hold) await aliasGate;
              return;
            }
          }
          if (command === 'cmd_get_file_activity') return controlledDesktopFiles ? options.tagDirectorySize === undefined ? state.remoteFiles : state.remoteFiles.slice(0, args.limit ?? 250) : [file(42, 9)];
          if (command === 'cmd_delete_file' && controlledDesktopFiles) {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            state.remoteFiles = state.remoteFiles.filter((file: any) => file.folder_id !== args.folderId || file.id !== args.messageId);
            return;
          }
          if (command === 'cmd_move_files' && controlledDesktopFiles) {
            if (holdMove) {
              holdMove = false;
              await new Promise<void>(resolve => { releaseMove = resolve; });
            }
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            if (failMoveFrom !== undefined && args.sourceFolderId === failMoveFrom) {
              failMoveFrom = undefined;
              throw new Error('Controlled move failure');
            }
            let nextId = Math.max(0, ...state.remoteFiles.map((file: any) => file.id));
            state.remoteFiles = state.remoteFiles.map((file: any) => {
              if (file.folder_id !== args.sourceFolderId || !args.messageIds.includes(file.id)) return file;
              const id = ++nextId;
              return { ...file, id, folder_id: args.targetFolderId, key: (args.targetFolderId ?? 'saved') + ':' + id };
            });
            return true;
          }
          if (command === 'cmd_touch_file_inventory') return state.inventoryPresent;
          if (command === 'cmd_get_files') {
            state.inventoryPresent = true;
            if (state.inventoryBuilding > 0) { state.inventoryBuilding--; throw new Error('INVENTORY_BUILDING: Reconciliation continues'); }
            if (state.inventoryFailure) throw new Error('INVENTORY_STALE: Verification failed');
            const owner = args.ownerId;
            if (state.protectedInterrupted && !state.vaultLocked) {
              state.emit('folder-load-chunk', { ownerId: owner, folderId: args.folderId, requestId: args.requestId,
                files: [{ ...file(99, args.folderId, owner), name: 'Private decrypted inventory name.pdf', encryption_state: 'encrypted_unlocked' }] });
              await fileGate;
              throw new Error('VAULT_LOCKED: Publication revoked');
            }
            if (state.holdFiles && owner === '101') await fileGate;
            if (accountControl.holdFilesB && owner === '202') await filesGate;
            const files = controlledDesktopFiles ? structuredClone(state.remoteFiles.filter((item: any) => item.folder_id === args.folderId)) : [{ ...file(42, args.folderId, owner), ...(state.inventoryName ? { name: state.inventoryName } : {}) }, ...state.extraFiles.filter((item: any) => item.ownerId === owner && item.folder_id === args.folderId)];
            if (options.extraPhoto) files.push({...file(43,args.folderId,owner),name:'Holiday second photo.jpg'});
            if (options.rejectPdfStream) files.push({ ...file(78, args.folderId, owner), name: 'Unavailable.pdf', file_ext: 'pdf', mime_type: 'application/pdf', size: 200 * 1024 * 1024, type: 'document' });
            if (options.pdfBase64) files.push({ ...file(77, args.folderId, owner), name: options.multipleProfiles ? (owner === '101' ? 'secret-a.pdf' : 'work-b.pdf') : (options.pdfName ?? 'Fixture report.pdf'), mime_type: 'application/pdf', file_ext: 'pdf', type: 'document' });
            const result = { ownerId: owner, folderId: args.folderId, requestId: args.requestId, files };
            // The native metadata reader imports captions into its tag store and
            // publishes a separate precise tag-change event. Controlled override
            // changes stand in for that remote caption boundary; production-native
            // import/event publication is exercised by native E2E separately.
            const changedTagKeys: string[] = [];
            for (const [key, tags] of Object.entries(state.tagValues.overrides[owner] ?? {})) {
              if (!files.some((file: any) => (file.key ?? (file.folder_id ?? 'saved') + ':' + file.id) === key)) continue;
              const importedKey = owner + '/' + key;
              const value = JSON.stringify(tags);
              if (importedTagOverrides.get(importedKey) !== value) {
                importedTagOverrides.set(importedKey, value);
                changedTagKeys.push(key);
              }
            }
            if (changedTagKeys.length) state.emit('file-tag-values-changed', { ownerId: owner, keys: changedTagKeys });
            state.emit('folder-load-chunk', result);
            state.completedFileRequests.push({ ownerId: owner, requestId: args.requestId });
            return { ...result, complete: true };
          }
          if (command === 'cmd_get_display_preview' && options.heicBase64) {
            if (options.heicDecoderMissing) throw new Error('HEIC_PREVIEW_UNAVAILABLE');
            return `data:image/jpeg;base64,${options.heicJpegBase64}`;
          }
          if (command === 'cmd_get_preview' && options.heicBase64) return `data:image/heic;base64,${options.heicBase64}`;
          if (command === 'cmd_get_stream_info') {
            if (options.rejectPdfStream || (options.rejectFirstStream && streamAttempts++ === 0)) throw new Error('Fixture stream unavailable');
            if (options.holdStream) await streamGate;
            return { token: 'browser-fixture-token', base_url: `http://localhost:${options.streamingPort ?? 14201}`, operation_token: null };
          }
          if (command === 'cmd_media_hls_open') {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            if (!options.mediaHls) throw new Error('MEDIA_HLS_UNSUPPORTED_FIXTURE');
            const { sessionId, playlistUrl, durationSecs, partDurations } = options.mediaHls;
            return { session_id: sessionId, playlist_url: playlistUrl, duration_secs: durationSecs, part_durations: partDurations,
              part_offsets: partDurations.map((_, index) => partDurations.slice(0, index).reduce((sum, duration) => sum + duration, 0)) };
          }
          if (command === 'cmd_media_hls_close') return;
          if (options.transcode && command === 'cmd_get_transcode_capabilities') return { available: true, mode: 'hls', variants: [360, 480, 720, 1080].map(height => ({ label: height + 'p', height, available: true })) };
          if (options.transcode && command === 'cmd_prepare_transcoded_stream') {
            const jobId = 'fixture-transcode-' + ++transcode.nextId;
            transcode.jobs.push({ jobId, quality: args.quality, cancelled: false });
            const reply = (status: string) => ({ job_id: jobId, status, progress: status === 'ready' ? 1 : 0.1, playlist_url: status === 'ready' ? '/hls/' + jobId + '/index.m3u8' : null, error: status === 'error' ? 'Controlled transcode failure' : null });
            if (transcode.failPreparations > 0) { transcode.failPreparations--; return reply('error'); }
            if (transcode.holdPrepare) return new Promise(resolve => transcode.heldPreparations.push({ jobId, quality: args.quality, release: status => resolve(reply(status)) }));
            return reply(transcode.prepareStatus);
          }
          if (options.transcode && command === 'cmd_get_transcode_status') {
            const reply = (status: string) => ({ job_id: args.jobId, status, progress: status === 'ready' ? 1 : 0.25, playlist_url: status === 'ready' ? '/hls/' + args.jobId + '/index.m3u8' : null, error: status === 'error' ? 'Controlled transcode status failure' : null });
            if (transcode.holdStatus) return new Promise(resolve => transcode.heldStatuses.push({ jobId: args.jobId, release: status => resolve(reply(status)) }));
            return reply(transcode.status);
          }
          if (options.transcode && command === 'cmd_cancel_transcode') {
            const job = transcode.jobs.find(job => job.jobId === args.jobId);
            if (job) job.cancelled = true;
            return;
          }
          if (command === 'cmd_get_preview' && args.messageId === 78 && options.rejectPdfStream) return '/fixture/external.pdf';
          if (command === 'cmd_get_preview' && args.messageId === 77 && options.pdfBase64) return `data:application/pdf;base64,${options.pdfBase64}`;
          if (command === 'cmd_get_thumbnail' && options.video) {
            const owner = state.owner;
            const color = owner === '101' ? state.thumbnailVersion === 0 ? '#284b63' : '#bb8844' : '#994488';
            if (state.holdThumbnails && owner === '101') await thumbnailGate;
            return image.replace(encodeURIComponent('#284b63'), encodeURIComponent(color));
          }
          if (command === 'cmd_get_preview' || command === 'cmd_get_display_preview' || command === 'cmd_workspace_asset') return image;
          if (command === 'cmd_get_bandwidth') return { up_bytes: 0, down_bytes: 0, limit_bytes: state.weeklyQuota, period: 'weekly', date: '2026-09-28' };
          if (command === 'cmd_migrate_proxy_secret') {
            if (state.nativeProxyPassword && state.nativeProxyPassword !== args.password) throw 'proxy_legacy_password_requires_clear';
            state.nativeProxyPassword = args.password;
            return;
          }
          if (command === 'cmd_apply_proxy_settings') {
            if (state.proxySaveError) throw state.proxySaveError;
            if (args.req.password) state.nativeProxyPassword = args.req.password;
            state.activeProxy = { ...args.req };
            return 'Proxy settings applied';
          }
          if (command === 'cmd_clear_proxy_secret') {
            state.proxySaveError = '';
            state.nativeProxyPassword = '';
            return;
          }
          if (command === 'cmd_set_weekly_quota') { if (state.quotaSaveFails) throw new Error('Storage unavailable'); state.weeklyQuota = args.limitBytes; localStorage.setItem('desktop-e2e-weekly-quota', String(args.limitBytes)); return { up_bytes: 0, down_bytes: 0, limit_bytes: state.weeklyQuota, period: 'weekly', date: '2026-09-28' }; }
          if (command === 'cmd_get_storage_insight') return { files: [file(80, 1)], scanned_count: 1200, duplicate_groups: 0, complete: false };
          if (command === 'cmd_logout') {
            if (state.logoutFails) throw new Error('Private native diagnostic');
            return { signed_out: true, remote_session_revoked: !state.remoteSignOutUnconfirmed };
          }
          if (command === 'cmd_get_encryption_capabilities') return { contract_version: 2, availability: 'ready', vault: true, per_file: true, core_available:options.encryptionReady ?? false, features:{upload:true,read:true,per_file_passphrase:true,recovery:true,share:true,migration:false},readable_formats:[2],writable_formats:[2],supported_suites:[1],blockers:[],vault_backend:'persistent_file',mode_alpha:false,upload_enabled:true,read_enabled:true,share_enabled:true,migration_enabled:false,envelope_version:2,app_version:'fixture',backend_build_id:'fixture' };
          if (command === 'cmd_get_vault_status') return { exists: state.vaultExists, is_unlocked: state.vaultExists && !state.vaultLocked, session_id:state.vaultExists && !state.vaultLocked ? 123 : null,has_recovery:state.vaultExists,created_at:null,vault_id:state.vaultExists && !state.vaultLocked ? 'fixture-vault' : null };
          if (command === 'cmd_get_crypto_inventory') return {entries:[],total_files:0,total_ciphertext_bytes:0,vault_exists:state.vaultExists,experimental_format_quarantined:false};
          if (command === 'cmd_create_vault' || command === 'cmd_unlock_vault' || command === 'cmd_import_vault_recovery') {state.vaultExists=true;state.vaultLocked=false;return 123;}
          if (command === 'cmd_lock_vault') {state.vaultLocked=true;return;}
          if (command === 'cmd_export_vault_recovery') return 'controlled-recovery-bundle';
          if (command === 'cmd_verify_vault_recovery') return {matches_vault:true,missing_profiles:0,complete:true};
          if (command === 'cmd_get_encryption_settings' || command === 'cmd_update_encryption_settings') return args.settings ?? { default_mode: 'none' };
          if (command === 'cmd_get_file_encryption_info') return { state: 'plain', protection_mode: 'none' };
          if (command === 'cmd_transfer_list') return state.jobs;
          if (command === 'cmd_transfer_remove') {
            const job = state.jobs.find(item => item.id === args.id && item.ownerId === args.ownerId);
            if (!job || !['completed', 'failed', 'cancelled'].includes(job.status) || job.persistencePending) return false;
            state.jobs = state.jobs.filter(item => item.id !== args.id);
            state.emit('transfer-removed', args.id);
            return true;
          }
          if (command === 'cmd_transfer_activity') {
            const jobs = (options.activityJobs ?? []).filter(job => job.ownerId === args.ownerId);
            return { ownerId: args.ownerId, totalJobs: jobs.length, jobs: jobs.slice(0, 500), legacy: [] };
          }
          if (command === 'cmd_transfer_enqueue_many') {
            const jobs = args.requests.map((request: any, index: number) => ({
              ...request, status: 'paused', progress: 0, transferredBytes: 0, totalBytes: request.totalBytes ?? 0,
              speedBytesPerSec: 0, queuePosition: state.jobs.length + index, revision: 1, createdAt: Date.now(), updatedAt: Date.now(),
            }));
            state.jobs.push(...jobs);
            return jobs;
          }
          if (options.populatedTransfers && /^cmd_transfer_(pause|resume|cancel|retry)(_all)?$/.test(command)) {
            const action=command.split('_')[2];
            const targets=state.jobs.filter(job=>job.ownerId===args.ownerId && (args.id ? job.id===args.id : job.direction===args.direction) && (
              action==='pause' ? ['pending','uploading','downloading','encrypting','decrypting','verifying','waiting_for_network','cooldown'].includes(job.status) :
              action==='resume' ? job.status==='paused' : action==='cancel' ? !['completed','failed','cancelled'].includes(job.status) : ['failed','cancelled','waiting_for_unlock'].includes(job.status)
            ));
            for(const job of targets) {job.status=action==='pause'?'paused':action==='cancel'?'cancelled':job.direction==='upload'?'uploading':'downloading';if(action==='retry')job.error=undefined;job.revision++;state.emit('transfer-upserted',{...job});}
            return args.id ? targets[0] : targets;
          }
          if (options.populatedTransfers && command === 'cmd_transfer_clear_terminal') {
            const ids=state.jobs.filter(job=>!job.persistencePending && job.direction===args.direction && job.ownerId===args.ownerId && (job.status==='completed' || args.includeFailedAndCancelled && ['failed','cancelled'].includes(job.status))).map(job=>job.id);
            state.jobs=state.jobs.filter(job=>!ids.includes(job.id));for(const id of ids)state.emit('transfer-removed',id);return ids;
          }
          if (command === 'cmd_get_api_settings') return { enabled: options.networkEnabled ?? false, running: options.networkEnabled ?? false, port: 14201,key_set:true,last_error:null };
          if (command === 'cmd_get_webdav_settings') return structuredClone(webdav);
          if (command === 'cmd_update_webdav_settings') {
            Object.assign(webdav, { enabled: args.enabled, running: args.enabled, port: args.port, write_enabled: args.writeEnabled });
            if (args.exposeUnlockedEncrypted !== undefined) Object.assign(webdav, { expose_unlocked_encrypted: args.exposeUnlockedEncrypted });
            return structuredClone(webdav);
          }
          if (command === 'cmd_get_offline_cache_status') return { files: [], total_bytes: 0, max_bytes: 1_000_000_000 };
          if (command === 'cmd_media_split_temp_status') {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            if (state.splitTemporary.statusError) throw new Error('Private staging inspection failed');
            return structuredClone(state.splitTemporary.status);
          }
          if (command === 'cmd_media_split_storage_get') {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            if (state.splitStorage.getError) throw new Error('Private storage settings unavailable');
            return structuredClone(state.splitStorage.value);
          }
          if (command === 'cmd_media_split_storage_set') {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            if (state.splitStorage.holdSet) await new Promise<void>(release => { heldSplitStorage.push(release); });
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            if (state.splitStorage.setError) throw new Error('Private staging directory unavailable');
            if (!Number.isInteger(args.maxCacheGb) || args.maxCacheGb < 4 || args.maxCacheGb > 128 || !Number.isInteger(args.reserveGb) || args.reserveGb < 1 || args.reserveGb > 32) throw new Error('MEDIA_SPLIT_STORAGE_LIMIT_INVALID');
            state.splitStorage.value = { directory: args.directory === null ? 'C:/fixture/telegram-drive-staging' : args.directory === state.splitStorage.value.directory ? args.directory : args.directory + '/telegram-drive-staging', uses_system_temp: args.directory === null, max_cache_bytes: args.maxCacheGb * 1024 ** 3, reserve_bytes: args.reserveGb * 1024 ** 3 };
            localStorage.setItem('desktop-e2e-split-storage', JSON.stringify(state.splitStorage.value));
            state.splitTemporary.status.directory = state.splitStorage.value.directory;
            return structuredClone(state.splitStorage.value);
          }
          if (command === 'cmd_media_split_temp_clear') {
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            if (state.splitTemporary.holdClear) await new Promise<void>(release => { heldSplitClears.push(release); });
            if (args.ownerId !== state.owner) throw new Error('ACCOUNT_CHANGED');
            if (state.splitTemporary.clearError) throw new Error('Private staging cleanup failed');
            const result = structuredClone(state.splitTemporary.clearResult);
            state.splitTemporary.status.total_bytes = result.remaining_bytes;
            state.splitTemporary.status.reclaimable_bytes = Math.max(0, result.remaining_bytes - state.splitTemporary.status.retained_bytes);
            state.splitTemporary.status.entry_count = Math.max(0, state.splitTemporary.status.entry_count - result.removed_entries);
            state.splitTemporary.status.reclaimable_entries = Math.max(0, state.splitTemporary.status.reclaimable_entries - result.removed_entries);
            return result;
          }
          return null;
          } finally {
            if (options.persistTransfersAcrossReload) sessionStorage.setItem('desktop-e2e-native-transfers', JSON.stringify({ jobs: state.jobs, calls: state.calls }));
          }
        },
      },
    });
  }, options);
}

export async function nativeCalls(page: Page, command: string) {
  return page.evaluate(command => (window as any).__desktopTest.calls.filter((call: any) => call.command === command), command);
}

export async function openSettings(page: Page) {
  await page.getByRole('button', { name: 'Preferences', exact: true }).click();
  await page.getByRole('menu').getByRole('button', { name: 'Preferences', exact: true }).click();
}
