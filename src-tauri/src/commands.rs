use crate::converter::is_supported;
use crate::diagnostics;
use crate::file_browser::{self, FileBrowserResult, FileFilter};
use crate::fs_guard::{
    is_macos_app_bundle, is_safe_openable_document, paths_overlap, validate_service_base_url,
    verify_path_in_configured_root,
};
use crate::index_runtime::IndexRuntimeMessage;
use crate::models::{
    AgentSettings, AppSettings, ClassificationModelType, Dashboard, HealthReport, JobStatus,
    TagJobRecord, TagJobStatus, TaggingConfig, TaggingImpact, UpdateChannel, UpdateSettings,
};
use crate::runtime::RuntimeMessage;
use crate::state::{AppState, ProfileRuntimeControl};
use crate::storage::output_directory_changes;
use crate::tag_runtime::{self, TagRuntimeMessage};
use crate::tagging::{
    schema_hash, test_classification_connection, validate_agent_base_url, validate_tagging_config,
};
use crate::updater::client::UpdateCheckResponse;
use crate::updater::downloader::UpdateDownloadResult;
#[cfg(windows)]
use crate::updater::installer::{PortablePreflight, prepare_portable_install};
use crate::updater::installer::{
    UpdateInstallResult, prepare_manual_msi_install, reverify_staged_package,
};
use crate::updater::{UPDATE_PROGRESS_EVENT, UpdateManager};
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_opener::OpenerExt;
use uuid::Uuid;

type CommandResult<T> = std::result::Result<T, String>;

const MINERU_TOKEN_PAGE_URL: &str = "https://mineru.net/apiManage/token";

#[tauri::command]
pub fn set_ui_language(
    app: AppHandle,
    state: State<'_, AppState>,
    menu: State<'_, crate::locale::TrayMenu>,
    language: crate::locale::Language,
) -> CommandResult<()> {
    use tauri::Manager;
    let path = app
        .path()
        .app_data_dir()
        .map_err(display_error)?
        .join("ui-language.json");
    crate::atomic_file::write_atomic(
        &path,
        &serde_json::to_vec(&language).map_err(display_error)?,
    )
    .map_err(display_error)?;
    menu.show
        .set_text(language.text("显示主窗口", "Show window"))
        .map_err(display_error)?;
    menu.quit
        .set_text(language.text("退出", "Quit"))
        .map_err(display_error)?;
    if state.set_language(language) {
        state
            .send_index_runtime(IndexRuntimeMessage::Reload)
            .map_err(display_error)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn convert_profile_file(
    state: State<'_, AppState>,
    profile_id: String,
    relative_path: String,
) -> CommandResult<()> {
    let (reply, response) = tokio::sync::oneshot::channel();
    state
        .send_runtime(RuntimeMessage::PriorityFile {
            profile_id,
            relative_path,
            reply,
        })
        .map_err(display_error)?;
    response.await.map_err(|_| "转换后台未能响应".to_string())?
}

#[tauri::command]
pub async fn classify_profile_file(
    state: State<'_, AppState>,
    profile_id: String,
    relative_path: String,
) -> CommandResult<()> {
    let (reply, response) = tokio::sync::oneshot::channel();
    state
        .send_tag_runtime(TagRuntimeMessage::PriorityFile {
            profile_id,
            relative_path,
            reply,
        })
        .map_err(display_error)?;
    response.await.map_err(|_| "分类后台未能响应".to_string())?
}

#[tauri::command]
pub async fn list_profile_files(
    state: State<'_, AppState>,
    profile_id: String,
    directories: Vec<String>,
    files: Vec<String>,
) -> CommandResult<FileBrowserResult> {
    let settings = state.settings.read().await.clone();
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        file_browser::list_files(&storage, &settings, &profile_id, directories, files)
    })
    .await
    .map_err(display_error)?
    .map_err(display_error)
}

#[tauri::command]
pub async fn search_profile_files(
    state: State<'_, AppState>,
    profile_id: String,
    query: String,
    filter: FileFilter,
) -> CommandResult<FileBrowserResult> {
    let settings = state.settings.read().await.clone();
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || {
        file_browser::search_files(&storage, &settings, &profile_id, &query, filter)
    })
    .await
    .map_err(display_error)?
    .map_err(display_error)
}

#[tauri::command]
pub async fn get_dashboard(state: State<'_, AppState>) -> CommandResult<Dashboard> {
    const DASHBOARD_RECORD_LIMIT: usize = 5_000;
    let storage = state.storage.clone();
    let (tasks, tag_jobs, task_total, tag_job_total) = tokio::task::spawn_blocking(move || {
        let mut tasks = storage.list_visible_tasks(DASHBOARD_RECORD_LIMIT)?;
        let tag_jobs = storage.list_tag_jobs(DASHBOARD_RECORD_LIMIT)?;
        let task_total = storage.visible_task_count()?;
        let tag_job_total = storage.tag_job_count()?;
        let by_output = tag_jobs
            .iter()
            .map(|job| (normalized_path_key(&job.markdown_path), job))
            .collect::<HashMap<_, _>>();
        for task in &mut tasks {
            if let Some(job) = task
                .output_path
                .as_deref()
                .and_then(|path| by_output.get(&normalized_path_key(path)))
            {
                task.tag_job_id = Some(job.id.clone());
                task.tag_status = Some(job.status.clone());
            }
        }
        anyhow::Ok((tasks, tag_jobs, task_total, tag_job_total))
    })
    .await
    .map_err(display_error)?
    .map_err(display_error)?;
    Ok(Dashboard {
        settings: state.settings.read().await.clone(),
        tasks,
        tag_jobs,
        task_total,
        tag_job_total,
        runtime_error: state.runtime_error(),
        tag_runtime_error: state.tag_runtime_error(),
        index_runtime_error: state.index_runtime_error(),
    })
}

