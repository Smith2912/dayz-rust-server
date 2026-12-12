//! Bounded pre-admission diagnostic and dedicated server entrypoint.
#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("dayz-server currently requires Windows");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
mod dayz_server;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match dayz_server::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dayz-server: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

// The action wire codec and resolver do not depend on the Windows transport.
#[cfg(all(test, not(windows)))]
#[allow(dead_code)]
#[path = "dayz_server/action_manager.rs"]
mod action_manager;

#[cfg(all(test, not(windows)))]
#[path = "dayz_server/field_rules.rs"]
mod field_rules;

#[cfg(all(test, not(windows)))]
#[path = "dayz_server/vehicle_world.rs"]
mod vehicle_world;

#[cfg(all(test, not(windows)))]
#[path = "dayz_server/door_storage.rs"]
mod door_storage;

#[cfg(all(test, not(windows)))]
#[path = "dayz_server/input_window.rs"]
mod input_window;

#[cfg(all(test, not(windows)))]
#[allow(dead_code)]
#[path = "dayz_server/cli.rs"]
mod cli;
