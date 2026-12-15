#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    if let Some(exit_code) = cpah_docs_lib::maybe_run_portable_updater_helper() {
        std::process::exit(exit_code);
    }
    cpah_docs_lib::run();
}
