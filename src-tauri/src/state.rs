use crate::index_runtime::IndexRuntimeMessage;
use crate::locale::Language;
use crate::models::{AppSettings, WatchProfile};
use crate::priority_queue::PriorityQueue;
use crate::runtime::RuntimeMessage;
use crate::storage::Storage;
use crate::tag_runtime::TagRuntimeMessage;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(any(windows, test))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, mpsc};
use tokio_util::sync::CancellationToken;

const KEYRING_SERVICE: &str = "CPAHDocs";
const LEGACY_KEYRING_SERVICE: &str = "CPAHelperDocumentConverter";
const LEGACY_APP_IDENTIFIER: &str = "com.cpahelper.document-converter";
const MINERU_KEYRING_USER: &str = "mineru-token";
const AGENT_KEYRING_USER: &str = "agent-api-key";

#[derive(Debug)]
pub struct ProfileCancelled;

impl std::fmt::Display for ProfileCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("监控目录已删除，任务已取消")
    }
}

impl std::error::Error for ProfileCancelled {}

#[derive(Clone)]
pub struct ProfileRuntimeControl {
    cancellation: CancellationToken,
    write_barrier: Arc<RwLock<()>>,
}

impl ProfileRuntimeControl {
    pub(crate) fn try_relocation_permit(&self) -> Option<OwnedRwLockWriteGuard<()>> {
        if self.is_cancelled() {
            return None;
        }
        self.write_barrier.clone().try_write_owned().ok()
    }

    pub(crate) fn new() -> Self {
        Self {
            cancellation: CancellationToken::new(),
            write_barrier: Arc::new(RwLock::new(())),
        }
    }

    pub async fn cancelled(&self) {
        self.cancellation.cancelled().await;
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub async fn write_permit(
        &self,
    ) -> std::result::Result<OwnedRwLockReadGuard<()>, ProfileCancelled> {
        // A removal may be waiting for an outer permit held by this task.
        // Cancellation must win over a nested read queued behind that writer.
        let permit = tokio::select! {
            biased;
            _ = self.cancelled() => return Err(ProfileCancelled),
            permit = self.write_barrier.clone().read_owned() => permit,
        };
        if self.is_cancelled() {
            Err(ProfileCancelled)
        } else {
            Ok(permit)
        }
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub async fn run_write<T: Send + 'static>(
        &self,
        operation: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self.write_permit().await?;
        tokio::task::spawn_blocking(move || {
            // Blocking filesystem work survives cancellation of its async caller.
            let _permit = permit;
            operation()
        })
        .await?
    }

    pub async fn wait_for_writers(&self) {
        let _barrier = self.write_barrier.write().await;
    }

    #[cfg(any(windows, test))]
    pub fn has_active_writers(&self) -> bool {
        self.write_barrier.try_write().is_err()
    }

    #[cfg(any(windows, test))]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.write_barrier, &other.write_barrier)
    }

    #[cfg(test)]
    async fn cancel_and_wait(&self) {
        self.cancel();
        self.wait_for_writers().await;
    }
}

pub fn is_profile_cancelled(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ProfileCancelled>().is_some()
}

#[derive(Clone)]
pub struct AppState {
    pub storage: Storage,
    pub conversion_priority: Arc<PriorityQueue>,
    pub classification_priority: Arc<PriorityQueue>,
    pub settings: Arc<RwLock<AppSettings>>,
    pub(crate) profile_changes: Arc<tokio::sync::Mutex<()>>,
    chinese_ui: Arc<AtomicBool>,
    monitoring_paused: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    classification_paused: Arc<AtomicBool>,
    profile_controls: Arc<Mutex<HashMap<String, ProfileRuntimeControl>>>,
    #[cfg(any(windows, test))]
    shutdown_epoch: Arc<AtomicU64>,
    runtime_sender: Arc<Mutex<Option<mpsc::UnboundedSender<RuntimeMessage>>>>,
    tag_runtime_sender: Arc<Mutex<Option<mpsc::UnboundedSender<TagRuntimeMessage>>>>,
    index_runtime_sender: Arc<Mutex<Option<mpsc::UnboundedSender<IndexRuntimeMessage>>>>,
    runtime_error: Arc<Mutex<Option<String>>>,
    tag_runtime_error: Arc<Mutex<Option<String>>>,
    index_runtime_error: Arc<Mutex<Option<String>>>,
}