#[tauri::command]
pub async fn run_health_check(state: State<'_, AppState>) -> CommandResult<HealthReport> {
    Ok(diagnostics::run_health_check(&state).await)
}

#[tauri::command]
pub async fn get_diagnostic_report(state: State<'_, AppState>) -> CommandResult<String> {
    diagnostics::diagnostic_report(&state)
        .await
        .map_err(display_error)
}

#[tauri::command]
pub fn get_project_license() -> String {
    include_str!("../../LICENSE").to_string()
}

#[tauri::command]
pub fn get_third_party_licenses() -> String {
    include_str!("../../THIRD_PARTY_LICENSES.md").to_string()
}

#[tauri::command]
pub fn rescan_all_profiles(state: State<'_, AppState>) -> CommandResult<()> {
    if state.is_monitoring_paused() {
        return Err("全部目录已暂停监听，请先点击“全部开始监听”再重新扫描目录".to_string());
    }
    tracing::info!("manual directory rescan requested");
    state
        .send_runtime(RuntimeMessage::Reconcile)
        .map_err(display_error)
}

#[tauri::command]
pub fn retry_failed_tasks(state: State<'_, AppState>) -> CommandResult<usize> {
    let parent_tasks = state
        .storage
        .list_tasks_with_statuses(&[JobStatus::Failed])
        .map_err(display_error)?;
    let part_tasks = state
        .storage
        .list_mineru_parts_with_statuses(&[JobStatus::Failed])
        .map_err(display_error)?;
    let mut queued = 0;
    for task in parent_tasks {
        if Path::new(&task.source_path).is_file() {
            state
                .send_runtime(RuntimeMessage::Retry { task_id: task.id })
                .map_err(display_error)?;
            queued += 1;
        }
    }
    for part in part_tasks {
        let source_exists = state
            .storage
            .get_task(&part.parent_task_id)
            .map_err(display_error)?
            .is_some_and(|task| Path::new(&task.source_path).is_file());
        if source_exists {
            state
                .send_runtime(RuntimeMessage::Retry { task_id: part.id })
                .map_err(display_error)?;
            queued += 1;
        }
    }
    tracing::info!(count = queued, "failed conversions queued for retry");
    Ok(queued)
}

#[tauri::command]
pub async fn save_settings(
    state: State<'_, AppState>,
    settings: AppSettings,
    expected_profile_ids: Vec<String>,
) -> CommandResult<AppSettings> {
    let (settings, removed_profile_ids, controls, tag_baselines) =
        save_settings_core(&state, settings, &expected_profile_ids).await?;
    cleanup_removed_profiles(&state, &removed_profile_ids, controls).await?;
    state
        .storage
        .delete_disabled_waiting_tasks(&settings.enabled_extensions)
        .map_err(display_error)?;
    state
        .send_runtime(RuntimeMessage::Reload)
        .map_err(display_error)?;
    for profile_id in tag_baselines {
        state
            .send_tag_runtime(TagRuntimeMessage::ApplyRules {
                profile_id,
                process_existing: false,
            })
            .map_err(display_error)?;
    }
    state
        .send_tag_runtime(TagRuntimeMessage::Reload)
        .map_err(display_error)?;
    state
        .send_index_runtime(IndexRuntimeMessage::Reload)
        .map_err(display_error)?;
    Ok(settings)
}

pub(crate) async fn save_settings_core(
    state: &AppState,
    settings: AppSettings,
    expected_profile_ids: &[String],
) -> CommandResult<(
    AppSettings,
    Vec<String>,
    Vec<ProfileRuntimeControl>,
    Vec<String>,
)> {
    let state = state.clone();
    let expected_profile_ids = expected_profile_ids.to_vec();
    // Keep the control rotation and disk save together if the request is dropped.
    tokio::spawn(
        async move { save_settings_serialized(&state, settings, &expected_profile_ids).await },
    )
    .await
    .map_err(display_error)?
}

