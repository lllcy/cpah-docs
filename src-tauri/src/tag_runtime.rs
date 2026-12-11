use crate::knowledge_index::is_profile_index;
use crate::models::{TagJobStatus, WatchProfile};
use crate::state::{AppState, ProfileCancelled, is_profile_cancelled};
use crate::tagging::{run_tag_agent, schema_hash};
use anyhow::{Context, Result};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc};
use walkdir::WalkDir;

#[derive(Debug)]
pub enum TagRuntimeMessage {
    Reload,
    PriorityFile {
        profile_id: String,
        relative_path: String,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    Start,
    Path {
        path: PathBuf,
        force: bool,
    },
    ApplyRules {
        profile_id: String,
        process_existing: bool,
    },
    Retry {
        job_id: String,
    },
    RetryMany {
        job_ids: Vec<String>,
    },
    Pump,
}

#[derive(Debug, Default)]
struct ActiveTagJobs {
    paths: HashSet<PathBuf>,
    force_after: HashSet<PathBuf>,
}

type SharedActive = Arc<Mutex<ActiveTagJobs>>;

pub fn start(state: AppState) -> Result<()> {
    let (sender, receiver) = mpsc::unbounded_channel();
    state.set_tag_runtime_sender(sender.clone());
    let health = state.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = run(state, sender, receiver).await {
            let message = format!("Agent 分类后台已停止：{error:#}");
            tracing::error!("{message}");
            health.set_tag_runtime_error(message);
        }
    });
    Ok(())
}

async fn run(
    state: AppState,
    sender: mpsc::UnboundedSender<TagRuntimeMessage>,
    mut receiver: mpsc::UnboundedReceiver<TagRuntimeMessage>,
) -> Result<()> {
    state.storage.requeue_interrupted_tag_jobs(None)?;
    let event_sender = sender.clone();
    let mut watcher =
        notify::recommended_watcher(move |result: notify::Result<Event>| match result {
            Ok(event) => {
                if matches!(event.kind, notify::EventKind::Remove(_)) {
                    return;
                }
                for path in event.paths {
                    if is_excluded_markdown(&path)
                        || path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                name.eq_ignore_ascii_case(crate::knowledge_index::INDEX_FILE_NAME)
                            })
                    {
                        continue;
                    }
                    let _ = event_sender.send(TagRuntimeMessage::Path { path, force: false });
                }
            }
            Err(error) => tracing::error!(error = %error, "tag output watcher error"),
        })?;
    let active = Arc::new(Mutex::new(ActiveTagJobs::default()));
    let mut watched_roots = Vec::new();
    if let Err(error) = reload_watches(&state, &mut watcher, &mut watched_roots).await {
        tracing::error!(error = %format!("{error:#}"), "tag watcher initial reload failed");
    }
    if let Err(error) = queue_unknown_markdown(&state, &active).await {
        tracing::error!(error = %format!("{error:#}"), "tag initial output scan failed");
    }
    if let Err(error) = pump_queue(&state, &active, &sender).await {
        tracing::error!(error = %format!("{error:#}"), "tag initial queue pump failed");
    }

    let mut interval = tokio::time::interval(Duration::from_secs(2));
    interval.tick().await;
    loop {
        tokio::select! {
            Some(message) = receiver.recv() => {
                match message {
                    TagRuntimeMessage::PriorityFile { profile_id, relative_path, reply } => {
                        let result = queue_priority_file(&state, &active, &profile_id, &relative_path).await;
                        if result.is_ok()
                            && let Err(error) = reload_watches(&state, &mut watcher, &mut watched_roots).await {
                            tracing::error!(error = %format!("{error:#}"), "tag watcher reload failed");
                        }
                        let _ = reply.send(result.map_err(|error| format!("{error:#}")));
                    }
                    TagRuntimeMessage::Reload => {
                        if let Err(error) = reload_watches(&state, &mut watcher, &mut watched_roots).await {
                            tracing::error!(error = %format!("{error:#}"), "tag watcher reload failed");
                        }
                        if !classification_is_blocked(&state)
                            && let Err(error) = queue_unknown_markdown(&state, &active).await
                        {
                            tracing::error!(error = %format!("{error:#}"), "tag output scan failed");
                        }
                    }
                    TagRuntimeMessage::Start => {
                        if let Err(error) = reload_watches(&state, &mut watcher, &mut watched_roots).await {
                            tracing::error!(error = %format!("{error:#}"), "tag watcher start failed");
                        }
                        if !classification_is_blocked(&state) {
                            if let Err(error) = queue_actionable_markdown(&state, &active).await {
                                tracing::error!(error = %format!("{error:#}"), "tag actionable scan failed");
                            }
                            if let Err(error) = queue_unknown_markdown(&state, &active).await {
                                tracing::error!(error = %format!("{error:#}"), "tag output scan failed");
                            }
                        }
                    }
                    TagRuntimeMessage::Path { path, force } => {
                        if let Err(error) = handle_path(&state, &active, path, force).await {
                            tracing::error!(error = %format!("{error:#}"), "tag path scheduling failed");
                        }
                    }
                    TagRuntimeMessage::ApplyRules { profile_id, process_existing } => {
                        if let Err(error) = apply_profile_rules(
                            &state,
                            &active,
                            &profile_id,
                            process_existing,
                        ).await {
                            tracing::error!(error = %format!("{error:#}"), "tag rule application failed");
                        }
                    }
                    TagRuntimeMessage::Retry { job_id } => {
                        if let Err(error) = retry_jobs(&state, &active, &[job_id]).await {
                            tracing::error!(error = %format!("{error:#}"), "tag retry failed");
                        }
                    }
                    TagRuntimeMessage::RetryMany { job_ids } => {
                        if let Err(error) = retry_jobs(&state, &active, &job_ids).await {
                            tracing::error!(error = %format!("{error:#}"), "tag batch retry failed");
                        }
                    }
                    TagRuntimeMessage::Pump => {}
                }
                if let Err(error) = pump_queue(&state, &active, &sender).await {
                    tracing::error!(error = %format!("{error:#}"), "tag queue pump failed");
                }
            }
            _ = interval.tick() => {
                if let Err(error) = pump_queue(&state, &active, &sender).await {
                    tracing::error!(error = %format!("{error:#}"), "tag queue pump failed");
                }
            }
            else => break,
        }
    }
    Ok(())
}

