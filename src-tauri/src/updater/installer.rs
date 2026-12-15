use crate::fs_guard::is_path_link_or_reparse;
use crate::updater::client::InstallerType;
use crate::updater::downloader::{VerifiedPackage, hex_lower};
#[cfg(any(windows, test))]
use anyhow::Context;
use anyhow::{Result, bail};
#[cfg(any(windows, test))]
use serde::Deserialize;
use serde::Serialize;
use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::ffi::OsString;
#[cfg(any(windows, test))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::Read;
#[cfg(any(windows, test))]
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
#[cfg(any(windows, test))]
use std::path::{Component, PathBuf};
#[cfg(windows)]
use std::sync::mpsc;
#[cfg(any(windows, test))]
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

#[cfg(windows)]
pub const APPLY_PORTABLE_UPDATE_FLAG: &str = "--apply-portable-update";
#[cfg(windows)]
pub const UPDATE_VERIFY_READY_FLAG: &str = "--update-verify-ready";

#[cfg(windows)]
const HANDOFF_ROOT_DIR_NAME: &str = "cpah-docs-updater-handoff";
#[cfg(any(windows, test))]
const SESSION_DIR_PREFIX: &str = "session-";
#[cfg(any(windows, test))]
const STAGED_EXE_PREFIX: &str = ".cpah-update-new-";
#[cfg(any(windows, test))]
const STAGED_EXE_SUFFIX: &str = ".exe";
#[cfg(any(windows, test))]
const BACKUP_EXE_PREFIX: &str = ".cpah-old-";
#[cfg(any(windows, test))]
const BACKUP_EXE_SUFFIX: &str = ".bak";
#[cfg(any(windows, test))]
const HELPER_EXE_PREFIX: &str = "cpah-update-helper-";
#[cfg(any(windows, test))]
const HELPER_EXE_SUFFIX: &str = ".exe";

#[cfg(any(windows, test))]
const SESSION_AUTH_FILE: &str = "session-auth.txt";
#[cfg(any(windows, test))]
const HELPER_STATUS_FILE: &str = "helper-status.txt";

#[cfg(windows)]
const HELPER_READY_LINE_PREFIX: &str = "CPAH_HELPER_READY:";
#[cfg(windows)]
const PARENT_COMMIT_LINE_PREFIX: &str = "CPAH_PARENT_COMMIT:";
#[cfg(any(windows, test))]
const NEW_APP_READY_LINE_PREFIX: &str = "CPAH_NEW_APP_READY:";

#[cfg(any(windows, test))]
const MAX_IPC_LINE_BYTES: u64 = 16 * 1024;
#[cfg(any(windows, test))]
const MAX_STATUS_FILE_BYTES: u64 = 16 * 1024;
#[cfg(any(windows, test))]
const HELPER_STATUS_SCHEMA_VERSION: u32 = 1;

#[cfg(windows)]
const WIN32_ERROR_UNABLE_TO_MOVE_REPLACEMENT: u32 = 1176;
#[cfg(windows)]
const WIN32_ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: u32 = 1177;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstallResult {
    pub action: String,
    pub used_elevation: bool,
    pub should_exit: bool,
    pub message: String,
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HelperStatusRecord {
    pub schema_version: u32,
    pub run_id: String,
    pub state: String,
    pub message: String,
    pub updated_at: String,
}

#[cfg(windows)]
#[derive(Debug, Clone)]
pub struct PreparedPortableInstall {
    pub run_id: String,
    pub target_exe: PathBuf,
    pub target_identity: String,
    pub same_vol_staged_exe: PathBuf,
    pub backup_exe: PathBuf,
    pub helper_exe: PathBuf,
    pub expected_helper_sha256: String,
    pub handshake_dir: PathBuf,
    pub session_token: String,
    pub expected_sha256: String,
    pub ready_nonce: String,
    pub commit_nonce: String,
    pub new_app_nonce: String,
}

#[cfg(windows)]
impl PreparedPortableInstall {
    pub fn cleanup_staging(&self) {
        cleanup_controlled_staged_file(
            &self.same_vol_staged_exe,
            &self.target_exe,
            Some(&self.run_id),
        );
        cleanup_authenticated_session_dir_under(
            &self.handshake_dir,
            &isolated_handoff_root(),
            Some(&self.run_id),
            &self.session_token,
            true,
        );
    }
}

#[cfg(windows)]
#[derive(Debug, Clone)]
pub enum PortablePreflight {
    Ready(Box<PreparedPortableInstall>),
    ProtectedDirectory,
}

#[cfg(any(windows, test))]
#[derive(Debug)]
pub(crate) enum ReplaceFileError {
    Retryable(String),
    Critical { code: u32, message: String },
}

#[cfg(any(windows, test))]
impl std::fmt::Display for ReplaceFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Retryable(msg) => f.write_str(msg),
            Self::Critical { code, message } => write!(f, "{message} (code {code})"),
        }
    }
}

/// Authenticated payload written ONLY by the trusted parent process over an inherited
/// anonymous `stdin` pipe (never passed on CLI or read from untrusted ambient files).
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperChannelPayload {
    parent_pid: u32,
    run_id: String,
    session_root: PathBuf,
    session_token: String,
    target_exe: PathBuf,
    target_identity: String,
    staged_path: PathBuf,
    backup_path: PathBuf,
    expected_sha256: String,
    expected_helper_sha256: String,
    ready_nonce: String,
    commit_nonce: String,
    new_app_nonce: String,
}

/// Challenge sent ONLY by the authenticated helper process over an inherited `stdin` pipe
/// to the newly replaced application executable.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewAppReadyChallenge {
    helper_pid: u32,
    run_id: String,
    target_identity: String,
    new_app_nonce: String,
}

/// Isolated handoff root physically separated from normal download staging (`CPAH-Docs-Update`),
/// so download/check cache cleanups can never touch active install handoff sessions.
#[cfg(windows)]
pub fn isolated_handoff_root() -> PathBuf {
    std::env::temp_dir().join(HANDOFF_ROOT_DIR_NAME)
}

#[cfg(any(windows, test))]
fn is_hex_32(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_hex_64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(any(windows, test))]
fn is_valid_session_dir_name(name: &str, expected_run_id: Option<&str>) -> bool {
    match expected_run_id {
        Some(run_id) => is_hex_32(run_id) && name == format!("{SESSION_DIR_PREFIX}{run_id}"),
        None => name.strip_prefix(SESSION_DIR_PREFIX).is_some_and(is_hex_32),
    }
}

#[cfg(any(windows, test))]
fn is_valid_controlled_staged_name(name: &str, expected_run_id: Option<&str>) -> bool {
    match expected_run_id {
        Some(run_id) => {
            is_hex_32(run_id) && name == format!("{STAGED_EXE_PREFIX}{run_id}{STAGED_EXE_SUFFIX}")
        }
        None => name
            .strip_prefix(STAGED_EXE_PREFIX)
            .and_then(|rest| rest.strip_suffix(STAGED_EXE_SUFFIX))
            .is_some_and(is_hex_32),
    }
}

#[cfg(any(windows, test))]
fn is_valid_controlled_backup_name(name: &str, run_id: &str) -> bool {
    is_hex_32(run_id) && name == format!("{BACKUP_EXE_PREFIX}{run_id}{BACKUP_EXE_SUFFIX}")
}

#[cfg(any(windows, test))]
fn is_valid_helper_exe_name(name: &str) -> bool {
    name.strip_prefix(HELPER_EXE_PREFIX)
        .and_then(|rest| rest.strip_suffix(HELPER_EXE_SUFFIX))
        .is_some_and(is_hex_32)
}

#[cfg(any(windows, test))]
fn is_whitelisted_session_file_name(name: &str) -> bool {
    matches!(name, SESSION_AUTH_FILE | HELPER_STATUS_FILE)
        || is_valid_helper_exe_name(name)
        || (name.starts_with(".hs-") && name.ends_with(".tmp"))
}

