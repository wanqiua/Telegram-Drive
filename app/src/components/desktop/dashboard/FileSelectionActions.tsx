import { Download, FolderInput, Share2, Trash2, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Button } from '../../ui';
import type { useFileSelection } from '../controllers/useFileSelection';

interface Props {
    selection: ReturnType<typeof useFileSelection>;
    compact: boolean;
}

export function FileSelectionActions({ selection, compact }: Props) {
    const { t } = useTranslation();
    const count = t('workspace.selected_count', { count: selection.selectedFiles.length });
    const actions = [
        { label: t('files.download'), icon: Download, run: selection.handleBulkDownload },
        { label: t('files.move_to'), icon: FolderInput, run: selection.handleOpenBulkMove },
        { label: t('files.share'), icon: Share2, run: selection.handleBulkShare },
        { label: t('files.clear_selection'), icon: X, run: selection.clearSelection, clear: true },
        { label: t('files.delete'), icon: Trash2, run: selection.handleBulkDelete, danger: true },
    ];

    return (
        <div role="group" aria-label={count} className={compact
            ? '@container col-start-2 col-end-[-1] flex min-w-0 items-center gap-1'
            : 'mt-2 flex flex-wrap items-center gap-2 rounded-control border border-app-accent/20 bg-app-selected/60 px-3 py-1.5'}>
            <span aria-live="polite" title={count} className="me-auto min-w-0 truncate text-ui font-semibold text-app-accent">{count}</span>
            {actions.map(({ label, icon: Icon, run, clear, danger }) => (
                <Button key={label} size="sm" title={label} aria-label={label} onClick={run}
                    variant={danger ? 'danger' : compact || clear ? 'ghost' : 'secondary'}
                    className={compact ? 'max-w-[20%] px-2 text-nowrap' : undefined}>
                    {(!clear || compact) && <Icon className="h-3.5 w-3.5 shrink-0" />}
                    <span className={compact ? 'hidden truncate @min-[36rem]:inline' : undefined}>{label}</span>
                </Button>
            ))}
        </div>
    );
}
