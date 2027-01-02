//! Reconstruct independently playable media groups from the remote listing and account inventory.
use crate::{file_tags::without_internal_markers, upload_publication, workspace::AccountGuard};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};

pub(crate) fn media_extension(path: &str) -> Option<String> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "mp3" | "m4a" | "aac" | "flac" | "ogg" | "wav"
    )
    .then_some(ext)
}

pub(crate) fn is_audio_ext(ext: &str) -> bool {
    matches!(ext, "mp3" | "m4a" | "aac" | "flac" | "ogg" | "wav")
}

pub(crate) const IDENTITY_KIND: &str = "media-split-identity-v1";
#[derive(Serialize, Deserialize)]
pub(crate) struct PublishedPart {
    pub(crate) message_id: i32,
    pub(crate) document_id: i64,
    pub(crate) part_index: usize,
    pub(crate) size: u64,
    pub(crate) transport_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) remote_name: Option<String>,
    pub(crate) grouped_id: i64,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct PublishedIdentity {
    pub(crate) original_name: String,
    pub(crate) parts: Vec<PublishedPart>,
    pub(crate) caption_message_id: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) published_caption_name: Option<String>,
    #[serde(default)]
    pub(crate) known_message_ids: Vec<i32>,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedSplitPart {
    pub stem: String,
    pub part_index: usize,
    pub total_parts: usize,
    pub ext: String,
    pub ext_lower: String,
}

pub(crate) fn parse_split_part_name(name: &str) -> Option<ParsedSplitPart> {
    let (base, ext) = name.rsplit_once('.')?;
    let ext_lower = ext.to_ascii_lowercase();
    if !matches!(
        ext_lower.as_str(),
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "mp3" | "m4a" | "aac" | "flac" | "ogg" | "wav"
    ) {
        return None;
    }
    let (stem, part_str, total_str) = if let Some((stem, suffix)) = base.rsplit_once(" - ") {
        let (part, total) = suffix.split_once(" of ")?;
        (stem, part, total)
    } else {
        let (prefix, total) = base.rsplit_once("_of_")?;
        let (stem, part) = prefix.rsplit_once('_')?;
        (stem, part, total)
    };
    if stem.trim().is_empty() {
        return None;
    }
    if part_str.len() < 3
        || total_str.len() < 3
        || !part_str.chars().all(|c| c.is_ascii_digit())
        || !total_str.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let part_index = part_str.parse::<usize>().ok()?;
    let total_parts = total_str.parse::<usize>().ok()?;
    if !(2..=128).contains(&total_parts) || part_index == 0 || part_index > total_parts {
        return None;
    }
    Some(ParsedSplitPart {
        stem: stem.to_string(),
        part_index,
        total_parts,
        ext: ext.to_string(),
        ext_lower,
    })
}

pub(crate) fn extract_tdsplit_tag(caption: &str) -> Option<String> {
    crate::file_tags::split_marker(caption)
}

pub(crate) fn clean_split_display_name(caption: &str, fallback: &str) -> String {
    let first_line = caption.lines().next().unwrap_or_default().trim();
    if first_line.is_empty() {
        return fallback.to_string();
    }
    let cleaned = without_internal_markers(first_line);
    if cleaned.is_empty()
        || (cleaned.starts_with('#') && media_extension(&cleaned).is_none())
        || parse_split_part_name(&cleaned).is_some()
    {
        fallback.to_string()
    } else {
        cleaned
    }
}

pub(crate) fn message_grouped_id(msg: &grammers_client::types::Message) -> Option<i64> {
    match &msg.raw {
        grammers_tl_types::enums::Message::Message(raw) => raw.grouped_id,
        _ => None,
    }
}

fn message_media_duration(msg: &grammers_client::types::Message) -> Option<f64> {
    let grammers_tl_types::enums::Message::Message(raw) = &msg.raw else {
        return None;
    };
    let Some(grammers_tl_types::enums::MessageMedia::Document(media)) = raw.media.as_ref() else {
        return None;
    };
    let Some(grammers_tl_types::enums::Document::Document(doc)) = media.document.as_ref() else {
        return None;
    };
    for attr in &doc.attributes {
        match attr {
            grammers_tl_types::enums::DocumentAttribute::Video(video) if video.duration > 0.0 => {
                return Some(video.duration);
            }
            grammers_tl_types::enums::DocumentAttribute::Audio(audio) if audio.duration > 0 => {
                return Some(f64::from(audio.duration));
            }
            _ => {}
        }
    }
    None
}