async fn save_settings_serialized(
    state: &AppState,
    mut settings: AppSettings,
    expected_profile_ids: &[String],
) -> CommandResult<(
    AppSettings,
    Vec<String>,
    Vec<ProfileRuntimeControl>,
    Vec<String>,
)> {
    // Agent 连接只允许通过凭据命令修改。分类规则本身可以安全自动保存；
    // 保存后只建立“从现在开始”的基线，不会把历史 Markdown 批量送给模型。
    validate_settings(&mut settings).map_err(display_error)?;
    let _profile_changes = state.profile_changes.lock().await;
    let output_changes = {
        let live = state.settings.read().await;
        let actual_ids = live
            .profiles
            .iter()
            .map(|profile| profile.id.as_str())
            .collect::<HashSet<_>>();
        let expected_ids = expected_profile_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        if actual_ids != expected_ids || expected_ids.len() != expected_profile_ids.len() {
            return Err("监控目录已在其他窗口变更，请重新载入后再保存".to_string());
        }
        output_directory_changes(&live, &settings)
            .map(|(_, new)| new.id.clone())
            .collect::<Vec<_>>()
    };
    let suspended = output_changes
        .iter()
        .filter_map(|id| state.begin_profile_removal(id))
        .collect::<Vec<_>>();
    for control in suspended {
        control.wait_for_writers().await;
    }
    let migration = if output_changes.is_empty() {
        None
    } else {
        let previous = state.settings.read().await.clone();
        let next = settings.clone();
        let storage = state.storage.clone();
        let result =
            tokio::task::spawn_blocking(move || storage.plan_output_migration(&previous, &next))
                .await;
        match result
            .map_err(display_error)
            .and_then(|plan| plan.map_err(display_error))
        {
            Ok(plan) => Some(plan),
            Err(error) => {
                let _live = state.settings.write().await;
                state.renew_profile_controls(&output_changes);
                recover_output_migration_workers(state, &output_changes);
                return Err(error);
            }
        }
    };
    let mut live = state.settings.write().await;
    let current = live.clone();
    let removed_profile_ids = current
        .profiles
        .iter()
        .filter(|profile| !settings.profiles.iter().any(|item| item.id == profile.id))
        .map(|profile| profile.id.clone())
        .collect::<Vec<_>>();
    let tag_baselines = settings
        .profiles
        .iter()
        .filter(|profile| {
            current
                .profiles
                .iter()
                .find(|item| item.id == profile.id)
                .is_none_or(|existing| {
                    existing.output_dir != profile.output_dir
                        || existing.enabled != profile.enabled
                        || existing.tagging != profile.tagging
                })
        })
        .map(|profile| profile.id.clone())
        .collect::<Vec<_>>();
    settings.mineru_configured =
        AppState::read_mineru_token().is_ok_and(|token| !token.trim().is_empty());
    // Publish the new settings and runtime controls under the same lock.
    settings.agent = live.agent.clone();
    settings.update = live.update.clone();
    settings.monitoring_paused = live.monitoring_paused;
    settings.paused = live.paused;
    settings.classification_paused = live.classification_paused;
    if let Some(migration) = migration {
        let storage = state.storage.clone();
        let next = settings.clone();
        let saved = tokio::task::spawn_blocking(move || {
            storage.save_settings_with_output_migration(&current, &next, migration)
        })
        .await;
        state.renew_profile_controls(&output_changes);
        if let Err(error) = saved
            .map_err(display_error)
            .and_then(|result| result.map_err(display_error))
        {
            recover_output_migration_workers(state, &output_changes);
            return Err(error);
        }
    } else {
        state
            .storage
            .save_settings(&settings)
            .map_err(display_error)?;
    }
    *live = settings.clone();
    state.set_monitoring_paused_flag(settings.monitoring_paused);
    state.set_paused_flag(settings.paused);
    state.set_classification_paused_flag(settings.classification_paused);
    state.ensure_profile_controls(settings.profiles.iter().map(|profile| profile.id.as_str()));
    let controls = removed_profile_ids
        .iter()
        .filter_map(|profile_id| state.begin_profile_removal(profile_id))
        .collect();
    Ok((settings, removed_profile_ids, controls, tag_baselines))
}

fn recover_output_migration_workers(state: &AppState, profile_ids: &[String]) {
    for profile_id in profile_ids {
        if let Err(error) = state.storage.requeue_interrupted_tag_jobs(Some(profile_id)) {
            tracing::error!(%profile_id, error = %format!("{error:#}"), "profile classification recovery failed");
        }
        let _ = state.send_runtime(RuntimeMessage::RecoverInterrupted {
            profile_id: profile_id.clone(),
        });
    }
    let _ = state.send_tag_runtime(TagRuntimeMessage::Pump);
}

#[tauri::command]
pub async fn remove_profile(
    state: State<'_, AppState>,
    profile_id: String,
) -> CommandResult<AppSettings> {
    let settings = remove_profile_core(&state, &profile_id).await?;
    state
        .send_runtime(RuntimeMessage::Reload)
        .map_err(display_error)?;
    state
        .send_tag_runtime(TagRuntimeMessage::Reload)
        .map_err(display_error)?;
    state
        .send_index_runtime(IndexRuntimeMessage::Reload)
        .map_err(display_error)?;
    tracing::info!(profile_id = %profile_id, "watch profile removed and active work cancelled");
    Ok(settings)
}

async fn remove_profile_core(state: &AppState, profile_id: &str) -> CommandResult<AppSettings> {
    let _profile_changes = state.profile_changes.lock().await;
    let (settings, controls) = {
        let mut live = state.settings.write().await;
        if !live.profiles.iter().any(|profile| profile.id == profile_id) {
            return Err("找不到监控目录".to_string());
        }
        let mut updated = live.clone();
        updated.profiles.retain(|profile| profile.id != profile_id);
        state
            .storage
            .save_settings(&updated)
            .map_err(display_error)?;
        *live = updated.clone();
        let controls = state
            .begin_profile_removal(profile_id)
            .into_iter()
            .collect();
        (updated, controls)
    };
    cleanup_removed_profiles(state, &[profile_id.to_string()], controls).await?;
    Ok(settings)
}

async fn cleanup_removed_profiles(
    state: &AppState,
    profile_ids: &[String],
    controls: Vec<ProfileRuntimeControl>,
) -> CommandResult<()> {
    for control in controls {
        control.wait_for_writers().await;
    }
    let work_dirs = profile_ids
        .iter()
        .map(|profile_id| state.storage.list_profile_tasks(profile_id))
        .collect::<Result<Vec<_>, _>>()
        .map_err(display_error)?
        .into_iter()
        .flatten()
        .map(|task| state.storage.mineru_work_root().join(task.id))
        .collect::<Vec<_>>();
    state
        .storage
        .delete_profile_records(profile_ids)
        .map_err(display_error)?;
    if let Err(error) = tokio::task::spawn_blocking(move || {
        for work_dir in work_dirs {
            if work_dir.exists()
                && let Err(error) = std::fs::remove_dir_all(&work_dir)
            {
                tracing::warn!(path = %work_dir.display(), error = %error, "failed to clean removed profile MinerU cache");
            }
        }
    })
    .await
    {
        tracing::warn!(error = %error, "removed profile MinerU cache cleanup task failed");
    }
    for profile_id in profile_ids {
        state.forget_cancelled_profile(profile_id);
    }
    Ok(())
}

