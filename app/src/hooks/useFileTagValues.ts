import { useMemo } from 'react';
import { useQueries, type UseQueryResult } from '@tanstack/react-query';
import { readFileTagBatch, type FileTagValues, type FileTagLookup } from '../services/fileTags';
import { useActionScope } from './useActionScope';

type TagBatch = { keys: string[] };

/** A small immutable batch map avoids deep-sharing a growing 50k-key object. */
class TagSnapshot implements FileTagLookup {
  constructor(private readonly index: ReadonlyMap<string, TagBatch>, private readonly parts: ReadonlyMap<TagBatch, FileTagValues>) {}
  get(key: string) {
    const batch = this.index.get(key);
    return batch ? this.parts.get(batch)?.[key] : undefined;
  }
}

/** Retain existing groups when members change; only fill holes or append new batches. */
function stableBatches(keys: string[], previous: TagBatch[]): TagBatch[] {
  const wanted = new Set(keys);
  const retained = previous.map(batch => {
    const next = batch.keys.filter(key => wanted.delete(key));
    return next.length === batch.keys.length ? batch : { keys: next };
  });
  const added = [...wanted].sort();
  let at = 0;
  const batches: TagBatch[] = [];
  for (const batch of retained) {
    if (batch.keys.length < 500 && at < added.length) {
      const count = Math.min(500 - batch.keys.length, added.length - at);
      batches.push({ keys: [...batch.keys, ...added.slice(at, at + count)].sort() });
      at += count;
    } else if (batch.keys.length) batches.push(batch);
  }
  for (; at < added.length; at += 500) batches.push({ keys: added.slice(at, at + 500) });
  return batches;
}

export function useFileTagValues(ownerId: string | null, scope: string, keys: string[]): FileTagLookup {
  const capture = useActionScope(ownerId ? JSON.stringify([ownerId, scope]) : null);
  const groups = useMemo(() => ({ batches: [] as TagBatch[], retained: new Map<string, string[]>(), parts: new Map<TagBatch, FileTagValues>(),
    seen: new WeakMap<TagBatch, FileTagValues>(), index: new Map<string, TagBatch>(), snapshot: new TagSnapshot(new Map(), new Map()) }), [ownerId, scope]);
  const batches = useMemo(() => {
    groups.batches = stableBatches(keys, groups.batches);
    return groups.batches;
  }, [keys, groups]);
  const queries = useMemo(() => ownerId ? batches.map(batch => ({
    queryKey: ['file-tags-values', ownerId, scope, batch.keys] as const,
    queryFn: ({ signal }: { signal: AbortSignal }) => readFileTagBatch(ownerId, batch.keys, signal, capture()),
    staleTime: 5 * 60_000,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  })) : [], [batches, ownerId, scope, capture]);
  const combine = useMemo(() => {
    const currentKeys = new Set(keys);
    for (const key of groups.retained.keys()) if (!currentKeys.has(key)) groups.retained.delete(key);
    const currentBatches = new Set(batches);
    let membershipChanged = groups.index.size !== keys.length;
    for (const key of groups.parts.keys()) if (!currentBatches.has(key)) { groups.parts.delete(key); membershipChanged = true; }
    const index = new Map<string, TagBatch>();
    for (const batch of batches) {
      for (const key of batch.keys) { index.set(key, batch); if (groups.index.get(key) !== batch) membershipChanged = true; }
      if (!groups.parts.has(batch)) {
        const part: FileTagValues = {};
        for (const key of batch.keys) { const value = groups.retained.get(key); if (value !== undefined) part[key] = value; }
        groups.parts.set(batch, part);
        membershipChanged = true;
      }
    }
    if (membershipChanged) {
      groups.index = index;
      groups.snapshot = new TagSnapshot(index, new Map(groups.parts));
    }
    return (results: UseQueryResult<FileTagValues>[]) => {
      let changed = false;
      for (let at = 0; at < results.length; at++) {
        const data = results[at].data, batch = batches[at];
        if (!data || !batch || groups.seen.get(batch) === data) continue;
        groups.seen.set(batch, data);
        let next: FileTagValues | undefined;
        for (const key of Object.keys(data)) {
          if (groups.index.get(key) !== batch) continue;
          const previous = groups.retained.get(key), value = data[key];
          if (previous === value || previous && previous.length === value.length && previous.every((tag, index) => tag === value[index])) continue;
          groups.retained.set(key, value);
          next ??= { ...groups.parts.get(batch) };
          next[key] = value;
        }
        if (next) { groups.parts.set(batch, next); changed = true; }
      }
      // Only touched <=500-key parts are copied. Missing values retain known tags;
      // an explicit [] is still published immediately while other batches wait.
      if (changed) groups.snapshot = new TagSnapshot(groups.index, new Map(groups.parts));
      return groups.snapshot;
    };
  }, [keys, batches, groups]);
  return useQueries({ queries, combine });
}
