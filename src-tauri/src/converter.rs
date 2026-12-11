pub use crate::local_conversion::{LocalConversion, convert as convert_locally};
use crate::models::{ConversionEngine, TaskRecord, WatchProfile};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

const LOCAL_EXTENSIONS: &[&str] = &[
    "md", "doc", "docx", "docm", "xls", "xlsx", "xlsm", "xlsb", "ppt", "pps", "pot", "pptx",
    "pptm", "ppsx", "ppsm", "odt", "ods", "odp", "rtf", "epub", "pdf", "html", "htm", "mhtml",
    "mht", "csv", "txt",
];
const MINERU_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp"];

#[derive(Debug, Clone)]
pub struct ConversionAsset {
    pub relative_path: PathBuf,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionWarning {
    pub message: String,
    pub location: Option<String>,
}

impl ConversionWarning {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            location: None,
        }
    }

    pub fn with_location(message: impl Into<String>, location: Option<String>) -> Self {
        Self {
            message: message.into(),
            location,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConversionArtifact {
    pub markdown: String,
    pub assets: Vec<ConversionAsset>,
    pub warnings: Vec<ConversionWarning>,
}

#[derive(Debug, Clone)]
pub struct StagedMinerUPart {
    pub index: i64,
    pub page_start: i64,
    pub page_end: i64,
    pub stage_dir: PathBuf,
}

pub fn is_supported(path: &Path) -> bool {
    extension(path).is_some_and(|value| {
        LOCAL_EXTENSIONS.contains(&value) || MINERU_EXTENSIONS.contains(&value)
    })
}

pub fn is_enabled(path: &Path, enabled_extensions: &[String]) -> bool {
    extension(path).is_some_and(|value| {
        enabled_extensions
            .iter()
            .any(|enabled| enabled.eq_ignore_ascii_case(value))
    })
}

pub fn default_engine(path: &Path) -> Option<ConversionEngine> {
    let ext = extension(path)?;
    match ext {
        "md" => Some(ConversionEngine::Copy),
        "txt" | "html" | "htm" | "mhtml" | "mht" => Some(ConversionEngine::Anytomd),
        _ if LOCAL_EXTENSIONS.contains(&ext) => Some(ConversionEngine::Anydoc),
        _ if MINERU_EXTENSIONS.contains(&ext) => Some(ConversionEngine::Mineru),
        _ => None,
    }
}

pub fn is_pdf(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("pdf"))
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("md"))
}

fn extension(path: &Path) -> Option<&str> {
    path.extension()?
        .to_str()
        .map(str::to_ascii_lowercase)
        .and_then(|value| {
            LOCAL_EXTENSIONS
                .iter()
                .chain(MINERU_EXTENSIONS.iter())
                .copied()
                .find(|candidate| *candidate == value)
        })
}

pub fn output_path(profile: &WatchProfile, source_path: &Path) -> Result<PathBuf> {
    output_path_with_stem_counts(profile, source_path, None)
}

pub fn output_path_with_stem_counts(
    profile: &WatchProfile,
    source_path: &Path,
    stem_counts: Option<&std::collections::HashMap<(PathBuf, String), usize>>,
) -> Result<PathBuf> {
    let input_root = Path::new(&profile.input_dir);
    let relative = source_path
        .strip_prefix(input_root)
        .with_context(|| format!("文件不在监控目录内：{}", source_path.display()))?;
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        bail!("源文件相对路径不安全：{}", relative.display());
    }
    let file_stem = relative
        .file_stem()
        .context("源文件缺少文件名")?
        .to_string_lossy();
    let has_collision = if is_markdown(source_path) {
        false
    } else if let Some(counts) = stem_counts {
        source_path.parent().is_some_and(|parent| {
            counts
                .get(&(parent.to_path_buf(), file_stem.to_ascii_lowercase()))
                .is_some_and(|count| *count > 1)
        })
    } else {
        has_stem_collision(source_path)?
    };
    let output_name = if is_markdown(source_path) {
        relative
            .file_name()
            .context("Markdown 文件缺少文件名")?
            .to_string_lossy()
            .to_string()
    } else if has_collision {
        let file_name = relative
            .file_name()
            .context("源文件缺少文件名")?
            .to_string_lossy();
        format!("{file_name}.md")
    } else {
        format!("{file_stem}.md")
    };
    let mut path = PathBuf::from(&profile.output_dir);
    if let Some(parent) = relative.parent() {
        path.push(parent);
    }
    path.push(output_name);
    Ok(path)
}

pub fn copy_markdown(profile: &WatchProfile, source_path: &Path, output: &Path) -> Result<PathBuf> {
    if !is_markdown(source_path) {
        bail!("直通同步只支持 Markdown 文件：{}", source_path.display());
    }
    ensure_output_is_safe(profile, output)?;
    if source_path == output {
        bail!("Markdown 输入和输出路径不能相同");
    }
    let output_parent = output.parent().context("输出文件缺少父目录")?;
    fs::create_dir_all(output_parent)?;
    crate::atomic_file::copy_atomic(source_path, output)
        .with_context(|| format!("无法同步 Markdown：{}", source_path.display()))?;
    Ok(output.to_path_buf())
}