#[cfg(any(windows, test))]
fn path_has_parent_traversal(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

/// Verifies that `session_dir` is a non-reparse, controlled `session-<run_id>` directory living
/// directly inside `expected_handoff_root` whose `session-auth.txt` token matches `expected_token`.
#[cfg(any(windows, test))]
fn validate_authenticated_session_dir_under(
    session_dir: &Path,
    expected_handoff_root: &Path,
    expected_run_id: Option<&str>,
    expected_token: &str,
) -> Result<()> {
    let token = expected_token.trim();
    if !is_hex_32(token) {
        bail!("invalid session token format");
    }
    if path_has_parent_traversal(session_dir) || is_path_link_or_reparse(session_dir) {
        bail!("session directory failed path safety check");
    }
    let dir_name = session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .context("missing session directory name")?;
    if !is_valid_session_dir_name(dir_name, expected_run_id) {
        bail!("session directory does not match controlled naming prefix");
    }
    let parent = session_dir
        .parent()
        .context("session directory missing parent")?;
    if is_path_link_or_reparse(parent) || is_path_link_or_reparse(expected_handoff_root) {
        bail!("session parent directory is a reparse point");
    }
    let meta = fs::symlink_metadata(session_dir).context("session directory does not exist")?;
    if !meta.is_dir() {
        bail!("session path is not a directory");
    }

    let canon_root = dunce::canonicalize(expected_handoff_root)
        .context("unable to resolve trusted handoff root")?;
    let canon_parent =
        dunce::canonicalize(parent).context("unable to resolve session parent directory")?;
    if canon_parent != canon_root {
        bail!("session directory outside trusted handoff root");
    }

    let auth_path = session_dir.join(SESSION_AUTH_FILE);
    if is_path_link_or_reparse(&auth_path) {
        bail!("session auth file is a reparse point");
    }
    let auth_meta = fs::symlink_metadata(&auth_path).context("missing session auth file")?;
    if !auth_meta.is_file() || auth_meta.len() > 256 {
        bail!("session auth file is invalid");
    }
    let stored = fs::read_to_string(&auth_path).context("unable to read session auth file")?;
    if stored.trim() != token {
        bail!("session authentication token mismatch");
    }
    Ok(())
}

/// Validates that `staged_exe` is a controlled `.cpah-update-new-<run_id>.exe` file in the exact
/// same non-reparse directory as `target_exe`.
#[cfg(any(windows, test))]
fn validate_controlled_staged_exe(
    staged_exe: &Path,
    target_exe: &Path,
    expected_run_id: Option<&str>,
) -> Result<()> {
    if path_has_parent_traversal(staged_exe) || path_has_parent_traversal(target_exe) {
        bail!("staged or target path contains parent traversal");
    }
    let target_parent = target_exe
        .parent()
        .context("target executable missing parent directory")?;
    let staged_parent = staged_exe
        .parent()
        .context("staged executable missing parent directory")?;
    if is_path_link_or_reparse(target_parent)
        || is_path_link_or_reparse(staged_parent)
        || is_path_link_or_reparse(target_exe)
        || is_path_link_or_reparse(staged_exe)
    {
        bail!("refusing symlink or reparse point in staged or target path");
    }
    let staged_name = staged_exe
        .file_name()
        .and_then(|n| n.to_str())
        .context("missing staged executable filename")?;
    if !is_valid_controlled_staged_name(staged_name, expected_run_id) {
        bail!("staged executable does not match controlled naming whitelist");
    }
    let canon_target_parent =
        dunce::canonicalize(target_parent).context("unable to canonicalize target directory")?;
    let canon_staged_parent =
        dunce::canonicalize(staged_parent).context("unable to canonicalize staged directory")?;
    if canon_target_parent != canon_staged_parent {
        bail!("staged executable is not in the same directory as target executable");
    }
    Ok(())
}

/// Validates that `backup_exe` is a controlled `.cpah-old-<run_id>.bak` file in the exact
/// same non-reparse directory as `target_exe`.
#[cfg(any(windows, test))]
fn validate_controlled_backup_exe(
    backup_exe: &Path,
    target_exe: &Path,
    run_id: &str,
) -> Result<()> {
    if path_has_parent_traversal(backup_exe) || path_has_parent_traversal(target_exe) {
        bail!("backup or target path contains parent traversal");
    }
    let target_parent = target_exe
        .parent()
        .context("target executable missing parent directory")?;
    let backup_parent = backup_exe
        .parent()
        .context("backup executable missing parent directory")?;
    if is_path_link_or_reparse(target_parent)
        || is_path_link_or_reparse(backup_parent)
        || is_path_link_or_reparse(target_exe)
        || is_path_link_or_reparse(backup_exe)
    {
        bail!("refusing symlink or reparse point in backup or target path");
    }
    let backup_name = backup_exe
        .file_name()
        .and_then(|n| n.to_str())
        .context("missing backup executable filename")?;
    if !is_valid_controlled_backup_name(backup_name, run_id) {
        bail!("backup executable does not match controlled naming whitelist");
    }
    let canon_target_parent =
        dunce::canonicalize(target_parent).context("unable to canonicalize target directory")?;
    let canon_backup_parent =
        dunce::canonicalize(backup_parent).context("unable to canonicalize backup directory")?;
    if canon_target_parent != canon_backup_parent {
        bail!("backup executable is not in the same directory as target executable");
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn cleanup_controlled_staged_file(staged_exe: &Path, target_exe: &Path, run_id: Option<&str>) {
    if validate_controlled_staged_exe(staged_exe, target_exe, run_id).is_ok() {
        let _ = fs::remove_file(staged_exe);
    }
}

/// Safely removes ONLY whitelisted files inside an authenticated `session-<run_id>` directory
/// and then removes the directory ONLY if empty (never calls `remove_dir_all` on arbitrary paths).
#[cfg(any(windows, test))]
fn cleanup_authenticated_session_dir_under(
    session_dir: &Path,
    expected_handoff_root: &Path,
    expected_run_id: Option<&str>,
    session_token: &str,
    remove_status_file: bool,
) {
    if validate_authenticated_session_dir_under(
        session_dir,
        expected_handoff_root,
        expected_run_id,
        session_token,
    )
    .is_err()
    {
        return;
    }
    if let Ok(entries) = fs::read_dir(session_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if is_path_link_or_reparse(&path) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !remove_status_file && name == HELPER_STATUS_FILE {
                continue;
            }
            if is_whitelisted_session_file_name(name)
                && fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            {
                let _ = fs::remove_file(&path);
            }
        }
    }
    if remove_status_file {
        let _ = fs::remove_dir(session_dir);
    }
}

#[cfg(any(windows, test))]
fn write_helper_status_file(
    session_dir: &Path,
    run_id: &str,
    state: &str,
    message: &str,
) -> Result<()> {
    let record = HelperStatusRecord {
        schema_version: HELPER_STATUS_SCHEMA_VERSION,
        run_id: run_id.trim().to_string(),
        state: state.to_string(),
        message: message.trim().to_string(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    let serialized = serde_json::to_string(&record).context("failed to serialize helper status")?;
    write_session_file_atomic(&session_dir.join(HELPER_STATUS_FILE), &serialized)
}

/// Robustly reads and validates `helper-status.txt`, cleanly rejecting symlinks, empty files,
/// oversized payloads, invalid UTF-8 / binary corruption, truncated JSON, and malformed fields.
#[cfg(any(windows, test))]
pub fn read_helper_status_file(path: &Path) -> Result<HelperStatusRecord> {
    if path_has_parent_traversal(path) || is_path_link_or_reparse(path) {
        bail!("helper status file failed path safety check");
    }
    let meta = fs::symlink_metadata(path).context("helper status file does not exist")?;
    if !meta.is_file() {
        bail!("helper status path is not a regular file");
    }
    if meta.len() == 0 {
        bail!("helper status file is empty or truncated");
    }
    if meta.len() > MAX_STATUS_FILE_BYTES {
        bail!("helper status file exceeds maximum allowed size");
    }
    let file = File::open(path).context("unable to open helper status file")?;
    let mut raw = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_STATUS_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .context("unable to read helper status file")?;
    if raw.is_empty() || raw.len() as u64 > MAX_STATUS_FILE_BYTES {
        bail!("helper status file length is invalid");
    }
    if raw.contains(&0) {
        bail!("helper status file contains corrupted NUL bytes");
    }
    let text = std::str::from_utf8(&raw).context("helper status file is not valid UTF-8")?;
    let record: HelperStatusRecord = serde_json::from_str(text.trim())
        .context("helper status file JSON is truncated or invalid")?;
    if record.schema_version != HELPER_STATUS_SCHEMA_VERSION {
        bail!("unsupported helper status schema version");
    }
    if !is_hex_32(record.run_id.trim()) {
        bail!("helper status file contains invalid runId");
    }
    if !matches!(
        record.state.as_str(),
        "ok" | "error" | "rolled_back" | "rollback_failed"
    ) {
        bail!("helper status file contains unrecognized state");
    }
    if record.message.trim().is_empty() {
        bail!("helper status file is missing diagnostic message");
    }
    Ok(record)
}

/// Scans the isolated handoff root on Windows startup for persisted post-commit helper status
/// files (`session-<run_id>/helper-status.txt`), validates both schema and exact `run_id` match
/// against the session directory name, logs any recorded failure/rollback, and cleans up consumed
/// status files and now-empty session directories. Active sessions without a status file are left
/// untouched.
#[cfg(windows)]
pub fn consume_pending_helper_statuses() -> Vec<HelperStatusRecord> {
    consume_pending_helper_statuses_under(&isolated_handoff_root())
}

#[cfg(any(windows, test))]
fn consume_pending_helper_statuses_under(handoff_root: &Path) -> Vec<HelperStatusRecord> {
    let mut consumed = Vec::new();
    if !handoff_root.is_dir() || is_path_link_or_reparse(handoff_root) {
        return consumed;
    }
    let Ok(entries) = fs::read_dir(handoff_root) else {
        return consumed;
    };
    for entry in entries.flatten() {
        let session_dir = entry.path();
        if is_path_link_or_reparse(&session_dir) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&session_dir) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let Some(dir_name) = session_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(dir_run_id) = dir_name.strip_prefix(SESSION_DIR_PREFIX) else {
            continue;
        };
        if !is_hex_32(dir_run_id) {
            continue;
        }

        let status_path = session_dir.join(HELPER_STATUS_FILE);
        if fs::symlink_metadata(&status_path).is_err() {
            // Active or incomplete session with no persisted status file: do not touch.
            continue;
        }

        match read_helper_status_file(&status_path) {
            Ok(record) => {
                if record.run_id.eq_ignore_ascii_case(dir_run_id) {
                    tracing::warn!(
                        run_id = %record.run_id,
                        state = %record.state,
                        message = %record.message,
                        updated_at = %record.updated_at,
                        "previous portable update recorded a post-commit helper failure"
                    );
                    consumed.push(record);
                } else {
                    tracing::warn!(
                        expected_run_id = %dir_run_id,
                        actual_run_id = %record.run_id,
                        "discarding portable updater status file with mismatched runId"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    run_id = %dir_run_id,
                    error = %error,
                    "discarding corrupted or truncated portable updater status file"
                );
            }
        }

        if !is_path_link_or_reparse(&status_path)
            && fs::symlink_metadata(&status_path).is_ok_and(|m| m.is_file())
        {
            let _ = fs::remove_file(&status_path);
        }
        let _ = fs::remove_dir(&session_dir);
    }
    consumed
}

/// Opens `path` with deny-write & deny-delete sharing (`FILE_SHARE_READ` on Windows), verifies
/// that it is a regular non-reparse file, computes SHA-256 directly from that single opened
/// handle, verifies it matches `expected_sha256`, and returns the OPEN lock handle so the caller
/// can keep the binary locked against replacement/deletion throughout `Command::spawn()`.
fn open_read_locked_and_verify_sha256(path: &Path, expected_sha256: &str) -> Result<File> {
    let expected = expected_sha256.trim();
    if !is_hex_64(expected) {
        bail!("无效的 SHA-256 校验值，已中止操作。");
    }
    if is_path_link_or_reparse(path) {
        bail!("检测到文件存在符号链接或重解析点，已中止操作。");
    }
    #[cfg(windows)]
    let mut file = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .map_err(|_| anyhow::anyhow!("无法以独占读模式打开目标程序，请稍后重试。"))?
    };
    #[cfg(not(windows))]
    let mut file =
        File::open(path).map_err(|_| anyhow::anyhow!("无法读取目标程序，请稍后重试。"))?;

    let meta = file
        .metadata()
        .map_err(|_| anyhow::anyhow!("无法读取目标程序属性，请稍后重试。"))?;
    if !meta.is_file() {
        bail!("目标路径不是有效的可执行文件，已中止操作。");
    }
    let actual_sha = hash_opened_file(&mut file)?;
    if !actual_sha.eq_ignore_ascii_case(expected) {
        bail!("程序 SHA-256 完整性校验失败，已中止操作。");
    }
    Ok(file)
}

fn hash_opened_file(file: &mut File) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| anyhow::anyhow!("读取安装包内容失败，请重新下载。"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

#[cfg(any(windows, test))]
fn compute_file_sha256_sanitized(path: &Path) -> Result<String> {
    if is_path_link_or_reparse(path) {
        bail!("检测到文件存在符号链接或重解析点，已中止操作。");
    }
    #[cfg(windows)]
    let mut file = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .map_err(|_| anyhow::anyhow!("无法读取已下载的安装包，请重新下载。"))?
    };
    #[cfg(not(windows))]
    let mut file =
        File::open(path).map_err(|_| anyhow::anyhow!("无法读取已下载的安装包，请重新下载。"))?;

    let meta = file
        .metadata()
        .map_err(|_| anyhow::anyhow!("无法读取安装包属性，请重新下载。"))?;
    if !meta.is_file() {
        bail!("已校验的安装包异常，已中止安装。");
    }
    hash_opened_file(&mut file)
}

/// Re-verifies the staged package path, file size, and SHA-256 using a single deny-write/delete
/// handle (`FILE_SHARE_READ`) and returns that handle so callers launching the binary can hold it
/// open until `Command::spawn()` completes.
fn reverify_staged_package_locked(pkg: &VerifiedPackage) -> Result<File> {
    if let Some(parent) = pkg.file_path.parent()
        && is_path_link_or_reparse(parent)
    {
        bail!("更新暂存目录存在安全风险，已中止安装。");
    }
    if is_path_link_or_reparse(&pkg.file_path) {
        bail!("更新安装包存在安全风险，已中止安装。");
    }
    let metadata = fs::symlink_metadata(&pkg.file_path)
        .map_err(|_| anyhow::anyhow!("找不到已校验的安装包，请重新下载更新。"))?;
    if !metadata.is_file() {
        bail!("已校验的安装包异常，已中止安装。");
    }
    if metadata.len() != pkg.file_size
        || pkg
            .expected_file_size
            .is_some_and(|expected| metadata.len() != expected)
    {
        let _ = fs::remove_file(&pkg.file_path);
        bail!("安装前再次校验文件大小失败，已删除临时安装包并中止安装。");
    }
    match open_read_locked_and_verify_sha256(&pkg.file_path, &pkg.sha256) {
        Ok(lock_file) => Ok(lock_file),
        Err(_) => {
            let _ = fs::remove_file(&pkg.file_path);
            bail!("安装前再次校验 SHA-256 失败，已删除临时安装包并中止安装。");
        }
    }
}

/// Re-verifies the staged package path, size, and SHA-256 right before installation using a single
/// opened file handle (preventing path-based TOCTOU) and returns sanitized user-facing errors.
pub fn reverify_staged_package(pkg: &VerifiedPackage) -> Result<()> {
    let _lock = reverify_staged_package_locked(pkg)?;
    Ok(())
}

/// Safe manual-install handoff for MSI packages:
/// re-verifies SHA-256 and file size on disk without spawning `msiexec.exe`, without extra
/// elevation, and without shutting down or exiting the running application (eliminating any
/// unlock-to-open TOCTOU race with `msiexec.exe`).
pub fn prepare_manual_msi_install(pkg: &VerifiedPackage) -> Result<UpdateInstallResult> {
    if pkg.installer_type != InstallerType::Msi {
        bail!("安装包类型不匹配，无法执行 MSI 手动安装校验。");
    }
    reverify_staged_package(pkg)?;
    Ok(UpdateInstallResult {
        action: "manual_msi_install".to_string(),
        used_elevation: false,
        should_exit: false,
        message: "MSI 安装包已完成 SHA-256 完整性校验，请打开所在文件夹手动双击运行安装。"
            .to_string(),
    })
}

#[cfg(any(windows, test))]
fn write_session_file_atomic(target: &Path, content: &str) -> Result<()> {
    let parent = target.parent().context("会话目录无效")?;
    if is_path_link_or_reparse(parent) || is_path_link_or_reparse(target) {
        bail!("会话路径存在安全风险");
    }
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .context("会话文件名无效")?;
    if !is_whitelisted_session_file_name(file_name) {
        bail!("会话文件名不在受控白名单内");
    }
    let tmp = parent.join(format!(".hs-{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .context("无法写入会话状态文件")?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, target).or_else(|_| {
        let _ = fs::remove_file(target);
        fs::rename(&tmp, target)
    })?;
    Ok(())
}

#[cfg(windows)]
fn can_write_directory(directory: &Path) -> bool {
    if !directory.is_dir() || is_path_link_or_reparse(directory) {
        return false;
    }
    let probe_path = directory.join(format!(
        ".cpah-update-probe-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe_path);
            true
        }
        Err(_) => false,
    }
}

/// Copies a verified source binary from ONE opened `File` handle into an exclusively created
/// destination file while computing SHA-256 on the exact copied bytes (defeating path TOCTOU).
#[cfg(windows)]
fn copy_single_handle_and_verify_sha256(
    source_path: &Path,
    dest_path: &Path,
    expected_sha256: &str,
) -> Result<()> {
    if let Some(parent) = source_path.parent()
        && is_path_link_or_reparse(parent)
    {
        bail!("更新暂存目录存在安全风险，已中止安装。");
    }
    if is_path_link_or_reparse(source_path) {
        bail!("更新安装包存在安全风险，已中止安装。");
    }
    let mut src = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(source_path)
            .map_err(|_| anyhow::anyhow!("找不到已校验的安装包，请重新下载。"))?
    };

    let meta = src
        .metadata()
        .map_err(|_| anyhow::anyhow!("无法读取安装包属性，请重新下载。"))?;
    if !meta.is_file() {
        bail!("已校验的安装包异常，已中止安装。");
    }

    let mut dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest_path)
        .map_err(|_| anyhow::anyhow!("无法在程序目录创建临时更新文件，请检查磁盘空间与权限。"))?;

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => {
                drop(dst);
                let _ = fs::remove_file(dest_path);
                bail!("读取安装包内容失败，请重新下载。");
            }
        };
        if dst.write_all(&buf[..read]).is_err() {
            drop(dst);
            let _ = fs::remove_file(dest_path);
            bail!("写入临时更新文件失败，请检查磁盘空间后重试。");
        }
        hasher.update(&buf[..read]);
    }
    if dst.sync_all().is_err() {
        drop(dst);
        let _ = fs::remove_file(dest_path);
        bail!("刷新临时更新文件失败，请稍后重试。");
    }
    drop(dst);

    let actual_sha = hex_lower(&hasher.finalize());
    if !actual_sha.eq_ignore_ascii_case(expected_sha256.trim()) {
        let _ = fs::remove_file(dest_path);
        let _ = fs::remove_file(source_path);
        bail!("安装前再次校验 SHA-256 失败，已删除临时安装包并中止安装。");
    }
    Ok(())
}

