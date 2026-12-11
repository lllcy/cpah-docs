use super::*;

async fn fixture() -> (tempfile::TempDir, AppState, WatchProfile, WatchProfile) {
    let root = tempfile::tempdir().unwrap();
    let mut profiles = Vec::new();
    for label in ["A", "B"] {
        let input = root.path().join(label);
        let output = root.path().join(format!("{label}-output"));
        std::fs::create_dir_all(&input).unwrap();
        std::fs::create_dir_all(&output).unwrap();
        profiles.push(WatchProfile {
            id: label.into(),
            name: label.into(),
            input_dir: dunce::canonicalize(input)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            output_dir: dunce::canonicalize(output)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            enabled: true,
            delete_policy: DeletePolicy::Keep,
            tagging: Default::default(),
        });
    }
    let state = AppState::new(root.path().join("data")).unwrap();
    {
        let mut settings = state.settings.write().await;
        settings.profiles = profiles.clone();
        settings.enabled_extensions = vec!["md".into()];
        settings.paused = true;
        settings.monitoring_paused = false;
        state.storage.save_settings(&settings).unwrap();
    }
    state.ensure_profile_controls(["A", "B"]);
    state.set_paused_flag(true);
    state.set_monitoring_paused_flag(false);
    let b = profiles.pop().unwrap();
    let a = profiles.pop().unwrap();
    (root, state, a, b)
}

async fn scan(state: &AppState) {
    scan_all(
        state,
        &MinerUClient::new().unwrap(),
        &Arc::new(Mutex::new(ActivePaths::default())),
        &Arc::new(Semaphore::new(2)),
    )
    .await
    .unwrap();
}

async fn wait_for_task(state: &AppState, source: &Path) -> TaskRecord {
    let source = dunce::canonicalize(source).unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(task) = state
                .storage
                .find_by_source(&source.to_string_lossy())
                .unwrap()
            {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("file was not discovered: {}", source.display()))
}

async fn wait_for_completed_task(state: &AppState, source: &Path) -> TaskRecord {
    let task = wait_for_task(state, source).await;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let current = state.storage.get_task(&task.id).unwrap().unwrap();
            match current.status {
                JobStatus::Completed => return current,
                JobStatus::Failed => panic!("conversion failed: {:?}", current.error),
                _ => tokio::time::sleep(Duration::from_millis(25)).await,
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("conversion timed out: {}", source.display()))
}

struct RunningMonitor(tokio::task::JoinHandle<Result<()>>);

impl RunningMonitor {
    fn start(state: &AppState) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        state.set_runtime_sender(sender.clone());
        Self(tokio::spawn(run(state.clone(), sender, receiver)))
    }

    async fn stop(mut self) {
        self.0.abort();
        assert!((&mut self.0).await.unwrap_err().is_cancelled());
    }
}

impl Drop for RunningMonitor {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn seed_completed(state: &AppState, profile: &WatchProfile, relative: &str) -> TaskRecord {
    let source = Path::new(&profile.input_dir).join(relative);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "# source document").unwrap();
    let source = dunce::canonicalize(source).unwrap();
    let output = output_path(profile, &source).unwrap();
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    // Deliberately distinct: a reconversion would overwrite this result.
    std::fs::write(&output, "# preserved conversion and user edits").unwrap();
    let metadata = std::fs::metadata(&source).unwrap();
    let task = state
        .storage
        .prepare_task(
            profile,
            &source,
            source.strip_prefix(&profile.input_dir).unwrap(),
            &sha256_file(&source).unwrap(),
            metadata.len(),
            metadata
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            ConversionEngine::Copy,
            &output,
            false,
        )
        .unwrap()
        .unwrap();
    state
        .storage
        .set_status(&task.id, JobStatus::Completed, None)
        .unwrap();
    state.storage.get_task(&task.id).unwrap().unwrap()
}

async fn deliver_events(state: &AppState, active: &SharedActivePaths, batch: Vec<Event>) {
    let mut events = source_events::SourceEvents::default();
    for event in batch {
        events.push(event);
    }
    if !events.is_empty() {
        tokio::time::sleep(Duration::from_millis(175)).await;
    }
    source_events::process_events(
        state,
        &MinerUClient::new().unwrap(),
        active,
        &Arc::new(Semaphore::new(2)),
        &mut events,
    )
    .await
    .unwrap();
}

fn directory_rename(from: &Path, to: &Path) -> Event {
    Event::new(EventKind::Modify(ModifyKind::Name(
        notify::event::RenameMode::Both,
    )))
    .add_path(from.to_path_buf())
    .add_path(to.to_path_buf())
}