impl AppState {
    pub fn new(data_dir: PathBuf) -> Result<Self> {
        let language = fs::read(data_dir.join("ui-language.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Language>(&bytes).ok())
            .unwrap_or_default();
        let storage = Storage::new(data_dir)?;
        let mut settings = storage.load_settings()?;
        settings.mineru_configured = Self::read_mineru_token().is_ok_and(|token| !token.is_empty());
        settings.agent.configured = Self::read_agent_api_key().is_ok_and(|token| !token.is_empty());
        let monitoring_paused = settings.monitoring_paused;
        let paused = settings.paused;
        let classification_paused = settings.classification_paused;
        let profile_controls = settings
            .profiles
            .iter()
            .map(|profile| (profile.id.clone(), ProfileRuntimeControl::new()))
            .collect();
        Ok(Self {
            storage,
            conversion_priority: Arc::new(PriorityQueue::default()),
            classification_priority: Arc::new(PriorityQueue::default()),
            settings: Arc::new(RwLock::new(settings)),
            profile_changes: Arc::new(tokio::sync::Mutex::new(())),
            chinese_ui: Arc::new(AtomicBool::new(language == Language::Chinese)),
            monitoring_paused: Arc::new(AtomicBool::new(monitoring_paused)),
            paused: Arc::new(AtomicBool::new(paused)),
            classification_paused: Arc::new(AtomicBool::new(classification_paused)),
            profile_controls: Arc::new(Mutex::new(profile_controls)),
            #[cfg(any(windows, test))]
            shutdown_epoch: Arc::new(AtomicU64::new(0)),
            runtime_sender: Arc::new(Mutex::new(None)),
            tag_runtime_sender: Arc::new(Mutex::new(None)),
            index_runtime_sender: Arc::new(Mutex::new(None)),
            runtime_error: Arc::new(Mutex::new(None)),
            tag_runtime_error: Arc::new(Mutex::new(None)),
            index_runtime_error: Arc::new(Mutex::new(None)),
        })
    }

    pub fn language(&self) -> Language {
        if self.chinese_ui.load(Ordering::Relaxed) {
            Language::Chinese
        } else {
            Language::English
        }
    }

    pub fn set_language(&self, language: Language) -> bool {
        self.chinese_ui
            .swap(language == Language::Chinese, Ordering::Relaxed)
            != (language == Language::Chinese)
    }

    pub async fn resume_file_queue(&self, classification: bool) -> Result<()> {
        let mut current = self.settings.write().await;
        let mut updated = current.clone();
        if classification {
            updated.classification_paused = false;
        } else {
            updated.paused = false;
        }
        self.storage.save_settings(&updated)?;
        *current = updated;
        if classification {
            self.set_classification_paused_flag(false);
        } else {
            self.set_paused_flag(false);
        }
        Ok(())
    }

    pub fn set_runtime_sender(&self, sender: mpsc::UnboundedSender<RuntimeMessage>) {
        *self
            .runtime_sender
            .lock()
            .expect("runtime sender lock poisoned") = Some(sender);
    }

    pub fn send_runtime(&self, message: RuntimeMessage) -> Result<()> {
        self.runtime_sender
            .lock()
            .expect("runtime sender lock poisoned")
            .as_ref()
            .context("后台监控尚未启动")?
            .send(message)
            .context("后台监控已停止")
    }

    pub fn set_tag_runtime_sender(&self, sender: mpsc::UnboundedSender<TagRuntimeMessage>) {
        *self
            .tag_runtime_sender
            .lock()
            .expect("tag runtime sender lock poisoned") = Some(sender);
    }

    pub fn send_tag_runtime(&self, message: TagRuntimeMessage) -> Result<()> {
        self.tag_runtime_sender
            .lock()
            .expect("tag runtime sender lock poisoned")
            .as_ref()
            .context("Agent 分类后台尚未启动")?
            .send(message)
            .context("Agent 分类后台已停止")
    }

    pub fn set_index_runtime_sender(&self, sender: mpsc::UnboundedSender<IndexRuntimeMessage>) {
        *self
            .index_runtime_sender
            .lock()
            .expect("index runtime sender lock poisoned") = Some(sender);
    }

    pub fn send_index_runtime(&self, message: IndexRuntimeMessage) -> Result<()> {
        self.index_runtime_sender
            .lock()
            .expect("index runtime sender lock poisoned")
            .as_ref()
            .context("知识库索引后台尚未启动")?
            .send(message)
            .context("知识库索引后台已停止")
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn is_monitoring_paused(&self) -> bool {
        self.monitoring_paused.load(Ordering::Relaxed)
    }

    pub fn set_monitoring_paused_flag(&self, paused: bool) {
        self.monitoring_paused.store(paused, Ordering::Relaxed);
    }

    pub fn set_paused_flag(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn is_classification_paused(&self) -> bool {
        self.classification_paused.load(Ordering::Relaxed)
    }

    pub fn set_classification_paused_flag(&self, paused: bool) {
        self.classification_paused.store(paused, Ordering::Relaxed);
    }

    pub async fn shutdown_and_wait(&self, timeout: std::time::Duration) {
        self.set_monitoring_paused_flag(true);
        self.set_paused_flag(true);
        self.set_classification_paused_flag(true);
        let controls = self
            .profile_controls
            .lock()
            .map(|map| map.values().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        for control in &controls {
            control.cancel();
        }
        let _ = tokio::time::timeout(timeout, async {
            for control in &controls {
                control.wait_for_writers().await;
            }
        })
        .await;
        let storage = self.storage.clone();
        let _ = tokio::task::spawn_blocking(move || storage.close_pool()).await;
    }

    /// Staged, recoverable shutdown for in-app update installation.
    /// Waits for active writers and active SQLite connections up to `timeout`;
    /// if either times out or the blocking DB task fails/panics, restores runtime flags,
    /// controls, and DB pool before returning a sanitized user-facing error.
    #[cfg(any(windows, test))]
    pub async fn prepare_shutdown_for_update(&self, timeout: std::time::Duration) -> Result<()> {
        let storage = self.storage.clone();
        self.prepare_shutdown_for_update_with_db_runner(timeout, move |t| {
            tokio::task::spawn_blocking(move || storage.drain_and_close_pool(t))
        })
        .await
    }

    #[cfg(any(windows, test))]
    async fn prepare_shutdown_for_update_with_db_runner<F>(
        &self,
        timeout: std::time::Duration,
        spawn_db_drain: F,
    ) -> Result<()>
    where
        F: FnOnce(std::time::Duration) -> tokio::task::JoinHandle<Result<()>>,
    {
        self.set_monitoring_paused_flag(true);
        self.set_paused_flag(true);
        self.set_classification_paused_flag(true);

        // Bump shutdown_epoch while holding profile_controls lock so any earlier async recovery
        // barrier checking (epoch, Arc::ptr_eq) sees the new epoch atomically.
        let (epoch, controls) = {
            let map = self
                .profile_controls
                .lock()
                .expect("profile controls lock poisoned");
            let epoch = self.shutdown_epoch.fetch_add(1, Ordering::SeqCst) + 1;
            let controls = map.values().cloned().collect::<Vec<_>>();
            (epoch, controls)
        };
        for control in &controls {
            control.cancel();
        }
        let writers_drained = tokio::time::timeout(timeout, async {
            for control in &controls {
                control.wait_for_writers().await;
            }
        })
        .await
        .is_ok();
        if !writers_drained {
            self.recover_after_failed_shutdown_for_epoch(epoch).await;
            anyhow::bail!("仍有后台文件写入正在进行，等待超时，请稍后重试更新");
        }

        let db_join = spawn_db_drain(timeout).await;
        match db_join {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                self.recover_after_failed_shutdown_for_epoch(epoch).await;
                Err(error)
            }
            Err(_join_error) => {
                self.recover_after_failed_shutdown_for_epoch(epoch).await;
                anyhow::bail!("数据库准备停机时发生异常，已中止本次更新，请稍后重试。")
            }
        }
    }

    /// Restores SQLite pool, runtime pause flags, profile controls, and background tasks
    /// if an update installation fails or times out.
    #[cfg(any(windows, test))]
    pub async fn recover_after_failed_shutdown(&self) {
        let epoch = self.shutdown_epoch.load(Ordering::SeqCst);
        self.recover_after_failed_shutdown_for_epoch(epoch).await;
    }

    /// Epoch-guarded recovery:
    /// - Any profile whose old cancelled control STILL has an in-flight writer is NOT renewed
    ///   immediately; instead a background barrier waits until that old writer finishes and then
    ///   atomically checks BOTH `shutdown_epoch == epoch` AND `Arc::ptr_eq` inside the controls
    ///   lock so an old recovery task can NEVER overwrite a newer shutdown's control/write lock.
    #[cfg(any(windows, test))]
    async fn recover_after_failed_shutdown_for_epoch(&self, epoch: u64) {
        if self.shutdown_epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        self.storage.reopen_pool();
        let settings = self.settings.read().await.clone();
        let mut ready_controls: Vec<(String, Option<ProfileRuntimeControl>)> = Vec::new();
        let mut pending_controls: Vec<(String, ProfileRuntimeControl)> = Vec::new();

        for profile in &settings.profiles {
            if let Some(existing) = self.profile_control(&profile.id) {
                if existing.has_active_writers() {
                    pending_controls.push((profile.id.clone(), existing));
                } else {
                    ready_controls.push((profile.id.clone(), Some(existing)));
                }
            } else {
                ready_controls.push((profile.id.clone(), None));
            }
        }

        let mut renewed_ids = Vec::new();
        {
            let mut controls = self
                .profile_controls
                .lock()
                .expect("profile controls lock poisoned");
            if self.shutdown_epoch.load(Ordering::SeqCst) != epoch {
                return;
            }
            for (profile_id, expected) in ready_controls {
                let matches = match (controls.get(&profile_id), expected.as_ref()) {
                    (Some(cur), Some(exp)) => cur.ptr_eq(exp),
                    (None, None) => true,
                    _ => false,
                };
                if matches {
                    controls.insert(profile_id.clone(), ProfileRuntimeControl::new());
                    renewed_ids.push(profile_id);
                }
            }
        }

        if self.shutdown_epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        self.set_monitoring_paused_flag(settings.monitoring_paused);
        self.set_paused_flag(settings.paused);
        self.set_classification_paused_flag(settings.classification_paused);

        for profile_id in &renewed_ids {
            let _ = self.storage.requeue_interrupted_tag_jobs(Some(profile_id));
            let _ = self.send_runtime(RuntimeMessage::RecoverInterrupted {
                profile_id: profile_id.clone(),
            });
        }
        let _ = self.send_tag_runtime(TagRuntimeMessage::Pump);
        let _ = self.send_runtime(RuntimeMessage::Reload);
        if !settings.paused {
            let _ = self.send_runtime(RuntimeMessage::ProcessQueued);
        }
        let _ = self.send_tag_runtime(TagRuntimeMessage::Reload);
        let _ = self.send_index_runtime(IndexRuntimeMessage::Reload);

        if !pending_controls.is_empty() {
            let state = self.clone();
            tokio::spawn(async move {
                for (profile_id, old_control) in pending_controls {
                    old_control.wait_for_writers().await;
                    let still_exists = state
                        .settings
                        .read()
                        .await
                        .profiles
                        .iter()
                        .any(|p| p.id == profile_id);
                    if !still_exists {
                        continue;
                    }
                    let swapped = state.replace_profile_control_if_epoch_and_same(
                        epoch,
                        &profile_id,
                        &old_control,
                    );
                    if !swapped {
                        // A newer shutdown epoch superseded this recovery; do NOT touch newer state!
                        continue;
                    }
                    let _ = state
                        .storage
                        .requeue_interrupted_tag_jobs(Some(&profile_id));
                    let _ = state.send_runtime(RuntimeMessage::RecoverInterrupted {
                        profile_id: profile_id.clone(),
                    });
                    let _ = state.send_tag_runtime(TagRuntimeMessage::Pump);
                    let _ = state.send_runtime(RuntimeMessage::Reload);
                    if !state.is_paused() {
                        let _ = state.send_runtime(RuntimeMessage::ProcessQueued);
                    }
                    let _ = state.send_tag_runtime(TagRuntimeMessage::Reload);
                    let _ = state.send_index_runtime(IndexRuntimeMessage::Reload);
                }
            });
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn replace_profile_control_if_epoch_and_same(
        &self,
        expected_epoch: u64,
        profile_id: &str,
        expected_control: &ProfileRuntimeControl,
    ) -> bool {
        let mut controls = self
            .profile_controls
            .lock()
            .expect("profile controls lock poisoned");
        if self.shutdown_epoch.load(Ordering::SeqCst) != expected_epoch {
            return false;
        }
        if controls
            .get(profile_id)
            .is_some_and(|current| current.ptr_eq(expected_control))
        {
            controls.insert(profile_id.to_string(), ProfileRuntimeControl::new());
            true
        } else {
            false
        }
    }

    pub fn profile_control(&self, profile_id: &str) -> Option<ProfileRuntimeControl> {
        self.profile_controls
            .lock()
            .expect("profile controls lock poisoned")
            .get(profile_id)
            .cloned()
    }

    pub(crate) async fn profile_control_for(
        &self,
        profile: &WatchProfile,
    ) -> Option<ProfileRuntimeControl> {
        let settings = self.settings.read().await;
        settings.profiles.iter().find(|current| {
            current.id == profile.id
                && current.input_dir == profile.input_dir
                && current.output_dir == profile.output_dir
        })?;
        self.profile_control(&profile.id)
    }

    pub(crate) fn renew_profile_controls(&self, profile_ids: &[String]) {
        let mut controls = self
            .profile_controls
            .lock()
            .expect("profile controls lock poisoned");
        for id in profile_ids {
            controls.insert(id.clone(), ProfileRuntimeControl::new());
        }
    }

    pub fn ensure_profile_controls<'a>(&self, profile_ids: impl IntoIterator<Item = &'a str>) {
        let mut controls = self
            .profile_controls
            .lock()
            .expect("profile controls lock poisoned");
        for profile_id in profile_ids {
            controls
                .entry(profile_id.to_string())
                .or_insert_with(ProfileRuntimeControl::new);
        }
    }

    pub fn begin_profile_removal(&self, profile_id: &str) -> Option<ProfileRuntimeControl> {
        let control = self.profile_control(profile_id)?;
        control.cancel();
        Some(control)
    }

    pub fn forget_cancelled_profile(&self, profile_id: &str) {
        let mut controls = self
            .profile_controls
            .lock()
            .expect("profile controls lock poisoned");
        if controls
            .get(profile_id)
            .is_some_and(ProfileRuntimeControl::is_cancelled)
        {
            controls.remove(profile_id);
        }
    }

    pub fn set_runtime_error(&self, error: String) {
        *self
            .runtime_error
            .lock()
            .expect("runtime health lock poisoned") = Some(error);
    }

    pub fn runtime_error(&self) -> Option<String> {
        self.runtime_error
            .lock()
            .expect("runtime health lock poisoned")
            .clone()
    }

    pub fn set_tag_runtime_error(&self, error: String) {
        *self
            .tag_runtime_error
            .lock()
            .expect("tag runtime health lock poisoned") = Some(error);
    }

    pub fn tag_runtime_error(&self) -> Option<String> {
        self.tag_runtime_error
            .lock()
            .expect("tag runtime health lock poisoned")
            .clone()
    }

    pub fn clear_tag_runtime_error(&self) {
        *self
            .tag_runtime_error
            .lock()
            .expect("tag runtime health lock poisoned") = None;
    }

    pub fn set_index_runtime_error(&self, error: String) {
        *self
            .index_runtime_error
            .lock()
            .expect("index runtime health lock poisoned") = Some(error);
    }

    pub fn index_runtime_error(&self) -> Option<String> {
        self.index_runtime_error
            .lock()
            .expect("index runtime health lock poisoned")
            .clone()
    }

    pub fn clear_index_runtime_error(&self) {
        *self
            .index_runtime_error
            .lock()
            .expect("index runtime health lock poisoned") = None;
    }

    pub fn read_mineru_token() -> Result<String> {
        read_or_migrate_secret(MINERU_KEYRING_USER).context("未配置 MinerU Token")
    }

    pub fn write_mineru_token(token: &str) -> Result<()> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, MINERU_KEYRING_USER)?;
        entry.set_password(token).context("无法写入系统凭据库")
    }

    pub fn read_agent_api_key() -> Result<String> {
        read_or_migrate_secret(AGENT_KEYRING_USER).context("未配置 Agent API Key")
    }

    pub fn write_agent_api_key(token: &str) -> Result<()> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, AGENT_KEYRING_USER)?;
        entry.set_password(token).context("无法写入系统凭据库")
    }

    pub fn delete_agent_api_key() -> Result<()> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, AGENT_KEYRING_USER)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error).context("无法回滚系统凭据库"),
        }
    }
}