struct SplitCandidate {
    message_id: i32,
    grouped_id: Option<i64>,
    size: u64,
    duration_secs: Option<f64>,
    doc_name: String,
    caption: String,
    tdsplit_tag: Option<String>,
    parsed: ParsedSplitPart,
}

#[derive(Debug, Clone)]
pub(crate) struct SplitGroupPlan {
    pub primary_message_id: i32,
    pub display_name: String,
    pub total_size: u64,
    pub caption_text: String,
    pub metadata: crate::models::SplitMediaMetadata,
}

#[derive(Default)]
pub(crate) struct SplitGroupsPlan {
    pub primary_map: std::collections::HashMap<i32, SplitGroupPlan>,
    pub secondary_ids: std::collections::HashSet<i32>,
}

pub(crate) fn aggregate_cached_files(
    files: Vec<crate::models::FileMetadata>,
) -> Vec<crate::models::FileMetadata> {
    use std::collections::{HashMap, HashSet};
    let mut primary = HashMap::new();
    let mut secondary = HashSet::new();
    for file in &files {
        if let Some(split) = &file.split_media {
            for part in &split.parts {
                if i64::from(part.message_id) != file.id {
                    secondary.insert((file.folder_id, i64::from(part.message_id)));
                }
            }
        }
    }
    type CachedSplitKey = (Option<i64>, String, String, usize);
    type CachedSplitMember<'a> = (&'a crate::models::FileMetadata, ParsedSplitPart);
    let mut buckets: HashMap<CachedSplitKey, Vec<CachedSplitMember<'_>>> = HashMap::new();
    for file in &files {
        if file.split_media.is_some()
            || file.is_multipart
            || file.encryption_state != "plain"
            || secondary.contains(&(file.folder_id, file.id))
        {
            continue;
        }
        if let Some(parsed) = parse_split_part_name(&file.name) {
            buckets
                .entry((
                    file.folder_id,
                    parsed.stem.clone(),
                    parsed.ext_lower.clone(),
                    parsed.total_parts,
                ))
                .or_default()
                .push((file, parsed));
        }
    }
    for mut members in buckets.into_values() {
        members.sort_by_key(|(_, parsed)| parsed.part_index);
        let total = members[0].1.total_parts;
        if members.len() != total
            || members
                .iter()
                .enumerate()
                .any(|(index, (_, parsed))| parsed.part_index != index + 1)
        {
            continue;
        }
        let mut file = (*members[0].0).clone();
        let mut parts = Vec::with_capacity(total);
        for (member, parsed) in &members {
            let Ok(message_id) = i32::try_from(member.id) else {
                parts.clear();
                break;
            };
            parts.push(crate::models::SplitMediaPart {
                message_id,
                part_index: parsed.part_index,
                size: member.size,
                duration_secs: None,
                name: member.name.clone(),
            });
        }
        if parts.len() != total {
            continue;
        }
        file.name = format!("{}.{}", members[0].1.stem, members[0].1.ext);
        file.size = members.iter().map(|(member, _)| member.size).sum();
        file.is_favorite = members.iter().any(|(member, _)| member.is_favorite);
        file.is_pinned = members.iter().any(|(member, _)| member.is_pinned);
        file.part_count = Some(total);
        file.split_media = Some(crate::models::SplitMediaMetadata {
            kind: if is_audio_ext(&members[0].1.ext_lower) {
                "audio"
            } else {
                "video"
            }
            .into(),
            caption_message_id: parts[0].message_id,
            parts,
            total_duration_secs: None,
            grouped_id: None,
            is_legacy_ungrouped: true,
        });
        for (member, _) in members.iter().skip(1) {
            secondary.insert((member.folder_id, member.id));
        }
        primary.insert((file.folder_id, file.id), file);
    }
    files
        .into_iter()
        .filter_map(|file| {
            let key = (file.folder_id, file.id);
            if secondary.contains(&key) {
                None
            } else {
                Some(primary.remove(&key).unwrap_or(file))
            }
        })
        .collect()
}

