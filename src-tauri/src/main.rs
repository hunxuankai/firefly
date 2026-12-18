// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if firefly_core::client_source::maybe_run_console_title_worker() {
        return;
    }
    firefly_desktop_lib::run();
}