fn has_stem_collision(source_path: &Path) -> Result<bool> {
    let parent = source_path.parent().context("源文件缺少父目录")?;
    let stem = source_path
        .file_stem()
        .context("源文件缺少文件名")?
        .to_string_lossy();
    let mut matches = 0;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || !is_supported(&path) {
            continue;
        }
        if path
            .file_stem()
            .is_some_and(|candidate| candidate.to_string_lossy().eq_ignore_ascii_case(&stem))
        {
            matches += 1;
            if matches > 1 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub fn write_artifact(
    profile: &WatchProfile,
    task: &TaskRecord,
    artifact: ConversionArtifact,
) -> Result<PathBuf> {
    let output = task
        .output_path
        .as_ref()
        .map(PathBuf::from)
        .context("任务缺少输出路径")?;
    ensure_output_is_safe(profile, &output)?;
    let output_parent = output.parent().context("输出文件缺少父目录")?;
    fs::create_dir_all(output_parent)?;

    let asset_dir = asset_path_for_output(&output).context("无法确定附件目录")?;
    let asset_dir_name = asset_dir
        .file_name()
        .context("附件目录缺少名称")?
        .to_string_lossy()
        .to_string();
    ensure_output_is_safe(profile, &asset_dir)?;

    let temporary_asset_dir =
        output_parent.join(format!(".{asset_dir_name}.tmp-{}", Uuid::new_v4().simple()));
    ensure_output_is_safe(profile, &temporary_asset_dir)?;
    struct TempDirCleanup(PathBuf);
    impl Drop for TempDirCleanup {
        fn drop(&mut self) {
            if self.0.exists() {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }
    let _temp_cleanup = TempDirCleanup(temporary_asset_dir.clone());
    let mut markdown = artifact.markdown;

    if !artifact.assets.is_empty() {
        fs::create_dir_all(&temporary_asset_dir)?;
        for asset in &artifact.assets {
            let safe_relative = sanitize_relative_path(&asset.relative_path)?;
            let destination = temporary_asset_dir.join(&safe_relative);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&destination, &asset.bytes)?;
            markdown = rewrite_asset_reference(
                markdown,
                &asset.relative_path,
                &safe_relative,
                &asset_dir_name,
            );
        }
    }

    let frontmatter = build_frontmatter(task)?;
    let summarized_warnings = summarize_warnings(&artifact.warnings);
    if !summarized_warnings.is_empty() {
        tracing::warn!(
            source = %task.relative_path,
            raw_warnings = artifact.warnings.len(),
            summarized_warnings = summarized_warnings.len(),
            warnings = ?summarized_warnings,
            "document conversion produced warnings"
        );
    }
    let body = markdown.trim_start();
    let complete = if summarized_warnings.is_empty() {
        format!("{frontmatter}\n{body}")
    } else {
        let body = body.trim_end_matches(['\r', '\n']);
        let footer = format_warning_footer(&summarized_warnings);
        format!("{frontmatter}\n{body}\n\n{footer}")
    };
    let asset_backup = if artifact.assets.is_empty() {
        None
    } else {
        Some(install_staged_assets(&temporary_asset_dir, &asset_dir)?)
    };
    if let Err(error) = crate::atomic_file::write_atomic(&output, complete.as_bytes()) {
        if let Some(backup) = asset_backup {
            rollback_staged_assets(&asset_dir, backup.as_deref())?;
        }
        return Err(error).context("无法原子写入转换结果");
    }

    if artifact.assets.is_empty() {
        if asset_dir.exists() {
            fs::remove_dir_all(&asset_dir)?;
        }
    } else if let Some(Some(backup)) = asset_backup
        && let Err(error) = fs::remove_dir_all(&backup)
    {
        tracing::warn!(error = %error, "failed to clean previous asset backup");
    }

    Ok(output)
}

pub fn write_multipart_artifact(
    profile: &WatchProfile,
    task: &TaskRecord,
    parts: &[StagedMinerUPart],
) -> Result<PathBuf> {
    if parts.is_empty() {
        bail!("MinerU 分片结果为空");
    }
    let output = task
        .output_path
        .as_ref()
        .map(PathBuf::from)
        .context("任务缺少输出路径")?;
    ensure_output_is_safe(profile, &output)?;
    let output_parent = output.parent().context("输出文件缺少父目录")?;
    fs::create_dir_all(output_parent)?;
    let asset_dir = asset_path_for_output(&output).context("无法确定附件目录")?;
    ensure_output_is_safe(profile, &asset_dir)?;
    let asset_dir_name = asset_dir
        .file_name()
        .context("附件目录缺少名称")?
        .to_string_lossy()
        .to_string();
    let temporary_asset_dir =
        output_parent.join(format!(".{asset_dir_name}.tmp-{}", Uuid::new_v4().simple()));
    let output_name = output
        .file_name()
        .context("输出文件缺少名称")?
        .to_string_lossy();
    let temporary_markdown = output_parent.join(format!(
        ".{output_name}.multipart-{}.tmp",
        Uuid::new_v4().simple()
    ));
    ensure_output_is_safe(profile, &temporary_asset_dir)?;
    ensure_output_is_safe(profile, &temporary_markdown)?;

    let frontmatter = build_frontmatter(task)?;
    let result = (|| -> Result<(bool, Option<PathBuf>)> {
        let mut markdown_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary_markdown)?;
        markdown_file.write_all(frontmatter.as_bytes())?;
        markdown_file.write_all(b"\n")?;
        let mut has_assets = false;
        let mut total_asset_bytes = 0_u64;
        for (offset, part) in parts.iter().enumerate() {
            let markdown_path = part.stage_dir.join("full.md");
            let mut asset_mappings = Vec::new();
            let assets_root = part.stage_dir.join("assets");
            if assets_root.exists() {
                for entry in walkdir::WalkDir::new(&assets_root).follow_links(false) {
                    let entry = entry?;
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let original = entry
                        .path()
                        .strip_prefix(&assets_root)
                        .context("MinerU 分片附件路径无效")?
                        .to_path_buf();
                    let safe = sanitize_relative_path(&original)?;
                    let prefixed = PathBuf::from(format!("part-{:04}", part.index)).join(safe);
                    let destination = temporary_asset_dir.join(&prefixed);
                    if let Some(parent) = destination.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    let size = entry.metadata()?.len();
                    total_asset_bytes = total_asset_bytes
                        .checked_add(size)
                        .context("MinerU 合并附件大小溢出")?;
                    if total_asset_bytes > 512 * 1024 * 1024 {
                        bail!("MinerU 分片附件合计超过 512 MiB 安全上限");
                    }
                    fs::copy(entry.path(), &destination)?;
                    asset_mappings.push((original, prefixed));
                    has_assets = true;
                }
            }
            if offset > 0 {
                markdown_file.write_all(b"\n\n")?;
            }
            writeln!(
                markdown_file,
                "<!-- cpah-docs: MinerU source pages {}-{} -->",
                part.page_start, part.page_end
            )?;
            write_staged_markdown_body(
                &mut markdown_file,
                &markdown_path,
                &asset_mappings,
                &asset_dir_name,
            )?;
            markdown_file.write_all(b"\n")?;
        }
        markdown_file.sync_all()?;
        drop(markdown_file);
        let asset_backup = if has_assets {
            Some(install_staged_assets(&temporary_asset_dir, &asset_dir)?)
        } else {
            None
        };
        Ok((has_assets, asset_backup.flatten()))
    })();

    let (has_assets, asset_backup) = match result {
        Ok(value) => value,
        Err(error) => {
            if temporary_markdown.exists() {
                fs::remove_file(&temporary_markdown).ok();
            }
            if temporary_asset_dir.exists() {
                fs::remove_dir_all(&temporary_asset_dir).ok();
            }
            return Err(error);
        }
    };
    if let Err(error) = crate::atomic_file::replace_file(&temporary_markdown, &output) {
        if has_assets {
            rollback_staged_assets(&asset_dir, asset_backup.as_deref())?;
        }
        if temporary_markdown.exists() {
            fs::remove_file(&temporary_markdown).ok();
        }
        return Err(error).context("无法原子写入 MinerU 分片合并结果");
    }
    if !has_assets && asset_dir.exists() {
        fs::remove_dir_all(&asset_dir)?;
    }
    if let Some(backup) = asset_backup
        && let Err(error) = fs::remove_dir_all(&backup)
    {
        tracing::warn!(error = %error, "failed to clean previous multipart asset backup");
    }
    Ok(output)
}

pub fn write_staged_mineru_artifact(
    profile: &WatchProfile,
    task: &TaskRecord,
    stage_dir: &Path,
) -> Result<PathBuf> {
    let output = task
        .output_path
        .as_ref()
        .map(PathBuf::from)
        .context("任务缺少输出路径")?;
    ensure_output_is_safe(profile, &output)?;
    let output_parent = output.parent().context("输出文件缺少父目录")?;
    fs::create_dir_all(output_parent)?;
    let asset_dir = asset_path_for_output(&output).context("无法确定附件目录")?;
    ensure_output_is_safe(profile, &asset_dir)?;
    let asset_dir_name = asset_dir
        .file_name()
        .context("附件目录缺少名称")?
        .to_string_lossy()
        .to_string();
    let temporary_asset_dir =
        output_parent.join(format!(".{asset_dir_name}.tmp-{}", Uuid::new_v4().simple()));
    let output_name = output
        .file_name()
        .context("输出文件缺少名称")?
        .to_string_lossy();
    let temporary_markdown = output_parent.join(format!(
        ".{output_name}.mineru-{}.tmp",
        Uuid::new_v4().simple()
    ));
    ensure_output_is_safe(profile, &temporary_asset_dir)?;
    ensure_output_is_safe(profile, &temporary_markdown)?;

    let result = (|| -> Result<(bool, Option<PathBuf>)> {
        let mut asset_mappings = Vec::new();
        let mut total_asset_bytes = 0_u64;
        let assets_root = stage_dir.join("assets");
        if assets_root.exists() {
            for entry in walkdir::WalkDir::new(&assets_root).follow_links(false) {
                let entry = entry?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let original = entry
                    .path()
                    .strip_prefix(&assets_root)
                    .context("MinerU 暂存附件路径无效")?
                    .to_path_buf();
                let safe = sanitize_relative_path(&original)?;
                let destination = temporary_asset_dir.join(&safe);
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                let copied = fs::copy(entry.path(), &destination)?;
                total_asset_bytes = total_asset_bytes
                    .checked_add(copied)
                    .context("MinerU 附件大小溢出")?;
                if total_asset_bytes > 512 * 1024 * 1024 {
                    bail!("MinerU 附件合计超过 512 MiB 安全上限");
                }
                asset_mappings.push((original, safe));
            }
        }

        let mut markdown_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary_markdown)?;
        markdown_file.write_all(build_frontmatter(task)?.as_bytes())?;
        markdown_file.write_all(b"\n")?;
        write_staged_markdown_body(
            &mut markdown_file,
            &stage_dir.join("full.md"),
            &asset_mappings,
            &asset_dir_name,
        )?;
        markdown_file.sync_all()?;
        drop(markdown_file);
        let has_assets = !asset_mappings.is_empty();
        let asset_backup = if has_assets {
            Some(install_staged_assets(&temporary_asset_dir, &asset_dir)?)
        } else {
            None
        };
        Ok((has_assets, asset_backup.flatten()))
    })();

    let (has_assets, asset_backup) = match result {
        Ok(value) => value,
        Err(error) => {
            if temporary_markdown.exists() {
                fs::remove_file(&temporary_markdown).ok();
            }
            if temporary_asset_dir.exists() {
                fs::remove_dir_all(&temporary_asset_dir).ok();
            }
            return Err(error);
        }
    };
    if let Err(error) = crate::atomic_file::replace_file(&temporary_markdown, &output) {
        if has_assets {
            rollback_staged_assets(&asset_dir, asset_backup.as_deref())?;
        }
        if temporary_markdown.exists() {
            fs::remove_file(&temporary_markdown).ok();
        }
        return Err(error).context("无法原子写入 MinerU 转换结果");
    }
    if !has_assets && asset_dir.exists() {
        fs::remove_dir_all(&asset_dir)?;
    }
    if let Some(backup) = asset_backup
        && let Err(error) = fs::remove_dir_all(&backup)
    {
        tracing::warn!(error = %error, "failed to clean previous MinerU asset backup");
    }
    Ok(output)
}

fn write_staged_markdown_body(
    output: &mut fs::File,
    markdown_path: &Path,
    asset_mappings: &[(PathBuf, PathBuf)],
    asset_dir_name: &str,
) -> Result<()> {
    let file = fs::File::open(markdown_path)
        .with_context(|| format!("无法读取 MinerU 分片 Markdown：{}", markdown_path.display()))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut first_line = true;
    let mut skipping_frontmatter = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if first_line {
            first_line = false;
            if line.starts_with('\u{feff}') {
                line.remove(0);
            }
            if line.trim_end_matches(['\r', '\n']) == "---" {
                skipping_frontmatter = true;
                continue;
            }
        } else if skipping_frontmatter {
            if line.trim_end_matches(['\r', '\n']) == "---" {
                skipping_frontmatter = false;
            }
            continue;
        }
        let mut rewritten = std::mem::take(&mut line);
        if !asset_mappings.is_empty()
            && (rewritten.contains("](")
                || rewritten.contains("src=")
                || rewritten.contains("href=")
                || rewritten.contains("SRC=")
                || rewritten.contains("HREF="))
        {
            for (original, safe) in asset_mappings {
                rewritten = rewrite_asset_reference(rewritten, original, safe, asset_dir_name);
            }
        }
        output.write_all(rewritten.as_bytes())?;
    }
    if skipping_frontmatter {
        bail!(
            "MinerU 分片 Markdown 的 frontmatter 未闭合：{}",
            markdown_path.display()
        );
    }
    Ok(())
}

