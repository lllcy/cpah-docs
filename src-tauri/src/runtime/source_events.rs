use super::*;
use crate::storage::renamed_directory_path;
use notify::event::RenameMode;
use std::time::Instant;

#[derive(Default)]
pub(super) struct SourceEvents {
    events: Vec<Event>,
    first_event: Option<Instant>,
    last_event: Option<Instant>,
    reconcile: bool,
}

impl SourceEvents {
    pub(super) fn push(&mut self, event: Event) {
        let now = Instant::now();
        self.first_event.get_or_insert(now);
        self.last_event = Some(now);
        self.events.push(event);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub(super) fn request_reconcile(&mut self) {
        self.reconcile = true;
    }

    pub(super) fn has_rename_events(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event.kind, EventKind::Modify(ModifyKind::Name(_))))
    }

    fn ready(&self) -> bool {
        self.last_event
            .is_some_and(|time| time.elapsed() >= Duration::from_millis(150))
            || self
                .first_event
                .is_some_and(|time| time.elapsed() >= Duration::from_secs(1))
    }
}

// Windows supplies adjacent From/To events without a tracker; Linux can
// additionally supply a Both event for the same operation. Never infer a
// rename from a Create event, similar names, sizes, or document hashes.
fn rename_pairs(events: &[Event]) -> Vec<(PathBuf, PathBuf)> {
    let mut pairs = Vec::new();
    for (index, event) in events.iter().enumerate() {
        let pair = match (event.kind, event.paths.as_slice()) {
            (EventKind::Modify(ModifyKind::Name(RenameMode::Both)), [from, to]) => {
                Some((from.clone(), to.clone()))
            }
            (EventKind::Modify(ModifyKind::Name(RenameMode::To)), [to]) => {
                events.get(index.wrapping_sub(1)).and_then(|previous| {
                    match (previous.kind, previous.paths.as_slice()) {
                        (EventKind::Modify(ModifyKind::Name(RenameMode::From)), [from])
                            if previous.tracker() == event.tracker()
                                && (event.tracker().is_some() || from.parent() == to.parent()) =>
                        {
                            Some((from.clone(), to.clone()))
                        }
                        _ => None,
                    }
                })
            }
            _ => None,
        };
        if let Some(pair) = pair
            && pair.0 != pair.1
            && !pairs.contains(&pair)
        {
            pairs.push(pair);
        }
    }
    pairs
}

fn directory_rename_groups(renames: &[(PathBuf, PathBuf)]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (index, (from, to)) in renames.iter().enumerate() {
        let mut related = vec![index];
        groups.retain_mut(|group| {
            if group.iter().any(|&other| {
                let (other_from, other_to) = &renames[other];
                [from, to].into_iter().any(|path| {
                    [other_from, other_to]
                        .into_iter()
                        .any(|other| path.starts_with(other) || other.starts_with(path))
                })
            }) {
                related.append(group);
                false
            } else {
                true
            }
        });
        related.sort_unstable();
        groups.push(related);
    }
    groups
}

