//! Bounded ordinary-media source reads; HTTP slicing, pacing and quota remain in server.
use crate::workspace::AccountGuard;
use actix_web::{error, web};
use futures::stream::{FuturesOrdered, StreamExt};
use std::{future::Future, sync::Arc, time::Duration};

const READ_BYTES: u64 = 524_288;
const REQUEST_QUANTUM: u64 = 4096;
const READ_AHEAD: usize = 3;
// All ordinary-media HTTP consumers share a bounded set of upstream requests.
// Each response also retains at most three 512 KiB windows; no tasks are spawned.
static UPSTREAM_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(6);
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(15);

async fn read_window<F, Fut>(
    read: &F,
    offset: u64,
    limit: i32,
    required: usize,
    account: &Option<AccountGuard>,
    timeout: Duration,
    trace: Option<&crate::server::media_trace::MediaTrace>,
) -> Result<web::Bytes, actix_web::Error>
where
    F: Fn(u64, i32) -> Fut,
    Fut: Future<Output = Result<web::Bytes, actix_web::Error>>,
{
    let work = async {
        if account
            .as_ref()
            .is_some_and(|account| account.validate().is_err())
        {
            if let Some(trace) = trace {
                trace.note_stage("account_changed");
            }
            return Err(error::ErrorNotFound(
                "The sharing account is no longer active",
            ));
        }
        let queued = std::time::Instant::now();
        let _permit = UPSTREAM_READS
            .acquire()
            .await
            .map_err(|_| error::ErrorServiceUnavailable("Media source admission unavailable"))?;
        let queue_wait = queued.elapsed();
        // Admission, HTTP-consumer backpressure and scheduled pacing are outside
        // this deadline. Only an already-admitted upstream byte read is timed.
        let started = std::time::Instant::now();
        let bytes = match tokio::time::timeout(timeout, read(offset, limit)).await {
            Ok(Ok(bytes)) => {
                if let Some(trace) = trace {
                    trace.record_read(queue_wait, started.elapsed());
                }
                bytes
            }
            Ok(Err(failure)) => {
                if let Some(trace) = trace {
                    trace.record_read(queue_wait, started.elapsed());
                    trace.note_stage("upstream_error");
                }
                return Err(failure);
            }
            Err(_) => {
                if let Some(trace) = trace {
                    trace.record_read(queue_wait, started.elapsed());
                    trace.note_stage("upstream_timeout");
                }
                return Err(error::ErrorGatewayTimeout("Media source made no progress"));
            }
        };
        if account
            .as_ref()
            .is_some_and(|account| account.validate().is_err())
        {
            if let Some(trace) = trace {
                trace.note_stage("account_changed");
            }
            return Err(error::ErrorNotFound(
                "The sharing account is no longer active",
            ));
        }
        if bytes.len() > limit as usize || bytes.len() < required {
            if let Some(trace) = trace {
                trace.note_stage("upstream_incomplete");
            }
            return Err(error::ErrorBadGateway(
                "Media source returned an incomplete or oversized block",
            ));
        }
        Ok(bytes)
    };
    if let Some(account) = account {
        tokio::select! {
            biased;
            _ = account.replaced() => Err(error::ErrorNotFound("The sharing account is no longer active")),
            result = work => result,
        }
    } else {
        work.await
    }
}

pub(crate) fn ordered_chunks<F, Fut>(
    start: u64,
    length: u64,
    account: Option<AccountGuard>,
    timeout: Duration,
    trace: Option<std::sync::Arc<crate::server::media_trace::MediaTrace>>,
    read: F,
) -> impl futures::Stream<Item = Result<web::Bytes, actix_web::Error>>
where
    F: Fn(u64, i32) -> Fut,
    Fut: Future<Output = Result<web::Bytes, actix_web::Error>>,
{
    async_stream::stream! {
        let mut offset = start / 524_288 * 524_288;
        let end = start.saturating_add(length);
        let mut pending = FuturesOrdered::new();
        loop {
            while pending.len() < READ_AHEAD && offset < end {
                let bytes = (end - offset).min(READ_BYTES);
                let limit = bytes.max(REQUEST_QUANTUM).next_power_of_two().min(READ_BYTES);
                pending.push_back(read_window(
                    &read,
                    offset,
                    limit as i32,
                    bytes as usize,
                    &account,
                    timeout,
                    trace.as_deref(),
                ));
                offset = offset.saturating_add(limit);
            }
            let next = pending.next();
            let invalidated = async {
                if let Some(account) = &account {
                    loop {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        if account.validate().is_err() { return; }
                    }
                } else { futures::future::pending::<()>().await; }
            };
            let result = tokio::select! {
                biased;
                _ = invalidated => {
                    if let Some(trace) = &trace {
                        trace.note_stage("account_changed");
                    }
                    yield Err(error::ErrorNotFound("The sharing account is no longer active")); return;
                }
                result = next => result,
            };
            let Some(result) = result else { break; };
            match result {
                Ok(bytes) if !bytes.is_empty() => yield Ok(bytes),
                Ok(_) => {
                    yield Err(error::ErrorBadGateway("Media source ended before the requested block")); return;
                }
                Err(error) => { yield Err(error); return; }
            }
        }
    }
}

pub(crate) fn telegram_chunks(
    client: &grammers_client::Client,
    media: &grammers_client::types::Media,
    start: u64,
    length: u64,
    account: Option<AccountGuard>,
    trace: Option<std::sync::Arc<crate::server::media_trace::MediaTrace>>,
) -> impl futures::Stream<Item = Result<web::Bytes, actix_web::Error>> + use<> {
    let client = client.clone();
    let media = Arc::new(media.clone());
    ordered_chunks(
        start,
        length,
        account,
        READ_TIMEOUT,
        trace,
        move |offset, limit| {
            let client = client.clone();
            let media = media.clone();
            async move {
                use grammers_client::types::Downloadable;
                if let Some(bytes) = media.to_data() {
                    let from = usize::try_from(offset)
                        .unwrap_or(usize::MAX)
                        .min(bytes.len());
                    let to = from.saturating_add(limit as usize).min(bytes.len());
                    return Ok(web::Bytes::from(bytes).slice(from..to));
                }
                let index = i32::try_from(offset / 4096)
                    .map_err(|_| error::ErrorBadGateway("Media offset is not representable"))?;
                let mut iterator = client
                    .iter_download(media.as_ref())
                    .chunk_size(4096)
                    .skip_chunks(index)
                    .chunk_size(limit);
                iterator
                    .next()
                    .await
                    .map(|bytes| bytes.map(web::Bytes::from).unwrap_or_default())
                    .map_err(error::ErrorBadGateway)
            }
        },
    )
}