#[tauri::command]
pub async fn open_managed_path(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> CommandResult<()> {
    let roots = {
        let settings = state.settings.read().await;
        settings
            .profiles
            .iter()
            .flat_map(|profile| [profile.input_dir.clone(), profile.output_dir.clone()])
            .collect::<Vec<_>>()
    };
    let target = tokio::task::spawn_blocking(move || -> anyhow::Result<PathBuf> {
        let raw_path = Path::new(&path);
        let target = roots
            .iter()
            .find_map(|root| verify_path_in_configured_root(Path::new(root), raw_path).ok())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "拒绝打开未配置目录或包含链接重定向的路径：{}",
                    raw_path.display()
                )
            })?;
        if target.is_file() && !is_safe_openable_document(&target) {
            anyhow::bail!(
                "出于安全限制，不允许直接打开此类型文件，请打开所在文件夹查看：{}",
                target.display()
            );
        }
        if target.is_dir() && (is_macos_app_bundle(&target) || is_macos_app_bundle(raw_path)) {
            anyhow::bail!(
                "出于安全限制，不允许直接启动应用程序包：{}",
                target.display()
            );
        }
        Ok(target)
    })
    .await
    .map_err(display_error)?
    .map_err(display_error)?;
    app.opener()
        .open_path(target.to_string_lossy().into_owned(), None::<String>)
        .map_err(display_error)
}

#[tauri::command]
pub fn open_mineru_token_page(app: AppHandle) -> CommandResult<()> {
    app.opener()
        .open_url(MINERU_TOKEN_PAGE_URL, None::<String>)
        .map_err(display_error)
}

#[tauri::command]
pub async fn check_for_updates(
    app: AppHandle,
    state: State<'_, AppState>,
    updater: State<'_, UpdateManager>,
    channel: Option<UpdateChannel>,
) -> CommandResult<UpdateCheckResponse> {
    let current_version = app.package_info().version.to_string();
    let update_settings = state.settings.read().await.update.clone();
    let effective_channel = channel.unwrap_or(update_settings.channel);
    Ok(updater
        .check_for_updates(
            &current_version,
            effective_channel,
            update_settings.api_base_url.as_deref(),
            update_settings.skipped_version.as_deref(),
        )
        .await)
}

#[tauri::command]
pub async fn download_update(
    app: AppHandle,
    state: State<'_, AppState>,
    updater: State<'_, UpdateManager>,
    channel: Option<UpdateChannel>,
    version: Option<String>,
) -> CommandResult<UpdateDownloadResult> {
    let effective_channel = channel.unwrap_or(state.settings.read().await.update.channel);
    let app_handle = app.clone();
    Ok(updater
        .download_current_update(
            Some(effective_channel),
            version.as_deref(),
            move |progress| {
                let _ = app_handle.emit(UPDATE_PROGRESS_EVENT, progress);
            },
        )
        .await)
}

#[tauri::command]
pub fn cancel_update_download(updater: State<'_, UpdateManager>) -> CommandResult<()> {
    updater.cancel_download().map_err(display_error)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn install_downloaded_update(
    app: AppHandle,
    state: State<'_, AppState>,
    updater: State<'_, UpdateManager>,
    channel: Option<UpdateChannel>,
    version: Option<String>,
    sha256: Option<String>,
    installer_type: Option<crate::updater::client::InstallerType>,
    file_size: Option<u64>,
) -> CommandResult<UpdateInstallResult> {
    // Exclusive handoff freeze guard prevents concurrent checks, downloads, channel switches,
    // cancellations, or duplicate installs. Remains permanently frozen once exit is committed.
    #[cfg(windows)]
    let mut install_guard = updater.begin_install_handoff().map_err(display_error)?;
    #[cfg(not(windows))]
    let _install_guard = updater.begin_install_handoff().map_err(display_error)?;

    // Phase 1 (Pre-flight, app fully running): verify full 6-tuple
    // (channel, version, sha256, downloadUrl, installerType, fileSize) binding.
    let current_channel = state.settings.read().await.update.channel;
    if let Some(requested_channel) = channel
        && requested_channel != current_channel
    {
        return Err("更新渠道已切换，旧渠道的安装包已失效，请重新检查更新。".to_string());
    }
    let pkg = updater
        .verified_package_matching(
            current_channel,
            version.as_deref(),
            sha256.as_deref(),
            installer_type,
            file_size,
        )
        .map_err(display_error)?;

    if !cfg!(windows)
        || matches!(
            pkg.installer_type,
            crate::updater::client::InstallerType::Zip | crate::updater::client::InstallerType::Dmg
        )
    {
        reverify_staged_package(&pkg).map_err(display_error)?;
        let url = updater
            .resolve_manual_download_url(None)
            .map_err(display_error)?;
        app.opener()
            .open_url(url, None::<String>)
            .map_err(display_error)?;
        return Ok(UpdateInstallResult {
            action: "open_browser".to_string(),
            used_elevation: false,
            should_exit: false,
            message: "已在浏览器中打开下载页面，请手动完成安装。".to_string(),
        });
    }

    // MSI packages safely degrade to verified manual installation without spawning msiexec
    // or shutting down the running app (eliminates msiexec unlock-to-open TOCTOU).
    if pkg.installer_type == crate::updater::client::InstallerType::Msi {
        return prepare_manual_msi_install(&pkg).map_err(display_error);
    }

    #[cfg(not(windows))]
    {
        unreachable!("non-Windows handled in Phase 1")
    }

    #[cfg(windows)]
    {
        // Pre-flight portable install BEFORE stopping any runtime:
        // if target directory is protected (e.g. Program Files), intercept cleanly without UAC or shutdown.
        let prepared_portable = if pkg.installer_type
            == crate::updater::client::InstallerType::PortableExe
        {
            let current_exe =
                std::env::current_exe().map_err(|_| "无法确定当前程序路径。".to_string())?;
            match prepare_portable_install(&pkg, &current_exe).map_err(display_error)? {
                PortablePreflight::ProtectedDirectory => {
                    return Ok(UpdateInstallResult {
                        action: "protected_directory".to_string(),
                        used_elevation: false,
                        should_exit: false,
                        message: "当前程序位于系统受保护目录，无法原地静默覆盖。已保留校验通过的新版程序，请打开所在文件夹手动替换。".to_string(),
                    });
                }
                PortablePreflight::Ready(prepared) => Some(prepared),
            }
        } else {
            reverify_staged_package(&pkg).map_err(display_error)?;
            None
        };

        // Clear skipped version while storage is still open (best effort).
        {
            let mut live = state.settings.write().await;
            if live.update.skipped_version.is_some() {
                let mut updated = live.clone();
                updated.update.skipped_version = None;
                if state.storage.save_settings(&updated).is_ok() {
                    *live = updated;
                }
            }
        }

        // Phase 2 (Recoverable drain): stop background writers and wait for SQLite pool + WAL checkpoint.
        if let Err(error) = state
            .prepare_shutdown_for_update(std::time::Duration::from_secs(5))
            .await
        {
            if let Some(prepared) = &prepared_portable {
                prepared.cleanup_staging();
            }
            return Err(display_error(error));
        }

        // Phase 3 (Launch): pure-Rust helper bidirectional pipe handshake (portable) or native NSIS.
        // On ANY failure, restore full runtimes + DB pool and DO NOT exit.
        let launch_result = if let Some(prepared) = &prepared_portable {
            crate::updater::installer::launch_prepared_portable_helper(prepared, std::process::id())
        } else {
            crate::updater::installer::launch_native_installer(&pkg)
        };

        let result = match launch_result {
            Ok(res) => res,
            Err(error) => {
                if let Some(prepared) = &prepared_portable {
                    prepared.cleanup_staging();
                }
                state.recover_after_failed_shutdown().await;
                return Err(display_error(error));
            }
        };

        if result.should_exit {
            // Keep updater permanently frozen until process actually exits (never unlock during 250ms delay).
            install_guard.commit_until_exit();
            let app_handle = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                app_handle.exit(0);
            });
        } else {
            state.recover_after_failed_shutdown().await;
        }
        Ok(result)
    }
}

