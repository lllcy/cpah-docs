use super::*;
use crate::converter::{
    asset_path_for_output, asset_reference_variants, is_markdown, output_path, sha256_file,
};
use crate::file_browser::checked_file;
use crate::knowledge_index::frontmatter_yaml;
use anyhow::ensure;
use std::path::Component;
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

pub(crate) fn output_directory_changes<'a>(
    previous: &'a AppSettings,
    next: &'a AppSettings,
) -> impl Iterator<Item = (&'a WatchProfile, &'a WatchProfile)> {
    next.profiles.iter().filter_map(|new| {
        let old = previous.profiles.iter().find(|old| old.id == new.id)?;
        (old.input_dir == new.input_dir && old.output_dir != new.output_dir).then_some((old, new))
    })
}

struct VerifiedSource {
    hash: String,
    size: i64,
    modified_ms: i64,
    output_hash: String,
}

struct VerifiedCopy {
    hash: String,
    matches_original: bool,
}

#[derive(Default)]
pub(crate) struct OutputMigration {
    completed: Vec<(String, PathBuf, VerifiedSource)>,
    reconvert: Vec<(String, Option<PathBuf>)>,
    tags: Vec<(String, PathBuf, PathBuf)>,
    discard_tags: Vec<String>,
}

impl Storage {
    /// The caller stops workers for the profiles whose output roots change.
    pub(crate) fn save_settings_with_output_migration(
        &self,
        previous: &AppSettings,
        next: &AppSettings,
        migration: OutputMigration,
    ) -> Result<()> {
        let mut connection = self.open()?;
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (id, output, source) in &migration.completed {
            transaction.execute(
                "UPDATE tasks SET output_path=?2, output_hash=COALESCE(output_hash, ?6),
                 source_hash=?3, source_size=?4, source_modified_ms=?5 WHERE id=?1",
                params![
                    id,
                    output.to_string_lossy(),
                    source.hash,
                    source.size,
                    source.modified_ms,
                    source.output_hash,
                ],
            )?;
        }
        let now = Utc::now().to_rfc3339();
        for (id, output) in &migration.reconvert {
            transaction.execute("DELETE FROM mineru_parts WHERE parent_task_id=?1", [id])?;
            transaction.execute(
                "UPDATE tasks SET output_path=?2, output_hash=NULL, status='queued', error=NULL,
                 mineru_batch_id=NULL, mineru_data_id=NULL, mineru_state=NULL,
                 mineru_extracted_pages=NULL, mineru_total_pages=NULL, mineru_started_at=NULL,
                 updated_at=?3 WHERE id=?1",
                params![id, output.as_deref().map(Path::to_string_lossy), now],
            )?;
        }
        for id in &migration.discard_tags {
            transaction.execute("DELETE FROM tag_jobs WHERE id=?1", [id])?;
        }
        // Free the old unique paths before writing the new ones, including when
        // two profiles exchange output directories in the same save.
        for (id, _, _) in &migration.tags {
            transaction.execute(
                "UPDATE tag_jobs SET markdown_path=?2 WHERE id=?1",
                params![id, format!("output-migration:{id}")],
            )?;
        }
        for (id, output, relative) in &migration.tags {
            transaction.execute(
                "DELETE FROM tag_jobs WHERE markdown_path=?1",
                [output.to_string_lossy()],
            )?;
            transaction.execute(
                "UPDATE tag_jobs SET markdown_path=?2, relative_path=?3,
                 status=CASE WHEN status IN ('reading','writing') THEN 'queued' ELSE status END
                 WHERE id=?1",
                params![id, output.to_string_lossy(), relative.to_string_lossy()],
            )?;
        }
        self.save_settings(next)?;
        if let Err(error) = transaction.commit() {
            crate::atomic_file::write_atomic(
                &self.settings_path,
                &serde_json::to_vec_pretty(previous)?,
            )
            .with_context(|| format!("输出目录迁移失败（{error}），且无法恢复原设置"))?;
            return Err(error).context("无法保存输出目录迁移记录");
        }
        tracing::info!(
            reused = migration.completed.len(),
            requeued = migration.reconvert.len(),
            classification_records = migration.tags.len(),
            "output directory migration saved"
        );
        Ok(())
    }