/// Copies `source` into an exclusively created `dest` from a single deny-write/delete handle
/// and returns the SHA-256 digest of the exact bytes written.
#[cfg(windows)]
fn copy_executable_exclusive_and_hash(source: &Path, dest: &Path) -> Result<String> {
    if is_path_link_or_reparse(source) {
        bail!("当前程序路径存在符号链接或目录联接，已中止更新。");
    }
    let mut src = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(source)
            .map_err(|_| anyhow::anyhow!("无法读取当前程序以准备更新助手。"))?
    };

    let mut dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|_| anyhow::anyhow!("无法创建独立的更新助手文件。"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = src
            .read(&mut buf)
            .map_err(|_| anyhow::anyhow!("读取当前程序失败，请稍后重试。"))?;
        if read == 0 {
            break;
        }
        dst.write_all(&buf[..read])
            .map_err(|_| anyhow::anyhow!("复制更新助手文件失败，请检查磁盘空间。"))?;
        hasher.update(&buf[..read]);
    }
    dst.sync_all()
        .map_err(|_| anyhow::anyhow!("刷新更新助手文件失败。"))?;
    Ok(hex_lower(&hasher.finalize()))
}

#[cfg(windows)]
struct OwnedWinHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Handle was opened via Win32 API and is owned uniquely by this wrapper.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn verify_stdio_are_pipes() -> Result<()> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

    // SAFETY: Standard handle retrieval and file type inspection are safe Win32 queries.
    let h_in = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let h_out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if h_in.is_null()
        || h_in == INVALID_HANDLE_VALUE
        || h_out.is_null()
        || h_out == INVALID_HANDLE_VALUE
    {
        bail!("missing inherited stdio pipe handles");
    }
    let in_type = unsafe { GetFileType(h_in) };
    let out_type = unsafe { GetFileType(h_out) };
    if in_type != FILE_TYPE_PIPE || out_type != FILE_TYPE_PIPE {
        bail!("trusted parent channel requires inherited anonymous pipes");
    }
    Ok(())
}

#[cfg(windows)]
fn get_real_parent_pid() -> Result<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let my_pid = std::process::id();
    // SAFETY: Standard ToolHelp snapshot walk; handle is closed unconditionally before return.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        bail!("unable to inspect process table for parent verification");
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

    let mut found_ppid: Option<u32> = None;
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        if entry.th32ProcessID == my_pid {
            found_ppid = Some(entry.th32ParentProcessID);
            break;
        }
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe { CloseHandle(snap) };

    match found_ppid {
        Some(0) | None => bail!("real parent process id is missing or zero"),
        Some(ppid) => Ok(ppid),
    }
}

#[cfg(windows)]
fn query_process_image_path(handle: windows_sys::Win32::Foundation::HANDLE) -> Result<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;

    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: Buffer is writable with `len` elements and valid through the Win32 call.
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    if ok == 0 || len == 0 {
        bail!("unable to query parent process image path");
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}

#[cfg(windows)]
fn verify_and_open_trusted_parent(
    claimed_parent_pid: u32,
    expected_target_exe: &Path,
    expected_target_identity: &str,
) -> Result<OwnedWinHandle> {
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    const STILL_ACTIVE: u32 = 259;

    if claimed_parent_pid == 0 {
        bail!("refusing parent pid 0");
    }
    if claimed_parent_pid == std::process::id() {
        bail!("parent pid cannot match helper pid");
    }
    let real_ppid = get_real_parent_pid()?;
    if real_ppid != claimed_parent_pid {
        bail!("claimed parent pid does not match real OS parent process");
    }

    // SAFETY: OpenProcess returns null on failure; non-null handle is wrapped in OwnedWinHandle.
    let raw = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            claimed_parent_pid,
        )
    };
    if raw.is_null() {
        bail!("unable to open live parent process handle");
    }
    let handle = OwnedWinHandle(raw);

    let mut exit_code: u32 = 0;
    // SAFETY: handle is valid and exit_code is a valid stack pointer.
    let ok = unsafe { GetExitCodeProcess(handle.0, &mut exit_code) };
    if ok == 0 || exit_code != STILL_ACTIVE {
        bail!("parent process is no longer alive");
    }

    let parent_image = query_process_image_path(handle.0)?;
    let canon_parent =
        dunce::canonicalize(&parent_image).context("unable to canonicalize parent image path")?;
    let canon_target =
        dunce::canonicalize(expected_target_exe).context("unable to canonicalize target path")?;
    if canon_parent != canon_target {
        bail!("parent process image does not match target executable");
    }

    let parent_sha = compute_file_sha256_sanitized(&canon_parent)
        .context("unable to verify parent executable identity")?;
    if !parent_sha.eq_ignore_ascii_case(expected_target_identity.trim()) {
        bail!("parent executable SHA-256 identity mismatch");
    }
    Ok(handle)
}

#[cfg(windows)]
fn verify_trusted_helper_parent_for_new_app(claimed_helper_pid: u32, run_id: &str) -> Result<()> {
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const STILL_ACTIVE: u32 = 259;

    if claimed_helper_pid == 0 || claimed_helper_pid == std::process::id() {
        bail!("invalid helper parent pid");
    }
    let real_ppid = get_real_parent_pid()?;
    if real_ppid != claimed_helper_pid {
        bail!("helper pid does not match real OS parent process");
    }

    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, claimed_helper_pid) };
    if raw.is_null() {
        bail!("unable to open live helper parent process");
    }
    let handle = OwnedWinHandle(raw);

    let mut exit_code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle.0, &mut exit_code) };
    if ok == 0 || exit_code != STILL_ACTIVE {
        bail!("helper parent process is no longer alive");
    }

    let helper_image = query_process_image_path(handle.0)?;
    let expected_helper = isolated_handoff_root()
        .join(format!("{SESSION_DIR_PREFIX}{run_id}"))
        .join(format!("{HELPER_EXE_PREFIX}{run_id}{HELPER_EXE_SUFFIX}"));
    let canon_actual =
        dunce::canonicalize(&helper_image).context("unable to canonicalize helper image path")?;
    let canon_expected = dunce::canonicalize(&expected_helper)
        .context("unable to canonicalize expected helper path")?;
    if canon_actual != canon_expected {
        bail!("parent process is not the authenticated portable updater helper");
    }
    Ok(())
}

/// Mandatory helper self-identity verification: helper is copied verbatim from the parent binary,
/// so its on-disk SHA-256 MUST match both `expected_helper_sha256` and `expected_target_identity`.
#[cfg(windows)]
fn verify_helper_self_identity(
    expected_helper_sha256: &str,
    expected_target_identity: &str,
) -> Result<()> {
    let expected_helper = expected_helper_sha256.trim();
    let expected_target = expected_target_identity.trim();
    if !is_hex_64(expected_helper) || !is_hex_64(expected_target) {
        bail!("missing or invalid mandatory helper/target SHA-256 identity");
    }
    if !expected_helper.eq_ignore_ascii_case(expected_target) {
        bail!("helper identity does not match parent target identity");
    }
    let self_exe = std::env::current_exe().context("unable to resolve helper executable")?;
    let self_sha = compute_file_sha256_sanitized(&self_exe)
        .context("helper binary self-verification failed")?;
    if !self_sha.eq_ignore_ascii_case(expected_helper) {
        bail!("helper binary identity mismatch");
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: u64) -> Result<String> {
    let mut line = String::new();
    let mut limited = reader.take(max_bytes + 1);
    let n = limited
        .read_line(&mut line)
        .context("failed to read from trusted IPC pipe")?;
    if n == 0 {
        bail!("trusted IPC pipe closed unexpectedly");
    }
    if line.len() as u64 > max_bytes {
        bail!("trusted IPC message exceeded maximum allowed length");
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

#[cfg(windows)]
fn spawn_pipe_line_reader<R: Read + Send + 'static>(reader: R) -> mpsc::Receiver<Result<String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf_reader = BufReader::new(reader);
        loop {
            match read_bounded_line(&mut buf_reader, MAX_IPC_LINE_BYTES) {
                Ok(line) => {
                    if tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(err));
                    break;
                }
            }
        }
    });
    rx
}

