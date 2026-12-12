//! Cross-platform mod discovery, symlink-aware PBO/bikey scanning, and clean-room
//! PBO `.c` script & `#include` header extraction (`3_Game` -> `4_World` -> `5_Mission`).
//!
//! Shared between the Windows `dayz-server` runtime (`stage4.rs`) and cross-platform
//! Linux/Windows integration tests (`tests/modded_loopback_e2e.rs`).

use dayz_config::beta_config::DedicatedServerConfig;
use dayz_enforce::script_vm::{
    CompiledScriptProgram, EnforceVmRuntime, ModParamValue, ModRpcRouter, ModScriptSource,
    VmExecContext,
};
use dayz_pbo::{
    Archive, BikeyAllowlist, BikeyMetadata, LoadedModKind, LoadedModSummary, MAX_BIKEY_FILE_BYTES,
    PboCatalog, PboManifestEntry, PboManifestMessage, PboScanConfig, PboVerificationEngine,
    PboVerificationPolicy, SignatureVerificationLevel, bohemia_crc32, deterministic_entry_id,
    normalize_pbo_name,
    session_verifier::{
        ChallengeFraming, PboSessionVerifierConfig, SigVerMode, load_server_keys_allowlist,
    },
};
use dayz_world::replication_wire::merge_mission_addons;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub const DEFAULT_MAX_SCRIPT_FILE_BYTES: usize = 512 * 1024;
pub const DEFAULT_MAX_TOTAL_SCRIPT_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_MAX_SCRIPT_FILES: usize = 2_048;
pub const DEFAULT_MAX_LOOSE_DIR_DEPTH: usize = 12;
const PBO_METHOD_CPRS: u32 = 0x4370_7273;

/// Deterministic DayZ Enforce script compilation layer order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScriptLayer {
    Core = 0,
    Game = 1,
    World = 2,
    Mission = 3,
    Other = 4,
}

/// Classifies a normalized virtual script path into its DayZ compilation layer
/// (`1_Core`/`2_GameLib` -> `3_Game` -> `4_World` -> `5_Mission` -> `Other`).
pub fn classify_script_layer(virtual_path: &str) -> ScriptLayer {
    for seg in virtual_path.split(['/', '\\']) {
        if seg.eq_ignore_ascii_case("1_core") || seg.eq_ignore_ascii_case("2_gamelib") {
            return ScriptLayer::Core;
        }
        if seg.eq_ignore_ascii_case("3_game") {
            return ScriptLayer::Game;
        }
        if seg.eq_ignore_ascii_case("4_world") {
            return ScriptLayer::World;
        }
        if seg.eq_ignore_ascii_case("5_mission") {
            return ScriptLayer::Mission;
        }
    }
    ScriptLayer::Other
}

/// Strict safety limits bounding PBO and loose-file script extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptExtractLimits {
    pub max_file_bytes: usize,
    pub max_total_bytes: usize,
    pub max_files: usize,
    pub max_loose_depth: usize,
}

impl Default for ScriptExtractLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_SCRIPT_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_SCRIPT_BYTES,
            max_files: DEFAULT_MAX_SCRIPT_FILES,
            max_loose_depth: DEFAULT_MAX_LOOSE_DIR_DEPTH,
        }
    }
}

/// One extracted Enforce `.c` script unit in deterministic compilation order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedScriptFile {
    pub mod_name: String,
    pub mod_order: usize,
    pub source_pbo: Option<String>,
    pub virtual_path: String,
    pub layer: ScriptLayer,
    pub is_loose_override: bool,
    pub source: String,
}

/// Aggregated scripts and `#include` headers extracted from mod PBOs and (optionally) loose files.
#[derive(Debug, Clone, Default)]
pub struct ExtractedModScripts {
    pub scripts: Vec<ExtractedScriptFile>,
    pub includes: HashMap<String, String>,
    pub pbo_files_scanned: usize,
    pub loose_files_loaded: usize,
    pub skipped_files: usize,
    pub total_bytes: usize,
}

impl ExtractedModScripts {
    /// Converts extracted `.c` scripts into ordered [`ModScriptSource`] units for Enforce VM compilation.
    pub fn to_mod_script_sources(&self) -> Vec<ModScriptSource> {
        self.scripts
            .iter()
            .map(|f| ModScriptSource::new(format!("{}:{}", f.mod_name, f.virtual_path), &f.source))
            .collect()
    }

    /// Returns `true` if at least one `.c` script was extracted for a mod matching `name_hint`.
    pub fn has_scripts_for_mod(&self, name_hint: &str) -> bool {
        let needle = name_hint.trim().trim_start_matches('@');
        self.scripts.iter().any(|s| {
            let trimmed = s.mod_name.trim().trim_start_matches('@');
            trimmed.eq_ignore_ascii_case(needle)
                || trimmed
                    .to_ascii_lowercase()
                    .contains(&needle.to_ascii_lowercase())
        })
    }

    /// Sorts scripts deterministically by `(layer, mod_order, lowercase_virtual_path)`.
    pub fn sort_deterministic(&mut self) {
        self.scripts.sort_by(|a, b| {
            a.layer
                .cmp(&b.layer)
                .then_with(|| a.mod_order.cmp(&b.mod_order))
                .then_with(|| {
                    a.virtual_path
                        .to_ascii_lowercase()
                        .cmp(&b.virtual_path.to_ascii_lowercase())
                })
        });
    }

    fn insert_or_override_script(&mut self, file: ExtractedScriptFile) {
        let key = file.virtual_path.to_ascii_lowercase();
        if let Some(existing) = self
            .scripts
            .iter_mut()
            .find(|s| s.virtual_path.to_ascii_lowercase() == key)
        {
            *existing = file;
        } else {
            self.scripts.push(file);
        }
    }

    fn insert_include_variants(&mut self, virtual_path: &str, member_path: &str, source: &str) {
        let fwd = normalize_virtual_path(virtual_path);
        if fwd.is_empty() {
            return;
        }
        let back = fwd.replace('/', "\\");
        self.includes.insert(fwd.clone(), source.to_owned());
        self.includes.insert(back, source.to_owned());

        let mem_fwd = normalize_virtual_path(member_path);
        if !mem_fwd.is_empty() && !mem_fwd.eq_ignore_ascii_case(&fwd) {
            self.includes
                .entry(mem_fwd.clone())
                .or_insert_with(|| source.to_owned());
            let mem_back = mem_fwd.replace('/', "\\");
            self.includes
                .entry(mem_back)
                .or_insert_with(|| source.to_owned());
        }
    }
}

/// Complete cross-platform mod + PBO verification scan output.
#[derive(Debug, Clone)]
pub struct ModEnvironmentScan {
    pub engine: Option<PboVerificationEngine>,
    pub config: PboSessionVerifierConfig,
    pub mods_loaded: Vec<String>,
    pub client_cfg_patches_addons: Vec<String>,
    pub loaded_mods: Vec<LoadedModSummary>,
    pub loaded_mods_meta: Vec<(String, Option<i64>)>,
    pub client_mods_meta: Vec<(String, Option<i64>)>,
    pub resolved_client_mod_paths: Vec<PathBuf>,
    pub resolved_server_mod_paths: Vec<PathBuf>,
}

impl ModEnvironmentScan {
    /// Constructs an empty scan configuration when no `server_root` directory is configured.
    pub fn empty(sig_ver: u32) -> Self {
        Self {
            engine: None,
            config: PboSessionVerifierConfig {
                mode: SigVerMode::from_verify_signatures(sig_ver).unwrap_or(SigVerMode::Strict),
                framing: ChallengeFraming::StructuredEnfusion,
                require_client_gproj_hash: sig_ver > 0,
                enforce_transfer_id: sig_ver > 0,
                ..Default::default()
            },
            mods_loaded: Vec::new(),
            client_cfg_patches_addons: Vec::new(),
            loaded_mods: Vec::new(),
            loaded_mods_meta: Vec::new(),
            client_mods_meta: Vec::new(),
            resolved_client_mod_paths: Vec::new(),
            resolved_server_mod_paths: Vec::new(),
        }
    }
}

/// Resolves `-mod=` / `-serverMod=` entries against `server_root`, normalizing cross-platform
/// relative path separators and falling back to `<server_root>/!Workshop/<mod>` when present.
pub fn resolve_mod_paths(server_root: &Path, entries: &[String]) -> Vec<PathBuf> {
    // The catalog joins relative paths to the root. Avoid joining a relative
    // server root twice, including for Workshop fallback paths.
    let absolute_root = std::path::absolute(server_root);
    let server_root = absolute_root.as_deref().unwrap_or(server_root);
    let mut out = Vec::new();
    for entry in entries {
        for raw in entry.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let candidate = normalize_mod_path_arg(raw);
            if candidate.is_absolute() {
                out.push(candidate);
                continue;
            }
            let direct = server_root.join(&candidate);
            if fs::metadata(&direct).is_ok_and(|m| m.is_dir()) {
                out.push(direct);
                continue;
            }
            let workshop = server_root.join("!Workshop").join(&candidate);
            if fs::metadata(&workshop).is_ok_and(|m| m.is_dir()) {
                out.push(workshop);
                continue;
            }
            out.push(direct);
        }
    }
    out
}

