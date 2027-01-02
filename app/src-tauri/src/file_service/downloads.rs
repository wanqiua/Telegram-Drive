//! Document-bound envelope lookup and authenticated download/export credentials.
use crate::commands::utils::{map_error, media_size};
use crate::crypto::{
    envelope::{
        header::{EnvelopeHeader, KeySlotEntry},
        key_slot::KeySlotContext,
    },
    kdf, policy,
    registry::{EncryptedFileRecord, EncryptedFileState},
    secret::{SecretBytes, SecretKey},
};
use grammers_client::types::Media;
use sha2::{Digest, Sha256};

/// Resolve only the current account's current Telegram document. Legacy registry
/// rows have no owner/document identity and must never select cached metadata.
pub(crate) async fn resolve_remote_envelope(
    account: &crate::workspace::AccountGuard,
    client: &grammers_client::Client,
    folder_id: Option<i64>,
    message_id: i32,
    media: &Media,
    caption: &str,
) -> Result<Option<EncryptedFileRecord>, String> {
    crate::multipart::presentation::require_ordinary(media, caption)?;
    resolve_remote_envelope_with_probe(
        account,
        folder_id,
        message_id,
        media,
        caption,
        probe_tdenc2_header(account, client, media),
    )
    .await
}

pub(crate) fn protection_mode_from_header(header: &EnvelopeHeader) -> Result<&'static str, String> {
    let has_vault = header
        .key_slots
        .iter()
        .any(|slot| slot.kind == policy::SlotKind::Vault as u8);
    let has_passphrase = header
        .key_slots
        .iter()
        .any(|slot| slot.kind == policy::SlotKind::Passphrase as u8);
    match (has_vault, has_passphrase) {
        (true, true) => Ok("vault_and_passphrase"),
        (true, false) => Ok("vault"),
        (false, true) => Ok("passphrase"),
        (false, false) => Err("Encrypted file has no supported unlock slot".to_string()),
    }
}

pub(crate) fn registry_record_from_header(
    folder_id: Option<i64>,
    message_id: i32,
    remote_name: String,
    ciphertext_size: u64,
    header_bytes: Vec<u8>,
    reconciliation_state: &str,
) -> Result<EncryptedFileRecord, String> {
    let header = EnvelopeHeader::parse(&header_bytes).map_err(|error| error.to_string())?;
    let expected_size = crate::crypto::envelope::length::calculate_ciphertext_length(
        header.core.total_plaintext_length,
        header.core.chunk_size,
        header.core.header_length,
    )
    .map_err(|error| error.to_string())?;
    if expected_size != ciphertext_size {
        return Err("Encrypted envelope length does not match Telegram media size".to_string());
    }
    let protection_mode = protection_mode_from_header(&header)?.to_string();
    let header_sha256 = Sha256::digest(&header_bytes).to_vec();
    Ok(EncryptedFileRecord {
        folder_key: folder_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "home".to_string()),
        message_id,
        file_uuid: header.core.file_uuid.to_vec(),
        envelope_version: header.core.format_version,
        cipher_suite: header.core.cipher_suite,
        ciphertext_size,
        plaintext_size: Some(header.core.total_plaintext_length),
        remote_name,
        key_profile_id: Some(protection_mode.clone()),
        protection_mode,
        metadata_protected: header.core.encrypted_metadata_length > 0,
        header_blob: Some(header_bytes),
        header_sha256: Some(header_sha256),
        record_state: EncryptedFileState::Active,
        reconciliation_state: reconciliation_state.to_string(),
        created_at: crate::app_time::unix_seconds(),
        last_verified_at: None,
    })
}

pub(crate) async fn probe_tdenc2_header(
    account: &crate::workspace::AccountGuard,
    client: &grammers_client::Client,
    media: &Media,
) -> Result<Vec<u8>, String> {
    let mut download = client
        .iter_download(media)
        .chunk_size(policy::MAX_HEADER_LENGTH as i32);
    let mut probe = crate::workspace::envelope_cache::HeaderProbe::default();
    loop {
        account.validate()?;
        let chunk = download
            .next()
            .await
            .map_err(|e| map_error(&e))?
            .ok_or_else(|| "Encrypted envelope ended before its header was complete".to_string())?;
        account.validate()?;
        if let Some(header) = probe.push(&chunk)? {
            return Ok(header);
        }
    }
}

pub(crate) async fn resolve_remote_envelope_with_probe(
    account: &crate::workspace::AccountGuard,
    folder_id: Option<i64>,
    message_id: i32,
    media: &Media,
    caption: &str,
    probe: impl std::future::Future<Output = Result<Vec<u8>, String>>,
) -> Result<Option<EncryptedFileRecord>, String> {
    use crate::workspace::envelope_cache;
    account.validate()?;
    let Media::Document(document) = media else {
        return Ok(None);
    };
    if !envelope_cache::suspected_envelope(document.name(), caption) {
        return Ok(None);
    }
    let identity = envelope_cache::RemoteEnvelopeIdentity {
        owner: account.owner,
        folder: folder_id,
        message: message_id,
        document: document.id(),
        ciphertext_size: media_size(media),
    };
    let header = envelope_cache::resolve(account, &identity, probe).await?;
    registry_record_from_header(
        folder_id,
        message_id,
        document.name().to_string(),
        identity.ciphertext_size,
        header,
        "owner_document_bound",
    )
    .map(Some)
}