/// Checks whether the current process was launched with `--update-verify-ready` by the
/// authenticated portable updater helper and, ONLY after verifying the inherited pipe channel,
/// live helper parent process identity, and own binary SHA-256, replies with
/// `CPAH_NEW_APP_READY:<nonce>` over the inherited `stdout` pipe (writes zero files to disk).
/// Strictly compiled and enabled ONLY on Windows.
#[cfg(windows)]
pub fn signal_new_app_ready_if_requested() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.iter().skip(1).any(|a| a == UPDATE_VERIFY_READY_FLAG) {
        let _ = signal_new_app_ready_over_stdio();
    }
}

#[cfg(windows)]
fn signal_new_app_ready_over_stdio() -> Result<()> {
    verify_stdio_are_pipes()?;
    let mut stdin = BufReader::new(std::io::stdin());
    let mut stdout = std::io::stdout();
    signal_new_app_ready_over_channel(
        &mut stdin,
        &mut stdout,
        |helper_pid, run_id, target_identity| {
            verify_trusted_helper_parent_for_new_app(helper_pid, run_id)?;
            let self_exe = std::env::current_exe().context("unable to resolve current exe")?;
            let self_sha = compute_file_sha256_sanitized(&self_exe)?;
            if !self_sha.eq_ignore_ascii_case(target_identity.trim()) {
                bail!("new app binary SHA-256 mismatch");
            }
            Ok(())
        },
    )
}

#[cfg(any(windows, test))]
fn signal_new_app_ready_over_channel<R, W, V>(
    reader: &mut R,
    writer: &mut W,
    verify_fn: V,
) -> Result<()>
where
    R: BufRead,
    W: Write,
    V: FnOnce(u32, &str, &str) -> Result<()>,
{
    let raw = read_bounded_line(reader, MAX_IPC_LINE_BYTES)?;
    let challenge: NewAppReadyChallenge =
        serde_json::from_str(&raw).context("invalid new-app readiness challenge payload")?;
    if challenge.helper_pid == 0 {
        bail!("refusing helper pid 0");
    }
    if !is_hex_32(challenge.run_id.trim()) || !is_hex_32(challenge.new_app_nonce.trim()) {
        bail!("invalid readiness challenge runId or nonce");
    }
    if !is_hex_64(challenge.target_identity.trim()) {
        bail!("invalid readiness challenge target identity");
    }
    verify_fn(
        challenge.helper_pid,
        challenge.run_id.trim(),
        challenge.target_identity.trim(),
    )?;
    writeln!(
        writer,
        "{NEW_APP_READY_LINE_PREFIX}{}",
        challenge.new_app_nonce.trim()
    )?;
    writer.flush()?;
    Ok(())
}

/// Early CLI entry point checked in `main.rs` before Tauri / single-instance / SQLite start.
/// Returns `Some(exit_code)` if this process was invoked as the pure-Rust portable update helper.
/// Strictly compiled and enabled ONLY on Windows.
#[cfg(windows)]
pub fn maybe_run_portable_updater_helper() -> Option<i32> {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == APPLY_PORTABLE_UPDATE_FLAG) {
        match run_portable_helper(&args[2..]) {
            Ok(()) => Some(0),
            Err(error) => {
                eprintln!("cpah-docs portable updater error: {error}");
                Some(1)
            }
        }
    } else {
        None
    }
}

/// Phase 1 pre-flight for portable executables (runs BEFORE pausing or shutting down runtimes):
/// - Checks target directory & target exe are not symlinks/reparse points.
/// - Checks target directory is writable by the current user; if protected (e.g. `Program Files`),
///   returns `PortablePreflight::ProtectedDirectory` without triggering UAC or exiting.
/// - Copies the verified package from a single opened file handle into an exclusively created
///   same-volume file in `target_dir` while re-verifying SHA-256 on the exact copied stream.
/// - Creates an isolated authenticated session directory under `isolated_handoff_root()`, writes
///   `session-auth.txt`, and copies `current_exe` as an identity-hashed pure-Rust helper binary.
#[cfg(windows)]
pub fn prepare_portable_install(
    pkg: &VerifiedPackage,
    current_exe: &Path,
) -> Result<PortablePreflight> {
    let target_dir = current_exe
        .parent()
        .ok_or_else(|| anyhow::anyhow!("无法确定当前程序所在目录。"))?;
    if is_path_link_or_reparse(target_dir) || is_path_link_or_reparse(current_exe) {
        bail!("当前程序路径存在符号链接或目录联接，无法执行原地更新，请手动下载安装。");
    }
    if !can_write_directory(target_dir) {
        reverify_staged_package(pkg)?;
        return Ok(PortablePreflight::ProtectedDirectory);
    }

    let target_identity = compute_file_sha256_sanitized(current_exe)
        .map_err(|_| anyhow::anyhow!("无法校验当前程序完整性，已中止更新。"))?;

    let handoff_root = isolated_handoff_root();
    if fs::create_dir_all(&handoff_root).is_err() || is_path_link_or_reparse(&handoff_root) {
        bail!("无法创建独立的更新交接目录，请稍后重试。");
    }

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let session_token = uuid::Uuid::new_v4().simple().to_string();
    let handshake_dir = handoff_root.join(format!("{SESSION_DIR_PREFIX}{run_id}"));
    if fs::create_dir(&handshake_dir).is_err() || is_path_link_or_reparse(&handshake_dir) {
        bail!("无法创建更新会话目录，请稍后重试。");
    }
    if write_session_file_atomic(&handshake_dir.join(SESSION_AUTH_FILE), &session_token).is_err() {
        let _ = fs::remove_file(handshake_dir.join(SESSION_AUTH_FILE));
        let _ = fs::remove_dir(&handshake_dir);
        bail!("无法初始化更新会话认证文件，请稍后重试。");
    }

    let same_vol_staged_exe =
        target_dir.join(format!("{STAGED_EXE_PREFIX}{run_id}{STAGED_EXE_SUFFIX}"));
    let backup_exe = target_dir.join(format!("{BACKUP_EXE_PREFIX}{run_id}{BACKUP_EXE_SUFFIX}"));
    if let Err(error) =
        copy_single_handle_and_verify_sha256(&pkg.file_path, &same_vol_staged_exe, &pkg.sha256)
    {
        cleanup_authenticated_session_dir_under(
            &handshake_dir,
            &handoff_root,
            Some(&run_id),
            &session_token,
            true,
        );
        return Err(error);
    }

    let helper_exe = handshake_dir.join(format!("{HELPER_EXE_PREFIX}{run_id}{HELPER_EXE_SUFFIX}"));
    let expected_helper_sha256 = match copy_executable_exclusive_and_hash(current_exe, &helper_exe)
    {
        Ok(sha) if sha.eq_ignore_ascii_case(&target_identity) => sha,
        Ok(_) => {
            let _ = fs::remove_file(&same_vol_staged_exe);
            cleanup_authenticated_session_dir_under(
                &handshake_dir,
                &handoff_root,
                Some(&run_id),
                &session_token,
                true,
            );
            bail!("复制更新助手过程中检测到程序文件变化，已中止更新。");
        }
        Err(error) => {
            let _ = fs::remove_file(&same_vol_staged_exe);
            cleanup_authenticated_session_dir_under(
                &handshake_dir,
                &handoff_root,
                Some(&run_id),
                &session_token,
                true,
            );
            return Err(error);
        }
    };

    Ok(PortablePreflight::Ready(Box::new(
        PreparedPortableInstall {
            run_id,
            target_exe: current_exe.to_path_buf(),
            target_identity,
            same_vol_staged_exe,
            backup_exe,
            helper_exe,
            expected_helper_sha256,
            handshake_dir,
            session_token,
            expected_sha256: pkg.sha256.clone(),
            ready_nonce: uuid::Uuid::new_v4().simple().to_string(),
            commit_nonce: uuid::Uuid::new_v4().simple().to_string(),
            new_app_nonce: uuid::Uuid::new_v4().simple().to_string(),
        },
    )))
}

/// Phase 3 launch for prepared portable install:
/// - Opens `helper_exe` with `FILE_SHARE_READ` (denying concurrent write/delete) and verifies its
///   SHA-256 directly on that handle, holding the handle open continuously across `Command::spawn()`.
/// - Passes ZERO secrets/paths on CLI; delivers the authenticated payload over inherited anonymous
///   pipes (`stdin`/`stdout`), waits for `CPAH_HELPER_READY:<nonce>`, writes
///   `CPAH_PARENT_COMMIT:<nonce>`, and immediately closes the write end.
#[cfg(windows)]
pub fn launch_prepared_portable_helper(
    prepared: &PreparedPortableInstall,
    current_pid: u32,
) -> Result<UpdateInstallResult> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if current_pid == 0 {
        bail!("当前进程标识异常，已中止安装。");
    }
    validate_authenticated_session_dir_under(
        &prepared.handshake_dir,
        &isolated_handoff_root(),
        Some(&prepared.run_id),
        &prepared.session_token,
    )
    .map_err(|_| anyhow::anyhow!("更新会话目录校验失败，已中止安装。"))?;
    validate_controlled_staged_exe(
        &prepared.same_vol_staged_exe,
        &prepared.target_exe,
        Some(&prepared.run_id),
    )
    .map_err(|_| anyhow::anyhow!("更新暂存文件校验失败，已中止安装。"))?;
    validate_controlled_backup_exe(&prepared.backup_exe, &prepared.target_exe, &prepared.run_id)
        .map_err(|_| anyhow::anyhow!("更新备份路径校验失败，已中止安装。"))?;

    // Hold FILE_SHARE_READ (deny write/delete) handle across SHA-256 verification -> spawn().
    let helper_lock =
        open_read_locked_and_verify_sha256(&prepared.helper_exe, &prepared.expected_helper_sha256)
            .map_err(|_| {
                prepared.cleanup_staging();
                anyhow::anyhow!("更新助手完整性校验失败，已中止安装。")
            })?;

    let mut child = Command::new(&prepared.helper_exe)
        .arg(APPLY_PORTABLE_UPDATE_FLAG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|_| anyhow::anyhow!("无法启动内置更新助手，请尝试手动下载安装。"))?;
    // Process image handle is now established by the OS; release our share-read lock handle.
    drop(helper_lock);

    let mut child_stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("无法建立更新助手受控输入通道，本次更新已取消。"))?;
    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("无法建立更新助手受控输出通道，本次更新已取消。"))?;

    let payload = HelperChannelPayload {
        parent_pid: current_pid,
        run_id: prepared.run_id.clone(),
        session_root: prepared.handshake_dir.clone(),
        session_token: prepared.session_token.clone(),
        target_exe: prepared.target_exe.clone(),
        target_identity: prepared.target_identity.clone(),
        staged_path: prepared.same_vol_staged_exe.clone(),
        backup_path: prepared.backup_exe.clone(),
        expected_sha256: prepared.expected_sha256.clone(),
        expected_helper_sha256: prepared.expected_helper_sha256.clone(),
        ready_nonce: prepared.ready_nonce.clone(),
        commit_nonce: prepared.commit_nonce.clone(),
        new_app_nonce: prepared.new_app_nonce.clone(),
    };
    let payload_line =
        serde_json::to_string(&payload).map_err(|_| anyhow::anyhow!("无法封装更新交接参数。"))?;
    if writeln!(child_stdin, "{payload_line}").is_err() || child_stdin.flush().is_err() {
        drop(child_stdin);
        let _ = child.kill();
        let _ = child.wait();
        prepared.cleanup_staging();
        bail!("无法向更新助手发送受控参数，本次更新已取消。");
    }

    let stdout_rx = spawn_pipe_line_reader(child_stdout);
    let expected_ready = format!("{HELPER_READY_LINE_PREFIX}{}", prepared.ready_nonce);
    let helper_ready = match stdout_rx.recv_timeout(Duration::from_secs(8)) {
        Ok(Ok(line)) => line.trim() == expected_ready,
        _ => false,
    };

    if !helper_ready {
        drop(child_stdin);
        let _ = child.kill();
        let _ = child.wait();
        let status_path = prepared.handshake_dir.join(HELPER_STATUS_FILE);
        if let Ok(record) = read_helper_status_file(&status_path)
            && record.run_id.eq_ignore_ascii_case(&prepared.run_id)
        {
            tracing::warn!(
                run_id = %record.run_id,
                state = %record.state,
                message = %record.message,
                "portable updater helper reported failure during handshake"
            );
        }
        prepared.cleanup_staging();
        bail!("更新助手未在预期时间内就绪，本次更新已取消。");
    }

    if writeln!(
        child_stdin,
        "{PARENT_COMMIT_LINE_PREFIX}{}",
        prepared.commit_nonce
    )
    .is_err()
        || child_stdin.flush().is_err()
    {
        drop(child_stdin);
        let _ = child.kill();
        let _ = child.wait();
        prepared.cleanup_staging();
        bail!("无法向更新助手发送确认信号，本次更新已取消。");
    }
    // Explicitly close write end of trusted parent pipe right after commit.
    drop(child_stdin);

    Ok(UpdateInstallResult {
        action: "launched_portable_updater".to_string(),
        used_elevation: false,
        should_exit: true,
        message: "正在重启并替换为新版本程序…".to_string(),
    })
}