async fn queue_priority_file(
    state: &AppState,
    active: &SharedActive,
    profile_id: &str,
    relative: &str,
) -> Result<()> {
    let settings = state.settings.read().await.clone();
    if !settings.agent.configured
        || settings.agent.model.trim().is_empty()
        || settings.agent.base_url.trim().is_empty()
    {
        anyhow::bail!("请先在设置中配置分类模型");
    }
    AppState::read_agent_api_key()?;
    let (profile, source) = crate::file_actions::source_file(&settings, profile_id, relative)?;
    let control = state
        .profile_control_for(&profile)
        .await
        .context(ProfileCancelled)?;
    let _operation_permit = control.write_permit().await?;
    let output = crate::file_actions::classification_output(&state.storage, &profile, &source)?;
    if is_excluded_markdown(&output) || is_profile_index(&profile, &output) {
        anyhow::bail!("此文件不参与文档分类");
    }
    if active.lock().await.paths.contains(&output) {
        anyhow::bail!("此文件正在分类，请等待完成");
    }
    if let Some(job) = state.storage.find_tag_job_by_path(&output)?
        && state.classification_priority.contains(&job.id)
    {
        return state.resume_file_queue(true).await;
    }
    enqueue_path(state, active, output.clone(), true).await?;
    let job = state
        .storage
        .find_tag_job_by_path(&output)?
        .context("无法创建分类任务")?;
    if job.status != TagJobStatus::Queued {
        anyhow::bail!("此文件未能加入分类队列");
    }
    state.classification_priority.push(job.id.clone());
    if let Err(error) = state.resume_file_queue(true).await {
        state.classification_priority.remove(&job.id);
        return Err(error);
    }
    Ok(())
}

fn prune_priority_jobs(state: &AppState) -> Result<()> {
    while let Some((id, _)) = state.classification_priority.front() {
        if state.storage.get_tag_job(&id)?.is_some_and(|job| {
            matches!(
                job.status,
                TagJobStatus::Queued | TagJobStatus::Reading | TagJobStatus::Writing
            )
        }) {
            break;
        }
        state.classification_priority.remove(&id);
    }
    Ok(())
}

