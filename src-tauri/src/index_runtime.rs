use crate::knowledge_index::{is_profile_index, rebuild_profile_index};
use crate::models::WatchProfile;
use crate::state::AppState;
use anyhow::Result;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const DEBOUNCE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub enum IndexRuntimeMessage {
    Reload,
    Path(PathBuf),
}

pub fn start(state: AppState) -> Result<()> {
    let (sender, receiver) = mpsc::unbounded_channel();
    state.set_index_runtime_sender(sender.clone());
    let health = state.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = run(state, sender, receiver).await {
            let message = format!("知识库索引后台已停止：{error:#}");
            tracing::error!("{message}");
            health.set_index_runtime_error(message);
        }
    });
    Ok(())
}

async fn run(
    state: AppState,
    sender: mpsc::UnboundedSender<IndexRuntimeMessage>,
    mut receiver: mpsc::UnboundedReceiver<IndexRuntimeMessage>,
) -> Result<()> {
    let event_sender = sender.clone();
    let mut watcher =
        notify::recommended_watcher(move |result: notify::Result<Event>| match result {
            Ok(event) => {
                for path in event.paths {
                    let _ = event_sender.send(IndexRuntimeMessage::Path(path));
                }
            }
            Err(error) => tracing::error!(error = %error, "index output watcher error"),
        })?;
    let mut watched_roots = Vec::new();
    let mut profile_errors = HashMap::<String, String>::new();
    if let Err(error) = reload_watches(
        &state,
        &mut watcher,
        &mut watched_roots,
        &mut profile_errors,
    )
    .await
    {
        tracing::error!(error = %format!("{error:#}"), "index watcher initial reload failed");
    }
    rebuild_all(&state, &mut profile_errors).await;

    let mut dirty = HashMap::<String, Instant>::new();
    let mut interval = tokio::time::interval(Duration::from_millis(250));
    interval.tick().await;
    loop {
        tokio::select! {
            Some(message) = receiver.recv() => {
                match message {
                    IndexRuntimeMessage::Reload => {
                        if let Err(error) = reload_watches(&state, &mut watcher, &mut watched_roots, &mut profile_errors).await {
                            tracing::error!(error = %format!("{error:#}"), "index watcher reload failed");
                        }
                        let settings = state.settings.read().await.clone();
                        let active_ids = settings
                            .profiles
                            .iter()
                            .filter(|profile| profile.enabled)
                            .map(|profile| profile.id.clone())
                            .collect::<std::collections::HashSet<_>>();
                        profile_errors.retain(|key, _| {
                            let id = key.strip_prefix("watch:").unwrap_or(key);
                            active_ids.contains(id)
                        });
                        publish_index_errors(&state, &profile_errors);
                        let now = Instant::now();
                        for profile in settings.profiles.into_iter().filter(|profile| profile.enabled) {
                            dirty.insert(profile.id, now);
                        }
                    }
                    IndexRuntimeMessage::Path(path) => {
                        if let Some(profile_id) = affected_profile(&state, &path).await {
                            dirty.insert(profile_id, Instant::now() + DEBOUNCE);
                        }
                    }
                }
            }
            _ = interval.tick() => {
                let now = Instant::now();
                let due = dirty
                    .iter()
                    .filter(|(_, due_at)| now >= **due_at)
                    .map(|(profile_id, _)| profile_id.clone())
                    .collect::<Vec<_>>();
                for profile_id in due {
                    dirty.remove(&profile_id);
                    rebuild_one(&state, &profile_id, &mut profile_errors).await;
                }
            }
            else => break,
        }
    }
    Ok(())
}