#[tauri::command]
pub fn open_verified_update_folder(
    app: AppHandle,
    updater: State<'_, UpdateManager>,
) -> CommandResult<()> {
    let dir = updater.verified_package_dir().map_err(display_error)?;
    app.opener()
        .open_path(dir.to_string_lossy().into_owned(), None::<String>)
        .map_err(|_| "无法打开安装包所在文件夹，请手动前往下载页获取。".to_string())
}

#[tauri::command]
pub async fn set_update_channel(
    state: State<'_, AppState>,
    updater: State<'_, UpdateManager>,
    channel: UpdateChannel,
) -> CommandResult<UpdateSettings> {
    updater.ensure_not_install_frozen().map_err(display_error)?;
    let mut live = state.settings.write().await;
    let mut updated = live.clone();
    updated.update.channel = channel;
    updater
        .invalidate_for_channel(channel)
        .map_err(display_error)?;
    state
        .storage
        .save_settings(&updated)
        .map_err(display_error)?;
    *live = updated.clone();
    Ok(updated.update)
}

#[tauri::command]
pub async fn skip_update_version(
    state: State<'_, AppState>,
    version: Option<String>,
) -> CommandResult<UpdateSettings> {
    let normalized = version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let mut live = state.settings.write().await;
    let mut updated = live.clone();
    updated.update.skipped_version = normalized;
    state
        .storage
        .save_settings(&updated)
        .map_err(display_error)?;
    *live = updated.clone();
    Ok(updated.update)
}

#[tauri::command]
pub fn open_update_download_page(
    app: AppHandle,
    updater: State<'_, UpdateManager>,
    url: Option<String>,
) -> CommandResult<()> {
    let target = updater
        .resolve_manual_download_url(url.as_deref())
        .map_err(display_error)?;
    app.opener()
        .open_url(target, None::<String>)
        .map_err(display_error)
}

#[tauri::command]
pub async fn set_mineru_token(state: State<'_, AppState>, token: String) -> CommandResult<()> {
    let token = token.trim();
    if token.is_empty() {
        return Err("MinerU Token 不能为空".to_string());
    }
    AppState::write_mineru_token(token).map_err(display_error)?;
    {
        let mut live = state.settings.write().await;
        let mut updated = live.clone();
        updated.mineru_configured = true;
        state
            .storage
            .save_settings(&updated)
            .map_err(display_error)?;
        *live = updated;
    }
    state
        .send_runtime(RuntimeMessage::RetryWaitingMineru)
        .map_err(display_error)
}

#[tauri::command]
pub async fn set_paused(state: State<'_, AppState>, paused: bool) -> CommandResult<AppSettings> {
    let settings = {
        let mut live = state.settings.write().await;
        let mut updated = live.clone();
        updated.paused = paused;
        state
            .storage
            .save_settings(&updated)
            .map_err(display_error)?;
        *live = updated.clone();
        updated
    };
    state.set_paused_flag(paused);
    if !paused {
        state
            .send_runtime(RuntimeMessage::ProcessQueued)
            .map_err(display_error)?;
    }
    Ok(settings)
}

#[tauri::command]
pub async fn set_monitoring_paused(
    state: State<'_, AppState>,
    paused: bool,
) -> CommandResult<AppSettings> {
    let settings = {
        let mut live = state.settings.write().await;
        let mut updated = live.clone();
        updated.monitoring_paused = paused;
        state
            .storage
            .save_settings(&updated)
            .map_err(display_error)?;
        *live = updated.clone();
        updated
    };
    state.set_monitoring_paused_flag(paused);
    state
        .send_runtime(RuntimeMessage::Reload)
        .map_err(display_error)?;
    Ok(settings)
}