pub(crate) fn cached_split_file(
    account: &AccountGuard,
    folder: Option<i64>,
    message: i32,
) -> Result<Option<crate::models::FileMetadata>, String> {
    account.validate()?;
    let store = crate::workspace::store::Store::open(&account.root, account.owner)?;
    let found = store.folder_files(folder)?.into_iter().find(|file| {
        file.split_media
            .as_ref()
            .is_some_and(|split| split.parts.iter().any(|part| part.message_id == message))
    });
    if let Some(file) = &found {
        account.commit(|| store.remember_local_file(file))?;
    }
    Ok(found)
}

fn account_identities(
    store: &crate::workspace::store::Store,
    folder: Option<i64>,
) -> Result<Vec<(String, i32, PublishedIdentity)>, String> {
    let prefix = folder
        .map(|folder| folder.to_string())
        .unwrap_or_else(|| "saved".into());
    let mut query = store
        .db
        .prepare("SELECT id,value FROM workspace_records WHERE kind=? AND id LIKE ? ORDER BY id")
        .map_err(|error| error.to_string())?;
    query
        .bind(
            &[
                sqlite::Value::String(IDENTITY_KIND.into()),
                sqlite::Value::String(format!("{prefix}:%")),
            ][..],
        )
        .map_err(|error| error.to_string())?;
    let mut identities = Vec::new();
    while query.next().map_err(|error| error.to_string())? == sqlite::State::Row {
        let key = query
            .read::<String, _>(0)
            .map_err(|error| error.to_string())?;
        let Some((scope, primary)) = crate::workspace::store::parse_file_key(&key) else {
            return Err("MEDIA_SPLIT_IDENTITY_INVALID".into());
        };
        if scope == folder {
            let value = query
                .read::<String, _>(1)
                .map_err(|error| error.to_string())?;
            let identity = serde_json::from_str(&value).map_err(|error| error.to_string())?;
            identities.push((key, primary, identity));
        }
    }
    Ok(identities)
}

