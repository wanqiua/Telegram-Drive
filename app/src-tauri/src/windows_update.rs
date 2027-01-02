//! Windows fork only. The renderer can approve a version, never a URL, digest or executable.
use crate::{transfer_engine::TransferEngine, vpn_optimizer::NetworkConfig};
use reqwest::{redirect::Policy, Client};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{path::Path, process::Stdio, sync::Arc, time::Duration};
use tauri::{Emitter, Manager, WebviewWindow};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const API: &str = "https://api.github.com/repos/wanqiua/Telegram-Drive";
const REPO: &str = "https://github.com/wanqiua/Telegram-Drive";
const MAX_PACKAGE: u64 = 128 * 1024 * 1024;
static INSTALL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    state: String,
    digest: Option<String>,
}

struct Update {
    version: String,
    filename: String,
    bytes: u64,
    sha256: String,
}

fn numbers(version: &str) -> Option<[u32; 4]> {
    let (base, revision) = version.split_once("-r")?;
    let mut parts = base.split('.');
    let result = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        revision.parse().ok()?,
    ];
    let [major, minor, patch, revision] = result;
    (revision > 0 && format!("{major}.{minor}.{patch}-r{revision}") == version).then_some(result)
}

fn client(network: &NetworkConfig) -> Result<Client, &'static str> {
    let mut builder = Client::builder()
        .no_proxy()
        .https_only(true)
        .user_agent("wanqiua-Telegram-Drive-Windows")
        .connect_timeout(Duration::from_secs(10))
        .redirect(Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() < 4
                && url.scheme() == "https"
                && url.port().is_none()
                && matches!(
                    url.host_str(),
                    Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
                )
            {
                attempt.follow()
            } else {
                attempt.error("Unexpected release redirect")
            }
        }));
    if network.is_proxy_active() {
        let proxy = network.effective_proxy_url().ok_or("proxy")?;
        builder = builder.proxy(reqwest::Proxy::all(proxy).map_err(|_| "proxy")?);
    }
    builder.build().map_err(|_| "network")
}

async fn latest(
    client: &Client,
    api: &str,
    current: &str,
    portable: bool,
) -> Result<Option<Update>, &'static str> {
    let installed = numbers(current).ok_or("version")?;
    let mut response = client
        .get(format!("{api}/releases?per_page=100"))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| "network")?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "network")? {
        if body.len() + chunk.len() > 8 * 1024 * 1024 {
            return Err("metadata");
        }
        body.extend_from_slice(&chunk);
    }
    let releases: Vec<Release> = serde_json::from_slice(&body).map_err(|_| "metadata")?;
    let (key, version, release) = releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let v = r.tag_name.strip_prefix("fork-windows-v")?;
            Some((numbers(v)?, v, r))
        })
        .max_by_key(|r| r.0)
        .ok_or("metadata")?;
    if key <= installed {
        return Ok(None);
    }
    let suffix = if portable {
        "portable.zip"
    } else {
        "setup.exe"
    };
    let filename = format!("Telegram-Drive_{version}_Windows-x64-{suffix}");
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == filename && a.state == "uploaded")
        .ok_or("package")?;
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("digest")?;
    if !(1..=MAX_PACKAGE).contains(&asset.size) {
        return Err("size");
    }
    Ok(Some(Update {
        version: version.into(),
        filename,
        bytes: asset.size,
        sha256: sha256.to_ascii_lowercase(),
    }))
}

impl Update {
    async fn download(
        &self,
        client: &Client,
        repo: &str,
        path: &Path,
        progress: impl Fn(u64),
    ) -> Result<(), &'static str> {
        let url = format!(
            "{repo}/releases/download/fork-windows-v{}/{}",
            self.version, self.filename
        );
        let mut response = client
            .get(url)
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| "network")?;
        let mut file = tokio::fs::File::create_new(path)
            .await
            .map_err(|_| "disk")?;
        let mut hash = Sha256::new();
        let mut received = 0;
        let mut last = 0;
        while let Some(chunk) = response.chunk().await.map_err(|_| "network")? {
            received += chunk.len() as u64;
            if received > self.bytes {
                return Err("size");
            }
            file.write_all(&chunk).await.map_err(|_| "disk")?;
            hash.update(&chunk);
            let percent = (received * 100 / self.bytes).min(99);
            if percent != last {
                progress(percent);
                last = percent;
            }
        }
        if received != self.bytes || format!("{:x}", hash.finalize()) != self.sha256 {
            return Err("digest");
        }
        file.flush().await.map_err(|_| "disk")?;
        file.sync_all().await.map_err(|_| "disk")?;
        progress(100);
        Ok(())
    }
}

