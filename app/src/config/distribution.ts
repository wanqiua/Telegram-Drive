export const isWindowsFork = import.meta.env.VITE_WINDOWS_FORK === '1';
export const forkAppName = 'Drive for Telegram - Wanqiua';
export const appLogo = isWindowsFork ? '/fork-logo.svg' : '/logo.svg';
export const repositoryUrl = isWindowsFork
  ? 'https://github.com/wanqiua/Telegram-Drive'
  : 'https://github.com/caamer20/Telegram-Drive';
