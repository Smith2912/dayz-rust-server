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
