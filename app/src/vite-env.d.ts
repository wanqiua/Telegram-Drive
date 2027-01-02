/// <reference types="vite/client" />

declare module 'virtual:connection-settings' {
  export const ConnectionSettings: import('react').ComponentType<{onClose: () => void; onApplied: () => void}>;
}

declare module 'virtual:telegram-drive-dashboard' {
  export const Dashboard: import('react').ComponentType<{
    onLogout: () => void;
  }>;
}

declare module 'virtual:telegram-drive-locale-keys' {
  const url: string | null;
  export default url;
}

declare module 'virtual:telegram-drive-bootstrap-copy' {
  const copy: Record<string, {title:string;loading:string;error:string;retry:string;dir:'rtl'|'ltr'}>;
  export default copy;
}
