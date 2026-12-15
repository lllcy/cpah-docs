use crate::fs_guard::is_path_link_or_reparse;
use crate::models::UpdateChannel;
use crate::updater::client::{
    DEFAULT_USER_AGENT, InstallerType, MAX_SAFE_REDIRECTS, SafeHttpError,
    send_safe_get_with_redirects,
};
use anyhow::{Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);
const REJECTED_MEDIA_TYPES: &[&str] = &[
    "text/html",
    "application/xhtml+xml",
    "application/json",
    "application/problem+json",
    "text/json",
    "text/plain",
    "application/xml",
    "text/xml",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgressEvent {
    pub operation_id: u64,
    pub phase: String,
    pub bytes_received: u64,
    pub total_bytes: Option<u64>,
    pub percentage: Option<f64>,
    pub bytes_per_second: f64,
    pub using_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub operation_id: u64,
    pub channel: UpdateChannel,
    pub version: String,
    pub primary_url: Option<String>,
    pub fallback_url: Option<String>,
    pub expected_sha256: String,
    pub expected_size: Option<u64>,
    pub installer_type: InstallerType,
    pub allow_loopback: bool,
    pub temp_root: PathBuf,
    pub timeout: Duration,
    pub user_agent: String,
}

impl DownloadRequest {
    pub fn default_temp_root() -> PathBuf {
        std::env::temp_dir().join("CPAH-Docs-Update")
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedPackage {
    pub channel: UpdateChannel,
    pub version: String,
    pub file_path: PathBuf,
    pub sha256: String,
    pub file_size: u64,
    pub expected_file_size: Option<u64>,
    pub installer_type: InstallerType,
    pub primary_url: Option<String>,
    pub used_url: String,
    pub used_fallback: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateDownloadStatus {
    Succeeded,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownloadResult {
    pub operation_id: u64,
    pub status: UpdateDownloadStatus,
    pub channel: Option<UpdateChannel>,
    pub version: Option<String>,
    pub installer_type: Option<InstallerType>,
    pub file_size: Option<u64>,
    pub verified_sha256: Option<String>,
    pub used_fallback: bool,
    pub error_message: Option<String>,
}

pub fn is_valid_sha256_hex(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn sanitize_path_segment(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return "latest".to_string();
    }
    let cleaned: String = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." || cleaned.contains("..") {
        "latest".to_string()
    } else {
        cleaned
    }
}

pub fn default_user_agent() -> String {
    DEFAULT_USER_AGENT.to_string()
}

pub fn default_download_timeout() -> Duration {
    DEFAULT_DOWNLOAD_TIMEOUT
}

fn ensure_safe_root_directory(dir: &Path) -> Result<()> {
    if dir.exists() && is_path_link_or_reparse(dir) {
        bail!("更新暂存目录存在安全风险，已中止下载。");
    }
    fs::create_dir_all(dir)
        .map_err(|_| anyhow::anyhow!("无法创建更新暂存目录，请检查磁盘空间和权限。"))?;
    if is_path_link_or_reparse(dir) {
        bail!("更新暂存目录存在安全风险，已中止下载。");
    }
    Ok(())
}

/// Creates a brand-new, randomly named staging subdirectory so pre-planted
/// files or junctions at predictable paths cannot hijack downloads.
fn create_exclusive_staging_dir(root: &Path, version_segment: &str) -> Result<PathBuf> {
    ensure_safe_root_directory(root)?;
    let dir = root.join(format!("v{version_segment}-{}", Uuid::new_v4().simple()));
    fs::create_dir(&dir)
        .map_err(|_| anyhow::anyhow!("无法创建独立的更新暂存目录，请稍后重试。"))?;
    if is_path_link_or_reparse(&dir) {
        let _ = fs::remove_dir_all(&dir);
        bail!("更新暂存目录存在安全风险，已中止下载。");
    }
    Ok(dir)
}

fn validate_magic_bytes(installer_type: InstallerType, header: &[u8]) -> Result<()> {
    match installer_type {
        InstallerType::PortableExe | InstallerType::Nsis => {
            if header.len() < 2 || header[0] != 0x4D || header[1] != 0x5A {
                bail!("下载的文件不是有效的 Windows 可执行安装程序，请稍后重试或手动下载。");
            }
        }
        InstallerType::Msi => {
            const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
            if header.len() < OLE_MAGIC.len() || header[..8] != OLE_MAGIC {
                bail!("下载的文件不是有效的 MSI 安装包，请稍后重试或手动下载。");
            }
        }
        InstallerType::Zip => {
            if header.len() < 2 || header[0] != 0x50 || header[1] != 0x4B {
                bail!("下载的文件不是有效的压缩包，请稍后重试或手动下载。");
            }
        }
        InstallerType::Dmg => {
            if header.is_empty() {
                bail!("下载的文件为空，请稍后重试或手动下载。");
            }
        }
    }
    Ok(())
}

fn required_magic_len(installer_type: InstallerType) -> usize {
    match installer_type {
        InstallerType::Msi => 8,
        InstallerType::PortableExe | InstallerType::Nsis | InstallerType::Zip => 2,
        InstallerType::Dmg => 1,
    }
}

pub async fn download_and_verify_package<F>(
    request: &DownloadRequest,
    cancel: CancellationToken,
    mut on_progress: F,
) -> (UpdateDownloadResult, Option<VerifiedPackage>)
where
    F: FnMut(DownloadProgressEvent),
{
    let op_id = request.operation_id;
    let expected_sha256 = request.expected_sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&expected_sha256) {
        return (
            failed_result(
                op_id,
                "更新信息缺少有效的完整性校验值（SHA-256），已拒绝下载。",
            ),
            None,
        );
    }

    // Explicitly reject invalid zero expected_size instead of silently ignoring it.
    if request.expected_size == Some(0) {
        return (
            failed_result(op_id, "更新信息中的安装包大小无效，已拒绝下载。"),
            None,
        );
    }

    let mut candidates: Vec<(String, bool)> = Vec::new();
    if let Some(primary) = request.primary_url.as_deref().map(str::trim)
        && !primary.is_empty()
    {
        candidates.push((primary.to_string(), false));
    }
    if let Some(fallback) = request.fallback_url.as_deref().map(str::trim)
        && !fallback.is_empty()
        && !candidates
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(fallback))
    {
        candidates.push((fallback.to_string(), true));
    }

    if candidates.is_empty() {
        return (failed_result(op_id, "当前版本未提供有效的下载地址。"), None);
    }

    let version_segment = sanitize_path_segment(&request.version);
    let staging_dir = match create_exclusive_staging_dir(&request.temp_root, &version_segment) {
        Ok(dir) => dir,
        Err(error) => return (failed_result(op_id, error.to_string()), None),
    };

    let ext = request.installer_type.file_extension();
    let timeout = if request.timeout.is_zero() {
        DEFAULT_DOWNLOAD_TIMEOUT
    } else {
        request.timeout
    };

    let mut last_user_error: Option<String> = None;
    for (url, is_fallback) in candidates {
        if cancel.is_cancelled() {
            let _ = fs::remove_dir_all(&staging_dir);
            on_progress(DownloadProgressEvent {
                operation_id: op_id,
                phase: "cancelled".to_string(),
                bytes_received: 0,
                total_bytes: request.expected_size,
                percentage: None,
                bytes_per_second: 0.0,
                using_fallback: is_fallback,
            });
            return (cancelled_result(op_id), None);
        }

        let unique_tag = Uuid::new_v4().simple().to_string();
        let part_path = staging_dir.join(format!("pkg-{unique_tag}.part"));
        let final_path =
            staging_dir.join(format!("CPAH-Docs-v{version_segment}-{unique_tag}.{ext}"));

        match try_download_single(
            op_id,
            &url,
            is_fallback,
            &part_path,
            &final_path,
            &expected_sha256,
            request.expected_size,
            request.installer_type,
            request.allow_loopback,
            timeout,
            &request.user_agent,
            &cancel,
            &mut on_progress,
        )
        .await
        {
            AttemptOutcome::Succeeded { file_size } => {
                let verified = VerifiedPackage {
                    channel: request.channel,
                    version: request.version.clone(),
                    file_path: final_path,
                    sha256: expected_sha256.clone(),
                    file_size,
                    expected_file_size: request.expected_size,
                    installer_type: request.installer_type,
                    primary_url: request.primary_url.clone(),
                    used_url: url,
                    used_fallback: is_fallback,
                };
                return (
                    UpdateDownloadResult {
                        operation_id: op_id,
                        status: UpdateDownloadStatus::Succeeded,
                        channel: Some(request.channel),
                        version: Some(verified.version.clone()),
                        installer_type: Some(request.installer_type),
                        file_size: Some(file_size),
                        verified_sha256: Some(expected_sha256),
                        used_fallback: is_fallback,
                        error_message: None,
                    },
                    Some(verified),
                );
            }
            AttemptOutcome::Cancelled => {
                let _ = fs::remove_file(&part_path);
                let _ = fs::remove_dir_all(&staging_dir);
                on_progress(DownloadProgressEvent {
                    operation_id: op_id,
                    phase: "cancelled".to_string(),
                    bytes_received: 0,
                    total_bytes: request.expected_size,
                    percentage: None,
                    bytes_per_second: 0.0,
                    using_fallback: is_fallback,
                });
                return (cancelled_result(op_id), None);
            }
            AttemptOutcome::Failed(message) => {
                let _ = fs::remove_file(&part_path);
                let _ = fs::remove_file(&final_path);
                last_user_error = Some(message);
            }
        }
    }

    let _ = fs::remove_dir_all(&staging_dir);
    let summary = last_user_error
        .unwrap_or_else(|| "更新包下载失败，请检查网络连接后重试，或选择手动下载。".to_string());
    on_progress(DownloadProgressEvent {
        operation_id: op_id,
        phase: "failed".to_string(),
        bytes_received: 0,
        total_bytes: request.expected_size,
        percentage: None,
        bytes_per_second: 0.0,
        using_fallback: false,
    });
    (failed_result(op_id, summary), None)
}

enum AttemptOutcome {
    Succeeded { file_size: u64 },
    Cancelled,
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
async fn try_download_single<F>(
    operation_id: u64,
    url: &str,
    is_fallback: bool,
    part_path: &Path,
    final_path: &Path,
    expected_sha256: &str,
    expected_size: Option<u64>,
    installer_type: InstallerType,
    allow_loopback: bool,
    timeout: Duration,
    user_agent: &str,
    cancel: &CancellationToken,
    on_progress: &mut F,
) -> AttemptOutcome
where
    F: FnMut(DownloadProgressEvent),
{
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + timeout;

    let (mut response, _) = match send_safe_get_with_redirects(
        url,
        "更新下载地址",
        allow_loopback,
        None,
        user_agent,
        deadline,
        MAX_SAFE_REDIRECTS,
        Some(cancel),
    )
    .await
    {
        Ok(pair) => pair,
        Err(SafeHttpError::Cancelled) => return AttemptOutcome::Cancelled,
        Err(SafeHttpError::Timeout) => {
            return AttemptOutcome::Failed("下载超时，请稍后重试或选择手动下载。".to_string());
        }
        Err(SafeHttpError::SecurityRejected) => {
            return AttemptOutcome::Failed(
                "下载地址不符合安全要求，已拒绝下载。请前往官方发布页手动下载。".to_string(),
            );
        }
        Err(SafeHttpError::Network) => {
            return AttemptOutcome::Failed(
                "无法连接下载服务器，请检查网络连接后重试，或选择手动下载。".to_string(),
            );
        }
    };

    if !response.status().is_success() {
        return AttemptOutcome::Failed(
            "下载服务器暂不可用，请稍后重试或选择手动下载。".to_string(),
        );
    }

    if let Some(content_type) = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    {
        let media_type = content_type.split(';').next().unwrap_or("").trim();
        if REJECTED_MEDIA_TYPES
            .iter()
            .any(|rejected| rejected.eq_ignore_ascii_case(media_type))
        {
            return AttemptOutcome::Failed(
                "下载地址返回了异常页面而非安装包，请稍后重试或选择手动下载。".to_string(),
            );
        }
    }

    let total_bytes = response.content_length().or(expected_size);
    if let Some(total) = total_bytes
        && total > MAX_PACKAGE_BYTES
    {
        return AttemptOutcome::Failed("安装包体积超过安全上限，已取消下载。".to_string());
    }

    // Exclusively create the temporary .part file (refuses pre-existing files/symlinks).
    let mut file = match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part_path)
        .await
    {
        Ok(file) => file,
        Err(_) => {
            return AttemptOutcome::Failed(
                "无法创建临时下载文件，请检查磁盘空间和目录权限。".to_string(),
            );
        }
    };

    let mut hasher = Sha256::new();
    let mut bytes_received: u64 = 0;
    let mut header_buf: Vec<u8> = Vec::with_capacity(8);
    let need_magic = required_magic_len(installer_type);
    let mut magic_checked = false;
    let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;

    on_progress(DownloadProgressEvent {
        operation_id,
        phase: "downloading".to_string(),
        bytes_received: 0,
        total_bytes,
        percentage: total_bytes.map(|_| 0.0),
        bytes_per_second: 0.0,
        using_fallback: is_fallback,
    });

    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                drop(file);
                let _ = fs::remove_file(part_path);
                return AttemptOutcome::Cancelled;
            }
            chunk = tokio::time::timeout_at(deadline, response.chunk()) => {
                match chunk {
                    Ok(Ok(Some(bytes))) => bytes,
                    Ok(Ok(None)) => break,
                    Ok(Err(_)) => {
                        drop(file);
                        let _ = fs::remove_file(part_path);
                        return AttemptOutcome::Failed("下载过程中网络中断，请稍后重试。".to_string());
                    }
                    Err(_) => {
                        drop(file);
                        let _ = fs::remove_file(part_path);
                        return AttemptOutcome::Failed("下载超时，请稍后重试或选择手动下载。".to_string());
                    }
                }
            }
        };

        bytes_received = bytes_received.saturating_add(next_chunk.len() as u64);
        if bytes_received > MAX_PACKAGE_BYTES {
            drop(file);
            let _ = fs::remove_file(part_path);
            return AttemptOutcome::Failed("安装包体积超过安全上限，已取消下载。".to_string());
        }

        if !magic_checked {
            let take = (need_magic - header_buf.len()).min(next_chunk.len());
            header_buf.extend_from_slice(&next_chunk[..take]);
            if header_buf.len() >= need_magic {
                if let Err(error) = validate_magic_bytes(installer_type, &header_buf) {
                    drop(file);
                    let _ = fs::remove_file(part_path);
                    return AttemptOutcome::Failed(error.to_string());
                }
                magic_checked = true;
            }
        }

        if file.write_all(&next_chunk).await.is_err() {
            drop(file);
            let _ = fs::remove_file(part_path);
            return AttemptOutcome::Failed(
                "写入临时下载文件失败，请检查磁盘空间后重试。".to_string(),
            );
        }
        hasher.update(&next_chunk);

        if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            last_emit = Instant::now();
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            let percentage = total_bytes
                .filter(|&total| total > 0)
                .map(|total| ((bytes_received as f64) * 100.0 / (total as f64)).min(100.0));
            on_progress(DownloadProgressEvent {
                operation_id,
                phase: "downloading".to_string(),
                bytes_received,
                total_bytes,
                percentage,
                bytes_per_second: (bytes_received as f64) / elapsed,
                using_fallback: is_fallback,
            });
        }
    }

    if file.flush().await.is_err() {
        drop(file);
        let _ = fs::remove_file(part_path);
        return AttemptOutcome::Failed("保存临时下载文件失败，请检查磁盘空间后重试。".to_string());
    }
    drop(file);

    on_progress(DownloadProgressEvent {
        operation_id,
        phase: "verifying".to_string(),
        bytes_received,
        total_bytes: Some(bytes_received),
        percentage: Some(100.0),
        bytes_per_second: (bytes_received as f64) / started.elapsed().as_secs_f64().max(0.001),
        using_fallback: is_fallback,
    });

    if let Err(error) = validate_magic_bytes(installer_type, &header_buf) {
        let _ = fs::remove_file(part_path);
        return AttemptOutcome::Failed(error.to_string());
    }

    if let Some(expected) = expected_size
        && bytes_received != expected
    {
        let _ = fs::remove_file(part_path);
        return AttemptOutcome::Failed(
            "安装包大小校验未通过，文件可能不完整，已自动清理临时文件。".to_string(),
        );
    }

    let actual_sha256 = hex_lower(&hasher.finalize());
    if !actual_sha256.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(part_path);
        return AttemptOutcome::Failed(
            "安装包 SHA-256 完整性校验失败，文件可能已损坏或被篡改，已自动删除临时文件。"
                .to_string(),
        );
    }

    if final_path.exists() || is_path_link_or_reparse(final_path) {
        let _ = fs::remove_file(part_path);
        return AttemptOutcome::Failed("更新暂存目录存在异常文件，已中止下载。".to_string());
    }
    if fs::rename(part_path, final_path).is_err() {
        let _ = fs::remove_file(part_path);
        return AttemptOutcome::Failed("保存已校验的安装包失败，请稍后重试。".to_string());
    }

    on_progress(DownloadProgressEvent {
        operation_id,
        phase: "verified".to_string(),
        bytes_received,
        total_bytes: Some(bytes_received),
        percentage: Some(100.0),
        bytes_per_second: (bytes_received as f64) / started.elapsed().as_secs_f64().max(0.001),
        using_fallback: is_fallback,
    });

    AttemptOutcome::Succeeded {
        file_size: bytes_received,
    }
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