pub(crate) fn plan_account_split_groups(
    rows: &[Arc<grammers_client::types::Message>],
    account: &AccountGuard,
    folder: Option<i64>,
) -> Result<SplitGroupsPlan, String> {
    let mut plan = plan_split_groups(rows);
    let messages: std::collections::HashMap<_, _> =
        rows.iter().map(|message| (message.id(), message)).collect();
    let store = crate::workspace::store::Store::open(&account.root, account.owner)?;
    let files = store.folder_files(folder)?;
    let mut identity_primaries = std::collections::HashSet::new();
    // Complete scans may remove hidden logical files. The independent account
    // receipt must keep enforcing identity even when no cached file remains.
    for (key, primary, mut identity) in account_identities(&store, folder)? {
        identity_primaries.insert(primary);
        let file = files.iter().find(|file| file.id == i64::from(primary));
        let cached_split = file.and_then(|file| file.split_media.as_ref());
        let mut unique_messages = std::collections::HashSet::new();
        let mut unique_documents = std::collections::HashSet::new();
        let total_size = identity
            .parts
            .iter()
            .try_fold(0u64, |total, part| total.checked_add(part.size));
        let valid = (2..=128).contains(&identity.parts.len())
            && total_size.is_some()
            && identity.caption_message_id == primary
            && identity
                .parts
                .first()
                .is_some_and(|part| part.message_id == primary)
            && (identity.known_message_ids.is_empty()
                || (identity.known_message_ids.len() == identity.parts.len()
                    && identity
                        .parts
                        .iter()
                        .all(|part| identity.known_message_ids.contains(&part.message_id))))
            && cached_split.is_none_or(|split| {
                identity.parts.len() == split.parts.len()
                    && identity.caption_message_id == split.caption_message_id
                    && identity.parts.iter().zip(&split.parts).enumerate().all(
                        |(index, (expected, part))| {
                            part.part_index == index + 1
                                && expected.message_id == part.message_id
                                && expected.size == part.size
                        },
                    )
            })
            && identity.parts.iter().enumerate().all(|(index, expected)| {
                expected.part_index == index + 1
                    && expected.message_id > 0
                    && expected.document_id > 0
                    && expected.size > 0
                    && unique_messages.insert(expected.message_id)
                    && unique_documents.insert(expected.document_id)
                    && messages.get(&expected.message_id).is_some_and(|message| {
                        crate::multipart::kind(message) == crate::multipart::Kind::Ordinary
                            && message_grouped_id(message) == Some(expected.grouped_id)
                            && upload_publication::document_ref_from_message(message).is_some_and(
                                |actual| {
                                    actual.id == expected.document_id
                                        && actual.size == expected.size
                                },
                            )
                    })
            });
        if !valid {
            let mut known: std::collections::HashSet<_> = identity
                .parts
                .iter()
                .map(|part| part.message_id)
                .chain(identity.known_message_ids.iter().copied())
                .chain(std::iter::once(primary))
                .collect();
            if let Some(split) = cached_split {
                known.extend(split.parts.iter().map(|part| part.message_id));
            }
            plan.primary_map.retain(|_, group| {
                !group
                    .metadata
                    .parts
                    .iter()
                    .any(|part| known.contains(&part.message_id))
            });
            if known.len() != identity.known_message_ids.len()
                || known
                    .iter()
                    .any(|id| !identity.known_message_ids.contains(id))
            {
                identity.known_message_ids = known.iter().copied().collect();
                identity.known_message_ids.sort_unstable();
                account.commit(|| store.put_record(IDENTITY_KIND, &key, &identity))?;
            }
            plan.secondary_ids
                .extend(known.into_iter().filter(|id| messages.contains_key(id)));
            continue;
        }
        if identity.known_message_ids.is_empty() {
            identity.known_message_ids =
                identity.parts.iter().map(|part| part.message_id).collect();
            account.commit(|| store.put_record(IDENTITY_KIND, &key, &identity))?;
        }
        for part in &identity.parts {
            if part.message_id != primary {
                plan.secondary_ids.insert(part.message_id);
            }
        }
        let caption_text = messages
            .get(&identity.caption_message_id)
            .map(|message| message.text().to_owned())
            .unwrap_or_default();
        let caption_name = clean_split_display_name(&caption_text, "");
        let fallback_name = file
            .map(|file| file.name.as_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(&identity.original_name);
        let display_name = if caption_name.is_empty() {
            fallback_name.to_owned()
        } else if identity
            .published_caption_name
            .as_ref()
            .is_some_and(|published| {
                published != &identity.original_name && published == &caption_name
            })
        {
            identity.original_name.clone()
        } else {
            caption_name
        };
        let split = cached_split
            .cloned()
            .unwrap_or_else(|| crate::models::SplitMediaMetadata {
                kind: if media_extension(&identity.original_name)
                    .is_some_and(|ext| is_audio_ext(&ext))
                {
                    "audio"
                } else {
                    "video"
                }
                .into(),
                parts: identity
                    .parts
                    .iter()
                    .map(|part| crate::models::SplitMediaPart {
                        message_id: part.message_id,
                        part_index: part.part_index,
                        size: part.size,
                        duration_secs: messages
                            .get(&part.message_id)
                            .and_then(|message| message_media_duration(message)),
                        name: part
                            .remote_name
                            .clone()
                            .unwrap_or_else(|| part.transport_name.clone()),
                    })
                    .collect(),
                total_duration_secs: None,
                grouped_id: None,
                caption_message_id: identity.caption_message_id,
                is_legacy_ungrouped: false,
            });
        plan.primary_map.insert(
            primary,
            SplitGroupPlan {
                primary_message_id: primary,
                display_name,
                total_size: total_size.unwrap_or_default(),
                caption_text,
                metadata: split,
            },
        );
    }
    for file in files {
        let Some(split) = file.split_media else {
            continue;
        };
        let Ok(primary) = i32::try_from(file.id) else {
            continue;
        };
        if identity_primaries.contains(&primary) {
            continue;
        }
        if plan.primary_map.contains_key(&primary) || plan.secondary_ids.contains(&primary) {
            continue;
        }
        let incomplete = split.parts.iter().any(|part| {
            messages.get(&part.message_id).is_none_or(|message| {
                crate::multipart::kind(message) != crate::multipart::Kind::Ordinary
                    || message.media().is_none_or(|media| {
                        !matches!(media, grammers_client::types::Media::Document(document)
                            if document.name() == part.name && document.size() as u64 == part.size)
                    })
            })
        });
        if incomplete {
            for part in &split.parts {
                if messages.contains_key(&part.message_id) {
                    plan.secondary_ids.insert(part.message_id);
                }
            }
            continue;
        }
        for part in &split.parts {
            if part.message_id != primary {
                plan.secondary_ids.insert(part.message_id);
            }
        }
        let caption_text = messages
            .get(&split.caption_message_id)
            .map(|message| message.text().to_string())
            .unwrap_or_default();
        plan.primary_map.insert(
            primary,
            SplitGroupPlan {
                primary_message_id: primary,
                display_name: file.name,
                total_size: file.size,
                caption_text,
                metadata: split,
            },
        );
    }
    account.validate()?;
    Ok(plan)
}

fn finalize_split_group(
    mut members: Vec<&SplitCandidate>,
    is_legacy_ungrouped: bool,
) -> Option<SplitGroupPlan> {
    if members.len() < 2 {
        return None;
    }
    members.sort_by_key(|candidate| candidate.parsed.part_index);
    let expected_total = members[0].parsed.total_parts;
    if members.len() != expected_total {
        return None;
    }
    for (idx, member) in members.iter().enumerate() {
        if member.parsed.part_index != idx + 1 || member.parsed.total_parts != expected_total {
            return None;
        }
    }
    let fallback_name = format!("{}.{}", members[0].parsed.stem, members[0].parsed.ext);
    let kind = if is_audio_ext(&members[0].parsed.ext_lower) {
        "audio".to_string()
    } else {
        "video".to_string()
    };
    let caption_carrier = members
        .iter()
        .find(|m| {
            !m.caption.trim().is_empty()
                && parse_split_part_name(m.caption.lines().next().unwrap_or_default().trim())
                    .is_none()
        })
        .or_else(|| members.iter().find(|m| !m.caption.trim().is_empty()))
        .copied()
        .unwrap_or(members[0]);
    let display_name = clean_split_display_name(&caption_carrier.caption, &fallback_name);
    let total_size = members.iter().map(|m| m.size).sum();
    let mut duration_sum = 0.0_f64;
    let mut has_duration = false;
    let parts = members
        .iter()
        .map(|m| {
            if let Some(d) = m.duration_secs {
                duration_sum += d;
                has_duration = true;
            }
            crate::models::SplitMediaPart {
                message_id: m.message_id,
                part_index: m.parsed.part_index,
                size: m.size,
                duration_secs: m.duration_secs,
                name: m.doc_name.clone(),
            }
        })
        .collect();
    let primary_message_id = members[0].message_id;
    let grouped_id = if is_legacy_ungrouped {
        None
    } else {
        members[0].grouped_id
    };
    Some(SplitGroupPlan {
        primary_message_id,
        display_name,
        total_size,
        caption_text: caption_carrier.caption.clone(),
        metadata: crate::models::SplitMediaMetadata {
            kind,
            parts,
            total_duration_secs: has_duration.then_some(duration_sum),
            grouped_id,
            caption_message_id: caption_carrier.message_id,
            is_legacy_ungrouped,
        },
    })
}

pub(crate) fn plan_split_groups(rows: &[Arc<grammers_client::types::Message>]) -> SplitGroupsPlan {
    use std::collections::{HashMap, HashSet};
    let mut candidates = Vec::new();
    for msg in rows {
        if crate::multipart::kind(msg) != crate::multipart::Kind::Ordinary {
            continue;
        }
        let Some(media) = msg.media() else {
            continue;
        };
        let grammers_client::types::Media::Document(doc) = &media else {
            continue;
        };
        let doc_name = doc.name().to_string();
        if doc_name.to_ascii_lowercase().ends_with(".tdenc") || msg.text() == "TDENC2" {
            continue;
        }
        let Some(parsed) = parse_split_part_name(&doc_name)
            .or_else(|| parse_split_part_name(msg.text().lines().next().unwrap_or_default().trim()))
            .or_else(|| {
                let grouped = message_grouped_id(msg)?;
                let normalized = |name: &str| {
                    name.replace('_', " ")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                };
                let mut matching = rows
                    .iter()
                    .filter(|other| {
                        other.id() != msg.id() && message_grouped_id(other) == Some(grouped)
                    })
                    .filter_map(|other| {
                        let grammers_client::types::Media::Document(document) = other.media()?
                        else {
                            return None;
                        };
                        let parsed = parse_split_part_name(document.name())?;
                        (parsed.part_index > 1
                            && normalized(&doc_name)
                                == normalized(&format!("{}.{}", parsed.stem, parsed.ext)))
                        .then_some(parsed)
                    });
                let mut inferred = matching.next()?;
                if matching.any(|other| {
                    other.stem != inferred.stem || other.total_parts != inferred.total_parts
                }) {
                    return None;
                }
                inferred.part_index = 1;
                Some(inferred)
            })
        else {
            continue;
        };
        let caption = msg.text().to_string();
        candidates.push(SplitCandidate {
            message_id: msg.id(),
            grouped_id: message_grouped_id(msg),
            size: crate::commands::utils::media_size(&media),
            duration_secs: message_media_duration(msg),
            doc_name,
            tdsplit_tag: extract_tdsplit_tag(&caption),
            caption,
            parsed,
        });
    }

    let mut plan = SplitGroupsPlan::default();
    let mut claimed = HashSet::<i32>::new();

    // Pass 1: Cross-batch grouped videos linked by #tdsplit_<id> tag (>10 parts).
    let mut by_grouped_id_tag: HashMap<i64, String> = HashMap::new();
    for c in &candidates {
        if let (Some(gid), Some(tag)) = (c.grouped_id, &c.tdsplit_tag) {
            by_grouped_id_tag.entry(gid).or_insert_with(|| tag.clone());
        }
    }
    let mut by_tag: HashMap<(String, String, String, usize), Vec<&SplitCandidate>> = HashMap::new();
    for c in &candidates {
        let effective_tag = c.tdsplit_tag.clone().or_else(|| {
            c.grouped_id
                .and_then(|gid| by_grouped_id_tag.get(&gid).cloned())
        });
        if let Some(tag) = effective_tag {
            by_tag
                .entry((
                    tag,
                    c.parsed.stem.clone(),
                    c.parsed.ext_lower.clone(),
                    c.parsed.total_parts,
                ))
                .or_default()
                .push(c);
        }
    }
    for members in by_tag.into_values() {
        if let Some(group) = finalize_split_group(members, false) {
            for part in &group.metadata.parts {
                claimed.insert(part.message_id);
                if part.message_id != group.primary_message_id {
                    plan.secondary_ids.insert(part.message_id);
                }
            }
            plan.primary_map.insert(group.primary_message_id, group);
        }
    }

    // Pass 2: Standard grouped videos (single Telegram Media Group with grouped_id).
    let mut by_group: HashMap<(i64, String, String, usize), Vec<&SplitCandidate>> = HashMap::new();
    for c in &candidates {
        if claimed.contains(&c.message_id) {
            continue;
        }
        if let Some(gid) = c.grouped_id {
            by_group
                .entry((
                    gid,
                    c.parsed.stem.clone(),
                    c.parsed.ext_lower.clone(),
                    c.parsed.total_parts,
                ))
                .or_default()
                .push(c);
        }
    }
    for members in by_group.into_values() {
        if let Some(group) = finalize_split_group(members, false) {
            for part in &group.metadata.parts {
                claimed.insert(part.message_id);
                if part.message_id != group.primary_message_id {
                    plan.secondary_ids.insert(part.message_id);
                }
            }
            plan.primary_map.insert(group.primary_message_id, group);
        }
    }

    let mut legacy_buckets: HashMap<(String, String, usize), Vec<&SplitCandidate>> = HashMap::new();
    for c in &candidates {
        if claimed.contains(&c.message_id) {
            continue;
        }
        legacy_buckets
            .entry((
                c.parsed.stem.clone(),
                c.parsed.ext_lower.clone(),
                c.parsed.total_parts,
            ))
            .or_default()
            .push(c);
    }
    for ((_, _, total_parts), bucket) in legacy_buckets {
        if bucket.len() < total_parts && bucket.len() > 1 {
            // An externally deleted segment invalidates the whole logical file.
            // Keep the remaining Telegram documents out of the library as
            // orphaned parts instead of exposing them as unrelated videos.
            for member in bucket {
                plan.secondary_ids.insert(member.message_id);
            }
            continue;
        }
        if bucket.len() != total_parts {
            continue;
        }
        if let Some(group) = finalize_split_group(bucket, true) {
            for part in &group.metadata.parts {
                if part.message_id != group.primary_message_id {
                    plan.secondary_ids.insert(part.message_id);
                }
            }
            plan.primary_map.insert(group.primary_message_id, group);
        }
    }

    plan
}