fn normalize_mod_path_arg(raw: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(raw)
    }
    #[cfg(not(windows))]
    {
        if raw.starts_with('/') {
            PathBuf::from(raw)
        } else {
            PathBuf::from(raw.replace('\\', "/"))
        }
    }
}

/// Scans `server_root`, `-mod=`, and `-serverMod=` directories (following symlinked Workshop mod
/// directories and symlinked `.bikey` files) to build the fail-closed [`PboVerificationEngine`]
/// and mod metadata used by both `dayz-server` and cross-platform tests.
pub fn scan_server_mods(
    server_root: &Path,
    sig_ver: u32,
    client_mods: &[String],
    server_mods: &[String],
) -> ModEnvironmentScan {
    let mode = SigVerMode::from_verify_signatures(sig_ver).unwrap_or(SigVerMode::Strict);
    let expected_gproj_hash = fs::read(server_root.join("dayz.gproj"))
        .ok()
        .map(|bytes| bohemia_crc32(&bytes));
    let config = PboSessionVerifierConfig {
        mode,
        framing: ChallengeFraming::StructuredEnfusion,
        expected_gproj_hash,
        require_client_gproj_hash: sig_ver > 0,
        min_bisign_version: 2,
        verify_rsa_signatures: sig_ver > 0,
        enforce_transfer_id: sig_ver > 0,
        ..Default::default()
    };

    let client_paths = resolve_mod_paths(server_root, client_mods);
    let server_paths = resolve_mod_paths(server_root, server_mods);
    let scan_config = PboScanConfig {
        follow_symlinks: true,
        ..PboScanConfig::default()
    };

    let (
        catalog_opt,
        mut allowed_bikeys,
        mods_loaded,
        client_cfg_patches_addons,
        loaded_mods,
        loaded_mods_meta,
        client_mods_meta,
    ) = match PboCatalog::scan_server_root_with_mods_config(
        server_root,
        &client_paths,
        &server_paths,
        &scan_config,
        config.max_keys,
        true,
    ) {
        Ok(scan) => {
            let mut loaded_names = Vec::with_capacity(scan.mods_loaded.len());
            let mut loaded_meta = Vec::with_capacity(scan.mods_loaded.len());
            let mut client_meta = Vec::new();
            let mut addons = Vec::new();
            for m in &scan.mods_loaded {
                if m.kind == LoadedModKind::ClientMod {
                    addons.extend(m.cfg_patches_addons.iter().cloned());
                    client_meta.push((m.name.clone(), m.published_id));
                }
                loaded_meta.push((m.name.clone(), m.published_id));
                loaded_names.push(m.name.clone());
            }
            (
                (!scan.catalog.is_empty()).then_some(scan.catalog),
                scan.bikeys,
                loaded_names,
                merge_mission_addons(&[], &addons),
                scan.mods_loaded,
                loaded_meta,
                client_meta,
            )
        }
        Err(err) if sig_ver > 0 => {
            eprintln!("[dayz-server] required PBO/mod scan failed ({err})");
            return ModEnvironmentScan {
                config,
                resolved_client_mod_paths: client_paths,
                resolved_server_mod_paths: server_paths,
                ..ModEnvironmentScan::empty(sig_ver)
            };
        }
        Err(err) => {
            eprintln!(
                "[dayz-server] PBO/mod scan failed ({err}); falling back to vanilla dta/addons"
            );
            let dta_dir = server_root.join("dta");
            let addons_dir = server_root.join("addons");
            let catalog = PboCatalog::scan_named_directories(
                [
                    ("dta", dta_dir.as_path()),
                    ("addons", addons_dir.as_path()),
                ],
                &scan_config,
            )
            .ok()
            .filter(|c| !c.is_empty());
            (
                catalog,
                Default::default(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        }
    };

    // Supplement bikey allowlist by following symlinked `.bikey` files in `<server_root>/keys`
    // and each loaded mod's `keys/` folder (case-insensitive).
    if sig_ver > 0 {
        if allowed_bikeys.is_empty() {
            allowed_bikeys =
                load_server_keys_allowlist(server_root, config.max_keys).unwrap_or_default();
        }
        merge_bikeys_follow_symlinks(
            &server_root.join("keys"),
            config.max_keys,
            &mut allowed_bikeys,
        );
        for m in &loaded_mods {
            if let Some(keys_dir) = find_child_dir_ci_follow(&m.path, "keys") {
                merge_bikeys_follow_symlinks(&keys_dir, config.max_keys, &mut allowed_bikeys);
            }
        }
    }

    let engine = catalog_opt.map(|catalog| {
        let policy = PboVerificationPolicy {
            signature_level: match sig_ver {
                0 => SignatureVerificationLevel::HashOnly,
                1 => SignatureVerificationLevel::AllowlistedBisign,
                _ => SignatureVerificationLevel::Strict,
            },
            require_all_server_pbos: sig_ver > 0,
            allow_extra_client_pbos: false,
            require_client_gproj_hash: sig_ver > 0,
            expected_gproj_hash,
            min_bisign_version: 2,
            verify_rsa_signatures: sig_ver > 0,
            allowed_bikeys,
            ..Default::default()
        };
        PboVerificationEngine::new(catalog, policy)
    });

    ModEnvironmentScan {
        engine,
        config,
        mods_loaded,
        client_cfg_patches_addons,
        loaded_mods,
        loaded_mods_meta,
        client_mods_meta,
        resolved_client_mod_paths: client_paths,
        resolved_server_mod_paths: server_paths,
    }
}

/// Extracts `.c` scripts and `#include` headers (`.c`, `.h`, `.hpp`, `.inc`) from an in-memory PBO.
pub fn extract_pbo_scripts_from_bytes(
    pbo_bytes: &[u8],
    mod_name: &str,
    mod_order: usize,
    source_pbo: &str,
    limits: &ScriptExtractLimits,
    out: &mut ExtractedModScripts,
) -> Result<usize, String> {
    let archive = Archive::parse(pbo_bytes).map_err(|e| format!("PBO parse error: {e}"))?;
    let prefix = resolve_pbo_prefix_from_slice(&archive, pbo_bytes, source_pbo);
    let mut extracted_count = 0usize;
    let mut scratch = Vec::new();

    for entry in &archive.entries {
        let Some(kind) = classify_script_extension(&entry.name) else {
            continue;
        };
        if !is_safe_virtual_member_path(&entry.name) {
            out.skipped_files += 1;
            continue;
        }
        if out.scripts.len() + out.includes.len() >= limits.max_files * 4 {
            out.skipped_files += 1;
            continue;
        }
        if read_entry_from_slice(pbo_bytes, entry, limits.max_file_bytes, &mut scratch).is_none() {
            out.skipped_files += 1;
            continue;
        }
        if out.total_bytes.saturating_add(scratch.len()) > limits.max_total_bytes {
            out.skipped_files += 1;
            continue;
        }
        let Ok(raw_text) = std::str::from_utf8(&scratch) else {
            out.skipped_files += 1;
            continue;
        };
        let text = strip_utf8_bom(raw_text).to_owned();
        let virtual_path = join_virtual_path(&prefix, &entry.name);
        out.total_bytes += text.len();
        out.insert_include_variants(&virtual_path, &entry.name, &text);
        if kind == ScriptFileKind::Source {
            if out.scripts.len() >= limits.max_files {
                out.skipped_files += 1;
                continue;
            }
            let layer = classify_script_layer(&virtual_path);
            out.insert_or_override_script(ExtractedScriptFile {
                mod_name: mod_name.to_owned(),
                mod_order,
                source_pbo: Some(source_pbo.to_owned()),
                virtual_path,
                layer,
                is_loose_override: false,
                source: text,
            });
            extracted_count += 1;
        }
    }
    out.pbo_files_scanned += 1;
    Ok(extracted_count)
}

/// Streaming header-first extraction of `.c` scripts and `#include` headers from a PBO file on disk.
/// Non-script PBOs are skipped in O(header) without reading payloads.
pub fn extract_pbo_scripts_from_path(
    pbo_path: &Path,
    mod_name: &str,
    mod_order: usize,
    limits: &ScriptExtractLimits,
    out: &mut ExtractedModScripts,
) -> Result<usize, String> {
    let meta = fs::metadata(pbo_path)
        .map_err(|e| format!("failed to stat PBO {}: {e}", pbo_path.display()))?;
    if !meta.is_file() {
        return Err(format!("PBO path is not a file: {}", pbo_path.display()));
    }
    let file_size = meta.len();
    let source_pbo = pbo_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown.pbo")
        .to_owned();

    let mut file = File::open(pbo_path)
        .map_err(|e| format!("failed to open PBO {}: {e}", pbo_path.display()))?;
    let archive = Archive::parse_header_from_reader(&mut file)
        .map_err(|e| format!("failed to parse PBO header {}: {e}", pbo_path.display()))?;

    let mut target_indices = Vec::new();
    let mut prefix_member_idx = None;
    for (idx, entry) in archive.entries.iter().enumerate() {
        if prefix_member_idx.is_none() && entry.name.eq_ignore_ascii_case("$PBOPREFIX$") {
            prefix_member_idx = Some(idx);
        }
        if classify_script_extension(&entry.name).is_some() {
            target_indices.push(idx);
        }
    }
    out.pbo_files_scanned += 1;
    if target_indices.is_empty() {
        return Ok(0);
    }

    let mut scratch = Vec::new();
    let prefix = resolve_pbo_prefix_from_file(
        &archive,
        &mut file,
        file_size,
        prefix_member_idx,
        &source_pbo,
        &mut scratch,
    );

    let mut extracted_count = 0usize;
    for idx in target_indices {
        let entry = &archive.entries[idx];
        let Some(kind) = classify_script_extension(&entry.name) else {
            continue;
        };
        if !is_safe_virtual_member_path(&entry.name) {
            out.skipped_files += 1;
            continue;
        }
        if out.scripts.len() + out.includes.len() >= limits.max_files.saturating_mul(4) {
            out.skipped_files += 1;
            continue;
        }
        if read_entry_from_file(&mut file, file_size, entry, limits.max_file_bytes, &mut scratch)
            .is_none()
        {
            out.skipped_files += 1;
            continue;
        }
        if out.total_bytes.saturating_add(scratch.len()) > limits.max_total_bytes {
            out.skipped_files += 1;
            continue;
        }
        let Ok(raw_text) = std::str::from_utf8(&scratch) else {
            out.skipped_files += 1;
            continue;
        };
        let text = strip_utf8_bom(raw_text).to_owned();
        let virtual_path = join_virtual_path(&prefix, &entry.name);
        out.total_bytes += text.len();
        out.insert_include_variants(&virtual_path, &entry.name, &text);
        if kind == ScriptFileKind::Source {
            if out.scripts.len() >= limits.max_files {
                out.skipped_files += 1;
                continue;
            }
            let layer = classify_script_layer(&virtual_path);
            out.insert_or_override_script(ExtractedScriptFile {
                mod_name: mod_name.to_owned(),
                mod_order,
                source_pbo: Some(source_pbo.clone()),
                virtual_path,
                layer,
                is_loose_override: false,
                source: text,
            });
            extracted_count += 1;
        }
    }
    Ok(extracted_count)
}

/// Extracts `.c` scripts and `#include` headers across all loaded mods (in `-mod=` / `-serverMod=`
/// load order), mission-local include files, and (when `!no_file_patching`) loose script overrides.
///
/// Scripts are returned sorted deterministically by `3_Game` -> `4_World` -> `5_Mission` -> `Other`,
/// then mod load order, then canonical virtual path.
pub fn extract_mod_scripts(
    server_root: &Path,
    mission_dir: Option<&Path>,
    loaded_mods: &[LoadedModSummary],
    no_file_patching: bool,
    limits: &ScriptExtractLimits,
) -> ExtractedModScripts {
    let mut out = ExtractedModScripts::default();

    // 1. Extract `.c` scripts and `#include` headers from every loaded mod's PBO archives.
    for (mod_order, mod_summary) in loaded_mods.iter().enumerate() {
        for sub in ["addons", "dta"] {
            let Some(sub_dir) = find_child_dir_ci_follow(&mod_summary.path, sub) else {
                continue;
            };
            let mut pbos = collect_pbo_files_sorted(&sub_dir);
            pbos.sort();
            for pbo_path in pbos {
                if let Err(err) = extract_pbo_scripts_from_path(
                    &pbo_path,
                    &mod_summary.name,
                    mod_order,
                    limits,
                    &mut out,
                ) {
                    eprintln!(
                        "[mod-loader] skipping PBO script extraction {} ({err})",
                        pbo_path.display()
                    );
                    out.skipped_files += 1;
                }
            }
        }
    }

    // 2. When loose file patching is allowed (`!no_file_patching`), scan loose script overrides
    //    under each loaded mod directory and `<server_root>/scripts`.
    if !no_file_patching {
        let mut visited_dirs = HashSet::new();
        for (mod_order, mod_summary) in loaded_mods.iter().enumerate() {
            for sub in ["scripts", "3_Game", "4_World", "5_Mission"] {
                if let Some(sub_dir) = find_child_dir_ci_follow(&mod_summary.path, sub) {
                    let vprefix = if sub.eq_ignore_ascii_case("scripts") {
                        mod_summary.name.clone()
                    } else {
                        format!("{}/{sub}", mod_summary.name)
                    };
                    collect_loose_scripts_recursive(
                        &sub_dir,
                        &vprefix,
                        &mod_summary.name,
                        mod_order,
                        0,
                        limits,
                        &mut visited_dirs,
                        &mut out,
                    );
                }
            }
        }
        if let Some(root_scripts) = find_child_dir_ci_follow(server_root, "scripts") {
            let root_order = loaded_mods.len();
            collect_loose_scripts_recursive(
                &root_scripts,
                "scripts",
                "server_patch",
                root_order,
                0,
                limits,
                &mut visited_dirs,
                &mut out,
            );
        }
    }

    // 3. Collect mission-local `#include` files (`.h`, `.hpp`, `.inc`, and non-`init.c` `.c` files)
    //    so custom `init.c` can `#include` sibling headers regardless of `-noFilePatching`.
    if let Some(mdir) = mission_dir
        && fs::metadata(mdir).is_ok_and(|m| m.is_dir())
    {
        let mut visited_mission = HashSet::new();
        collect_mission_includes_recursive(mdir, mdir, 0, limits, &mut visited_mission, &mut out);
    }

    out.sort_deterministic();
    out
}

/// Built-in clean-room fallback mission `init.c` used when no custom mission `init.c` exists.
pub const VANILLA_BUILTIN_INIT_C: &str = r#"
class CustomMission : MissionServer {
    override void OnInit() {
        super.OnInit();
        GetGame().GetWorld().SetDate(2026, 10, 25, 9, 0);
    }
    override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
        super.StartingEquipSetup(player, clothesChosen);
        player.GetInventory().CreateInInventory("BandageDressing");
    }
    override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
        super.OnClientReady(identity, player);
    }
    override void OnClientDisconnected(PlayerIdentity identity, PlayerBase player) {
        super.OnClientDisconnected(identity, player);
    }
}
"#;