async fn reload_watches(
    state: &AppState,
    watcher: &mut RecommendedWatcher,
    watched_roots: &mut Vec<PathBuf>,
) -> Result<()> {
    let settings = state.settings.read().await.clone();
    let desired =
        if classification_is_blocked_by_flags(settings.paused, settings.classification_paused) {
            Vec::new()
        } else {
            settings
                .profiles
                .into_iter()
                .filter(classification_enabled)
                .map(|profile| (PathBuf::from(&profile.output_dir), profile))
                .filter(|(root, _)| root.is_dir())
                .collect::<Vec<_>>()
        };

    watched_roots.retain(|root| {
        if desired.iter().any(|(desired_root, _)| desired_root == root) {
            return true;
        }
        match watcher.unwatch(root) {
            Ok(()) => false,
            Err(error) if matches!(&error.kind, notify::ErrorKind::WatchNotFound) => false,
            Err(error) => {
                tracing::warn!(output_root = %root.display(), error = %error, "tag watch removal failed; will retry");
                true
            }
        }
    });
    let mut watch_errors = Vec::new();
    for (root, profile) in desired {
        if watched_roots.contains(&root) {
            continue;
        }
        match watcher.watch(&root, RecursiveMode::Recursive) {
            Ok(()) => watched_roots.push(root),
            Err(error) => {
                tracing::warn!(profile_id = %profile.id, output_root = %root.display(), error = %error, "tag watch registration failed; continuing other profiles");
                watch_errors.push(format!("分类目录监听失败（{}）：{error}", profile.name));
            }
        }
    }
    if watch_errors.is_empty() {
        state.clear_tag_runtime_error();
    } else {
        state.set_tag_runtime_error(watch_errors.join("；"));
    }
    Ok(())
}

async fn queue_unknown_markdown(state: &AppState, active: &SharedActive) -> Result<()> {
    if classification_is_blocked(state) {
        return Ok(());
    }
    let profiles = state
        .settings
        .read()
        .await
        .profiles
        .iter()
        .filter(|profile| classification_enabled(profile))
        .cloned()
        .collect::<Vec<_>>();
    for profile in profiles {
        let profile_name = profile.name.clone();
        let profile_for_scan = profile.clone();
        let files = match tokio::task::spawn_blocking(move || {
            discover_markdown_files(&profile_for_scan)
        })
        .await
        {
            Ok(Ok(files)) => files,
            Ok(Err(error)) => {
                tracing::warn!(profile = %profile_name, error = %format!("{error:#}"), "tag output scan failed; continuing other profiles");
                continue;
            }
            Err(error) => {
                tracing::warn!(profile = %profile_name, error = %error, "tag output scan task failed; continuing other profiles");
                continue;
            }
        };
        for path in files {
            if let Err(error) = enqueue_path(state, active, path, false).await {
                tracing::warn!(profile = %profile_name, error = %format!("{error:#}"), "failed to enqueue discovered markdown");
            }
        }
    }
    Ok(())
}

async fn queue_actionable_markdown(state: &AppState, active: &SharedActive) -> Result<()> {
    if classification_is_blocked(state) {
        return Ok(());
    }
    let profiles = state
        .settings
        .read()
        .await
        .profiles
        .iter()
        .filter(|profile| classification_enabled(profile))
        .cloned()
        .collect::<Vec<_>>();
    for profile in profiles {
        let profile_name = profile.name.clone();
        let profile_for_scan = profile.clone();
        let files = match tokio::task::spawn_blocking(move || {
            discover_markdown_files(&profile_for_scan)
        })
        .await
        {
            Ok(Ok(files)) => files,
            Ok(Err(error)) => {
                tracing::warn!(profile = %profile_name, error = %format!("{error:#}"), "tag actionable scan failed; continuing other profiles");
                continue;
            }
            Err(error) => {
                tracing::warn!(profile = %profile_name, error = %error, "tag actionable scan task failed; continuing other profiles");
                continue;
            }
        };
        let current_schema = schema_hash(&profile.tagging)?;
        for path in files {
            match state.storage.find_tag_job_by_path(&path)? {
                None => {
                    if let Err(error) = enqueue_path(state, active, path, false).await {
                        tracing::warn!(profile = %profile_name, error = %format!("{error:#}"), "failed to enqueue new markdown");
                    }
                }
                Some(job)
                    if should_requeue_when_started(
                        &job.status,
                        &job.schema_hash,
                        &current_schema,
                    ) =>
                {
                    if let Err(error) = enqueue_path(state, active, path, true).await {
                        tracing::warn!(profile = %profile_name, error = %format!("{error:#}"), "failed to requeue actionable markdown");
                    }
                }
                Some(_) => {}
            }
        }
    }
    Ok(())
}

