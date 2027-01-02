//! Original source download, byte reservations and partial publication.
use super::*;

pub(super) fn bounded_source_prefix(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::with_capacity(2 * 1024 * 1024);
    std::fs::File::open(path)?
        .take(2 * 1024 * 1024)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

// ── TranscodeManager ────────────────────────────────────────────────────

pub(super) struct SourcePartial(PathBuf);
impl Drop for SourcePartial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Download the original MP4 file from Telegram to local cache.
/// Returns the total file size on success.
pub async fn cache_original(
    client: &grammers_client::Client,
    media: &Media,
    dest_path: &Path,
    cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    progress_callback: impl Fn(f32),
    account: &AccountGuard,
    transport: &TranscodeManager,
) -> Result<u64, String> {
    account.validate()?;
    let total_size = match media {
        Media::Document(d) => d.size() as u64,
        _ => return Err("Not a document".to_string()),
    };

    let mut reservation =
        crate::bandwidth::BandwidthReservation::download(transport.bandwidth.clone(), total_size)?;
    // Ensure parent directory exists
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create cache dir: {}", e))?;
    }

    let tmp_path = dest_path.with_extension("mp4.part");
    let _temporary = SourcePartial(tmp_path.clone());
    let mut file = tokio::fs::File::create(&tmp_path)
        .await
        .map_err(|e| format!("Failed to create cache file: {}", e))?;

    use tokio::io::AsyncWriteExt;

    let mut download_iter = client.iter_download(media);
    download_iter = download_iter.chunk_size(65536);
    let mut downloaded: u64 = 0;

    loop {
        tokio::select! {
            _ = async { loop { if account.validate().is_err() { break; } tokio::time::sleep(std::time::Duration::from_millis(200)).await; } } => return Err("ACCOUNT_CHANGED".into()),
            _ = &mut *cancel_rx => {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err("Cancelled".to_string());
            }
            result = download_iter.next() => {
                match result {
                    Ok(Some(chunk)) => {
                        tokio::select! {
                            result = transport.network.pacer.wait(
                                &transport.network,
                                crate::traffic::Direction::Download,
                                chunk.len(),
                                || account.validate(),
                            ) => result?,
                            _ = &mut *cancel_rx => return Err("Cancelled".into()),
                        }
                        account.validate()?;
                        if downloaded.saturating_add(chunk.len() as u64) > total_size { return Err("Incomplete download: source exceeded expected size".into()); }
                        file.write_all(&chunk).await.map_err(|e| format!("Write error: {}", e))?;
                        downloaded += chunk.len() as u64;
                        progress_callback(downloaded as f32 / total_size as f32);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tokio::fs::remove_file(&tmp_path).await;
                        return Err(format!("Download error: {}", e));
                    }
                }
            }
        }
    }

    file.flush()
        .await
        .map_err(|e| format!("Flush error: {}", e))?;
    drop(file);

    // Validate file size matches expected size
    let actual_size = tokio::fs::metadata(&tmp_path)
        .await
        .map_err(|e| format!("Metadata error: {}", e))?
        .len();

    if actual_size == 0 {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err("Downloaded zero bytes".to_string());
    }

    if actual_size != total_size {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(format!(
            "Incomplete download: expected {} bytes, received {} bytes",
            total_size, actual_size
        ));
    }

    account.validate()?;
    // Rename .part → .mp4
    tokio::fs::rename(&tmp_path, dest_path)
        .await
        .map_err(|e| format!("Rename error: {}", e))?;

    reservation.commit();
    log::info!(
        "Transcode: Cached original to {:?} ({} bytes)",
        dest_path,
        actual_size
    );
    Ok(actual_size)
}

// ── HLS Transcode (Phase 3) ─────────────────────────────────────────────
