import type { AccountProfile } from '../types/accounts';
export type { AccountProfile, ProfileStore } from '../types/accounts';

// Remove directional overrides, isolates and line controls. Keep natural
// RTL text; each displayed identity is isolated from its surrounding labels.
const clean = (value: string) => value.replace(/[\p{Bidi_Control}\p{Cc}\u2028\u2029]/gu, '').trim();

export function profileLabel(profile: AccountProfile): string {
    const name = clean(profile.display_name);
    const username = clean(profile.username ?? '').replace(/^@+/, '');
    return [name, username && '@' + username].filter(Boolean).join(' ') || String(profile.owner_id);
}
