//! lifecycle responsibilities of the durable transfer engine.
use super::*;

pub(crate) fn reconcile_startup_upload_receipts<'a>(
    quota: &crate::bandwidth::BandwidthManager,
    jobs: impl Iterator<Item = &'a TransferJob>,
) {
    // Accounting is device-wide. Opening one profile must not erase
    // replay receipts for durable transfers in an unopened profile.
    let mut owners = std::collections::HashSet::new();
    let replayable: std::collections::HashSet<_> = jobs
        .inspect(|job| {
            if let Some(owner) = job.owner_id.as_deref() {
                owners.insert(owner);
            }
        })
        .filter(|job| {
            job.status != TransferStatus::Completed
                && !job
                    .scheduled_post
                    .is_some_and(|post| post.resources_finalized)
        })
        .filter_map(|job| {
            Some(format!(
                "{}:{}",
                job.owner_id.as_deref()?,
                job.publication_random_id?
            ))
        })
        .collect();
    quota.retain_upload_receipts(|publication| {
        publication
            .split_once(':')
            .is_some_and(|(owner, _)| !owners.contains(owner))
            || replayable.contains(publication)
    });
}

impl TransferEngine {
    pub fn initialize(app: AppHandle) -> Result<Arc<Self>, String> {
        let root = app
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?;
        Self::initialize_at(app, root)
    }

    pub(crate) fn initialize_at(app: AppHandle, root: PathBuf) -> Result<Arc<Self>, String> {
        let limits = TransferLimits::load(&root);
        let database_path = crate::profiles::active_data_dir(&root)?.join("transfers.db");
        let (store, loaded_jobs) = TransferStore::open(&database_path)?;
        // A legacy queue may also contain jobs from prior logins. Only
        // the verified account's mounted queue can retire its receipts.
        if let Ok(account) = AccountGuard::open(&root, None) {
            let owner = account.owner.to_string();
            reconcile_startup_upload_receipts(
                &app.state::<Arc<crate::bandwidth::BandwidthManager>>(),
                loaded_jobs
                    .iter()
                    .filter(|job| job.owner_id.as_deref() == Some(owner.as_str())),
            );
        }
        let startup_jobs = loaded_jobs.clone();
        let mut jobs = HashMap::new();
        for job in loaded_jobs {
            jobs.insert(job.id.clone(), job);
        }

        Ok(Arc::new(Self {
            app,
            root,
            store,
            jobs: RwLock::new(jobs),
            startup_jobs: Mutex::new(Some(startup_jobs)),
            active: AsyncMutex::new(HashMap::new()),
            mutation_lock: AsyncMutex::new(()),
            pending_commits: AsyncMutex::new(HashMap::new()),
            prompt_tokens: AsyncMutex::new(HashMap::new()),
            progress_checkpoints: AsyncMutex::new(HashMap::new()),
            rates: AsyncMutex::new(HashMap::new()),
            notify: Notify::new(),
            video_controls: Notify::new(),
            changes: Notify::new(),
            limits: RwLock::new(limits),
            shutting_down: AtomicBool::new(false),
            profile_paused: AtomicBool::new(false),
        }))
    }

    pub fn start(self: &Arc<Self>) {
        self.install_progress_listeners();
        let engine = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut timer = tokio::time::interval(std::time::Duration::from_millis(500));
            loop {
                timer.tick().await;
                if engine.shutting_down.load(Ordering::Acquire) {
                    break;
                }
                let _mutation = engine.mutation_lock.lock().await;
                let mut rates = engine.rates.lock().await;
                let mut jobs = engine.jobs.write().await;
                rates.retain(|id, rate| {
                    let Some(job) = jobs.get_mut(id) else {
                        return false;
                    };
                    if !matches!(
                        job.status,
                        TransferStatus::Uploading | TransferStatus::Downloading
                    ) {
                        return false;
                    }
                    let speed = rate.sample(std::time::Instant::now(), job.transferred_bytes);
                    if speed != job.speed_bytes_per_sec {
                        job.speed_bytes_per_sec = speed;
                        job.revision = job.revision.saturating_add(1);
                        engine.emit_job(job);
                    }
                    true
                });
            }
        });
        let engine = self.clone();
        self.app
            .listen("vault-unlocked", move |_| engine.notify.notify_one());
        let mut connection = self.app.state::<TelegramState>().sync_readiness.subscribe();
        let engine = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                if engine.shutting_down.load(Ordering::Acquire) {
                    break;
                }
                #[cfg(feature = "native-e2e")]
                crate::native_e2e::flood_wait::scheduling(&engine.app);
                let next = engine.schedule_once().await;
                // notify_one retains its permit even if the mutation took
                // place while we were committing the current batch.
                tokio::select! {
                    _ = engine.notify.notified() => {},
                    _ = connection.changed() => {},
                    _ = async {
                        if let Some(at)=next {
                            let delay=at.saturating_sub(now_millis()).max(0) as u64;
                            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                        }else{
                            std::future::pending::<()>().await;
                        }
                    } => {},
                }
            }
        });
        self.notify.notify_one();
    }

    pub fn startup_snapshot(&self) -> Vec<TransferJob> {
        self.startup_jobs
            .lock()
            .ok()
            .and_then(|mut jobs| jobs.take())
            .unwrap_or_default()
            .into_iter()
            .filter(|job| self.is_current_owner(job))
            .collect()
    }

    pub(super) fn account(&self, expected: Option<&str>) -> Result<AccountGuard, String> {
        if self.profile_paused.load(Ordering::Acquire) {
            return Err("ACCOUNT_CHANGED: Transfer queue suspended".into());
        }
        AccountGuard::open(&self.root, expected)
    }

    pub(super) fn is_current_owner(&self, job: &TransferJob) -> bool {
        job.owner_id
            .as_deref()
            .is_some_and(|owner| self.account(Some(owner)).is_ok())
    }

    pub(super) fn emit_job(&self, job: &TransferJob) {
        if job.scheduled_post.is_some() && !job.status.is_active() {
            self.video_controls.notify_waiters();
        }
        if self.is_current_owner(job) {
            let mut visible = job.clone();
            visible.publication_proof = None;
            let _ = self.app.emit("transfer-upserted", &visible);
        }
        self.changes.notify_waiters();
    }

    // Keep a new claim from racing the updater's final idle check and exit handoff.
    #[cfg(windows)]
    pub(crate) async fn lock_idle_for_update(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, &'static str> {
        let guard = self.mutation_lock.lock().await;
        if self.profile_paused.load(Ordering::Acquire)
            || !self.active.lock().await.is_empty()
            || !self.pending_commits.lock().await.is_empty()
        {
            return Err("transfers");
        }
        Ok(guard)
    }

    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.notify.notify_one();
    }
}
