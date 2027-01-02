//! A canceled caller signals an owned reaper instead of abandoning a writer.
use super::*;
use std::{future::Future, process::Stdio};

struct StopOnDrop(Option<oneshot::Sender<()>>);
impl StopOnDrop {
    fn stop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) async fn run<T, F, R>(
    command: &mut Command,
    cancel: &mut oneshot::Receiver<()>,
    account: &AccountGuard,
    reader: R,
) -> Result<T, String>
where
    T: Send + 'static,
    F: Future<Output = Result<T, String>> + Send + 'static,
    R: FnOnce(tokio::process::ChildStdout) -> F + Send + 'static,
{
    account.validate()?;
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::process_util::hide_console(command);
    let mut child = command
        .spawn()
        .map_err(|_| "MEDIA_SPLIT_TOOL_UNAVAILABLE: Install FFmpeg and FFprobe")?;
    let stdout = child.stdout.take().ok_or("MEDIA_SPLIT_PROCESS_FAILED")?;
    #[cfg(feature = "native-e2e")]
    if std::fs::read(account.root.join(".native-e2e-fixture"))
        .ok()
        .as_deref()
        == Some(b"telegram-drive-synthetic-e2e\n")
        && Path::new(command.as_std().get_program())
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("ffmpeg") || name.eq_ignore_ascii_case("ffmpeg.exe")
            })
    {
        if let Some(pid) = child.id() {
            let _ = crate::atomic_fs::write_private_atomic(
                &account.root.join(".media-split-ffmpeg-pid.json"),
                &serde_json::to_vec(&serde_json::json!({"pid":pid})).unwrap_or_default(),
            );
        }
    }
    let lease = ACTIVE_CACHE_LEASE.try_with(Clone::clone).ok();
    let reservation = ACTIVE_RESERVATION.try_with(Clone::clone).ok();
    let workspace = ACTIVE_WORKSPACE.try_with(Clone::clone).ok();
    let captured = account.clone();
    let (stop, mut stopped) = oneshot::channel();
    let mut stop = StopOnDrop(Some(stop));
    let mut task = tokio::spawn(async move {
        // These owners survive even if the parent future is directly aborted.
        let _lease = lease;
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(50));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let timeout = tokio::time::sleep(std::time::Duration::from_secs(1800));
        tokio::pin!(timeout);
        let parsed = reader(stdout);
        tokio::pin!(parsed);
        let parsed = loop {
            tokio::select! {
                biased;
                _ = &mut stopped => break Err("Transfer cancelled".into()),
                _ = captured.replaced() => break Err("ACCOUNT_CHANGED".into()),
                _ = &mut timeout => break Err("MEDIA_SPLIT_TIMEOUT".into()),
                _ = tick.tick() => {
                    if let (Some(reservation), Some(directory)) = (&reservation, &workspace) {
                        if let Err(error) = reservation.check_space(directory) { break Err(error); }
                    }
                },
                value = &mut parsed => break value,
            }
        };
        let value = match parsed {
            Ok(value) => value,
            Err(error) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(error);
            }
        };
        let status = tokio::select! {
            value = child.wait() => value.map_err(|error| error.to_string()),
            _ = &mut stopped => Err("Transfer cancelled".into()),
            _ = captured.replaced() => Err("ACCOUNT_CHANGED".into()),
        };
        let status = match status {
            Ok(status) => status,
            Err(error) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(error);
            }
        };
        if !status.success() {
            return Err(
                "MEDIA_SPLIT_FAILED: Cannot remux this source without losing streams".into(),
            );
        }
        captured.validate()?;
        Ok(value)
    });
    tokio::select! {
        result = &mut task => result.map_err(|error| error.to_string())?,
        _ = &mut *cancel => { stop.stop(); let _ = task.await; Err("Transfer cancelled".into()) },
        _ = account.replaced() => { stop.stop(); let _ = task.await; Err("ACCOUNT_CHANGED".into()) },
    }
}
