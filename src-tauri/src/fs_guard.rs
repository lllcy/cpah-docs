use anyhow::{Context, Result, bail};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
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

/// Verifies that a configured root directory still exists as a real directory
/// (not replaced by a symlink or Windows NTFS junction) and returns its canonical path.
pub fn verify_configured_directory_root(path: &Path) -> Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("无法读取配置目录：{}", path.display()))?;
    if is_link_or_reparse_point(&metadata) {
        bail!(
            "配置目录已被替换为符号链接或目录联接，请重新选择目录：{}",
            path.display()
        );
    }
    if !metadata.is_dir() {
        bail!("配置路径不是有效目录：{}", path.display());
    }
    dunce::canonicalize(path).with_context(|| format!("无法解析配置目录：{}", path.display()))
}

/// Verifies that `raw_target` is inside one of the real (non-link) configured roots
/// without traversing any symlink or NTFS junction along the relative path.
pub fn verify_path_in_configured_root(root: &Path, raw_target: &Path) -> Result<PathBuf> {
    let canonical_root = verify_configured_directory_root(root)?;
    let relative = raw_target
        .strip_prefix(root)
        .or_else(|_| raw_target.strip_prefix(&canonical_root))
        .with_context(|| format!("路径不在配置目录内：{}", raw_target.display()))?;
    let mut current = canonical_root.clone();
    for component in relative.components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(part) => {
                current.push(part);
                if is_path_link_or_reparse(&current) {
                    bail!("拒绝通过符号链接或目录联接访问路径：{}", current.display());
                }
            }
            _ => bail!("拒绝不安全的相对路径：{}", raw_target.display()),
        }
    }
    let canonical_target = dunce::canonicalize(&current)
        .with_context(|| format!("无法解析目标路径：{}", current.display()))?;
    if !canonical_target.starts_with(&canonical_root) {
        bail!("拒绝访问配置目录之外的路径：{}", canonical_target.display());
    }
    Ok(canonical_target)
}

/// Returns true if two directory paths are equal or one contains the other.
pub fn paths_overlap(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

/// Returns true if `path` is a safe document/text/media file that may be opened directly
/// via the OS default viewer. Executables, scripts, shortcuts, and extensionless files
/// are rejected so users open their containing folder instead.
pub fn is_safe_openable_document(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "markdown"
            | "txt"
            | "csv"
            | "tsv"
            | "log"
            | "json"
            | "yaml"
            | "yml"
            | "xml"
            | "pdf"
            | "doc"
            | "docx"
            | "docm"
            | "xls"
            | "xlsx"
            | "xlsm"
            | "xlsb"
            | "ppt"
            | "pptx"
            | "pptm"
            | "pps"
            | "ppsx"
            | "ppsm"
            | "pot"
            | "odt"
            | "ods"
            | "odp"
            | "rtf"
            | "epub"
            | "html"
            | "htm"
            | "mhtml"
            | "mht"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "bmp"
            | "gif"
            | "tif"
            | "tiff"
    )
}

/// Returns true if a directory path is a macOS application/installer/automator bundle
/// that `open` would launch as executable code rather than reveal in Finder.
pub fn is_macos_app_bundle(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "app" | "pkg" | "workflow" | "action" | "prefpane" | "qlgenerator"
    )
}

pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") || host.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

pub fn is_loopback_service_url(value: &str) -> bool {
    reqwest::Url::parse(value.trim())
        .ok()
        .and_then(|url| url.host_str().map(is_loopback_host))
        .unwrap_or(false)
}

fn is_shared_cgnat(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
}

pub fn is_disallowed_remote_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    if ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return !allow_loopback;
            }
            v4.is_link_local() || v4.is_private() || v4.is_broadcast() || is_shared_cgnat(v4)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_disallowed_remote_ip(IpAddr::V4(v4), allow_loopback);
            }
            if v6.is_loopback() {
                return !allow_loopback;
            }
            let is_link_local = (v6.segments()[0] & 0xffc0) == 0xfe80;
            let is_unique_local = (v6.segments()[0] & 0xfe00) == 0xfc00;
            is_link_local || is_unique_local
        }
    }
}

#[derive(Debug, Clone)]
pub struct ValidatedTransferTarget {
    pub url: reqwest::Url,
    pub host: String,
    pub resolved_addrs: Vec<SocketAddr>,
}