async fn handle_path(
    state: &AppState,
    active: &SharedActive,
    path: PathBuf,
    force: bool,
) -> Result<()> {
    if classification_is_blocked(state) && !force {
        return Ok(());
    }
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return Ok(());
    };
    if crate::fs_guard::is_link_or_reparse_point(&metadata) {
        return Ok(());
    }
    if metadata.is_dir() {
        let settings = state.settings.read().await.clone();
        let canonical = dunce::canonicalize(&path)?;
        let Some(profile) = matching_output_profile(&settings.profiles, &canonical) else {
            return Ok(());
        };
        let profile = profile.clone();
        let files =
            tokio::task::spawn_blocking(move || discover_tree(&profile, &canonical)).await??;
        for file in files {
            enqueue_path(state, active, file, force).await?;
        }
        return Ok(());
    }
    enqueue_path(state, active, path, force).await
}

async fn enqueue_path(
    state: &AppState,
    active: &SharedActive,
    path: PathBuf,
    force: bool,
) -> Result<()> {
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return Ok(());
    };
    if !metadata.is_file()
        || crate::fs_guard::is_link_or_reparse_point(&metadata)
        || !is_markdown_path(&path)
    {
        return Ok(());
    }
    let path = dunce::canonicalize(path)?;
    if is_excluded_markdown(&path) {
        return Ok(());
    }
    let settings = state.settings.read().await.clone();
    let Some(profile) = matching_output_profile(&settings.profiles, &path) else {
        return Ok(());
    };
    if is_profile_index(profile, &path) {
        return Ok(());
    }
    if !classification_enabled(profile) {
        return Ok(());
    }
    let output_root = dunce::canonicalize(&profile.output_dir)?;
    if !path.starts_with(&output_root) {
        return Ok(());
    }
    let relative = path
        .strip_prefix(&output_root)
        .context("Markdown 不在分类输出目录中")?;
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        anyhow::bail!("Markdown 相对路径不安全：{}", relative.display());
    }
    {
        let mut running = active.lock().await;
        if running.paths.contains(&path) {
            if force {
                running.force_after.insert(path);
            }
            return Ok(());
        }
    }
    if !force && state.storage.find_tag_job_by_path(&path)?.is_some() {
        // 已完成文档的手工修改、程序自身 YAML 写入和失败任务都不会自动重打。
        return Ok(());
    }
    let hash = schema_hash(&profile.tagging)?;
    let Some(control) = state.profile_control_for(profile).await else {
        return Ok(());
    };
    let Ok(_operation_permit) = control.write_permit().await else {
        return Ok(());
    };
    state.storage.put_tag_job(
        &profile.id,
        &path,
        relative,
        &hash,
        TagJobStatus::Queued,
        force,
    )?;
    Ok(())
}

async fn apply_profile_rules(
    state: &AppState,
    active: &SharedActive,
    profile_id: &str,
    process_existing: bool,
) -> Result<()> {
    let settings = state.settings.read().await.clone();
    let Some(profile) = settings
        .profiles
        .into_iter()
        .find(|profile| profile.id == profile_id)
    else {
        anyhow::bail!("找不到监控目录");
    };
    let Some(control) = state.profile_control_for(&profile).await else {
        return Ok(());
    };
    let Ok(_operation_permit) = control.write_permit().await else {
        return Ok(());
    };
    if !classification_enabled(&profile) {
        state.storage.cancel_profile_pending_tag_jobs(profile_id)?;
        return Ok(());
    }
    let hash = schema_hash(&profile.tagging)?;
    if !process_existing {
        state
            .storage
            .mark_profile_tag_jobs_outdated(profile_id, &hash)?;
    }
    let files = tokio::task::spawn_blocking({
        let profile = profile.clone();
        move || discover_markdown_files(&profile)
    })
    .await??;
    let root = dunce::canonicalize(&profile.output_dir)?;
    for path in files {
        let relative = path
            .strip_prefix(&root)
            .context("Markdown 不在输出目录中")?;
        if process_existing {
            let mut running = active.lock().await;
            if running.paths.contains(&path) {
                running.force_after.insert(path.clone());
                continue;
            }
            drop(running);
            state.storage.put_tag_job(
                &profile.id,
                &path,
                relative,
                &hash,
                TagJobStatus::Queued,
                true,
            )?;
        } else if state.storage.find_tag_job_by_path(&path)?.is_none() {
            // 建立“仅未来文件”的基线，防止重启后的首次扫描把历史文档排队。
            state.storage.put_tag_job(
                &profile.id,
                &path,
                relative,
                &hash,
                TagJobStatus::Cancelled,
                false,
            )?;
        }
    }
    Ok(())
}