fn read_or_migrate_secret(user: &str) -> Result<String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, user)?;
    if let Ok(secret) = entry.get_password()
        && !secret.is_empty()
    {
        return Ok(secret);
    }

    let legacy_entry = keyring::Entry::new(LEGACY_KEYRING_SERVICE, user)?;
    let secret = legacy_entry.get_password()?;
    if secret.is_empty() {
        anyhow::bail!("凭据为空");
    }
    entry.set_password(&secret).context("无法迁移系统凭据")?;
    Ok(secret)
}

pub fn migrate_legacy_data_dir(data_dir: &Path) -> Result<()> {
    let Some(parent) = data_dir.parent() else {
        return Ok(());
    };
    let legacy_dir = parent.join(LEGACY_APP_IDENTIFIER);
    if !legacy_dir.is_dir() {
        return Ok(());
    }

    fs::create_dir_all(data_dir).context("无法创建新的应用数据目录")?;
    for file_name in [
        "settings.json",
        "settings.backup.json",
        "converter.db",
        "converter.db-wal",
        "converter.db-shm",
    ] {
        let source = legacy_dir.join(file_name);
        let destination = data_dir.join(file_name);
        if source.is_file() && !destination.exists() {
            fs::copy(&source, &destination)
                .with_context(|| format!("无法迁移旧应用数据：{}", source.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ProfileRuntimeControl, migrate_legacy_data_dir};
    use std::fs;

    #[test]
    fn migrates_legacy_settings_and_database_once() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("com.cpahelper.document-converter");
        let current = root.path().join("com.cpah.docs");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("settings.json"), b"legacy settings").unwrap();
        fs::write(legacy.join("converter.db"), b"legacy database").unwrap();

        migrate_legacy_data_dir(&current).unwrap();
        assert_eq!(
            fs::read(current.join("settings.json")).unwrap(),
            b"legacy settings"
        );
        assert_eq!(
            fs::read(current.join("converter.db")).unwrap(),
            b"legacy database"
        );

        fs::write(current.join("settings.json"), b"current settings").unwrap();
        migrate_legacy_data_dir(&current).unwrap();
        assert_eq!(
            fs::read(current.join("settings.json")).unwrap(),
            b"current settings"
        );
    }

    #[tokio::test]
    async fn cancelling_profile_waits_for_active_writer_and_blocks_future_writes() {
        let control = ProfileRuntimeControl::new();
        let write_permit = control.write_permit().await.unwrap();
        let cancelling = control.clone();
        let cancellation = tokio::spawn(async move {
            cancelling.cancel_and_wait().await;
        });

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !control.is_cancelled() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(control.is_cancelled());
        assert!(!cancellation.is_finished());

        // A nested writer must not queue behind removal while holding the
        // outer permit that removal is waiting for.
        let nested =
            tokio::time::timeout(std::time::Duration::from_secs(1), control.write_permit()).await;
        drop(write_permit);
        cancellation.await.unwrap();
        assert!(nested.unwrap().is_err());
        assert!(control.write_permit().await.is_err());
    }

    #[tokio::test]
    async fn cancellation_waits_for_blocking_write_after_async_caller_is_aborted() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("late-write.md");
        let write_path = output.clone();
        let control = ProfileRuntimeControl::new();
        let writing = control.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let worker = tokio::spawn(async move {
            writing
                .run_write(move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    fs::write(write_path, b"finished")?;
                    Ok(())
                })
                .await
        });
        started_rx.await.unwrap();
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
        control.cancel();
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(20),
            control.wait_for_writers(),
        )
        .await;
        release_tx.send(()).unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            control.wait_for_writers(),
        )
        .await
        .unwrap();
        assert!(waited.is_err());
        assert_eq!(fs::read(output).unwrap(), b"finished");
    }

    #[tokio::test]
    async fn update_shutdown_timeout_rolls_back_runtime_and_db_pool() {
        let temporary = tempfile::tempdir().unwrap();
        let state = super::AppState::new(temporary.path().join("data")).unwrap();
        {
            let mut settings = state.settings.write().await;
            settings.monitoring_paused = false;
            settings.paused = false;
            settings.profiles.push(crate::models::WatchProfile {
                id: "p-recover".to_string(),
                name: "Recover".to_string(),
                input_dir: temporary.path().to_string_lossy().to_string(),
                output_dir: temporary.path().to_string_lossy().to_string(),
                enabled: true,
                delete_policy: Default::default(),
                tagging: Default::default(),
            });
            state.storage.save_settings(&settings).unwrap();
        }
        state.set_monitoring_paused_flag(false);
        state.set_paused_flag(false);
        state.ensure_profile_controls(["p-recover"]);

        // Hold an active writer permit so prepare_shutdown_for_update times out.
        let control = state.profile_control("p-recover").unwrap();
        let active_writer = control.write_permit().await.unwrap();

        let err = state
            .prepare_shutdown_for_update(std::time::Duration::from_millis(40))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("超时"));

        // While active_writer is STILL held, the profile must NOT be swapped to a fresh
        // lock prematurely (preventing orphan writer overlap).
        assert!(
            state.profile_control("p-recover").unwrap().is_cancelled(),
            "profile control must remain cancelled until active writer drains"
        );
        drop(active_writer);

        // Once the old writer finishes, the background recovery barrier renews the control cleanly.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while state.profile_control("p-recover").unwrap().is_cancelled() {
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap();

        assert!(!state.is_monitoring_paused());
        assert!(!state.is_paused());
        assert!(state.storage.check_database().is_ok());

        // Clean shutdown succeeds once no writers or DB handles are held, and blocks new DB borrows.
        state
            .prepare_shutdown_for_update(std::time::Duration::from_secs(1))
            .await
            .unwrap();
        assert!(state.storage.check_database().is_err());

        // Explicit recovery after e.g. launch failure re-opens DB and runtimes.
        state.recover_after_failed_shutdown().await;
        assert!(state.storage.check_database().is_ok());
        assert!(!state.is_paused());
    }

    #[tokio::test]
    async fn consecutive_shutdown_epoch_prevents_stale_recovery_and_join_error_recovers() {
        let temporary = tempfile::tempdir().unwrap();
        let state = super::AppState::new(temporary.path().join("data")).unwrap();
        {
            let mut settings = state.settings.write().await;
            settings.monitoring_paused = false;
            settings.paused = false;
            settings.profiles.push(crate::models::WatchProfile {
                id: "p-epoch".to_string(),
                name: "Epoch".to_string(),
                input_dir: temporary.path().to_string_lossy().to_string(),
                output_dir: temporary.path().to_string_lossy().to_string(),
                enabled: true,
                delete_policy: Default::default(),
                tagging: Default::default(),
            });
            state.storage.save_settings(&settings).unwrap();
        }
        state.set_monitoring_paused_flag(false);
        state.set_paused_flag(false);
        state.ensure_profile_controls(["p-epoch"]);

        // 1. First shutdown times out while an active writer is held, spawning an epoch-1 recovery barrier.
        let control_v1 = state.profile_control("p-epoch").unwrap();
        let writer_v1 = control_v1.write_permit().await.unwrap();
        assert!(
            state
                .prepare_shutdown_for_update(std::time::Duration::from_millis(30))
                .await
                .is_err()
        );

        // 2. Second shutdown starts immediately (bumping to epoch 2), then old writer_v1 releases!
        let second_shutdown = state.prepare_shutdown_for_update(std::time::Duration::from_secs(1));
        drop(writer_v1);
        second_shutdown.await.unwrap();

        // Give the stale epoch-1 recovery task time to wake up and observe epoch mismatch.
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        // Stale epoch-1 task MUST NOT have overwritten the cancelled control from epoch 2!
        assert!(
            state.profile_control("p-epoch").unwrap().is_cancelled(),
            "stale recovery task from older epoch must not overwrite newer shutdown control"
        );
        assert!(state.storage.check_database().is_err());

        // Recover cleanly from epoch 2.
        state.recover_after_failed_shutdown().await;
        assert!(state.storage.check_database().is_ok());

        // 3. JoinError (cancelled/panicked DB drain task) must recover state & return sanitized error.
        let err = state
            .prepare_shutdown_for_update_with_db_runner(
                std::time::Duration::from_secs(1),
                |_timeout| {
                    let handle = tokio::task::spawn_blocking(|| {
                        std::thread::sleep(std::time::Duration::from_secs(5));
                        Ok(())
                    });
                    handle.abort();
                    handle
                },
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("数据库准备停机时发生异常"));
        assert!(
            !err.to_string().contains("JoinError"),
            "must not leak raw JoinError internals"
        );
        assert!(
            !state.profile_control("p-epoch").unwrap().is_cancelled(),
            "JoinError must trigger full runtime control recovery"
        );
        assert!(state.storage.check_database().is_ok());
    }
}