const BUILTIN_CF_STUB_SCRIPT: &str = r#"
modded class MissionServer {
    override void OnInit() {
        super.OnInit();
        GetRPCManager().SendRPC("CF", "RecieveModList", 1);
    }
    override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
        super.OnClientReady(identity, player);
        GetRPCManager().SendRPC("CF", "SyncCore", 1);
    }
}
"#;

const BUILTIN_VPP_STUB_SCRIPT: &str = r#"
modded class MissionServer {
    override void OnInit() {
        super.OnInit();
        Print("VPPAdminTools:OnInit");
    }
    override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
        super.OnClientReady(identity, player);
        GetRPCManager().SendRPC("VPPAdminTools", "EnableToggles", 1);
    }
}
"#;

/// Fully assembled Enforce script bundle ready for compilation with `#include` resolution.
#[derive(Debug, Clone)]
pub struct AssembledModBundle {
    pub mod_sources: Vec<ModScriptSource>,
    pub includes: HashMap<String, String>,
    pub init_c_path: Option<PathBuf>,
    pub init_c_source: String,
    pub has_disk_init_c: bool,
    pub extracted: ExtractedModScripts,
    pub has_cf: bool,
    pub has_vpp: bool,
}

/// Assembles all PBO-extracted (and optionally loose-patched) mod `.c` scripts + `#include` headers
/// together with mission `init.c` in deterministic `3_Game` -> `4_World` -> `5_Mission` order.
///
/// When `@CF` or `@VPPAdminTools` is loaded without `.c` scripts inside its PBO (for example,
/// minimal metadata-only fixtures), inserts the clean-room fallback lifecycle hook stub so
/// baseline `@CF`/`@VPPAdminTools` hooks still execute.
pub fn assemble_mod_script_bundle(
    cfg: &DedicatedServerConfig,
    server_root: Option<&Path>,
    loaded_mods: &[LoadedModSummary],
    limits: &ScriptExtractLimits,
) -> AssembledModBundle {
    let mut has_cf = false;
    let mut has_vpp = false;
    for m in loaded_mods {
        let lower = m.name.to_ascii_lowercase();
        if m.published_id == Some(1_559_212_036)
            || lower == "cf"
            || lower == "@cf"
            || lower.ends_with("\\@cf")
            || lower.ends_with("/@cf")
        {
            has_cf = true;
        }
        if m.published_id == Some(1_828_439_124) || lower.contains("vppadmintools") {
            has_vpp = true;
        }
    }
    for raw in cfg.mods().iter().chain(cfg.server_mods().iter()) {
        let lower = raw.to_ascii_lowercase();
        if lower == "cf"
            || lower == "@cf"
            || lower.ends_with("\\@cf")
            || lower.ends_with("/@cf")
        {
            has_cf = true;
        }
        if lower.contains("vppadmintools") {
            has_vpp = true;
        }
    }

    let mission_dir = server_root
        .map(|r| r.join("mpmissions").join(cfg.mission_template()))
        .filter(|p| fs::metadata(p).is_ok_and(|m| m.is_dir()))
        .or_else(|| {
            let p = cfg.mission_dir().to_path_buf();
            fs::metadata(&p).is_ok_and(|m| m.is_dir()).then_some(p)
        });

    let extracted = match server_root {
        Some(root) => extract_mod_scripts(
            root,
            mission_dir.as_deref(),
            loaded_mods,
            cfg.no_file_patching(),
            limits,
        ),
        None => {
            let mut out = ExtractedModScripts::default();
            if let Some(mdir) = mission_dir.as_deref() {
                let mut visited = HashSet::new();
                collect_mission_includes_recursive(mdir, mdir, 0, limits, &mut visited, &mut out);
            }
            out
        }
    };

    let mut mod_sources = extracted.to_mod_script_sources();
    if has_cf && !extracted.has_scripts_for_mod("@CF") {
        mod_sources.push(ModScriptSource::new("@CF", BUILTIN_CF_STUB_SCRIPT));
    }
    if has_vpp && !extracted.has_scripts_for_mod("@VPPAdminTools") {
        mod_sources.push(ModScriptSource::new(
            "@VPPAdminTools",
            BUILTIN_VPP_STUB_SCRIPT,
        ));
    }

    let init_c_path = mission_dir
        .as_ref()
        .map(|d| d.join("init.c"))
        .filter(|p| p.is_file())
        .or_else(|| {
            let p = cfg.mission_dir().join("init.c");
            p.is_file().then_some(p)
        });
    let disk_init = init_c_path
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|s| strip_utf8_bom(&s).to_owned())
        .filter(|s| !s.trim().is_empty());

    let (init_c_source, has_disk_init_c) = match disk_init {
        Some(src) => (src, true),
        None => (VANILLA_BUILTIN_INIT_C.to_owned(), false),
    };

    let includes = extracted.includes.clone();
    AssembledModBundle {
        mod_sources,
        includes,
        init_c_path,
        init_c_source,
        has_disk_init_c,
        extracted,
        has_cf,
        has_vpp,
    }
}

