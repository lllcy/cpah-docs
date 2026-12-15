mod atomic_file;
mod commands;
mod converter;
mod decision_model;
mod diagnostics;
mod file_actions;
mod file_browser;
mod fs_guard;
mod index_runtime;
mod knowledge_index;
mod local_conversion;
mod locale;
mod logging;
mod mineru;
mod models;
mod pdf_split;
mod priority_queue;
mod qpdf;
mod runtime;
mod state;
mod storage;
mod tag_runtime;
mod tagging;
mod updater;

use commands::{
    apply_tagging_config, cancel_update_download, check_for_updates, classify_profile_file,
    convert_profile_file, download_update, get_dashboard, get_diagnostic_report,
    get_project_license, get_tag_jobs, get_third_party_licenses, install_downloaded_update,
    list_profile_files, open_managed_path, open_mineru_token_page, open_update_download_page,
    open_verified_update_folder, preview_tagging_change, remove_profile, rescan_all_profiles,
    retry_failed_tasks, retry_tag_job, retry_tag_jobs, retry_task, run_health_check,
    save_agent_settings, save_settings, search_profile_files, set_classification_paused,
    set_mineru_token, set_monitoring_paused, set_paused, set_ui_language, set_update_channel,
    skip_update_version, test_agent_connection,
};
use state::AppState;
use tauri::Manager;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{TrayIconBuilder, TrayIconEvent};
use updater::UpdateManager;

#[cfg(windows)]
pub fn maybe_run_portable_updater_helper() -> Option<i32> {
    updater::installer::maybe_run_portable_updater_helper()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    // Register first, so secondary launches exit before any runtime opens the
    // shared task database or starts directory watching.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        show_main_window(app);
    }));

    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            state::migrate_legacy_data_dir(&data_dir)?;
            logging::initialize(&data_dir)?;
            let state = AppState::new(data_dir)?;
            let language = state.language();
            runtime::start(state.clone())?;
            tag_runtime::start(state.clone())?;
            index_runtime::start(state.clone())?;
            app.manage(state);
            app.manage(UpdateManager::new());

            let show = MenuItem::with_id(
                app,
                "show",
                language.text("显示主窗口", "Show window"),
                true,
                None::<&str>,
            )?;
            let quit = MenuItem::with_id(
                app,
                "quit",
                language.text("退出", "Quit"),
                true,
                None::<&str>,
            )?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            app.manage(locale::TrayMenu { show, quit });
            let mut tray = TrayIconBuilder::new()
                .menu(&menu)
                .show_menu_on_left_click(cfg!(target_os = "macos"))
                .tooltip("CPAH Docs")
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => show_main_window(app),
                    "quit" => {
                        let app_handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Some(state) = app_handle.try_state::<AppState>() {
                                state
                                    .shutdown_and_wait(std::time::Duration::from_secs(5))
                                    .await;
                            }
                            app_handle.exit(0);
                        });
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(event, TrayIconEvent::DoubleClick { .. }) {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon().cloned() {
                tray = tray.icon(icon);
            }
            tray.build(app)?;
            #[cfg(windows)]
            {
                updater::installer::signal_new_app_ready_if_requested();
                let _ = updater::installer::consume_pending_helper_statuses();
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_dashboard,
            set_ui_language,
            list_profile_files,
            convert_profile_file,
            classify_profile_file,
            search_profile_files,
            run_health_check,
            get_diagnostic_report,
            get_project_license,
            get_third_party_licenses,
            rescan_all_profiles,
            retry_failed_tasks,
            open_managed_path,
            open_mineru_token_page,
            save_settings,
            remove_profile,
            set_mineru_token,
            set_paused,
            set_monitoring_paused,
            set_classification_paused,
            retry_task,
            save_agent_settings,
            test_agent_connection,
            preview_tagging_change,
            apply_tagging_config,
            get_tag_jobs,
            retry_tag_job,
            retry_tag_jobs,
            check_for_updates,
            download_update,
            cancel_update_download,
            install_downloaded_update,
            set_update_channel,
            skip_update_version,
            open_update_download_page,
            open_verified_update_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running CPAH Docs");
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}