pub(super) async fn process_events(
    state: &AppState,
    mineru: &MinerUClient,
    active: &SharedActivePaths,
    semaphore: &Arc<Semaphore>,
    events: &mut SourceEvents,
) -> Result<()> {
    let ready = events.ready();
    if !events.is_empty() && !ready {
        return Ok(());
    }
    let batch = if ready {
        events.first_event = None;
        events.last_event = None;
        std::mem::take(&mut events.events)
    } else {
        Vec::new()
    };
    let settings = state.settings.read().await.clone();
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut reconcile = ready && std::mem::take(&mut events.reconcile);
    if !settings.monitoring_paused {
        // Only migrate subdirectories inside the same monitoring profile.
        let renames = rename_pairs(&batch)
            .into_iter()
            .filter(|(from, to)| {
                matching_profile(&settings.profiles, to).is_some_and(|profile| {
                    from != Path::new(&profile.input_dir)
                        && to != Path::new(&profile.input_dir)
                        && matching_profile(&settings.profiles, from)
                            .is_some_and(|old_profile| old_profile.id == profile.id)
                })
            })
            .collect::<Vec<_>>();
        let mut current = active.lock().await;
        for (index, rename) in renames.iter().enumerate() {
            // A child destination can disappear when its parent is subsequently
            // renamed. Check the child's location after the rest of the batch.
            let destination = renamed_directory_path(&rename.1, &renames[index + 1..]);
            if !current.directory_renames.contains(rename)
                && std::fs::symlink_metadata(destination).is_ok_and(|metadata| metadata.is_dir())
            {
                current.directory_renames.push(rename.clone());
            }
        }
    }
    for event in batch {
        reconcile |= matches!(
            event.kind,
            EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
        );
        for path in event.paths {
            if seen.insert(path.clone()) {
                paths.push(path);
            }
        }
    }

    let pending = active.lock().await.directory_renames.clone();
    for group in directory_rename_groups(&pending) {
        let renames = group
            .iter()
            .map(|&index| pending[index].clone())
            .collect::<Vec<_>>();
        let Some(profile) = matching_profile(&settings.profiles, &renames[0].1) else {
            active
                .lock()
                .await
                .directory_renames
                .retain(|pair| !renames.contains(pair));
            continue;
        };
        let Some(control) = state.profile_control_for(&profile).await else {
            active
                .lock()
                .await
                .directory_renames
                .retain(|pair| !renames.contains(pair));
            continue;
        };
        // Never wait here for a cloud request or a conversion worker: keep the
        // event loop available for unrelated files and explicit priority work.
        let Some(permit) = control.try_relocation_permit() else {
            continue;
        };
        let touches_rename = |path: &Path| {
            renames
                .iter()
                .any(|(from, to)| path.starts_with(from) || path.starts_with(to))
        };
        if active
            .lock()
            .await
            .running
            .iter()
            .any(|path| touches_rename(path))
            || state
                .storage
                .list_profile_tag_jobs(&profile.id)?
                .iter()
                .any(|job| {
                    matches!(
                        job.status,
                        crate::models::TagJobStatus::Reading | crate::models::TagJobStatus::Writing
                    ) && Path::new(&job.markdown_path)
                        .strip_prefix(&profile.output_dir)
                        .is_ok_and(|relative| {
                            touches_rename(&Path::new(&profile.input_dir).join(relative))
                        })
                })
        {
            continue;
        }
        let storage = state.storage.clone();
        let moves = renames.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = storage.relocate_source_directories(&profile, &moves);
            if let Err(error) = &result {
                storage
                    .release_rename_destination_outputs(&profile, &moves)
                    .with_context(|| {
                        format!("迁移失败（{error:#}），且无法保护目标目录中的已有输出")
                    })?;
            }
            Ok::<_, anyhow::Error>(result)
        })
        .await??;
        active
            .lock()
            .await
            .directory_renames
            .retain(|pair| !renames.contains(pair));
        match result {
            Ok(()) => {
                tracing::info!(
                    ?renames,
                    "source directories renamed; conversion records and outputs relocated"
                )
            }
            Err(error) => {
                tracing::warn!(?renames, error = %format!("{error:#}"), "directory renames could not be migrated; falling back to normal discovery")
            }
        }
        // This scan skips unchanged completed files through their migrated
        // metadata, while still discovering new and genuinely changed files.
        reconcile = true;
    }
    // A reconciliation already scans every profile. Avoid scanning a renamed
    // subtree again for each path in the same burst of notifications.
    if reconcile && !settings.monitoring_paused {
        reconcile_missing_sources(state, active).await?;
        return scan_all(state, mineru, active, semaphore).await;
    }
    for path in paths {
        if let Err(error) = handle_path(
            state,
            mineru,
            active,
            semaphore,
            path,
            ScheduleRequest::Normal,
        )
        .await
        {
            tracing::warn!(error = %format!("{error:#}"), "filesystem event path synchronization failed");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rename(mode: RenameMode, paths: &[&str]) -> Event {
        let mut event = Event::new(EventKind::Modify(ModifyKind::Name(mode)));
        for path in paths {
            event = event.add_path(PathBuf::from(path));
        }
        event
    }

    #[test]
    fn pairs_windows_and_combined_events_without_inventing_create_renames() {
        let events = [
            rename(RenameMode::From, &["root/old"]),
            rename(RenameMode::To, &["root/new"]),
            rename(RenameMode::Both, &["root/old", "root/new"]),
            Event::new(EventKind::Create(notify::event::CreateKind::Folder))
                .add_path(PathBuf::from("root/added")),
        ];
        assert_eq!(
            rename_pairs(&events),
            vec![("root/old".into(), "root/new".into())]
        );
    }

    #[test]
    fn unpaired_or_unrelated_events_do_not_guess_a_rename() {
        assert!(rename_pairs(&[rename(RenameMode::To, &["root/new"])]).is_empty());
        assert!(
            rename_pairs(&[
                rename(RenameMode::From, &["root/old"]).set_tracker(1),
                rename(RenameMode::To, &["root/new"]).set_tracker(2),
            ])
            .is_empty()
        );
        assert!(
            rename_pairs(&[
                rename(RenameMode::From, &["a/old"]),
                rename(RenameMode::To, &["b/new"]),
            ])
            .is_empty()
        );
        assert!(
            rename_pairs(&[
                rename(RenameMode::From, &["root/old"]),
                Event::new(EventKind::Create(notify::event::CreateKind::Folder)),
                rename(RenameMode::To, &["root/new"]),
            ])
            .is_empty()
        );
    }
}