fn distribution(window: &WebviewWindow) -> Result<(String, bool), &'static str> {
    if window.label() != "main" || option_env!("VITE_WINDOWS_FORK") != Some("1") {
        return Err("distribution");
    }
    let portable = match window.config().identifier.as_str() {
        "io.github.wanqiua.telegramdrive" => false,
        "io.github.wanqiua.telegramdrive.portable" => true,
        _ => return Err("distribution"),
    };
    let revision = option_env!("VITE_FORK_REVISION").ok_or("version")?;
    Ok((
        format!("{}-{revision}", env!("CARGO_PKG_VERSION")),
        portable,
    ))
}

#[tauri::command]
pub async fn cmd_check_windows_update(
    window: WebviewWindow,
) -> Result<Option<String>, &'static str> {
    let (current, portable) = distribution(&window)?;
    let http = client(&window.state::<Arc<NetworkConfig>>())?;
    Ok(latest(&http, API, &current, portable)
        .await?
        .map(|u| u.version))
}

async fn ensure_idle(window: &WebviewWindow) -> Result<(), &'static str> {
    if let Some(engine) = window.try_state::<Arc<TransferEngine>>() {
        if engine
            .snapshot()
            .await
            .iter()
            .any(|job| job.status.is_tray_active())
        {
            return Err("transfers");
        }
    }
    Ok(())
}

// Hold the parent open until the helper has verified the file and prepared rollback.
async fn handoff(window: &WebviewWindow, package: &Path, digest: &str) -> Result<(), &'static str> {
    let exe = std::env::current_exe().map_err(|_| "path")?;
    let system = std::env::var_os("SystemRoot").ok_or("path")?;
    let mut command = tokio::process::Command::new(
        Path::new(&system).join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    );
    crate::process_util::hide_console(&mut command);
    let mut child = command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("../windows/apply-update.ps1"),
        ])
        .env("DRIVE_PACKAGE", package)
        .env("DRIVE_DIGEST", digest)
        .env("DRIVE_APP", exe)
        .env("DRIVE_PARENT", std::process::id().to_string())
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| "helper")?;
    let mut ready = String::new();
    let mut output = BufReader::new(child.stdout.take().ok_or("helper")?);
    let result = tokio::time::timeout(Duration::from_secs(60), output.read_line(&mut ready)).await;
    if !matches!(result, Ok(Ok(_))) || ready.trim() != "READY" {
        let _ = child.kill().await;
        return Err("helper");
    }
    let engine = window.try_state::<Arc<TransferEngine>>();
    let _idle = match &engine {
        Some(engine) => Some(engine.lock_idle_for_update().await?),
        None => None,
    };
    child
        .stdin
        .take()
        .ok_or("helper")?
        .write_all(b"INSTALL\r\n")
        .await
        .map_err(|_| "helper")?;
    if let Some(engine) = &engine {
        engine.begin_shutdown();
    }
    Ok(())
}

#[tauri::command]
pub async fn cmd_install_windows_update(
    window: WebviewWindow,
    version: String,
) -> Result<(), &'static str> {
    let permit = INSTALL.try_acquire().map_err(|_| "busy")?;
    let (current, portable) = distribution(&window)?;
    ensure_idle(&window).await?;
    let http = client(&window.state::<Arc<NetworkConfig>>())?;
    // Re-query the repository on approval in case the release was withdrawn or superseded.
    let update = latest(&http, API, &current, portable)
        .await?
        .filter(|u| u.version == version)
        .ok_or("changed")?;
    let staging = std::env::temp_dir().join(format!("drive-update-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir(&staging).await.map_err(|_| "disk")?;
    let path = staging.join(&update.filename);
    let result = async {
        update
            .download(&http, REPO, &path, |percent| {
                let _ = window.emit("windows-update-progress", percent);
            })
            .await?;
        handoff(&window, &path, &update.sha256).await
    }
    .await;
    if let Err(error) = result {
        let _ = tokio::fs::remove_file(&path).await;
        let _ = tokio::fs::remove_dir(&staging).await;
        return Err(error);
    }
    // Keep duplicate requests out until the asynchronous graceful exit completes.
    permit.forget();
    crate::desktop_lifecycle::request_graceful_quit(window.app_handle(), 0);
    Ok(())
}

#[cfg(feature = "native-e2e")]
pub(crate) async fn fixture(
    root: &Path,
    request: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let port = request["port"].as_u64().ok_or("port")?;
    let origin = format!("http://127.0.0.1:{port}");
    let http = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let current = request["current"].as_str().ok_or("current")?;
    let portable = request["portable"].as_bool().ok_or("portable")?;
    let found = latest(&http, &origin, current, portable).await?;
    if let Some(version) = request["install"].as_str() {
        let update = found
            .as_ref()
            .filter(|u| u.version == version)
            .ok_or("changed")?;
        let path = root.join("update.part");
        update.download(&http, &origin, &path, |_| {}).await?;
        std::fs::rename(path, root.join("update.bin")).map_err(|e| e.to_string())?;
    }
    Ok(serde_json::json!(found.map(|u| u.version)))
}