#[tauri::command]
pub async fn set_classification_paused(
    state: State<'_, AppState>,
    paused: bool,
) -> CommandResult<AppSettings> {
    let settings = {
        let mut live = state.settings.write().await;
        let mut updated = live.clone();
        updated.classification_paused = paused;
        state
            .storage
            .save_settings(&updated)
            .map_err(display_error)?;
        *live = updated.clone();
        updated
    };
    state.set_classification_paused_flag(paused);
    state
        .send_tag_runtime(if paused {
            TagRuntimeMessage::Reload
        } else {
            TagRuntimeMessage::Start
        })
        .map_err(display_error)?;
    Ok(settings)
}

#[tauri::command]
pub async fn save_agent_settings(
    state: State<'_, AppState>,
    model_type: ClassificationModelType,
    base_url: String,
    model: String,
    api_key: Option<String>,
    concurrency: u8,
) -> CommandResult<AgentSettings> {
    let base_url = validate_agent_base_url(&base_url).map_err(display_error)?;
    let model = model.trim().to_string();
    if model.is_empty() {
        return Err("模型名称不能为空".to_string());
    }
    if !(1..=4).contains(&concurrency) {
        return Err("Agent 并发数必须在 1–4 之间".to_string());
    }
    let new_key = api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let agent = {
        let mut live = state.settings.write().await;
        let previous_key = if new_key.is_some() {
            AppState::read_agent_api_key().ok()
        } else {
            None
        };
        if let Some(key) = new_key {
            AppState::write_agent_api_key(key).map_err(display_error)?;
        }
        let configured = AppState::read_agent_api_key().is_ok_and(|key| !key.trim().is_empty());
        let agent = AgentSettings {
            model_type,
            base_url,
            model,
            configured,
            concurrency,
        };
        let mut updated = live.clone();
        updated.agent = agent.clone();
        if let Err(error) = state.storage.save_settings(&updated) {
            if new_key.is_some() {
                let rollback = match previous_key.as_deref() {
                    Some(old) => AppState::write_agent_api_key(old),
                    None => AppState::delete_agent_api_key(),
                };
                if let Err(rollback_error) = rollback {
                    tracing::error!(error = %format!("{rollback_error:#}"), "failed to roll back agent API key after settings save error");
                }
            }
            return Err(display_error(error));
        }
        *live = updated;
        agent
    };
    state
        .send_tag_runtime(TagRuntimeMessage::Reload)
        .map_err(display_error)?;
    Ok(agent)
}

#[tauri::command]
pub async fn test_agent_connection(
    _state: State<'_, AppState>,
    model_type: ClassificationModelType,
    base_url: String,
    model: String,
    api_key: Option<String>,
) -> CommandResult<()> {
    let settings = AgentSettings {
        model_type,
        base_url: validate_agent_base_url(&base_url).map_err(display_error)?,
        model: model.trim().to_string(),
        configured: true,
        concurrency: 1,
    };
    if settings.model.is_empty() {
        return Err("模型名称不能为空".to_string());
    }
    let api_key = match api_key.as_deref().map(str::trim) {
        Some(key) if !key.is_empty() => key.to_string(),
        _ => AppState::read_agent_api_key().map_err(display_error)?,
    };
    test_classification_connection(&settings, &api_key)
        .await
        .map_err(display_error)
}

#[tauri::command]
pub async fn preview_tagging_change(
    state: State<'_, AppState>,
    profile_id: String,
    mut tagging: TaggingConfig,
) -> CommandResult<TaggingImpact> {
    validate_tagging_config(&mut tagging).map_err(display_error)?;
    let settings = state.settings.read().await.clone();
    let profile = settings
        .profiles
        .into_iter()
        .find(|profile| profile.id == profile_id)
        .ok_or_else(|| "找不到监控目录".to_string())?;
    let hash = schema_hash(&tagging).map_err(display_error)?;
    let storage = state.storage.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<TaggingImpact> {
        let files = tag_runtime::discover_markdown_files(&profile)?;
        let mut new_files = 0;
        let mut affected = 0;
        for path in &files {
            match storage.find_tag_job_by_path(path)? {
                None => {
                    new_files += 1;
                    affected += 1;
                }
                Some(job) if job.schema_hash != hash || job.status != TagJobStatus::Completed => {
                    affected += 1;
                }
                Some(_) => {}
            }
        }
        Ok(TaggingImpact {
            discovered: files.len(),
            new_files,
            affected,
        })
    })
    .await
    .map_err(display_error)?
    .map_err(display_error)
}

#[tauri::command]
pub async fn apply_tagging_config(
    state: State<'_, AppState>,
    profile_id: String,
    mut tagging: TaggingConfig,
    process_existing: bool,
) -> CommandResult<AppSettings> {
    validate_tagging_config(&mut tagging).map_err(display_error)?;
    let _profile_changes = state.profile_changes.lock().await;
    let settings = {
        let mut live = state.settings.write().await;
        let mut updated = live.clone();
        let profile = updated
            .profiles
            .iter_mut()
            .find(|profile| profile.id == profile_id)
            .ok_or_else(|| "找不到监控目录".to_string())?;
        profile.tagging = tagging;
        state
            .storage
            .save_settings(&updated)
            .map_err(display_error)?;
        *live = updated.clone();
        updated
    };
    if !settings
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .is_some_and(|profile| profile.tagging.enabled)
    {
        state
            .storage
            .cancel_profile_pending_tag_jobs(&profile_id)
            .map_err(display_error)?;
    }
    state
        .send_tag_runtime(TagRuntimeMessage::ApplyRules {
            profile_id,
            process_existing,
        })
        .map_err(display_error)?;
    state
        .send_tag_runtime(TagRuntimeMessage::Reload)
        .map_err(display_error)?;
    Ok(settings)
}