/// Constructs the fail-closed [`ModRpcRouter`] populated with VPP `SuperAdmins.txt` allowlist
/// and baseline `@CF` framework RPC registrations.
pub fn build_mod_rpc_router(cfg: &DedicatedServerConfig) -> ModRpcRouter {
    let mut router = ModRpcRouter::new(cfg.vpp_superadmins().iter().cloned());
    router.register_cf_rpc("CF", "RecieveModList");
    router.register_cf_rpc("CF", "SyncCore");
    router.register_cf_rpc("CF", "Ping");
    router
}

/// Compiles an [`AssembledModBundle`] using `compile_bundle_with_includes` so PBO-extracted `.c`
/// scripts, `#include` headers, `#ifdef`/`#define` macros, and custom mission `init.c` compile
/// together in deterministic order.
///
/// Falls back gracefully to [`VANILLA_BUILTIN_INIT_C`] without panicking on malformed scripts.
/// Returns `(compiled_program, used_disk_init_c)`.
pub fn compile_mod_script_bundle(bundle: &AssembledModBundle) -> (CompiledScriptProgram, bool) {
    if bundle.has_disk_init_c {
        match CompiledScriptProgram::compile_bundle_with_includes(
            &bundle.mod_sources,
            &bundle.init_c_source,
            &bundle.includes,
        ) {
            Ok(prog) => return (prog, true),
            Err(err) => {
                if let Some(path) = bundle.init_c_path.as_ref() {
                    eprintln!(
                        "[stage4] init.c compile diagnostic path={} err={err}",
                        path.display()
                    );
                } else {
                    eprintln!("[stage4] init.c compile diagnostic err={err}");
                }
            }
        }
    }

    match CompiledScriptProgram::compile_bundle_with_includes(
        &bundle.mod_sources,
        VANILLA_BUILTIN_INIT_C,
        &bundle.includes,
    ) {
        Ok(prog) => (prog, false),
        Err(err) => {
            eprintln!(
                "[stage4] mod script bundle compile diagnostic err={err}; falling back to builtin init.c"
            );
            let fallback = CompiledScriptProgram::compile_mission_init(VANILLA_BUILTIN_INIT_C)
                .expect("builtin init.c compiles");
            (fallback, false)
        }
    }
}

/// Returns `true` if any compiled class in `program` defines an `OnUpdate` hook.
pub fn program_has_on_update(program: &CompiledScriptProgram) -> bool {
    program
        .method_chains
        .keys()
        .any(|(_, method)| method.eq_ignore_ascii_case("OnUpdate"))
}

/// Synchronizes script-registered `GetRPCManager().AddRPC(mod, func, ...)` handlers into
/// `router` so incoming `@CF` script RPCs targeting mod handlers are authorized fail-closed.
pub fn sync_vm_registered_rpcs(
    vm: &EnforceVmRuntime,
    ctx: &VmExecContext,
    router: &mut ModRpcRouter,
) {
    for (mod_name, func_name) in vm.registered_rpcs() {
        router.register_cf_rpc(mod_name, func_name);
    }
    for (mod_name, func_name) in &ctx.registered_rpcs {
        router.register_cf_rpc(mod_name.clone(), func_name.clone());
    }
}

/// Initializes a freshly compiled Enforce program (`main()` -> optional `CreateCustomMission(...)`
/// -> `OnInit()`) and synchronizes any script-registered `AddRPC` handlers into `router`.
///
/// Returns the number of Enforce lifecycle hooks that executed layers.
pub fn initialize_mod_vm(
    program: &CompiledScriptProgram,
    vm: &mut EnforceVmRuntime,
    ctx: &mut VmExecContext,
    router: &mut ModRpcRouter,
    mission_path: &str,
) -> u64 {
    vm.reset_runtime_state();
    let mut hooks_executed = 0u64;
    let _ = vm.run_main(program, ctx);
    if program.has_global_function("CreateCustomMission")
        && let Ok(out) = vm.run_create_custom_mission(program, mission_path, ctx)
        && out.executed_layers > 0
    {
        hooks_executed += 1;
    }
    ctx.starting_inventory.clear();
    ctx.emitted_cf_rpcs.clear();
    if let Ok(out) = vm.run_mission_hook(program, "OnInit", ctx)
        && out.executed_layers > 0
    {
        hooks_executed += 1;
    }
    sync_vm_registered_rpcs(vm, ctx, router);
    hooks_executed
}

/// Advances the VM game clock (`ctx.game_time_ms`) by `dt_ms`, runs due Enforce `CallLater` timers
/// when any are queued, and (when `run_on_update` is true) invokes `MissionServer::OnUpdate(dt_secs)`.
///
/// Returns the number of callback/update hook invocations that executed layers.
pub fn tick_mod_vm(
    program: &CompiledScriptProgram,
    vm: &mut EnforceVmRuntime,
    ctx: &mut VmExecContext,
    dt_ms: u64,
    run_on_update: bool,
) -> u64 {
    let mut executed = 0u64;
    if vm.pending_call_queue_len() > 0 {
        if let Ok(out) = vm.tick_call_queue(program, dt_ms, ctx)
            && out.executed_layers > 0
        {
            executed += out.executed_layers as u64;
        }
    } else {
        ctx.game_time_ms = ctx.game_time_ms.saturating_add(dt_ms);
    }
    if run_on_update {
        let dt_secs = (dt_ms as f32) / 1000.0;
        if let Ok(out) = vm.run_on_update(program, dt_secs, ctx)
            && out.executed_layers > 0
        {
            executed += 1;
        }
    }
    executed
}

/// Dispatches an already-authorized `@CF` script RPC into any Enforce VM handler registered via
/// `GetRPCManager().AddRPC(mod_name, func_name, ...)`.
///
/// Returns the number of executed script handler layers (0 when no VM script handler is bound).
pub fn dispatch_allowed_cf_rpc_to_vm(
    program: &CompiledScriptProgram,
    vm: &mut EnforceVmRuntime,
    ctx: &mut VmExecContext,
    mod_name: &str,
    func_name: &str,
    caller_id: &str,
    params: &[ModParamValue],
) -> u64 {
    match vm.dispatch_script_rpc(program, mod_name, func_name, caller_id, params, ctx) {
        Ok(out) => out.executed_layers as u64,
        Err(_) => 0,
    }
}

/// Builds a client Channel 1 `PboManifestMessage` (legacy SHA-1 + full `.bisign` bytes + `dayz.gproj`
/// CRC32) from a client root directory and client `-mod=` paths, mirroring a retail client handshake.
pub fn build_client_manifest_from_root(
    client_root: &Path,
    client_mods: &[String],
) -> Result<PboManifestMessage, String> {
    let mod_paths = resolve_mod_paths(client_root, client_mods);
    let scan_config = PboScanConfig {
        follow_symlinks: true,
        ..PboScanConfig::default()
    };
    let scan = PboCatalog::scan_server_root_with_mods_config(
        client_root,
        &mod_paths,
        &[],
        &scan_config,
        512,
        false,
    )
    .map_err(|e| format!("client PBO scan failed: {e}"))?;

    let gproj_hash = fs::read(client_root.join("dayz.gproj"))
        .ok()
        .map(|b| bohemia_crc32(&b));

    let mut entries = Vec::with_capacity(scan.catalog.len());
    for entry in scan.catalog.entries() {
        let sig_bytes = entry
            .bisigns
            .first()
            .map(|b| b.raw_bytes().to_vec())
            .unwrap_or_default();
        entries.push(PboManifestEntry {
            entry_id: deterministic_entry_id(&entry.canonical_name),
            name: entry.name.as_bytes().to_vec(),
            path: entry.relative_path.as_bytes().to_vec(),
            signature: sig_bytes,
            hash: entry.footer_sha1.to_vec(),
        });
    }
    Ok(PboManifestMessage {
        entries,
        gproj_hash,
    })
}

