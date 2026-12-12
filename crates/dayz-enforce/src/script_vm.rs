//! Full Sandboxed Enforce Script Language & VM (`CompiledScriptProgram`, `EnforceVmRuntime`)
//! and fail-closed `@CF` / `@VPPAdminTools` mod RPC router (`ModRpcRouter`).
//!
//! Supports Steam Workshop `.c` Enforce script compilation & execution including:
//! - Preprocessor (`#define`, `#undef`, `#ifdef`/`#ifndef`/`#if`/`#elif`/`#else`/`#endif`, `#include`)
//! - Full AST & Parser (`enum`, `typedef`, `proto`/`native`, inheritance, `modded class`, generics,
//!   `foreach`, `switch`, constructors/destructors, `out`/`inout`, default args, full operators)
//! - OOP & Standard Library runtime (`array<T>`, `map<K,V>`, `set<T>`, `Param1`..`Param4`,
//!   `Class.CastTo`, `string`, `Math`, `vector`, `PrintFormat`, `Type`/`typename`, and full
//!   `init.c` / `MissionServer` / `GetGame` / `GetHive` / `GetCEApi` / `PlayerBase` / `GetRPCManager` / `CallQueue`)
//! - Strict sandbox bounds: fuel (`max_steps`), call depth, heap object limit, include depth & cycle checks,
//!   and macro expansion limits.

pub mod ast;
pub mod parser;
pub mod preprocessor;
pub mod runtime;
pub mod stdlib;

pub use preprocessor::{
    DEFAULT_MAX_INCLUDE_DEPTH, DEFAULT_MAX_MACRO_EXPANSIONS, DEFAULT_MAX_PREPROCESSED_BYTES,
    PreprocessError, PreprocessorConfig, ScriptIncludeResolver, VirtualIncludeMap,
    preprocess_source,
};
pub use runtime::{ClassId, DEFAULT_MAX_HEAP_OBJECTS, FuncId, ObjId, RuntimeProgram};

use crate::mission_server::WorldDate;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fmt,
};

pub const DEFAULT_VM_MAX_STEPS: u32 = 4096;
pub const MAX_VM_CALL_DEPTH: usize = 32;
pub const MAX_VM_PRINT_LINES: usize = 128;

/// Interned string handle produced during script compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StrId(pub u32);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StringInterner {
    strings: Vec<String>,
    lookup: HashMap<String, StrId>,
}

impl StringInterner {
    pub fn intern(&mut self, s: &str) -> StrId {
        if let Some(&id) = self.lookup.get(s) {
            return id;
        }
        let id = StrId(self.strings.len() as u32);
        let owned = s.to_string();
        self.strings.push(owned.clone());
        self.lookup.insert(owned, id);
        id
    }

    pub fn get(&self, id: StrId) -> &str {
        self.strings
            .get(id.0 as usize)
            .map(String::as_str)
            .unwrap_or("")
    }

    #[inline]
    pub fn get_id(&self, s: &str) -> Option<StrId> {
        self.lookup.get(s).copied()
    }

    pub fn len(&self) -> usize {
        self.strings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptCompileError {
    Tokenize { offset: usize, message: String },
    Parse { offset: usize, message: String },
    Preprocess { message: String },
}

impl fmt::Display for ScriptCompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tokenize { offset, message } => {
                write!(f, "script tokenize error at byte {offset}: {message}")
            }
            Self::Parse { offset, message } => {
                write!(f, "script parse error at byte {offset}: {message}")
            }
            Self::Preprocess { message } => {
                write!(f, "script preprocess error: {message}")
            }
        }
    }
}

impl std::error::Error for ScriptCompileError {}

impl From<PreprocessError> for ScriptCompileError {
    fn from(err: PreprocessError) -> Self {
        Self::Preprocess {
            message: err.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmExecError {
    FuelExhausted { steps: u32, max_steps: u32 },
    CallDepthExceeded { depth: usize, max_depth: usize },
    HeapLimitExceeded { objects: usize, max_objects: usize },
    StackUnderflow,
    InvalidJumpTarget(usize),
    RuntimeError(String),
}

impl fmt::Display for VmExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FuelExhausted { steps, max_steps } => {
                write!(f, "Enforce VM fuel exhausted ({steps} > {max_steps} steps)")
            }
            Self::CallDepthExceeded { depth, max_depth } => {
                write!(f, "Enforce VM call depth {depth} exceeded {max_depth}")
            }
            Self::HeapLimitExceeded {
                objects,
                max_objects,
            } => {
                write!(
                    f,
                    "Enforce VM heap object limit exceeded ({objects} >= {max_objects})"
                )
            }
            Self::StackUnderflow => write!(f, "Enforce VM operand stack underflow"),
            Self::InvalidJumpTarget(pc) => write!(f, "Enforce VM invalid jump target {pc}"),
            Self::RuntimeError(msg) => write!(f, "Enforce VM runtime error: {msg}"),
        }
    }
}

impl std::error::Error for VmExecError {}

/// Single mod script unit in deterministic load order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModScriptSource {
    pub mod_name: String,
    pub source: String,
}