#[tokio::test]
async fn directory_rename_preserves_results_assets_and_classification_but_queues_changes() {
    let (_root, state, a, _b) = fixture().await;
    let task = seed_completed(&state, &a, "旧文件夹/nested/report.md");
    let changed = seed_completed(&state, &a, "旧文件夹/changed.md");
    let sibling = seed_completed(&state, &a, "旧文件夹-other/keep.md");
    let old = Path::new(&a.input_dir).join("旧文件夹");
    let new = Path::new(&a.input_dir).join("新文件夹");
    let old_output = Path::new(&a.output_dir).join("旧文件夹");
    let new_output = Path::new(&a.output_dir).join("新文件夹");
    let assets = old_output.join("nested/report.assets");
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(assets.join("image.png"), "image fixture").unwrap();
    let tag = state
        .storage
        .put_tag_job(
            &a.id,
            Path::new(task.output_path.as_ref().unwrap()),
            Path::new("旧文件夹/nested/report.md"),
            "schema-hash",
            crate::models::TagJobStatus::Completed,
            false,
        )
        .unwrap();
    let output_modified = std::fs::metadata(task.output_path.as_ref().unwrap())
        .unwrap()
        .modified()
        .unwrap();
    std::fs::rename(&old, &new).unwrap();
    std::fs::write(
        new.join("changed.md"),
        "# changed content with a different size",
    )
    .unwrap();
    std::fs::write(new.join("added.md"), "# truly new").unwrap();
    let active = Arc::new(Mutex::new(ActivePaths::default()));
    deliver_events(&state, &active, vec![directory_rename(&old, &new)]).await;

    let preserved = state.storage.get_task(&task.id).unwrap().unwrap();
    assert_eq!(
        Path::new(&preserved.source_path),
        new.join("nested/report.md")
    );
    assert_eq!(
        Path::new(&preserved.relative_path),
        new.join("nested/report.md")
            .strip_prefix(&a.input_dir)
            .unwrap()
    );
    assert_eq!(preserved.status, JobStatus::Completed);
    assert_eq!(preserved.source_hash, task.source_hash);
    let result = new_output.join("nested/report.md");
    assert_eq!(
        preserved.output_path.as_deref().map(Path::new),
        Some(result.as_path())
    );
    assert_eq!(
        std::fs::read_to_string(&result).unwrap(),
        "# preserved conversion and user edits"
    );
    assert_eq!(
        std::fs::metadata(result).unwrap().modified().unwrap(),
        output_modified
    );
    assert_eq!(
        std::fs::read(new_output.join("nested/report.assets/image.png")).unwrap(),
        b"image fixture"
    );
    assert!(!old_output.exists());
    let relocated_tag = state.storage.get_tag_job(&tag.id).unwrap().unwrap();
    assert_eq!(
        Path::new(&relocated_tag.markdown_path),
        new_output.join("nested/report.md")
    );
    assert_eq!(relocated_tag.status, crate::models::TagJobStatus::Completed);
    assert_eq!(relocated_tag.schema_hash, tag.schema_hash);
    assert_eq!(
        state.storage.get_task(&changed.id).unwrap().unwrap().status,
        JobStatus::Queued
    );
    assert_eq!(
        wait_for_task(&state, &new.join("added.md")).await.status,
        JobStatus::Queued
    );
    assert_eq!(
        state
            .storage
            .get_task(&sibling.id)
            .unwrap()
            .unwrap()
            .source_path,
        sibling.source_path
    );
    assert_eq!(state.storage.task_count().unwrap(), 4);
    scan(&state).await;
    assert_eq!(
        state.storage.get_task(&task.id).unwrap().unwrap().status,
        JobStatus::Completed
    );
}

#[tokio::test]
async fn pending_directory_rename_does_not_block_other_files_or_delete_old_records() {
    let (_root, state, a, b) = fixture().await;
    let task = seed_completed(&state, &a, "old/nested/report.md");
    let from = Path::new(&a.input_dir).join("old");
    let to = Path::new(&a.input_dir).join("new");
    let active = Arc::new(Mutex::new(ActivePaths::default()));
    let control = state.profile_control(&a.id).unwrap();
    let writer = control.write_permit().await.unwrap();
    std::fs::rename(&from, &to).unwrap();
    let fresh = Path::new(&b.input_dir).join("fresh.md");
    std::fs::write(&fresh, "# B remains available").unwrap();
    deliver_events(&state, &active, vec![directory_rename(&from, &to)]).await;
    assert_eq!(
        wait_for_task(&state, &fresh).await.status,
        JobStatus::Queued
    );
    assert_eq!(
        state
            .storage
            .get_task(&task.id)
            .unwrap()
            .unwrap()
            .source_path,
        task.source_path
    );
    assert_eq!(state.storage.task_count().unwrap(), 2);
    assert!(!Path::new(&a.output_dir).join("new").exists());
    drop(writer);
    deliver_events(&state, &active, vec![]).await;
    let relocated = state.storage.get_task(&task.id).unwrap().unwrap();
    assert_eq!(relocated.status, JobStatus::Completed);
    assert_eq!(
        Path::new(&relocated.source_path),
        to.join("nested/report.md")
    );
    assert!(active.lock().await.directory_renames.is_empty());
}

