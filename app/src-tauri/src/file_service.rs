//! Account-scoped file business services shared by IPC, REST and WebDAV.
//! Authentication and response mapping remain at each application boundary.
mod downloads;
mod folders;
pub(crate) mod inventory;
mod mutations;
mod publication;
#[cfg(desktop)]
pub(crate) mod upload;

pub(crate) use downloads::{
    initialize_tdenc2_decryptor, initialize_tdenc2_decryptor_off_worker, probe_tdenc2_header,
    protection_mode_from_header, registry_record_from_header, resolve_remote_envelope,
    resolve_remote_envelope_with_probe, unwrap_slot_dek,
};
pub use folders::{create_folder_inner, delete_folder_inner, rename_folder_inner};
pub(crate) use mutations::{
    delete_original, forward, move_files, mutation_messages, verify_forwarded_messages, MoveFailure,
};
pub(crate) use publication::{index_publication, record_document};