fn install_staged_assets(staged: &Path, destination: &Path) -> Result<Option<PathBuf>> {
    let backup = destination.with_file_name(format!(
        ".{}.backup-{}",
        destination
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("assets"))
            .to_string_lossy(),
        Uuid::new_v4().simple()
    ));
    let previous = if destination.exists() {
        fs::rename(destination, &backup)
            .with_context(|| format!("无法暂存上一版附件目录：{}", destination.display()))?;
        Some(backup)
    } else {
        None
    };
    if let Err(error) = fs::rename(staged, destination) {
        if let Some(previous) = previous.as_deref() {
            let _ = fs::rename(previous, destination);
        }
        return Err(error)
            .with_context(|| format!("无法安装新附件目录：{}", destination.display()));
    }
    Ok(previous)
}

fn rollback_staged_assets(destination: &Path, backup: Option<&Path>) -> Result<()> {
    if destination.exists() {
        fs::remove_dir_all(destination).context("无法回滚新附件目录")?;
    }
    if let Some(backup) = backup {
        fs::rename(backup, destination).context("无法恢复上一版附件目录")?;
    }
    Ok(())
}

pub fn asset_path_for_output(output: &Path) -> Option<PathBuf> {
    let file_name = output.file_name()?.to_string_lossy();
    let source_name = file_name.strip_suffix(".md").unwrap_or(&file_name);
    Some(output.with_file_name(format!("{source_name}.assets")))
}

pub(crate) fn sha256_file(path: &Path) -> Result<String> {
    use std::fmt::Write as _;

    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut encoded, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(encoded)
}