#[tokio::test]
async fn created_folder_and_unpaired_rename_are_discovered_normally() {
    let (_root, state, a, _b) = fixture().await;
    let active = Arc::new(Mutex::new(ActivePaths::default()));
    for (name, kind) in [
        (
            "created",
            EventKind::Create(notify::event::CreateKind::Folder),
        ),
        (
            "unpaired",
            EventKind::Modify(ModifyKind::Name(notify::event::RenameMode::To)),
        ),
    ] {
        let folder = Path::new(&a.input_dir).join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let source = folder.join("file.md");
        std::fs::write(&source, "# newly discovered").unwrap();
        deliver_events(&state, &active, vec![Event::new(kind).add_path(folder)]).await;
        assert_eq!(
            wait_for_task(&state, &source).await.status,
            JobStatus::Queued
        );
    }
    assert_eq!(state.storage.task_count().unwrap(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// The macOS FSEvents backend does not supply paired old/new paths.
#[cfg(any(windows, target_os = "linux"))]
async fn native_watcher_preserves_completed_tasks_when_a_subfolder_is_renamed() {
    let (_root, state, a, b) = fixture().await;
    let mut tasks = Vec::new();
    for index in 0..12 {
        tasks.push(seed_completed(
            &state,
            &a,
            &format!("old/nested/{index}.md"),
        ));
    }
    let monitor = RunningMonitor::start(&state);
    let ready = Path::new(&b.input_dir).join("ready.md");
    std::fs::write(&ready, "# monitor ready").unwrap();
    wait_for_task(&state, &ready).await;
    let from = Path::new(&a.input_dir).join("old");
    let to = Path::new(&a.input_dir).join("renamed");
    std::fs::rename(&from, &to).unwrap();
    let first = wait_for_task(&state, &to.join("nested/0.md")).await;
    assert_eq!(first.id, tasks[0].id);
    // Allow subsequent duplicate/native directory notifications to be handled.
    tokio::time::sleep(Duration::from_millis(750)).await;
    for task in tasks {
        let current = state.storage.get_task(&task.id).unwrap().unwrap();
        assert_eq!(current.status, JobStatus::Completed);
        assert!(Path::new(&current.source_path).starts_with(&to));
        assert_eq!(
            std::fs::read_to_string(current.output_path.unwrap()).unwrap(),
            "# preserved conversion and user edits"
        );
    }
    assert_eq!(state.storage.task_count().unwrap(), 13);
    monitor.stop().await;
}

#[tokio::test]
async fn rapid_successive_directory_renames_keep_the_original_task() {
    let (_root, state, a, _b) = fixture().await;
    let task = seed_completed(&state, &a, "old/report.md");
    let old = Path::new(&a.input_dir).join("old");
    let middle = Path::new(&a.input_dir).join("middle");
    let new = Path::new(&a.input_dir).join("new");
    std::fs::rename(&old, &middle).unwrap();
    std::fs::rename(&middle, &new).unwrap();
    deliver_events(
        &state,
        &Arc::new(Mutex::new(ActivePaths::default())),
        vec![
            directory_rename(&old, &middle),
            directory_rename(&middle, &new),
        ],
    )
    .await;
    let current = state.storage.get_task(&task.id).unwrap().unwrap();
    assert_eq!(Path::new(&current.source_path), new.join("report.md"));
    assert_eq!(current.status, JobStatus::Completed);
    assert_eq!(state.storage.task_count().unwrap(), 1);
}

#[tokio::test]
async fn child_rename_followed_by_parent_rename_preserves_both_tasks() {
    let (_root, state, a, _b) = fixture().await;
    let child = seed_completed(&state, &a, "old/child/report.md");
    let sibling = seed_completed(&state, &a, "old/sibling.md");
    let old = Path::new(&a.input_dir).join("old");
    let new = Path::new(&a.input_dir).join("new");
    let intermediate = old.join("renamed-child");
    std::fs::rename(old.join("child"), &intermediate).unwrap();
    std::fs::rename(&old, &new).unwrap();
    let active = Arc::new(Mutex::new(ActivePaths::default()));

    deliver_events(
        &state,
        &active,
        vec![
            directory_rename(&old.join("child"), &intermediate),
            directory_rename(&old, &new),
        ],
    )
    .await;

    for (task, relative) in [(child, "renamed-child/report.md"), (sibling, "sibling.md")] {
        let current = state.storage.get_task(&task.id).unwrap().unwrap();
        let output = Path::new(&a.output_dir).join("new").join(relative);
        assert_eq!(Path::new(&current.source_path), new.join(relative));
        assert_eq!(current.status, JobStatus::Completed);
        assert_eq!(
            current.output_path.as_deref().map(Path::new),
            Some(output.as_path())
        );
        assert_eq!(
            std::fs::read_to_string(output).unwrap(),
            "# preserved conversion and user edits"
        );
    }
    assert_eq!(state.storage.task_count().unwrap(), 2);
    assert!(!Path::new(&a.output_dir).join("old").exists());
    assert!(!Path::new(&a.output_dir).join("new/child").exists());
}

#[tokio::test]
async fn priority_conversion_waits_for_rename_then_runs_at_the_new_path() {
    let (_root, state, a, _b) = fixture().await;
    let task = seed_completed(&state, &a, "old/report.md");
    let from = Path::new(&a.input_dir).join("old");
    let to = Path::new(&a.input_dir).join("new");
    let active = Arc::new(Mutex::new(ActivePaths::default()));
    let mineru = MinerUClient::new().unwrap();
    let semaphore = Arc::new(Semaphore::new(2));
    queue_priority_file(&state, &active, &a.id, "old/report.md")
        .await
        .unwrap();
    let control = state.profile_control(&a.id).unwrap();
    let writer = control.write_permit().await.unwrap();
    std::fs::rename(&from, &to).unwrap();
    deliver_events(&state, &active, vec![directory_rename(&from, &to)]).await;

    pump_priority_files(&state, &mineru, &active, &semaphore)
        .await
        .unwrap();
    assert_eq!(
        state.conversion_priority.front(),
        Some((task.id.clone(), false))
    );
    assert_eq!(
        state.storage.get_task(&task.id).unwrap().unwrap().status,
        JobStatus::Queued
    );

    drop(writer);
    deliver_events(&state, &active, vec![]).await;
    pump_priority_files(&state, &mineru, &active, &semaphore)
        .await
        .unwrap();
    let completed = wait_for_completed_task(&state, &to.join("report.md")).await;
    assert_eq!(completed.id, task.id);
    assert_eq!(
        std::fs::read_to_string(completed.output_path.unwrap()).unwrap(),
        "# source document"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn directory_rename_can_change_only_letter_case() {
    let (_root, state, a, _b) = fixture().await;
    let task = seed_completed(&state, &a, "Reports/report.md");
    let old = Path::new(&a.input_dir).join("Reports");
    let new = Path::new(&a.input_dir).join("reports");
    std::fs::rename(&old, &new).unwrap();
    deliver_events(
        &state,
        &Arc::new(Mutex::new(ActivePaths::default())),
        vec![directory_rename(&old, &new)],
    )
    .await;
    let current = state.storage.get_task(&task.id).unwrap().unwrap();
    assert_eq!(Path::new(&current.source_path), new.join("report.md"));
    assert_eq!(current.status, JobStatus::Completed);
    assert_eq!(state.storage.task_count().unwrap(), 1);
}

#[tokio::test]
async fn directory_rename_conflict_keeps_outputs_and_rolls_back_task_changes() {
    let (_root, state, a, _b) = fixture().await;
    let task = seed_completed(&state, &a, "old/child/report.md");
    let old = Path::new(&a.input_dir).join("old");
    let new = Path::new(&a.input_dir).join("new");
    let child = old.join("child");
    let renamed_child = old.join("renamed-child");
    std::fs::rename(&child, &renamed_child).unwrap();
    std::fs::rename(&old, &new).unwrap();
    let conflicting_output = Path::new(&a.output_dir).join("new/renamed-child");
    std::fs::create_dir_all(&conflicting_output).unwrap();
    std::fs::write(conflicting_output.join("report.md"), "user-owned output").unwrap();
    assert!(
        state
            .storage
            .relocate_source_directories(&a, &[(child, renamed_child), (old, new)])
            .is_err()
    );
    assert_eq!(
        state
            .storage
            .get_task(&task.id)
            .unwrap()
            .unwrap()
            .source_path,
        task.source_path
    );
    assert_eq!(
        std::fs::read_to_string(task.output_path.unwrap()).unwrap(),
        "# preserved conversion and user edits"
    );
    assert!(!Path::new(&a.output_dir).join("old/renamed-child").exists());
    assert_eq!(
        std::fs::read_to_string(conflicting_output.join("report.md")).unwrap(),
        "user-owned output"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_rename_fallback_preserves_existing_markdown_while_converting_other_files() {
    let (root, state, a, b) = fixture().await;
    let old_task = seed_completed(&state, &a, "old/report.md");
    let stale_task = seed_completed(&state, &a, "new/stale.md");
    let from = Path::new(&a.input_dir).join("old");
    let to = Path::new(&a.input_dir).join("new");
    std::fs::rename(&to, root.path().join("previous-new")).unwrap();
    let output = Path::new(&a.output_dir).join("new/report.md");
    let stale_output = Path::new(stale_task.output_path.as_ref().unwrap());
    let user_markdown = b"\xef\xbb\xbf# user-owned Markdown\r\n\r\nKeep these edits.\r\n";
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    std::fs::write(&output, user_markdown).unwrap();
    std::fs::write(stale_output, user_markdown).unwrap();
    let modified = std::fs::metadata(&output).unwrap().modified().unwrap();

    state.resume_file_queue(false).await.unwrap();
    let monitor = RunningMonitor::start(&state);
    let ready = Path::new(&b.input_dir).join("ready.md");
    std::fs::write(&ready, "# monitor ready").unwrap();
    wait_for_completed_task(&state, &ready).await;

    std::fs::rename(&from, &to).unwrap();
    state
        .send_runtime(RuntimeMessage::FilesystemEvent(directory_rename(
            &from, &to,
        )))
        .unwrap();
    std::fs::write(to.join("stale.md"), "# a different source for this path").unwrap();
    let unblocked = to.join("unblocked.md");
    std::fs::write(&unblocked, "# new file can still convert").unwrap();
    wait_for_completed_task(&state, &unblocked).await;
    assert!(state.storage.get_task(&old_task.id).unwrap().is_none());
    let stale_current = state.storage.get_task(&stale_task.id).unwrap().unwrap();
    assert_eq!(stale_current.status, JobStatus::Failed);
    assert!(stale_current.output_path.is_none());
    let contested_source = to.join("report.md");
    assert!(
        state
            .storage
            .find_by_source(&contested_source.to_string_lossy())
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read(&output).unwrap(), user_markdown);
    assert_eq!(std::fs::read(stale_output).unwrap(), user_markdown);
    assert_eq!(
        std::fs::metadata(&output).unwrap().modified().unwrap(),
        modified
    );

    monitor.stop().await;
    // A fresh scan with no rename state must still leave the file in place.
    scan(&state).await;
    assert!(
        state
            .storage
            .find_by_source(&contested_source.to_string_lossy())
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read(&output).unwrap(), user_markdown);
    assert_eq!(std::fs::read(stale_output).unwrap(), user_markdown);

    let backup = output.with_file_name("report-user.md");
    std::fs::rename(&output, &backup).unwrap();
    scan(&state).await;
    wait_for_completed_task(&state, &contested_source).await;
    assert_eq!(
        std::fs::read_to_string(output).unwrap(),
        "# source document"
    );
    assert_eq!(std::fs::read(backup).unwrap(), user_markdown);
}

fn seed_generated_output(
    state: &AppState,
    profile: &WatchProfile,
    relative: &str,
    with_asset: bool,
) -> TaskRecord {
    let source = Path::new(&profile.input_dir).join(relative);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "source document for the migration test").unwrap();
    let source = dunce::canonicalize(source).unwrap();
    let output = output_path(profile, &source).unwrap();
    let metadata = std::fs::metadata(&source).unwrap();
    let engine = if is_pdf(&source) {
        ConversionEngine::Mineru
    } else {
        ConversionEngine::Anytomd
    };
    let task = state
        .storage
        .prepare_task(
            profile,
            &source,
            source.strip_prefix(&profile.input_dir).unwrap(),
            &sha256_file(&source).unwrap(),
            metadata.len(),
            metadata
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            engine,
            &output,
            false,
        )
        .unwrap()
        .unwrap();
    let assets = if with_asset {
        vec![crate::converter::ConversionAsset {
            relative_path: "images/chart.png".into(),
            bytes: b"original asset".to_vec(),
        }]
    } else {
        Vec::new()
    };
    let markdown = if with_asset {
        "# Copied result\n\n![Chart](images/chart.png)"
    } else {
        "# Copied result"
    };
    let written = write_artifact(
        profile,
        &task,
        crate::converter::ConversionArtifact {
            markdown: markdown.into(),
            assets,
            warnings: Vec::new(),
        },
    )
    .unwrap();
    state
        .storage
        .set_output_hash(&task.id, &sha256_file(&written).unwrap())
        .unwrap();
    state
        .storage
        .set_status(&task.id, JobStatus::Completed, None)
        .unwrap();
    state.storage.get_task(&task.id).unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_output_directory_reuses_verified_copies_and_only_reconverts_failures() {
    let (root, state, a, b) = fixture().await;
    let old_root = Path::new(&a.output_dir);
    let new_root = root.path().join("new-output");
    std::fs::create_dir_all(&new_root).unwrap();
    let new_root = dunce::canonicalize(new_root).unwrap();
    let good = seed_generated_output(&state, &a, "nested/good.pdf", true);
    let copied_markdown = seed_completed(&state, &a, "notes.md");
    let missing = seed_generated_output(&state, &a, "missing.txt", false);
    let bad_markdown = seed_generated_output(&state, &a, "bad-markdown.txt", false);
    let missing_asset = seed_generated_output(&state, &a, "missing-asset.txt", true);
    let bad_asset = seed_generated_output(&state, &a, "bad-asset.txt", true);
    let changed_source = seed_generated_output(&state, &a, "changed.txt", false);
    let changed_path = Path::new(&changed_source.source_path);
    let original_modified = std::fs::metadata(changed_path).unwrap().modified().unwrap();
    let mut source_bytes = std::fs::read(changed_path).unwrap();
    source_bytes[0] = b'S';
    std::fs::write(changed_path, &source_bytes).unwrap();
    std::fs::File::options()
        .write(true)
        .open(changed_path)
        .unwrap()
        .set_modified(original_modified)
        .unwrap();

    let copied_output = |task: &TaskRecord| {
        let old = Path::new(task.output_path.as_ref().unwrap());
        new_root.join(old.strip_prefix(old_root).unwrap())
    };
    for task in [
        &good,
        &copied_markdown,
        &bad_markdown,
        &missing_asset,
        &bad_asset,
        &changed_source,
    ] {
        let old = Path::new(task.output_path.as_ref().unwrap());
        let new = copied_output(task);
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::copy(old, &new).unwrap();
    }
    let good_output = copied_output(&good);
    let good_asset = new_root.join("nested/good.assets/images/chart.png");
    std::fs::create_dir_all(good_asset.parent().unwrap()).unwrap();
    std::fs::copy(
        old_root.join("nested/good.assets/images/chart.png"),
        &good_asset,
    )
    .unwrap();
    let corrupted_asset = new_root.join("bad-asset.assets/images/chart.png");
    std::fs::create_dir_all(corrupted_asset.parent().unwrap()).unwrap();
    std::fs::write(&corrupted_asset, b"modified asset").unwrap();
    let corrupt_markdown_path = copied_output(&bad_markdown);
    let corrupt_markdown = std::fs::read_to_string(&corrupt_markdown_path)
        .unwrap()
        .replace("# Copied result", "# Corrupted body");
    std::fs::write(&corrupt_markdown_path, corrupt_markdown).unwrap();

    let add_tag = |task: &TaskRecord| {
        let old = Path::new(task.output_path.as_ref().unwrap());
        let job = state
            .storage
            .put_tag_job(
                &a.id,
                old,
                old.strip_prefix(old_root).unwrap(),
                "schema",
                crate::models::TagJobStatus::Queued,
                false,
            )
            .unwrap();
        state
            .storage
            .complete_tag_job(
                &job.id,
                &sha256_file(old).unwrap(),
                "[\"Invoices\"]",
                10,
                20,
                1,
                30,
                40,
            )
            .unwrap();
        state.storage.get_tag_job(&job.id).unwrap().unwrap()
    };
    let kept_tag = add_tag(&good);
    let discarded_tag = add_tag(&bad_markdown);
    let copied_bytes = std::fs::read(&good_output).unwrap();
    let copied_modified = std::fs::metadata(&good_output).unwrap().modified().unwrap();
    let asset_modified = std::fs::metadata(&good_asset).unwrap().modified().unwrap();

    let mut settings = state.settings.read().await.clone();
    settings.profiles[0].output_dir = new_root.to_string_lossy().into_owned();
    settings.enabled_extensions = vec!["txt".into(), "md".into(), "pdf".into()];
    let old_control = state.profile_control(&a.id).unwrap();
    let writer = old_control.write_permit().await.unwrap();
    let saving = tokio::spawn({
        let state = state.clone();
        let ids = [a.id.clone(), b.id.clone()];
        async move { crate::commands::save_settings_core(&state, settings, &ids).await }
    });
    tokio::time::timeout(Duration::from_secs(5), old_control.cancelled())
        .await
        .unwrap();
    assert_eq!(
        state.storage.load_settings().unwrap().profiles[0].output_dir,
        a.output_dir
    );
    drop(writer);
    let (saved, _, _, _) = saving.await.unwrap().unwrap();
    assert_eq!(Path::new(&saved.profiles[0].output_dir), new_root);
    assert!(
        state
            .profile_control(&a.id)
            .unwrap()
            .write_permit()
            .await
            .is_ok()
    );

    let failed_validation = [
        &missing,
        &bad_markdown,
        &missing_asset,
        &bad_asset,
        &changed_source,
    ];
    for task in failed_validation {
        let current = state.storage.get_task(&task.id).unwrap().unwrap();
        assert_eq!(current.status, JobStatus::Queued, "{}", task.relative_path);
        assert_eq!(
            current.output_path.as_deref().map(Path::new),
            Some(copied_output(task).as_path())
        );
    }
    for task in [&good, &copied_markdown] {
        let current = state.storage.get_task(&task.id).unwrap().unwrap();
        assert_eq!(current.status, JobStatus::Completed);
        assert_eq!(current.engine, task.engine);
        assert_eq!(current.updated_at, task.updated_at);
        assert_eq!(
            current.output_path.as_deref().map(Path::new),
            Some(copied_output(task).as_path())
        );
    }
    let tag = state.storage.get_tag_job(&kept_tag.id).unwrap().unwrap();
    assert_eq!(Path::new(&tag.markdown_path), good_output);
    assert_eq!(Path::new(&tag.relative_path), Path::new("nested/good.md"));
    assert_eq!(tag.status, kept_tag.status);
    assert_eq!(tag.result_json, kept_tag.result_json);
    assert_eq!(tag.content_hash, kept_tag.content_hash);
    assert_eq!(tag.api_calls, kept_tag.api_calls);
    assert!(
        state
            .storage
            .get_tag_job(&discarded_tag.id)
            .unwrap()
            .is_none()
    );

    let restarted = AppState::new(root.path().join("data")).unwrap();
    restarted.resume_file_queue(false).await.unwrap();
    let monitor = RunningMonitor::start(&restarted);
    for task in failed_validation {
        let current = wait_for_completed_task(&restarted, Path::new(&task.source_path)).await;
        assert_eq!(current.id, task.id);
        assert!(
            !std::fs::read_to_string(copied_output(task))
                .unwrap()
                .contains("# Copied result")
        );
        assert!(
            std::fs::read_to_string(task.output_path.as_ref().unwrap())
                .unwrap()
                .contains("# Copied result")
        );
    }
    monitor.stop().await;
    assert_eq!(std::fs::read(&good_output).unwrap(), copied_bytes);
    assert_eq!(
        std::fs::metadata(&good_output).unwrap().modified().unwrap(),
        copied_modified
    );
    assert_eq!(std::fs::read(&good_asset).unwrap(), b"original asset");
    assert_eq!(
        std::fs::metadata(&good_asset).unwrap().modified().unwrap(),
        asset_modified
    );
    assert_eq!(
        restarted
            .storage
            .get_task(&good.id)
            .unwrap()
            .unwrap()
            .updated_at,
        good.updated_at
    );
    assert_eq!(
        std::fs::read_to_string(copied_output(&copied_markdown)).unwrap(),
        "# preserved conversion and user edits"
    );
    assert_eq!(
        restarted
            .storage
            .get_tag_job(&kept_tag.id)
            .unwrap()
            .unwrap()
            .result_json,
        kept_tag.result_json
    );
}

#[tokio::test]
async fn output_directory_change_verifies_db_hash_legacy_frontmatter_and_safe_fallback() {
    let (root, state, a, b) = fixture().await;
    let db_verified = seed_generated_output(&state, &a, "db-verified.txt", false);
    let tagged_verified = seed_generated_output(&state, &a, "tagged-verified.txt", false);
    let tampered_new = seed_generated_output(&state, &a, "tampered-new.txt", false);
    let null_hash_new = seed_generated_output(&state, &a, "null-hash.txt", false);
    let legacy_verified = seed_generated_output(&state, &a, "legacy-verified.txt", false);
    let fallback_reconvert = seed_generated_output(&state, &a, "fallback-reconvert.txt", false);

    // Classified new minimal `.md`: `cpah_categories` changes the file hash from `tasks.output_hash`
    // to `tag_jobs.content_hash`, so relocation must still reuse it via `tagged_hash`.
    let tagged_output = PathBuf::from(tagged_verified.output_path.as_ref().unwrap());
    let tagged_bytes = crate::tagging::merge_cpah_categories(
        &std::fs::read(&tagged_output).unwrap(),
        &["Invoices".to_string()],
    )
    .unwrap();
    std::fs::write(&tagged_output, &tagged_bytes).unwrap();
    let tag_job = state
        .storage
        .put_tag_job(
            &a.id,
            &tagged_output,
            Path::new("tagged-verified.md"),
            "schema",
            crate::models::TagJobStatus::Queued,
            false,
        )
        .unwrap();
    state
        .storage
        .complete_tag_job(
            &tag_job.id,
            &sha256_file(&tagged_output).unwrap(),
            "[\"Invoices\"]",
            10,
            20,
            1,
            30,
            40,
        )
        .unwrap();

    // Negative case 1: old dir unavailable + DB has matching source_hash + stale/tampered new `.md`
    // carrying the same `source:` must NOT be reused silently.
    let tampered_output = PathBuf::from(tampered_new.output_path.as_ref().unwrap());
    std::fs::write(
        &tampered_output,
        format!(
            "---\nsource: \"{}\"\n---\n\n# Stale or tampered body\n",
            tampered_new.relative_path
        ),
    )
    .unwrap();

    // Negative case 2: non-string `source_sha256: null` must never fall back to the absent-key path,
    // even if `tasks.output_hash` matches the file on disk.
    let null_hash_output = PathBuf::from(null_hash_new.output_path.as_ref().unwrap());
    std::fs::write(
        &null_hash_output,
        format!(
            "---\nsource: \"{}\"\nsource_sha256: null\n---\n\n# Null hash frontmatter\n",
            null_hash_new.relative_path
        ),
    )
    .unwrap();
    state
        .storage
        .set_output_hash(&null_hash_new.id, &sha256_file(&null_hash_output).unwrap())
        .unwrap();

    // Legacy markdown retains `source_sha256` even when DB lacks `source_hash`.
    let legacy_output = PathBuf::from(legacy_verified.output_path.as_ref().unwrap());
    let legacy_hash = legacy_verified.source_hash.as_ref().unwrap();
    std::fs::write(
        &legacy_output,
        format!(
            "---\nsource: \"{}\"\nsource_sha256: \"{legacy_hash}\"\nconverter: anytomd\nwarnings: []\n---\n\n# Legacy result\n",
            legacy_verified.relative_path
        ),
    )
    .unwrap();

    // Clear DB source_hash for legacy frontmatter and safe fallback cases.
    let connection = rusqlite::Connection::open(root.path().join("data/converter.db")).unwrap();
    for id in [&legacy_verified.id, &fallback_reconvert.id] {
        connection
            .execute(
                "UPDATE tasks SET source_hash=NULL, source_size=NULL, source_modified_ms=NULL WHERE id=?1",
                [id],
            )
            .unwrap();
    }
    drop(connection);

    let new_root = root.path().join("relocated-output");
    std::fs::rename(&a.output_dir, &new_root).unwrap();
    let canonical_new_root = dunce::canonicalize(&new_root).unwrap();

    let mut settings = state.settings.read().await.clone();
    settings.profiles[0].output_dir = new_root.to_string_lossy().into_owned();
    settings.enabled_extensions = vec!["txt".into()];
    crate::commands::save_settings_core(&state, settings, &[a.id, b.id])
        .await
        .unwrap();

    // Positive 1: DB has matching source_hash + matching output_hash + new minimal `.md` => reused.
    let migrated_db = state.storage.get_task(&db_verified.id).unwrap().unwrap();
    assert_eq!(migrated_db.status, JobStatus::Completed);
    assert_eq!(migrated_db.source_hash, db_verified.source_hash);
    assert_eq!(migrated_db.output_hash, db_verified.output_hash);
    assert_eq!(
        migrated_db.output_path.as_deref().map(Path::new),
        Some(canonical_new_root.join("db-verified.md").as_path())
    );
    assert_eq!(migrated_db.updated_at, db_verified.updated_at);

    // Positive 2: DB has matching source_hash + classified `.md` matching `tagged_hash` => reused.
    let migrated_tagged = state
        .storage
        .get_task(&tagged_verified.id)
        .unwrap()
        .unwrap();
    assert_eq!(migrated_tagged.status, JobStatus::Completed);
    assert_eq!(
        migrated_tagged.output_path.as_deref().map(Path::new),
        Some(canonical_new_root.join("tagged-verified.md").as_path())
    );

    // Negative 1: Stale/tampered new `.md` with matching `source:` => safely requeued.
    let migrated_tampered = state.storage.get_task(&tampered_new.id).unwrap().unwrap();
    assert_eq!(migrated_tampered.status, JobStatus::Queued);
    assert!(migrated_tampered.output_hash.is_none());

    // Negative 2: Non-string `source_sha256: null` => safely requeued without bypass.
    let migrated_null_hash = state.storage.get_task(&null_hash_new.id).unwrap().unwrap();
    assert_eq!(migrated_null_hash.status, JobStatus::Queued);
    assert!(migrated_null_hash.output_hash.is_none());

    // Positive 3: DB lacks source_hash + legacy `.md` has matching `source_sha256` => reused.
    let migrated_legacy = state
        .storage
        .get_task(&legacy_verified.id)
        .unwrap()
        .unwrap();
    assert_eq!(migrated_legacy.status, JobStatus::Completed);
    assert_eq!(migrated_legacy.source_hash, legacy_verified.source_hash);
    assert_eq!(migrated_legacy.source_size, legacy_verified.source_size);
    assert_eq!(
        migrated_legacy.source_modified_ms,
        legacy_verified.source_modified_ms
    );
    assert_eq!(
        migrated_legacy.output_path.as_deref().map(Path::new),
        Some(canonical_new_root.join("legacy-verified.md").as_path())
    );
    assert_eq!(migrated_legacy.updated_at, legacy_verified.updated_at);

    // Negative 3: DB lacks source_hash + old output unavailable + new `.md` has no `source_sha256` => safe reconvert.
    let migrated_fallback = state
        .storage
        .get_task(&fallback_reconvert.id)
        .unwrap()
        .unwrap();
    assert_eq!(migrated_fallback.status, JobStatus::Queued);
    assert_eq!(
        migrated_fallback.output_path.as_deref().map(Path::new),
        Some(canonical_new_root.join("fallback-reconvert.md").as_path())
    );
}

#[tokio::test]
async fn failed_output_directory_save_rolls_back_records_and_restores_runtime_control() {
    let (root, state, a, b) = fixture().await;
    let task = seed_completed(&state, &a, "notes.md");
    let tag = state
        .storage
        .put_tag_job(
            &a.id,
            Path::new(task.output_path.as_ref().unwrap()),
            Path::new("notes.md"),
            "schema",
            crate::models::TagJobStatus::Reading,
            false,
        )
        .unwrap();
    let new_root = root.path().join("new-output");
    std::fs::create_dir_all(&new_root).unwrap();
    std::fs::copy(
        task.output_path.as_ref().unwrap(),
        new_root.join("notes.md"),
    )
    .unwrap();
    std::fs::create_dir(root.path().join("data/settings.backup.json")).unwrap();
    let mut settings = state.settings.read().await.clone();
    settings.profiles[0].output_dir = new_root.to_string_lossy().into_owned();
    let old_control = state.profile_control(&a.id).unwrap();
    assert!(
        crate::commands::save_settings_core(&state, settings, &[a.id.clone(), b.id])
            .await
            .is_err()
    );
    assert!(old_control.is_cancelled());
    assert!(
        state
            .profile_control(&a.id)
            .unwrap()
            .write_permit()
            .await
            .is_ok()
    );
    assert_eq!(
        state.settings.read().await.profiles[0].output_dir,
        a.output_dir
    );
    assert_eq!(
        state.storage.load_settings().unwrap().profiles[0].output_dir,
        a.output_dir
    );
    let current = state.storage.get_task(&task.id).unwrap().unwrap();
    assert_eq!(current.output_path, task.output_path);
    assert_eq!(current.status, JobStatus::Completed);
    let resumed = state.storage.get_tag_job(&tag.id).unwrap().unwrap();
    assert_eq!(resumed.markdown_path, tag.markdown_path);
    assert_eq!(resumed.status, crate::models::TagJobStatus::Queued);
}

#[derive(Default)]
struct RecordingWatcher {
    watched: HashSet<PathBuf>,
    watch_calls: Vec<PathBuf>,
    unwatch_calls: Vec<PathBuf>,
    rejected: Option<PathBuf>,
    rejected_removal: Option<PathBuf>,
}

impl Watcher for RecordingWatcher {
    fn new<F: notify::EventHandler>(_handler: F, _config: notify::Config) -> notify::Result<Self> {
        Ok(Self::default())
    }

    fn watch(&mut self, path: &Path, _mode: RecursiveMode) -> notify::Result<()> {
        self.watch_calls.push(path.to_path_buf());
        if self.rejected.as_deref() == Some(path) {
            return Err(notify::Error::generic("simulated registration failure")
                .add_path(path.to_path_buf()));
        }
        self.watched.insert(path.to_path_buf());
        Ok(())
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.unwatch_calls.push(path.to_path_buf());
        if self.rejected_removal.as_deref() == Some(path) {
            return Err(
                notify::Error::generic("simulated removal failure").add_path(path.to_path_buf())
            );
        }
        self.watched.remove(path);
        Ok(())
    }

    fn kind() -> notify::WatcherKind {
        notify::WatcherKind::NullWatcher
    }
}

#[tokio::test]
async fn missing_source_does_not_block_other_profiles_in_either_order() {
    let (root, state, a, b) = fixture().await;
    std::fs::rename(&a.input_dir, root.path().join("A-relocated")).unwrap();
    for filename in ["a-first.md", "b-first.md"] {
        let source = Path::new(&b.input_dir).join(filename);
        std::fs::write(&source, "# B survives a missing A").unwrap();
        scan(&state).await;
        let task = wait_for_task(&state, &source).await;
        assert_eq!(task.profile_id, b.id);
        assert_eq!(task.status, JobStatus::Queued);
        assert_eq!(
            task.output_path,
            Some(
                Path::new(&b.output_dir)
                    .join(filename)
                    .to_string_lossy()
                    .into_owned()
            )
        );
        state.settings.write().await.profiles.reverse();
    }
}

#[tokio::test]
async fn unusable_output_does_not_block_other_profiles() {
    let (root, state, a, b) = fixture().await;
    std::fs::rename(&a.output_dir, root.path().join("A-output-relocated")).unwrap();
    std::fs::write(&a.output_dir, "not a directory").unwrap();
    let source = Path::new(&b.input_dir).join("healthy.md");
    std::fs::write(&source, "# healthy B").unwrap();
    scan(&state).await;
    assert_eq!(wait_for_task(&state, &source).await.profile_id, b.id);
}

#[tokio::test]
async fn watch_registration_failure_does_not_block_other_profiles_or_retries() {
    let (_root, state, a, b) = fixture().await;
    let mut watcher = RecordingWatcher {
        rejected: Some(PathBuf::from(&a.input_dir)),
        ..Default::default()
    };
    let mut roots = Vec::new();
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert_eq!(roots, vec![PathBuf::from(&b.input_dir)]);
    assert_eq!(
        watcher.watched,
        HashSet::from([PathBuf::from(&b.input_dir)])
    );

    watcher.rejected = None;
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert_eq!(
        watcher.watched,
        HashSet::from([PathBuf::from(&a.input_dir), PathBuf::from(&b.input_dir)])
    );
    assert_eq!(
        watcher
            .watch_calls
            .iter()
            .filter(|path| path.as_path() == Path::new(&b.input_dir))
            .count(),
        1
    );
    assert!(watcher.unwatch_calls.is_empty());
}

#[tokio::test]
async fn changing_one_source_preserves_the_other_watch_even_if_new_registration_fails() {
    let (root, state, a, b) = fixture().await;
    let mut watcher = RecordingWatcher::default();
    let mut roots = Vec::new();
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert_eq!(watcher.watch_calls.len(), 2);
    assert!(watcher.unwatch_calls.is_empty());

    let relocated = root.path().join("A-relocated");
    std::fs::rename(&a.input_dir, &relocated).unwrap();
    let relocated = dunce::canonicalize(relocated).unwrap();
    state.settings.write().await.profiles[0].input_dir = relocated.to_string_lossy().into_owned();
    watcher.rejected = Some(relocated.clone());
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert_eq!(roots, vec![PathBuf::from(&b.input_dir)]);
    assert_eq!(watcher.unwatch_calls, vec![PathBuf::from(&a.input_dir)]);

    watcher.rejected = None;
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert!(watcher.watched.contains(&relocated));
    assert_eq!(
        watcher
            .watch_calls
            .iter()
            .filter(|path| path.as_path() == Path::new(&b.input_dir))
            .count(),
        1
    );
}

#[tokio::test]
async fn failed_watch_removal_is_retried_without_interrupting_other_profiles() {
    let (_root, state, a, b) = fixture().await;
    let mut watcher = RecordingWatcher::default();
    let mut roots = Vec::new();
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    state.settings.write().await.profiles[0].enabled = false;
    watcher.rejected_removal = Some(PathBuf::from(&a.input_dir));
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert!(roots.contains(&PathBuf::from(&a.input_dir)));
    assert!(watcher.watched.contains(&PathBuf::from(&b.input_dir)));

    watcher.rejected_removal = None;
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert_eq!(roots, vec![PathBuf::from(&b.input_dir)]);
    assert_eq!(watcher.unwatch_calls, vec![PathBuf::from(&a.input_dir); 2]);
}

#[tokio::test]
async fn disabling_a_profile_and_stopping_monitoring_remove_their_watches() {
    let (_root, state, a, b) = fixture().await;
    let mut watcher = RecordingWatcher::default();
    let mut roots = Vec::new();
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    state.settings.write().await.profiles[0].enabled = false;
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert_eq!(roots, vec![PathBuf::from(&b.input_dir)]);
    assert_eq!(watcher.unwatch_calls, vec![PathBuf::from(&a.input_dir)]);

    state.settings.write().await.monitoring_paused = true;
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert!(watcher.watched.is_empty());
    assert!(roots.is_empty());
    state.settings.write().await.monitoring_paused = false;
    reload_watches(&state, &mut watcher, &mut roots)
        .await
        .unwrap();
    assert_eq!(
        watcher.watched,
        HashSet::from([PathBuf::from(&b.input_dir)])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_with_missing_source_discovers_other_existing_files() {
    let (root, _state, a, b) = fixture().await;
    std::fs::rename(&a.input_dir, root.path().join("A-relocated")).unwrap();
    let existing = Path::new(&b.input_dir).join("existing-before-restart.md");
    std::fs::write(&existing, "# existing B").unwrap();
    let restarted = AppState::new(root.path().join("data")).unwrap();
    let monitor = RunningMonitor::start(&restarted);
    assert_eq!(wait_for_task(&restarted, &existing).await.profile_id, b.id);

    let fresh = Path::new(&b.input_dir).join("new-after-restart.md");
    std::fs::write(&fresh, "# new B").unwrap();
    assert_eq!(wait_for_task(&restarted, &fresh).await.profile_id, b.id);
    monitor.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moving_and_reloading_one_source_keeps_other_files_discoverable() {
    let (root, state, a, b) = fixture().await;
    let seed = Path::new(&b.input_dir).join("seed.md");
    std::fs::write(&seed, "# seed B").unwrap();
    let monitor = RunningMonitor::start(&state);
    wait_for_task(&state, &seed).await;
    let relocated = root.path().join("A-relocated");
    std::fs::rename(&a.input_dir, &relocated).unwrap();
    state.send_runtime(RuntimeMessage::Reload).unwrap();
    let during_reload = Path::new(&b.input_dir).join("during-reload.md");
    std::fs::write(&during_reload, "# B during reload").unwrap();
    let task = wait_for_task(&state, &during_reload).await;
    assert_eq!(task.profile_id, b.id);
    assert_eq!(
        task.output_path,
        Some(
            Path::new(&b.output_dir)
                .join("during-reload.md")
                .to_string_lossy()
                .into_owned()
        )
    );

    state.settings.write().await.profiles[0].input_dir = dunce::canonicalize(&relocated)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    state.send_runtime(RuntimeMessage::Reload).unwrap();
    let a_after = dunce::canonicalize(&relocated).unwrap().join("a-after.md");
    std::fs::write(&a_after, "# relocated A").unwrap();
    assert_eq!(wait_for_task(&state, &a_after).await.profile_id, a.id);
    let b_after = Path::new(&b.input_dir).join("b-after.md");
    std::fs::write(&b_after, "# unchanged B").unwrap();
    assert_eq!(wait_for_task(&state, &b_after).await.profile_id, b.id);

    state.settings.write().await.paused = false;
    state.set_paused_flag(false);
    state.send_runtime(RuntimeMessage::ProcessQueued).unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if [&during_reload, &a_after, &b_after].iter().all(|source| {
                state
                    .storage
                    .find_by_source(&source.to_string_lossy())
                    .unwrap()
                    .is_some_and(|task| task.status == JobStatus::Completed)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(Path::new(&b.output_dir).join("during-reload.md")).unwrap(),
        b"# B during reload"
    );
    assert_eq!(
        std::fs::read(Path::new(&b.output_dir).join("b-after.md")).unwrap(),
        b"# unchanged B"
    );
    assert_eq!(
        std::fs::read(Path::new(&a.output_dir).join("a-after.md")).unwrap(),
        b"# relocated A"
    );
    monitor.stop().await;
}
