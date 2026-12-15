pub mod client;
pub mod downloader;
pub mod installer;
pub mod version;

use crate::models::UpdateChannel;
use anyhow::{Context, Result, bail};
use client::{
    DEFAULT_RELEASES_PAGE_URL, DocsReleaseInfo, InstallerType, ReleaseCheckStatus,
    UpdateCheckResponse, UpdateClientOptions, build_update_check_response, fetch_releases,
    has_complete_download, has_valid_sha256_str,
};
use downloader::{
    DownloadProgressEvent, DownloadRequest, UpdateDownloadResult, UpdateDownloadStatus,
    VerifiedPackage, default_download_timeout, default_user_agent, download_and_verify_package,
};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

pub const UPDATE_PROGRESS_EVENT: &str = "update-download-progress";

#[derive(Clone, Default)]
pub struct UpdateManager {
    inner: Arc<Mutex<UpdateManagerInner>>,
}

pub struct InstallHandoffGuard {
    inner: Arc<Mutex<UpdateManagerInner>>,
    #[cfg(any(windows, test))]
    committed_to_exit: bool,
}

#[cfg(any(windows, test))]
impl InstallHandoffGuard {
    /// Marks the handoff as committed to process exit so the freeze remains active
    /// permanently until the process actually terminates (never unlocks during exit delay).
    pub fn commit_until_exit(&mut self) {
        self.committed_to_exit = true;
    }
}

impl Drop for InstallHandoffGuard {
    fn drop(&mut self) {
        #[cfg(any(windows, test))]
        if self.committed_to_exit {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            guard.install_frozen = false;
        }
    }
}

struct ActiveDownloadState {
    operation_id: u64,
    channel: UpdateChannel,
    version: String,
    sha256: String,
    primary_url: Option<String>,
    installer_type: InstallerType,
    expected_file_size: Option<u64>,
    cancel_token: CancellationToken,
}

#[allow(clippy::too_many_arguments)]
fn matches_release_six_tuple(
    channel: UpdateChannel,
    version: &str,
    sha256: &str,
    primary_url: &Option<String>,
    installer_type: InstallerType,
    expected_file_size: Option<u64>,
    latest: &DocsReleaseInfo,
    latest_channel: UpdateChannel,
) -> bool {
    has_complete_download(latest)
        && channel == latest_channel
        && version == latest.version.normalized_string()
        && has_valid_sha256_str(Some(sha256))
        && latest
            .sha256
            .as_deref()
            .is_some_and(|sha| sha256.eq_ignore_ascii_case(sha.trim()))
        && *primary_url == latest.download_url
        && installer_type == latest.installer_type
        && expected_file_size == latest.file_size
}

#[derive(Default)]
struct UpdateManagerInner {
    check_generation: u64,
    download_generation: u64,
    active_channel: UpdateChannel,
    last_check: Option<UpdateCheckResponse>,
    last_release: Option<DocsReleaseInfo>,
    allow_loopback: bool,
    verified_package: Option<VerifiedPackage>,
    active_download: Option<ActiveDownloadState>,
    install_frozen: bool,
}

impl UpdateManagerInner {
    fn clear_verified_package(&mut self) {
        if self.install_frozen {
            return;
        }
        if let Some(pkg) = self.verified_package.take() {
            if let Some(parent) = pkg.file_path.parent() {
                let _ = fs::remove_dir_all(parent);
            } else {
                let _ = fs::remove_file(&pkg.file_path);
            }
        }
    }

    fn cancel_active_download(&mut self) {
        if self.install_frozen {
            return;
        }
        if let Some(active) = self.active_download.take() {
            active.cancel_token.cancel();
        }
    }
}