/// Open one key slot with the credential of its kind, if that was supplied.
pub(crate) fn unwrap_slot_dek(
    header: &EnvelopeHeader,
    slot: &KeySlotEntry,
    vault_key: Option<&SecretKey>,
    prompt_passphrase: Option<&SecretBytes>,
) -> Option<SecretKey> {
    use crate::crypto::envelope::key_slot::unwrap_dek;
    let wrapping_key = if slot.kind == policy::SlotKind::Vault as u8 {
        kdf::derive_file_wrapping_key(
            vault_key?,
            &header.core.file_uuid,
            &slot.salt,
            slot.kind,
            slot.slot_id,
        )
    } else if slot.kind == policy::SlotKind::Passphrase as u8 {
        kdf::derive_passphrase_key(
            prompt_passphrase?.expose(),
            &slot.salt,
            slot.argon2_memory_kib,
            slot.argon2_iterations,
            slot.argon2_parallelism,
        )
    } else {
        return None;
    }
    .ok()?;
    unwrap_dek(
        &KeySlotContext {
            file_uuid: &header.core.file_uuid,
            format_version: header.core.format_version,
        },
        slot,
        &wrapping_key,
    )
    .ok()
}

pub(crate) fn initialize_tdenc2_decryptor(
    header_bytes: &[u8],
    vault_key: Option<&SecretKey>,
    prompt_passphrase: Option<&SecretBytes>,
) -> Result<crate::crypto::envelope::decrypt_reader::DecryptReader, String> {
    initialize_tdenc2_decryptor_with_kind(header_bytes, vault_key, prompt_passphrase)
        .map(|(reader, _)| reader)
}

pub(crate) async fn initialize_tdenc2_decryptor_off_worker(
    header_bytes: &[u8],
    vault_key: Option<&SecretKey>,
    prompt_passphrase: Option<&SecretBytes>,
) -> Result<(crate::crypto::envelope::decrypt_reader::DecryptReader, bool), String> {
    if prompt_passphrase.is_none() {
        return initialize_tdenc2_decryptor_with_kind(header_bytes, vault_key, None);
    }
    let header = header_bytes.to_vec();
    let vault_key = vault_key.cloned();
    let passphrase = prompt_passphrase.cloned();
    kdf::blocking(move || {
        initialize_tdenc2_decryptor_with_kind(&header, vault_key.as_ref(), passphrase.as_ref())
    })
    .await?
}

fn initialize_tdenc2_decryptor_with_kind(
    header_bytes: &[u8],
    vault_key: Option<&SecretKey>,
    prompt_passphrase: Option<&SecretBytes>,
) -> Result<(crate::crypto::envelope::decrypt_reader::DecryptReader, bool), String> {
    use crate::crypto::envelope::decrypt_reader::DecryptReader;
    use crate::crypto::envelope::header::EnvelopeHeader;
    use crate::crypto::envelope::key_slot::unwrap_dek;

    let header = EnvelopeHeader::parse(header_bytes)
        .map_err(|error| format!("Failed to parse encrypted header: {}", error))?;
    let context = KeySlotContext {
        file_uuid: &header.core.file_uuid,
        format_version: header.core.format_version,
    };

    for slot in &header.key_slots {
        let wrapping_key = if slot.kind == policy::SlotKind::Vault as u8 {
            let Some(master_key) = vault_key else {
                continue;
            };
            kdf::derive_file_wrapping_key(
                master_key,
                &header.core.file_uuid,
                &slot.salt,
                slot.kind,
                slot.slot_id,
            )
        } else if slot.kind == policy::SlotKind::Passphrase as u8 {
            let Some(passphrase) = prompt_passphrase else {
                continue;
            };
            kdf::derive_passphrase_key(
                passphrase.expose(),
                &slot.salt,
                slot.argon2_memory_kib,
                slot.argon2_iterations,
                slot.argon2_parallelism,
            )
        } else {
            continue;
        };
        let Ok(wrapping_key) = wrapping_key else {
            continue;
        };
        let Ok(dek) = unwrap_dek(&context, slot, &wrapping_key) else {
            continue;
        };
        return DecryptReader::new(header_bytes, dek)
            .map(|reader| (reader, slot.kind == policy::SlotKind::Vault as u8))
            .map_err(|error| {
                format!(
                    "[WRONG_KEY_OR_CORRUPT] Failed to authenticate encrypted header: {}",
                    error
                )
            });
    }

    if header
        .key_slots
        .iter()
        .any(|slot| slot.kind == policy::SlotKind::Passphrase as u8)
        && prompt_passphrase.is_none()
        && !header
            .key_slots
            .iter()
            .any(|slot| slot.kind == policy::SlotKind::Vault as u8 && vault_key.is_some())
    {
        return Err("[KEY_REQUIRED] This file requires its file passphrase".to_string());
    }
    if header
        .key_slots
        .iter()
        .any(|slot| slot.kind == policy::SlotKind::Vault as u8)
        && vault_key.is_none()
        && !header.key_slots.iter().any(|slot| {
            slot.kind == policy::SlotKind::Passphrase as u8 && prompt_passphrase.is_some()
        })
    {
        return Err(crate::error_codes::tagged(
            crate::error_codes::VAULT_LOCKED,
            "Unlock the vault to decrypt this file",
        ));
    }
    Err("[WRONG_KEY_OR_CORRUPT] The supplied credential could not unlock this file".to_string())
}