pub fn remove_generated_output(
    profile: &WatchProfile,
    output: &Path,
    to_trash: bool,
) -> Result<()> {
    ensure_output_is_safe(profile, output)?;
    let assets = asset_path_for_output(output);
    if let Some(assets) = assets.as_deref() {
        ensure_output_is_safe(profile, assets)?;
    }
    if to_trash {
        let relative = output
            .strip_prefix(&profile.output_dir)
            .context("输出文件不在输出目录中")?;
        let trash_root = PathBuf::from(&profile.output_dir)
            .join(".trash")
            .join(format!(
                "{}-{}",
                Utc::now().format("%Y%m%d-%H%M%S%.3f"),
                Uuid::new_v4().simple()
            ));
        let trash_output = trash_root.join(relative);
        ensure_output_is_safe(profile, &trash_output)?;
        if let Some(parent) = trash_output.parent() {
            fs::create_dir_all(parent)?;
        }
        if output.exists() {
            fs::rename(output, &trash_output)?;
        }
        if let Some(assets) = assets.filter(|path| path.exists()) {
            let asset_name = assets.file_name().context("附件目录缺少名称")?;
            fs::rename(&assets, trash_output.with_file_name(asset_name))?;
        }
    } else {
        if output.exists() {
            fs::remove_file(output)?;
        }
        if let Some(assets) = assets.filter(|path| path.exists()) {
            fs::remove_dir_all(assets)?;
        }
    }
    Ok(())
}

const MAX_WARNING_GROUPS: usize = 5;
const MAX_WARNING_SAMPLE_LOCATIONS: usize = 3;
const MAX_WARNING_LINE_CHARS: usize = 120;
const MAX_WARNING_LOCATION_CHARS: usize = 24;
const MAX_WARNING_SUMMARY_BYTES: usize = 1024;
const WARNING_FOOTER_HEADER: &str = "---\n> **转换提醒**\n";
const WARNING_LINE_PREFIX: &str = "> - ";

fn build_frontmatter(task: &TaskRecord) -> Result<String> {
    let relative = serde_json::to_string(&task.relative_path)?;
    Ok(format!("---\nsource: {relative}\n---\n"))
}

struct WarningGroup {
    message: String,
    count: usize,
    sample_locations: Vec<String>,
}

pub(crate) fn summarize_warnings(warnings: &[ConversionWarning]) -> Vec<String> {
    let mut groups: Vec<WarningGroup> = Vec::new();
    let mut index_by_message: HashMap<String, usize> = HashMap::new();

    for warning in warnings {
        let message = sanitize_warning_text(&warning.message);
        if message.is_empty() {
            continue;
        }

        if let Some(&group_index) = index_by_message.get(&message) {
            let group = &mut groups[group_index];
            group.count += 1;
            if group.sample_locations.len() < MAX_WARNING_SAMPLE_LOCATIONS
                && let Some(location) = warning
                    .location
                    .as_deref()
                    .map(sanitize_warning_text)
                    .filter(|value| !value.is_empty())
                && !group.sample_locations.contains(&location)
            {
                group.sample_locations.push(location);
            }
        } else {
            let group_index = groups.len();
            index_by_message.insert(message.clone(), group_index);
            let sample_locations = warning
                .location
                .as_deref()
                .map(sanitize_warning_text)
                .filter(|value| !value.is_empty())
                .into_iter()
                .collect();
            groups.push(WarningGroup {
                message,
                count: 1,
                sample_locations,
            });
        }
    }

    if groups.is_empty() {
        return Vec::new();
    }

    let mut used_bytes = WARNING_FOOTER_HEADER.len();
    let mut lines = Vec::new();

    for (index, group) in groups.iter().take(MAX_WARNING_GROUPS).enumerate() {
        let candidate = format_warning_group(group);
        let candidate_bytes = WARNING_LINE_PREFIX.len() + candidate.len() + 1;
        let remaining_after = groups.len().saturating_sub(index + 1);
        let omitted_reserve = if remaining_after > 0 {
            WARNING_LINE_PREFIX.len() + omitted_warning_line(remaining_after).len() + 1
        } else {
            0
        };

        if used_bytes + candidate_bytes + omitted_reserve <= MAX_WARNING_SUMMARY_BYTES {
            used_bytes += candidate_bytes;
            lines.push(candidate);
        } else {
            if lines.is_empty() {
                let max_line_bytes = MAX_WARNING_SUMMARY_BYTES
                    .saturating_sub(used_bytes + WARNING_LINE_PREFIX.len() + 1 + omitted_reserve);
                let clipped = truncate_utf8_bytes(&candidate, max_line_bytes);
                if !clipped.is_empty() {
                    lines.push(clipped);
                }
            }
            break;
        }
    }

    let omitted = groups.len().saturating_sub(lines.len());
    if omitted > 0 {
        lines.push(omitted_warning_line(omitted));
    }

    lines
}

fn format_warning_footer(lines: &[String]) -> String {
    let mut output = String::from(WARNING_FOOTER_HEADER);
    for line in lines {
        output.push_str(WARNING_LINE_PREFIX);
        output.push_str(line);
        output.push('\n');
    }
    output
}

fn omitted_warning_line(omitted: usize) -> String {
    format!("另有 {omitted} 类转换提醒已省略")
}

fn format_warning_group(group: &WarningGroup) -> String {
    let locations = group
        .sample_locations
        .iter()
        .map(|loc| truncate_chars(loc, MAX_WARNING_LOCATION_CHARS))
        .collect::<Vec<_>>();
    let message_chars = group.message.chars().count();

    let candidates = warning_suffix_candidates(group.count, &locations);
    for suffix in &candidates {
        if message_chars + suffix.chars().count() <= MAX_WARNING_LINE_CHARS {
            return format!("{}{suffix}", group.message);
        }
    }

    // Message itself is too long to fit alongside any candidate suffix; keep
    // the shortest closed suffix (e.g. `（共 N 处）`) and truncate the message.
    let minimal_suffix = candidates.last().cloned().unwrap_or_default();
    let bounded_suffix = truncate_closed_suffix(&minimal_suffix, MAX_WARNING_LINE_CHARS / 2);
    let max_message_chars = MAX_WARNING_LINE_CHARS.saturating_sub(bounded_suffix.chars().count());
    let bounded_message = truncate_chars(&group.message, max_message_chars);
    format!("{bounded_message}{bounded_suffix}")
}

fn warning_suffix_candidates(count: usize, locations: &[String]) -> Vec<String> {
    if count <= 1 {
        if let Some(location) = locations.first() {
            vec![format!("（位置：{location}）"), String::new()]
        } else {
            vec![String::new()]
        }
    } else {
        let mut candidates = Vec::with_capacity(locations.len() + 1);
        for take in (1..=locations.len()).rev() {
            let sample = locations[..take].join("、");
            if count > take {
                candidates.push(format!("（共 {count} 处，示例：{sample} 等）"));
            } else {
                candidates.push(format!("（共 {count} 处，示例：{sample}）"));
            }
        }
        candidates.push(format!("（共 {count} 处）"));
        candidates
    }
}

