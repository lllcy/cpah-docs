use super::*;
use std::path::Component;

pub(crate) const OUTPUT_ALREADY_EXISTS: &str = "同名输出已存在，为保留原文件，未开始转换";

pub(crate) fn renamed_directory_path(path: &Path, renames: &[(PathBuf, PathBuf)]) -> PathBuf {
    let mut path = path.to_path_buf();
    for (from, to) in renames {
        if let Ok(suffix) = path.strip_prefix(from) {
            path = to.join(suffix);
        }
    }
    path
}

fn rename_destinations(renames: &[(PathBuf, PathBuf)]) -> HashSet<PathBuf> {
    renames
        .iter()
        .enumerate()
        .map(|(index, (_, to))| renamed_directory_path(to, &renames[index + 1..]))
        .collect()
}

impl Storage {
    /// Relocate task metadata and the mirrored directories without reading or
    /// converting documents. The caller excludes active writers in this profile.
    pub(crate) fn relocate_source_directories(
        &self,
        profile: &WatchProfile,
        renames: &[(PathBuf, PathBuf)],
    ) -> Result<()> {
        let input = Path::new(&profile.input_dir);
        let output_root = Path::new(&profile.output_dir);
        let destinations = rename_destinations(renames);
        for destination in &destinations {
            let metadata = fs::symlink_metadata(destination)?;
            if !metadata.is_dir() || dunce::canonicalize(destination)? != *destination {
                anyhow::bail!("新目录不是监控范围内的普通目录");
            }
        }
        let mut outputs = Vec::with_capacity(renames.len());
        for (index, (from, to)) in renames.iter().enumerate() {
            let remaining = &renames[index + 1..];
            let old_location = renamed_directory_path(from, remaining);
            if old_location.try_exists()?
                && !destinations.contains(&old_location)
                && !case_only(&old_location, &renamed_directory_path(to, remaining))
            {
                anyhow::bail!("旧目录仍然存在，不能按重命名迁移任务");
            }
            outputs.push((
                output_root.join(safe_subdirectory(input, from)?),
                output_root.join(safe_subdirectory(input, to)?),
            ));
        }

        let tasks = self.list_profile_tasks(&profile.id)?;
        let tags = self.list_profile_tag_jobs(&profile.id)?;
        let mut connection = self.open()?;
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let task_updates = tasks
            .into_iter()
            .filter_map(|task| {
                let old_source = Path::new(&task.source_path);
                let source = renamed_directory_path(old_source, renames);
                if source == old_source {
                    return None;
                }
                let output = task
                    .output_path
                    .as_deref()
                    .map(|path| renamed_directory_path(Path::new(path), &outputs));
                Some((task.id, source, output))
            })
            .collect::<Vec<_>>();
        // Two-phase placeholder update avoids UNIQUE collisions during swapped
        // or case-only renames.
        for (task_id, _, _) in &task_updates {
            transaction.execute(
                "UPDATE tasks SET source_path=?2 WHERE id=?1",
                params![task_id, format!("__cpah_rename__:{task_id}")],
            )?;
        }
        for (task_id, source, output) in &task_updates {
            transaction.execute(
                "UPDATE tasks SET source_path=?2, relative_path=?3, output_path=?4 WHERE id=?1",
                params![
                    task_id,
                    source.to_string_lossy(),
                    source.strip_prefix(input)?.to_string_lossy(),
                    output
                        .as_deref()
                        .map(|path| path.to_string_lossy().into_owned()),
                ],
            )?;
        }
        let tag_updates = tags
            .into_iter()
            .filter_map(|job| {
                let old_markdown = Path::new(&job.markdown_path);
                let markdown = renamed_directory_path(old_markdown, &outputs);
                if markdown == old_markdown {
                    return None;
                }
                Some((job.id, markdown))
            })
            .collect::<Vec<_>>();
        for (job_id, _) in &tag_updates {
            transaction.execute(
                "UPDATE tag_jobs SET markdown_path=?2 WHERE id=?1",
                params![job_id, format!("__cpah_rename__:{job_id}")],
            )?;
        }
        for (job_id, markdown) in &tag_updates {
            transaction.execute(
                "UPDATE tag_jobs SET markdown_path=?2, relative_path=?3 WHERE id=?1",
                params![
                    job_id,
                    markdown.to_string_lossy(),
                    markdown.strip_prefix(output_root)?.to_string_lossy(),
                ],
            )?;
        }

        let mut moved = Vec::new();
        let result = (|| -> Result<()> {
            // Replay child and parent moves in event order, including paths
            // that existed only between two source events.
            for (from, to) in &outputs {
                if move_output_directory(output_root, from, to)? {
                    moved.push((from, to));
                }
            }
            transaction.commit()?;
            Ok(())
        })();
        if let Err(error) = result {
            for (from, to) in moved.into_iter().rev() {
                move_output_directory(output_root, to, from)
                    .with_context(|| format!("迁移失败（{error:#}），且无法恢复原输出目录"))?;
            }
            return Err(error);
        }
        Ok(())
    }

