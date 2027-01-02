//! External players receive a revocable capability for selected ordinary media only.
use crate::workspace::AccountGuard;
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
struct Ticket {
    account: AccountGuard,
    folder: Option<i64>,
    messages: HashSet<i32>,
    issued: Instant,
    documents: Option<HashMap<i32, i64>>,
}
static TICKETS: LazyLock<Mutex<HashMap<String, Ticket>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Logical HLS sessions own a separate source capability. Opening a second
/// player must not replace the capability of an already-admitted remux job.
pub(crate) fn issue_internal(
    account: AccountGuard,
    folder: Option<i64>,
    messages: &[i32],
    documents: Option<HashMap<i32, i64>>,
) -> Result<String, String> {
    account.validate()?;
    if messages.is_empty() || messages.len() > 1000 || messages.iter().any(|id| *id <= 0) {
        return Err("Invalid media selection".into());
    }
    if documents.as_ref().is_some_and(|documents| {
        messages
            .iter()
            .any(|id| documents.get(id).is_none_or(|document| *document <= 0))
            || documents.len() != messages.len()
    }) {
        return Err("Invalid media document selection".into());
    }
    let token = uuid::Uuid::new_v4().simple().to_string();
    let mut tickets = TICKETS
        .lock()
        .map_err(|_| "Media authorization unavailable")?;
    tickets.retain(|_, ticket| {
        ticket.issued.elapsed() < Duration::from_secs(86400) && ticket.account.validate().is_ok()
    });
    if tickets.len() >= 8 {
        return Err("MEDIA_HLS_BUSY".into());
    }
    tickets.insert(
        token.clone(),
        Ticket {
            account,
            folder,
            messages: messages.iter().copied().collect(),
            issued: Instant::now(),
            documents,
        },
    );
    Ok(token)
}
pub(crate) fn accepts(token: &str, folder: Option<i64>, message: i32) -> bool {
    let Ok(mut tickets) = TICKETS.lock() else {
        return false;
    };
    tickets.retain(|_, ticket| {
        ticket.issued.elapsed() < Duration::from_secs(86400) && ticket.account.validate().is_ok()
    });
    tickets
        .get(token)
        .is_some_and(|ticket| ticket.folder == folder && ticket.messages.contains(&message))
}
pub(crate) fn revoke(token: &str) {
    if let Ok(mut tickets) = TICKETS.lock() {
        tickets.remove(token);
    }
}
pub(crate) fn active(token: &str) -> bool {
    TICKETS
        .lock()
        .ok()
        .and_then(|tickets| {
            tickets.get(token).map(|ticket| {
                ticket.account.validate().is_ok()
                    && ticket.issued.elapsed() < Duration::from_secs(86400)
            })
        })
        .unwrap_or(false)
}

pub(crate) fn revoke_scope(account: &AccountGuard, file_key: Option<&str>) {
    if let Ok(mut tickets) = TICKETS.lock() {
        tickets.retain(|_, ticket| {
            !(ticket.account.same_session(account)
                && file_key.is_none_or(|key| {
                    ticket.messages.iter().any(|message| {
                        key == format!(
                            "{}_{}_{}",
                            account.owner,
                            ticket.folder.unwrap_or(0),
                            message
                        )
                    })
                }))
        });
    }
}
/// Each resolved document must match the object captured at authorization.
pub(crate) fn matches_document(
    token: &str,
    folder: Option<i64>,
    message: i32,
    document: Option<i64>,
) -> bool {
    let matched = TICKETS
        .lock()
        .ok()
        .and_then(|tickets| {
            tickets.get(token).map(|ticket| {
                ticket.folder == folder
                    && ticket.messages.contains(&message)
                    && ticket.account.validate().is_ok()
                    && ticket
                        .documents
                        .as_ref()
                        .is_none_or(|documents| documents.get(&message).copied() == document)
            })
        })
        .unwrap_or(false);
    if !matched {
        revoke(token);
    }
    matched
}
#[cfg(feature = "native-e2e")]
pub(crate) fn ticket_count() -> usize {
    TICKETS.lock().map_or(0, |tickets| tickets.len())
}