fn truncate_closed_suffix(suffix: &str, max_chars: usize) -> String {
    if suffix.chars().count() <= max_chars {
        return suffix.to_string();
    }
    if suffix.starts_with('（') && suffix.ends_with('）') {
        if max_chars < 3 {
            return String::new();
        }
        let mut out = suffix.chars().take(max_chars - 2).collect::<String>();
        out.push('…');
        out.push('）');
        return out;
    }
    truncate_chars(suffix, max_chars)
}

fn sanitize_warning_text(value: &str) -> String {
    let cleaned = value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut truncated = value.chars().take(max_chars - 1).collect::<String>();
    truncated.push('…');
    truncated
}

fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    const ELLIPSIS: &str = "…";
    if max_bytes < ELLIPSIS.len() {
        return String::new();
    }
    let mut end = max_bytes - ELLIPSIS.len();
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = value[..end].to_string();
    truncated.push_str(ELLIPSIS);
    truncated
}

fn sanitize_relative_path(path: &Path) -> Result<PathBuf> {
    let mut safe = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => safe.push(value),
            Component::CurDir => {}
            _ => bail!("附件路径不安全：{}", path.display()),
        }
    }
    if safe.as_os_str().is_empty() {
        safe.push(OsString::from(format!("asset-{}", Uuid::new_v4().simple())));
    }
    Ok(safe)
}

fn rewrite_asset_reference(
    markdown: String,
    original: &Path,
    safe: &Path,
    asset_dir_name: &str,
) -> String {
    let safe = safe.to_string_lossy().replace('\\', "/");
    let replacement_path = format!("{asset_dir_name}/{safe}");
    let encoded_replacement_path = percent_encode_path(&replacement_path);
    let mut rewritten = markdown;
    for original in asset_reference_variants(original) {
        for candidate in [original.clone(), format!("./{original}")] {
            rewritten = rewritten
                .replace(
                    &format!("]({candidate})"),
                    &format!("](<{replacement_path}>)"),
                )
                .replace(
                    &format!("](<{candidate}>)"),
                    &format!("](<{replacement_path}>)"),
                )
                .replace(
                    &format!("src=\"{candidate}\""),
                    &format!("src=\"{encoded_replacement_path}\""),
                )
                .replace(
                    &format!("src='{candidate}'"),
                    &format!("src='{encoded_replacement_path}'"),
                )
                .replace(
                    &format!("href=\"{candidate}\""),
                    &format!("href=\"{encoded_replacement_path}\""),
                )
                .replace(
                    &format!("href='{candidate}'"),
                    &format!("href='{encoded_replacement_path}'"),
                );
        }
    }
    rewritten
}

pub(crate) fn asset_reference_variants(path: &Path) -> Vec<String> {
    let normalized = path.to_string_lossy().replace('\\', "/");
    let encoded = percent_encode_path(&normalized);
    if encoded == normalized {
        vec![normalized]
    } else {
        vec![normalized, encoded]
    }
}