/// Validates a transfer/update URL AND resolves DNS, rejecting any host that
/// resolves to a disallowed (loopback/private/link-local/CGNAT/multicast) IP.
/// Returns the pinned socket addresses so callers can bind reqwest directly to
/// the verified IPs and prevent DNS rebinding.
pub async fn resolve_and_validate_transfer_url(
    value: &str,
    label: &str,
    allow_loopback: bool,
) -> Result<ValidatedTransferTarget> {
    validate_transfer_url(value, label, allow_loopback)?;
    let parsed =
        reqwest::Url::parse(value.trim()).map_err(|_| anyhow::anyhow!("{label}格式无效"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("{label}缺少有效主机名"))?;
    let clean_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| anyhow::anyhow!("{label}缺少有效端口"))?;
    let allow_loopback_ip = allow_loopback && is_loopback_host(&clean_host);

    let resolved: Vec<SocketAddr> = if let Ok(ip) = clean_host.parse::<IpAddr>() {
        if is_disallowed_remote_ip(ip, allow_loopback_ip) {
            bail!("{label}指向不允许的网络地址");
        }
        vec![SocketAddr::new(ip, port)]
    } else {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((clean_host.as_str(), port))
            .await
            .map_err(|_| anyhow::anyhow!("{label}域名解析失败"))?
            .collect();
        if addrs.is_empty() {
            bail!("{label}域名未返回任何有效地址");
        }
        for addr in &addrs {
            if is_disallowed_remote_ip(addr.ip(), allow_loopback_ip) {
                bail!("{label}解析到不允许的内网或本地回环地址");
            }
        }
        addrs
    };

    Ok(ValidatedTransferTarget {
        url: parsed,
        host: clean_host,
        resolved_addrs: resolved,
    })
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
/// Loopback HTTP/targets are only permitted when the configured service itself is loopback.
pub fn validate_transfer_url(value: &str, label: &str, allow_loopback: bool) -> Result<()> {
    let value = value.trim();
    let parsed = reqwest::Url::parse(value).map_err(|_| anyhow::anyhow!("{label}格式无效"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("{label}必须使用 HTTPS 地址");
    }
    let Some(host) = parsed.host_str() else {
        bail!("{label}缺少有效主机名");
    };
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    if !allow_loopback && is_loopback_host(clean_host) {
        bail!("{label}指向不允许的本地回环地址");
    }
    if let Ok(ip) = clean_host.parse::<IpAddr>()
        && is_disallowed_remote_ip(ip, allow_loopback)
    {
        bail!("{label}指向不允许的网络地址");
    }
    if parsed.scheme() == "http" && !(allow_loopback && is_loopback_host(clean_host)) {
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
    fn safe_document_allowlist_blocks_executables_scripts_and_extensionless_files() {
        assert!(!is_safe_openable_document(Path::new("setup.exe")));
        assert!(!is_safe_openable_document(Path::new("RUN.BAT")));
        assert!(!is_safe_openable_document(Path::new("script.ps1")));
        assert!(!is_safe_openable_document(Path::new("shortcut.lnk")));
        assert!(!is_safe_openable_document(Path::new("install.sh")));
        assert!(!is_safe_openable_document(Path::new(
            "extensionless_binary"
        )));
        assert!(is_safe_openable_document(Path::new("report.pdf")));
        assert!(is_safe_openable_document(Path::new("notes.md")));
        assert!(is_safe_openable_document(Path::new("sheet.xlsx")));
        assert!(is_macos_app_bundle(Path::new("Tool.app")));
        assert!(!is_macos_app_bundle(Path::new("backup.sh")));
    }

    #[test]
    fn validates_service_and_transfer_urls() {
        assert_eq!(
            validate_service_base_url(" https://mineru.net/api/v4/ ", "MinerU API 地址").unwrap(),
            "https://mineru.net/api/v4"
        );
        assert!(validate_service_base_url("http://mineru.net/api/v4", "MinerU API 地址").is_err());
        assert!(validate_service_base_url("http://127.0.0.1:8080/v4", "MinerU API 地址").is_ok());

        // Remote service must reject loopback, private, IPv4-mapped IPv6, and plain HTTP transfer URLs.
        assert!(
            validate_transfer_url(
                "https://oss.example.com/file.zip?sig=abc",
                "下载地址",
                false
            )
            .is_ok()
        );
        assert!(
            validate_transfer_url("http://127.0.0.1:8080/file.zip", "下载地址", false).is_err()
        );
        assert!(validate_transfer_url("https://localhost/file.zip", "下载地址", false).is_err());
        assert!(
            validate_transfer_url("https://[::ffff:127.0.0.1]/file.zip", "下载地址", false)
                .is_err()
        );
        assert!(validate_transfer_url("https://10.0.0.1/file.zip", "下载地址", false).is_err());
        assert!(
            validate_transfer_url("http://169.254.169.254/latest/meta-data", "下载地址", false)
                .is_err()
        );
        assert!(
            validate_transfer_url(
                "https://169.254.169.254/latest/meta-data",
                "下载地址",
                false
            )
            .is_err()
        );
        assert!(
            validate_transfer_url("http://oss.example.com/file.zip", "下载地址", false).is_err()
        );

        // Local mock service explicitly allows loopback HTTP transfer URLs.
        assert!(validate_transfer_url("http://127.0.0.1:8080/upload", "上传地址", true).is_ok());
        // Even in loopback test mode, private non-loopback and CGNAT IPs are blocked.
        assert!(validate_transfer_url("https://10.0.0.1/file.exe", "下载地址", true).is_err());
        assert!(validate_transfer_url("https://100.64.0.1/file.exe", "下载地址", false).is_err());
    }

    #[tokio::test]
    async fn resolve_and_validate_pins_loopback_when_allowed_and_blocks_otherwise() {
        let allowed =
            resolve_and_validate_transfer_url("http://127.0.0.1:8080/test", "下载地址", true)
                .await
                .unwrap();
        assert_eq!(allowed.host, "127.0.0.1");
        assert_eq!(allowed.resolved_addrs.len(), 1);

        // Localhost domain resolves to loopback and must be rejected when allow_loopback=false.
        assert!(
            resolve_and_validate_transfer_url("https://localhost/test", "下载地址", false)
                .await
                .is_err()
        );
        // Even with allow_loopback=true, private RFC1918 targets are rejected.
        assert!(
            resolve_and_validate_transfer_url("https://192.168.1.10/test", "下载地址", true)
                .await
                .is_err()
        );
    }
}