#[tauri::command]
pub fn get_tag_jobs(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> CommandResult<Vec<TagJobRecord>> {
    state
        .storage
        .list_tag_jobs(limit.unwrap_or(100_000).min(100_000))
        .map_err(display_error)
}

#[tauri::command]
pub fn retry_tag_job(state: State<'_, AppState>, job_id: String) -> CommandResult<()> {
    state
        .send_tag_runtime(TagRuntimeMessage::Retry { job_id })
        .map_err(display_error)
}

#[tauri::command]
pub fn retry_tag_jobs(state: State<'_, AppState>, job_ids: Vec<String>) -> CommandResult<()> {
    state
        .send_tag_runtime(TagRuntimeMessage::RetryMany { job_ids })
        .map_err(display_error)
}

#[tauri::command]
pub async fn retry_task(
    state: State<'_, AppState>,
    task_id: String,
    force_local: bool,
) -> CommandResult<()> {
    if force_local {
        return Err("转换引擎由文件格式和 PDF OCR 检测自动选择，请使用普通重试".to_string());
    }
    state
        .send_runtime(RuntimeMessage::Retry { task_id })
        .map_err(display_error)
}

fn validate_settings(settings: &mut AppSettings) -> anyhow::Result<()> {
    let mut extensions = HashSet::new();
    settings.enabled_extensions = settings
        .enabled_extensions
        .drain(..)
        .filter_map(|extension| {
            let extension = extension
                .trim()
                .trim_start_matches('.')
                .to_ascii_lowercase();
            let probe = PathBuf::from(format!("file.{extension}"));
            (is_supported(&probe) && extensions.insert(extension.clone())).then_some(extension)
        })
        .collect();
    let mut ids = HashSet::new();
    for (index, profile) in settings.profiles.iter_mut().enumerate() {
        if profile.id.trim().is_empty() || !ids.insert(profile.id.clone()) {
            profile.id = Uuid::new_v4().to_string();
            ids.insert(profile.id.clone());
        }
        if profile.name.trim().is_empty() {
            profile.name = format!("目录 {}", index + 1);
        }
        let input = canonical_directory(Path::new(profile.input_dir.trim()), false)?;
        let output = canonical_directory(Path::new(profile.output_dir.trim()), true)?;
        if paths_overlap(&input, &output) {
            anyhow::bail!("“{}”的输入和输出目录不能互相包含", profile.name);
        }
        profile.input_dir = input.to_string_lossy().to_string();
        profile.output_dir = output.to_string_lossy().to_string();
        validate_tagging_config(&mut profile.tagging)?;
    }

    for left in 0..settings.profiles.len() {
        for right in (left + 1)..settings.profiles.len() {
            let a = &settings.profiles[left];
            let b = &settings.profiles[right];
            let a_input = Path::new(&a.input_dir);
            let a_output = Path::new(&a.output_dir);
            let b_input = Path::new(&b.input_dir);
            let b_output = Path::new(&b.output_dir);
            if paths_overlap(a_input, b_input) {
                anyhow::bail!("监控目录“{}”与“{}”互相重叠", a.name, b.name);
            }
            if paths_overlap(a_input, b_output) || paths_overlap(b_input, a_output) {
                anyhow::bail!("“{}”与“{}”的输入、输出目录存在交叉", a.name, b.name);
            }
            if paths_overlap(a_output, b_output) {
                anyhow::bail!("“{}”与“{}”的输出目录不能互相重叠", a.name, b.name);
            }
        }
    }
    settings.mineru_base_url =
        validate_service_base_url(&settings.mineru_base_url, "MinerU API 地址")?;
    settings.agent.concurrency = settings.agent.concurrency.clamp(1, 4);
    Ok(())
}

fn normalized_path_key(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\").to_lowercase()
    } else {
        path.to_string()
    }
}

fn canonical_directory(path: &Path, create: bool) -> anyhow::Result<PathBuf> {
    if path.as_os_str().is_empty() {
        anyhow::bail!("输入和输出目录都必须选择");
    }
    if create {
        std::fs::create_dir_all(path)?;
    }
    if !path.is_dir() {
        anyhow::bail!("目录不存在：{}", path.display());
    }
    Ok(dunce::canonicalize(path)?)
}