async fn retry_jobs(state: &AppState, active: &SharedActive, job_ids: &[String]) -> Result<()> {
    for id in job_ids {
        let Some(job) = state.storage.get_tag_job(id)? else {
            continue;
        };
        enqueue_path(state, active, PathBuf::from(job.markdown_path), true).await?;
    }
    Ok(())
}

async fn pump_queue(
    state: &AppState,
    active: &SharedActive,
    sender: &mpsc::UnboundedSender<TagRuntimeMessage>,
) -> Result<()> {
    if classification_is_blocked(state) {
        return Ok(());
    }
    prune_priority_jobs(state)?;
    let settings = state.settings.read().await.clone();
    if !settings.agent.configured
        || settings.agent.model.trim().is_empty()
        || settings.agent.base_url.trim().is_empty()
    {
        return Ok(());
    }
    let concurrency = settings.agent.concurrency.clamp(1, 4) as usize;
    let available = concurrency.saturating_sub(active.lock().await.paths.len());
    if available == 0 {
        return Ok(());
    }
    let queued = state
        .storage
        .list_tag_jobs_with_statuses(&[TagJobStatus::Queued])?;
    if queued.is_empty() {
        return Ok(());
    }
    let api_key = AppState::read_agent_api_key()?;
    let mut started = 0;
    for job in queued {
        if !state.classification_priority.allows(&job.id) {
            continue;
        }
        if started >= available {
            break;
        }
        let Some(profile) = settings
            .profiles
            .iter()
            .find(|profile| profile.id == job.profile_id)
        else {
            continue;
        };
        let Some(control) = state.profile_control_for(profile).await else {
            continue;
        };
        let Ok(operation_permit) = control.write_permit().await else {
            continue;
        };
        // A relocation can change the path and status after the queue snapshot.
        let Some(job) = state.storage.get_tag_job(&job.id)? else {
            continue;
        };
        if job.status != TagJobStatus::Queued {
            continue;
        }
        if !classification_enabled(profile) {
            state.storage.set_tag_job_status(
                &job.id,
                TagJobStatus::Cancelled,
                Some("目录文档分类功能已关闭"),
            )?;
            continue;
        }
        let current_schema = schema_hash(&profile.tagging)?;
        if current_schema != job.schema_hash {
            state.storage.set_tag_job_status(
                &job.id,
                TagJobStatus::Outdated,
                Some("分类规则已变化"),
            )?;
            continue;
        }
        let path = PathBuf::from(&job.markdown_path);
        if !path.is_file() {
            state.storage.set_tag_job_status(
                &job.id,
                TagJobStatus::Cancelled,
                Some("Markdown 已不存在"),
            )?;
            continue;
        }
        {
            let mut running = active.lock().await;
            if !running.paths.insert(path.clone()) {
                continue;
            }
        }
        state
            .storage
            .set_tag_job_status(&job.id, TagJobStatus::Reading, None)?;
        drop(operation_permit);
        started += 1;
        let state = state.clone();
        let active = active.clone();
        let sender = sender.clone();
        let job_id = job.id.clone();
        let captured_schema = job.schema_hash.clone();
        let config = profile.tagging.clone();
        let model = settings.agent.clone();
        let api_key = api_key.clone();
        tauri::async_runtime::spawn(async move {
            let result = tokio::select! {
                _ = control.cancelled() => Err(ProfileCancelled.into()),
                result = run_tag_agent(
                    state.storage.clone(),
                    job_id.clone(),
                    path.clone(),
                    config,
                    model,
                    api_key,
                    control.clone(),
                ) => result,
            };
            if let Ok(_permit) = control.write_permit().await {
                match result {
                    Ok(result) => {
                        let result_json = serde_json::to_string(&result.categories)
                            .unwrap_or_else(|_| "[]".to_string());
                        if let Err(error) = state.storage.complete_tag_job(
                            &job_id,
                            &result.content_hash,
                            &result_json,
                            result.read_bytes,
                            result.total_bytes,
                            result.api_calls,
                            result.input_tokens,
                            result.output_tokens,
                        ) {
                            tracing::error!(job_id = %job_id, error = %format!("{error:#}"), "failed to complete tag job");
                        } else {
                            let current = state
                                .settings
                                .read()
                                .await
                                .profiles
                                .iter()
                                .find(|profile| profile.id == job.profile_id)
                                .and_then(|profile| schema_hash(&profile.tagging).ok());
                            if current.as_deref() != Some(captured_schema.as_str()) {
                                let _ = state.storage.set_tag_job_status(
                                    &job_id,
                                    TagJobStatus::Outdated,
                                    Some("任务执行期间分类规则发生变化"),
                                );
                            }
                        }
                    }
                    Err(error) => {
                        if !control.is_cancelled() && !is_profile_cancelled(&error) {
                            let _ = state.storage.set_tag_job_status(
                                &job_id,
                                TagJobStatus::Failed,
                                Some(&format!("{error:#}")),
                            );
                        }
                    }
                }
            }
            let pending_force = {
                let mut running = active.lock().await;
                running.paths.remove(&path);
                running.force_after.remove(&path)
            };
            if pending_force && !control.is_cancelled() {
                let _ = sender.send(TagRuntimeMessage::Path { path, force: true });
            } else {
                let _ = sender.send(TagRuntimeMessage::Pump);
            }
        });
    }
    Ok(())
}

