use crate::fs_guard::{
    is_loopback_service_url, resolve_and_validate_transfer_url, validate_service_base_url,
};
use crate::models::UpdateChannel;
use crate::updater::version::SemanticVersion;
use anyhow::Result;
use reqwest::header::{ACCEPT, LOCATION, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Optional custom Strapi v4/v5 update endpoint injected at compile time for branded builds.
/// Open-source builds leave this unset and default to the public GitHub Releases API.
pub const COMPILE_TIME_UPDATE_ENDPOINT: Option<&str> = option_env!("CPAH_UPDATE_ENDPOINT");
pub const UPDATE_ENDPOINT_ENV_VAR: &str = "CPAH_UPDATE_ENDPOINT";
pub const GITHUB_RELEASES_API_ENV_VAR: &str = "CPAH_GITHUB_RELEASES_API_URL";
pub const DEFAULT_GITHUB_RELEASES_API_URL: &str =
    "https://api.github.com/repos/lllcy/cpah-docs/releases";
pub const DEFAULT_RELEASES_PAGE_URL: &str = "https://github.com/lllcy/cpah-docs/releases";
pub const DEFAULT_STRAPI_PAGE_SIZE: usize = 25;
pub const DEFAULT_GITHUB_PAGE_SIZE: usize = 30;
pub const DEFAULT_MAX_METADATA_PAGES: usize = 10;
pub const MAX_SAFE_REDIRECTS: usize = 10;
pub const DEFAULT_METADATA_TIMEOUT: Duration = Duration::from_secs(8);
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 CPAHDocs/1.5";
pub const TRUNCATED_UNCERTAIN_MESSAGE: &str =
    "发布记录较多未能完整核对，建议前往发布页确认最新版。";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateSourceKind {
    Strapi,
    GithubReleases,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateEndpoint {
    Strapi(String),
    GithubReleases(String),
}

impl UpdateEndpoint {
    pub fn kind(&self) -> UpdateSourceKind {
        match self {
            Self::Strapi(_) => UpdateSourceKind::Strapi,
            Self::GithubReleases(_) => UpdateSourceKind::GithubReleases,
        }
    }

    pub fn base_url(&self) -> &str {
        match self {
            Self::Strapi(url) | Self::GithubReleases(url) => url.as_str(),
        }
    }

    pub fn allow_loopback_downloads(&self) -> bool {
        is_loopback_service_url(self.base_url())
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstallerType {
    #[default]
    PortableExe,
    Nsis,
    Msi,
    Zip,
    Dmg,
}

impl InstallerType {
    pub fn parse_or_infer(raw: Option<&str>, url: Option<&str>) -> Self {
        if let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) {
            match value.to_ascii_lowercase().as_str() {
                "portable_exe" | "portable-exe" | "portable" | "exe" => return Self::PortableExe,
                "nsis" | "setup" | "installer" => return Self::Nsis,
                "msi" | "wix" => return Self::Msi,
                "zip" => return Self::Zip,
                "dmg" => return Self::Dmg,
                _ => {}
            }
        }
        if let Some(url) = url {
            let path = reqwest::Url::parse(url)
                .ok()
                .map(|parsed| parsed.path().to_ascii_lowercase())
                .unwrap_or_else(|| url.to_ascii_lowercase());
            if path.ends_with(".msi") {
                return Self::Msi;
            }
            if path.ends_with(".zip") {
                return Self::Zip;
            }
            if path.ends_with(".dmg") {
                return Self::Dmg;
            }
            if path.ends_with(".exe") {
                if path.contains("setup") || path.contains("installer") {
                    return Self::Nsis;
                }
                return Self::PortableExe;
            }
        }
        Self::PortableExe
    }

    pub fn file_extension(self) -> &'static str {
        match self {
            Self::PortableExe | Self::Nsis => "exe",
            Self::Msi => "msi",
            Self::Zip => "zip",
            Self::Dmg => "dmg",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DocsReleaseInfo {
    pub version: SemanticVersion,
    pub raw_version: String,
    pub channel: UpdateChannel,
    pub release_date: Option<String>,
    pub release_notes: String,
    pub download_url: Option<String>,
    pub fallback_url: Option<String>,
    pub sha256: Option<String>,
    pub file_size: Option<u64>,
    pub mandatory: bool,
    pub min_supported_version: Option<SemanticVersion>,
    pub invalid_min_supported_version: bool,
    pub installer_type: InstallerType,
    pub arch_unavailable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseNoteEntry {
    pub version: String,
    pub release_date: Option<String>,
    pub release_notes: String,
    pub mandatory: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseDetail {
    pub version: String,
    pub raw_version: String,
    pub channel: UpdateChannel,
    pub release_date: Option<String>,
    pub release_notes: String,
    pub download_url: Option<String>,
    pub fallback_url: Option<String>,
    pub sha256: Option<String>,
    pub file_size: Option<u64>,
    pub mandatory: bool,
    pub min_supported_version: Option<String>,
    pub installer_type: InstallerType,
}

impl From<&DocsReleaseInfo> for ReleaseDetail {
    fn from(info: &DocsReleaseInfo) -> Self {
        Self {
            version: info.version.normalized_string(),
            raw_version: info.raw_version.clone(),
            channel: info.channel,
            release_date: info.release_date.clone(),
            release_notes: info.release_notes.clone(),
            download_url: info.download_url.clone(),
            fallback_url: info.fallback_url.clone(),
            sha256: info.sha256.clone(),
            file_size: info.file_size,
            mandatory: info.mandatory,
            min_supported_version: info
                .min_supported_version
                .as_ref()
                .map(SemanticVersion::normalized_string),
            installer_type: info.installer_type,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseCheckStatus {
    Success,
    NoReleases,
    TruncatedUncertain,
    NetworkError,
    Timeout,
    InvalidResponse,
}

#[derive(Debug, Clone)]
pub struct ReleaseFetchOutcome {
    pub status: ReleaseCheckStatus,
    pub source_kind: UpdateSourceKind,
    pub latest_release: Option<DocsReleaseInfo>,
    pub all_releases: Vec<DocsReleaseInfo>,
    pub history_truncated: bool,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResponse {
    pub status: ReleaseCheckStatus,
    pub source_kind: UpdateSourceKind,
    pub current_version: String,
    pub channel: UpdateChannel,
    pub is_update_available: bool,
    pub is_mandatory: bool,
    pub below_min_supported: bool,
    pub is_skipped: bool,
    pub supports_in_app_install: bool,
    pub history_truncated: bool,
    pub latest_release: Option<ReleaseDetail>,
    pub included_releases: Vec<ReleaseNoteEntry>,
    pub aggregated_release_notes: String,
    pub manual_download_url: String,
    pub in_app_unavailable_reason: Option<String>,
    pub error_message: Option<String>,
    pub checked_at: String,
}

#[derive(Debug, Clone)]
pub struct UpdateClientOptions {
    pub endpoint: UpdateEndpoint,
    pub page_size: usize,
    pub max_pages: usize,
    pub metadata_timeout: Duration,
    pub user_agent: String,
}

impl UpdateClientOptions {
    pub fn resolve(setting_override: Option<&str>) -> Result<Self> {
        let endpoint = resolve_update_endpoint(setting_override)?;
        let page_size = match endpoint {
            UpdateEndpoint::Strapi(_) => DEFAULT_STRAPI_PAGE_SIZE,
            UpdateEndpoint::GithubReleases(_) => DEFAULT_GITHUB_PAGE_SIZE,
        };
        Ok(Self {
            endpoint,
            page_size,
            max_pages: DEFAULT_MAX_METADATA_PAGES,
            metadata_timeout: DEFAULT_METADATA_TIMEOUT,
            user_agent: DEFAULT_USER_AGENT.to_string(),
        })
    }
}

#[derive(Debug)]
pub enum SafeHttpError {
    Cancelled,
    Timeout,
    SecurityRejected,
    Network,
}

/// Performs an HTTP GET with manual hop-by-hop redirect validation.
/// Every hop (initial URL and each `Location` redirect) is validated for HTTPS
/// (loopback HTTP only when `allow_loopback` is true), DNS-resolved to verify
/// all returned IPs are public/allowed, and pinned via `resolve_to_addrs` to
/// prevent DNS rebinding and protocol downgrade.
fn build_pinned_no_proxy_client(
    host: &str,
    resolved_addrs: &[std::net::SocketAddr],
) -> std::result::Result<reqwest::Client, SafeHttpError> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .resolve_to_addrs(host, resolved_addrs)
        .build()
        .map_err(|_| SafeHttpError::Network)
}

#[allow(clippy::too_many_arguments)]
pub async fn send_safe_get_with_redirects(
    initial_url: &str,
    label: &str,
    allow_loopback: bool,
    accept_header: Option<&str>,
    user_agent: &str,
    deadline: tokio::time::Instant,
    max_redirects: usize,
    cancel: Option<&CancellationToken>,
) -> std::result::Result<(reqwest::Response, String), SafeHttpError> {
    let mut current_url = initial_url.trim().to_string();

    for hop in 0..=max_redirects {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(SafeHttpError::Cancelled);
        }

        let target = tokio::select! {
            biased;
            _ = async {
                if let Some(token) = cancel {
                    token.cancelled().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => return Err(SafeHttpError::Cancelled),
            res = tokio::time::timeout_at(
                deadline,
                resolve_and_validate_transfer_url(&current_url, label, allow_loopback),
            ) => match res {
                Ok(Ok(target)) => target,
                Ok(Err(_)) => return Err(SafeHttpError::SecurityRejected),
                Err(_) => return Err(SafeHttpError::Timeout),
            }
        };

        let client = build_pinned_no_proxy_client(&target.host, &target.resolved_addrs)?;

        let mut request = client
            .get(target.url.clone())
            .header(USER_AGENT, user_agent);
        if let Some(accept) = accept_header {
            request = request.header(ACCEPT, accept);
        }

        let response = tokio::select! {
            biased;
            _ = async {
                if let Some(token) = cancel {
                    token.cancelled().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => return Err(SafeHttpError::Cancelled),
            res = tokio::time::timeout_at(deadline, request.send()) => match res {
                Ok(Ok(resp)) => resp,
                Ok(Err(err)) => {
                    if err.is_timeout() {
                        return Err(SafeHttpError::Timeout);
                    }
                    return Err(SafeHttpError::Network);
                }
                Err(_) => return Err(SafeHttpError::Timeout),
            }
        };

        if response.status().is_redirection() {
            if hop >= max_redirects {
                return Err(SafeHttpError::SecurityRejected);
            }
            let Some(location) = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
            else {
                return Err(SafeHttpError::SecurityRejected);
            };
            let next = target
                .url
                .join(location)
                .map_err(|_| SafeHttpError::SecurityRejected)?;
            current_url = next.to_string();
            continue;
        }

        return Ok((response, current_url));
    }

    Err(SafeHttpError::SecurityRejected)
}

/// Resolves the update metadata endpoint using the open-source clean precedence:
/// 1. Explicit runtime setting override (`AppSettings.update.api_base_url`) -> Strapi v4/v5
/// 2. Runtime environment override (`CPAH_UPDATE_ENDPOINT`) -> Strapi v4/v5
/// 3. Compile-time injected endpoint (`option_env!("CPAH_UPDATE_ENDPOINT")`) -> Strapi v4/v5
/// 4. Public GitHub Releases API (default for open-source builds, overridable via `CPAH_GITHUB_RELEASES_API_URL`)
pub fn resolve_update_endpoint(setting_override: Option<&str>) -> Result<UpdateEndpoint> {
    if let Some(value) = setting_override.map(str::trim).filter(|v| !v.is_empty()) {
        return Ok(UpdateEndpoint::Strapi(validate_service_base_url(
            value,
            "更新服务地址",
        )?));
    }
    if let Ok(env_value) = std::env::var(UPDATE_ENDPOINT_ENV_VAR) {
        let trimmed = env_value.trim();
        if !trimmed.is_empty() {
            return Ok(UpdateEndpoint::Strapi(validate_service_base_url(
                trimmed,
                "更新服务地址",
            )?));
        }
    }
    if let Some(compiled) = COMPILE_TIME_UPDATE_ENDPOINT
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return Ok(UpdateEndpoint::Strapi(validate_service_base_url(
            compiled,
            "更新服务地址",
        )?));
    }
    if let Ok(gh_override) = std::env::var(GITHUB_RELEASES_API_ENV_VAR) {
        let trimmed = gh_override.trim();
        if !trimmed.is_empty() {
            return Ok(UpdateEndpoint::GithubReleases(validate_service_base_url(
                trimmed,
                "GitHub Releases API 地址",
            )?));
        }
    }
    Ok(UpdateEndpoint::GithubReleases(
        DEFAULT_GITHUB_RELEASES_API_URL.to_string(),
    ))
}

pub fn build_strapi_query_url(
    base_url: &str,
    channel: UpdateChannel,
    page: usize,
    page_size: usize,
) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let size = if page_size == 0 {
        DEFAULT_STRAPI_PAGE_SIZE
    } else {
        page_size
    };
    let page_num = page.max(1);
    let separator = if base.contains('?') { '&' } else { '?' };
    format!(
        "{base}{separator}filters[channel][$eq]={}&sort[0]=publishedAt:desc&pagination[page]={page_num}&pagination[pageSize]={size}",
        channel.as_str()
    )
}

pub fn build_github_query_url(base_url: &str, page: usize, page_size: usize) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let size = if page_size == 0 {
        DEFAULT_GITHUB_PAGE_SIZE
    } else {
        page_size
    };
    let page_num = page.max(1);
    let separator = if base.contains('?') { '&' } else { '?' };
    format!("{base}{separator}per_page={size}&page={page_num}")
}

pub async fn fetch_releases(
    options: &UpdateClientOptions,
    channel: UpdateChannel,
) -> ReleaseFetchOutcome {
    let source_kind = options.endpoint.kind();
    let allow_loopback = options.endpoint.allow_loopback_downloads();
    let timeout = if options.metadata_timeout.is_zero() {
        DEFAULT_METADATA_TIMEOUT
    } else {
        options.metadata_timeout
    };
    let max_pages = options.max_pages.max(1);

    let mut all_releases: Vec<DocsReleaseInfo> = Vec::new();
    let mut github_raw_pages: Vec<String> = Vec::new();
    let mut history_truncated = false;

    for page in 1..=max_pages {
        let deadline = tokio::time::Instant::now() + timeout;
        let (request_url, accept_header) = match &options.endpoint {
            UpdateEndpoint::Strapi(base) => (
                build_strapi_query_url(base, channel, page, options.page_size),
                "application/json",
            ),
            UpdateEndpoint::GithubReleases(base) => (
                build_github_query_url(base, page, options.page_size),
                "application/vnd.github+json",
            ),
        };

        let (response, _) = match send_safe_get_with_redirects(
            &request_url,
            "更新服务地址",
            allow_loopback,
            Some(accept_header),
            &options.user_agent,
            deadline,
            MAX_SAFE_REDIRECTS,
            None,
        )
        .await
        {
            Ok(pair) => pair,
            Err(SafeHttpError::Timeout) => {
                return ReleaseFetchOutcome {
                    status: ReleaseCheckStatus::Timeout,
                    source_kind,
                    latest_release: None,
                    all_releases: Vec::new(),
                    history_truncated: false,
                    error_message: Some("检查更新超时，请稍后重试或前往发布页查看。".to_string()),
                };
            }
            Err(SafeHttpError::SecurityRejected) => {
                return ReleaseFetchOutcome {
                    status: ReleaseCheckStatus::NetworkError,
                    source_kind,
                    latest_release: None,
                    all_releases: Vec::new(),
                    history_truncated: false,
                    error_message: Some(
                        "更新服务器返回了不安全的跳转地址，已拒绝连接。".to_string(),
                    ),
                };
            }
            Err(SafeHttpError::Network | SafeHttpError::Cancelled) => {
                return ReleaseFetchOutcome {
                    status: ReleaseCheckStatus::NetworkError,
                    source_kind,
                    latest_release: None,
                    all_releases: Vec::new(),
                    history_truncated: false,
                    error_message: Some("无法连接更新服务器，请检查网络连接后重试。".to_string()),
                };
            }
        };

        let status = response.status();
        if !status.is_success() {
            let message = if status.as_u16() == 404 {
                "更新服务暂未就绪，请稍后重试或前往发布页手动下载。".to_string()
            } else {
                format!(
                    "更新服务器返回异常状态（HTTP {}），请稍后重试。",
                    status.as_u16()
                )
            };
            return ReleaseFetchOutcome {
                status: ReleaseCheckStatus::NetworkError,
                source_kind,
                latest_release: None,
                all_releases: Vec::new(),
                history_truncated: false,
                error_message: Some(message),
            };
        }

        let body = match tokio::time::timeout_at(deadline, response.text()).await {
            Ok(Ok(body)) => body,
            Ok(Err(error)) => {
                return ReleaseFetchOutcome {
                    status: if error.is_timeout() {
                        ReleaseCheckStatus::Timeout
                    } else {
                        ReleaseCheckStatus::NetworkError
                    },
                    source_kind,
                    latest_release: None,
                    all_releases: Vec::new(),
                    history_truncated: false,
                    error_message: Some(if error.is_timeout() {
                        "读取更新信息超时，请稍后重试。".to_string()
                    } else {
                        "读取更新信息失败，请检查网络连接后重试。".to_string()
                    }),
                };
            }
            Err(_) => {
                return ReleaseFetchOutcome {
                    status: ReleaseCheckStatus::Timeout,
                    source_kind,
                    latest_release: None,
                    all_releases: Vec::new(),
                    history_truncated: false,
                    error_message: Some("读取更新信息超时，请稍后重试。".to_string()),
                };
            }
        };

        match &options.endpoint {
            UpdateEndpoint::Strapi(_) => {
                let page_parsed = match parse_strapi_page(&body, Some(channel)) {
                    Ok(parsed) => parsed,
                    Err(msg) => {
                        return ReleaseFetchOutcome {
                            status: ReleaseCheckStatus::InvalidResponse,
                            source_kind,
                            latest_release: None,
                            all_releases: Vec::new(),
                            history_truncated: false,
                            error_message: Some(msg),
                        };
                    }
                };
                let raw_count = page_parsed.raw_item_count;
                let page_count = page_parsed.page_count;
                all_releases.extend(page_parsed.releases);

                if let Some(total_pages) = page_count {
                    if page >= total_pages {
                        break;
                    }
                    if page == max_pages {
                        history_truncated = true;
                        break;
                    }
                } else {
                    if raw_count < options.page_size || raw_count == 0 {
                        break;
                    }
                    if page == max_pages {
                        history_truncated = true;
                        break;
                    }
                }
            }
            UpdateEndpoint::GithubReleases(_) => {
                let page_parsed = match parse_github_page(&body, channel, current_target_arch()) {
                    Ok(parsed) => parsed,
                    Err(msg) => {
                        return ReleaseFetchOutcome {
                            status: ReleaseCheckStatus::InvalidResponse,
                            source_kind,
                            latest_release: None,
                            all_releases: Vec::new(),
                            history_truncated: false,
                            error_message: Some(msg),
                        };
                    }
                };
                let raw_count = page_parsed.raw_item_count;
                all_releases.extend(page_parsed.releases);
                github_raw_pages.push(body);

                if raw_count < options.page_size || raw_count == 0 {
                    break;
                }
                if page == max_pages {
                    history_truncated = true;
                    break;
                }
            }
        }
    }

    if all_releases.is_empty() {
        if history_truncated {
            return ReleaseFetchOutcome {
                status: ReleaseCheckStatus::TruncatedUncertain,
                source_kind,
                latest_release: None,
                all_releases: Vec::new(),
                history_truncated: true,
                error_message: Some(TRUNCATED_UNCERTAIN_MESSAGE.to_string()),
            };
        }
        return ReleaseFetchOutcome {
            status: ReleaseCheckStatus::NoReleases,
            source_kind,
            latest_release: None,
            all_releases: Vec::new(),
            history_truncated: false,
            error_message: Some("当前渠道暂无可用发布版本。".to_string()),
        };
    }

    // Merge duplicate versions FIRST (preserving mandatory & strictest minSupportedVersion)
    // and sort descending by SemVer 2.0 across ALL fetched pages.
    let mut all_releases = merge_and_sort_releases(all_releases);
    let mut latest = all_releases.first().cloned();

    // For GitHub Releases, resolve SHA256SUMS.txt for the highest version using hop-by-hop safe GET.
    if source_kind == UpdateSourceKind::GithubReleases
        && let Some(latest_ref) = latest.as_mut()
        && latest_ref.sha256.is_none()
        && latest_ref.download_url.is_some()
        && let Some((asset_name, sums_url)) = github_raw_pages.iter().find_map(|raw| {
            extract_github_sha256sums_target(
                raw,
                &latest_ref.raw_version,
                &latest_ref.version,
                current_target_arch(),
            )
        })
    {
        let sums_deadline = tokio::time::Instant::now() + timeout;
        if let Some(sha) = fetch_sha256_from_sums(
            &sums_url,
            &asset_name,
            allow_loopback,
            &options.user_agent,
            sums_deadline,
        )
        .await
        {
            latest_ref.sha256 = Some(sha.clone());
            if let Some(first) = all_releases.first_mut()
                && first.version == latest_ref.version
            {
                first.sha256 = Some(sha);
            }
        }
    }

    ReleaseFetchOutcome {
        status: ReleaseCheckStatus::Success,
        source_kind,
        latest_release: latest,
        all_releases,
        history_truncated,
        error_message: None,
    }
}

pub(crate) fn has_valid_sha256_str(sha: Option<&str>) -> bool {
    sha.map(str::trim)
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn has_complete_download(release: &DocsReleaseInfo) -> bool {
    release
        .download_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty())
        && has_valid_sha256_str(release.sha256.as_deref())
}

/// Merges duplicate records representing the exact same SemVer 2.0 version (e.g. `1.5.6` and `v1.5.6`)
/// BEFORE deduplication so `mandatory`, strictest `minSupportedVersion`, invalid-min flags,
/// and complete downloadable metadata are never lost.
fn merge_and_sort_releases(releases: Vec<DocsReleaseInfo>) -> Vec<DocsReleaseInfo> {
    let mut merged: Vec<DocsReleaseInfo> = Vec::new();
    for item in releases {
        if let Some(existing) = merged.iter_mut().find(|r| r.version == item.version) {
            let combined_mandatory = existing.mandatory || item.mandatory;
            let combined_invalid_min =
                existing.invalid_min_supported_version || item.invalid_min_supported_version;
            let combined_min = match (
                existing.min_supported_version.clone(),
                item.min_supported_version.clone(),
            ) {
                (Some(a), Some(b)) => Some(if a >= b { a } else { b }),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };

            let existing_complete = has_complete_download(existing);
            let item_complete = has_complete_download(&item);
            if !existing_complete && item_complete {
                let prev_notes = existing.release_notes.clone();
                let prev_date = existing.release_date.clone();
                let prev_fallback = existing.fallback_url.clone();
                *existing = item;
                if existing.release_notes.is_empty() && !prev_notes.is_empty() {
                    existing.release_notes = prev_notes;
                }
                if existing.release_date.is_none() {
                    existing.release_date = prev_date;
                }
                if existing.fallback_url.is_none() {
                    existing.fallback_url = prev_fallback;
                }
            } else {
                if existing.release_notes.is_empty() && !item.release_notes.is_empty() {
                    existing.release_notes = item.release_notes;
                }
                if existing.release_date.is_none() {
                    existing.release_date = item.release_date;
                }
                if existing.fallback_url.is_none() {
                    existing.fallback_url = item.fallback_url;
                }
            }
            existing.mandatory = combined_mandatory;
            existing.min_supported_version = combined_min;
            existing.invalid_min_supported_version = combined_invalid_min;
        } else {
            merged.push(item);
        }
    }
    merged.sort_by(|a, b| b.version.cmp(&a.version));
    merged
}

struct ParsedPage {
    releases: Vec<DocsReleaseInfo>,
    raw_item_count: usize,
    page_count: Option<usize>,
}

fn parse_strapi_page(
    json: &str,
    requested_channel: Option<UpdateChannel>,
) -> std::result::Result<ParsedPage, String> {
    if json.trim().is_empty() {
        return Err("更新元数据响应为空。".to_string());
    }

    let root: Value =
        serde_json::from_str(json).map_err(|_| "更新元数据格式无效，请稍后重试。".to_string())?;

    let Some(data) = root.get("data") else {
        return Err("更新元数据缺少 data 字段。".to_string());
    };

    let items: Vec<&serde_json::Map<String, Value>> = match data {
        Value::Array(arr) => arr.iter().filter_map(Value::as_object).collect(),
        Value::Object(obj) => vec![obj],
        _ => return Err("更新元数据 data 字段格式不正确。".to_string()),
    };

    let raw_item_count = items.len();
    let page_count = root
        .get("meta")
        .and_then(|meta| meta.get("pagination"))
        .and_then(|pg| pg.get("pageCount"))
        .and_then(Value::as_u64)
        .map(|v| v as usize);

    let releases: Vec<DocsReleaseInfo> = items
        .into_iter()
        .filter_map(|item| parse_single_strapi_item(item, requested_channel))
        .collect();

    Ok(ParsedPage {
        releases,
        raw_item_count,
        page_count,
    })
}

/// Parses a single Strapi v4 (`data[].attributes`) or Strapi v5 (`data[]` flat) JSON payload
/// and selects the highest SemVer 2.0 release regardless of `publishedAt` order.
#[cfg(test)]
pub fn parse_strapi_releases_json(
    json: &str,
    requested_channel: Option<UpdateChannel>,
) -> ReleaseFetchOutcome {
    let parsed = match parse_strapi_page(json, requested_channel) {
        Ok(page) => page,
        Err(msg) => {
            return ReleaseFetchOutcome {
                status: ReleaseCheckStatus::InvalidResponse,
                source_kind: UpdateSourceKind::Strapi,
                latest_release: None,
                all_releases: Vec::new(),
                history_truncated: false,
                error_message: Some(msg),
            };
        }
    };

    let releases = merge_and_sort_releases(parsed.releases);
    if releases.is_empty() {
        return ReleaseFetchOutcome {
            status: ReleaseCheckStatus::NoReleases,
            source_kind: UpdateSourceKind::Strapi,
            latest_release: None,
            all_releases: Vec::new(),
            history_truncated: false,
            error_message: Some("当前渠道暂无可用发布版本。".to_string()),
        };
    }

    let latest = releases.first().cloned();

    ReleaseFetchOutcome {
        status: ReleaseCheckStatus::Success,
        source_kind: UpdateSourceKind::Strapi,
        latest_release: latest,
        all_releases: releases,
        history_truncated: false,
        error_message: None,
    }
}

fn parse_single_strapi_item(
    item: &serde_json::Map<String, Value>,
    requested_channel: Option<UpdateChannel>,
) -> Option<DocsReleaseInfo> {
    // Strapi v4 nests fields inside "attributes"; Strapi v5 exposes them directly.
    let fields = item
        .get("attributes")
        .and_then(Value::as_object)
        .unwrap_or(item);

    let raw_version = read_string(fields, "version")?;
    let version = SemanticVersion::try_parse(&raw_version)?;

    // Strictly validate channel: absent/null defaults to requested channel; any explicit string
    // (including empty/whitespace) must be a valid channel ("stable" or "preview") matching
    // requested_channel; non-strings, blank strings, or unknown channels are rejected.
    let channel = match fields.get("channel") {
        Some(Value::Null) | None => requested_channel.unwrap_or(UpdateChannel::Stable),
        Some(Value::String(raw_ch)) => {
            if raw_ch.trim().is_empty() {
                return None;
            }
            let parsed = UpdateChannel::parse_loose(raw_ch)?;
            if let Some(expected) = requested_channel
                && parsed != expected
            {
                return None;
            }
            parsed
        }
        Some(_) => return None,
    };

    // Validate fileSize strictly: absent/null -> Ok(None); positive integer -> Ok(Some(n));
    // explicit 0 / negative / non-numeric string / non-number -> reject item as malformed metadata.
    let file_size = parse_strict_file_size(fields, "fileSize").ok()?;

    // Never silently ignore a malformed non-empty minSupportedVersion: flag it conservatively.
    let (min_supported_version, invalid_min_supported_version) =
        match fields.get("minSupportedVersion") {
            None | Some(Value::Null) => (None, false),
            Some(Value::String(raw)) if raw.trim().is_empty() => (None, false),
            Some(Value::String(raw)) => match SemanticVersion::try_parse(raw) {
                Some(ver) => (Some(ver), false),
                None => (None, true),
            },
            Some(_) => (None, true),
        };

    let download_url = read_string(fields, "downloadUrl");
    let fallback_url = read_string(fields, "fallbackUrl");
    let installer_type = InstallerType::parse_or_infer(
        read_string(fields, "installerType").as_deref(),
        download_url.as_deref().or(fallback_url.as_deref()),
    );

    Some(DocsReleaseInfo {
        version,
        raw_version,
        channel,
        release_date: read_string(fields, "releaseDate"),
        release_notes: read_string(fields, "releaseNotes").unwrap_or_default(),
        download_url,
        fallback_url,
        sha256: read_string(fields, "sha256"),
        file_size,
        mandatory: read_bool(fields, "mandatory"),
        min_supported_version,
        invalid_min_supported_version,
        installer_type,
        arch_unavailable: false,
    })
}

fn parse_github_page(
    json: &str,
    channel: UpdateChannel,
    target_arch: &str,
) -> std::result::Result<ParsedPage, String> {
    if json.trim().is_empty() {
        return Err("更新元数据响应为空。".to_string());
    }

    let root: Value =
        serde_json::from_str(json).map_err(|_| "更新元数据格式无效，请稍后重试。".to_string())?;

    let items: Vec<&serde_json::Map<String, Value>> = match &root {
        Value::Array(arr) => arr.iter().filter_map(Value::as_object).collect(),
        Value::Object(obj) => vec![obj],
        _ => return Err("更新元数据格式不正确。".to_string()),
    };

    let raw_item_count = items.len();
    let mut releases = Vec::new();
    for item in items {
        if read_bool(item, "draft") {
            continue;
        }
        let is_prerelease = read_bool(item, "prerelease");
        let Some(tag_name) = read_string(item, "tag_name") else {
            continue;
        };
        let Some(version) = SemanticVersion::try_parse(&tag_name) else {
            continue;
        };
        let effective_prerelease = is_prerelease || version.is_prerelease();
        if channel == UpdateChannel::Stable && effective_prerelease {
            continue;
        }

        let release_date = read_string(item, "published_at")
            .or_else(|| read_string(item, "created_at"))
            .map(|raw| raw.split('T').next().unwrap_or(&raw).to_string());
        let html_url = read_string(item, "html_url");
        let release_notes = read_string(item, "body").unwrap_or_default();

        let (download_url, file_size, installer_type) =
            select_github_windows_asset_for_arch(item, &version, target_arch);
        let has_any_assets = item
            .get("assets")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        let arch_unavailable = has_any_assets && download_url.is_none();

        releases.push(DocsReleaseInfo {
            version,
            raw_version: tag_name,
            channel: if effective_prerelease {
                UpdateChannel::Preview
            } else {
                UpdateChannel::Stable
            },
            release_date,
            release_notes,
            download_url,
            fallback_url: html_url,
            sha256: None,
            file_size,
            mandatory: false,
            min_supported_version: None,
            invalid_min_supported_version: false,
            installer_type,
            arch_unavailable,
        });
    }

    Ok(ParsedPage {
        releases,
        raw_item_count,
        page_count: None,
    })
}

/// Parses a public GitHub Releases API JSON array (or single release object) into
/// `ReleaseFetchOutcome` with channel filtering and SemVer 2.0 sorting.
#[cfg(test)]
pub fn parse_github_releases_json(json: &str, channel: UpdateChannel) -> ReleaseFetchOutcome {
    let parsed = match parse_github_page(json, channel, current_target_arch()) {
        Ok(page) => page,
        Err(msg) => {
            return ReleaseFetchOutcome {
                status: ReleaseCheckStatus::InvalidResponse,
                source_kind: UpdateSourceKind::GithubReleases,
                latest_release: None,
                all_releases: Vec::new(),
                history_truncated: false,
                error_message: Some(msg),
            };
        }
    };

    let releases = merge_and_sort_releases(parsed.releases);
    if releases.is_empty() {
        return ReleaseFetchOutcome {
            status: ReleaseCheckStatus::NoReleases,
            source_kind: UpdateSourceKind::GithubReleases,
            latest_release: None,
            all_releases: Vec::new(),
            history_truncated: false,
            error_message: Some("当前渠道暂无可用发布版本。".to_string()),
        };
    }

    let latest = releases.first().cloned();

    ReleaseFetchOutcome {
        status: ReleaseCheckStatus::Success,
        source_kind: UpdateSourceKind::GithubReleases,
        latest_release: latest,
        all_releases: releases,
        history_truncated: false,
        error_message: None,
    }
}

pub fn current_target_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else {
        "x64"
    }
}

fn arch_aliases(target_arch: &str) -> &'static [&'static str] {
    match target_arch {
        "x64" => &["x64", "x86_64", "amd64"],
        "arm64" => &["arm64", "aarch64"],
        "x86" => &["x86", "i686"],
        _ => &[],
    }
}

fn is_valid_msi_locale_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let Some(lang) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    match (parts.next(), parts.next()) {
        (None, _) => true,
        (Some(region), None) => {
            (2..=4).contains(&region.len()) && region.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        _ => false,
    }
}

/// Strictly validates that a GitHub release asset filename matches an official main
/// CPAH Docs Windows release artifact for `release_version` and `target_arch`.
/// Aligns with both `scripts/release.ps1` portable names and Tauri CLI 2.11.4 NSIS/MSI names
/// (`CPAH Docs_<ver>_<arch>-setup.exe`, `CPAH Docs_<ver>_<arch>_<locale>.msi`, plus hyphen/dot variants).
/// Rejects helper executables (e.g. `CPAH-Docs-helper-x64.exe`), other products,
/// mismatched versions, and mismatched architectures.
pub fn is_matching_main_windows_asset(
    file_name: &str,
    release_version: &SemanticVersion,
    target_arch: &str,
) -> bool {
    let lower = file_name.trim().to_ascii_lowercase();
    let (stem, is_msi) = if let Some(s) = lower.strip_suffix(".exe") {
        (s, false)
    } else if let Some(s) = lower.strip_suffix(".msi") {
        (s, true)
    } else {
        return false;
    };

    let ver = release_version.normalized_string().to_ascii_lowercase();
    let aliases = arch_aliases(target_arch);
    if aliases.is_empty() {
        return false;
    }

    for arch in aliases {
        if stem == format!("cpah-docs-v{ver}-windows-{arch}")
            || stem == format!("cpah-docs-{ver}-windows-{arch}")
            || stem == format!("cpah_docs_v{ver}_windows_{arch}")
            || stem == format!("cpah_docs_{ver}_windows_{arch}")
        {
            return true;
        }
        if !is_msi
            && (stem == format!("cpah docs_{ver}_{arch}-setup")
                || stem == format!("cpah-docs_{ver}_{arch}-setup")
                || stem == format!("cpah.docs_{ver}_{arch}-setup")
                || stem == format!("cpah-docs-v{ver}-windows-{arch}-setup"))
        {
            return true;
        }
        if is_msi {
            for prefix in [
                format!("cpah docs_{ver}_{arch}"),
                format!("cpah-docs_{ver}_{arch}"),
                format!("cpah.docs_{ver}_{arch}"),
            ] {
                if stem == prefix {
                    return true;
                }
                if let Some(locale) = stem.strip_prefix(&format!("{prefix}_"))
                    && is_valid_msi_locale_tag(locale)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn asset_installer_priority(kind: InstallerType) -> u8 {
    match kind {
        InstallerType::PortableExe => 0,
        InstallerType::Nsis => 1,
        InstallerType::Msi => 2,
        InstallerType::Zip | InstallerType::Dmg => 3,
    }
}

fn select_github_windows_asset_entry(
    release: &serde_json::Map<String, Value>,
    release_version: &SemanticVersion,
    target_arch: &str,
) -> Option<(String, String, Option<u64>, InstallerType)> {
    let assets = release.get("assets").and_then(Value::as_array)?;

    let mut best: Option<(u8, String, String, Option<u64>, InstallerType)> = None;
    for asset in assets.iter().filter_map(Value::as_object) {
        let Some(name) = read_string(asset, "name") else {
            continue;
        };
        let Some(url) = read_string(asset, "browser_download_url") else {
            continue;
        };
        if !is_matching_main_windows_asset(&name, release_version, target_arch) {
            continue;
        }
        let Ok(size) = parse_strict_file_size(asset, "size") else {
            continue;
        };
        let kind = InstallerType::parse_or_infer(None, Some(&name));
        let priority = asset_installer_priority(kind);
        if best
            .as_ref()
            .is_none_or(|(best_prio, ..)| priority < *best_prio)
        {
            best = Some((priority, name, url, size, kind));
        }
    }

    best.map(|(_, name, url, size, kind)| (name, url, size, kind))
}

/// Strictly selects a main CPAH Docs Windows executable/installer asset matching product,
/// version, AND exact target CPU architecture (preferring portable_exe > nsis > msi).
/// Rejects invalid/zero asset sizes.
pub fn select_github_windows_asset_for_arch(
    release: &serde_json::Map<String, Value>,
    release_version: &SemanticVersion,
    target_arch: &str,
) -> (Option<String>, Option<u64>, InstallerType) {
    match select_github_windows_asset_entry(release, release_version, target_arch) {
        Some((_, url, size, kind)) => (Some(url), size, kind),
        None => (None, None, InstallerType::PortableExe),
    }
}

fn extract_github_sha256sums_target(
    json: &str,
    tag_name: &str,
    release_version: &SemanticVersion,
    target_arch: &str,
) -> Option<(String, String)> {
    let root: Value = serde_json::from_str(json).ok()?;
    let items: Vec<&serde_json::Map<String, Value>> = match &root {
        Value::Array(arr) => arr.iter().filter_map(Value::as_object).collect(),
        Value::Object(obj) => vec![obj],
        _ => return None,
    };

    let release = items
        .into_iter()
        .find(|item| read_string(item, "tag_name").as_deref() == Some(tag_name))?;
    let assets = release.get("assets").and_then(Value::as_array)?;

    let (exe_name, _, _, _) =
        select_github_windows_asset_entry(release, release_version, target_arch)?;

    let sums_url = assets
        .iter()
        .filter_map(Value::as_object)
        .find(|asset| {
            read_string(asset, "name")
                .is_some_and(|name| name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        })
        .and_then(|asset| read_string(asset, "browser_download_url"))?;

    Some((exe_name, sums_url))
}

async fn fetch_sha256_from_sums(
    sums_url: &str,
    asset_name: &str,
    allow_loopback: bool,
    user_agent: &str,
    deadline: tokio::time::Instant,
) -> Option<String> {
    let (resp, _) = send_safe_get_with_redirects(
        sums_url,
        "校验文件地址",
        allow_loopback,
        Some("text/plain"),
        user_agent,
        deadline,
        MAX_SAFE_REDIRECTS,
        None,
    )
    .await
    .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = tokio::time::timeout_at(deadline, resp.text())
        .await
        .ok()?
        .ok()?;
    parse_sha256sums_entry(&text, asset_name)
}

pub fn parse_sha256sums_entry(contents: &str, asset_name: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Split only on the first whitespace so filenames with spaces (e.g.
        // `CPAH Docs_1.5.5_x64-setup.exe`) are preserved intact.
        let Some((hash, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let clean_name = rest.trim().trim_start_matches('*');
        if clean_name.eq_ignore_ascii_case(asset_name)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn read_string(fields: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let value = fields.get(key)?;
    if value.is_null() {
        return None;
    }
    let text = match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn read_bool(fields: &serde_json::Map<String, Value>, key: &str) -> bool {
    let Some(value) = fields.get(key) else {
        return false;
    };
    match value {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().is_some_and(|v| v != 0),
        Value::String(s) => s.trim().eq_ignore_ascii_case("true") || s.trim() == "1",
        _ => false,
    }
}

/// Strictly parses Strapi BigInteger / JSON integer `fileSize`:
/// - Absent or null -> `Ok(None)`
/// - Positive integer (> 0) or positive decimal string (> 0) -> `Ok(Some(n))`
/// - Empty/whitespace string, zero, negative, float, or non-numeric string -> `Err(())`
fn parse_strict_file_size(
    fields: &serde_json::Map<String, Value>,
    key: &str,
) -> std::result::Result<Option<u64>, ()> {
    let Some(value) = fields.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let parsed = match value {
        Value::Number(n) => n.as_u64().ok_or(())?,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err(());
            }
            trimmed.parse::<u64>().map_err(|_| ())?
        }
        _ => return Err(()),
    };
    if parsed == 0 {
        return Err(());
    }
    Ok(Some(parsed))
}

pub fn build_update_check_response(
    current_version_raw: &str,
    channel: UpdateChannel,
    outcome: &ReleaseFetchOutcome,
    skipped_version: Option<&str>,
    is_windows_platform: bool,
) -> UpdateCheckResponse {
    let current_semver = SemanticVersion::try_parse(current_version_raw);
    let current_version = current_semver
        .as_ref()
        .map(SemanticVersion::normalized_string)
        .unwrap_or_else(|| current_version_raw.trim().to_string());
    let checked_at = chrono::Utc::now().to_rfc3339();

    if outcome.status != ReleaseCheckStatus::Success {
        let effective_status = if outcome.history_truncated
            && matches!(
                outcome.status,
                ReleaseCheckStatus::NoReleases | ReleaseCheckStatus::TruncatedUncertain
            ) {
            ReleaseCheckStatus::TruncatedUncertain
        } else {
            outcome.status
        };
        let effective_error = if effective_status == ReleaseCheckStatus::TruncatedUncertain {
            Some(TRUNCATED_UNCERTAIN_MESSAGE.to_string())
        } else {
            outcome.error_message.clone()
        };
        return UpdateCheckResponse {
            status: effective_status,
            source_kind: outcome.source_kind,
            current_version,
            channel,
            is_update_available: false,
            is_mandatory: false,
            below_min_supported: false,
            is_skipped: false,
            supports_in_app_install: is_windows_platform,
            history_truncated: outcome.history_truncated,
            latest_release: None,
            included_releases: Vec::new(),
            aggregated_release_notes: String::new(),
            manual_download_url: DEFAULT_RELEASES_PAGE_URL.to_string(),
            in_app_unavailable_reason: None,
            error_message: effective_error,
            checked_at,
        };
    }

    let Some(latest) = outcome.latest_release.as_ref() else {
        let (status, error_message) = if outcome.history_truncated {
            (
                ReleaseCheckStatus::TruncatedUncertain,
                Some(TRUNCATED_UNCERTAIN_MESSAGE.to_string()),
            )
        } else {
            (
                ReleaseCheckStatus::NoReleases,
                Some("当前渠道暂无可用发布版本。".to_string()),
            )
        };
        return UpdateCheckResponse {
            status,
            source_kind: outcome.source_kind,
            current_version,
            channel,
            is_update_available: false,
            is_mandatory: false,
            below_min_supported: false,
            is_skipped: false,
            supports_in_app_install: is_windows_platform,
            history_truncated: outcome.history_truncated,
            latest_release: None,
            included_releases: Vec::new(),
            aggregated_release_notes: String::new(),
            manual_download_url: DEFAULT_RELEASES_PAGE_URL.to_string(),
            in_app_unavailable_reason: None,
            error_message,
            checked_at,
        };
    };

    let is_update_available = current_semver
        .as_ref()
        .is_some_and(|local| latest.version > *local);

    let mut included_releases = Vec::new();
    let mut below_min_supported = false;
    let mut saw_invalid_min = false;
    if is_update_available && let Some(local) = current_semver.as_ref() {
        let mut seen = BTreeSet::new();
        for release in &outcome.all_releases {
            if release.version <= *local {
                continue;
            }
            if release.version > *local && release.version <= latest.version {
                if release.invalid_min_supported_version {
                    saw_invalid_min = true;
                }
                if release
                    .min_supported_version
                    .as_ref()
                    .is_some_and(|min| local < min)
                {
                    below_min_supported = true;
                }
                if seen.insert(release.version.clone()) {
                    included_releases.push(ReleaseNoteEntry {
                        version: release.version.normalized_string(),
                        release_date: release.release_date.clone(),
                        release_notes: normalize_notes(&release.release_notes),
                        mandatory: release.mandatory,
                    });
                }
            }
        }
    }

    // Because server pagination is ordered by `publishedAt:desc`, an older version can appear
    // ahead of a newer or mandatory release. NEVER clear `history_truncated` just because an
    // older version was seen on the fetched pages!
    let effective_truncated = outcome.history_truncated;
    if saw_invalid_min {
        below_min_supported = true;
    }

    let is_mandatory = is_update_available
        && (latest.mandatory
            || below_min_supported
            || saw_invalid_min
            || included_releases.iter().any(|entry| entry.mandatory));

    let aggregated_release_notes = if included_releases.len() > 1 {
        included_releases
            .iter()
            .map(|entry| {
                let header = match entry.release_date.as_deref() {
                    Some(date) if !date.trim().is_empty() => {
                        format!("## v{} ({})", entry.version, date.trim())
                    }
                    _ => format!("## v{}", entry.version),
                };
                if entry.release_notes.is_empty() {
                    header
                } else {
                    format!("{header}\n\n{}", entry.release_notes)
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    } else {
        normalize_notes(&latest.release_notes)
    };

    // Conservative skip rule: never allow skipping if mandatory, invalid minSupportedVersion,
    // or history was truncated before reaching current_version.
    let is_skipped = is_update_available
        && !is_mandatory
        && !effective_truncated
        && skipped_version
            .map(str::trim)
            .and_then(SemanticVersion::try_parse)
            .is_some_and(|skipped| skipped == latest.version);

    let manual_download_url = latest
        .fallback_url
        .as_deref()
        .filter(|url| is_safe_https_url(url))
        .or_else(|| {
            latest
                .download_url
                .as_deref()
                .filter(|url| is_safe_https_url(url))
        })
        .unwrap_or(DEFAULT_RELEASES_PAGE_URL)
        .to_string();

    let has_verified_download = has_complete_download(latest);

    let supports_in_app_install = is_windows_platform
        && has_verified_download
        && matches!(
            latest.installer_type,
            InstallerType::PortableExe | InstallerType::Nsis | InstallerType::Msi
        );

    let in_app_unavailable_reason = if is_update_available && !supports_in_app_install {
        if !is_windows_platform {
            Some("当前系统暂不支持应用内自动安装，请前往下载页手动获取安装包。".to_string())
        } else if latest.arch_unavailable {
            Some("未找到匹配当前系统架构的安装包，请手动前往发布页下载。".to_string())
        } else {
            Some("当前版本缺少完整的应用内校验信息，请前往下载页手动获取安装包。".to_string())
        }
    } else {
        None
    };

    if effective_truncated && !is_update_available {
        return UpdateCheckResponse {
            status: ReleaseCheckStatus::TruncatedUncertain,
            source_kind: outcome.source_kind,
            current_version,
            channel,
            is_update_available: false,
            is_mandatory: false,
            below_min_supported: false,
            is_skipped: false,
            supports_in_app_install: false,
            history_truncated: true,
            latest_release: None,
            included_releases: Vec::new(),
            aggregated_release_notes: String::new(),
            manual_download_url: DEFAULT_RELEASES_PAGE_URL.to_string(),
            in_app_unavailable_reason: None,
            error_message: Some(TRUNCATED_UNCERTAIN_MESSAGE.to_string()),
            checked_at,
        };
    }

    UpdateCheckResponse {
        status: ReleaseCheckStatus::Success,
        source_kind: outcome.source_kind,
        current_version,
        channel,
        is_update_available,
        is_mandatory,
        below_min_supported,
        is_skipped,
        supports_in_app_install,
        history_truncated: effective_truncated,
        latest_release: Some(ReleaseDetail::from(latest)),
        included_releases,
        aggregated_release_notes,
        manual_download_url,
        in_app_unavailable_reason,
        error_message: None,
        checked_at,
    }
}

fn normalize_notes(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

fn is_safe_https_url(url: &str) -> bool {
    reqwest::Url::parse(url.trim())
        .ok()
        .is_some_and(|parsed| parsed.scheme() == "https")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_paginated_strapi_and_github_query_urls() {
        assert_eq!(
            build_strapi_query_url(
                "https://updates.example.com/api/docs-releases",
                UpdateChannel::Stable,
                2,
                25
            ),
            "https://updates.example.com/api/docs-releases?filters[channel][$eq]=stable&sort[0]=publishedAt:desc&pagination[page]=2&pagination[pageSize]=25"
        );
        assert_eq!(
            build_github_query_url(DEFAULT_GITHUB_RELEASES_API_URL, 3, 30),
            "https://api.github.com/repos/lllcy/cpah-docs/releases?per_page=30&page=3"
        );
    }

    #[test]
    fn rejects_invalid_channel_and_zero_or_invalid_file_size() {
        let json = r#"{
          "data": [
            {
              "version": "1.6.0",
              "channel": "beta",
              "downloadUrl": "https://cdn.example.com/a.exe",
              "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            },
            {
              "version": "1.6.1",
              "channel": "stable",
              "fileSize": 0,
              "downloadUrl": "https://cdn.example.com/b.exe",
              "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            },
            {
              "version": "1.6.2",
              "channel": "stable",
              "fileSize": "not-a-number",
              "downloadUrl": "https://cdn.example.com/c.exe",
              "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            },
            {
              "version": "1.5.9",
              "channel": "stable",
              "fileSize": "4096",
              "downloadUrl": "https://cdn.example.com/d.exe",
              "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }
          ]
        }"#;

        let outcome = parse_strapi_releases_json(json, Some(UpdateChannel::Stable));
        assert_eq!(outcome.status, ReleaseCheckStatus::Success);
        assert_eq!(outcome.all_releases.len(), 1);
        assert_eq!(
            outcome
                .latest_release
                .as_ref()
                .unwrap()
                .version
                .normalized_string(),
            "1.5.9"
        );
    }

    #[test]
    fn strictly_matches_github_assets_by_main_pattern_and_excludes_helpers_and_zero_size() {
        let ver = SemanticVersion::parse("1.6.0").unwrap();
        let release: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
            "assets": [
                {
                    "name": "CPAH-Docs-helper-x64.exe",
                    "size": 1000,
                    "browser_download_url": "https://github.com/lllcy/cpah-docs/releases/download/v1.6.0/CPAH-Docs-helper-x64.exe"
                },
                {
                    "name": "CPAH-Docs-v1.6.0-helper-windows-x64.exe",
                    "size": 1000,
                    "browser_download_url": "https://github.com/lllcy/cpah-docs/releases/download/v1.6.0/CPAH-Docs-v1.6.0-helper-windows-x64.exe"
                },
                {
                    "name": "CPAH-Docs-v1.5.9-windows-x64.exe",
                    "size": 1000,
                    "browser_download_url": "https://github.com/lllcy/cpah-docs/releases/download/v1.6.0/CPAH-Docs-v1.5.9-windows-x64.exe"
                },
                {
                    "name": "other-tool-v1.6.0-windows-x64.exe",
                    "size": 1000,
                    "browser_download_url": "https://github.com/lllcy/cpah-docs/releases/download/v1.6.0/other-tool-v1.6.0-windows-x64.exe"
                },
                {
                    "name": "CPAH-Docs-v1.6.0-windows-arm64.exe",
                    "size": 2000,
                    "browser_download_url": "https://github.com/lllcy/cpah-docs/releases/download/v1.6.0/CPAH-Docs-v1.6.0-windows-arm64.exe"
                }
            ]
        }))
        .unwrap();

        let (x64_url, _, _) = select_github_windows_asset_for_arch(&release, &ver, "x64");
        assert!(x64_url.is_none());

        let (arm64_url, arm64_size, _) =
            select_github_windows_asset_for_arch(&release, &ver, "arm64");
        assert_eq!(
            arm64_url.as_deref(),
            Some(
                "https://github.com/lllcy/cpah-docs/releases/download/v1.6.0/CPAH-Docs-v1.6.0-windows-arm64.exe"
            )
        );
        assert_eq!(arm64_size, Some(2000));

        let zero_size_release: serde_json::Map<String, Value> =
            serde_json::from_value(serde_json::json!({
                "assets": [{
                    "name": "CPAH-Docs-v1.6.0-windows-x64.exe",
                    "size": 0,
                    "browser_download_url": "https://github.com/lllcy/cpah-docs/releases/download/v1.6.0/CPAH-Docs-v1.6.0-windows-x64.exe"
                }]
            }))
            .unwrap();
        let (zero_url, _, _) =
            select_github_windows_asset_for_arch(&zero_size_release, &ver, "x64");
        assert!(zero_url.is_none());
    }

    #[test]
    fn merges_duplicate_versions_preserving_mandatory_handles_invalid_min_and_truncation() {
        let dup_json = r#"{
          "data": [
            {
              "version": "1.6.0",
              "channel": "stable",
              "releaseNotes": "Duplicate non-mandatory",
              "downloadUrl": "https://cdn.example.com/CPAH-Docs-v1.6.0-windows-x64.exe",
              "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
              "mandatory": false
            },
            {
              "version": "v1.6.0",
              "channel": "stable",
              "releaseNotes": "Duplicate mandatory",
              "mandatory": true
            }
          ]
        }"#;
        let dup_outcome = parse_strapi_releases_json(dup_json, Some(UpdateChannel::Stable));
        let dup_resp = build_update_check_response(
            "1.5.5",
            UpdateChannel::Stable,
            &dup_outcome,
            Some("1.6.0"),
            true,
        );
        assert_eq!(dup_resp.included_releases.len(), 1);
        assert!(dup_resp.is_mandatory);
        assert!(!dup_resp.is_skipped);
        assert!(dup_resp.supports_in_app_install);

        let bad_min_json = r#"{
          "data": [{
            "version": "1.6.0",
            "channel": "stable",
            "minSupportedVersion": "not-a-semver",
            "downloadUrl": "https://cdn.example.com/CPAH-Docs-v1.6.0-windows-x64.exe",
            "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "mandatory": false
          }]
        }"#;
        let bad_min_outcome = parse_strapi_releases_json(bad_min_json, Some(UpdateChannel::Stable));
        let bad_min_resp = build_update_check_response(
            "1.5.5",
            UpdateChannel::Stable,
            &bad_min_outcome,
            Some("1.6.0"),
            true,
        );
        assert!(bad_min_resp.is_mandatory);
        assert!(bad_min_resp.below_min_supported);
        assert!(!bad_min_resp.is_skipped);

        let mut trunc_outcome = parse_strapi_releases_json(
            r#"{
              "data": [{
                "version": "1.6.0",
                "channel": "stable",
                "downloadUrl": "https://cdn.example.com/CPAH-Docs-v1.6.0-windows-x64.exe",
                "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "mandatory": false
              }]
            }"#,
            Some(UpdateChannel::Stable),
        );
        trunc_outcome.history_truncated = true;
        let trunc_resp = build_update_check_response(
            "1.5.5",
            UpdateChannel::Stable,
            &trunc_outcome,
            Some("1.6.0"),
            true,
        );
        assert!(trunc_resp.history_truncated);
        assert!(!trunc_resp.is_skipped);
    }

    #[test]
    fn dedup_and_skip_follow_semver_case_sensitivity_and_v_prefix() {
        let json = r#"{
          "data": [
            {
              "version": "v1.6.0-Alpha",
              "channel": "preview",
              "releaseNotes": "Upper Alpha",
              "downloadUrl": "https://cdn.example.com/a.exe",
              "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            },
            {
              "version": "1.6.0-alpha",
              "channel": "preview",
              "releaseNotes": "Lower alpha",
              "downloadUrl": "https://cdn.example.com/b.exe",
              "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            }
          ]
        }"#;
        let outcome = parse_strapi_releases_json(json, Some(UpdateChannel::Preview));
        // ASCII 'a' (97) > 'A' (65), so 1.6.0-alpha > 1.6.0-Alpha, and both are distinct SemVer versions.
        let resp = build_update_check_response(
            "1.5.5",
            UpdateChannel::Preview,
            &outcome,
            Some("v1.6.0-Alpha"),
            true,
        );
        assert_eq!(resp.included_releases.len(), 2);
        assert_eq!(resp.latest_release.as_ref().unwrap().version, "1.6.0-alpha");
        assert!(
            !resp.is_skipped,
            "skipping 1.6.0-Alpha must not skip 1.6.0-alpha"
        );

        let resp_exact = build_update_check_response(
            "1.5.5",
            UpdateChannel::Preview,
            &outcome,
            Some("v1.6.0-alpha"),
            true,
        );
        assert!(resp_exact.is_skipped);
    }

    #[test]
    fn parses_github_releases_filters_drafts_channels_and_reports_arch_mismatch() {
        let gh_json = r#"[
          {
            "tag_name": "v9.9.9",
            "draft": true,
            "prerelease": false,
            "body": "Draft"
          },
          {
            "tag_name": "v1.7.0-preview.1",
            "draft": false,
            "prerelease": true,
            "published_at": "2026-09-02T10:00:00Z",
            "html_url": "https://github.com/lllcy/cpah-docs/releases/tag/v1.7.0-preview.1",
            "body": "Preview",
            "assets": [
              {
                "name": "CPAH-Docs-v1.7.0-preview.1-macos-universal.dmg",
                "size": 10000,
                "browser_download_url": "https://github.com/lllcy/cpah-docs/releases/download/v1.7.0-preview.1/CPAH-Docs-v1.7.0-preview.1-macos-universal.dmg"
              }
            ]
          },
          {
            "tag_name": "v1.6.0",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-09-01T10:00:00Z",
            "html_url": "https://github.com/lllcy/cpah-docs/releases/tag/v1.6.0",
            "body": "Stable",
            "assets": [
              {
                "name": "other-unrelated.exe",
                "size": 1234,
                "browser_download_url": "https://github.com/lllcy/cpah-docs/releases/download/v1.6.0/other-unrelated.exe"
              }
            ]
          }
        ]"#;

        let stable = parse_github_releases_json(gh_json, UpdateChannel::Stable);
        assert_eq!(stable.status, ReleaseCheckStatus::Success);
        let latest = stable.latest_release.as_ref().unwrap();
        assert_eq!(latest.version.normalized_string(), "1.6.0");
        assert!(latest.download_url.is_none());
        assert!(latest.arch_unavailable);

        let resp = build_update_check_response("1.5.5", UpdateChannel::Stable, &stable, None, true);
        assert!(resp.is_update_available);
        assert!(!resp.supports_in_app_install);
        assert!(
            resp.in_app_unavailable_reason
                .as_deref()
                .unwrap_or("")
                .contains("架构")
        );

        let preview = parse_github_releases_json(gh_json, UpdateChannel::Preview);
        assert_eq!(
            preview
                .latest_release
                .as_ref()
                .unwrap()
                .version
                .normalized_string(),
            "1.7.0-preview.1"
        );
    }

    #[tokio::test]
    async fn pinned_no_proxy_client_connects_directly_and_does_not_auto_redirect() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = socket.read(&mut buf).await;
            let resp = "HTTP/1.1 302 Found\r\nLocation: http://10.0.0.1/internal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.shutdown().await;
        });

        let client = build_pinned_no_proxy_client("updater-pin-test.invalid", &[addr]).unwrap();
        let url = format!("http://updater-pin-test.invalid:{}/probe", addr.port());
        let resp = client.get(&url).send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::FOUND);
        assert_eq!(
            resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()),
            Some("http://10.0.0.1/internal")
        );
        server.await.unwrap();
    }

    #[test]
    fn truncated_history_with_older_version_keeps_truncation_and_never_claims_up_to_date() {
        let sha = "a".repeat(64);
        // Case 1: Truncated page contains a newer version (1.6.0) AND an older re-published version (1.5.4).
        // Seeing 1.5.4 MUST NOT clear history_truncated or allow skipping 1.6.0!
        let json_with_newer = serde_json::json!({
            "data": [
                {
                    "version": "1.5.4",
                    "channel": "stable",
                    "downloadUrl": "https://example.com/154.exe",
                    "sha256": sha,
                    "fileSize": 1000
                },
                {
                    "version": "1.6.0",
                    "channel": "stable",
                    "downloadUrl": "https://example.com/160.exe",
                    "sha256": sha,
                    "fileSize": 2000
                }
            ]
        })
        .to_string();
        let mut outcome_newer =
            parse_strapi_releases_json(&json_with_newer, Some(UpdateChannel::Stable));
        outcome_newer.history_truncated = true;
        let resp_newer = build_update_check_response(
            "1.5.5",
            UpdateChannel::Stable,
            &outcome_newer,
            Some("1.6.0"),
            true,
        );
        assert!(resp_newer.is_update_available);
        assert!(
            resp_newer.history_truncated,
            "seeing an older version on a publishedAt-sorted page must NOT clear history_truncated"
        );
        assert!(
            !resp_newer.is_skipped,
            "truncated history must keep skip disabled even when an older version was seen"
        );

        // Case 2: Truncated page contains ONLY <= current versions (e.g. old hotfixes republished).
        // MUST return `TruncatedUncertain` (NEVER `Success` or `NoReleases`) and clear latest_release!
        let json_only_old = serde_json::json!({
            "data": [
                {
                    "version": "1.5.4",
                    "channel": "stable",
                    "downloadUrl": "https://example.com/154.exe",
                    "sha256": sha,
                    "fileSize": 1000
                },
                {
                    "version": "1.5.5",
                    "channel": "stable",
                    "downloadUrl": "https://example.com/155.exe",
                    "sha256": sha,
                    "fileSize": 1000
                }
            ]
        })
        .to_string();
        let mut outcome_old =
            parse_strapi_releases_json(&json_only_old, Some(UpdateChannel::Stable));
        outcome_old.history_truncated = true;
        let resp_old =
            build_update_check_response("1.5.5", UpdateChannel::Stable, &outcome_old, None, true);
        assert_eq!(
            resp_old.status,
            ReleaseCheckStatus::TruncatedUncertain,
            "truncated check with no newer version must return TruncatedUncertain, never Success"
        );
        assert!(!resp_old.is_update_available);
        assert!(resp_old.history_truncated);
        assert!(resp_old.latest_release.is_none());
        assert_eq!(
            resp_old.error_message.as_deref(),
            Some(TRUNCATED_UNCERTAIN_MESSAGE)
        );

        // Case 2b: Truncated empty / all-filtered page -> MUST return `TruncatedUncertain` (NEVER `NoReleases`)!
        let truncated_empty_outcome = ReleaseFetchOutcome {
            status: ReleaseCheckStatus::NoReleases,
            source_kind: UpdateSourceKind::GithubReleases,
            latest_release: None,
            all_releases: Vec::new(),
            history_truncated: true,
            error_message: Some("当前渠道暂无可用发布版本。".to_string()),
        };
        let resp_empty_trunc = build_update_check_response(
            "1.5.5",
            UpdateChannel::Stable,
            &truncated_empty_outcome,
            None,
            true,
        );
        assert_eq!(
            resp_empty_trunc.status,
            ReleaseCheckStatus::TruncatedUncertain,
            "truncated empty page must return TruncatedUncertain, never NoReleases"
        );
        assert!(!resp_empty_trunc.is_update_available);
        assert!(resp_empty_trunc.history_truncated);
        assert!(resp_empty_trunc.latest_release.is_none());
        assert_eq!(
            resp_empty_trunc.error_message.as_deref(),
            Some(TRUNCATED_UNCERTAIN_MESSAGE)
        );

        // Case 3: Unified blank string rejection for channel and fileSize.
        let json_blank = serde_json::json!({
            "data": [
                {
                    "version": "1.8.0",
                    "channel": "   ",
                    "downloadUrl": "https://example.com/180.exe",
                    "sha256": sha,
                    "fileSize": 1000
                },
                {
                    "version": "1.9.0",
                    "channel": "stable",
                    "downloadUrl": "https://example.com/190.exe",
                    "sha256": sha,
                    "fileSize": "   "
                }
            ]
        })
        .to_string();
        let outcome_blank = parse_strapi_releases_json(&json_blank, Some(UpdateChannel::Stable));
        assert!(
            outcome_blank.all_releases.is_empty(),
            "whitespace-only channel or fileSize must both be rejected uniformly"
        );
    }

    #[test]
    fn github_asset_matching_aligns_with_tauri_nsis_msi_and_space_sha256sums() {
        let v155 = SemanticVersion::try_parse("1.5.5").unwrap();
        assert!(is_matching_main_windows_asset(
            "CPAH-Docs-v1.5.5-windows-x64.exe",
            &v155,
            "x64"
        ));
        assert!(is_matching_main_windows_asset(
            "CPAH Docs_1.5.5_x64-setup.exe",
            &v155,
            "x64"
        ));
        assert!(is_matching_main_windows_asset(
            "CPAH.Docs_1.5.5_x64-setup.exe",
            &v155,
            "x64"
        ));
        assert!(is_matching_main_windows_asset(
            "CPAH Docs_1.5.5_x64_zh-CN.msi",
            &v155,
            "x64"
        ));
        assert!(is_matching_main_windows_asset(
            "CPAH Docs_1.5.5_x64_en-US.msi",
            &v155,
            "x64"
        ));
        assert!(is_matching_main_windows_asset(
            "CPAH Docs_1.5.5_x64.msi",
            &v155,
            "x64"
        ));
        assert!(!is_matching_main_windows_asset(
            "CPAH-Docs-helper-v1.5.5-windows-x64.exe",
            &v155,
            "x64"
        ));
        assert!(!is_matching_main_windows_asset(
            "CPAH Docs_1.5.5_arm64-setup.exe",
            &v155,
            "x64"
        ));
        assert!(!is_matching_main_windows_asset(
            "CPAH Docs_1.5.4_x64-setup.exe",
            &v155,
            "x64"
        ));

        let sha = "b".repeat(64);
        let sums =
            format!("{sha}  CPAH Docs_1.5.5_x64-setup.exe\n{sha} *CPAH Docs_1.5.5_x64_zh-CN.msi\n");
        assert_eq!(
            parse_sha256sums_entry(&sums, "CPAH Docs_1.5.5_x64-setup.exe").as_deref(),
            Some(sha.as_str())
        );
        assert_eq!(
            parse_sha256sums_entry(&sums, "CPAH Docs_1.5.5_x64_zh-CN.msi").as_deref(),
            Some(sha.as_str())
        );
    }
}