    pub(crate) fn plan_output_migration(
        &self,
        previous: &AppSettings,
        next: &AppSettings,
    ) -> Result<OutputMigration> {
        let mut migration = OutputMigration::default();
        for (old, new) in output_directory_changes(previous, next) {
            let tasks = self.list_profile_tasks(&old.id)?;
            let tags = self.list_profile_tag_jobs(&old.id)?;
            let tag_hashes = tags
                .iter()
                .filter_map(|job| Some((job.markdown_path.as_str(), job.content_hash.as_deref()?)))
                .collect::<HashMap<_, _>>();
            let mut checked_outputs = HashMap::new();
            for task in tasks {
                let source = Path::new(&task.source_path);
                let output = output_path(new, source).ok();
                let old_markdown = task.output_path.as_deref();
                let verified = old_markdown.zip(output.as_deref()).and_then(|(old_markdown, output)| {
                    let old_markdown = Path::new(old_markdown);
                    let result = verify_task(&task, old, new, old_markdown, output, tag_hashes.get(old_markdown.to_str()?).copied());
                    match result {
                        Ok((source, copy)) => {
                            checked_outputs.insert(old_markdown.to_path_buf(), Some(copy));
                            Some(source)
                        }
                        Err(error) => {
                            tracing::debug!(source = %task.source_path, reason = %error, "copied output will be reconverted");
                            None
                        }
                    }
                });
                if let Some(source) = verified {
                    migration.completed.push((
                        task.id,
                        output.context("已验证的输出路径缺失")?,
                        source,
                    ));
                } else {
                    if let Some(path) = old_markdown {
                        checked_outputs.entry(PathBuf::from(path)).or_insert(None);
                    }
                    migration.reconvert.push((task.id, output));
                }
            }
            for job in tags {
                let old_markdown = Path::new(&job.markdown_path);
                let paths = copied_output_path(old, new, old_markdown);
                let reuse = paths.as_ref().is_ok_and(|(output, _)| {
                    let verification = checked_outputs.get(old_markdown);
                    match verification {
                        Some(Some(copy)) => {
                            copy.matches_original
                                || job
                                    .content_hash
                                    .as_deref()
                                    .is_none_or(|hash| hash == copy.hash)
                        }
                        Some(None) => false,
                        None => verify_copy(old_markdown, output).is_ok_and(|copy| {
                            copy.matches_original
                                || job.content_hash.as_deref() == Some(copy.hash.as_str())
                        }),
                    }
                });
                if reuse {
                    let (output, relative) = paths?;
                    migration
                        .tags
                        .push((job.id, output, relative.to_path_buf()));
                } else {
                    migration.discard_tags.push(job.id);
                }
            }
        }
        Ok(migration)
    }
}

fn copied_output_path<'a>(
    old: &WatchProfile,
    new: &WatchProfile,
    path: &'a Path,
) -> Result<(PathBuf, &'a Path)> {
    let relative = path.strip_prefix(&old.output_dir)?;
    ensure!(
        relative.file_name().is_some()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "输出相对路径无效"
    );
    Ok((Path::new(&new.output_dir).join(relative), relative))
}