fn percent_encode_path(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn ensure_output_is_safe(profile: &WatchProfile, path: &Path) -> Result<()> {
    let configured_root = Path::new(&profile.output_dir);
    let relative = path
        .strip_prefix(configured_root)
        .with_context(|| format!("拒绝操作输出目录之外的路径：{}", path.display()))?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        bail!("拒绝操作输出目录之外的路径：{}", path.display());
    }

    let canonical_root = dunce::canonicalize(configured_root)
        .with_context(|| format!("无法确认输出目录：{}", configured_root.display()))?;
    let mut existing_ancestor = path;
    loop {
        match fs::symlink_metadata(existing_ancestor) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    bail!(
                        "拒绝通过符号链接操作输出路径：{}",
                        existing_ancestor.display()
                    );
                }
                let resolved = dunce::canonicalize(existing_ancestor).with_context(|| {
                    format!("无法确认输出路径：{}", existing_ancestor.display())
                })?;
                if !resolved.starts_with(&canonical_root) {
                    bail!("拒绝操作输出目录之外的路径：{}", path.display());
                }
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                existing_ancestor = existing_ancestor
                    .parent()
                    .context("输出路径缺少可验证的父目录")?;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法检查输出路径：{}", existing_ancestor.display()));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{JobStatus, TaskKind};
    use std::io::Cursor;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn profile() -> WatchProfile {
        WatchProfile {
            id: "one".to_string(),
            name: "test".to_string(),
            input_dir: if cfg!(windows) { "C:\\input" } else { "/input" }.to_string(),
            output_dir: if cfg!(windows) {
                "C:\\output"
            } else {
                "/output"
            }
            .to_string(),
            enabled: true,
            delete_policy: Default::default(),
            tagging: Default::default(),
        }
    }

    fn multipart_task(output: &Path) -> TaskRecord {
        TaskRecord {
            id: "parent".to_string(),
            kind: TaskKind::Document,
            parent_task_id: None,
            part_index: None,
            part_count: Some(2),
            page_start: None,
            page_end: None,
            part_mode: None,
            part_completed_count: Some(2),
            part_failed_count: Some(0),
            profile_id: "one".to_string(),
            source_path: "input/report.pdf".to_string(),
            relative_path: "report.pdf".to_string(),
            source_hash: Some("sha256".to_string()),
            source_size: Some(123),
            source_modified_ms: Some(456),
            engine: ConversionEngine::Mineru,
            status: JobStatus::Converting,
            output_path: Some(output.to_string_lossy().to_string()),
            output_hash: None,
            error: None,
            error_code: None,
            error_title: None,
            error_suggestion: None,
            mineru_batch_id: None,
            mineru_data_id: None,
            mineru_state: Some("done".to_string()),
            mineru_extracted_pages: Some(201),
            mineru_total_pages: Some(201),
            mineru_started_at: None,
            updated_at: Utc::now().to_rfc3339(),
            tag_job_id: None,
            tag_status: None,
        }
    }

    #[test]
    fn routes_core_formats() {
        for extension in ["HTML", "HTM", "MHTML", "MHT", "TXT"] {
            assert!(is_supported(Path::new(&format!("a.{extension}"))));
            assert_eq!(
                default_engine(Path::new(&format!("a.{extension}"))),
                Some(ConversionEngine::Anytomd)
            );
        }
        for extension in ["doc", "ppt", "csv", "xlsb", "odt", "epub", "rtf"] {
            assert_eq!(
                default_engine(Path::new(&format!("a.{extension}"))),
                Some(ConversionEngine::Anydoc)
            );
        }
        assert_eq!(
            default_engine(Path::new("a.PNG")),
            Some(ConversionEngine::Mineru)
        );
        assert_eq!(
            default_engine(Path::new("a.docx")),
            Some(ConversionEngine::Anydoc)
        );
        assert_eq!(
            default_engine(Path::new("a.pdf")),
            Some(ConversionEngine::Anydoc)
        );
        assert_eq!(
            default_engine(Path::new("a.MD")),
            Some(ConversionEngine::Copy)
        );
        assert_eq!(default_engine(Path::new("a.exe")), None);
    }

    #[test]
    fn mhtml_conversion_writes_images_and_preserves_same_stem_markdown() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let source = input.join("page.mhtml");
        fs::write(input.join("page.md"), b"Existing Markdown").unwrap();
        fs::write(
            &source,
            concat!(
                "Content-Type: multipart/related; boundary=archive\r\n\r\n",
                "--archive\r\nContent-Type: text/html; charset=utf-8\r\n\r\n",
                "<h1>Saved page</h1><img src='cid:photo' alt='Photo'>\r\n",
                "--archive\r\nContent-Type: image/png\r\nContent-ID: <photo>\r\n",
                "Content-Transfer-Encoding: base64\r\n\r\ncGljdHVyZQ==\r\n--archive--\r\n"
            ),
        )
        .unwrap();
        let enabled = crate::models::default_enabled_extensions();
        assert!(is_enabled(&source, &enabled));
        assert!(is_enabled(&input.join("page.mht"), &enabled));
        let output = output_path(&profile, &source).unwrap();
        assert!(output.ends_with("page.mhtml.md"));
        let mut task = multipart_task(&output);
        task.source_path = source.to_string_lossy().to_string();
        task.relative_path = "page.mhtml".to_string();
        task.engine = default_engine(&source).unwrap();
        task.part_count = None;
        let LocalConversion::Converted(artifact) = convert_locally(&source).unwrap() else {
            panic!("web archives must not require OCR");
        };
        write_artifact(&profile, &task, artifact).unwrap();
        let markdown = fs::read_to_string(&output).unwrap();
        assert!(markdown.contains("# Saved page"));
        assert!(
            markdown.contains("![Photo](<page.mhtml.assets/mhtml-0000.png>)"),
            "{markdown}"
        );
        assert_eq!(
            fs::read(output_root.join("page.mhtml.assets/mhtml-0000.png")).unwrap(),
            b"picture"
        );
        assert_eq!(
            fs::read(input.join("page.md")).unwrap(),
            b"Existing Markdown"
        );
    }

    #[test]
    fn format_switches_are_case_insensitive() {
        let enabled = vec!["docx".to_string(), "PDF".to_string()];
        assert!(is_enabled(Path::new("report.DOCX"), &enabled));
        assert!(is_enabled(Path::new("report.pdf"), &enabled));
        assert!(!is_enabled(Path::new("report.xlsx"), &enabled));
        assert!(!is_enabled(Path::new("report.exe"), &enabled));
    }

    #[test]
    fn converts_pptx_with_package_absolute_slide_targets() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("absolute-target.pptx");
        let cursor = Cursor::new(Vec::new());
        let mut archive = ZipWriter::new(cursor);
        let options = SimpleFileOptions::default();
        archive.start_file("ppt/presentation.xml", options).unwrap();
        archive
            .write_all(
                br#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#,
            )
            .unwrap();
        archive
            .start_file("ppt/_rels/presentation.xml.rels", options)
            .unwrap();
        archive
            .write_all(
                br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="/ppt/slides/slide1.xml"/></Relationships>"#,
            )
            .unwrap();
        archive
            .start_file("ppt/slides/slide1.xml", options)
            .unwrap();
        archive
            .write_all(
                br#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Absolute slide target</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#,
            )
            .unwrap();
        fs::write(&source, archive.finish().unwrap().into_inner()).unwrap();

        let LocalConversion::Converted(artifact) = convert_locally(&source).unwrap() else {
            panic!("unexpected OCR request")
        };

        assert!(artifact.markdown.contains("Absolute slide target"));
    }

    #[test]
    fn converts_legacy_xls_without_treating_it_as_an_ooxml_zip() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy.xls");

        let LocalConversion::Converted(artifact) = convert_locally(&source).unwrap() else {
            panic!("unexpected OCR request")
        };

        assert!(artifact.markdown.contains("XLS 回归重试"));
        assert!(artifact.assets.is_empty());
    }

    #[test]
    #[ignore = "requires CPAHDOCS_PPTX_E2E to point to a local PPTX"]
    fn converts_external_pptx_regression_file() {
        let source = std::env::var("CPAHDOCS_PPTX_E2E")
            .expect("CPAHDOCS_PPTX_E2E must point to a PPTX file");
        let LocalConversion::Converted(artifact) = convert_locally(Path::new(&source)).unwrap()
        else {
            panic!("unexpected OCR request")
        };
        eprintln!(
            "converted markdown_bytes={} assets={} warnings={}",
            artifact.markdown.len(),
            artifact.assets.len(),
            artifact.warnings.len()
        );
        assert!(!artifact.markdown.trim().is_empty());
    }

    #[test]
    fn markdown_is_copied_byte_for_byte() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let source = input.join("notes.md");
        let output = output_root.join("notes.md");
        let content = b"# Existing markdown\r\n\r\n- keep spacing\r\n";
        fs::write(&source, content).unwrap();

        copy_markdown(&profile, &source, &output).unwrap();

        assert_eq!(fs::read(output).unwrap(), content);
    }

    #[test]
    fn rejects_parent_components_in_output_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let output_root = temporary.path().join("output");
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let escaped = output_root.join("nested").join("..").join("escaped.md");

        assert!(ensure_output_is_safe(&profile, &escaped).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_output_directory_escape() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let output_root = temporary.path().join("output");
        let outside = temporary.path().join("outside");
        fs::create_dir_all(&output_root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, output_root.join("redirect")).unwrap();
        let profile = WatchProfile {
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };

        assert!(
            ensure_output_is_safe(&profile, &output_root.join("redirect").join("escaped.md"))
                .is_err()
        );
    }

    #[test]
    fn output_uses_original_stem() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        fs::create_dir_all(input.join("reports")).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let source = input.join("reports").join("same.pdf");
        fs::write(&source, b"pdf").unwrap();
        let output = output_path(&profile, &source).unwrap();
        assert!(output.ends_with(Path::new("reports").join("same.md")));
    }

    #[test]
    fn output_keeps_extensions_when_stems_collide() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let pdf = input.join("same.pdf");
        let docx = input.join("same.docx");
        fs::write(&pdf, b"pdf").unwrap();
        fs::write(&docx, b"docx").unwrap();

        assert!(
            output_path(&profile, &pdf)
                .unwrap()
                .ends_with("same.pdf.md")
        );
        assert!(
            output_path(&profile, &docx)
                .unwrap()
                .ends_with("same.docx.md")
        );
    }

    #[test]
    fn markdown_keeps_its_name_when_stems_collide() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let markdown = input.join("same.md");
        let docx = input.join("same.docx");
        fs::write(&markdown, b"# same").unwrap();
        fs::write(&docx, b"docx").unwrap();

        assert!(
            output_path(&profile, &markdown)
                .unwrap()
                .ends_with("same.md")
        );
        assert!(
            output_path(&profile, &docx)
                .unwrap()
                .ends_with("same.docx.md")
        );
    }

    #[test]
    fn rewrites_markdown_and_html_asset_references() {
        let markdown = concat!(
            "![](images/chart%20one.png)\n",
            "<img src=\"images/chart one.png\">\n",
            "[download](<./images/chart one.png>)\n"
        );
        let rewritten = rewrite_asset_reference(
            markdown.to_string(),
            Path::new("images/chart one.png"),
            Path::new("images/chart one.png"),
            "测试 PDF - 副本 (2).assets",
        );

        assert!(rewritten.contains("![](<测试 PDF - 副本 (2).assets/images/chart one.png>)"));
        assert!(
            rewritten.contains("[download](<测试 PDF - 副本 (2).assets/images/chart one.png>)")
        );
        assert!(rewritten.contains(concat!(
            "<img src=\"%E6%B5%8B%E8%AF%95%20PDF%20-%20",
            "%E5%89%AF%E6%9C%AC%20%282%29.assets/images/chart%20one.png\">"
        )));
        assert!(!rewritten.contains("](images/chart%20one.png)"));
        assert!(!rewritten.contains("src=\"images/chart one.png\""));
    }

    #[test]
    fn multipart_merge_orders_pages_strips_part_frontmatter_and_namespaces_assets() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        let stages = temporary.path().join("stages");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let output = output_root.join("report.md");
        fs::write(&output, "old markdown").unwrap();
        let old_assets = output_root.join("report.assets");
        fs::create_dir_all(&old_assets).unwrap();
        fs::write(old_assets.join("old.png"), b"old").unwrap();

        let first = stages.join("first");
        let second = stages.join("second");
        for stage in [&first, &second] {
            fs::create_dir_all(stage.join("assets/images")).unwrap();
        }
        fs::write(
            first.join("full.md"),
            "---\nsource: mineru-one\n---\n# First\n![](images/same.png)\n",
        )
        .unwrap();
        fs::write(first.join("assets/images/same.png"), b"first").unwrap();
        fs::write(
            second.join("full.md"),
            "---\nsource: mineru-two\n---\n# Second\n<img src=\"images/same.png\">\n",
        )
        .unwrap();
        fs::write(second.join("assets/images/same.png"), b"second").unwrap();

        let parts = vec![
            StagedMinerUPart {
                index: 1,
                page_start: 1,
                page_end: 200,
                stage_dir: first,
            },
            StagedMinerUPart {
                index: 2,
                page_start: 201,
                page_end: 201,
                stage_dir: second,
            },
        ];
        write_multipart_artifact(&profile, &multipart_task(&output), &parts).unwrap();

        let markdown = fs::read_to_string(&output).unwrap();
        let frontmatter = crate::knowledge_index::frontmatter_yaml(&markdown).unwrap();
        assert_eq!(frontmatter, "source: \"report.pdf\"\n");
        assert!(!frontmatter.contains("source_sha256:"));
        assert!(!frontmatter.contains("converter:"));
        assert!(!frontmatter.contains("converted_at:"));
        assert!(!frontmatter.contains("warnings:"));
        assert_eq!(markdown.lines().filter(|line| *line == "---").count(), 2);
        assert!(!markdown.contains("source: mineru-one"));
        assert!(!markdown.contains("source: mineru-two"));
        let first_position = markdown.find("# First").unwrap();
        let second_position = markdown.find("# Second").unwrap();
        assert!(first_position < second_position);
        assert!(markdown.contains("<!-- cpah-docs: MinerU source pages 1-200 -->"));
        assert!(markdown.contains("<!-- cpah-docs: MinerU source pages 201-201 -->"));
        assert!(markdown.contains("report.assets/part-0001/images/same.png"));
        assert!(markdown.contains("report.assets/part-0002/images/same.png"));
        assert_eq!(
            fs::read(output_root.join("report.assets/part-0001/images/same.png")).unwrap(),
            b"first"
        );
        assert_eq!(
            fs::read(output_root.join("report.assets/part-0002/images/same.png")).unwrap(),
            b"second"
        );
        assert!(!old_assets.join("old.png").exists());
    }

    #[test]
    fn staged_mineru_write_streams_assets_without_part_namespace() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        let stage = temporary.path().join("stage");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(stage.join("assets/images")).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        fs::write(
            stage.join("full.md"),
            "---\nsource: mineru\n---\n# Direct\n![](images/chart.png)\n",
        )
        .unwrap();
        fs::write(stage.join("assets/images/chart.png"), b"chart").unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let output = output_root.join("direct.md");

        write_staged_mineru_artifact(&profile, &multipart_task(&output), &stage).unwrap();

        let markdown = fs::read_to_string(&output).unwrap();
        let frontmatter = crate::knowledge_index::frontmatter_yaml(&markdown).unwrap();
        assert_eq!(frontmatter, "source: \"report.pdf\"\n");
        assert!(!frontmatter.contains("source_sha256:"));
        assert!(!frontmatter.contains("converter:"));
        assert!(!frontmatter.contains("converted_at:"));
        assert!(!frontmatter.contains("warnings:"));
        assert_eq!(markdown.lines().filter(|line| *line == "---").count(), 2);
        assert!(markdown.contains("direct.assets/images/chart.png"));
        assert!(!markdown.contains("part-0001"));
        assert_eq!(
            fs::read(output_root.join("direct.assets/images/chart.png")).unwrap(),
            b"chart"
        );
    }

    #[test]
    fn frontmatter_only_writes_source_without_legacy_fields_or_empty_warning_footer() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let output = output_root.join("report.md");
        let mut task = multipart_task(&output);
        task.relative_path = "nested/report.xlsx".to_string();
        task.engine = ConversionEngine::Anydoc;

        write_artifact(
            &profile,
            &task,
            ConversionArtifact {
                markdown: "# Heading\n\nBody text\n".to_string(),
                assets: Vec::new(),
                warnings: Vec::new(),
            },
        )
        .unwrap();

        let markdown = fs::read_to_string(&output).unwrap();
        assert_eq!(
            markdown,
            "---\nsource: \"nested/report.xlsx\"\n---\n\n# Heading\n\nBody text\n"
        );
        assert!(!markdown.contains("source_sha256:"));
        assert!(!markdown.contains("converter:"));
        assert!(!markdown.contains("converted_at:"));
        assert!(!markdown.contains("warnings:"));
        assert!(!markdown.contains("转换提醒"));
    }

    #[test]
    fn warnings_are_deduplicated_bounded_and_appended_to_markdown_footer() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output_root = temporary.path().join("output");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&output_root).unwrap();
        let profile = WatchProfile {
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output_root.to_string_lossy().to_string(),
            ..profile()
        };
        let output = output_root.join("broken.md");
        let mut task = multipart_task(&output);
        task.relative_path = "finance/broken.xlsx".to_string();
        task.engine = ConversionEngine::Anytomd;

        let mut warnings = Vec::new();
        for row in 1..=500 {
            warnings.push(ConversionWarning::with_location(
                "cell contains error: #REF!",
                Some(format!("Sheet1!A{row}")),
            ));
        }
        for row in 1..=12 {
            warnings.push(ConversionWarning::with_location(
                "cell contains error: #DIV/0!",
                Some(format!("Sheet2!B{row}")),
            ));
        }
        warnings.push(ConversionWarning::new("line1\n# injected heading\r\nline2"));
        warnings.push(ConversionWarning::new("超长告警内容".repeat(40)));
        warnings.push(ConversionWarning::with_location(
            "decoded from windows-1252 encoding (fallback)",
            Some("body".to_string()),
        ));
        warnings.push(ConversionWarning::new("warning group six"));
        warnings.push(ConversionWarning::new("warning group seven"));

        let summarized = summarize_warnings(&warnings);
        let footer = format_warning_footer(&summarized);
        assert!(
            footer.len() <= MAX_WARNING_SUMMARY_BYTES,
            "footer_bytes={}",
            footer.len()
        );
        assert!(summarized.len() <= MAX_WARNING_GROUPS + 1);
        for line in &summarized {
            assert!(
                line.chars().count() <= MAX_WARNING_LINE_CHARS,
                "line exceeded char limit ({}): {line}",
                line.chars().count()
            );
            assert!(!line.contains('\n') && !line.contains('\r'));
        }
        assert!(summarized[0].contains("cell contains error: #REF!"));
        assert!(summarized[0].contains("共 500 处"));
        assert!(summarized[0].contains("Sheet1!A1、Sheet1!A2、Sheet1!A3"));
        assert!(!summarized[0].contains("Sheet1!A4"));
        assert!(
            summarized.last().is_some_and(
                |line| line.starts_with("另有 ") && line.ends_with(" 类转换提醒已省略")
            ),
            "{summarized:?}"
        );

        write_artifact(
            &profile,
            &task,
            ConversionArtifact {
                markdown: "## Sheet1\n\n| A |\n| --- |\n| #REF! |\n".to_string(),
                assets: Vec::new(),
                warnings,
            },
        )
        .unwrap();

        let markdown = fs::read_to_string(&output).unwrap();
        let frontmatter = crate::knowledge_index::frontmatter_yaml(&markdown).unwrap();
        assert_eq!(frontmatter, "source: \"finance/broken.xlsx\"\n");
        assert!(!frontmatter.contains("warnings"));
        assert!(markdown.contains("\n\n---\n> **转换提醒**\n> - "));
        assert!(markdown.contains("共 500 处"));
        assert!(!markdown.contains("\n# injected heading"));
    }

    #[test]
    fn warning_budget_truncates_cjk_groups_within_1kib_and_utf8_helper_is_safe() {
        let warnings = ['甲', '乙', '丙', '丁', '戊']
            .into_iter()
            .map(|ch| ConversionWarning::new(ch.to_string().repeat(120)))
            .collect::<Vec<_>>();

        let summarized = summarize_warnings(&warnings);
        let footer = format_warning_footer(&summarized);
        assert!(
            footer.len() <= MAX_WARNING_SUMMARY_BYTES,
            "footer exceeded 1 KiB: {} bytes",
            footer.len()
        );
        // Each 120-char CJK line is ~365 bytes, so 5 lines (~1825 B) must drop some groups.
        assert!(summarized.len() < 5, "{summarized:?}");
        let kept_groups = summarized.len() - 1;
        let expected_omitted = 5 - kept_groups;
        assert_eq!(
            summarized.last().map(String::as_str),
            Some(format!("另有 {expected_omitted} 类转换提醒已省略").as_str())
        );

        let clipped = truncate_utf8_bytes("中文多字节截断测试", 10);
        assert!(clipped.len() <= 10);
        assert!(clipped.ends_with('…'));
        assert!(truncate_utf8_bytes("中文", 2).is_empty());
    }

    #[test]
    fn warning_step_down_never_leaves_unclosed_parentheses() {
        let long_message = "a".repeat(95);
        let warnings = vec![
            ConversionWarning::with_location(long_message.clone(), Some("SheetOne!A1".into())),
            ConversionWarning::with_location(long_message.clone(), Some("SheetOne!A2".into())),
            ConversionWarning::with_location(long_message.clone(), Some("SheetOne!A3".into())),
            ConversionWarning::with_location(long_message, Some("SheetOne!A4".into())),
        ];
        let summarized = summarize_warnings(&warnings);
        assert_eq!(summarized.len(), 1);
        let line = &summarized[0];
        assert!(line.chars().count() <= MAX_WARNING_LINE_CHARS);
        assert_eq!(line.matches('（').count(), line.matches('）').count());
        assert!(line.ends_with('）'), "{line}");
        assert!(line.contains("共 4 处"), "{line}");
        // Should step down from 3 locations to 1 location rather than slicing mid-parenthesis.
        assert!(line.contains("SheetOne!A1"), "{line}");
        assert!(!line.contains("SheetOne!A3"), "{line}");

        // Even when message alone exceeds 120 chars, suffix stays closed `（共 N 处）`.
        let very_long = "超".repeat(140);
        let very_long_warnings = vec![
            ConversionWarning::with_location(very_long.clone(), Some("Sheet1!A1".into())),
            ConversionWarning::with_location(very_long, Some("Sheet1!A2".into())),
        ];
        let summarized_long = summarize_warnings(&very_long_warnings);
        assert_eq!(summarized_long.len(), 1);
        let long_line = &summarized_long[0];
        assert!(long_line.chars().count() <= MAX_WARNING_LINE_CHARS);
        assert_eq!(
            long_line.matches('（').count(),
            long_line.matches('）').count()
        );
        assert!(long_line.ends_with("（共 2 处）"), "{long_line}");
    }

    #[test]
    fn build_frontmatter_round_trips_special_characters_through_yaml_parsers() {
        use std::str::FromStr;

        let special_paths = [
            r#"folder\sub "quoted": #1\报告.xlsx"#,
            "line1\nline2: [bracket] & *anchor",
            "中文 目录/2026: 'single' & \"double\" #tag.pdf",
        ];
        let mut task = multipart_task(Path::new("out.md"));
        for relative in special_paths {
            task.relative_path = relative.to_string();
            let frontmatter = build_frontmatter(&task).unwrap();
            let yaml = crate::knowledge_index::frontmatter_yaml(&frontmatter).unwrap();

            let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(yaml).unwrap();
            assert_eq!(
                parsed.get("source").and_then(serde_yaml_ng::Value::as_str),
                Some(relative)
            );
            assert_eq!(parsed.as_mapping().unwrap().len(), 1);

            let editable = yaml_edit::Document::from_str(yaml).unwrap();
            assert!(editable.as_mapping().is_some());
        }
    }
}