pub fn discover_markdown_files(profile: &WatchProfile) -> Result<Vec<PathBuf>> {
    let root = dunce::canonicalize(&profile.output_dir)
        .with_context(|| format!("无法读取输出目录：{}", profile.output_dir))?;
    discover_tree(profile, &root)
}

fn discover_tree(profile: &WatchProfile, start: &Path) -> Result<Vec<PathBuf>> {
    let root = dunce::canonicalize(&profile.output_dir)?;
    let start = dunce::canonicalize(start)?;
    if !start.starts_with(&root) {
        anyhow::bail!("分类扫描目录不在输出范围内：{}", start.display());
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(start)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0 || !crate::fs_guard::is_walkdir_link_or_reparse(entry)
        })
    {
        let entry = entry?;
        if crate::fs_guard::is_walkdir_link_or_reparse(&entry) || !entry.file_type().is_file() {
            continue;
        }
        if !is_markdown_path(entry.path())
            || is_excluded_markdown(entry.path())
            || is_profile_index(profile, entry.path())
        {
            continue;
        }
        let path = dunce::canonicalize(entry.path())?;
        if path.starts_with(&root) {
            files.push(path);
        }
    }
    Ok(files)
}

fn matching_output_profile<'a>(
    profiles: &'a [WatchProfile],
    path: &Path,
) -> Option<&'a WatchProfile> {
    profiles
        .iter()
        .filter(|profile| classification_enabled(profile))
        .filter(|profile| path.starts_with(&profile.output_dir))
        .max_by_key(|profile| profile.output_dir.len())
}

fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn classification_enabled(profile: &WatchProfile) -> bool {
    profile.enabled && profile.tagging.enabled && !profile.tagging.labels.is_empty()
}

fn classification_is_blocked(state: &AppState) -> bool {
    state.is_classification_paused()
}

fn classification_is_blocked_by_flags(
    _conversion_paused: bool,
    classification_paused: bool,
) -> bool {
    classification_paused
}

fn should_requeue_when_started(
    status: &TagJobStatus,
    job_schema: &str,
    current_schema: &str,
) -> bool {
    match status {
        TagJobStatus::Reading | TagJobStatus::Writing => false,
        TagJobStatus::Completed | TagJobStatus::Queued => job_schema != current_schema,
        TagJobStatus::Failed | TagJobStatus::Outdated | TagJobStatus::Cancelled => true,
    }
}