    /// Rows already at the destination can come from an earlier occupant of
    /// the source path. Retire their output claims before rediscovery.
    pub(crate) fn release_rename_destination_outputs(
        &self,
        profile: &WatchProfile,
        renames: &[(PathBuf, PathBuf)],
    ) -> Result<()> {
        let destinations = rename_destinations(renames);
        let tasks = self.list_profile_tasks(&profile.id)?;
        let mut connection = self.open()?;
        let transaction = connection.transaction()?;
        for task in tasks {
            let source = Path::new(&task.source_path);
            if task.output_path.is_some()
                && destinations.iter().any(|to| source.starts_with(to))
                && renamed_directory_path(source, renames) == source
            {
                transaction.execute(
                    "DELETE FROM mineru_parts WHERE parent_task_id=?1",
                    [&task.id],
                )?;
                transaction.execute(
                    "UPDATE tasks SET output_path=NULL, status='failed', error=?2,
                     updated_at=?3 WHERE id=?1",
                    params![task.id, OUTPUT_ALREADY_EXISTS, Utc::now().to_rfc3339()],
                )?;
            }
        }
        transaction.commit().map_err(Into::into)
    }
}

fn case_only(from: &Path, to: &Path) -> bool {
    if !from
        .to_string_lossy()
        .eq_ignore_ascii_case(&to.to_string_lossy())
    {
        return false;
    }
    if cfg!(windows) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(a), Ok(b)) = (fs::symlink_metadata(from), fs::symlink_metadata(to)) {
            return a.dev() == b.dev() && a.ino() == b.ino();
        }
    }
    false
}

fn move_output_directory(root: &Path, from: &Path, to: &Path) -> Result<bool> {
    check_output_ancestors(root, from)?;
    check_output_ancestors(root, to)?;
    let exists = from.try_exists()?;
    if !case_only(from, to) && to.try_exists()? {
        // The periodic scanner can create an empty mirror before an event arrives.
        if fs::read_dir(to)?.next().transpose()?.is_some() {
            anyhow::bail!("新输出目录非空，保留已有文件并回退到正常扫描");
        }
        if exists {
            fs::remove_dir(to).context("无法移除新建的空镜像目录")?;
        }
    }
    if exists {
        fs::create_dir_all(to.parent().context("新输出目录缺少父目录")?)?;
        fs::rename(from, to).context("无法重命名已有输出目录")?;
    }
    Ok(exists)
}

fn safe_subdirectory<'a>(root: &Path, path: &'a Path) -> Result<&'a Path> {
    let relative = path.strip_prefix(root).context("目录不在监控范围内")?;
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        anyhow::bail!("只能迁移监控目录中的子目录");
    }
    Ok(relative)
}

fn check_output_ancestors(root: &Path, directory: &Path) -> Result<()> {
    let relative = directory.strip_prefix(root)?;
    let mut path = root.to_path_buf();
    for component in std::iter::once(None).chain(relative.components().map(Some)) {
        if let Some(component) = component {
            path.push(component.as_os_str());
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if !metadata.is_dir()
                    || metadata.file_type().is_symlink()
                    || !dunce::canonicalize(&path)?.starts_with(root)
                {
                    anyhow::bail!("输出目录不是输出范围内的普通目录：{}", path.display());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
