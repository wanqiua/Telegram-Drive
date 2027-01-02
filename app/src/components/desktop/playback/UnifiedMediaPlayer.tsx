import { sanitizeDisplayName } from '../../../utils/displayName';
import { useUnifiedRuntime } from './unified/useUnifiedRuntime';
import { useSegmentTimeline } from './unified/useSegmentTimeline';
import { useUnifiedSession } from './unified/useUnifiedSession';
import { useUnifiedWindow } from './unified/useUnifiedWindow';
import { UnifiedPlayerHeader } from './unified/UnifiedPlayerHeader';
import { UnifiedPlayerStage } from './unified/UnifiedPlayerStage';
import { UnifiedPlayerControls } from './unified/UnifiedPlayerControls';
import type { UnifiedPlayerProps } from './unified/types';

/** Stable entry composes independent session, timeline, window and UI responsibilities. */
export function UnifiedMediaPlayer(props: UnifiedPlayerProps) {
    const runtime = useUnifiedRuntime();
    const segment = useSegmentTimeline(props, runtime);
    const session = useUnifiedSession(props, runtime, segment);
    const playerWindow = useUnifiedWindow(props, runtime, segment);
    return <div ref={runtime.shell} className="standalone-media-player" role="region" aria-label={sanitizeDisplayName(props.file.name)}
        data-chrome-visible={playerWindow.chromeVisible} data-playback-phase={runtime.phase} data-compatibility={runtime.compatibility}>
        <UnifiedPlayerHeader props={props} runtime={runtime} segment={segment} playerWindow={playerWindow} />
        <UnifiedPlayerStage props={props} runtime={runtime} segment={segment} session={session} playerWindow={playerWindow} />
        <UnifiedPlayerControls props={props} runtime={runtime} segment={segment} playerWindow={playerWindow} />
    </div>;
}
