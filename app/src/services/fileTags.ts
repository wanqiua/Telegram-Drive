import { invoke } from '@tauri-apps/api/core';
import type { QueryClient } from '@tanstack/react-query';
import type { TelegramFile } from '../types';
import { sourceFolder } from './fileIdentity';

export interface CommonTag { name: string; color: string }
interface TagStatus { key: string; tags: string[]; status: string; error?: string; pending?: unknown }
export interface TagState { ownerId: string; common: CommonTag[]; files: TagStatus[] }
export type FileTagValues = Record<string, string[]>;
/** In-memory immutable batch snapshot; the native wire DTO remains FileTagValues. */
export interface FileTagLookup { get(key: string): string[] | undefined }

export function readTaggedFiles(ownerId: string, tags: string[], matchAny: boolean) {
  return invoke<{ files: TelegramFile[]; count: number; complete: boolean }>('cmd_get_tagged_files', {
    ownerId, tags: tags.filter(tag => tag !== '__untagged__'), matchAny, untagged: tags.includes('__untagged__'),
  });
}

interface TagRead {
  signal: AbortSignal;
  current: () => boolean;
  start: () => void;
  cancel: () => void;
}
// Query clients are replaced during account switches; native work outlives them.
const reader: { active: number; pending: TagRead[] } = { active: 0, pending: [] };
const cancelled = () => new DOMException('Tag read was cancelled', 'AbortError');

/** Hold the slot until native IPC actually settles, even after query cancellation. */
export function readFileTagBatch(ownerId: string, keys: string[], signal: AbortSignal, current: () => boolean): Promise<FileTagValues> {
  const queue = reader;
  const drain = () => {
    while (queue.active < 2 && queue.pending.length) {
      const next = queue.pending.shift()!;
      if (next.signal.aborted || !next.current()) next.cancel();
      else next.start();
    }
  };
  return new Promise((resolve, reject) => {
    const abort = () => {
      const at = queue.pending.indexOf(read);
      if (at >= 0) queue.pending.splice(at, 1);
      signal.removeEventListener('abort', abort);
      reject(cancelled());
    };
    const read: TagRead = {
      signal, current, cancel: abort,
      start: () => {
        queue.active++;
        void invoke<FileTagValues>('cmd_get_file_tag_values', { ownerId, keys }).then(values => {
          if (signal.aborted || !current()) reject(cancelled());
          else resolve(values);
        }, reject).finally(() => {
          signal.removeEventListener('abort', abort);
          queue.active--;
          drain();
        });
      },
    };
    if (signal.aborted || !current()) { reject(cancelled()); return; }
    signal.addEventListener('abort', abort, { once: true });
    queue.pending.push(read);
    drain();
  });
}

export function fileTagKey(file: TelegramFile, folder: number | null): string {
  return (sourceFolder(file, folder) ?? 'saved') + ':' + file.id;
}

const equalTags = (left: string[] | undefined, right: string[] | undefined) => left === right
  || Boolean(left && right && left.length === right.length && left.every((tag, at) => tag === right[at]));

export function projectFileTags(files: TelegramFile[], values: FileTagLookup, folder: number | null, cache: WeakMap<TelegramFile, TelegramFile>, previous: TelegramFile[]): TelegramFile[] {
  let unchanged = previous.length === files.length;
  let original = true;
  const projected = files.map((file, index) => {
    const tags = values.get(fileTagKey(file, folder)) ?? file.tags;
    const known = cache.get(file);
    const item = known && equalTags(known.tags, tags) ? known : equalTags(file.tags, tags) ? file : { ...file, tags };
    cache.set(file, item);
    if (item !== previous[index]) unchanged = false;
    if (item !== file) original = false;
    return item;
  });
  return unchanged ? previous : original ? files : projected;
}

function tagQueryFilter(ownerId: string, keys?: ReadonlySet<string>) {
  return {
    queryKey: ['file-tags-values', ownerId],
    predicate: (query: { queryKey: readonly unknown[] }) => !keys ||
      Array.isArray(query.queryKey[3]) && query.queryKey[3].some((key: string) => keys.has(key)),
  };
}

export async function invalidateFileTagValues(client: QueryClient, ownerId: string, keys: readonly string[]): Promise<void> {
  if (!keys.length) return;
  const filter = tagQueryFilter(ownerId, new Set(keys));
  await client.cancelQueries(filter);
  await client.invalidateQueries(filter);
}

/** Membership changes get new batch keys; unchanged inventory needs a fresh tag snapshot. */
export async function refreshFileTagInventory(client: QueryClient, ownerId: string, folder: number | null, previous: TelegramFile[] | undefined, files: TelegramFile[]): Promise<void> {
  if (!previous) return;
  const old = new Set(previous.filter(file => file.type !== 'folder').map(file => fileTagKey(file, folder)));
  const keys = new Set(files.filter(file => file.type !== 'folder').map(file => fileTagKey(file, folder)));
  // Caption changes have a separate precise event; member changes keep other batches warm.
  if (keys.size && old.size === keys.size && [...keys].every(key => old.has(key))) {
    await client.invalidateQueries(tagQueryFilter(ownerId, keys));
  }
}

export function normalizeTags(text: string): string[] {
  const tags = text.split(/[\s,，]+/u).map(value => value.trim().replace(/^#+/, '').normalize('NFC').toLowerCase()).filter(Boolean);
  if (tags.some(tag => [...tag].length > 40 || !/^[\p{L}\p{N}_]+$/u.test(tag) || tag.startsWith('tdsplit_'))) throw new Error('TAG_INVALID');
  return [...new Set(tags)];
}

export async function editFileTags(ownerId: string, files: TelegramFile[], tags: string[], remove: boolean, publish = true, allowProtected = false, folder: number | null = null): Promise<TagStatus[]> {
  const edits = files.map(file => ({
    key: (sourceFolder(file, folder) ?? 'saved') + ':' + file.id,
    add: remove ? [] : tags, remove: remove ? tags : [],
    sync: publish && ((file.encryption_state ?? 'plain') === 'plain' || allowProtected), allowProtected,
  }));
  return invoke<TagStatus[]>('cmd_edit_file_tags', { ownerId, edits });
}

export async function refreshFileTags(client: QueryClient, ownerId: string, results: TagStatus[] = [], affectedKeys?: readonly string[]): Promise<void> {
  const successful = results.filter(result => result.status !== 'failed');
  const keys = affectedKeys ? new Set(affectedKeys) : results.length ? new Set(successful.map(result => result.key)) : undefined;
  const filter = tagQueryFilter(ownerId, keys);
  if (!keys || keys.size) {
    // Cancel all matching memberships before publishing edits, including inactive old batches.
    await client.cancelQueries(filter);
    for (const query of client.getQueryCache().findAll(filter)) {
      const membership = query.queryKey[3];
      if (!Array.isArray(membership)) continue;
      const included = new Set(membership);
      const changes = successful.filter(result => included.has(result.key));
      if (changes.length) client.setQueryData<FileTagValues>(query.queryKey, values =>
        Object.assign({}, values, Object.fromEntries(changes.map(result => [result.key, result.tags]))));
    }
  }
  await Promise.all([
    client.invalidateQueries({ queryKey: ['file-tags', ownerId] }),
    !keys || keys.size ? client.invalidateQueries(filter) : Promise.resolve(),
    client.invalidateQueries({ queryKey: ['tagged-files', ownerId] }),
    client.invalidateQueries({ queryKey: ['workspace', ownerId] }),
  ]);
}