impl UpdateManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ensure_not_install_frozen(&self) -> Result<()> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("更新状态锁异常"))?;
        if guard.install_frozen {
            bail!("正在准备安装更新，当前操作已冻结。");
        }
        Ok(())
    }

    /// Invalidates all cached check results, cancels any active download, and cleans
    /// any previously staged verified package whenever the user switches update channel.
    /// Refuses mutation while an install handoff freeze is active.
    pub fn invalidate_for_channel(&self, channel: UpdateChannel) -> Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("更新状态锁异常"))?;
        if guard.install_frozen {
            bail!("正在准备安装更新，暂无法切换更新渠道。");
        }
        guard.check_generation = guard.check_generation.wrapping_add(1);
        guard.download_generation = guard.download_generation.wrapping_add(1);
        guard.active_channel = channel;
        guard.last_check = None;
        guard.last_release = None;
        guard.cancel_active_download();
        guard.clear_verified_package();
        Ok(())
    }

    pub async fn check_for_updates(
        &self,
        current_version: &str,
        channel: UpdateChannel,
        setting_api_override: Option<&str>,
        skipped_version: Option<&str>,
    ) -> UpdateCheckResponse {
        let check_gen = {
            let mut guard = self.inner.lock().expect("update manager lock poisoned");
            if guard.install_frozen {
                return UpdateCheckResponse {
                    status: ReleaseCheckStatus::InvalidResponse,
                    source_kind: client::UpdateSourceKind::GithubReleases,
                    current_version: current_version.to_string(),
                    channel,
                    is_update_available: false,
                    is_mandatory: false,
                    below_min_supported: false,
                    is_skipped: false,
                    supports_in_app_install: cfg!(windows),
                    history_truncated: false,
                    latest_release: None,
                    included_releases: Vec::new(),
                    aggregated_release_notes: String::new(),
                    manual_download_url: DEFAULT_RELEASES_PAGE_URL.to_string(),
                    in_app_unavailable_reason: None,
                    error_message: Some("正在准备安装更新，当前无法检查更新。".to_string()),
                    checked_at: chrono::Utc::now().to_rfc3339(),
                };
            }
            guard.check_generation = guard.check_generation.wrapping_add(1);
            if guard.active_channel != channel {
                guard.active_channel = channel;
                guard.download_generation = guard.download_generation.wrapping_add(1);
                guard.cancel_active_download();
                guard.clear_verified_package();
                guard.last_check = None;
                guard.last_release = None;
            }
            guard.check_generation
        };

        let options = match UpdateClientOptions::resolve(setting_api_override) {
            Ok(options) => options,
            Err(error) => {
                return UpdateCheckResponse {
                    status: ReleaseCheckStatus::InvalidResponse,
                    source_kind: client::UpdateSourceKind::Strapi,
                    current_version: current_version.to_string(),
                    channel,
                    is_update_available: false,
                    is_mandatory: false,
                    below_min_supported: false,
                    is_skipped: false,
                    supports_in_app_install: cfg!(windows),
                    history_truncated: false,
                    latest_release: None,
                    included_releases: Vec::new(),
                    aggregated_release_notes: String::new(),
                    manual_download_url: DEFAULT_RELEASES_PAGE_URL.to_string(),
                    in_app_unavailable_reason: None,
                    error_message: Some(error.to_string()),
                    checked_at: chrono::Utc::now().to_rfc3339(),
                };
            }
        };

        self.check_for_updates_with_options(
            check_gen,
            current_version,
            channel,
            &options,
            skipped_version,
        )
        .await
    }

    pub(crate) async fn check_for_updates_with_options(
        &self,
        check_gen: u64,
        current_version: &str,
        channel: UpdateChannel,
        options: &UpdateClientOptions,
        skipped_version: Option<&str>,
    ) -> UpdateCheckResponse {
        let allow_loopback = options.endpoint.allow_loopback_downloads();
        let outcome = fetch_releases(options, channel).await;
        let response = build_update_check_response(
            current_version,
            channel,
            &outcome,
            skipped_version,
            cfg!(windows),
        );

        if let Ok(mut guard) = self.inner.lock() {
            // Never mutate state or clean files if an install handoff freeze started while fetching.
            if guard.install_frozen {
                return response;
            }
            // Drop stale out-of-order responses so older checks cannot overwrite newer state.
            if guard.check_generation != check_gen || guard.active_channel != channel {
                return response;
            }

            let matches_verified_pkg = response.status == ReleaseCheckStatus::Success
                && response.is_update_available
                && guard
                    .verified_package
                    .as_ref()
                    .zip(outcome.latest_release.as_ref())
                    .is_some_and(|(pkg, latest)| {
                        matches_release_six_tuple(
                            pkg.channel,
                            &pkg.version,
                            &pkg.sha256,
                            &pkg.primary_url,
                            pkg.installer_type,
                            pkg.expected_file_size,
                            latest,
                            channel,
                        ) && latest.file_size.is_none_or(|size| pkg.file_size == size)
                    });

            let matches_active_download = response.status == ReleaseCheckStatus::Success
                && response.is_update_available
                && guard
                    .active_download
                    .as_ref()
                    .zip(outcome.latest_release.as_ref())
                    .is_some_and(|(active, latest)| {
                        matches_release_six_tuple(
                            active.channel,
                            &active.version,
                            &active.sha256,
                            &active.primary_url,
                            active.installer_type,
                            active.expected_file_size,
                            latest,
                            channel,
                        )
                    });

            // Only cancel an in-flight download when metadata ACTUALLY changed or became invalid.
            // Identical metadata on a re-check MUST NOT cancel an active download!
            if guard.active_download.is_some() && !matches_active_download {
                guard.download_generation = guard.download_generation.wrapping_add(1);
                guard.cancel_active_download();
            }
            // On ANY same-channel re-check where staged package no longer matches latest valid
            // metadata, immediately invalidate & remove old staged files.
            if guard.verified_package.is_some() && !matches_verified_pkg {
                guard.clear_verified_package();
            }
            guard.last_check = Some(response.clone());
            guard.last_release = outcome.latest_release;
            guard.allow_loopback = allow_loopback;
        }

        response
    }

    pub fn cancel_download(&self) -> Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("更新状态锁异常"))?;
        if guard.install_frozen {
            bail!("正在准备安装更新，暂无法取消操作。");
        }
        guard.download_generation = guard.download_generation.wrapping_add(1);
        guard.cancel_active_download();
        Ok(())
    }

    pub async fn download_current_update<F>(
        &self,
        expected_channel: Option<UpdateChannel>,
        expected_version: Option<&str>,
        on_progress: F,
    ) -> UpdateDownloadResult
    where
        F: FnMut(DownloadProgressEvent),
    {
        let (request, cancel_token, dl_gen, target_channel) = {
            let mut guard = self.inner.lock().expect("update manager lock poisoned");
            if guard.install_frozen {
                return UpdateDownloadResult {
                    operation_id: guard.download_generation,
                    status: UpdateDownloadStatus::Failed,
                    channel: None,
                    version: None,
                    installer_type: None,
                    file_size: None,
                    verified_sha256: None,
                    used_fallback: false,
                    error_message: Some("正在准备安装更新，当前无法下载更新。".to_string()),
                };
            }
            guard.download_generation = guard.download_generation.wrapping_add(1);
            let dl_gen = guard.download_generation;
            guard.cancel_active_download();

            let Some(check) = guard.last_check.as_ref() else {
                return UpdateDownloadResult {
                    operation_id: dl_gen,
                    status: UpdateDownloadStatus::Failed,
                    channel: None,
                    version: None,
                    installer_type: None,
                    file_size: None,
                    verified_sha256: None,
                    used_fallback: false,
                    error_message: Some("请先检查更新后再下载。".to_string()),
                };
            };
            if let Some(req_ch) = expected_channel
                && (check.channel != req_ch || guard.active_channel != req_ch)
            {
                return UpdateDownloadResult {
                    operation_id: dl_gen,
                    status: UpdateDownloadStatus::Failed,
                    channel: None,
                    version: None,
                    installer_type: None,
                    file_size: None,
                    verified_sha256: None,
                    used_fallback: false,
                    error_message: Some("更新渠道已切换，请重新检查更新后再下载。".to_string()),
                };
            }
            if check.status != ReleaseCheckStatus::Success || !check.is_update_available {
                let error_message = if check.status == ReleaseCheckStatus::TruncatedUncertain {
                    "发布记录较多未能完整核对，建议前往发布页确认最新版。"
                } else {
                    "当前已是最新版本，无需下载。"
                };
                return UpdateDownloadResult {
                    operation_id: dl_gen,
                    status: UpdateDownloadStatus::Failed,
                    channel: None,
                    version: None,
                    installer_type: None,
                    file_size: None,
                    verified_sha256: None,
                    used_fallback: false,
                    error_message: Some(error_message.to_string()),
                };
            }
            let Some(release) = guard.last_release.clone() else {
                return UpdateDownloadResult {
                    operation_id: dl_gen,
                    status: UpdateDownloadStatus::Failed,
                    channel: None,
                    version: None,
                    installer_type: None,
                    file_size: None,
                    verified_sha256: None,
                    used_fallback: false,
                    error_message: Some("未找到可下载的版本信息，请重新检查更新。".to_string()),
                };
            };
            if !has_complete_download(&release) {
                return UpdateDownloadResult {
                    operation_id: dl_gen,
                    status: UpdateDownloadStatus::Failed,
                    channel: None,
                    version: None,
                    installer_type: None,
                    file_size: None,
                    verified_sha256: None,
                    used_fallback: false,
                    error_message: Some(
                        "更新信息缺少有效的完整性校验值（SHA-256），已拒绝下载。".to_string(),
                    ),
                };
            }
            if let Some(req_ver) = expected_version.map(str::trim).filter(|v| !v.is_empty())
                && release.version.normalized_string() != req_ver
            {
                return UpdateDownloadResult {
                    operation_id: dl_gen,
                    status: UpdateDownloadStatus::Failed,
                    channel: None,
                    version: None,
                    installer_type: None,
                    file_size: None,
                    verified_sha256: None,
                    used_fallback: false,
                    error_message: Some("待下载版本信息已变更，请重新检查更新。".to_string()),
                };
            }

            let target_channel = guard.active_channel;
            let version_str = release.version.normalized_string();
            let expected_sha = release.sha256.clone().unwrap_or_default();
            guard.clear_verified_package();
            let token = CancellationToken::new();
            guard.active_download = Some(ActiveDownloadState {
                operation_id: dl_gen,
                channel: target_channel,
                version: version_str.clone(),
                sha256: expected_sha.clone(),
                primary_url: release.download_url.clone(),
                installer_type: release.installer_type,
                expected_file_size: release.file_size,
                cancel_token: token.clone(),
            });

            let req = DownloadRequest {
                operation_id: dl_gen,
                channel: target_channel,
                version: version_str,
                primary_url: release.download_url.clone(),
                fallback_url: release.fallback_url.clone(),
                expected_sha256: expected_sha,
                expected_size: release.file_size,
                installer_type: release.installer_type,
                allow_loopback: guard.allow_loopback,
                temp_root: DownloadRequest::default_temp_root(),
                timeout: default_download_timeout(),
                user_agent: default_user_agent(),
            };
            (req, token, dl_gen, target_channel)
        };

        let (result, verified) =
            download_and_verify_package(&request, cancel_token, on_progress).await;

        let mut guard = self.inner.lock().expect("update manager lock poisoned");
        let is_current_operation = !guard.install_frozen
            && guard.download_generation == dl_gen
            && guard.active_channel == target_channel;
        if guard
            .active_download
            .as_ref()
            .is_some_and(|active| active.operation_id == dl_gen)
        {
            guard.active_download = None;
        }
        if !is_current_operation {
            // Superseded by a newer download, cancellation, install freeze, or channel switch -> discard!
            if let Some(stale_pkg) = verified {
                if let Some(parent) = stale_pkg.file_path.parent() {
                    let _ = fs::remove_dir_all(parent);
                } else {
                    let _ = fs::remove_file(&stale_pkg.file_path);
                }
            }
            return UpdateDownloadResult {
                operation_id: dl_gen,
                status: UpdateDownloadStatus::Cancelled,
                channel: None,
                version: None,
                installer_type: None,
                file_size: None,
                verified_sha256: None,
                used_fallback: false,
                error_message: Some("已取消下载。".to_string()),
            };
        }

        guard.verified_package = verified;
        result
    }

    /// Acquires an exclusive install handoff freeze guard so concurrent checks, downloads,
    /// channel switches, cancellations, or duplicate installs are all rejected until either
    /// rollback drops the guard or `commit_until_exit()` keeps it frozen permanently.
    pub fn begin_install_handoff(&self) -> Result<InstallHandoffGuard> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("更新状态锁异常"))?;
        if guard.install_frozen {
            bail!("正在准备安装更新，请勿重复操作。");
        }
        guard.install_frozen = true;
        Ok(InstallHandoffGuard {
            inner: self.inner.clone(),
            #[cfg(any(windows, test))]
            committed_to_exit: false,
        })
    }

    pub fn verified_package_matching(
        &self,
        expected_channel: UpdateChannel,
        expected_version: Option<&str>,
        expected_sha256: Option<&str>,
        expected_installer_type: Option<InstallerType>,
        expected_file_size: Option<u64>,
    ) -> Result<VerifiedPackage> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("更新状态锁异常"))?;
        let check = guard
            .last_check
            .as_ref()
            .filter(|c| c.status == ReleaseCheckStatus::Success && c.is_update_available)
            .context("请先检查更新并下载最新安装包。")?;
        let latest = guard
            .last_release
            .as_ref()
            .filter(|r| has_complete_download(r))
            .context("最新版本缺少有效的完整性校验信息，无法执行应用内安装。")?;
        let pkg = guard
            .verified_package
            .clone()
            .context("尚未完成更新包下载与完整性校验，请先下载更新。")?;
        if guard.active_channel != expected_channel
            || check.channel != expected_channel
            || pkg.channel != expected_channel
        {
            bail!("当前更新渠道已变更，旧渠道下载的安装包已失效，请重新检查并下载。");
        }
        if !matches_release_six_tuple(
            pkg.channel,
            &pkg.version,
            &pkg.sha256,
            &pkg.primary_url,
            pkg.installer_type,
            pkg.expected_file_size,
            latest,
            expected_channel,
        ) || latest.file_size.is_some_and(|size| pkg.file_size != size)
        {
            bail!("最新版本信息已更新，请重新下载安装包后再安装。");
        }
        if let Some(ver) = expected_version.map(str::trim).filter(|v| !v.is_empty())
            && pkg.version != ver
        {
            bail!("已下载的安装包版本与当前待安装版本不一致，请重新下载。");
        }
        if let Some(sha) = expected_sha256.map(str::trim).filter(|s| !s.is_empty())
            && !pkg.sha256.eq_ignore_ascii_case(sha)
        {
            bail!("已下载的安装包校验值与目标版本不一致，请重新下载。");
        }
        if let Some(installer_type) = expected_installer_type
            && pkg.installer_type != installer_type
        {
            bail!("已下载的安装包类型与目标版本不一致，请重新下载。");
        }
        if let Some(file_size) = expected_file_size
            && (pkg.file_size != file_size
                || pkg
                    .expected_file_size
                    .is_some_and(|meta_size| meta_size != file_size))
        {
            bail!("已下载的安装包大小与目标版本不一致，请重新下载。");
        }
        Ok(pkg)
    }

    pub fn verified_package_dir(&self) -> Result<PathBuf> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("更新状态锁异常"))?;
        let pkg = guard
            .verified_package
            .as_ref()
            .context("当前没有已校验的更新安装包。")?;
        let dir = pkg
            .file_path
            .parent()
            .context("无法定位已校验安装包所在目录。")?;
        if crate::fs_guard::is_path_link_or_reparse(dir)
            || crate::fs_guard::is_path_link_or_reparse(&pkg.file_path)
        {
            bail!("安装包所在目录存在安全风险，已拒绝打开。");
        }
        if !pkg.file_path.is_file() {
            bail!("已校验的安装包不存在，请重新下载。");
        }
        Ok(dir.to_path_buf())
    }

    pub fn resolve_manual_download_url(&self, requested_url: Option<&str>) -> Result<String> {
        if let Some(url) = requested_url.map(str::trim).filter(|v| !v.is_empty()) {
            let parsed =
                reqwest::Url::parse(url).map_err(|_| anyhow::anyhow!("无效的下载页面地址"))?;
            if parsed.scheme() != "https" {
                bail!("仅允许打开 HTTPS 下载页面");
            }
            return Ok(url.to_string());
        }
        if let Ok(guard) = self.inner.lock()
            && let Some(check) = guard.last_check.as_ref()
            && reqwest::Url::parse(&check.manual_download_url)
                .ok()
                .is_some_and(|u| u.scheme() == "https")
        {
            return Ok(check.manual_download_url.clone());
        }
        Ok(DEFAULT_RELEASES_PAGE_URL.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::client::{InstallerType, UpdateEndpoint, UpdateSourceKind};
    use crate::updater::downloader::hex_lower;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockResponse {
        status: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
        extra_headers: Vec<(&'static str, String)>,
        delay: Duration,
        stream_chunk_delay: Option<(usize, Duration)>,
    }

    impl MockResponse {
        fn ok(content_type: &'static str, body: Vec<u8>) -> Self {
            Self {
                status: "200 OK",
                content_type,
                body,
                extra_headers: Vec::new(),
                delay: Duration::ZERO,
                stream_chunk_delay: None,
            }
        }
    }

    async fn start_mock_http_server(
        routes: HashMap<String, MockResponse>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());
        let routes = Arc::new(routes);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let path_only = path.split('?').next().unwrap_or(path);
                    let resp = routes
                        .get(path)
                        .or_else(|| routes.get(path_only))
                        .cloned()
                        .unwrap_or(MockResponse {
                            status: "404 Not Found",
                            content_type: "application/json",
                            body: b"{\"error\":\"not found\"}".to_vec(),
                            extra_headers: Vec::new(),
                            delay: Duration::ZERO,
                            stream_chunk_delay: None,
                        });
                    if !resp.delay.is_zero() {
                        tokio::time::sleep(resp.delay).await;
                    }
                    let mut header = format!(
                        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        resp.status,
                        resp.content_type,
                        resp.body.len()
                    );
                    for (k, v) in &resp.extra_headers {
                        header.push_str(&format!("{k}: {v}\r\n"));
                    }
                    header.push_str("\r\n");
                    if stream.write_all(header.as_bytes()).await.is_err() {
                        return;
                    }
                    if let Some((chunk_size, chunk_delay)) = resp.stream_chunk_delay {
                        for chunk in resp.body.chunks(chunk_size.max(1)) {
                            if stream.write_all(chunk).await.is_err() {
                                return;
                            }
                            let _ = stream.flush().await;
                            tokio::time::sleep(chunk_delay).await;
                        }
                    } else {
                        let _ = stream.write_all(&resp.body).await;
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });

        (base_url, handle)
    }

    #[tokio::test]
    async fn e2e_strapi_pagination_finds_higher_version_and_intermediate_mandatory_across_pages() {
        let mut payload = b"MZ".to_vec();
        payload.extend_from_slice(&[0x90u8; 4096]);
        let payload_sha = hex_lower(&Sha256::digest(&payload));

        let mut dl_routes = HashMap::new();
        dl_routes.insert(
            "/primary.exe".to_string(),
            MockResponse {
                status: "503 Service Unavailable",
                content_type: "text/plain",
                body: b"unavailable".to_vec(),
                extra_headers: Vec::new(),
                delay: Duration::ZERO,
                stream_chunk_delay: None,
            },
        );
        dl_routes.insert(
            "/fallback.exe".to_string(),
            MockResponse::ok("application/octet-stream", payload.clone()),
        );
        let (dl_server_url, dl_handle) = start_mock_http_server(dl_routes).await;

        // Page 1 has 1.5.7 & 1.5.8 (neither mandatory); Page 2 has older-published higher version 1.6.0
        // AND intermediate 1.5.6 marked mandatory!
        let page1 = serde_json::json!({
            "data": [
                {
                    "id": 1,
                    "attributes": {
                        "version": "1.5.8",
                        "channel": "stable",
                        "releaseDate": "2026-08-18",
                        "releaseNotes": "- 1.5.8 notes",
                        "downloadUrl": format!("{dl_server_url}/v158.exe"),
                        "sha256": payload_sha,
                        "fileSize": payload.len().to_string(),
                        "mandatory": false
                    }
                },
                {
                    "id": 2,
                    "attributes": {
                        "version": "1.5.7",
                        "channel": "stable",
                        "releaseDate": "2026-08-15",
                        "releaseNotes": "- 1.5.7 notes",
                        "downloadUrl": format!("{dl_server_url}/v157.exe"),
                        "sha256": payload_sha,
                        "fileSize": payload.len().to_string(),
                        "mandatory": false
                    }
                }
            ],
            "meta": { "pagination": { "page": 1, "pageSize": 2, "pageCount": 2, "total": 4 } }
        });
        let page2 = serde_json::json!({
            "data": [
                {
                    "id": 3,
                    "attributes": {
                        "version": "1.6.0",
                        "channel": "stable",
                        "releaseDate": "2026-08-20",
                        "releaseNotes": "- 1.6.0 highest version on page 2",
                        "downloadUrl": format!("{dl_server_url}/primary.exe"),
                        "fallbackUrl": format!("{dl_server_url}/fallback.exe"),
                        "sha256": payload_sha,
                        "fileSize": payload.len().to_string(),
                        "mandatory": false
                    }
                },
                {
                    "id": 4,
                    "attributes": {
                        "version": "1.5.6",
                        "channel": "stable",
                        "releaseDate": "2026-08-10",
                        "releaseNotes": "- 1.5.6 security fix",
                        "downloadUrl": format!("{dl_server_url}/v156.exe"),
                        "sha256": payload_sha,
                        "fileSize": payload.len().to_string(),
                        "mandatory": true
                    }
                }
            ],
            "meta": { "pagination": { "page": 2, "pageSize": 2, "pageCount": 2, "total": 4 } }
        });

        let mut api_routes = HashMap::new();
        api_routes.insert(
            "/api/docs-releases?filters[channel][$eq]=stable&sort[0]=publishedAt:desc&pagination[page]=1&pagination[pageSize]=2".to_string(),
            MockResponse::ok("application/json", serde_json::to_vec(&page1).unwrap()),
        );
        api_routes.insert(
            "/api/docs-releases?filters[channel][$eq]=stable&sort[0]=publishedAt:desc&pagination[page]=2&pagination[pageSize]=2".to_string(),
            MockResponse::ok("application/json", serde_json::to_vec(&page2).unwrap()),
        );
        let (api_server_url, api_handle) = start_mock_http_server(api_routes).await;

        let manager = UpdateManager::new();
        let opts = UpdateClientOptions {
            endpoint: UpdateEndpoint::Strapi(format!("{api_server_url}/api/docs-releases")),
            page_size: 2,
            max_pages: 5,
            metadata_timeout: Duration::from_secs(3),
            user_agent: default_user_agent(),
        };
        let check = manager
            .check_for_updates_with_options(0, "1.5.5", UpdateChannel::Stable, &opts, None)
            .await;

        assert_eq!(check.status, ReleaseCheckStatus::Success);
        assert_eq!(check.source_kind, UpdateSourceKind::Strapi);
        assert!(check.is_update_available);
        assert_eq!(check.latest_release.as_ref().unwrap().version, "1.6.0");
        assert!(
            check.is_mandatory,
            "intermediate mandatory release on page 2 must propagate"
        );
        assert_eq!(check.included_releases.len(), 4);

        let mut phases = Vec::new();
        let dl = manager
            .download_current_update(Some(UpdateChannel::Stable), Some("1.6.0"), |event| {
                phases.push(event.phase);
            })
            .await;
        assert_eq!(dl.status, UpdateDownloadStatus::Succeeded);
        assert!(dl.used_fallback);
        assert_eq!(dl.verified_sha256.as_deref(), Some(payload_sha.as_str()));
        assert!(phases.iter().any(|p| p == "verifying"));
        assert!(phases.iter().any(|p| p == "verified"));

        // Channel switch must immediately invalidate & delete the previously verified package!
        let staged_path = manager
            .verified_package_matching(
                UpdateChannel::Stable,
                Some("1.6.0"),
                Some(&payload_sha),
                None,
                None,
            )
            .unwrap()
            .file_path;
        assert!(staged_path.is_file());

        manager
            .invalidate_for_channel(UpdateChannel::Preview)
            .unwrap();
        assert!(
            !staged_path.exists(),
            "channel switch must remove old staged package"
        );
        assert!(
            manager
                .verified_package_matching(
                    UpdateChannel::Preview,
                    Some("1.6.0"),
                    Some(&payload_sha),
                    None,
                    None,
                )
                .is_err()
        );
        assert!(
            manager
                .verified_package_matching(
                    UpdateChannel::Stable,
                    Some("1.6.0"),
                    Some(&payload_sha),
                    None,
                    None,
                )
                .is_err()
        );

        dl_handle.abort();
        api_handle.abort();
    }

    #[tokio::test]
    async fn e2e_blocks_http_downgrade_and_private_ip_redirects_for_metadata_and_sums() {
        let mut routes = HashMap::new();
        routes.insert(
            "/redirect-to-http".to_string(),
            MockResponse {
                status: "302 Found",
                content_type: "text/plain",
                body: Vec::new(),
                extra_headers: vec![(
                    "Location",
                    "http://example.com/api/docs-releases".to_string(),
                )],
                delay: Duration::ZERO,
                stream_chunk_delay: None,
            },
        );
        routes.insert(
            "/redirect-to-private".to_string(),
            MockResponse {
                status: "302 Found",
                content_type: "text/plain",
                body: Vec::new(),
                extra_headers: vec![("Location", "https://10.0.0.1/secret.exe".to_string())],
                delay: Duration::ZERO,
                stream_chunk_delay: None,
            },
        );
        let (server_url, handle) = start_mock_http_server(routes).await;

        let downgrade_opts = UpdateClientOptions {
            endpoint: UpdateEndpoint::Strapi(format!("{server_url}/redirect-to-http")),
            page_size: 5,
            max_pages: 2,
            metadata_timeout: Duration::from_secs(3),
            user_agent: default_user_agent(),
        };
        let res1 = fetch_releases(&downgrade_opts, UpdateChannel::Stable).await;
        assert_eq!(res1.status, ReleaseCheckStatus::NetworkError);
        assert!(res1.error_message.unwrap_or_default().contains("不安全"));

        let private_opts = UpdateClientOptions {
            endpoint: UpdateEndpoint::Strapi(format!("{server_url}/redirect-to-private")),
            page_size: 5,
            max_pages: 2,
            metadata_timeout: Duration::from_secs(3),
            user_agent: default_user_agent(),
        };
        let res2 = fetch_releases(&private_opts, UpdateChannel::Stable).await;
        assert_eq!(res2.status, ReleaseCheckStatus::NetworkError);
        assert!(res2.error_message.unwrap_or_default().contains("不安全"));

        handle.abort();
    }

    #[tokio::test]
    async fn e2e_out_of_order_check_response_does_not_overwrite_newer_channel_state() {
        let fast_body = serde_json::json!({
            "data": [{
                "version": "1.6.0-preview1",
                "channel": "preview",
                "releaseNotes": "Preview 1",
                "downloadUrl": "https://cdn.example.com/p.exe",
                "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }]
        });
        let slow_body = serde_json::json!({
            "data": [{
                "version": "1.5.9",
                "channel": "stable",
                "releaseNotes": "Stable 1.5.9",
                "downloadUrl": "https://cdn.example.com/s.exe",
                "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            }]
        });

        let mut routes = HashMap::new();
        routes.insert(
            "/slow-stable".to_string(),
            MockResponse {
                status: "200 OK",
                content_type: "application/json",
                body: serde_json::to_vec(&slow_body).unwrap(),
                extra_headers: Vec::new(),
                delay: Duration::from_millis(200),
                stream_chunk_delay: None,
            },
        );
        routes.insert(
            "/fast-preview".to_string(),
            MockResponse::ok("application/json", serde_json::to_vec(&fast_body).unwrap()),
        );
        let (server_url, handle) = start_mock_http_server(routes).await;

        let manager = UpdateManager::new();
        let mgr_slow = manager.clone();
        let slow_url = format!("{server_url}/slow-stable");
        let fast_url = format!("{server_url}/fast-preview");

        let slow_task = tokio::spawn(async move {
            mgr_slow
                .check_for_updates("1.5.5", UpdateChannel::Stable, Some(&slow_url), None)
                .await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        // User switches channel and checks preview before slow stable check finishes.
        let fast_res = manager
            .check_for_updates("1.5.5", UpdateChannel::Preview, Some(&fast_url), None)
            .await;
        assert_eq!(fast_res.channel, UpdateChannel::Preview);
        let _ = slow_task.await.unwrap();

        // Manager internal state must still be Preview (not overwritten by late Stable check!).
        let guard = manager.inner.lock().unwrap();
        assert_eq!(guard.active_channel, UpdateChannel::Preview);
        assert_eq!(
            guard
                .last_check
                .as_ref()
                .and_then(|c| c.latest_release.as_ref())
                .map(|r| r.version.as_str()),
            Some("1.6.0-preview1")
        );

        handle.abort();
    }

    #[tokio::test]
    async fn e2e_cancel_mid_stream_after_bytes_written_cleans_staging_directory() {
        let mut payload = b"MZ".to_vec();
        payload.extend_from_slice(&[0x42u8; 8192]);
        let payload_sha = hex_lower(&Sha256::digest(&payload));

        let mut routes = HashMap::new();
        routes.insert(
            "/stream.exe".to_string(),
            MockResponse {
                status: "200 OK",
                content_type: "application/octet-stream",
                body: payload.clone(),
                extra_headers: Vec::new(),
                delay: Duration::ZERO,
                // Stream 512 bytes every 25ms so real bytes are written to disk before cancel!
                stream_chunk_delay: Some((512, Duration::from_millis(25))),
            },
        );
        let (server_url, server_handle) = start_mock_http_server(routes).await;

        let temp = tempfile::tempdir().unwrap();
        let req = DownloadRequest {
            operation_id: 7,
            channel: UpdateChannel::Stable,
            version: "1.6.2".to_string(),
            primary_url: Some(format!("{server_url}/stream.exe")),
            fallback_url: None,
            expected_sha256: payload_sha,
            expected_size: Some(payload.len() as u64),
            installer_type: InstallerType::PortableExe,
            allow_loopback: true,
            temp_root: temp.path().to_path_buf(),
            timeout: Duration::from_secs(10),
            user_agent: default_user_agent(),
        };

        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        let mut saw_real_bytes = false;
        let (res, verified) = download_and_verify_package(&req, cancel, |ev| {
            if ev.phase == "downloading" && ev.bytes_received >= 512 {
                saw_real_bytes = true;
                cancel_trigger.cancel();
            }
        })
        .await;

        assert!(
            saw_real_bytes,
            "must have written real payload bytes before cancellation"
        );
        assert_eq!(res.status, UpdateDownloadStatus::Cancelled);
        assert!(verified.is_none());
        // Entire exclusive staging directory must be cleaned up on cancel!
        assert_eq!(
            fs::read_dir(temp.path()).unwrap().count(),
            0,
            "temp root must have zero leftover files/dirs after mid-stream cancel"
        );

        server_handle.abort();
    }

    #[tokio::test]
    async fn e2e_rejects_tampered_sha256_and_deletes_staging_dir() {
        let mut payload = b"MZ".to_vec();
        payload.extend_from_slice(b"tampered_binary_bytes");
        let wrong_sha = "f".repeat(64);

        let mut routes = HashMap::new();
        routes.insert(
            "/app.exe".to_string(),
            MockResponse::ok("application/octet-stream", payload.clone()),
        );
        let (server_url, server_handle) = start_mock_http_server(routes).await;

        let temp = tempfile::tempdir().unwrap();
        let req = DownloadRequest {
            operation_id: 8,
            channel: UpdateChannel::Stable,
            version: "1.6.1".to_string(),
            primary_url: Some(format!("{server_url}/app.exe")),
            fallback_url: None,
            expected_sha256: wrong_sha,
            expected_size: Some(payload.len() as u64),
            installer_type: InstallerType::PortableExe,
            allow_loopback: true,
            temp_root: temp.path().to_path_buf(),
            timeout: Duration::from_secs(5),
            user_agent: default_user_agent(),
        };

        let (res, verified) =
            download_and_verify_package(&req, CancellationToken::new(), |_| {}).await;
        assert_eq!(res.status, UpdateDownloadStatus::Failed);
        assert!(verified.is_none());
        assert!(res.error_message.unwrap_or_default().contains("SHA-256"));
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);

        server_handle.abort();
    }

    #[tokio::test]
    async fn e2e_gracefully_handles_404_timeout_and_github_sha256sums() {
        let mut payload = b"MZ".to_vec();
        payload.extend_from_slice(b"github_release_binary");
        let payload_sha = hex_lower(&Sha256::digest(&payload));

        let mut routes = HashMap::new();
        routes.insert(
            "/missing".to_string(),
            MockResponse {
                status: "404 Not Found",
                content_type: "application/json",
                body: b"{}".to_vec(),
                extra_headers: Vec::new(),
                delay: Duration::ZERO,
                stream_chunk_delay: None,
            },
        );
        routes.insert(
            "/slow".to_string(),
            MockResponse {
                status: "200 OK",
                content_type: "application/json",
                body: b"{\"data\":[]}".to_vec(),
                extra_headers: Vec::new(),
                delay: Duration::from_millis(400),
                stream_chunk_delay: None,
            },
        );
        let (server_url, server_handle) = start_mock_http_server(routes).await;

        let not_found_opts = UpdateClientOptions {
            endpoint: UpdateEndpoint::Strapi(format!("{server_url}/missing")),
            page_size: 5,
            max_pages: 2,
            metadata_timeout: Duration::from_secs(2),
            user_agent: default_user_agent(),
        };
        let not_found = fetch_releases(&not_found_opts, UpdateChannel::Stable).await;
        assert_eq!(not_found.status, ReleaseCheckStatus::NetworkError);

        let timeout_opts = UpdateClientOptions {
            endpoint: UpdateEndpoint::Strapi(format!("{server_url}/slow")),
            page_size: 5,
            max_pages: 2,
            metadata_timeout: Duration::from_millis(80),
            user_agent: default_user_agent(),
        };
        let timed_out = fetch_releases(&timeout_opts, UpdateChannel::Stable).await;
        assert_eq!(timed_out.status, ReleaseCheckStatus::Timeout);

        server_handle.abort();

        // GitHub Releases API mode with SHA256SUMS.txt auto-resolution + strict arch match
        let arch = client::current_target_arch();
        let asset_name = format!("CPAH-Docs-v1.6.0-windows-{arch}.exe");
        let mut gh_routes = HashMap::new();
        gh_routes.insert(
            "/SHA256SUMS.txt".to_string(),
            MockResponse::ok(
                "text/plain",
                format!("{payload_sha}  {asset_name}\n").into_bytes(),
            ),
        );
        let (gh_assets_url, gh_assets_handle) = start_mock_http_server(gh_routes).await;

        let gh_body = serde_json::json!([
            {
                "tag_name": "v1.6.0",
                "draft": false,
                "prerelease": false,
                "published_at": "2026-08-25T10:00:00Z",
                "html_url": "https://github.com/lllcy/cpah-docs/releases/tag/v1.6.0",
                "body": "GitHub public release notes",
                "assets": [
                    {
                        "name": asset_name,
                        "size": payload.len(),
                        "browser_download_url": format!("{gh_assets_url}/{asset_name}")
                    },
                    {
                        "name": "SHA256SUMS.txt",
                        "size": 100,
                        "browser_download_url": format!("{gh_assets_url}/SHA256SUMS.txt")
                    }
                ]
            }
        ]);
        let mut gh_api_routes = HashMap::new();
        gh_api_routes.insert(
            "/releases".to_string(),
            MockResponse::ok("application/json", serde_json::to_vec(&gh_body).unwrap()),
        );
        let (gh_api_url, gh_api_handle) = start_mock_http_server(gh_api_routes).await;

        let gh_opts = UpdateClientOptions {
            endpoint: UpdateEndpoint::GithubReleases(format!("{gh_api_url}/releases")),
            page_size: 10,
            max_pages: 2,
            metadata_timeout: Duration::from_secs(2),
            user_agent: default_user_agent(),
        };
        let gh_outcome = fetch_releases(&gh_opts, UpdateChannel::Stable).await;
        assert_eq!(gh_outcome.status, ReleaseCheckStatus::Success);
        assert_eq!(gh_outcome.source_kind, UpdateSourceKind::GithubReleases);
        assert_eq!(
            gh_outcome
                .latest_release
                .as_ref()
                .unwrap()
                .sha256
                .as_deref(),
            Some(payload_sha.as_str())
        );

        gh_assets_handle.abort();
        gh_api_handle.abort();
    }

    #[tokio::test]
    async fn same_channel_recheck_invalidates_old_verified_package_and_install_guard_is_exclusive()
    {
        let mut payload = b"MZ".to_vec();
        payload.extend_from_slice(&[0x55u8; 1024]);
        let payload_sha = hex_lower(&Sha256::digest(&payload));

        let mut routes = HashMap::new();
        routes.insert(
            "/pkg.exe".to_string(),
            MockResponse::ok("application/octet-stream", payload.clone()),
        );
        let (dl_url, dl_handle) = start_mock_http_server(routes).await;

        let valid_release = serde_json::json!({
            "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": format!("{dl_url}/pkg.exe"),
                "sha256": payload_sha,
                "fileSize": payload.len()
            }]
        });
        let missing_sha_release = serde_json::json!({
            "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": format!("{dl_url}/pkg.exe")
            }]
        });

        let mut api_routes = HashMap::new();
        api_routes.insert(
            "/v1".to_string(),
            MockResponse::ok(
                "application/json",
                serde_json::to_vec(&valid_release).unwrap(),
            ),
        );
        api_routes.insert(
            "/v2-no-sha".to_string(),
            MockResponse::ok(
                "application/json",
                serde_json::to_vec(&missing_sha_release).unwrap(),
            ),
        );
        let (api_url, api_handle) = start_mock_http_server(api_routes).await;

        let manager = UpdateManager::new();
        let check1 = manager
            .check_for_updates(
                "1.5.5",
                UpdateChannel::Stable,
                Some(&format!("{api_url}/v1")),
                None,
            )
            .await;
        assert!(check1.is_update_available);

        let dl = manager
            .download_current_update(Some(UpdateChannel::Stable), Some("1.6.0"), |_| {})
            .await;
        assert_eq!(dl.status, UpdateDownloadStatus::Succeeded);

        let staged_file = manager
            .verified_package_matching(
                UpdateChannel::Stable,
                Some("1.6.0"),
                Some(&payload_sha),
                None,
                None,
            )
            .unwrap()
            .file_path;
        assert!(staged_file.is_file());

        // Exclusive install guard blocks concurrent duplicate install clicks.
        let guard = manager.begin_install_handoff().unwrap();
        assert!(manager.begin_install_handoff().is_err());
        drop(guard);
        assert!(manager.begin_install_handoff().is_ok());

        // Same-channel re-check returning metadata without valid sha256 MUST invalidate & delete old file!
        let check2 = manager
            .check_for_updates(
                "1.5.5",
                UpdateChannel::Stable,
                Some(&format!("{api_url}/v2-no-sha")),
                None,
            )
            .await;
        assert!(check2.is_update_available);
        assert!(!check2.supports_in_app_install);
        assert!(
            !staged_file.exists(),
            "same-channel re-check without valid sha256 must delete previously staged package"
        );
        assert!(
            manager
                .verified_package_matching(
                    UpdateChannel::Stable,
                    Some("1.6.0"),
                    Some(&payload_sha),
                    None,
                    None,
                )
                .is_err()
        );

        dl_handle.abort();
        api_handle.abort();
    }

    #[tokio::test]
    async fn same_metadata_check_preserves_in_flight_download_and_install_freeze_persists_until_exit()
     {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let mut payload = b"MZ".to_vec();
        payload.extend_from_slice(&vec![0x42u8; 64 * 1024]);
        let payload_sha = hex_lower(&Sha256::digest(&payload));

        // Slow streaming download server so a concurrent check runs mid-download.
        let dl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dl_addr = dl_listener.local_addr().unwrap();
        let payload_for_srv = payload.clone();
        let dl_server = tokio::spawn(async move {
            let (mut socket, _) = dl_listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = socket.read(&mut req_buf).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload_for_srv.len()
            );
            let _ = socket.write_all(header.as_bytes()).await;
            let mid = payload_for_srv.len() / 2;
            let _ = socket.write_all(&payload_for_srv[..mid]).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(250)).await;
            let _ = socket.write_all(&payload_for_srv[mid..]).await;
            let _ = socket.shutdown().await;
        });

        let api_body = serde_json::json!({
            "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": format!("http://{dl_addr}/CPAH-Docs-v1.6.0-windows-x64.exe"),
                "sha256": payload_sha,
                "fileSize": payload.len()
            }]
        });
        let mut api_routes = HashMap::new();
        api_routes.insert(
            "/api".to_string(),
            MockResponse::ok("application/json", serde_json::to_vec(&api_body).unwrap()),
        );
        let (api_url, api_handle) = start_mock_http_server(api_routes).await;

        let manager = UpdateManager::new();
        let c1 = manager
            .check_for_updates(
                "1.5.5",
                UpdateChannel::Stable,
                Some(&format!("{api_url}/api")),
                None,
            )
            .await;
        assert!(c1.is_update_available);

        // Start download, and while it is in flight, run another check returning identical metadata.
        let mgr_check = manager.clone();
        let api_endpoint = format!("{api_url}/api");
        let mid_check = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            mgr_check
                .check_for_updates("1.5.5", UpdateChannel::Stable, Some(&api_endpoint), None)
                .await
        });

        let dl = manager
            .download_current_update(Some(UpdateChannel::Stable), Some("1.6.0"), |_| {})
            .await;
        let c2 = mid_check.await.unwrap();
        assert!(c2.is_update_available);
        assert_eq!(
            dl.status,
            UpdateDownloadStatus::Succeeded,
            "same-metadata check must NEVER cancel an in-flight download"
        );

        let staged_file = manager
            .verified_package_matching(
                UpdateChannel::Stable,
                Some("1.6.0"),
                Some(&payload_sha),
                Some(InstallerType::PortableExe),
                Some(payload.len() as u64),
            )
            .unwrap()
            .file_path;
        assert!(staged_file.is_file());

        // Enter install handoff freeze: all mutating ops must be blocked!
        let mut handoff_guard = manager.begin_install_handoff().unwrap();
        assert!(
            manager
                .invalidate_for_channel(UpdateChannel::Preview)
                .is_err()
        );
        assert!(manager.cancel_download().is_err());
        let frozen_check = manager
            .check_for_updates(
                "1.5.5",
                UpdateChannel::Stable,
                Some(&format!("{api_url}/api")),
                None,
            )
            .await;
        assert_eq!(frozen_check.status, ReleaseCheckStatus::InvalidResponse);
        let frozen_dl = manager
            .download_current_update(Some(UpdateChannel::Stable), Some("1.6.0"), |_| {})
            .await;
        assert_eq!(frozen_dl.status, UpdateDownloadStatus::Failed);
        assert!(
            staged_file.is_file(),
            "frozen install handoff must prevent any check/download from deleting staged package"
        );

        // Once committed to exit, dropping the guard MUST keep the freeze active until process exit!
        handoff_guard.commit_until_exit();
        drop(handoff_guard);
        assert!(
            manager.begin_install_handoff().is_err(),
            "freeze must remain active permanently after commit_until_exit"
        );
        assert!(
            manager
                .invalidate_for_channel(UpdateChannel::Preview)
                .is_err()
        );

        // Clean up staged file manually in test.
        if let Some(p) = staged_file.parent() {
            let _ = fs::remove_dir_all(p);
        }
        dl_server.abort();
        api_handle.abort();
    }

    #[tokio::test]
    async fn six_tuple_recheck_invalidates_package_and_inflight_download_on_installer_type_or_file_size_change()
     {
        let mut payload = b"MZ".to_vec();
        payload.extend_from_slice(&[0x33u8; 4096]);
        let payload_sha = hex_lower(&Sha256::digest(&payload));

        let mut dl_routes = HashMap::new();
        dl_routes.insert(
            "/release.exe".to_string(),
            MockResponse::ok("application/octet-stream", payload.clone()),
        );
        dl_routes.insert(
            "/slow.exe".to_string(),
            MockResponse {
                status: "200 OK",
                content_type: "application/octet-stream",
                body: payload.clone(),
                extra_headers: Vec::new(),
                delay: Duration::ZERO,
                stream_chunk_delay: Some((256, Duration::from_millis(20))),
            },
        );
        let (dl_url, dl_handle) = start_mock_http_server(dl_routes).await;

        let same_url = format!("{dl_url}/release.exe");
        let slow_url = format!("{dl_url}/slow.exe");
        let portable_meta = serde_json::json!({
            "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": same_url,
                "sha256": payload_sha,
                "installerType": "portable_exe",
                "fileSize": payload.len()
            }]
        });
        // Identical (channel, version, sha256, downloadUrl, fileSize), ONLY installerType changed!
        let nsis_meta = serde_json::json!({
            "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": same_url,
                "sha256": payload_sha,
                "installerType": "nsis",
                "fileSize": payload.len()
            }]
        });
        // Identical (channel, version, sha256, downloadUrl, installerType), ONLY fileSize changed!
        let changed_size_meta = serde_json::json!({
            "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": same_url,
                "sha256": payload_sha,
                "installerType": "nsis",
                "fileSize": payload.len() + 64
            }]
        });
        let slow_portable_meta = serde_json::json!({
            "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": slow_url,
                "sha256": payload_sha,
                "installerType": "portable_exe",
                "fileSize": payload.len()
            }]
        });
        let slow_nsis_meta = serde_json::json!({
            "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": slow_url,
                "sha256": payload_sha,
                "installerType": "nsis",
                "fileSize": payload.len()
            }]
        });

        let mut api_routes = HashMap::new();
        api_routes.insert(
            "/portable".to_string(),
            MockResponse::ok(
                "application/json",
                serde_json::to_vec(&portable_meta).unwrap(),
            ),
        );
        api_routes.insert(
            "/nsis".to_string(),
            MockResponse::ok("application/json", serde_json::to_vec(&nsis_meta).unwrap()),
        );
        api_routes.insert(
            "/changed-size".to_string(),
            MockResponse::ok(
                "application/json",
                serde_json::to_vec(&changed_size_meta).unwrap(),
            ),
        );
        api_routes.insert(
            "/slow-portable".to_string(),
            MockResponse::ok(
                "application/json",
                serde_json::to_vec(&slow_portable_meta).unwrap(),
            ),
        );
        api_routes.insert(
            "/slow-nsis".to_string(),
            MockResponse::ok(
                "application/json",
                serde_json::to_vec(&slow_nsis_meta).unwrap(),
            ),
        );
        let (api_url, api_handle) = start_mock_http_server(api_routes).await;

        let manager = UpdateManager::new();
        let c1 = manager
            .check_for_updates(
                "1.5.5",
                UpdateChannel::Stable,
                Some(&format!("{api_url}/portable")),
                None,
            )
            .await;
        assert_eq!(
            c1.latest_release.as_ref().unwrap().installer_type,
            InstallerType::PortableExe
        );
        let dl1 = manager
            .download_current_update(Some(UpdateChannel::Stable), Some("1.6.0"), |_| {})
            .await;
        assert_eq!(dl1.status, UpdateDownloadStatus::Succeeded);
        assert_eq!(dl1.installer_type, Some(InstallerType::PortableExe));
        let pkg1_path = manager
            .verified_package_matching(
                UpdateChannel::Stable,
                Some("1.6.0"),
                Some(&payload_sha),
                Some(InstallerType::PortableExe),
                Some(payload.len() as u64),
            )
            .unwrap()
            .file_path;
        assert!(pkg1_path.is_file());

        // 1. Re-check with ONLY installerType corrected to `nsis` -> MUST invalidate & delete old package!
        let c2 = manager
            .check_for_updates(
                "1.5.5",
                UpdateChannel::Stable,
                Some(&format!("{api_url}/nsis")),
                None,
            )
            .await;
        assert_eq!(
            c2.latest_release.as_ref().unwrap().installer_type,
            InstallerType::Nsis
        );
        assert!(
            !pkg1_path.exists(),
            "installerType change must immediately invalidate & delete old verified package"
        );
        assert!(
            manager
                .verified_package_matching(
                    UpdateChannel::Stable,
                    Some("1.6.0"),
                    Some(&payload_sha),
                    None,
                    None,
                )
                .is_err()
        );

        // Re-downloading now proceeds with the new `nsis` metadata!
        let dl2 = manager
            .download_current_update(Some(UpdateChannel::Stable), Some("1.6.0"), |_| {})
            .await;
        assert_eq!(dl2.status, UpdateDownloadStatus::Succeeded);
        assert_eq!(dl2.installer_type, Some(InstallerType::Nsis));
        let pkg2 = manager
            .verified_package_matching(
                UpdateChannel::Stable,
                Some("1.6.0"),
                Some(&payload_sha),
                Some(InstallerType::Nsis),
                Some(payload.len() as u64),
            )
            .unwrap();
        assert_eq!(pkg2.installer_type, InstallerType::Nsis);
        assert!(pkg2.file_path.is_file());

        // 2. Re-check with ONLY fileSize changed -> MUST invalidate & delete old verified package!
        let _c3 = manager
            .check_for_updates(
                "1.5.5",
                UpdateChannel::Stable,
                Some(&format!("{api_url}/changed-size")),
                None,
            )
            .await;
        assert!(
            !pkg2.file_path.exists(),
            "fileSize change must immediately invalidate & delete old verified package"
        );
        assert!(
            manager
                .verified_package_matching(
                    UpdateChannel::Stable,
                    Some("1.6.0"),
                    Some(&payload_sha),
                    None,
                    None,
                )
                .is_err()
        );

        // 3. In-flight download MUST be cancelled if re-check changes installerType mid-download!
        let _c4 = manager
            .check_for_updates(
                "1.5.5",
                UpdateChannel::Stable,
                Some(&format!("{api_url}/slow-portable")),
                None,
            )
            .await;
        let mgr_recheck = manager.clone();
        let nsis_endpoint = format!("{api_url}/slow-nsis");
        let mid_recheck = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            mgr_recheck
                .check_for_updates("1.5.5", UpdateChannel::Stable, Some(&nsis_endpoint), None)
                .await
        });
        let dl_inflight = manager
            .download_current_update(Some(UpdateChannel::Stable), Some("1.6.0"), |_| {})
            .await;
        let _ = mid_recheck.await.unwrap();
        assert_eq!(
            dl_inflight.status,
            UpdateDownloadStatus::Cancelled,
            "in-flight download must be cancelled when installerType changes mid-flight"
        );

        dl_handle.abort();
        api_handle.abort();
    }

    #[tokio::test]
    async fn e2e_truncated_empty_and_truncated_no_newer_pages_return_truncated_uncertain() {
        // Case 1: GitHub pagination hits max_pages where every item on every page is a prerelease
        // (filtered out on Stable channel) -> empty all_releases + history_truncated=true
        // MUST return TruncatedUncertain (NEVER NoReleases)!
        let prerelease_page = serde_json::json!([
            {
                "tag_name": "v1.6.0-preview.1",
                "draft": false,
                "prerelease": true,
                "published_at": "2026-10-01T10:00:00Z",
                "html_url": "https://github.com/lllcy/cpah-docs/releases/tag/v1.6.0-preview.1",
                "body": "Preview only",
                "assets": []
            },
            {
                "tag_name": "v1.6.0-preview.2",
                "draft": false,
                "prerelease": true,
                "published_at": "2026-10-02T10:00:00Z",
                "html_url": "https://github.com/lllcy/cpah-docs/releases/tag/v1.6.0-preview.2",
                "body": "Preview only 2",
                "assets": []
            }
        ]);
        let mut gh_routes = HashMap::new();
        gh_routes.insert(
            "/releases".to_string(),
            MockResponse::ok(
                "application/json",
                serde_json::to_vec(&prerelease_page).unwrap(),
            ),
        );
        let (gh_url, gh_handle) = start_mock_http_server(gh_routes).await;

        let manager = UpdateManager::new();
        let gh_opts = UpdateClientOptions {
            endpoint: UpdateEndpoint::GithubReleases(format!("{gh_url}/releases")),
            page_size: 2,
            max_pages: 1,
            metadata_timeout: Duration::from_secs(2),
            user_agent: default_user_agent(),
        };
        let empty_trunc = manager
            .check_for_updates_with_options(0, "1.5.5", UpdateChannel::Stable, &gh_opts, None)
            .await;
        assert_eq!(
            empty_trunc.status,
            ReleaseCheckStatus::TruncatedUncertain,
            "truncated empty/filtered page must return TruncatedUncertain, never NoReleases"
        );
        assert!(empty_trunc.history_truncated);
        assert!(!empty_trunc.is_update_available);
        assert!(empty_trunc.latest_release.is_none());

        // Case 2: Strapi pagination hits max_pages with only <= current_version entries
        // MUST return TruncatedUncertain (NEVER Success)!
        let sha = "a".repeat(64);
        let strapi_old_page = serde_json::json!({
            "data": [
                {
                    "version": "1.5.5",
                    "channel": "stable",
                    "downloadUrl": "https://example.com/155.exe",
                    "sha256": sha,
                    "fileSize": 1000
                },
                {
                    "version": "1.5.4",
                    "channel": "stable",
                    "downloadUrl": "https://example.com/154.exe",
                    "sha256": sha,
                    "fileSize": 1000
                }
            ],
            "meta": { "pagination": { "page": 1, "pageSize": 2, "pageCount": 3, "total": 6 } }
        });
        let mut strapi_routes = HashMap::new();
        strapi_routes.insert(
            "/api/docs-releases".to_string(),
            MockResponse::ok(
                "application/json",
                serde_json::to_vec(&strapi_old_page).unwrap(),
            ),
        );
        let (strapi_url, strapi_handle) = start_mock_http_server(strapi_routes).await;
        let strapi_opts = UpdateClientOptions {
            endpoint: UpdateEndpoint::Strapi(format!("{strapi_url}/api/docs-releases")),
            page_size: 2,
            max_pages: 1,
            metadata_timeout: Duration::from_secs(2),
            user_agent: default_user_agent(),
        };
        let old_trunc = manager
            .check_for_updates_with_options(0, "1.5.5", UpdateChannel::Stable, &strapi_opts, None)
            .await;
        assert_eq!(
            old_trunc.status,
            ReleaseCheckStatus::TruncatedUncertain,
            "truncated page with no newer version must return TruncatedUncertain, never Success"
        );
        assert!(old_trunc.history_truncated);
        assert!(!old_trunc.is_update_available);
        assert!(old_trunc.latest_release.is_none());

        gh_handle.abort();
        strapi_handle.abort();
    }
}