fn is_excluded_markdown(path: &Path) -> bool {
    if path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|part| part.eq_ignore_ascii_case(".trash"))
    }) {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    name.ends_with(".tmp") || name.contains(".cpah.tmp") || name.starts_with("~$")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn classification_priority_holds_until_terminal_and_only_resumes_its_queue() {
        let temporary = tempfile::tempdir().unwrap();
        let state = AppState::new(temporary.path().join("data")).unwrap();
        let ordinary = state
            .storage
            .put_tag_job(
                "p",
                &temporary.path().join("ordinary.md"),
                Path::new("ordinary.md"),
                "schema",
                TagJobStatus::Queued,
                true,
            )
            .unwrap();
        let selected = state
            .storage
            .put_tag_job(
                "p",
                &temporary.path().join("selected.md"),
                Path::new("selected.md"),
                "schema",
                TagJobStatus::Queued,
                true,
            )
            .unwrap();
        state.conversion_priority.push("conversion".into());
        state.classification_priority.push(selected.id.clone());
        state.resume_file_queue(true).await.unwrap();
        assert!(state.is_paused());
        assert!(!state.is_classification_paused());
        assert!(!state.storage.load_settings().unwrap().classification_paused);
        assert!(!state.classification_priority.allows(&ordinary.id));
        state
            .storage
            .set_tag_job_status(&selected.id, TagJobStatus::Reading, None)
            .unwrap();
        prune_priority_jobs(&state).unwrap();
        assert!(!state.classification_priority.allows(&ordinary.id));
        state
            .storage
            .set_tag_job_status(&selected.id, TagJobStatus::Failed, Some("test failure"))
            .unwrap();
        prune_priority_jobs(&state).unwrap();
        assert!(state.classification_priority.allows(&ordinary.id));
        assert!(state.conversion_priority.contains("conversion"));
    }

    #[test]
    fn discovery_excludes_trash_temporary_and_symlink_targets() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output = temporary.path().join("output");
        std::fs::create_dir_all(&input).unwrap();
        std::fs::create_dir_all(output.join("nested")).unwrap();
        std::fs::create_dir_all(output.join(".trash")).unwrap();
        std::fs::write(output.join("nested/a.md"), "a").unwrap();
        std::fs::write(output.join("index.md"), "generated index").unwrap();
        std::fs::write(output.join(".trash/b.md"), "b").unwrap();
        std::fs::write(output.join("nested/c.md.cpah.tmp"), "c").unwrap();
        let input = dunce::canonicalize(input).unwrap();
        let output = dunce::canonicalize(output).unwrap();
        let profile = WatchProfile {
            id: "p".into(),
            name: "p".into(),
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output.to_string_lossy().to_string(),
            enabled: true,
            delete_policy: Default::default(),
            tagging: Default::default(),
        };
        let files = discover_markdown_files(&profile).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("a.md"));
    }

    #[test]
    fn legacy_field_configuration_is_inert_until_categories_are_configured() {
        let tagging: crate::models::TaggingConfig = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "fields": [{
                "id": "topics",
                "name": "topics",
                "description": "旧字段",
                "valueType": "list"
            }]
        }))
        .unwrap();
        let profile = WatchProfile {
            id: "legacy".into(),
            name: "legacy".into(),
            input_dir: "input".into(),
            output_dir: "output".into(),
            enabled: true,
            delete_policy: Default::default(),
            tagging,
        };
        assert_eq!(
            profile.tagging.selection_mode,
            crate::models::TagSelectionMode::Single
        );
        assert!(profile.tagging.labels.is_empty());
        assert!(!classification_enabled(&profile));
    }

    #[test]
    fn start_requeues_only_actionable_classification_jobs() {
        for status in [
            TagJobStatus::Failed,
            TagJobStatus::Outdated,
            TagJobStatus::Cancelled,
        ] {
            assert!(should_requeue_when_started(&status, "same", "same"));
        }
        for status in [TagJobStatus::Reading, TagJobStatus::Writing] {
            assert!(!should_requeue_when_started(&status, "old", "new"));
        }
        assert!(!should_requeue_when_started(
            &TagJobStatus::Completed,
            "same",
            "same"
        ));
        assert!(!should_requeue_when_started(
            &TagJobStatus::Queued,
            "same",
            "same"
        ));
        assert!(should_requeue_when_started(
            &TagJobStatus::Completed,
            "old",
            "new"
        ));
        assert!(should_requeue_when_started(
            &TagJobStatus::Queued,
            "old",
            "new"
        ));
    }

    #[test]
    fn only_classification_pause_blocks_classification_runtime() {
        assert!(!classification_is_blocked_by_flags(false, false));
        assert!(!classification_is_blocked_by_flags(true, false));
        assert!(classification_is_blocked_by_flags(false, true));
        assert!(classification_is_blocked_by_flags(true, true));
    }
}
