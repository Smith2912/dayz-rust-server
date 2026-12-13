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