fn failed_result(operation_id: u64, message: impl Into<String>) -> UpdateDownloadResult {
    UpdateDownloadResult {
        operation_id,
        status: UpdateDownloadStatus::Failed,
        channel: None,
        version: None,
        installer_type: None,
        file_size: None,
        verified_sha256: None,
        used_fallback: false,
        error_message: Some(message.into()),
    }
}

fn cancelled_result(operation_id: u64) -> UpdateDownloadResult {
    UpdateDownloadResult {
        operation_id,
        status: UpdateDownloadStatus::Cancelled,
        channel: None,
        version: None,
        installer_type: None,
        file_size: None,
        verified_sha256: None,
        used_fallback: false,
        error_message: Some("已取消下载。".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_sha256_and_sanitizes_path_segments() {
        assert!(is_valid_sha256_hex(
            "0123456789abcdefABCDEF0123456789abcdef0123456789abcdef0123456789"
        ));
        assert!(!is_valid_sha256_hex("short"));
        assert!(!is_valid_sha256_hex(
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
        ));
        assert_eq!(sanitize_path_segment("1.6.0-preview1"), "1.6.0-preview1");
        assert_eq!(sanitize_path_segment("../../evil"), "latest");
        assert_eq!(sanitize_path_segment(""), "latest");
    }

    #[tokio::test]
    async fn rejects_plain_http_and_zero_expected_size() {
        let temp = tempfile::tempdir().unwrap();
        let req_zero = DownloadRequest {
            operation_id: 1,
            channel: UpdateChannel::Stable,
            version: "1.6.0".to_string(),
            primary_url: Some("https://example.com/CPAH-Docs.exe".to_string()),
            fallback_url: None,
            expected_sha256: "a".repeat(64),
            expected_size: Some(0),
            installer_type: InstallerType::PortableExe,
            allow_loopback: false,
            temp_root: temp.path().to_path_buf(),
            timeout: Duration::from_secs(5),
            user_agent: default_user_agent(),
        };
        let (res_zero, verified_zero) =
            download_and_verify_package(&req_zero, CancellationToken::new(), |_| {}).await;
        assert_eq!(res_zero.status, UpdateDownloadStatus::Failed);
        assert!(verified_zero.is_none());
        assert!(
            res_zero
                .error_message
                .unwrap_or_default()
                .contains("大小无效")
        );

        let req_http = DownloadRequest {
            operation_id: 2,
            channel: UpdateChannel::Stable,
            version: "1.6.0".to_string(),
            primary_url: Some("http://example.com/CPAH-Docs-v1.6.0-windows-x64.exe".to_string()),
            fallback_url: Some("http://127.0.0.1:9999/CPAH-Docs.exe".to_string()),
            expected_sha256: "a".repeat(64),
            expected_size: None,
            installer_type: InstallerType::PortableExe,
            allow_loopback: false,
            temp_root: temp.path().to_path_buf(),
            timeout: Duration::from_secs(5),
            user_agent: default_user_agent(),
        };
        let (res_http, verified_http) =
            download_and_verify_package(&req_http, CancellationToken::new(), |_| {}).await;
        assert_eq!(res_http.status, UpdateDownloadStatus::Failed);
        assert!(verified_http.is_none());
        assert!(
            res_http
                .error_message
                .unwrap_or_default()
                .contains("安全要求")
        );
    }
}
