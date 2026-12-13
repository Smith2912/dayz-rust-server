//! Bounded pre-admission diagnostic and dedicated server entrypoint.
#[cfg(not(any(windows, target_os = "linux")))]
fn main() -> std::process::ExitCode {
    eprintln!("dayz-server currently requires Windows or Linux");
    std::process::ExitCode::FAILURE
}

#[cfg(any(windows, target_os = "linux"))]
mod dayz_server;

#[cfg(any(windows, target_os = "linux"))]
fn main() -> std::process::ExitCode {
    match dayz_server::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dayz-server: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

// Test the portable modules separately where the dedicated runtime is unavailable.
#[cfg(all(test, not(any(windows, target_os = "linux"))))]
#[allow(dead_code)]
#[path = "dayz_server/action_manager.rs"]
mod action_manager;

#[cfg(all(test, not(any(windows, target_os = "linux"))))]
#[path = "dayz_server/field_rules.rs"]
mod field_rules;

#[cfg(all(test, not(any(windows, target_os = "linux"))))]
#[path = "dayz_server/vehicle_world.rs"]
mod vehicle_world;

#[cfg(all(test, not(any(windows, target_os = "linux"))))]
#[path = "dayz_server/door_storage.rs"]
mod door_storage;

#[cfg(all(test, not(any(windows, target_os = "linux"))))]
#[path = "dayz_server/input_window.rs"]
mod input_window;

#[cfg(all(test, not(any(windows, target_os = "linux"))))]
#[allow(dead_code)]
#[path = "dayz_server/cli.rs"]
mod cli;
