export const isWindowsFork = import.meta.env.VITE_WINDOWS_FORK === '1';
export const forkAppName = 'Drive for Telegram - Wanqiua';
export const appLogo = isWindowsFork ? '/fork-logo.svg' : '/logo.svg';
export const forkReleases = 'https://github.com/wanqiua/Telegram-Drive/releases';
export const forkRevision = import.meta.env.VITE_FORK_REVISION;
export const forkCommit = import.meta.env.VITE_FORK_COMMIT;