fn display_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::{remove_profile_core, save_settings_core};
    use crate::models::{ConversionEngine, MinerUPartMode, TagJobStatus, WatchProfile};
    use crate::pdf_split::PdfPartPlan;
    use crate::state::AppState;
    use crate::tagging::validate_agent_base_url;
    use std::path::Path;

    #[test]
    fn validates_agent_base_urls_strictly() {
        assert_eq!(
            validate_agent_base_url(" https://example.com/v1/ ").unwrap(),
            "https://example.com/v1"
        );
        assert_eq!(
            validate_agent_base_url("http://127.0.0.1:11434/v1/").unwrap(),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            validate_agent_base_url("http://[::1]:11434/v1").unwrap(),
            "http://[::1]:11434/v1"
        );
        assert!(validate_agent_base_url("http://example.com/v1").is_err());
        assert!(validate_agent_base_url("http://192.168.1.2:11434/v1").is_err());
        assert!(validate_agent_base_url("file:///tmp/api").is_err());
        assert!(validate_agent_base_url("https://user:secret@example.com/v1").is_err());
        assert!(validate_agent_base_url("https://example.com/v1?key=secret").is_err());
        assert!(validate_agent_base_url("not a url").is_err());
    }

    #[test]
    fn validates_mineru_base_url_strictly() {
        let mut settings = crate::models::AppSettings {
            mineru_base_url: " https://mineru.net/api/v4/ ".to_string(),
            ..Default::default()
        };
        super::validate_settings(&mut settings).unwrap();
        assert_eq!(settings.mineru_base_url, "https://mineru.net/api/v4");

        settings.mineru_base_url = "http://127.0.0.1:8080/api/v4/".to_string();
        super::validate_settings(&mut settings).unwrap();

        settings.mineru_base_url = "http://mineru.net/api/v4".to_string();
        assert!(super::validate_settings(&mut settings).is_err());

        settings.mineru_base_url = "https://user:pass@mineru.net/api/v4".to_string();
        assert!(super::validate_settings(&mut settings).is_err());
    }

    #[tokio::test]
    async fn removing_profile_persists_config_and_records_without_deleting_files() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output = temporary.path().join("output");
        std::fs::create_dir_all(&input).unwrap();
        std::fs::create_dir_all(&output).unwrap();
        let source = input.join("notes.md");
        let generated = output.join("notes.md");
        std::fs::write(&source, b"# source").unwrap();
        std::fs::write(&generated, b"# generated").unwrap();
        let profile = WatchProfile {
            id: "remove-me".to_string(),
            name: "Remove me".to_string(),
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output.to_string_lossy().to_string(),
            enabled: true,
            delete_policy: Default::default(),
            tagging: Default::default(),
        };
        let state = AppState::new(temporary.path().join("data")).unwrap();
        {
            let mut settings = state.settings.write().await;
            settings.profiles = vec![profile.clone()];
            state.storage.save_settings(&settings).unwrap();
        }
        state.ensure_profile_controls([profile.id.as_str()]);
        state
            .storage
            .queue_task(
                &profile,
                &source,
                Path::new("notes.md"),
                8,
                1,
                ConversionEngine::Anytomd,
                &generated,
                false,
            )
            .unwrap();
        state
            .storage
            .put_tag_job(
                &profile.id,
                &generated,
                Path::new("notes.md"),
                "schema",
                TagJobStatus::Queued,
                true,
            )
            .unwrap();

        let saved = remove_profile_core(&state, &profile.id).await.unwrap();

        assert!(saved.profiles.is_empty());
        assert!(state.storage.load_settings().unwrap().profiles.is_empty());
        assert_eq!(state.storage.task_count().unwrap(), 0);
        assert_eq!(state.storage.tag_job_count().unwrap(), 0);
        assert!(source.exists());
        assert!(generated.exists());
        assert!(state.profile_control(&profile.id).is_none());
    }

    #[tokio::test]
    async fn stale_settings_cannot_restore_a_removed_profile() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output = temporary.path().join("output");
        std::fs::create_dir_all(&input).unwrap();
        std::fs::create_dir_all(&output).unwrap();
        let profile = WatchProfile {
            id: "stale-profile".to_string(),
            name: "Stale".to_string(),
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output.to_string_lossy().to_string(),
            enabled: true,
            delete_policy: Default::default(),
            tagging: Default::default(),
        };
        let state = AppState::new(temporary.path().join("data")).unwrap();
        let stale_settings = {
            let mut settings = state.settings.write().await;
            settings.profiles.push(profile.clone());
            state.storage.save_settings(&settings).unwrap();
            settings.clone()
        };
        state.ensure_profile_controls([profile.id.as_str()]);

        remove_profile_core(&state, &profile.id).await.unwrap();
        let error = save_settings_core(&state, stale_settings, std::slice::from_ref(&profile.id))
            .await
            .err()
            .unwrap();
        assert!(error.contains("其他窗口变更"));
        assert!(state.settings.read().await.profiles.is_empty());
        assert!(state.storage.load_settings().unwrap().profiles.is_empty());
    }

    #[tokio::test]
    async fn deleting_profile_waits_for_pdf_writer_and_cleans_parts_and_cache() {
        let temporary = tempfile::tempdir().unwrap();
        let input = temporary.path().join("input");
        let output = temporary.path().join("output");
        std::fs::create_dir_all(&input).unwrap();
        std::fs::create_dir_all(&output).unwrap();
        let source = input.join("large.pdf");
        let generated = output.join("large.md");
        std::fs::write(&source, b"pdf").unwrap();
        std::fs::write(&generated, b"existing result").unwrap();
        let profile = WatchProfile {
            id: "pdf-profile".to_string(),
            name: "PDF".to_string(),
            input_dir: input.to_string_lossy().to_string(),
            output_dir: output.to_string_lossy().to_string(),
            enabled: true,
            delete_policy: Default::default(),
            tagging: Default::default(),
        };
        let state = AppState::new(temporary.path().join("data")).unwrap();
        {
            let mut settings = state.settings.write().await;
            settings.profiles.push(profile.clone());
            state.storage.save_settings(&settings).unwrap();
        }
        state.ensure_profile_controls([profile.id.as_str()]);
        let parent = state
            .storage
            .prepare_task(
                &profile,
                &source,
                Path::new("large.pdf"),
                "hash",
                3,
                1,
                ConversionEngine::Mineru,
                &generated,
                true,
            )
            .unwrap()
            .unwrap();
        state
            .storage
            .replace_mineru_parts(
                &parent.id,
                "hash",
                1,
                &[PdfPartPlan {
                    index: 1,
                    count: 1,
                    page_start: 1,
                    page_end: 1,
                    mode: MinerUPartMode::SplitPdf,
                    input_path: None,
                }],
            )
            .unwrap();
        let work_dir = state.storage.mineru_work_root().join(&parent.id);
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::write(work_dir.join("part.pdf"), b"part").unwrap();

        let control = state.profile_control(&profile.id).unwrap();
        let writer = control.write_permit().await.unwrap();
        let state_for_delete = state.clone();
        let profile_id = profile.id.clone();
        let deleting =
            tokio::spawn(async move { remove_profile_core(&state_for_delete, &profile_id).await });
        tokio::time::timeout(std::time::Duration::from_secs(2), control.cancelled())
            .await
            .unwrap();
        assert!(!deleting.is_finished());
        assert!(work_dir.exists());
        drop(writer);
        deleting.await.unwrap().unwrap();

        assert!(control.write_permit().await.is_err());
        assert_eq!(state.storage.visible_task_count().unwrap(), 0);
        assert!(!work_dir.exists());
        assert_eq!(std::fs::read(&generated).unwrap(), b"existing result");
        assert!(source.exists());
    }
}
