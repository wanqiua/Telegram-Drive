import { useEffect, useRef, useState, useCallback } from 'react';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import type { DesktopTransferJob, TransferDirection } from '../types/desktopTransfers';
import { listenToDesktopTransfers, listDesktopTransfers } from '../services/desktopTransferEngine';
import { useActionScope } from './useActionScope';
import i18n from '../i18n';

interface Item { id: string; ownerId?: string }
type OwnedJob = DesktopTransferJob & { ownerId: string };
interface Options<T extends Item> {
    ownerId: string | null;
    direction: TransferDirection;
    project: (job: DesktopTransferJob) => T;
    onTransition: (job: OwnedJob) => void;
}

/** Revisioned UI projection only. Native owns execution, scheduling and durable state. */
export function useDesktopTransferQueue<T extends Item>({ ownerId, direction, project, onTransition }: Options<T>) {
    const [items, setItems] = useState<T[]>([]);
    const revisions = useRef(new Map<string, number>());
    const statuses = useRef(new Map<string, string>());
    const projection = useRef(project);
    const transition = useRef(onTransition);
    projection.current = project;
    transition.current = onTransition;
    const capture = useActionScope(ownerId);

    useEffect(() => {
        setItems([]);
        revisions.current.clear();
        statuses.current.clear();
    }, [ownerId, direction]);

    useEffect(() => {
        if (!ownerId) return;
        const isCurrent = capture();
        let disposed = false;
        let unlisten: UnlistenFn | undefined;
        const accept = (job: DesktopTransferJob, notify = false) => {
            if (disposed || !isCurrent() || job.ownerId !== ownerId || job.direction !== direction) return;
            if (job.revision < (revisions.current.get(job.id) || 0)) return;
            const previous = statuses.current.get(job.id);
            revisions.current.set(job.id, job.revision);
            statuses.current.set(job.id, job.status);
            const item = projection.current(job);
            setItems(queue => queue.some(candidate => candidate.id === item.id)
                ? queue.map(candidate => candidate.id === item.id ? item : candidate)
                : [...queue, item]);
            if (notify && previous !== job.status) transition.current(job as OwnedJob);
        };
        void listenToDesktopTransfers(job => accept(job, true), id => {
            if (disposed || !isCurrent()) return;
            revisions.current.delete(id);
            statuses.current.delete(id);
            setItems(queue => queue.filter(item => item.id !== id));
        }).then(async listener => {
            if (disposed || !isCurrent()) { listener(); return; }
            unlisten = listener;
            const jobs = await listDesktopTransfers();
            jobs.forEach(job => accept(job));
        }).catch(error => {
            if (disposed || !isCurrent()) return;
            console.error('[Transfer] Could not attach to the desktop transfer engine:', error);
            toast.error(i18n.t('transfer_copy.queue_load_error'));
        });
        return () => { disposed = true; unlisten?.(); };
    }, [capture, ownerId, direction]);

    const acceptJobs = useCallback((jobs: DesktopTransferJob[]) => {
        const isCurrent = capture();
        setItems(previous => {
            if (!ownerId || !isCurrent()) return previous;
            const accepted = jobs.filter(job => job.ownerId === ownerId && job.direction === direction
                && job.revision >= (revisions.current.get(job.id) || 0));
            const incoming = new Map(accepted.map(job => [job.id, projection.current(job)]));
            const next = previous.map(item => incoming.get(item.id) || item);
            const known = new Set(previous.map(item => item.id));
            for (const job of accepted) {
                revisions.current.set(job.id, job.revision);
                // The eventual native event owns transition notification, matching legacy enqueue.
                if (!known.has(job.id)) next.push(projection.current(job));
            }
            return next;
        });
    }, [capture, ownerId, direction]);

    return { queue: items.filter(item => Boolean(ownerId) && item.ownerId === ownerId), acceptJobs };
}