/// Builds a retail `.423` Channel 1 Phase B `PboManifestMessage` (`bank_prefix`, `key_name`,
/// 20-byte `hash3`, and `client_full_path` + `dayz.gproj` CRC32) from a client root directory.
pub fn build_client_phase_b_manifest_from_root(
    client_root: &Path,
    client_mods: &[String],
) -> Result<PboManifestMessage, String> {
    let mod_paths = resolve_mod_paths(client_root, client_mods);
    let scan_config = PboScanConfig {
        follow_symlinks: true,
        ..PboScanConfig::default()
    };
    let scan = PboCatalog::scan_server_root_with_mods_config(
        client_root,
        &mod_paths,
        &[],
        &scan_config,
        512,
        false,
    )
    .map_err(|e| format!("client Phase B PBO scan failed: {e}"))?;

    let gproj_hash = fs::read(client_root.join("dayz.gproj"))
        .ok()
        .map(|b| bohemia_crc32(&b));

    let mut entries = Vec::with_capacity(scan.catalog.len());
    for entry in scan.catalog.entries() {
        let key_name = entry
            .bisigns
            .first()
            .map(|b| b.key_name.as_bytes().to_vec())
            .unwrap_or_default();
        let hash3 = entry.hash3.map(|h| h.to_vec()).unwrap_or_default();
        let full_path = format!("client\\{}", entry.relative_path);
        entries.push(PboManifestEntry {
            entry_id: 3,
            name: entry.bank_prefix.as_bytes().to_vec(),
            path: key_name,
            signature: hash3,
            hash: full_path.into_bytes(),
        });
    }
    Ok(PboManifestMessage {
        entries,
        gproj_hash,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptFileKind {
    Source,
    Header,
}

fn classify_script_extension(name: &str) -> Option<ScriptFileKind> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (_, ext) = base.rsplit_once('.')?;
    if ext.eq_ignore_ascii_case("c") {
        Some(ScriptFileKind::Source)
    } else if ext.eq_ignore_ascii_case("h")
        || ext.eq_ignore_ascii_case("hpp")
        || ext.eq_ignore_ascii_case("inc")
    {
        Some(ScriptFileKind::Header)
    } else {
        None
    }
}

fn is_safe_virtual_member_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\0')
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.contains(':')
        && !path
            .split(['/', '\\'])
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

fn normalize_virtual_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return String::new();
        }
        parts.push(seg);
    }
    parts.join("/")
}

fn join_virtual_path(prefix: &str, member: &str) -> String {
    let norm_prefix = normalize_virtual_path(prefix);
    let norm_member = normalize_virtual_path(member);
    if norm_prefix.is_empty() {
        return norm_member;
    }
    if norm_member.is_empty() {
        return norm_prefix;
    }
    if norm_member.len() > norm_prefix.len()
        && norm_member.as_bytes()[..norm_prefix.len()]
            .eq_ignore_ascii_case(norm_prefix.as_bytes())
        && norm_member.as_bytes().get(norm_prefix.len()) == Some(&b'/')
    {
        return norm_member;
    }
    format!("{norm_prefix}/{norm_member}")
}

fn strip_utf8_bom(s: &str) -> &str {
    s.strip_prefix('\u{FEFF}').unwrap_or(s)
}

fn fallback_prefix_from_pbo_name(source_pbo: &str) -> String {
    let stem = source_pbo
        .strip_suffix(".pbo")
        .or_else(|| source_pbo.strip_suffix(".PBO"))
        .unwrap_or(source_pbo);
    normalize_virtual_path(stem)
}

fn resolve_pbo_prefix_from_slice(archive: &Archive, pbo_bytes: &[u8], source_pbo: &str) -> String {
    if let Some((_, val)) = archive
        .properties
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("prefix") && !v.trim().is_empty())
    {
        return normalize_virtual_path(val.trim());
    }
    if let Some(entry) = archive
        .entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("$PBOPREFIX$"))
    {
        let mut buf = Vec::new();
        if read_entry_from_slice(pbo_bytes, entry, 4096, &mut buf).is_some()
            && let Ok(text) = std::str::from_utf8(&buf)
            && let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty())
        {
            return normalize_virtual_path(line);
        }
    }
    fallback_prefix_from_pbo_name(source_pbo)
}

fn resolve_pbo_prefix_from_file(
    archive: &Archive,
    file: &mut File,
    file_size: u64,
    prefix_member_idx: Option<usize>,
    source_pbo: &str,
    scratch: &mut Vec<u8>,
) -> String {
    if let Some((_, val)) = archive
        .properties
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("prefix") && !v.trim().is_empty())
    {
        return normalize_virtual_path(val.trim());
    }
    if let Some(idx) = prefix_member_idx {
        let entry = &archive.entries[idx];
        if read_entry_from_file(file, file_size, entry, 4096, scratch).is_some()
            && let Ok(text) = std::str::from_utf8(scratch)
            && let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty())
        {
            return normalize_virtual_path(line);
        }
    }
    fallback_prefix_from_pbo_name(source_pbo)
}

fn read_entry_from_slice(
    pbo_bytes: &[u8],
    entry: &dayz_pbo::Entry,
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    out.clear();
    let stored_len = usize::try_from(entry.stored_size).ok()?;
    let orig_len = usize::try_from(entry.original_size).ok()?;
    let end = entry.file_offset.checked_add(stored_len)?;
    if stored_len > max_bytes || orig_len > max_bytes || end > pbo_bytes.len() {
        return None;
    }
    let slice = &pbo_bytes[entry.file_offset..end];
    match entry.method {
        0 => {
            out.extend_from_slice(slice);
            Some(())
        }
        PBO_METHOD_CPRS => decompress_pbo_lzss(slice, orig_len, max_bytes, out),
        _ => None,
    }
}

fn read_entry_from_file(
    file: &mut File,
    file_size: u64,
    entry: &dayz_pbo::Entry,
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    out.clear();
    let stored_len = usize::try_from(entry.stored_size).ok()?;
    let orig_len = usize::try_from(entry.original_size).ok()?;
    let end = (entry.file_offset as u64).checked_add(entry.stored_size as u64)?;
    if stored_len > max_bytes || orig_len > max_bytes || end > file_size {
        return None;
    }
    file.seek(SeekFrom::Start(entry.file_offset as u64)).ok()?;
    match entry.method {
        0 => {
            out.resize(stored_len, 0);
            file.read_exact(out).ok()?;
            Some(())
        }
        PBO_METHOD_CPRS => {
            let mut comp = vec![0u8; stored_len];
            file.read_exact(&mut comp).ok()?;
            decompress_pbo_lzss(&comp, orig_len, max_bytes, out)
        }
        _ => None,
    }
}

/// Bounded Bohemia PBO `'Cprs'` LZSS decompressor (4-byte trailing LE checksum).
fn decompress_pbo_lzss(
    src: &[u8],
    expected_len: usize,
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    out.clear();
    if expected_len > max_bytes {
        return None;
    }
    if expected_len == 0 {
        return Some(());
    }
    if src.len() < 4 {
        return None;
    }
    let data = &src[..src.len() - 4];
    out.reserve(expected_len.saturating_sub(out.capacity()));
    let mut ip = 0usize;
    while out.len() < expected_len {
        let flags = *data.get(ip)?;
        ip += 1;
        for bit in 0..8u8 {
            if out.len() >= expected_len {
                break;
            }
            if (flags & (1u8 << bit)) != 0 {
                let lit = *data.get(ip)?;
                ip += 1;
                out.push(lit);
            } else {
                let b0 = *data.get(ip)? as usize;
                let b1 = *data.get(ip + 1)? as usize;
                ip += 2;
                let rpos = b0 | ((b1 & 0xF0) << 4);
                let rlen = (b1 & 0x0F) + 3;
                if rpos == 0 {
                    return None;
                }
                for _ in 0..rlen {
                    if out.len() >= expected_len {
                        break;
                    }
                    let byte = if rpos <= out.len() {
                        out[out.len() - rpos]
                    } else {
                        b' '
                    };
                    out.push(byte);
                }
            }
        }
    }
    Some(())
}

fn find_child_dir_ci_follow(parent: &Path, target_lower: &str) -> Option<PathBuf> {
    let direct = parent.join(target_lower);
    if fs::metadata(&direct).is_ok_and(|m| m.is_dir()) {
        return Some(direct);
    }
    let mut entries: Vec<_> = fs::read_dir(parent).ok()?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        if s.eq_ignore_ascii_case(target_lower) {
            let p = entry.path();
            if fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
                return Some(p);
            }
        }
    }
    None
}

fn read_bounded_bytes(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= max_bytes).then_some(buf)
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    let bytes = read_bounded_bytes(path, max_bytes)?;
    String::from_utf8(bytes).ok()
}