fn verify_task(
    task: &TaskRecord,
    old: &WatchProfile,
    new: &WatchProfile,
    old_markdown: &Path,
    output: &Path,
    tagged_hash: Option<&str>,
) -> Result<(VerifiedSource, VerifiedCopy)> {
    ensure!(task.status == JobStatus::Completed, "转换尚未完成");
    ensure!(
        copied_output_path(old, new, old_markdown)?.0 == output,
        "输出文件名已变化"
    );
    let source = checked_file(Path::new(&new.input_dir), &task.relative_path)?;
    ensure!(source == Path::new(&task.source_path), "源文件路径已变化");
    let metadata = fs::metadata(&source)?;
    let modified = metadata.modified()?;
    let hash = sha256_file(&source)?;
    ensure!(
        task.source_hash
            .as_deref()
            .is_none_or(|previous| previous == hash),
        "源文件内容已变化"
    );
    let copy = verify_copy(old_markdown, output)?;
    let source_known = task.source_hash.is_some();
    let verified = if is_markdown(&source) {
        copy.hash == hash
            || (source_known
                && (copy.matches_original
                    || task.output_hash.as_deref() == Some(copy.hash.as_str())
                    || tagged_hash == Some(copy.hash.as_str())))
    } else if source_known && copy.matches_original {
        true
    } else {
        let markdown = fs::read_to_string(output)?;
        let yaml =
            frontmatter_yaml(markdown.trim_start_matches('\u{feff}')).context("缺少转换元数据")?;
        let frontmatter: serde_yaml_ng::Value = serde_yaml_ng::from_str(yaml)?;
        let source_matches = frontmatter
            .get("source")
            .and_then(serde_yaml_ng::Value::as_str)
            .is_some_and(|relative| Path::new(relative) == Path::new(&task.relative_path));
        let hash_matches = match frontmatter.get("source_sha256") {
            Some(serde_yaml_ng::Value::String(frontmatter_hash)) => {
                frontmatter_hash == hash.as_str()
            }
            Some(_) => false,
            None => {
                source_known
                    && (task.output_hash.as_deref() == Some(copy.hash.as_str())
                        || tagged_hash == Some(copy.hash.as_str()))
            }
        };
        source_matches && hash_matches
    };
    ensure!(verified, "无法确认 Markdown 对应当前源文件");
    let current = fs::metadata(&source)?;
    ensure!(
        current.len() == metadata.len() && current.modified()? == modified,
        "源文件在验证期间发生变化"
    );
    Ok((
        VerifiedSource {
            hash,
            size: metadata.len() as i64,
            modified_ms: modified.duration_since(UNIX_EPOCH)?.as_millis() as i64,
            output_hash: copy.hash.clone(),
        },
        copy,
    ))
}

fn verify_copy(old: &Path, new: &Path) -> Result<VerifiedCopy> {
    ensure!(regular_file(new)?, "目标 Markdown 缺失");
    let hash = sha256_file(new)?;
    let matches_original = regular_file(old)?;
    if matches_original {
        ensure!(sha256_file(old)? == hash, "目标 Markdown 与原文件内容不同");
    }
    verify_assets(old, new)?;
    Ok(VerifiedCopy {
        hash,
        matches_original,
    })
}

fn verify_assets(old_markdown: &Path, new_markdown: &Path) -> Result<()> {
    let old = asset_path_for_output(old_markdown).context("无法确定原附件目录")?;
    let new = asset_path_for_output(new_markdown).context("无法确定目标附件目录")?;
    let Some(old_metadata) = existing_metadata(&old)? else {
        ensure!(existing_metadata(&new)?.is_none(), "缺少可校验的原附件目录");
        let markdown = fs::read(new_markdown)?;
        let asset_prefix = Path::new(new.file_name().context("目标附件目录缺少名称")?);
        ensure!(
            !asset_reference_variants(asset_prefix).iter().any(|prefix| {
                let prefix = format!("{prefix}/");
                markdown
                    .windows(prefix.len())
                    .any(|part| part == prefix.as_bytes())
            }),
            "Markdown 引用了缺失的附件目录"
        );
        return Ok(());
    };
    ensure!(
        old_metadata.is_dir() && dunce::canonicalize(&old)? == old,
        "原附件目录不是普通目录"
    );
    for entry in WalkDir::new(&old).follow_links(false) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(&old)?;
        let destination = if relative.as_os_str().is_empty() {
            new.clone()
        } else {
            new.join(relative)
        };
        if entry.file_type().is_dir() {
            ensure!(
                fs::symlink_metadata(&destination)?.is_dir()
                    && dunce::canonicalize(&destination)? == destination,
                "目标附件目录不是普通目录"
            );
        } else {
            ensure!(
                entry.file_type().is_file()
                    && regular_file(&destination)?
                    && sha256_file(entry.path())? == sha256_file(&destination)?,
                "附件缺失或内容不同：{}",
                relative.display()
            );
        }
    }
    Ok(())
}

fn regular_file(path: &Path) -> Result<bool> {
    let Some(metadata) = existing_metadata(path)? else {
        return Ok(false);
    };
    ensure!(
        metadata.is_file() && dunce::canonicalize(path)? == path,
        "不是普通文件：{}",
        path.display()
    );
    Ok(true)
}

fn existing_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
