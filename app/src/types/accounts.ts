// The profile commands and account-switched event use the native field names.
// Session and vault paths are deliberately not part of this UI contract.
export interface AccountProfile {
    owner_id: number;
    display_name: string;
    username: string | null;
    api_id: number;
}

export interface ProfileStore {
    primary_owner: number | null;
    active_owner: number | null;
    profiles: AccountProfile[];
}