fn has_ascii_suffix_ci(name: &str, suffix_ascii: &[u8]) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > suffix_ascii.len()
        && bytes[bytes.len() - suffix_ascii.len()..].eq_ignore_ascii_case(suffix_ascii)
}

fn collect_pbo_files_sorted(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !fs::metadata(&p).is_ok_and(|m| m.is_file()) {
                return None;
            }
            let name = e.file_name().to_str()?.to_owned();
            if has_ascii_suffix_ci(&name, b".pbo") {
                Some((normalize_pbo_name(&name), p))
            } else {
                None
            }
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().map(|(_, p)| p).collect()
}

fn merge_bikeys_follow_symlinks(dir: &Path, max_keys: usize, allowlist: &mut BikeyAllowlist) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() as usize > MAX_BIKEY_FILE_BYTES {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !has_ascii_suffix_ci(&name, b".bikey") {
            continue;
        }
        if let Some(bytes) = read_bounded_bytes(&path, MAX_BIKEY_FILE_BYTES)
            && !bytes.is_empty()
            && let Ok(parsed) = BikeyMetadata::parse(&bytes)
            && (allowlist.contains_sha256(&parsed.raw_sha256) || allowlist.len() < max_keys)
        {
            allowlist.insert(parsed);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_loose_scripts_recursive(
    dir: &Path,
    virtual_prefix: &str,
    mod_name: &str,
    mod_order: usize,
    depth: usize,
    limits: &ScriptExtractLimits,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut ExtractedModScripts,
) {
    if depth > limits.max_loose_depth {
        return;
    }
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited_dirs.insert(canon) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let vpath = join_virtual_path(virtual_prefix, &name);
        if meta.is_dir() {
            collect_loose_scripts_recursive(
                &path,
                &vpath,
                mod_name,
                mod_order,
                depth + 1,
                limits,
                visited_dirs,
                out,
            );
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let Some(kind) = classify_script_extension(&name) else {
            continue;
        };
        if out.scripts.len() + out.includes.len() >= limits.max_files.saturating_mul(4)
            || meta.len() as usize > limits.max_file_bytes
            || out.total_bytes.saturating_add(meta.len() as usize) > limits.max_total_bytes
        {
            out.skipped_files += 1;
            continue;
        }
        let Some(raw_text) = read_bounded_utf8(&path, limits.max_file_bytes) else {
            out.skipped_files += 1;
            continue;
        };
        if out.total_bytes.saturating_add(raw_text.len()) > limits.max_total_bytes {
            out.skipped_files += 1;
            continue;
        }
        let text = strip_utf8_bom(&raw_text).to_owned();
        out.total_bytes += text.len();
        out.loose_files_loaded += 1;
        out.insert_include_variants(&vpath, &name, &text);
        if kind == ScriptFileKind::Source {
            if out.scripts.len() >= limits.max_files {
                out.skipped_files += 1;
                continue;
            }
            let layer = classify_script_layer(&vpath);
            out.insert_or_override_script(ExtractedScriptFile {
                mod_name: mod_name.to_owned(),
                mod_order,
                source_pbo: None,
                virtual_path: vpath,
                layer,
                is_loose_override: true,
                source: text,
            });
        }
    }
}

fn collect_mission_includes_recursive(
    mission_root: &Path,
    dir: &Path,
    depth: usize,
    limits: &ScriptExtractLimits,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut ExtractedModScripts,
) {
    if depth > limits.max_loose_depth {
        return;
    }
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited_dirs.insert(canon) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            // Skip persistence storage directories inside mpmissions.
            if name.to_ascii_lowercase().starts_with("storage_") {
                continue;
            }
            collect_mission_includes_recursive(
                mission_root,
                &path,
                depth + 1,
                limits,
                visited_dirs,
                out,
            );
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        if depth == 0 && name.eq_ignore_ascii_case("init.c") {
            continue;
        }
        if classify_script_extension(&name).is_none() {
            continue;
        }
        if out.scripts.len() + out.includes.len() >= limits.max_files.saturating_mul(4)
            || meta.len() as usize > limits.max_file_bytes
            || out.total_bytes.saturating_add(meta.len() as usize) > limits.max_total_bytes
        {
            out.skipped_files += 1;
            continue;
        }
        let Some(raw_text) = read_bounded_utf8(&path, limits.max_file_bytes) else {
            out.skipped_files += 1;
            continue;
        };
        if out.total_bytes.saturating_add(raw_text.len()) > limits.max_total_bytes {
            out.skipped_files += 1;
            continue;
        }
        let text = strip_utf8_bom(&raw_text).to_owned();
        out.total_bytes += text.len();
        let rel = path
            .strip_prefix(mission_root)
            .ok()
            .and_then(|p| p.to_str())
            .map(normalize_virtual_path)
            .unwrap_or_else(|| name.clone());
        let mission_rel = mission_root
            .file_name()
            .and_then(|s| s.to_str())
            .map(|mname| format!("$CurrentDir:mpmissions/{mname}/{rel}"));
        out.insert_include_variants(&rel, &name, &text);
        if let Some(cd) = mission_rel {
            let cd_back = cd.replace('/', "\\");
            out.includes.insert(cd, text.clone());
            out.includes.insert(cd_back, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic_pbo::{SyntheticPboBuilder, TEST_KEYPAIR_CF};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "dayz_bootstrap_mod_loader_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn extracts_pbo_scripts_in_deterministic_layer_order_with_includes_and_cprs() {
        let cf_pbo = SyntheticPboBuilder::new()
            .with_prefix("JM\\CF\\Scripts")
            .add_file("5_Mission\\z_mission.c", b"void CF_Mission() {}\n")
            .add_file("3_Game\\defs.h", b"#define CF_VER 1\n")
            .add_cprs_file("3_Game\\a_core.c", b"#include \"JM/CF/Scripts/3_Game/defs.h\"\n")
            .add_file("4_World\\mid_world.c", b"void CF_World() {}\n")
            .build();
        let vpp_pbo = SyntheticPboBuilder::new()
            .with_prefix("VPPAdminTools")
            .add_file("3_Game\\vpp_game.c", b"void VPP_Game() {}\n")
            .add_file("5_Mission\\vpp_mission.c", b"void VPP_Mission() {}\n")
            .build();

        let mut out = ExtractedModScripts::default();
        extract_pbo_scripts_from_bytes(
            &cf_pbo.pbo_bytes,
            "@CF",
            0,
            "scripts.pbo",
            &ScriptExtractLimits::default(),
            &mut out,
        )
        .unwrap();
        extract_pbo_scripts_from_bytes(
            &vpp_pbo.pbo_bytes,
            "@VPPAdminTools",
            1,
            "VPPAdminTools.pbo",
            &ScriptExtractLimits::default(),
            &mut out,
        )
        .unwrap();
        out.sort_deterministic();

        let paths: Vec<&str> = out.scripts.iter().map(|s| s.virtual_path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "JM/CF/Scripts/3_Game/a_core.c",
                "VPPAdminTools/3_Game/vpp_game.c",
                "JM/CF/Scripts/4_World/mid_world.c",
                "JM/CF/Scripts/5_Mission/z_mission.c",
                "VPPAdminTools/5_Mission/vpp_mission.c",
            ]
        );
        assert!(out.includes.contains_key("JM/CF/Scripts/3_Game/defs.h"));
        assert!(out.includes.contains_key("JM\\CF\\Scripts\\3_Game\\defs.h"));
        assert!(out.includes.contains_key("3_Game/defs.h"));
        assert_eq!(out.pbo_files_scanned, 2);
    }

    #[test]
    fn no_file_patching_controls_loose_script_overrides() {
        let root = unique_temp_dir("file_patching");
        let mod_dir = root.join("@CF");
        fs::create_dir_all(mod_dir.join("addons")).unwrap();
        fs::create_dir_all(mod_dir.join("keys")).unwrap();
        fs::create_dir_all(mod_dir.join("3_Game")).unwrap();
        fs::create_dir_all(root.join("dta")).unwrap();
        fs::create_dir_all(root.join("keys")).unwrap();

        let pbo = SyntheticPboBuilder::new()
            .with_prefix("@CF")
            .add_file("3_Game\\cf_init.c", b"void CF_Init() { Print(1); }\n")
            .build();
        let sig = pbo.sign_bisign(&TEST_KEYPAIR_CF, "cf_test", 3);
        fs::write(mod_dir.join("addons/scripts.pbo"), &pbo.pbo_bytes).unwrap();
        fs::write(
            mod_dir.join("addons/scripts.pbo.cf_test.bisign"),
            &sig.bisign_bytes,
        )
        .unwrap();
        fs::write(mod_dir.join("keys/cf_test.bikey"), &sig.bikey_bytes).unwrap();
        fs::write(root.join("dta/bin.pbo"), &pbo.pbo_bytes).unwrap();
        fs::write(root.join("keys/cf_test.bikey"), &sig.bikey_bytes).unwrap();
        // Loose override file with the same virtual path `@CF/3_Game/cf_init.c`.
        fs::write(
            mod_dir.join("3_Game/cf_init.c"),
            b"void CF_Init() { Print(999); }\n",
        )
        .unwrap();

        let scan = scan_server_mods(&root, 2, &["@CF".to_owned()], &[]);
        assert_eq!(scan.loaded_mods.len(), 1);

        let patched = extract_mod_scripts(
            &root,
            None,
            &scan.loaded_mods,
            false,
            &ScriptExtractLimits::default(),
        );
        assert_eq!(patched.scripts.len(), 1);
        assert!(patched.scripts[0].is_loose_override);
        assert!(patched.scripts[0].source.contains("999"));

        let locked = extract_mod_scripts(
            &root,
            None,
            &scan.loaded_mods,
            true,
            &ScriptExtractLimits::default(),
        );
        assert_eq!(locked.scripts.len(), 1);
        assert!(!locked.scripts[0].is_loose_override);
        assert!(locked.scripts[0].source.contains("Print(1)"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn strict_scan_does_not_discard_a_missing_required_mod() {
        let root = unique_temp_dir("required_mod");
        for dir in ["addons", "dta"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        let pbo = SyntheticPboBuilder::new()
            .with_prefix("Test")
            .add_file("config.cpp", b"class CfgPatches {};")
            .build();
        fs::write(root.join("dta/test.pbo"), &pbo.pbo_bytes).unwrap();
        assert!(scan_server_mods(&root, 2, &[], &[]).engine.is_some());
        let missing = ["@Missing".to_owned()];
        assert!(scan_server_mods(&root, 2, &missing, &[]).engine.is_none());
        assert!(scan_server_mods(&root, 2, &[], &missing).engine.is_none());
        assert!(scan_server_mods(&root, 0, &missing, &[]).engine.is_some());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workshop_fallback_and_symlinked_bikey_discovery() {
        let root = unique_temp_dir("workshop_symlink");
        let ext_mod = root.join("steam_content/1559212036");
        let server_root = root.join("server");
        fs::create_dir_all(ext_mod.join("addons")).unwrap();
        fs::create_dir_all(ext_mod.join("keys")).unwrap();
        fs::create_dir_all(server_root.join("dta")).unwrap();
        fs::create_dir_all(server_root.join("keys")).unwrap();
        fs::create_dir_all(server_root.join("!Workshop")).unwrap();

        let pbo = SyntheticPboBuilder::new()
            .with_prefix("JM\\CF\\Scripts")
            .add_file("config.cpp", b"class CfgPatches { class JM_CF_Scripts {}; };")
            .build();
        let sig = pbo.sign_bisign(&TEST_KEYPAIR_CF, "cf_sym", 3);
        fs::write(ext_mod.join("meta.cpp"), "publishedid = 1559212036;\n").unwrap();
        fs::write(ext_mod.join("addons/scripts.pbo"), &pbo.pbo_bytes).unwrap();
        fs::write(
            ext_mod.join("addons/scripts.pbo.cf_sym.bisign"),
            &sig.bisign_bytes,
        )
        .unwrap();
        fs::write(ext_mod.join("keys/cf_sym.bikey"), &sig.bikey_bytes).unwrap();
        fs::write(server_root.join("dta/bin.pbo"), &pbo.pbo_bytes).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&ext_mod, server_root.join("!Workshop/@CF")).unwrap();
            std::os::unix::fs::symlink(
                ext_mod.join("keys/cf_sym.bikey"),
                server_root.join("keys/cf_sym.bikey"),
            )
            .unwrap();
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(server_root.join("!Workshop/@CF/addons")).unwrap();
            fs::create_dir_all(server_root.join("!Workshop/@CF/keys")).unwrap();
            fs::copy(
                ext_mod.join("meta.cpp"),
                server_root.join("!Workshop/@CF/meta.cpp"),
            )
            .unwrap();
            fs::copy(
                ext_mod.join("addons/scripts.pbo"),
                server_root.join("!Workshop/@CF/addons/scripts.pbo"),
            )
            .unwrap();
            fs::copy(
                ext_mod.join("addons/scripts.pbo.cf_sym.bisign"),
                server_root.join("!Workshop/@CF/addons/scripts.pbo.cf_sym.bisign"),
            )
            .unwrap();
            fs::copy(
                ext_mod.join("keys/cf_sym.bikey"),
                server_root.join("keys/cf_sym.bikey"),
            )
            .unwrap();
        }

        // `-mod=@CF` resolves automatically to `<server_root>/!Workshop/@CF`.
        let scan = scan_server_mods(&server_root, 2, &["@CF".to_owned()], &[]);
        assert_eq!(scan.mods_loaded, vec!["@CF"]);
        assert_eq!(scan.client_mods_meta, vec![("@CF".to_owned(), Some(1_559_212_036))]);
        let engine = scan.engine.expect("engine available");
        assert!(engine.policy().allowed_bikeys.get_by_name("cf_sym").is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn utf8_multibyte_paths_and_traversal_never_panic() {
        // Multibyte UTF-8 where `norm_prefix.len()` lands inside a UTF-8 codepoint must not panic.
        assert_eq!(join_virtual_path("ab", "€€€/3_Game/x.c"), "ab/€€€/3_Game/x.c");
        assert!(!has_ascii_suffix_ci("€", b".pbo"));
        assert!(!has_ascii_suffix_ci("€€", b".bikey"));
        assert!(has_ascii_suffix_ci("mod_é.PBO", b".pbo"));
        assert!(!is_safe_virtual_member_path("../escape.c"));
        assert!(!is_safe_virtual_member_path("C:\\evil.c"));
        assert!(!is_safe_virtual_member_path("/abs.c"));
    }

    #[test]
    fn tick_mod_vm_advances_game_time_without_queued_callbacks() {
        let init_c = r#"
class TimeTestMission : MissionServer {
    bool scheduled_once = false;
    void OnLater() {
        Print("later@" + GetGame().GetTime().ToString());
    }
    override void OnUpdate(float timeslice) {
        int now = GetGame().GetTime();
        Print("tick@" + now.ToString());
        if (!scheduled_once && now >= 500) {
            scheduled_once = true;
            GetGame().GetCallQueue(CALL_CATEGORY_SYSTEM).CallLater(OnLater, 100, false);
        }
    }
}
Mission CreateCustomMission(string path) {
    return new TimeTestMission();
}
"#;
        let bundle = AssembledModBundle {
            mod_sources: Vec::new(),
            includes: HashMap::new(),
            init_c_path: None,
            init_c_source: init_c.to_owned(),
            has_disk_init_c: true,
            extracted: ExtractedModScripts::default(),
            has_cf: false,
            has_vpp: false,
        };
        let (prog, used_disk) = compile_mod_script_bundle(&bundle);
        assert!(used_disk);

        let mut vm = EnforceVmRuntime::new(8192);
        let mut ctx = VmExecContext::default();
        let mut router = ModRpcRouter::new(Vec::<String>::new());
        initialize_mod_vm(
            &prog,
            &mut vm,
            &mut ctx,
            &mut router,
            "mpmissions\\dayzOffline.chernarusplus",
        );
        assert_eq!(vm.pending_call_queue_len(), 0);
        assert_eq!(ctx.game_time_ms, 0);

        // No callbacks queued: clock still advances on every tick.
        assert_eq!(tick_mod_vm(&prog, &mut vm, &mut ctx, 250, true), 1);
        assert_eq!(ctx.game_time_ms, 250);
        assert_eq!(vm.pending_call_queue_len(), 0);

        // Second empty tick reaches 500ms and schedules intermittent CallLater(+100ms).
        assert_eq!(tick_mod_vm(&prog, &mut vm, &mut ctx, 250, true), 1);
        assert_eq!(ctx.game_time_ms, 500);
        assert_eq!(vm.pending_call_queue_len(), 1);

        // Partial tick (50ms) advances clock to 550ms before callback is due.
        assert_eq!(tick_mod_vm(&prog, &mut vm, &mut ctx, 50, true), 1);
        assert_eq!(ctx.game_time_ms, 550);
        assert_eq!(vm.pending_call_queue_len(), 1);

        // Next 50ms fires the intermittent CallLater at 600ms and runs OnUpdate.
        assert_eq!(tick_mod_vm(&prog, &mut vm, &mut ctx, 50, true), 2);
        assert_eq!(ctx.game_time_ms, 600);
        assert_eq!(vm.pending_call_queue_len(), 0);

        // Empty queue afterwards continues advancing the clock cleanly.
        assert_eq!(tick_mod_vm(&prog, &mut vm, &mut ctx, 300, true), 1);
        assert_eq!(ctx.game_time_ms, 900);

        assert_eq!(
            ctx.print_log,
            vec![
                "tick@250",
                "tick@500",
                "tick@550",
                "later@600",
                "tick@600",
                "tick@900",
            ]
        );
    }

    #[test]
    fn builtin_init_c_chains_super_into_pbo_modded_mission_server_without_disk_init() {
        use crate::synthetic_pbo::TEST_KEYPAIR_DAYZ;
        use dayz_config::cli_compat::DedicatedCliArgs;
        use dayz_enforce::script_vm::{DEFAULT_VM_MAX_STEPS, ModRpcDecision};

        let root = unique_temp_dir("builtin_init_super_chain");
        let persistence_dir = root.join("storage_1");
        let mission_dir = root.join("mpmissions/dayzOffline.chernarusplus");
        for d in [
            root.join("dta"),
            root.join("keys"),
            root.join("@CF/addons"),
            root.join("@CF/keys"),
            persistence_dir.clone(),
            mission_dir.clone(),
        ] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(root.join("dayz.gproj"), b"GameProject {}").unwrap();

        let bin_pbo = SyntheticPboBuilder::new()
            .with_prefix("bin")
            .add_file("config.cpp", b"class CfgPatches { class DZ_Data {}; };")
            .build();
        let bin_sig = bin_pbo.sign_bisign(&TEST_KEYPAIR_DAYZ, "dayz", 3);
        fs::write(root.join("dta/bin.pbo"), &bin_pbo.pbo_bytes).unwrap();
        fs::write(
            root.join("dta/bin.pbo.dayz.bisign"),
            &bin_sig.bisign_bytes,
        )
        .unwrap();
        fs::write(root.join("keys/dayz.bikey"), &bin_sig.bikey_bytes).unwrap();

        // Mirror `multiclient_stage12_pbo_enforce_vm_add_rpc_and_call_queue` verbatim,
        // without creating any `mpmissions/.../init.c` on disk.
        let cf_pbo = SyntheticPboBuilder::new()
            .with_prefix("JM\\CF\\Scripts")
            .add_file("config.cpp", b"class CfgPatches { class JM_CF_Scripts {}; };")
            .add_file("3_Game\\cf_tag.h", b"#define CF_STAGE12_TAG \"STAGE12_OK\"\n")
            .add_file(
                "5_Mission\\cf_stage12.c",
                br#"
#include "JM/CF/Scripts/3_Game/cf_tag.h"
modded class MissionServer {
    int m_TimerHits = 0;
    override void OnInit() {
        super.OnInit();
        GetRPCManager().AddRPC("Stage12Mod", "EchoNote", this);
        GetGame().GetCallQueue().CallLater(this.OnPulse, 100, false);
        Print(CF_STAGE12_TAG);
    }
    void OnPulse() {
        m_TimerHits++;
        Print("STAGE12_PULSE_OK");
    }
    void EchoNote(CallType type, ParamsReadContext ctx, PlayerIdentity sender, Object target) {
        Param1<string> msg;
        if (ctx.Read(msg)) {
            PrintFormat("STAGE12_RPC:%1", msg.param1);
        }
    }
}
"#,
            )
            .build();
        let cf_sig = cf_pbo.sign_bisign(&TEST_KEYPAIR_CF, "cf_test", 3);
        fs::write(root.join("@CF/meta.cpp"), "publishedid = 1559212036;\n").unwrap();
        fs::write(root.join("@CF/addons/scripts.pbo"), &cf_pbo.pbo_bytes).unwrap();
        fs::write(
            root.join("@CF/addons/scripts.pbo.cf_test.bisign"),
            &cf_sig.bisign_bytes,
        )
        .unwrap();
        fs::write(root.join("@CF/keys/cf_test.bikey"), &cf_sig.bikey_bytes).unwrap();

        fs::write(
            mission_dir.join("cfgplayerspawnpoints.xml"),
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<playerspawnpoints>
  <fresh>
    <spawn_params>
      <min_dist_infected>30.0</min_dist_infected>
      <max_dist_infected>70.0</max_dist_infected>
      <min_dist_player>25.0</min_dist_player>
      <max_dist_player>70.0</max_dist_player>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
    </spawn_params>
    <generator_params>
      <grid_density>4</grid_density>
      <grid_width>40.0</grid_width>
      <grid_height>40.0</grid_height>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
      <min_steepness>-45.0</min_steepness>
      <max_steepness>45.0</max_steepness>
    </generator_params>
    <group_params>
      <enablegroups>true</enablegroups>
      <groups_as_regular>false</groups_as_regular>
      <lifetime>360.0</lifetime>
      <counter>-1</counter>
    </group_params>
    <generator_posbubbles>
      <group name="Coast">
        <pos x="13400.0" y="6.5" z="6200.0" />
      </group>
    </generator_posbubbles>
  </fresh>
</playerspawnpoints>"#,
        )
        .unwrap();
        fs::write(
            mission_dir.join("types.xml"),
            r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
        )
        .unwrap();
        fs::write(
            root.join("serverDZ.cfg"),
            "hostname=\"Stage12 Builtin Init\"; maxPlayers=8; verifySignatures=2; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
        )
        .unwrap();

        let cfg = DedicatedServerConfig::load_from_server_root(
            &root,
            DedicatedCliArgs {
                config_path: Some(root.join("serverDZ.cfg")),
                persistence_dir: Some(persistence_dir),
                mods: vec!["@CF".to_owned()],
                verify_signatures: Some(2),
                no_file_patching: true,
                ..Default::default()
            },
        )
        .unwrap();

        let scan = scan_server_mods(&root, 2, cfg.mods(), cfg.server_mods());
        let bundle = assemble_mod_script_bundle(
            &cfg,
            Some(&root),
            &scan.loaded_mods,
            &ScriptExtractLimits::default(),
        );
        assert!(
            !bundle.has_disk_init_c,
            "test must exercise VANILLA_BUILTIN_INIT_C fallback without disk init.c"
        );
        let (prog, used_disk_init) = compile_mod_script_bundle(&bundle);
        assert!(!used_disk_init);

        let mut vm = EnforceVmRuntime::new(DEFAULT_VM_MAX_STEPS);
        let mut ctx = VmExecContext::default();
        let mut router = build_mod_rpc_router(&cfg);
        let executed = initialize_mod_vm(
            &prog,
            &mut vm,
            &mut ctx,
            &mut router,
            "mpmissions\\dayzOffline.chernarusplus",
        );
        assert!(executed >= 1);
        assert!(
            ctx.print_log.iter().any(|l| l == "STAGE12_OK"),
            "CustomMission::OnInit must chain super.OnInit() into modded MissionServer; log={:?}",
            ctx.print_log
        );
        assert_eq!(ctx.world_date.year, 2026);
        assert_eq!(ctx.world_date.month, 10);
        assert_eq!(ctx.world_date.day, 25);
        assert_eq!(ctx.world_date.hour, 9);
        assert_eq!(ctx.world_date.minute, 0);
        assert_eq!(vm.pending_call_queue_len(), 1);

        let params = vec![ModParamValue::Str("hello-vm".into())];
        let decision = router.dispatch("76561198000001000", "Stage12Mod", "EchoNote", &params);
        assert_eq!(
            decision,
            ModRpcDecision::AllowedCfScript {
                mod_name: "Stage12Mod".to_owned(),
                func_name: "EchoNote".to_owned(),
            }
        );
        let rpc_layers = dispatch_allowed_cf_rpc_to_vm(
            &prog,
            &mut vm,
            &mut ctx,
            "Stage12Mod",
            "EchoNote",
            "76561198000001000",
            &params,
        );
        assert_eq!(rpc_layers, 1);
        assert!(
            ctx.print_log.iter().any(|l| l == "STAGE12_RPC:hello-vm"),
            "print_log={:?}",
            ctx.print_log
        );

        let tick_hits = tick_mod_vm(&prog, &mut vm, &mut ctx, 150, false);
        assert_eq!(tick_hits, 1);
        assert!(
            ctx.print_log.iter().any(|l| l == "STAGE12_PULSE_OK"),
            "print_log={:?}",
            ctx.print_log
        );

        // Standalone VANILLA_BUILTIN_INIT_C with zero mods must also execute all super.* hooks cleanly.
        let standalone_prog = CompiledScriptProgram::compile_mission_init(VANILLA_BUILTIN_INIT_C)
            .expect("standalone builtin init.c compiles");
        let mut standalone_vm = EnforceVmRuntime::new(DEFAULT_VM_MAX_STEPS);
        let mut standalone_ctx = VmExecContext::default();
        let mut standalone_router = ModRpcRouter::new(Vec::<String>::new());
        let standalone_init = initialize_mod_vm(
            &standalone_prog,
            &mut standalone_vm,
            &mut standalone_ctx,
            &mut standalone_router,
            "mpmissions\\dayzOffline.chernarusplus",
        );
        assert_eq!(standalone_init, 1);
        assert_eq!(standalone_ctx.world_date.year, 2026);
        assert_eq!(standalone_ctx.world_date.month, 10);
        assert_eq!(standalone_ctx.world_date.day, 25);
        assert_eq!(standalone_ctx.world_date.hour, 9);
        assert_eq!(standalone_ctx.world_date.minute, 0);

        standalone_ctx.player_uid = "76561198000009999".to_owned();
        standalone_vm
            .run_mission_hook(&standalone_prog, "StartingEquipSetup", &mut standalone_ctx)
            .expect("StartingEquipSetup succeeds");
        assert!(
            standalone_ctx
                .starting_inventory
                .iter()
                .any(|item| item == "BandageDressing"),
            "starting_inventory={:?}",
            standalone_ctx.starting_inventory
        );
        standalone_vm
            .run_mission_hook(&standalone_prog, "OnClientReady", &mut standalone_ctx)
            .expect("OnClientReady succeeds");
        standalone_vm
            .run_mission_hook(&standalone_prog, "OnClientDisconnected", &mut standalone_ctx)
            .expect("OnClientDisconnected succeeds");

        let _ = fs::remove_dir_all(&root);
    }
}
