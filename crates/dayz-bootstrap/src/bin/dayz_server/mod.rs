mod action_manager;
mod cli;
mod dedicated;
mod door_storage;
mod field_rules;
mod input_window;
mod journal;
mod metrics_http;
mod observe;
mod stage4;
mod stage5;
mod vehicle_world;
mod transport;

#[cfg(test)]
mod tests;

use cli::{Mode, USAGE, parse};
use dayz_bootstrap::{
    alpha_inputs::AlphaInputs, alpha_mission::AlphaMission, owned_lifecycle::OwnedMissionLifecycle,
};
use journal::{emit, open_report};
use std::{
    error::Error,
    path::Path,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

pub(super) struct MissionGuard(pub Option<OwnedMissionLifecycle>);

impl Drop for MissionGuard {
    fn drop(&mut self) {
        if let Some(mission) = self.0.take() {
            let _ = mission.shutdown();
        }
    }
}

pub(super) fn current_base_build(version: &str) -> bool {
    version.split('.').take(3).eq(["1", "30", "164484"])
}

pub(super) fn mission(root: &Path) -> Result<OwnedMissionLifecycle, Box<dyn Error>> {
    let inputs = AlphaInputs::load_files(
        &root.join("dta/bin.pbo"),
        &root.join("dta/scripts.pbo"),
        &root.join("mpmissions/dayzOffline.chernarusplus/init.c"),
    )?;
    let mut mission = OwnedMissionLifecycle::new(AlphaMission::start(
        inputs,
        &root.join("addons/worlds_chernarusplus.pbo"),
    )?);
    if let Err(error) = mission.initialize(Default::default(), &AtomicBool::new(false)) {
        let _ = mission.shutdown();
        return Err(format!("controlled mission initialization: {error:?}").into());
    }
    if let Err(error) = mission.start() {
        let _ = mission.shutdown();
        return Err(format!("controlled mission start: {error:?}").into());
    }
    Ok(mission)
}

pub(super) fn ensure_steam_app_id_env() {
    if std::env::var_os("SteamAppId").is_none() {
        // Safety: `observe` initializes Steam GameServer synchronously on the
        // single main thread before any background worker threads exist.
        unsafe {
            std::env::set_var("SteamAppId", "221100");
        }
    }
    if std::env::var_os("SteamGameId").is_none() {
        unsafe {
            std::env::set_var("SteamGameId", "221100");
        }
    }
}

pub fn run() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mode = parse(&args)?;
    match mode {
        Mode::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Mode::Check(root) => {
            let mission = mission(&root)?;
            let started = mission.snapshot();
            let stopped = mission.shutdown();
            emit(&serde_json::json!({
                "mode": "offline_check",
                "mission": started,
                "stopped": stopped,
                "diagnostic_input_ready": false,
                "admission_ready": false,
                "server_ready": false
            }))?;
            Ok(())
        }
        Mode::Observe(root, seconds, query, report_path, steam_auth_enabled) => {
            // Reserve a fresh report before loading content or opening any socket.
            // Failure preserves an existing file; later failures preserve partial evidence.
            let mut report = open_report(report_path.as_deref())?;
            let mission = mission(&root)?;
            observe::observe(
                &root,
                mission,
                start + Duration::from_secs(seconds),
                &query,
                &mut report,
                steam_auth_enabled,
            )
        }
        Mode::ExportJson(storage_dir, out_json_path) => {
            dedicated::run_export_json(&storage_dir, &out_json_path)
        }
        Mode::ImportJson(in_json_path, storage_dir) => {
            dedicated::run_import_json(&in_json_path, &storage_dir)
        }
        Mode::ImportVanilla(vanilla_storage_dir, rust_storage_dir) => {
            dedicated::run_import_vanilla(&vanilla_storage_dir, &rust_storage_dir)
        }
        Mode::ExportVanilla(rust_storage_dir, vanilla_storage_dir) => {
            dedicated::run_export_vanilla(&rust_storage_dir, &vanilla_storage_dir)
        }
        Mode::Run(run_args) => dedicated::run_dedicated(run_args),
    }
}
