use anyhow::{Result, bail};
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use walkdir::DirEntry;

/// Returns true if the metadata represents a symlink or (on Windows) a directory
/// reparse point such as an NTFS junction, which `is_symlink()` does not flag.
pub fn is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.is_dir() && (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

/// Checks via `symlink_metadata` whether `path` is a symlink or Windows NTFS junction.
pub fn is_path_link_or_reparse(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| is_link_or_reparse_point(&metadata))
}

/// Checks whether a `walkdir::DirEntry` is a symlink or Windows NTFS junction.
pub fn is_walkdir_link_or_reparse(entry: &DirEntry) -> bool {
    if entry.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        if entry.file_type().is_dir() && is_path_link_or_reparse(entry.path()) {
            return true;
        }
    }
    false
}

/// Returns true if two directory paths are equal or one contains the other.
pub fn paths_overlap(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

/// Returns true if `path` has an executable, script, installer, or shortcut extension
/// that must not be launched directly by OS shell openers (`ShellExecuteW` / `open`).
pub fn is_executable_or_script(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "exe"
            | "bat"
            | "cmd"
            | "com"
            | "scr"
            | "pif"
            | "msi"
            | "msp"
            | "mst"
            | "ps1"
            | "psm1"
            | "psd1"
            | "vbs"
            | "vbe"
            | "js"
            | "jse"
            | "wsf"
            | "wsh"
            | "hta"
            | "cpl"
            | "reg"
            | "inf"
            | "lnk"
            | "url"
            | "jar"
            | "sh"
            | "bash"
            | "zsh"
            | "command"
            | "tool"
            | "app"
            | "pkg"
            | "dmg"
            | "workflow"
            | "scpt"
            | "applescript"
            | "action"
            | "appimage"
            | "run"
    )
}

pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback())
}

/// Validates a remote service Base URL (HTTPS required for non-loopback hosts,
/// no embedded credentials, no query string or fragment).
pub fn validate_service_base_url(value: &str, label: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        bail!("{label}不能为空");
    }
    let parsed = reqwest::Url::parse(value).map_err(|_| anyhow::anyhow!("{label}格式无效"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("{label}必须以 http:// 或 https:// 开头");
    }
    let Some(host) = parsed.host_str() else {
        bail!("{label}必须包含有效主机名");
    };
    if parsed.scheme() == "http" && !is_loopback_host(host) {
        bail!("HTTP 仅允许用于 localhost 或回环 IP；远程服务必须使用 HTTPS");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("{label}不允许包含用户名或密码");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("{label}不允许包含查询参数或片段");
    }
    Ok(value.trim_end_matches('/').to_string())
}

/// Validates a server-returned pre-signed upload/download URL (query parameters allowed).
/// Rejects cleartext HTTP for non-loopback targets, embedded credentials, fragments,
/// and link-local / unspecified IP addresses.
pub fn validate_transfer_url(value: &str, label: &str) -> Result<()> {
    let value = value.trim();
    let parsed = reqwest::Url::parse(value).map_err(|_| anyhow::anyhow!("{label}格式无效"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("{label}必须使用 HTTPS 地址");
    }
    let Some(host) = parsed.host_str() else {
        bail!("{label}缺少有效主机名");
    };
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        let disallowed = ip.is_unspecified()
            || ip.is_multicast()
            || match ip {
                IpAddr::V4(v4) => v4.is_link_local(),
                IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
            };
        if disallowed {
            bail!("{label}指向不允许的网络地址");
        }
    }
    if parsed.scheme() == "http" && !is_loopback_host(host) {
        bail!("{label}必须使用 HTTPS 地址");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("{label}不允许包含用户名或密码");
    }
    if parsed.fragment().is_some() {
        bail!("{label}不允许包含片段标识");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_extension_denylist_blocks_scripts_and_allows_documents() {
        assert!(is_executable_or_script(Path::new("setup.exe")));
        assert!(is_executable_or_script(Path::new("RUN.BAT")));
        assert!(is_executable_or_script(Path::new("script.ps1")));
        assert!(is_executable_or_script(Path::new("shortcut.lnk")));
        assert!(is_executable_or_script(Path::new("Tool.app")));
        assert!(is_executable_or_script(Path::new("install.sh")));
        assert!(!is_executable_or_script(Path::new("report.pdf")));
        assert!(!is_executable_or_script(Path::new("notes.md")));
        assert!(!is_executable_or_script(Path::new("sheet.xlsx")));
        assert!(!is_executable_or_script(Path::new("folder")));
    }

    #[test]
    fn validates_service_and_transfer_urls() {
        assert_eq!(
            validate_service_base_url(" https://mineru.net/api/v4/ ", "MinerU API 地址").unwrap(),
            "https://mineru.net/api/v4"
        );
        assert!(validate_service_base_url("http://mineru.net/api/v4", "MinerU API 地址").is_err());
        assert!(validate_service_base_url("http://127.0.0.1:8080/v4", "MinerU API 地址").is_ok());
        assert!(
            validate_transfer_url("https://oss.example.com/file.zip?sig=abc", "下载地址").is_ok()
        );
        assert!(
            validate_transfer_url("http://169.254.169.254/latest/meta-data", "下载地址").is_err()
        );
        assert!(
            validate_transfer_url("https://169.254.169.254/latest/meta-data", "下载地址").is_err()
        );
        assert!(validate_transfer_url("http://oss.example.com/file.zip", "下载地址").is_err());
    }
}
