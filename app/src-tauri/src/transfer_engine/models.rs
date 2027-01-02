//! models responsibilities of the durable transfer engine.
use super::*;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Upload,
    Download,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferKind {
    LocalUpload,
    UrlUpload,
    Download,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Pending,
    Paused,
    WaitingForNetwork,
    Cooldown,
    Downloading,
    Uploading,
    Encrypting,
    Decrypting,
    Verifying,
    WaitingForUnlock,
    Completed,
    Failed,
    Cancelled,
}

impl TransferStatus {
    pub(super) fn is_active(self) -> bool {
        matches!(
            self,
            Self::Downloading
                | Self::Uploading
                | Self::Encrypting
                | Self::Decrypting
                | Self::Verifying
        )
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn is_tray_active(self) -> bool {
        self.is_active() || self == Self::Pending
    }

    pub fn is_tray_waiting(self) -> bool {
        matches!(
            self,
            Self::WaitingForNetwork | Self::WaitingForUnlock | Self::Cooldown
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferErrorCategory {
    Network,
    RateLimit,
    Unlock,
    SourceMissing,
    Storage,
    Integrity,
    Account,
    Interrupted,
    Persistence,
    Cancelled,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferJob {
    pub id: String,
    #[serde(default)]
    pub owner_id: Option<String>,
    pub direction: TransferDirection,
    pub kind: TransferKind,
    pub status: TransferStatus,
    #[serde(default)]
    pub download_outcome: Option<DownloadOutcome>,
    pub path: Option<String>,
    pub url: Option<String>,
    pub folder_id: Option<i64>,
    pub message_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) publication_proof: Option<crate::upload_publication::PublicationProof>,
    // Stored in this job's existing SQLite claim transaction before the first send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) publication_random_id: Option<NonZeroI64>,
    #[serde(skip)]
    pub(crate) publication_replay: bool,
    #[serde(skip)]
    pub(super) strict_publication: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scheduled_post: Option<crate::scheduled_publication::PendingPost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) copy_intent: Option<crate::upload_publication::CopyIntent>,
    pub filename: String,
    pub save_path: Option<String>,
    #[serde(default)]
    pub collision_policy: DownloadCollisionPolicy,
    pub protection_mode: Option<String>,
    pub protect_metadata: Option<bool>,
    pub video_upload_mode: Option<String>,
    #[serde(default)]
    pub video_filename_caption: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_mode: Option<String>,
    pub temp_zip_path: Option<String>,
    pub progress: u8,
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub error: Option<String>,
    #[serde(default)]
    pub error_category: Option<TransferErrorCategory>,
    #[serde(default)]
    pub persistence_pending: bool,
    pub retry_at: Option<i64>,
    /// Automatic retries already spent on connection failures for this job.
    #[serde(default)]
    pub network_retries: u32,
    /// Set when another part of the application runs this transfer and waits
    /// for it. Such a transfer is never left to finish on its own: its owner
    /// removes it when it stops waiting, and any left by a crash are dropped
    /// at the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// For a Folder Sync upload, the file's path inside its mapped folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_path: Option<String>,
    pub queue_position: i64,
    pub revision: u64,
    pub created_at: i64,
    pub updated_at: i64,
}

impl TransferJob {
    pub(crate) fn apply_success(&mut self, response: &str) {
        if self.direction == TransferDirection::Upload {
            let Some(message_id) = response.parse::<i32>().ok().filter(|id| *id > 0) else {
                self.status = TransferStatus::Failed;
                self.error = Some("Telegram did not confirm the posted message. Retry this upload to reconcile it.".into());
                self.error_category = Some(TransferErrorCategory::Interrupted);
                self.retry_at = None;
                self.speed_bytes_per_sec = 0;
                return;
            };
            self.message_id = Some(message_id);
            self.scheduled_post = None;
        }
        self.status = TransferStatus::Completed;
        self.progress = 100;
        self.transferred_bytes = self.total_bytes.max(self.transferred_bytes);
        self.speed_bytes_per_sec = 0;
        self.error = None;
        self.retry_at = None;
        self.error_category = None;
        self.network_retries = 0;
        if self.direction == TransferDirection::Download {
            record_download_response(self, response);
        }
    }

    pub(super) fn queue_order(&self) -> (i64, i64, &str) {
        (self.queue_position, self.created_at, &self.id)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferEnqueueRequest {
    pub id: String,
    #[serde(default)]
    pub owner_id: Option<String>,
    pub direction: TransferDirection,
    pub kind: TransferKind,
    pub path: Option<String>,
    pub url: Option<String>,
    pub folder_id: Option<i64>,
    pub message_id: Option<i32>,
    pub filename: String,
    pub save_path: Option<String>,
    #[serde(default)]
    pub collision_policy: DownloadCollisionPolicy,
    pub protection_mode: Option<String>,
    pub prompt_token: Option<u64>,
    pub protect_metadata: Option<bool>,
    pub video_upload_mode: Option<String>,
    #[serde(default)]
    pub video_filename_caption: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_mode: Option<String>,
    pub temp_zip_path: Option<String>,
    pub total_bytes: Option<u64>,
    pub initial_status: Option<TransferStatus>,
    /// Preserve an imported cooldown without changing the durable queue format.
    #[serde(default)]
    pub retry_at: Option<i64>,
    /// Internal callers only; never read from a request made by the interface.
    #[serde(skip)]
    pub origin: Option<String>,
    #[serde(skip)]
    pub sync_path: Option<String>,
}

impl TransferEnqueueRequest {
    pub(super) fn validate(&self) -> Result<(), String> {
        crate::temp_artifacts::validate_transfer_id(&self.id)?;
        if !matches!(
            self.dedup_mode.as_deref(),
            None | Some("off" | "skip" | "instant_copy")
        ) {
            return Err("[POLICY_REJECTED] Unknown duplicate upload mode".into());
        }
        if self.filename.trim().is_empty() {
            return Err("Transfer filename is required".to_string());
        }
        match self.kind {
            TransferKind::LocalUpload if self.path.as_deref().unwrap_or("").is_empty() => {
                Err("A local upload requires a source path".to_string())
            }
            TransferKind::UrlUpload if self.url.as_deref().unwrap_or("").is_empty() => {
                Err("A URL upload requires a URL".to_string())
            }
            TransferKind::Download
                if self.message_id.is_none()
                    || self.save_path.as_deref().unwrap_or("").is_empty() =>
            {
                Err("A download requires a message and destination path".to_string())
            }
            TransferKind::Download if self.direction != TransferDirection::Download => {
                Err("Download jobs must use the download direction".to_string())
            }
            TransferKind::LocalUpload | TransferKind::UrlUpload
                if self.direction != TransferDirection::Upload =>
            {
                Err("Upload jobs must use the upload direction".to_string())
            }
            _ => Ok(()),
        }
    }
}

/// Failed-upload retry keeps the durable record and its single-use credential
/// handle together. Callers serialize mutations before entering this workflow.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryFailedUploadResult {
    pub job: TransferJob,
    pub retried: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct TransferLimits {
    pub(super) uploads: usize,
    pub(super) downloads: usize,
    pub(super) strict_upload_order: bool,
}

impl TransferLimits {
    pub(crate) fn load(root: &Path) -> Self {
        let defaults = Self {
            uploads: 6,
            downloads: 6,
            strict_upload_order: false,
        };
        let settings = match std::fs::read(root.join("settings.json")) {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .filter(serde_json::Value::is_object),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return defaults,
            Err(_) => None,
        };
        let Some(settings) = settings else {
            // Preserve ordering until the loaded UI settings can be applied.
            log::warn!("Could not read saved transfer settings; starting uploads in strict order");
            return Self {
                strict_upload_order: true,
                ..defaults
            };
        };
        let settings = settings.get("settings").unwrap_or(&settings);
        let limit = |key: &str, fallback| {
            settings[key]
                .as_u64()
                .map_or(fallback, |value| value.clamp(1, 32) as usize)
        };
        Self {
            uploads: limit("maxConcurrentUploads", defaults.uploads),
            downloads: limit("maxConcurrentDownloads", defaults.downloads),
            strict_upload_order: settings["strictUploadOrder"].as_bool().unwrap_or(false),
        }
    }

    pub(crate) fn update(&mut self, uploads: usize, downloads: usize, strict: Option<bool>) {
        self.uploads = uploads.clamp(1, 32);
        self.downloads = downloads.clamp(1, 32);
        if let Some(strict) = strict {
            self.strict_upload_order = strict;
        }
    }
}