impl ModScriptSource {
    pub fn new(mod_name: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            mod_name: mod_name.into(),
            source: source.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuiltinMethod {
    GetGame,
    GetWorld,
    GetDate,
    SetDate,
    CreateHive,
    InitOffline,
    CreatePlayer,
    SelectPlayer,
    CastTo,
    FindAttachmentBySlotName,
    GetInventory,
    CreateInInventory,
    SetHealth,
    SetHealth01,
    SetQuickBarEntityShortcut,
    RandomInt,
    RandomFloat,
    RandomFloatInclusive,
    GetRpcManager,
    SendRpc,
    Print,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    Neg,
    Not,
}

/// Legacy flat VM instruction enum retained for backwards API compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum VmOp {
    PushNull,
    PushBool(bool),
    PushInt(i64),
    PushFloat(f64),
    PushStr(StrId),
    LoadLocal(u16),
    StoreLocal(u16),
    BuildArray(usize),
    IndexGet,
    Binary(BinaryOp),
    Unary(UnaryOp),
    Pop,
    Jump(usize),
    JumpIfFalse(usize),
    CallBuiltin {
        method: BuiltinMethod,
        argc: u8,
        out_slots: [Option<u16>; 5],
    },
    CallLocalMethod {
        name: StrId,
        argc: u8,
    },
    CallSuper {
        method: StrId,
        argc: u8,
    },
    Return {
        has_value: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledFunction {
    pub origin_mod: String,
    pub class_id: StrId,
    pub class_name: String,
    pub method_name: String,
    pub param_slots: Vec<u16>,
    pub local_count: usize,
    pub ops: Vec<VmOp>,
}

/// Immutable startup-compiled program containing mission `init.c`, full OOP class registry,
/// enums/typedefs, and ordered mod override chains.
#[derive(Debug, Clone)]
pub struct CompiledScriptProgram {
    pub interner: StringInterner,
    pub functions: Vec<CompiledFunction>,
    /// Ordered layer indices `[base_mod_0, ..., custom_mission]` per `(class, method)`.
    pub method_chains: HashMap<(String, String), Vec<usize>>,
    chains_by_id: HashMap<(StrId, StrId), Vec<usize>>,
    hook_on_init: Vec<usize>,
    hook_create_character: Vec<usize>,
    hook_starting_equip_setup: Vec<usize>,
    hook_on_client_ready: Vec<usize>,
    hook_on_client_disconnected: Vec<usize>,
    hook_on_update: Vec<usize>,
    pub mods_compiled: Vec<String>,
    runtime_program: RuntimeProgram,
}

impl CompiledScriptProgram {
    /// Compiles vanilla or custom mission `init.c` standalone.
    pub fn compile_mission_init(init_source: &str) -> Result<Self, ScriptCompileError> {
        Self::compile_bundle(&[], init_source)
    }

    /// Compiles ordered `mods` (`@CF` -> `@VPPAdminTools` -> ...) followed by mission `init.c`.
    pub fn compile_bundle(
        mods: &[ModScriptSource],
        init_source: &str,
    ) -> Result<Self, ScriptCompileError> {
        Self::compile_bundle_with_config(mods, init_source, &PreprocessorConfig::default(), None)
    }

    /// Compiles ordered `mods` and `init_source` with a virtual `#include` map (e.g. PBO-extracted `.c` files).
    pub fn compile_bundle_with_includes(
        mods: &[ModScriptSource],
        init_source: &str,
        includes: &HashMap<String, String>,
    ) -> Result<Self, ScriptCompileError> {
        let vmap = VirtualIncludeMap::from_map(includes);
        Self::compile_bundle_with_config(
            mods,
            init_source,
            &PreprocessorConfig::default(),
            Some(&vmap),
        )
    }

    /// Compiles ordered `mods` and `init_source` with both virtual `#include` files and custom `#define`s.
    pub fn compile_bundle_with_defines(
        mods: &[ModScriptSource],
        init_source: &str,
        includes: &HashMap<String, String>,
        defines: &HashMap<String, String>,
    ) -> Result<Self, ScriptCompileError> {
        let vmap = VirtualIncludeMap::from_map(includes);
        let cfg = PreprocessorConfig::default().with_defines(defines);
        Self::compile_bundle_with_config(mods, init_source, &cfg, Some(&vmap))
    }

    /// Compiles ordered `mods` and `init_source` using explicit [`PreprocessorConfig`] and [`ScriptIncludeResolver`].
    pub fn compile_bundle_with_config(
        mods: &[ModScriptSource],
        init_source: &str,
        config: &PreprocessorConfig,
        resolver: Option<&dyn ScriptIncludeResolver>,
    ) -> Result<Self, ScriptCompileError> {
        let mut units = Vec::with_capacity(mods.len() + 1);
        let mut mods_compiled = Vec::with_capacity(mods.len());

        for m in mods {
            mods_compiled.push(m.mod_name.clone());
            let preprocessed = preprocess_source(&m.source, config, resolver)?;
            if !preprocessed.trim().is_empty() {
                units.push(parser::parse_program_unit(&m.mod_name, &preprocessed)?);
            }
        }

        if !init_source.trim().is_empty() {
            let preprocessed = preprocess_source(init_source, config, resolver)?;
            if !preprocessed.trim().is_empty() {
                units.push(parser::parse_program_unit("init.c", &preprocessed)?);
            }
        }

        let mut interner = StringInterner::default();
        let mut functions = Vec::new();
        let mut method_chains = HashMap::new();
        let runtime_program =
            runtime::build_runtime_program(&units, &mut interner, &mut functions, &mut method_chains)?;

        let mut chains_by_id = HashMap::with_capacity(method_chains.len());
        for ((cls, meth), chain) in &method_chains {
            let cid = interner.intern(cls);
            let mid = interner.intern(meth);
            chains_by_id.insert((cid, mid), chain.clone());
        }

        let take_mission = |name: &str| -> Vec<usize> {
            method_chains
                .get(&("MissionServer".to_string(), name.to_string()))
                .cloned()
                .unwrap_or_default()
        };
        let hook_on_init = take_mission("OnInit");
        let hook_create_character = take_mission("CreateCharacter");
        let hook_starting_equip_setup = take_mission("StartingEquipSetup");
        let hook_on_client_ready = take_mission("OnClientReady");
        let hook_on_client_disconnected = take_mission("OnClientDisconnected");
        let hook_on_update = take_mission("OnUpdate");

        Ok(Self {
            interner,
            functions,
            method_chains,
            chains_by_id,
            hook_on_init,
            hook_create_character,
            hook_starting_equip_setup,
            hook_on_client_ready,
            hook_on_client_disconnected,
            hook_on_update,
            mods_compiled,
            runtime_program,
        })
    }

    pub fn runtime_program(&self) -> &RuntimeProgram {
        &self.runtime_program
    }

    pub fn op_count(&self) -> usize {
        self.runtime_program.total_nodes
    }

    pub fn has_hook(&self, class_name: &str, method_name: &str) -> bool {
        !self.resolve_chain(class_name, method_name).is_empty()
    }

    pub fn has_class(&self, class_name: &str) -> bool {
        self.runtime_program.lookup_class(class_name).is_some()
    }

    pub fn has_global_function(&self, func_name: &str) -> bool {
        self.interner
            .get_id(func_name)
            .is_some_and(|id| self.runtime_program.global_functions.contains_key(&id))
    }

    pub fn class_names(&self) -> Vec<String> {
        self.runtime_program
            .classes
            .iter()
            .map(|c| c.name.clone())
            .collect()
    }

    pub fn enum_value(&self, enum_name: Option<&str>, variant_name: &str) -> Option<i64> {
        match enum_name {
            Some(en) => self
                .runtime_program
                .scoped_enums
                .get(&(en.to_string(), variant_name.to_string()))
                .copied(),
            None => self.runtime_program.unscoped_enums.get(variant_name).copied(),
        }
    }

    /// Zero-allocation slice lookup for pre-resolved `MissionServer` lifecycle hooks.
    #[inline]
    pub fn resolve_mission_chain(&self, method_name: &str) -> &[usize] {
        match method_name {
            "OnInit" => &self.hook_on_init,
            "StartingEquipSetup" => &self.hook_starting_equip_setup,
            "OnClientReady" => &self.hook_on_client_ready,
            "OnClientDisconnected" => &self.hook_on_client_disconnected,
            "OnUpdate" => &self.hook_on_update,
            "CreateCharacter" => &self.hook_create_character,
            _ => self.resolve_chain("MissionServer", method_name),
        }
    }

    /// Zero-allocation slice lookup using interned `(class_id, method_id)` handles.
    #[inline]
    pub fn resolve_chain(&self, class_name: &str, method_name: &str) -> &[usize] {
        if let (Some(cid), Some(mid)) = (
            self.interner.get_id(class_name),
            self.interner.get_id(method_name),
        ) && let Some(chain) = self.chains_by_id.get(&(cid, mid))
        {
            return chain.as_slice();
        }
        let norm = normalize_class_str(class_name);
        if let (Some(cid), Some(mid)) = (
            self.interner.get_id(norm),
            self.interner.get_id(method_name),
        ) && let Some(chain) = self.chains_by_id.get(&(cid, mid))
        {
            return chain.as_slice();
        }
        &[]
    }
}

#[inline]
fn normalize_class_str(class_name: &str) -> &str {
    if class_name.eq_ignore_ascii_case("CustomMission")
        || class_name.eq_ignore_ascii_case("MissionServer")
        || class_name.eq_ignore_ascii_case("MissionBase")
    {
        "MissionServer"
    } else if class_name.is_empty() {
        "Global"
    } else {
        class_name
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObjectKind {
    Game,
    World,
    Hive,
    Player,
    Inventory,
    Item(StrId),
    DynItem(usize),
    Math,
    ClassNs,
    RpcManager,
}

/// Dynamic parameter value passed to `@CF`, `@VPPAdminTools`, or Enforce VM script hooks & RPCs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ModParamValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Vec3([f32; 3]),
}

/// Recorded `@CF::RPCManager` dispatch emitted during script execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfRpcCall {
    pub mod_name: String,
    pub func_name: String,
    pub params: Vec<ModParamValue>,
}

/// Authoritative host state exposed to sandboxed [`EnforceVmRuntime`] hooks.
///
/// All fields remain `pub` so downstream crates can use struct-update syntax (`..VmExecContext::default()`).
#[derive(Debug, Clone)]
pub struct VmExecContext {
    pub world_date: WorldDate,
    pub date_changed: bool,
    pub hive_initialized: bool,
    pub hive_online: bool,
    pub player_uid: String,
    pub player_name: String,
    pub player_health01: f32,
    pub player_position: [f32; 3],
    pub player_orientation: [f32; 3],
    pub selected_player_uid: Option<String>,
    pub starting_inventory: Vec<String>,
    pub player_attachments: Vec<(String, String)>,
    pub item_healths: Vec<(String, f32)>,
    pub quickbar_shortcuts: Vec<(String, i32)>,
    pub spawned_objects: Vec<(String, [f32; 3])>,
    pub deleted_objects: Vec<String>,
    pub player_messages: Vec<(String, String)>,
    pub print_log: Vec<String>,
    pub emitted_cf_rpcs: Vec<CfRpcCall>,
    pub registered_rpcs: Vec<(String, String)>,
    pub ce_api_calls: Vec<String>,
    pub game_time_ms: u64,
    pub rng_state: u64,
}

impl Default for VmExecContext {
    fn default() -> Self {
        Self {
            world_date: WorldDate::new(2026, 9, 20, 12, 0),
            date_changed: false,
            hive_initialized: false,
            hive_online: false,
            player_uid: String::new(),
            player_name: String::new(),
            player_health01: 1.0,
            player_position: [0.0; 3],
            player_orientation: [0.0; 3],
            selected_player_uid: None,
            starting_inventory: Vec::new(),
            player_attachments: Vec::new(),
            item_healths: Vec::new(),
            quickbar_shortcuts: Vec::new(),
            spawned_objects: Vec::new(),
            deleted_objects: Vec::new(),
            player_messages: Vec::new(),
            print_log: Vec::new(),
            emitted_cf_rpcs: Vec::new(),
            registered_rpcs: Vec::new(),
            ce_api_calls: Vec::new(),
            game_time_ms: 0,
            rng_state: 0x5EED_C0DE_1644_2301,
        }
    }
}

impl VmExecContext {
    pub fn next_rand_u64(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn random_int(&mut self, min_incl: i64, max_excl: i64) -> i64 {
        if max_excl <= min_incl {
            return min_incl;
        }
        let span = (max_excl - min_incl) as u64;
        min_incl + (self.next_rand_u64() % span) as i64
    }

    pub fn random_float(&mut self, min: f64, max: f64, inclusive_one: bool) -> f64 {
        if !min.is_finite() || !max.is_finite() || max <= min {
            return min;
        }
        let raw = if inclusive_one {
            ((self.next_rand_u64() >> 11) as f64) / ((1u64 << 53) - 1) as f64
        } else {
            ((self.next_rand_u64() >> 11) as f64) / (1u64 << 53) as f64
        };
        min + raw * (max - min)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VmRuntimeTelemetry {
    pub hooks_executed: u64,
    pub steps_executed: u64,
    pub fuel_cutoffs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmHookOutcome {
    pub executed_layers: usize,
    pub steps_used: u32,
}

/// Fuel-bounded, heap-bounded sandboxed Enforce VM executing pre-compiled OOP scripts & hooks.
#[derive(Debug, Clone)]
pub struct EnforceVmRuntime {
    core: runtime::VmCore,
}

impl Default for EnforceVmRuntime {
    fn default() -> Self {
        Self::new(DEFAULT_VM_MAX_STEPS)
    }
}

impl EnforceVmRuntime {
    pub fn new(max_steps: u32) -> Self {
        Self {
            core: runtime::VmCore::new(max_steps),
        }
    }

    pub fn max_steps(&self) -> u32 {
        self.core.max_steps
    }

    pub fn set_max_steps(&mut self, max_steps: u32) {
        self.core.max_steps = max_steps.max(1);
    }

    pub fn set_max_heap_objects(&mut self, max_objects: usize) {
        self.core.max_heap_objects = max_objects.max(1);
    }

    pub fn set_max_dyn_strs(&mut self, max_dyn_strs: usize) {
        self.core.max_dyn_strs = max_dyn_strs.max(1);
    }

    pub fn set_max_dyn_str_bytes(&mut self, max_bytes: usize) {
        self.core.max_dyn_str_bytes = max_bytes.max(1);
    }

    pub fn set_max_call_depth(&mut self, max_depth: usize) {
        self.core.max_call_depth = max_depth.max(1);
    }

    pub fn telemetry(&self) -> VmRuntimeTelemetry {
        self.core.telemetry
    }

    pub fn heap_live_objects(&self) -> usize {
        self.core.live_objects
    }

    pub fn live_dyn_strs(&self) -> usize {
        self.core.live_dyn_strs
    }

    pub fn live_dyn_str_bytes(&self) -> usize {
        self.core.live_dyn_str_bytes
    }

    pub fn dyn_str_pool_len(&self) -> usize {
        self.core.dyn_strs.len()
    }

    pub fn pending_call_queue_len(&self) -> usize {
        self.core.call_queue.len()
    }

    pub fn registered_rpcs(&self) -> Vec<(String, String)> {
        self.core
            .rpc_handlers
            .iter()
            .map(|r| (r.mod_name.clone(), r.func_name.clone()))
            .collect()
    }

    pub fn reset_runtime_state(&mut self) {
        self.core.bound_program_id = None;
    }

    /// Runs `main()` from `program` (typically CE init & date reset).
    pub fn run_main(
        &mut self,
        program: &CompiledScriptProgram,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.core
            .run_main(&program.runtime_program, &program.interner, ctx)
    }

    /// Invokes `CreateCustomMission(mission_path)` (or instantiates the mission class) as the active mission singleton.
    pub fn run_create_custom_mission(
        &mut self,
        program: &CompiledScriptProgram,
        mission_path: &str,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.core.run_create_custom_mission(
            &program.runtime_program,
            &program.interner,
            mission_path,
            ctx,
        )
    }

    /// Runs a `MissionServer` / `CustomMission` hook (`OnInit`, `StartingEquipSetup`, `OnClientReady`, etc.).
    pub fn run_mission_hook(
        &mut self,
        program: &CompiledScriptProgram,
        method_name: &str,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.core.run_mission_hook(
            &program.runtime_program,
            &program.interner,
            method_name,
            None,
            ctx,
        )
    }

    /// Runs a `MissionServer` / `CustomMission` hook passing explicit [`ModParamValue`] arguments.
    pub fn run_mission_hook_with_args(
        &mut self,
        program: &CompiledScriptProgram,
        method_name: &str,
        args: &[ModParamValue],
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.core.run_mission_hook_with_params(
            &program.runtime_program,
            &program.interner,
            method_name,
            args,
            ctx,
        )
    }

    /// Runs `CreateCharacter(identity, pos, ctx, characterName)` on the active mission instance.
    pub fn run_create_character(
        &mut self,
        program: &CompiledScriptProgram,
        uid: &str,
        name: &str,
        pos: [f32; 3],
        character_name: &str,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.core.run_create_character(
            &program.runtime_program,
            &program.interner,
            uid,
            name,
            pos,
            character_name,
            ctx,
        )
    }

    /// Runs `OnUpdate(float timeslice)` on the active mission instance.
    pub fn run_on_update(
        &mut self,
        program: &CompiledScriptProgram,
        timeslice_secs: f32,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        let args = [runtime::Val::Float(f64::from(timeslice_secs))];
        self.core.run_mission_hook(
            &program.runtime_program,
            &program.interner,
            "OnUpdate",
            Some(&args),
            ctx,
        )
    }

    /// Runs `OnEvent(EventType eventTypeId, Param params)` on the active mission instance.
    pub fn run_on_event(
        &mut self,
        program: &CompiledScriptProgram,
        event_type_id: i64,
        params: &[ModParamValue],
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.core.run_on_event(
            &program.runtime_program,
            &program.interner,
            event_type_id,
            params,
            ctx,
        )
    }

    /// Invokes a top-level global Enforce function by name and returns its result as [`ModParamValue`].
    pub fn call_global(
        &mut self,
        program: &CompiledScriptProgram,
        func_name: &str,
        args: &[ModParamValue],
        ctx: &mut VmExecContext,
    ) -> Result<(ModParamValue, VmHookOutcome), VmExecError> {
        self.core.call_global_fn(
            &program.runtime_program,
            &program.interner,
            func_name,
            args,
            ctx,
        )
    }

    /// Dispatches an incoming `@CF` / mod RPC directly into any Enforce handler registered via `GetRPCManager().AddRPC(...)`.
    pub fn dispatch_script_rpc(
        &mut self,
        program: &CompiledScriptProgram,
        mod_name: &str,
        func_name: &str,
        sender_uid: &str,
        params: &[ModParamValue],
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.core.dispatch_script_rpc(
            &program.runtime_program,
            &program.interner,
            mod_name,
            func_name,
            sender_uid,
            params,
            ctx,
        )
    }

    /// Advances game time by `elapsed_ms` and executes any due callbacks queued via `GetGame().GetCallQueue().CallLater(...)`.
    pub fn tick_call_queue(
        &mut self,
        program: &CompiledScriptProgram,
        elapsed_ms: u64,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.core.tick_call_queue(
            &program.runtime_program,
            &program.interner,
            elapsed_ms,
            ctx,
        )
    }
}

// ---------------------------------------------------------------------------
// Fail-closed @CF / @VPPAdminTools Mod RPC Router
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum VppAction {
    HealPlayer { target_uid: String },
    TeleportTo { target_uid: String, position: [f32; 3] },
    SpawnItem {
        target_uid: String,
        classname: String,
        quantity: u32,
    },
    SetTime {
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
    },
    GodMode { target_uid: String, enabled: bool },
    KickPlayer { target_uid: String, reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ModRpcDecision {
    AllowedCfScript {
        mod_name: String,
        func_name: String,
    },
    ExecutedVppAdmin(VppAction),
    DeniedUnauthorized {
        caller_steam64: String,
        mod_name: String,
        func_name: String,
    },
    DeniedInvalidArgs {
        mod_name: String,
        func_name: String,
        reason: &'static str,
    },
    DeniedUnknownRpc {
        mod_name: String,
        func_name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModRpcTelemetry {
    pub total_rpcs: u64,
    pub cf_routed: u64,
    pub vpp_allowed: u64,
    pub denied_unauthorized: u64,
    pub denied_invalid_args: u64,
    pub denied_unknown: u64,
}

/// Fail-closed router for `@CF` script RPCs and `@VPPAdminTools` admin commands.
///
/// Any `VPP*` RPC from a caller absent from the `SuperAdmins` Steam64 allowlist is
/// unconditionally denied with [`ModRpcDecision::DeniedUnauthorized`].
#[derive(Debug, Clone, Default)]
pub struct ModRpcRouter {
    super_admins: HashSet<String>,
    cf_registered_rpcs: HashSet<(String, String)>,
    allow_all_cf_namespace: bool,
    god_mode_uids: HashSet<String>,
    telemetry: ModRpcTelemetry,
}

impl ModRpcRouter {
    pub fn new(super_admins: impl IntoIterator<Item = String>) -> Self {
        let mut set = HashSet::new();
        for id in super_admins {
            let trimmed = id.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                set.insert(trimmed.to_string());
            }
        }
        Self {
            super_admins: set,
            cf_registered_rpcs: HashSet::new(),
            allow_all_cf_namespace: true,
            god_mode_uids: HashSet::new(),
            telemetry: ModRpcTelemetry::default(),
        }
    }

    pub fn is_super_admin(&self, steam64: &str) -> bool {
        let trimmed = steam64.trim();
        !trimmed.is_empty() && self.super_admins.contains(trimmed)
    }

    pub fn super_admins_len(&self) -> usize {
        self.super_admins.len()
    }

    pub fn is_god_mode(&self, target_uid: &str) -> bool {
        self.god_mode_uids.contains(target_uid)
    }

    pub fn telemetry(&self) -> ModRpcTelemetry {
        self.telemetry
    }

    pub fn register_cf_rpc(&mut self, mod_name: impl Into<String>, func_name: impl Into<String>) {
        self.cf_registered_rpcs.insert((
            mod_name.into().to_ascii_lowercase(),
            func_name.into().to_ascii_lowercase(),
        ));
    }

    /// Routes an incoming `@CF` or `@VPPAdminTools` mod RPC call fail-closed.
    pub fn dispatch(
        &mut self,
        caller_steam64: &str,
        mod_name: &str,
        func_name: &str,
        params: &[ModParamValue],
    ) -> ModRpcDecision {
        self.telemetry.total_rpcs += 1;

        if is_vpp_admin_rpc(mod_name, func_name) {
            if !self.is_super_admin(caller_steam64) {
                self.telemetry.denied_unauthorized += 1;
                return ModRpcDecision::DeniedUnauthorized {
                    caller_steam64: caller_steam64.trim().to_string(),
                    mod_name: mod_name.to_string(),
                    func_name: func_name.to_string(),
                };
            }
            return match parse_vpp_action(func_name, params) {
                Ok(Some(action)) => {
                    if let VppAction::GodMode {
                        ref target_uid,
                        enabled,
                    } = action
                    {
                        if enabled {
                            self.god_mode_uids.insert(target_uid.clone());
                        } else {
                            self.god_mode_uids.remove(target_uid);
                        }
                    }
                    self.telemetry.vpp_allowed += 1;
                    ModRpcDecision::ExecutedVppAdmin(action)
                }
                Ok(None) => {
                    self.telemetry.denied_unknown += 1;
                    ModRpcDecision::DeniedUnknownRpc {
                        mod_name: mod_name.to_string(),
                        func_name: func_name.to_string(),
                    }
                }
                Err(reason) => {
                    self.telemetry.denied_invalid_args += 1;
                    ModRpcDecision::DeniedInvalidArgs {
                        mod_name: mod_name.to_string(),
                        func_name: func_name.to_string(),
                        reason,
                    }
                }
            };
        }

        let key = (
            mod_name.to_ascii_lowercase(),
            func_name.to_ascii_lowercase(),
        );
        let is_cf_builtin = self.allow_all_cf_namespace
            && (mod_name.eq_ignore_ascii_case("CF")
                || mod_name.eq_ignore_ascii_case("@CF")
                || mod_name.eq_ignore_ascii_case("CF::RPCManager"));

        if is_cf_builtin || self.cf_registered_rpcs.contains(&key) {
            self.telemetry.cf_routed += 1;
            ModRpcDecision::AllowedCfScript {
                mod_name: mod_name.to_string(),
                func_name: func_name.to_string(),
            }
        } else {
            self.telemetry.denied_unknown += 1;
            ModRpcDecision::DeniedUnknownRpc {
                mod_name: mod_name.to_string(),
                func_name: func_name.to_string(),
            }
        }
    }
}

fn is_vpp_admin_rpc(mod_name: &str, func_name: &str) -> bool {
    mod_name.eq_ignore_ascii_case("VPPAdminTools")
        || mod_name.eq_ignore_ascii_case("@VPPAdminTools")
        || mod_name.eq_ignore_ascii_case("VPP")
        || func_name.starts_with("VPP::")
        || func_name.starts_with("vpp::")
}

fn parse_vpp_action(
    func_name: &str,
    params: &[ModParamValue],
) -> Result<Option<VppAction>, &'static str> {
    let short = func_name
        .strip_prefix("VPP::")
        .or_else(|| func_name.strip_prefix("vpp::"))
        .unwrap_or(func_name);

    match short {
        "HealPlayer" | "RPCHealPlayer" => {
            let target_uid = param_str(params.first())?;
            Ok(Some(VppAction::HealPlayer { target_uid }))
        }
        "TeleportTo" | "RPCTeleportTo" => {
            let target_uid = param_str(params.first())?;
            let pos = if let Some(ModParamValue::Vec3(p)) = params.get(1) {
                *p
            } else {
                [
                    param_f32(params.get(1))?,
                    param_f32(params.get(2))?,
                    param_f32(params.get(3))?,
                ]
            };
            if pos.iter().any(|v| !v.is_finite()) {
                return Err("teleport coordinates must be finite");
            }
            Ok(Some(VppAction::TeleportTo {
                target_uid,
                position: pos,
            }))
        }
        "SpawnItem" | "RPCSpawnItem" => {
            let target_uid = param_str(params.first())?;
            let classname = param_str(params.get(1))?;
            let quantity = match params.get(2) {
                Some(ModParamValue::Int(q)) if *q >= 1 && *q <= 64 => *q as u32,
                None => 1,
                _ => return Err("spawn quantity must be in 1..=64"),
            };
            Ok(Some(VppAction::SpawnItem {
                target_uid,
                classname,
                quantity,
            }))
        }
        "SetTime" | "RPCSetTime" => {
            let year = param_i32(params.first())?;
            let month = param_i32(params.get(1))?;
            let day = param_i32(params.get(2))?;
            let hour = param_i32(params.get(3))?;
            let minute = param_i32(params.get(4))?;
            if !WorldDate::new(year, month, day, hour, minute).is_valid() {
                return Err("invalid calendar date/time");
            }
            Ok(Some(VppAction::SetTime {
                year,
                month,
                day,
                hour,
                minute,
            }))
        }
        "GodMode" | "RPCGodMode" => {
            let target_uid = param_str(params.first())?;
            let enabled = match params.get(1) {
                Some(ModParamValue::Bool(b)) => *b,
                Some(ModParamValue::Int(i)) => *i != 0,
                _ => return Err("missing boolean enabled flag"),
            };
            Ok(Some(VppAction::GodMode {
                target_uid,
                enabled,
            }))
        }
        "KickPlayer" | "RPCKickPlayer" => {
            let target_uid = param_str(params.first())?;
            let reason = match params.get(1) {
                Some(ModParamValue::Str(s)) if !s.trim().is_empty() => s.trim().to_string(),
                _ => "Admin Kick".to_string(),
            };
            Ok(Some(VppAction::KickPlayer { target_uid, reason }))
        }
        _ => Ok(None),
    }
}

fn param_str(p: Option<&ModParamValue>) -> Result<String, &'static str> {
    match p {
        Some(ModParamValue::Str(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        _ => Err("expected non-empty string parameter"),
    }
}

fn param_f32(p: Option<&ModParamValue>) -> Result<f32, &'static str> {
    match p {
        Some(ModParamValue::Float(f)) => Ok(*f as f32),
        Some(ModParamValue::Int(i)) => Ok(*i as f32),
        _ => Err("expected numeric coordinate"),
    }
}

fn param_i32(p: Option<&ModParamValue>) -> Result<i32, &'static str> {
    match p {
        Some(ModParamValue::Int(i)) => i32::try_from(*i).map_err(|_| "integer out of range"),
        _ => Err("expected integer parameter"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VANILLA_INIT_C: &str = r#"
void main()
{
	Hive ce = CreateHive();
	if ( ce )
		ce.InitOffline();

	int year, month, day, hour, minute;
	int reset_month = 9, reset_day = 20;
	GetGame().GetWorld().GetDate(year, month, day, hour, minute);

	if ((month == reset_month) && (day < reset_day))
	{
		GetGame().GetWorld().SetDate(year, reset_month, reset_day, hour, minute);
	}
	else
	{
		if ((month == reset_month + 1) && (day > reset_day))
		{
			GetGame().GetWorld().SetDate(year, reset_month, reset_day, hour, minute);
		}
		else
		{
			if ((month < reset_month) || (month > reset_month + 1))
			{
				GetGame().GetWorld().SetDate(year, reset_month, reset_day, hour, minute);
			}
		}
	}
}

class CustomMission: MissionServer
{
	void SetRandomHealth(EntityAI itemEnt)
	{
		if ( itemEnt )
		{
			float rndHlt = Math.RandomFloat( 0.45, 0.65 );
			itemEnt.SetHealth01( "", "", rndHlt );
		}
	}

	override void StartingEquipSetup(PlayerBase player, bool clothesChosen)
	{
		EntityAI itemClothing;
		EntityAI itemEnt;
		float rand;

		itemClothing = player.FindAttachmentBySlotName( "Body" );
		if ( itemClothing )
		{
			SetRandomHealth( itemClothing );
			itemEnt = itemClothing.GetInventory().CreateInInventory( "BandageDressing" );
			player.SetQuickBarEntityShortcut(itemEnt, 2);

			string chemlightArray[] = { "Chemlight_White", "Chemlight_Yellow", "Chemlight_Green", "Chemlight_Red" };
			int rndIndex = Math.RandomInt( 0, 4 );
			itemEnt = itemClothing.GetInventory().CreateInInventory( chemlightArray[rndIndex] );
			SetRandomHealth( itemEnt );
			player.SetQuickBarEntityShortcut(itemEnt, 1);

			rand = Math.RandomFloatInclusive( 0.0, 1.0 );
			if ( rand < 0.35 )
				itemEnt = player.GetInventory().CreateInInventory( "Apple" );
			else if ( rand > 0.65 )
				itemEnt = player.GetInventory().CreateInInventory( "Pear" );
			else
				itemEnt = player.GetInventory().CreateInInventory( "Plum" );
			player.SetQuickBarEntityShortcut(itemEnt, 3);
			SetRandomHealth( itemEnt );
		}
	}
};
"#;

    #[test]
    fn vanilla_init_c_date_reset_and_starting_equip_execute_cleanly() {
        let program = CompiledScriptProgram::compile_mission_init(VANILLA_INIT_C)
            .expect("compile vanilla init.c");
        assert!(program.has_hook("CustomMission", "StartingEquipSetup"));

        let mut vm = EnforceVmRuntime::default();
        let mut ctx = VmExecContext {
            world_date: WorldDate::new(2026, 3, 5, 14, 30),
            ..VmExecContext::default()
        };

        let main_out = vm.run_main(&program, &mut ctx).expect("run main");
        assert!(main_out.steps_used > 0);
        assert!(ctx.date_changed);
        assert_eq!(ctx.world_date, WorldDate::new(2026, 9, 20, 14, 30));

        let eq_out = vm
            .run_mission_hook(&program, "StartingEquipSetup", &mut ctx)
            .expect("run StartingEquipSetup");
        assert!(eq_out.executed_layers == 1);
        assert_eq!(ctx.starting_inventory.len(), 3);
        assert_eq!(ctx.starting_inventory[0], "BandageDressing");
        assert!(ctx.starting_inventory[1].starts_with("Chemlight_"));
        assert!(matches!(
            ctx.starting_inventory[2].as_str(),
            "Apple" | "Pear" | "Plum"
        ));
        assert!(ctx.item_healths.iter().all(|(_, h)| *h >= 0.45 && *h <= 0.65));
    }

    #[test]
    fn modded_class_super_chain_executes_in_deterministic_mod_load_order() {
        let cf_mod = ModScriptSource::new(
            "@CF",
            r#"
            modded class MissionServer {
                override void OnInit() {
                    super.OnInit();
                    Print("layer:CF");
                    GetRPCManager().SendRPC("CF", "SyncCore", 42, "ready");
                }
            }
            "#,
        );
        let vpp_mod = ModScriptSource::new(
            "@VPPAdminTools",
            r#"
            modded class MissionServer {
                override void OnInit() {
                    super.OnInit();
                    Print("layer:VPP");
                }
                override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
                    super.StartingEquipSetup(player, clothesChosen);
                    player.GetInventory().CreateInInventory("Compass");
                }
            }
            "#,
        );
        let mission_init = r#"
        class CustomMission : MissionServer {
            override void OnInit() {
                super.OnInit();
                Print("layer:Mission");
                GetGame().GetWorld().SetDate(2026, 10, 1, 9, 15);
            }
            override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
                player.GetInventory().CreateInInventory("Apple");
            }
        }
        "#;

        let program = CompiledScriptProgram::compile_bundle(&[cf_mod, vpp_mod], mission_init)
            .expect("compile modded bundle");
        let mut vm = EnforceVmRuntime::default();
        let mut ctx = VmExecContext::default();

        let out = vm
            .run_mission_hook(&program, "OnInit", &mut ctx)
            .expect("run OnInit");
        assert_eq!(out.executed_layers, 3);
        assert_eq!(
            ctx.print_log,
            vec!["layer:CF", "layer:VPP", "layer:Mission"]
        );
        assert_eq!(ctx.world_date, WorldDate::new(2026, 10, 1, 9, 15));
        assert_eq!(ctx.emitted_cf_rpcs.len(), 1);
        assert_eq!(ctx.emitted_cf_rpcs[0].mod_name, "CF");
        assert_eq!(ctx.emitted_cf_rpcs[0].func_name, "SyncCore");
    }

    #[test]
    fn infinite_loop_hits_fuel_budget_cutoff_safely() {
        let evil = r#"
        class CustomMission : MissionServer {
            override void OnUpdate(float timeslice) {
                int i = 0;
                while (1) {
                    i += 1;
                }
            }
        }
        "#;
        let program = CompiledScriptProgram::compile_mission_init(evil).expect("compile");
        let mut vm = EnforceVmRuntime::new(256);
        let mut ctx = VmExecContext::default();

        let err = vm
            .run_mission_hook(&program, "OnUpdate", &mut ctx)
            .expect_err("infinite loop must cut off cleanly");
        assert!(matches!(
            err,
            VmExecError::FuelExhausted {
                steps: 257,
                max_steps: 256
            }
        ));
        assert_eq!(vm.telemetry().fuel_cutoffs, 1);
    }

    #[test]
    fn cf_and_vpp_admin_rpc_router_is_fail_closed_for_non_superadmins() {
        let mut router = ModRpcRouter::new(vec!["76561198000000001".to_string()]);
        router.register_cf_rpc("MyMod", "SyncWeather");

        // @CF RPC routes cleanly
        assert_eq!(
            router.dispatch(
                "76561198999999999",
                "CF",
                "SyncCore",
                &[ModParamValue::Int(1)],
            ),
            ModRpcDecision::AllowedCfScript {
                mod_name: "CF".to_string(),
                func_name: "SyncCore".to_string(),
            }
        );

        // Unauthorized caller denied across ALL core VPP handlers
        for func in [
            "VPP::HealPlayer",
            "VPP::TeleportTo",
            "VPP::SpawnItem",
            "VPP::SetTime",
            "VPP::GodMode",
            "VPP::KickPlayer",
        ] {
            assert!(matches!(
                router.dispatch(
                    "76561198999999999",
                    "VPPAdminTools",
                    func,
                    &[ModParamValue::Str("target_1".to_string())],
                ),
                ModRpcDecision::DeniedUnauthorized { .. }
            ));
        }

        // Empty-allowlist router ALWAYS denies (fail-closed)
        let mut empty_router = ModRpcRouter::default();
        assert!(matches!(
            empty_router.dispatch(
                "76561198000000001",
                "VPPAdminTools",
                "VPP::HealPlayer",
                &[ModParamValue::Str("target_1".to_string())],
            ),
            ModRpcDecision::DeniedUnauthorized { .. }
        ));

        // Authorized SuperAdmin succeeds on core VPP handlers
        let admin = "76561198000000001";
        assert!(matches!(
            router.dispatch(
                admin,
                "VPPAdminTools",
                "VPP::HealPlayer",
                &[ModParamValue::Str("victim".to_string())],
            ),
            ModRpcDecision::ExecutedVppAdmin(VppAction::HealPlayer { .. })
        ));
        assert!(matches!(
            router.dispatch(
                admin,
                "VPPAdminTools",
                "VPP::TeleportTo",
                &[
                    ModParamValue::Str("victim".to_string()),
                    ModParamValue::Float(6000.0),
                    ModParamValue::Float(15.0),
                    ModParamValue::Float(2000.0),
                ],
            ),
            ModRpcDecision::ExecutedVppAdmin(VppAction::TeleportTo { .. })
        ));
        assert!(matches!(
            router.dispatch(
                admin,
                "VPPAdminTools",
                "VPP::SpawnItem",
                &[
                    ModParamValue::Str("victim".to_string()),
                    ModParamValue::Str("M4A1".to_string()),
                    ModParamValue::Int(2),
                ],
            ),
            ModRpcDecision::ExecutedVppAdmin(VppAction::SpawnItem { quantity: 2, .. })
        ));
        assert!(matches!(
            router.dispatch(
                admin,
                "VPPAdminTools",
                "VPP::SetTime",
                &[
                    ModParamValue::Int(2026),
                    ModParamValue::Int(9),
                    ModParamValue::Int(20),
                    ModParamValue::Int(8),
                    ModParamValue::Int(0),
                ],
            ),
            ModRpcDecision::ExecutedVppAdmin(VppAction::SetTime { hour: 8, .. })
        ));
        assert!(matches!(
            router.dispatch(
                admin,
                "VPPAdminTools",
                "VPP::GodMode",
                &[
                    ModParamValue::Str("victim".to_string()),
                    ModParamValue::Bool(true),
                ],
            ),
            ModRpcDecision::ExecutedVppAdmin(VppAction::GodMode { enabled: true, .. })
        ));
        assert!(router.is_god_mode("victim"));
        assert!(matches!(
            router.dispatch(
                admin,
                "VPPAdminTools",
                "VPP::KickPlayer",
                &[
                    ModParamValue::Str("victim".to_string()),
                    ModParamValue::Str("Rule check".to_string()),
                ],
            ),
            ModRpcDecision::ExecutedVppAdmin(VppAction::KickPlayer { .. })
        ));

        let tel = router.telemetry();
        assert_eq!(tel.cf_routed, 1);
        assert_eq!(tel.vpp_allowed, 6);
        assert_eq!(tel.denied_unauthorized, 6);
    }
}