/// Launches NSIS `.exe` installers on Windows (native UAC handled by Windows), holding a
/// `FILE_SHARE_READ` lock handle continuously across SHA-256 verification and `Command::spawn()`.
/// MSI packages safely degrade to verified manual installation (no `msiexec.exe`, no app exit)
/// to eliminate unlock-to-open TOCTOU races with `msiexec.exe`.
#[cfg(windows)]
pub fn launch_native_installer(pkg: &VerifiedPackage) -> Result<UpdateInstallResult> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const DETACHED_PROCESS: u32 = 0x0000_0008;

    match pkg.installer_type {
        InstallerType::Nsis => {
            let pkg_lock = reverify_staged_package_locked(pkg)?;
            Command::new(&pkg.file_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(DETACHED_PROCESS)
                .spawn()
                .map_err(|_| anyhow::anyhow!("无法启动新版本安装程序，请尝试手动下载安装。"))?;
            drop(pkg_lock);
            Ok(UpdateInstallResult {
                action: "launched_installer".to_string(),
                used_elevation: false,
                should_exit: true,
                message: "已启动新版本安装程序，当前程序即将退出。".to_string(),
            })
        }
        InstallerType::Msi => prepare_manual_msi_install(pkg),
        InstallerType::PortableExe | InstallerType::Zip | InstallerType::Dmg => {
            bail!("安装包类型不匹配，无法调用系统安装器。")
        }
    }
}

#[cfg(any(windows, test))]
fn validate_payload_invariants(
    payload: &HelperChannelPayload,
    expected_handoff_root: &Path,
) -> Result<()> {
    if payload.parent_pid == 0 {
        bail!("refusing parent pid 0");
    }
    if !is_hex_32(payload.run_id.trim())
        || !is_hex_32(payload.session_token.trim())
        || !is_hex_32(payload.ready_nonce.trim())
        || !is_hex_32(payload.commit_nonce.trim())
        || !is_hex_32(payload.new_app_nonce.trim())
    {
        bail!("invalid runId, session token, or handshake nonce format");
    }
    if !is_hex_64(payload.expected_sha256.trim())
        || !is_hex_64(payload.expected_helper_sha256.trim())
        || !is_hex_64(payload.target_identity.trim())
    {
        bail!("missing or invalid SHA-256 digest in helper channel payload");
    }
    validate_authenticated_session_dir_under(
        &payload.session_root,
        expected_handoff_root,
        Some(payload.run_id.trim()),
        payload.session_token.trim(),
    )?;
    validate_controlled_staged_exe(
        &payload.staged_path,
        &payload.target_exe,
        Some(payload.run_id.trim()),
    )?;
    validate_controlled_backup_exe(
        &payload.backup_path,
        &payload.target_exe,
        payload.run_id.trim(),
    )?;
    Ok(())
}

/// Entry point for the built-in portable updater helper (`--apply-portable-update`).
/// Strictly compiled ONLY on Windows. Refuses untrusted CLI arguments, requires inherited
/// anonymous pipes, verifies real OS parent process identity and mandatory helper self-identity
/// BEFORE any file write or cleanup.
#[cfg(windows)]
fn run_portable_helper(extra_args: &[OsString]) -> Result<()> {
    if !extra_args.is_empty() {
        bail!(
            "refusing untrusted CLI arguments; helper accepts parameters only via trusted parent pipe"
        );
    }
    verify_stdio_are_pipes()?;

    let stdin_rx = spawn_pipe_line_reader(std::io::stdin());
    let first_line = stdin_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| anyhow::anyhow!("timed out reading trusted parent payload"))??;
    let payload: HelperChannelPayload =
        serde_json::from_str(&first_line).context("invalid helper channel payload JSON")?;

    let handoff_root = isolated_handoff_root();
    // Pre-auth gate: NEVER write, replace, or delete anything before ALL channel & identity checks pass!
    validate_payload_invariants(&payload, &handoff_root)?;
    verify_helper_self_identity(&payload.expected_helper_sha256, &payload.target_identity)?;

    let parent_handle = verify_and_open_trusted_parent(
        payload.parent_pid,
        &payload.target_exe,
        &payload.target_identity,
    )?;

    let result = execute_portable_update_core(
        &payload,
        &handoff_root,
        Duration::from_secs(15),
        Duration::from_secs(30),
        Duration::from_secs(15),
        |p| verify_helper_self_identity(&p.expected_helper_sha256, &p.target_identity),
        |ready_nonce| {
            let mut stdout = std::io::stdout();
            writeln!(stdout, "{HELPER_READY_LINE_PREFIX}{ready_nonce}")?;
            stdout.flush()?;
            Ok(())
        },
        |commit_nonce, timeout| {
            let expected = format!("{PARENT_COMMIT_LINE_PREFIX}{commit_nonce}");
            match stdin_rx.recv_timeout(timeout) {
                Ok(Ok(line)) if line.trim() == expected => Ok(()),
                Ok(Ok(_)) => bail!("parent commit nonce mismatch"),
                Ok(Err(_)) => bail!("parent closed trusted pipe before commit (aborted)"),
                Err(_) => bail!("timed out waiting for parent commit signal"),
            }
        },
        move |_pid, timeout| wait_for_parent_handle_exit(parent_handle, timeout),
        atomic_replace_file_win32_classified,
        launch_updated_app_and_wait_ready,
    );

    match &result {
        Ok(()) => {
            cleanup_authenticated_session_dir_under(
                &payload.session_root,
                &handoff_root,
                Some(payload.run_id.trim()),
                payload.session_token.trim(),
                true,
            );
        }
        Err(error) => {
            let err_text = error.to_string();
            let state =
                if err_text.contains("rollback failed") || err_text.contains("rollback aborted") {
                    "rollback_failed"
                } else if err_text.contains("rolled back") || err_text.contains("restored") {
                    "rolled_back"
                } else {
                    "error"
                };
            let _ = write_helper_status_file(
                &payload.session_root,
                payload.run_id.trim(),
                state,
                &err_text,
            );
            cleanup_authenticated_session_dir_under(
                &payload.session_root,
                &handoff_root,
                Some(payload.run_id.trim()),
                payload.session_token.trim(),
                false,
            );
        }
    }
    result
}