async fn reload_watches(
    state: &AppState,
    watcher: &mut RecommendedWatcher,
    watched_roots: &mut Vec<PathBuf>,
    profile_errors: &mut HashMap<String, String>,
) -> Result<()> {
    let settings = state.settings.read().await.clone();
    let desired = settings
        .profiles
        .into_iter()
        .filter(|profile| profile.enabled)
        .map(|profile| (PathBuf::from(&profile.output_dir), profile))
        .filter(|(root, _)| root.is_dir())
        .collect::<Vec<_>>();

    watched_roots.retain(|root| {
        if desired.iter().any(|(desired_root, _)| desired_root == root) {
            return true;
        }
        match watcher.unwatch(root) {
            Ok(()) => false,
            Err(error) if matches!(&error.kind, notify::ErrorKind::WatchNotFound) => false,
            Err(error) => {
                tracing::warn!(output_root = %root.display(), error = %error, "index watch removal failed; will retry");
                true
            }
        }
    });
    profile_errors.retain(|key, _| !key.starts_with("watch:"));
    for (root, profile) in desired {
        if watched_roots.contains(&root) {
            continue;
        }
        match watcher.watch(&root, RecursiveMode::Recursive) {
            Ok(()) => watched_roots.push(root),
            Err(error) => {
                tracing::warn!(profile_id = %profile.id, output_root = %root.display(), error = %error, "index watch registration failed; continuing other profiles");
                profile_errors.insert(
                    format!("watch:{}", profile.id),
                    format!("知识库索引目录监听失败（{}）：{error}", profile.name),
                );
            }
        }
    }
    publish_index_errors(state, profile_errors);
    Ok(())
}

async fn affected_profile(state: &AppState, path: &Path) -> Option<String> {
    if path.components().any(|component| {
        component.as_os_str().to_str().is_some_and(|part| {
            let part = part.to_ascii_lowercase();
            part == ".trash" || part.ends_with(".assets") || part.contains(".cpah.tmp")
        })
    }) {
        return None;
    }
    let settings = state.settings.read().await;
    settings
        .profiles
        .iter()
        .filter(|profile| profile.enabled)
        .filter(|profile| path.starts_with(&profile.output_dir))
        .filter(|profile| !is_profile_index(profile, path))
        .max_by_key(|profile| Path::new(&profile.output_dir).components().count())
        .map(|profile| profile.id.clone())
}

async fn rebuild_all(state: &AppState, profile_errors: &mut HashMap<String, String>) {
    let profiles = state
        .settings
        .read()
        .await
        .profiles
        .iter()
        .filter(|profile| profile.enabled)
        .cloned()
        .collect::<Vec<_>>();
    let active_ids = profiles
        .iter()
        .map(|profile| profile.id.clone())
        .collect::<std::collections::HashSet<_>>();
    profile_errors.retain(|key, _| {
        let id = key.strip_prefix("watch:").unwrap_or(key);
        active_ids.contains(id)
    });
    for profile in profiles {
        rebuild(state, profile, profile_errors).await;
    }
    publish_index_errors(state, profile_errors);
}

async fn rebuild_one(
    state: &AppState,
    profile_id: &str,
    profile_errors: &mut HashMap<String, String>,
) {
    let profile = state
        .settings
        .read()
        .await
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id && profile.enabled)
        .cloned();
    if let Some(profile) = profile {
        rebuild(state, profile, profile_errors).await;
    } else {
        profile_errors.remove(profile_id);
    }
    publish_index_errors(state, profile_errors);
}

fn publish_index_errors(state: &AppState, profile_errors: &HashMap<String, String>) {
    if profile_errors.is_empty() {
        state.clear_index_runtime_error();
    } else {
        let mut messages = profile_errors.values().cloned().collect::<Vec<_>>();
        messages.sort();
        state.set_index_runtime_error(messages.join("；"));
    }
}

async fn rebuild(
    state: &AppState,
    profile: WatchProfile,
    profile_errors: &mut HashMap<String, String>,
) {
    let language = state.language();
    let profile_id = profile.id.clone();
    let profile_name = profile.name.clone();
    let Some(control) = state.profile_control_for(&profile).await else {
        profile_errors.remove(&profile_id);
        return;
    };
    let Ok(write_permit) = control.write_permit().await else {
        profile_errors.remove(&profile_id);
        return;
    };
    match tokio::task::spawn_blocking(move || {
        let _write_permit = write_permit;
        rebuild_profile_index(&profile, language)
    })
    .await
    {
        Ok(Ok(())) => {
            profile_errors.remove(&profile_id);
        }
        Ok(Err(error)) => {
            let message = format!("知识库索引更新失败（{profile_name}）：{error:#}");
            profile_errors.insert(profile_id, message);
            tracing::error!(profile = %profile_name, error = %format!("{error:#}"), "index rebuild failed");
        }
        Err(error) => {
            let message = format!("知识库索引任务异常（{profile_name}）：{error}");
            profile_errors.insert(profile_id, message);
            tracing::error!(profile = %profile_name, error = %error, "index rebuild task failed");
        }
    }
}