#[cfg(windows)]
fn to_wide_null(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Atomically replaces `target` with `replacement` while creating `backup` in a single
/// Win32 `ReplaceFileW` call (zero missing-executable window!).
/// Classifies Win32 error `1176` / `1177` as `ReplaceFileError::Critical` so callers NEVER
/// blindly retry after the original target has already been moved to `backup`.
#[cfg(windows)]
pub(crate) fn atomic_replace_file_win32_classified(
    target: &Path,
    replacement: &Path,
    backup: Option<&Path>,
) -> std::result::Result<(), ReplaceFileError> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};

    let target_w = to_wide_null(target);
    let replacement_w = to_wide_null(replacement);
    let backup_w = backup.map(to_wide_null);
    let backup_ptr = backup_w
        .as_ref()
        .map_or(std::ptr::null(), |buf| buf.as_ptr());

    // SAFETY: All pointers are valid null-terminated UTF-16 buffers living through the call.
    let ok = unsafe {
        ReplaceFileW(
            target_w.as_ptr(),
            replacement_w.as_ptr(),
            backup_ptr,
            REPLACEFILE_IGNORE_MERGE_ERRORS,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if ok == 0 {
        // SAFETY: Reads thread-local Win32 last error immediately after ReplaceFileW failure.
        let code = unsafe { GetLastError() };
        if code == WIN32_ERROR_UNABLE_TO_MOVE_REPLACEMENT
            || code == WIN32_ERROR_UNABLE_TO_MOVE_REPLACEMENT_2
        {
            return Err(ReplaceFileError::Critical {
                code,
                message: "ReplaceFileW critical move failure".to_string(),
            });
        }
        return Err(ReplaceFileError::Retryable(format!(
            "ReplaceFileW failed with win32 code {code}"
        )));
    }
    Ok(())
}

#[cfg(all(not(windows), test))]
pub(crate) fn atomic_replace_file_win32_classified(
    target: &Path,
    replacement: &Path,
    backup: Option<&Path>,
) -> std::result::Result<(), ReplaceFileError> {
    if let Some(backup_path) = backup
        && target.exists()
    {
        fs::rename(target, backup_path)
            .map_err(|e| ReplaceFileError::Retryable(format!("backup rename failed: {e}")))?;
    }
    fs::rename(replacement, target)
        .map_err(|e| ReplaceFileError::Retryable(format!("replacement rename failed: {e}")))?;
    Ok(())
}

#[cfg(windows)]
fn wait_for_parent_handle_exit(parent_handle: OwnedWinHandle, timeout: Duration) -> Result<()> {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    let timeout_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
    // SAFETY: parent_handle is a valid PROCESS_SYNCHRONIZE handle closed by Drop.
    let wait_res = unsafe { WaitForSingleObject(parent_handle.0, timeout_ms) };
    drop(parent_handle);

    if wait_res == WAIT_OBJECT_0 {
        std::thread::sleep(Duration::from_millis(150));
        Ok(())
    } else {
        bail!("parent process did not exit before timeout")
    }
}

#[cfg(test)]
fn wait_for_pid_exit(pid: u32, _timeout: Duration) -> Result<()> {
    if pid == 0 {
        bail!("refusing parent pid 0");
    }
    Ok(())
}

/// Launches the verified `target_exe` WHILE holding `target_lock` (`FILE_SHARE_READ`) continuously
/// across `Command::spawn()`, then authenticates the new process over inherited anonymous pipes
/// (`stdin` challenge -> `stdout` `CPAH_NEW_APP_READY:<nonce>`).
#[cfg(windows)]
fn launch_updated_app_and_wait_ready(
    target_exe: &Path,
    target_lock: File,
    run_id: &str,
    expected_target_sha256: &str,
    expected_nonce: &str,
    timeout: Duration,
) -> Result<()> {
    use std::process::{Command, Stdio};

    let mut child = Command::new(target_exe)
        .arg(UPDATE_VERIFY_READY_FLAG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to launch updated executable")?;
    // Process image handle is now established by the OS; release our share-read lock handle.
    drop(target_lock);

    let mut child_stdin = child
        .stdin
        .take()
        .context("failed to open stdin pipe to updated executable")?;
    let child_stdout = child
        .stdout
        .take()
        .context("failed to open stdout pipe from updated executable")?;

    let challenge = NewAppReadyChallenge {
        helper_pid: std::process::id(),
        run_id: run_id.to_string(),
        target_identity: expected_target_sha256.to_string(),
        new_app_nonce: expected_nonce.to_string(),
    };
    let challenge_line =
        serde_json::to_string(&challenge).context("failed to serialize new-app challenge")?;
    if writeln!(child_stdin, "{challenge_line}").is_err() || child_stdin.flush().is_err() {
        drop(child_stdin);
        let _ = child.kill();
        let _ = child.wait();
        bail!("failed to write readiness challenge to updated executable");
    }
    // Close write end immediately so new app sees a clean EOF after reading the challenge line.
    drop(child_stdin);

    let stdout_rx = spawn_pipe_line_reader(child_stdout);
    let expected_line = format!("{NEW_APP_READY_LINE_PREFIX}{expected_nonce}");
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        match stdout_rx.recv_timeout(remaining) {
            Ok(Ok(line)) if line.trim() == expected_line => return Ok(()),
            Ok(Ok(_)) => continue,
            Ok(Err(_)) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    bail!("updated executable did not signal readiness over trusted pipe before timeout")
}

/// Pre-verifies that `backup_exe` exists, is non-reparse, and matches `original_target_sha256`
/// BEFORE overwriting `target_exe`, then atomically restores `backup_exe` back to `target_exe`
/// and post-verifies the restored target SHA-256. Never overwrites target with a corrupted backup!
#[cfg(any(windows, test))]
fn restore_backup_and_verify<R>(
    target_exe: &Path,
    backup_exe: &Path,
    original_target_sha256: &str,
    replace_fn: &mut R,
) -> Result<()>
where
    R: FnMut(&Path, &Path, Option<&Path>) -> std::result::Result<(), ReplaceFileError>,
{
    if is_path_link_or_reparse(backup_exe) {
        bail!("rollback aborted before overwrite: backup path is a symlink or reparse point");
    }
    if is_path_link_or_reparse(target_exe) {
        bail!("rollback aborted before overwrite: target path is a symlink or reparse point");
    }
    let backup_meta = fs::symlink_metadata(backup_exe)
        .context("rollback aborted before overwrite: backup executable is missing")?;
    if !backup_meta.is_file() {
        bail!("rollback aborted before overwrite: backup path is not a regular file");
    }

    // Mandatory pre-rollback verification BEFORE overwriting target!
    let backup_sha = compute_file_sha256_sanitized(backup_exe)
        .context("rollback aborted before overwrite: unable to read backup executable")?;
    if !backup_sha.eq_ignore_ascii_case(original_target_sha256.trim()) {
        bail!(
            "rollback aborted before overwrite: backup executable SHA-256 mismatch (corrupted backup)"
        );
    }

    if target_exe.exists() {
        if let Err(err) = replace_fn(target_exe, backup_exe, None) {
            if !target_exe.exists() && backup_exe.exists() {
                fs::rename(backup_exe, target_exe)
                    .context("fallback rename during rollback failed")?;
            } else {
                bail!("atomic rollback ReplaceFileW failed: {err}");
            }
        }
    } else {
        fs::rename(backup_exe, target_exe).context("failed to rename backup back to target")?;
    }

    let restored_sha = compute_file_sha256_sanitized(target_exe)
        .context("failed to read restored target executable after rollback")?;
    if !restored_sha.eq_ignore_ascii_case(original_target_sha256.trim()) {
        bail!("restored executable SHA-256 mismatch after rollback");
    }
    Ok(())
}

/// Core pure-Rust portable replacement workflow (unit-testable with real `ReplaceFileW`,
/// real `FILE_SHARE_READ` locking, mandatory self/channel auth, and injectable pipe/process hooks).
#[cfg(any(windows, test))]
#[allow(clippy::too_many_arguments)]
fn execute_portable_update_core<A, SR, WC, W, R, L>(
    payload: &HelperChannelPayload,
    expected_handoff_root: &Path,
    commit_timeout: Duration,
    pid_timeout: Duration,
    new_app_timeout: Duration,
    self_auth_fn: A,
    send_ready_fn: SR,
    wait_commit_fn: WC,
    wait_pid_fn: W,
    mut replace_fn: R,
    launch_new_app_fn: L,
) -> Result<()>
where
    A: FnOnce(&HelperChannelPayload) -> Result<()>,
    SR: FnOnce(&str) -> Result<()>,
    WC: FnOnce(&str, Duration) -> Result<()>,
    W: FnOnce(u32, Duration) -> Result<()>,
    R: FnMut(&Path, &Path, Option<&Path>) -> std::result::Result<(), ReplaceFileError>,
    L: FnOnce(&Path, File, &str, &str, &str, Duration) -> Result<()>,
{
    // Step 0: Strictly authenticate channel invariants + mandatory helper self-check BEFORE any
    // filesystem write, replacement, or cleanup!
    validate_payload_invariants(payload, expected_handoff_root)?;
    self_auth_fn(payload)?;

    // Step 1: Signal helper readiness to parent over trusted stdout pipe.
    send_ready_fn(payload.ready_nonce.trim())?;

    // Step 2: Wait for parent commit authorization over trusted stdin pipe.
    if let Err(error) = wait_commit_fn(payload.commit_nonce.trim(), commit_timeout) {
        cleanup_controlled_staged_file(
            &payload.staged_path,
            &payload.target_exe,
            Some(payload.run_id.trim()),
        );
        return Err(error);
    }

    // Step 3: Wait for authenticated parent PID to exit; MUST ABORT on timeout or PID 0!
    if payload.parent_pid == 0 {
        bail!("refusing parent pid 0");
    }
    if let Err(error) = wait_pid_fn(payload.parent_pid, pid_timeout) {
        cleanup_controlled_staged_file(
            &payload.staged_path,
            &payload.target_exe,
            Some(payload.run_id.trim()),
        );
        return Err(error);
    }

    // Step 4: Verify original target SHA-256 matches authenticated `target_identity` before replace.
    let original_target_sha = compute_file_sha256_sanitized(&payload.target_exe)
        .context("unable to hash original target executable before replacement")?;
    if !original_target_sha.eq_ignore_ascii_case(payload.target_identity.trim()) {
        cleanup_controlled_staged_file(
            &payload.staged_path,
            &payload.target_exe,
            Some(payload.run_id.trim()),
        );
        bail!("target executable SHA-256 no longer matches authenticated parent target identity");
    }

    // Step 5: Single-step atomic replacement via Win32 ReplaceFileW using controlled backup_path.
    // Re-verify reparse points + staged SHA-256 BEFORE EVERY attempt!
    // NEVER blindly retry on Win32 error 1176 / 1177!
    let backup_exe = &payload.backup_path;
    let mut replaced = false;
    let mut last_replace_err: Option<String> = None;

    for _attempt in 0..15 {
        validate_controlled_staged_exe(
            &payload.staged_path,
            &payload.target_exe,
            Some(payload.run_id.trim()),
        )?;
        validate_controlled_backup_exe(backup_exe, &payload.target_exe, payload.run_id.trim())?;
        let staged_sha = compute_file_sha256_sanitized(&payload.staged_path)?;
        if !staged_sha.eq_ignore_ascii_case(payload.expected_sha256.trim()) {
            cleanup_controlled_staged_file(
                &payload.staged_path,
                &payload.target_exe,
                Some(payload.run_id.trim()),
            );
            bail!("staged binary SHA-256 mismatch before ReplaceFileW");
        }

        match replace_fn(&payload.target_exe, &payload.staged_path, Some(backup_exe)) {
            Ok(()) => {
                replaced = true;
                break;
            }
            Err(ReplaceFileError::Critical { code, message }) => {
                cleanup_controlled_staged_file(
                    &payload.staged_path,
                    &payload.target_exe,
                    Some(payload.run_id.trim()),
                );
                if !payload.target_exe.exists() && backup_exe.exists() {
                    restore_backup_and_verify(
                        &payload.target_exe,
                        backup_exe,
                        &original_target_sha,
                        &mut replace_fn,
                    )
                    .with_context(|| {
                        format!("{message} (code {code}) and failed to restore target from backup")
                    })?;
                    bail!("{message} (code {code}); restored original executable from backup");
                }
                if payload.target_exe.exists() {
                    let current_sha = compute_file_sha256_sanitized(&payload.target_exe).ok();
                    if current_sha
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&original_target_sha))
                    {
                        let _ = fs::remove_file(backup_exe);
                        bail!("{message} (code {code}); original executable remains intact");
                    }
                    if backup_exe.exists() {
                        restore_backup_and_verify(
                            &payload.target_exe,
                            backup_exe,
                            &original_target_sha,
                            &mut replace_fn,
                        )
                        .with_context(|| {
                            format!("{message} (code {code}) and failed post-error rollback")
                        })?;
                        bail!("{message} (code {code}); rolled back corrupted target from backup");
                    }
                }
                bail!("{message} (code {code}); manual recovery required");
            }
            Err(ReplaceFileError::Retryable(msg)) => {
                last_replace_err = Some(msg);
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    if !replaced {
        cleanup_controlled_staged_file(
            &payload.staged_path,
            &payload.target_exe,
            Some(payload.run_id.trim()),
        );
        bail!(
            "{}",
            last_replace_err
                .unwrap_or_else(|| "atomic replacement failed after retries".to_string())
        );
    }

    // Step 5.5 + Step 6: Open replaced target with FILE_SHARE_READ (denying write/delete),
    // verify SHA-256 on that exact handle, and hold the handle continuously through spawn()!
    let target_lock = match open_read_locked_and_verify_sha256(
        &payload.target_exe,
        &payload.expected_sha256,
    ) {
        Ok(lock_file) => lock_file,
        Err(_) => {
            match restore_backup_and_verify(
                &payload.target_exe,
                backup_exe,
                &original_target_sha,
                &mut replace_fn,
            ) {
                Ok(()) => {
                    bail!("post-replace target SHA-256 verification failed (rolled back)")
                }
                Err(rb_err) => {
                    bail!(
                        "post-replace target SHA-256 verification failed AND rollback failed: {rb_err}"
                    )
                }
            }
        }
    };

    match launch_new_app_fn(
        &payload.target_exe,
        target_lock,
        payload.run_id.trim(),
        payload.expected_sha256.trim(),
        payload.new_app_nonce.trim(),
        new_app_timeout,
    ) {
        Ok(()) => {
            let _ = fs::remove_file(backup_exe);
            Ok(())
        }
        Err(launch_err) => {
            match restore_backup_and_verify(
                &payload.target_exe,
                backup_exe,
                &original_target_sha,
                &mut replace_fn,
            ) {
                Ok(()) => {
                    bail!("new executable failed readiness check (rolled back): {launch_err}")
                }
                Err(rb_err) => {
                    bail!("new executable failed ({launch_err}) AND rollback failed: {rb_err}")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::UpdateChannel;
    use std::io::Cursor;

    fn make_helper_fixture() -> (tempfile::TempDir, HelperChannelPayload, Vec<u8>, Vec<u8>) {
        let root = tempfile::tempdir().unwrap();
        // Include spaces, CJK, and curly single quote in path to prove zero shell interpolation issues.
        let target_dir = root.path().join("Program Files 路径’Test");
        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let session_token = uuid::Uuid::new_v4().simple().to_string();
        let session_root = root.path().join(format!("{SESSION_DIR_PREFIX}{run_id}"));
        fs::create_dir_all(&target_dir).unwrap();
        fs::create_dir_all(&session_root).unwrap();
        write_session_file_atomic(&session_root.join(SESSION_AUTH_FILE), &session_token).unwrap();

        let target_exe = target_dir.join("CPAH Docs.exe");
        let staged_path =
            target_dir.join(format!("{STAGED_EXE_PREFIX}{run_id}{STAGED_EXE_SUFFIX}"));
        let backup_path =
            target_dir.join(format!("{BACKUP_EXE_PREFIX}{run_id}{BACKUP_EXE_SUFFIX}"));
        let old_bytes = b"MZ_OLD_VERSION_155".to_vec();
        let new_bytes = b"MZ_NEW_VERSION_160".to_vec();
        fs::write(&target_exe, &old_bytes).unwrap();
        fs::write(&staged_path, &new_bytes).unwrap();
        let old_sha = hex_lower(&Sha256::digest(&old_bytes));
        let new_sha = hex_lower(&Sha256::digest(&new_bytes));

        let payload = HelperChannelPayload {
            parent_pid: 99999,
            run_id,
            session_root,
            session_token,
            target_exe,
            target_identity: old_sha.clone(),
            staged_path,
            backup_path,
            expected_sha256: new_sha,
            expected_helper_sha256: old_sha,
            ready_nonce: uuid::Uuid::new_v4().simple().to_string(),
            commit_nonce: uuid::Uuid::new_v4().simple().to_string(),
            new_app_nonce: uuid::Uuid::new_v4().simple().to_string(),
        };
        (root, payload, old_bytes, new_bytes)
    }

    #[test]
    fn reverify_detects_tampered_file_and_deletes_it() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("CPAH-Docs-v1.6.0.exe");
        let original = b"MZ_original_payload";
        fs::write(&file, original).unwrap();
        let expected_sha = hex_lower(&Sha256::digest(original));

        let pkg = VerifiedPackage {
            channel: UpdateChannel::Stable,
            version: "1.6.0".to_string(),
            file_path: file.clone(),
            sha256: expected_sha,
            file_size: original.len() as u64,
            expected_file_size: Some(original.len() as u64),
            installer_type: InstallerType::PortableExe,
            primary_url: Some("https://example.com/app.exe".to_string()),
            used_url: "https://example.com/app.exe".to_string(),
            used_fallback: false,
        };

        assert!(reverify_staged_package(&pkg).is_ok());

        fs::write(&file, b"MZ_tampered_payload").unwrap();
        let err = reverify_staged_package(&pkg).unwrap_err();
        assert!(err.to_string().contains("SHA-256"));
        assert!(!file.exists(), "tampered file must be removed immediately");
    }

    #[test]
    fn rejects_pid_zero_failed_self_check_and_unauthenticated_paths_without_modifying_files() {
        let (root, mut payload, old_bytes, new_bytes) = make_helper_fixture();

        // 1. Explicit PID 0 rejection -> zero replacements or cleanups!
        payload.parent_pid = 0;
        let err_pid0 = execute_portable_update_core(
            &payload,
            root.path(),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
            |_| Ok(()),
            |_| panic!("must not signal ready when pid == 0"),
            |_, _| panic!("must not wait commit when pid == 0"),
            |_, _| panic!("must not wait pid when pid == 0"),
            atomic_replace_file_win32_classified,
            |_, _, _, _, _, _| panic!("must not launch when pid == 0"),
        )
        .unwrap_err();
        assert!(err_pid0.to_string().contains("pid 0"));
        assert_eq!(fs::read(&payload.target_exe).unwrap(), old_bytes);
        assert_eq!(
            fs::read(&payload.staged_path).unwrap(),
            new_bytes,
            "unauthenticated run must NOT delete staged file"
        );
        assert!(
            payload.session_root.join(SESSION_AUTH_FILE).exists(),
            "unauthenticated run must NOT clean session dir"
        );

        // Also direct wait_for_pid_exit(0) must explicitly reject PID 0.
        assert!(wait_for_pid_exit(0, Duration::from_secs(1)).is_err());

        // 2. Mandatory helper self-check failure -> zero replacements or cleanups!
        payload.parent_pid = 99999;
        let err_self = execute_portable_update_core(
            &payload,
            root.path(),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
            |_| bail!("helper binary identity mismatch"),
            |_| panic!("must not signal ready when self-check fails"),
            |_, _| panic!("must not wait commit when self-check fails"),
            |_, _| panic!("must not wait pid when self-check fails"),
            atomic_replace_file_win32_classified,
            |_, _, _, _, _, _| panic!("must not launch when self-check fails"),
        )
        .unwrap_err();
        assert!(err_self.to_string().contains("identity mismatch"));
        assert_eq!(fs::read(&payload.target_exe).unwrap(), old_bytes);
        assert!(payload.staged_path.exists());

        // 3. New-app readiness channel rejects helper_pid == 0 and invalid payloads without writing files.
        let bad_challenge = serde_json::json!({
            "helperPid": 0,
            "runId": payload.run_id,
            "targetIdentity": payload.expected_sha256,
            "newAppNonce": payload.new_app_nonce
        })
        .to_string()
            + "\n";
        let mut reader = BufReader::new(Cursor::new(bad_challenge.into_bytes()));
        let mut out = Vec::new();
        assert!(
            signal_new_app_ready_over_channel(&mut reader, &mut out, |_, _, _| Ok(())).is_err()
        );
        assert!(out.is_empty());

        // 4. Untrusted CLI arguments to helper are rejected immediately (Windows entry).
        #[cfg(windows)]
        assert!(
            run_portable_helper(&[OsString::from("--target"), OsString::from("C:\\x.exe")])
                .is_err()
        );

        // 5. Arbitrary non-whitelisted directories and files are never deleted.
        let victim_dir = root.path().join("arbitrary-user-dir");
        fs::create_dir_all(&victim_dir).unwrap();
        let victim_file = victim_dir.join("important.txt");
        fs::write(&victim_file, b"do not touch").unwrap();
        let fake_token = uuid::Uuid::new_v4().simple().to_string();
        cleanup_authenticated_session_dir_under(&victim_dir, root.path(), None, &fake_token, true);
        assert!(victim_file.exists());
        cleanup_controlled_staged_file(&victim_file, &payload.target_exe, None);
        assert!(victim_file.exists());
    }

    #[cfg(windows)]
    #[test]
    fn file_share_read_lock_blocks_concurrent_write_and_delete_while_allowing_spawn() {
        use std::process::{Command, Stdio};

        let root = tempfile::tempdir().unwrap();
        let copied_exe = root.path().join("probe-self.exe");
        // Copy the current test binary itself (guaranteed valid signed/PE Windows executable).
        let current_test_exe = std::env::current_exe().unwrap();
        let expected_sha =
            copy_executable_exclusive_and_hash(&current_test_exe, &copied_exe).unwrap();

        let lock = open_read_locked_and_verify_sha256(&copied_exe, &expected_sha).unwrap();

        // Concurrent write and delete MUST fail while FILE_SHARE_READ lock is held!
        assert!(
            OpenOptions::new().write(true).open(&copied_exe).is_err(),
            "FILE_SHARE_READ lock must block concurrent write"
        );
        assert!(
            fs::remove_file(&copied_exe).is_err(),
            "FILE_SHARE_READ lock must block concurrent delete"
        );
        assert!(
            fs::rename(&copied_exe, root.path().join("renamed.exe")).is_err(),
            "FILE_SHARE_READ lock must block concurrent rename/replace"
        );

        // Spawning the locked executable MUST succeed while the lock handle is still open!
        let mut child = Command::new(&copied_exe)
            .arg("--list")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn must succeed while FILE_SHARE_READ lock is held");
        drop(lock);
        let status = child.wait().unwrap();
        assert!(status.success());
    }

    #[test]
    fn pure_rust_helper_replaces_atomically_via_replacefilew_and_cleans_backup_after_ready() {
        let (root, payload, _old_bytes, new_bytes) = make_helper_fixture();

        let res = execute_portable_update_core(
            &payload,
            root.path(),
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(2),
            |_| Ok(()),
            |_ready_nonce| Ok(()),
            |_commit_nonce, _timeout| Ok(()),
            |_pid, _timeout| Ok(()),
            atomic_replace_file_win32_classified,
            |target, target_lock, run_id, expected_sha, nonce, _timeout| {
                // Verify target_lock is held open during launch callback and blocks writes on Windows.
                #[cfg(windows)]
                assert!(
                    OpenOptions::new().write(true).open(target).is_err(),
                    "target_lock must stay open into launch callback"
                );
                assert_eq!(fs::read(target).unwrap(), new_bytes);
                drop(target_lock);

                // Exercise the real new-app challenge/response pipe protocol.
                let challenge = serde_json::json!({
                    "helperPid": 12345,
                    "runId": run_id,
                    "targetIdentity": expected_sha,
                    "newAppNonce": nonce
                })
                .to_string()
                    + "\n";
                let mut reader = BufReader::new(Cursor::new(challenge.into_bytes()));
                let mut out = Vec::new();
                signal_new_app_ready_over_channel(&mut reader, &mut out, |pid, rid, id| {
                    assert_eq!(pid, 12345);
                    assert_eq!(rid, run_id);
                    assert_eq!(id, expected_sha);
                    Ok(())
                })?;
                let reply = String::from_utf8(out).unwrap();
                assert_eq!(reply.trim(), format!("{NEW_APP_READY_LINE_PREFIX}{nonce}"));
                Ok(())
            },
        );
        assert!(res.is_ok(), "atomic replacement should succeed: {res:?}");
        assert_eq!(fs::read(&payload.target_exe).unwrap(), new_bytes);
        assert!(!payload.staged_path.exists());
        assert!(!payload.backup_path.exists());
        let remaining: Vec<_> = fs::read_dir(payload.target_exe.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(remaining, vec!["CPAH Docs.exe"]);
    }

    #[test]
    fn pure_rust_helper_aborts_on_handshake_timeout_and_pid_wait_timeout() {
        // Case 1: Commit timeout / pipe closed -> aborts without touching target.
        let (root1, payload1, old_bytes1, _new_bytes1) = make_helper_fixture();
        let err1 = execute_portable_update_core(
            &payload1,
            root1.path(),
            Duration::from_millis(60),
            Duration::from_secs(1),
            Duration::from_secs(1),
            |_| Ok(()),
            |_| Ok(()),
            |_, _| bail!("timed out waiting for parent commit signal"),
            |_pid, _timeout| Ok(()),
            atomic_replace_file_win32_classified,
            |_, _, _, _, _, _| panic!("must never launch after commit timeout"),
        )
        .unwrap_err();
        assert!(err1.to_string().contains("commit"));
        assert_eq!(fs::read(&payload1.target_exe).unwrap(), old_bytes1);
        assert!(!payload1.staged_path.exists());

        // Case 2: PID wait timeout -> MUST ABORT immediately without replacing target!
        let (root2, payload2, old_bytes2, _new_bytes2) = make_helper_fixture();
        let err2 = execute_portable_update_core(
            &payload2,
            root2.path(),
            Duration::from_secs(1),
            Duration::from_millis(50),
            Duration::from_secs(1),
            |_| Ok(()),
            |_| Ok(()),
            |_, _| Ok(()),
            |_pid, _timeout| bail!("parent process did not exit before timeout"),
            atomic_replace_file_win32_classified,
            |_, _, _, _, _, _| panic!("must never launch new app after PID timeout"),
        )
        .unwrap_err();
        assert!(err2.to_string().contains("timeout"));
        assert_eq!(fs::read(&payload2.target_exe).unwrap(), old_bytes2);
        assert!(!payload2.staged_path.exists());
    }

    #[test]
    fn replacefilew_error_1177_stops_retrying_and_restores_original_binary() {
        let (root, payload, old_bytes, _new_bytes) = make_helper_fixture();

        let mut replace_attempts = 0usize;
        let err = execute_portable_update_core(
            &payload,
            root.path(),
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(2),
            |_| Ok(()),
            |_| Ok(()),
            |_, _| Ok(()),
            |_pid, _timeout| Ok(()),
            |target, _replacement, backup| {
                replace_attempts += 1;
                if let Some(backup_path) = backup {
                    fs::rename(target, backup_path).unwrap();
                }
                Err(ReplaceFileError::Critical {
                    code: 1177,
                    message: "ReplaceFileW critical move failure".to_string(),
                })
            },
            |_, _, _, _, _, _| panic!("must never launch app after 1177 error"),
        )
        .unwrap_err();

        assert_eq!(
            replace_attempts, 1,
            "error 1177 must NEVER blindly retry ReplaceFileW"
        );
        assert!(err.to_string().contains("1177"));
        assert!(err.to_string().contains("restored"));
        assert_eq!(
            fs::read(&payload.target_exe).unwrap(),
            old_bytes,
            "original binary must be restored from backup after 1177"
        );
    }

    #[test]
    fn post_replace_target_tampering_aborts_launch_and_rolls_back_backup() {
        let (root, payload, old_bytes, _new_bytes) = make_helper_fixture();

        let err = execute_portable_update_core(
            &payload,
            root.path(),
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(2),
            |_| Ok(()),
            |_| Ok(()),
            |_, _| Ok(()),
            |_pid, _timeout| Ok(()),
            |target, replacement, backup| {
                atomic_replace_file_win32_classified(target, replacement, backup)?;
                if backup.is_some() {
                    fs::write(target, b"MZ_TAMPERED_AFTER_REPLACE").unwrap();
                }
                Ok(())
            },
            |_, _, _, _, _, _| panic!("must NEVER launch tampered target executable"),
        )
        .unwrap_err();

        assert!(err.to_string().contains("post-replace target SHA-256"));
        assert!(err.to_string().contains("rolled back"));
        assert_eq!(
            fs::read(&payload.target_exe).unwrap(),
            old_bytes,
            "backup must be restored when post-replace SHA-256 check fails"
        );
    }

    #[test]
    fn rollback_preverifies_backup_and_refuses_to_overwrite_target_with_corrupted_backup() {
        let (root, payload, _old_bytes, new_bytes) = make_helper_fixture();

        let err = execute_portable_update_core(
            &payload,
            root.path(),
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(2),
            |_| Ok(()),
            |_| Ok(()),
            |_, _| Ok(()),
            |_pid, _timeout| Ok(()),
            |target, replacement, backup| {
                atomic_replace_file_win32_classified(target, replacement, backup)?;
                // Corrupt the backup file BEFORE rollback triggers!
                if let Some(backup_path) = backup {
                    fs::write(backup_path, b"MZ_CORRUPTED_BACKUP_DO_NOT_RESTORE").unwrap();
                }
                Ok(())
            },
            |_target, target_lock, _rid, _sha, _nonce, _timeout| {
                drop(target_lock);
                bail!("simulated readiness failure")
            },
        )
        .unwrap_err();

        assert!(
            err.to_string()
                .contains("rollback aborted before overwrite"),
            "expected pre-overwrite backup verification failure, got: {err}"
        );
        assert_eq!(
            fs::read(&payload.target_exe).unwrap(),
            new_bytes,
            "corrupted backup must NEVER overwrite target executable"
        );
    }

    #[test]
    fn pure_rust_helper_rolls_back_backup_when_new_app_fails_readiness() {
        let (root, payload, old_bytes, _new_bytes) = make_helper_fixture();

        let err = execute_portable_update_core(
            &payload,
            root.path(),
            Duration::from_secs(2),
            Duration::from_secs(2),
            Duration::from_secs(2),
            |_| Ok(()),
            |_| Ok(()),
            |_, _| Ok(()),
            |_pid, _timeout| Ok(()),
            atomic_replace_file_win32_classified,
            |_target, target_lock, _rid, _sha, _nonce, _timeout| {
                drop(target_lock);
                bail!("simulated new process readiness timeout")
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("rolled back"));
        assert_eq!(
            fs::read(&payload.target_exe).unwrap(),
            old_bytes,
            "original binary must be atomically restored on new-app readiness failure"
        );
        let remaining: Vec<_> = fs::read_dir(payload.target_exe.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(remaining, vec!["CPAH Docs.exe"]);
    }

    #[test]
    fn helper_status_file_reader_validates_schema_and_rejects_corrupted_or_truncated_files() {
        let root = tempfile::tempdir().unwrap();
        let run_id = uuid::Uuid::new_v4().simple().to_string();

        // 1. Valid structured status record round-trips cleanly.
        write_helper_status_file(root.path(), &run_id, "rolled_back", "new app timed out").unwrap();
        let parsed = read_helper_status_file(&root.path().join(HELPER_STATUS_FILE)).unwrap();
        assert_eq!(parsed.schema_version, HELPER_STATUS_SCHEMA_VERSION);
        assert_eq!(parsed.run_id, run_id);
        assert_eq!(parsed.state, "rolled_back");
        assert_eq!(parsed.message, "new app timed out");

        // 2. Empty file -> rejected.
        let empty = root.path().join("empty.txt");
        fs::write(&empty, b"").unwrap();
        assert!(read_helper_status_file(&empty).is_err());

        // 3. Truncated JSON -> rejected.
        let truncated = root.path().join("truncated.txt");
        fs::write(&truncated, br#"{"schemaVersion":1,"runId":""#).unwrap();
        assert!(read_helper_status_file(&truncated).is_err());

        // 4. Invalid UTF-8 / binary garbage -> rejected.
        let corrupt = root.path().join("corrupt.txt");
        fs::write(&corrupt, [0xFF, 0xFE, 0x00, 0x41]).unwrap();
        assert!(read_helper_status_file(&corrupt).is_err());

        // 5. Unrecognized state -> rejected.
        let bad_state = root.path().join("bad-state.txt");
        fs::write(
            &bad_state,
            serde_json::json!({
                "schemaVersion": 1,
                "runId": run_id,
                "state": "mystery",
                "message": "x",
                "updatedAt": "2026-12-15T00:00:00Z"
            })
            .to_string(),
        )
        .unwrap();
        assert!(read_helper_status_file(&bad_state).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn preflight_detects_protected_unwritable_directory_without_modifying_files() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        fs::create_dir_all(&stage).unwrap();
        let pkg_file = stage.join("CPAH-Docs-v1.6.0.exe");
        let bytes = b"MZ_VERIFIED_PACKAGE";
        fs::write(&pkg_file, bytes).unwrap();
        let sha = hex_lower(&Sha256::digest(bytes));

        let pkg = VerifiedPackage {
            channel: UpdateChannel::Stable,
            version: "1.6.0".to_string(),
            file_path: pkg_file.clone(),
            sha256: sha,
            file_size: bytes.len() as u64,
            expected_file_size: Some(bytes.len() as u64),
            installer_type: InstallerType::PortableExe,
            primary_url: Some("https://example.com/CPAH-Docs-v1.6.0.exe".to_string()),
            used_url: "https://example.com/CPAH-Docs-v1.6.0.exe".to_string(),
            used_fallback: false,
        };

        let protected_exe = root
            .path()
            .join("nonexistent-protected")
            .join("CPAH Docs.exe");
        let outcome = prepare_portable_install(&pkg, &protected_exe).unwrap();
        assert!(matches!(outcome, PortablePreflight::ProtectedDirectory));
        assert!(
            pkg_file.exists(),
            "verified package must remain intact for manual copy"
        );
    }

    #[test]
    fn msi_install_degrades_to_verified_manual_install_without_spawning_or_exiting() {
        let root = tempfile::tempdir().unwrap();
        let msi_path = root.path().join("CPAH Docs_1.6.0_x64_zh-CN.msi");
        let mut ole_bytes = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        ole_bytes.extend_from_slice(b"_MSI_TEST_PAYLOAD");
        fs::write(&msi_path, &ole_bytes).unwrap();
        let sha = hex_lower(&Sha256::digest(&ole_bytes));

        let pkg = VerifiedPackage {
            channel: UpdateChannel::Stable,
            version: "1.6.0".to_string(),
            file_path: msi_path.clone(),
            sha256: sha,
            file_size: ole_bytes.len() as u64,
            expected_file_size: Some(ole_bytes.len() as u64),
            installer_type: InstallerType::Msi,
            primary_url: Some("https://example.com/CPAH%20Docs_1.6.0_x64_zh-CN.msi".to_string()),
            used_url: "https://example.com/CPAH%20Docs_1.6.0_x64_zh-CN.msi".to_string(),
            used_fallback: false,
        };

        let res = prepare_manual_msi_install(&pkg).unwrap();
        assert_eq!(res.action, "manual_msi_install");
        assert!(!res.should_exit, "MSI manual install must never exit app");
        assert!(!res.used_elevation);
        assert!(
            msi_path.exists(),
            "verified MSI package must remain on disk for manual double-click"
        );

        #[cfg(windows)]
        {
            // Even calling launch_native_installer with MSI must degrade cleanly without msiexec/exit.
            let native_res = launch_native_installer(&pkg).unwrap();
            assert_eq!(native_res.action, "manual_msi_install");
            assert!(!native_res.should_exit);
            assert!(msi_path.exists());
        }

        // Tampering with MSI file before install fails verification and deletes the tampered file.
        fs::write(&msi_path, b"TAMPERED_MSI").unwrap();
        assert!(prepare_manual_msi_install(&pkg).is_err());
        assert!(!msi_path.exists());
    }

    #[test]
    fn consume_pending_helper_statuses_validates_run_id_handles_corruption_and_cleans_up() {
        let root = tempfile::tempdir().unwrap();

        // Session A: valid post-commit failure with matching run_id -> consumed & cleaned up.
        let run_ok = uuid::Uuid::new_v4().simple().to_string();
        let dir_ok = root.path().join(format!("{SESSION_DIR_PREFIX}{run_ok}"));
        fs::create_dir_all(&dir_ok).unwrap();
        write_helper_status_file(&dir_ok, &run_ok, "rolled_back", "new app timed out").unwrap();

        // Session B: valid JSON but mismatched run_id -> rejected (not returned) & cleaned up.
        let run_dir_b = uuid::Uuid::new_v4().simple().to_string();
        let run_wrong_b = uuid::Uuid::new_v4().simple().to_string();
        let dir_b = root.path().join(format!("{SESSION_DIR_PREFIX}{run_dir_b}"));
        fs::create_dir_all(&dir_b).unwrap();
        write_helper_status_file(&dir_b, &run_wrong_b, "error", "spoofed run_id").unwrap();

        // Session C: truncated / corrupted status file -> discarded cleanly & cleaned up.
        let run_corrupt = uuid::Uuid::new_v4().simple().to_string();
        let dir_corrupt = root
            .path()
            .join(format!("{SESSION_DIR_PREFIX}{run_corrupt}"));
        fs::create_dir_all(&dir_corrupt).unwrap();
        fs::write(
            dir_corrupt.join(HELPER_STATUS_FILE),
            br#"{"schemaVersion":1"#,
        )
        .unwrap();

        // Session D: active session with NO status file -> left completely untouched!
        let run_active = uuid::Uuid::new_v4().simple().to_string();
        let dir_active = root
            .path()
            .join(format!("{SESSION_DIR_PREFIX}{run_active}"));
        fs::create_dir_all(&dir_active).unwrap();
        fs::write(dir_active.join(SESSION_AUTH_FILE), &run_active).unwrap();

        let consumed = consume_pending_helper_statuses_under(root.path());
        assert_eq!(consumed.len(), 1);
        assert_eq!(consumed[0].run_id, run_ok);
        assert_eq!(consumed[0].state, "rolled_back");
        assert_eq!(consumed[0].message, "new app timed out");

        assert!(
            !dir_ok.exists(),
            "consumed valid session dir should be removed"
        );
        assert!(
            !dir_b.exists(),
            "mismatched run_id status file & empty session dir should be cleaned"
        );
        assert!(
            !dir_corrupt.exists(),
            "corrupted status file & empty session dir should be cleaned"
        );
        assert!(
            dir_active.join(SESSION_AUTH_FILE).exists(),
            "active session without status file must not be touched"
        );
    }
}
