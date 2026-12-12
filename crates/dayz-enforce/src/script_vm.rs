//! Hybrid Scoped Enforce VM (`CompiledScriptProgram`, `EnforceVmRuntime`) and
//! fail-closed `@CF` / `@VPPAdminTools` mod RPC router (`ModRpcRouter`).
//!
//! Compiles mission `init.c` and ordered `modded class` snippets ONCE at startup
//! into flat `Vec<VmOp>` + interned string tables, then runs lifecycle hooks inside
//! a deterministic, allocation-lean sandbox bounded by `max_steps` fuel.

use crate::{Kind, Token, mission_server::WorldDate, tokenize};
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
        }
    }
}

impl std::error::Error for ScriptCompileError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmExecError {
    FuelExhausted { steps: u32, max_steps: u32 },
    CallDepthExceeded { depth: usize, max_depth: usize },
    StackUnderflow,
    InvalidJumpTarget(usize),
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
            Self::StackUnderflow => write!(f, "Enforce VM operand stack underflow"),
            Self::InvalidJumpTarget(pc) => write!(f, "Enforce VM invalid jump target {pc}"),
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

/// Flat VM instruction executed by [`EnforceVmRuntime`].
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

/// Immutable startup-compiled program containing mission `init.c` and mod override chains.
#[derive(Debug, Clone)]
pub struct CompiledScriptProgram {
    pub interner: StringInterner,
    pub functions: Vec<CompiledFunction>,
    /// Ordered layer indices `[base_mod_0, ..., custom_mission]` per `(normalized_class, method)`.
    pub method_chains: HashMap<(String, String), Vec<usize>>,
    chains_by_id: HashMap<(StrId, StrId), Vec<usize>>,
    hook_main: Vec<usize>,
    hook_on_init: Vec<usize>,
    hook_create_character: Vec<usize>,
    hook_starting_equip_setup: Vec<usize>,
    hook_on_client_ready: Vec<usize>,
    hook_on_client_disconnected: Vec<usize>,
    hook_on_update: Vec<usize>,
    pub mods_compiled: Vec<String>,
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
        let mut interner = StringInterner::default();
        let mut functions = Vec::new();
        let mut method_chains: HashMap<(String, String), Vec<usize>> = HashMap::new();
        let mut mods_compiled = Vec::with_capacity(mods.len());

        for m in mods {
            mods_compiled.push(m.mod_name.clone());
            compile_unit(
                &m.mod_name,
                &m.source,
                &mut interner,
                &mut functions,
                &mut method_chains,
            )?;
        }

        if !init_source.trim().is_empty() {
            compile_unit(
                "init.c",
                init_source,
                &mut interner,
                &mut functions,
                &mut method_chains,
            )?;
        }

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
        let hook_main = method_chains
            .get(&("Global".to_string(), "main".to_string()))
            .cloned()
            .unwrap_or_default();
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
            hook_main,
            hook_on_init,
            hook_create_character,
            hook_starting_equip_setup,
            hook_on_client_ready,
            hook_on_client_disconnected,
            hook_on_update,
            mods_compiled,
        })
    }

    pub fn op_count(&self) -> usize {
        self.functions.iter().map(|f| f.ops.len()).sum()
    }

    pub fn has_hook(&self, class_name: &str, method_name: &str) -> bool {
        !self.resolve_chain(class_name, method_name).is_empty()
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
        let norm = normalize_class_str(class_name);
        if let (Some(cid), Some(mid)) = (self.interner.get_id(norm), self.interner.get_id(method_name))
            && let Some(chain) = self.chains_by_id.get(&(cid, mid))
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

fn normalize_class_key(class_name: &str) -> String {
    normalize_class_str(class_name).to_string()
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

/// Dynamic parameter value passed to `@CF` or `@VPPAdminTools` script RPC handlers.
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

#[derive(Debug, Clone, Copy, PartialEq)]
enum VmValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(StrId),
    DynamicStr(usize),
    Array(usize),
    Object(ObjectKind),
}

impl VmValue {
    fn is_truthy(&self, interner: &StringInterner, dyn_strs: &[String]) -> bool {
        match *self {
            Self::Null => false,
            Self::Bool(b) => b,
            Self::Int(i) => i != 0,
            Self::Float(f) => f != 0.0,
            Self::Str(id) => !interner.get(id).is_empty(),
            Self::DynamicStr(idx) => dyn_strs.get(idx).is_some_and(|s| !s.is_empty()),
            Self::Array(_) | Self::Object(_) => true,
        }
    }

    fn as_i64(&self) -> i64 {
        match *self {
            Self::Int(i) => i,
            Self::Float(f) => f as i64,
            Self::Bool(b) => i64::from(b),
            _ => 0,
        }
    }

    fn as_f64(&self) -> f64 {
        match *self {
            Self::Float(f) => f,
            Self::Int(i) => i as f64,
            Self::Bool(true) => 1.0,
            _ => 0.0,
        }
    }
}

/// Authoritative host state exposed to sandboxed [`EnforceVmRuntime`] hooks.
#[derive(Debug, Clone)]
pub struct VmExecContext {
    pub world_date: WorldDate,
    pub date_changed: bool,
    pub hive_initialized: bool,
    pub player_uid: String,
    pub player_health01: f32,
    pub starting_inventory: Vec<String>,
    pub item_healths: Vec<(String, f32)>,
    pub quickbar_shortcuts: Vec<(String, i32)>,
    pub print_log: Vec<String>,
    pub emitted_cf_rpcs: Vec<CfRpcCall>,
    pub rng_state: u64,
}

impl Default for VmExecContext {
    fn default() -> Self {
        Self {
            world_date: WorldDate::new(2026, 9, 20, 12, 0),
            date_changed: false,
            hive_initialized: false,
            player_uid: String::new(),
            player_health01: 1.0,
            starting_inventory: Vec::new(),
            item_healths: Vec::new(),
            quickbar_shortcuts: Vec::new(),
            print_log: Vec::new(),
            emitted_cf_rpcs: Vec::new(),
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

/// Fuel-bounded sandboxed Enforce VM executing pre-compiled `VmOp` hooks with reusable scratch buffers.
#[derive(Debug, Clone)]
pub struct EnforceVmRuntime {
    max_steps: u32,
    stack: Vec<VmValue>,
    locals_pool: Vec<Vec<VmValue>>,
    dyn_strs: Vec<String>,
    arrays: Vec<Vec<VmValue>>,
    arrays_used: usize,
    telemetry: VmRuntimeTelemetry,
}

impl Default for EnforceVmRuntime {
    fn default() -> Self {
        Self::new(DEFAULT_VM_MAX_STEPS)
    }
}

impl EnforceVmRuntime {
    pub fn new(max_steps: u32) -> Self {
        Self {
            max_steps: max_steps.max(1),
            stack: Vec::with_capacity(64),
            locals_pool: Vec::with_capacity(8),
            dyn_strs: Vec::with_capacity(16),
            arrays: Vec::with_capacity(8),
            arrays_used: 0,
            telemetry: VmRuntimeTelemetry::default(),
        }
    }

    pub fn max_steps(&self) -> u32 {
        self.max_steps
    }

    pub fn telemetry(&self) -> VmRuntimeTelemetry {
        self.telemetry
    }

    /// Runs `main()` from `program` (typically CE init & date reset).
    pub fn run_main(
        &mut self,
        program: &CompiledScriptProgram,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.run_chain(program, &program.hook_main, ctx, &[])
    }

    /// Runs a `MissionServer` / `CustomMission` hook (`OnInit`, `StartingEquipSetup`, `OnClientReady`, etc.).
    pub fn run_mission_hook(
        &mut self,
        program: &CompiledScriptProgram,
        method_name: &str,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        const STARTING_EQUIP_ARGS: [VmValue; 2] =
            [VmValue::Object(ObjectKind::Player), VmValue::Bool(false)];
        let chain = program.resolve_mission_chain(method_name);
        let args: &[VmValue] = if method_name.eq_ignore_ascii_case("StartingEquipSetup") {
            &STARTING_EQUIP_ARGS
        } else {
            &[]
        };
        self.run_chain(program, chain, ctx, args)
    }

    /// Runs a pre-resolved override chain starting at the outermost layer (zero heap allocations).
    fn run_chain(
        &mut self,
        program: &CompiledScriptProgram,
        chain: &[usize],
        ctx: &mut VmExecContext,
        initial_args: &[VmValue],
    ) -> Result<VmHookOutcome, VmExecError> {
        if chain.is_empty() {
            return Ok(VmHookOutcome {
                executed_layers: 0,
                steps_used: 0,
            });
        }

        self.stack.clear();
        self.dyn_strs.clear();
        self.arrays_used = 0;
        self.telemetry.hooks_executed += 1;

        let mut steps_used = 0u32;
        let mut layers_run = 0usize;
        let top_idx = chain.len() - 1;
        let res = self.exec_function_layer(
            program,
            chain,
            top_idx,
            initial_args,
            0,
            &mut steps_used,
            &mut layers_run,
            ctx,
        );
        self.telemetry.steps_executed += u64::from(steps_used);
        match res {
            Ok(_) => Ok(VmHookOutcome {
                executed_layers: layers_run,
                steps_used,
            }),
            Err(e) => {
                if matches!(e, VmExecError::FuelExhausted { .. }) {
                    self.telemetry.fuel_cutoffs += 1;
                }
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_function_layer(
        &mut self,
        program: &CompiledScriptProgram,
        chain: &[usize],
        layer_pos: usize,
        args: &[VmValue],
        depth: usize,
        steps_used: &mut u32,
        layers_run: &mut usize,
        ctx: &mut VmExecContext,
    ) -> Result<VmValue, VmExecError> {
        if depth >= MAX_VM_CALL_DEPTH {
            return Err(VmExecError::CallDepthExceeded {
                depth,
                max_depth: MAX_VM_CALL_DEPTH,
            });
        }
        let Some(&fn_idx) = chain.get(layer_pos) else {
            return Ok(VmValue::Null);
        };
        *layers_run += 1;

        let func = &program.functions[fn_idx];
        let mut locals = self.locals_pool.pop().unwrap_or_default();
        locals.clear();
        locals.resize(func.local_count, VmValue::Null);
        for (i, &slot) in func.param_slots.iter().enumerate() {
            if let Some(&arg) = args.get(i)
                && usize::from(slot) < locals.len()
            {
                locals[usize::from(slot)] = arg;
            }
        }

        let res = self.exec_ops(
            program,
            func,
            chain,
            layer_pos,
            &mut locals,
            depth,
            steps_used,
            layers_run,
            ctx,
        );
        locals.clear();
        self.locals_pool.push(locals);
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_ops(
        &mut self,
        program: &CompiledScriptProgram,
        func: &CompiledFunction,
        chain: &[usize],
        layer_pos: usize,
        locals: &mut [VmValue],
        depth: usize,
        steps_used: &mut u32,
        layers_run: &mut usize,
        ctx: &mut VmExecContext,
    ) -> Result<VmValue, VmExecError> {
        let mut pc = 0usize;
        while pc < func.ops.len() {
            *steps_used = steps_used.saturating_add(1);
            if *steps_used > self.max_steps {
                return Err(VmExecError::FuelExhausted {
                    steps: *steps_used,
                    max_steps: self.max_steps,
                });
            }
            match func.ops[pc] {
                VmOp::PushNull => self.stack.push(VmValue::Null),
                VmOp::PushBool(b) => self.stack.push(VmValue::Bool(b)),
                VmOp::PushInt(i) => self.stack.push(VmValue::Int(i)),
                VmOp::PushFloat(f) => self.stack.push(VmValue::Float(f)),
                VmOp::PushStr(id) => self.stack.push(VmValue::Str(id)),
                VmOp::LoadLocal(slot) => {
                    let val = locals
                        .get(usize::from(slot))
                        .copied()
                        .unwrap_or(VmValue::Null);
                    self.stack.push(val);
                }
                VmOp::StoreLocal(slot) => {
                    let val = self.stack.pop().ok_or(VmExecError::StackUnderflow)?;
                    if let Some(cell) = locals.get_mut(usize::from(slot)) {
                        *cell = val;
                    }
                    self.stack.push(val);
                }
                VmOp::BuildArray(count) => {
                    if self.stack.len() < count {
                        return Err(VmExecError::StackUnderflow);
                    }
                    let start = self.stack.len() - count;
                    let arr_id = self.arrays_used;
                    self.arrays_used += 1;
                    if arr_id < self.arrays.len() {
                        self.arrays[arr_id].clear();
                        self.arrays[arr_id].extend_from_slice(&self.stack[start..]);
                    } else {
                        self.arrays.push(self.stack[start..].to_vec());
                    }
                    self.stack.truncate(start);
                    self.stack.push(VmValue::Array(arr_id));
                }
                VmOp::IndexGet => {
                    let idx_val = self.stack.pop().ok_or(VmExecError::StackUnderflow)?;
                    let arr_val = self.stack.pop().ok_or(VmExecError::StackUnderflow)?;
                    let out = match arr_val {
                        VmValue::Array(arr_id) => {
                            let idx = idx_val.as_i64();
                            if idx < 0 || arr_id >= self.arrays_used {
                                VmValue::Null
                            } else {
                                self.arrays
                                    .get(arr_id)
                                    .and_then(|v| v.get(idx as usize))
                                    .copied()
                                    .unwrap_or(VmValue::Null)
                            }
                        }
                        _ => VmValue::Null,
                    };
                    self.stack.push(out);
                }
                VmOp::Unary(op) => {
                    let v = self.stack.pop().ok_or(VmExecError::StackUnderflow)?;
                    let out = match op {
                        UnaryOp::Neg => match v {
                            VmValue::Int(i) => VmValue::Int(i.wrapping_neg()),
                            VmValue::Float(f) => VmValue::Float(-f),
                            _ => VmValue::Int(0),
                        },
                        UnaryOp::Not => {
                            VmValue::Bool(!v.is_truthy(&program.interner, &self.dyn_strs))
                        }
                    };
                    self.stack.push(out);
                }
                VmOp::Binary(op) => {
                    let rhs = self.stack.pop().ok_or(VmExecError::StackUnderflow)?;
                    let lhs = self.stack.pop().ok_or(VmExecError::StackUnderflow)?;
                    let out = eval_binary(op, lhs, rhs, &program.interner, &mut self.dyn_strs);
                    self.stack.push(out);
                }
                VmOp::Pop => {
                    let _ = self.stack.pop();
                }
                VmOp::Jump(target) => {
                    if target > func.ops.len() {
                        return Err(VmExecError::InvalidJumpTarget(target));
                    }
                    pc = target;
                    continue;
                }
                VmOp::JumpIfFalse(target) => {
                    if target > func.ops.len() {
                        return Err(VmExecError::InvalidJumpTarget(target));
                    }
                    let cond = self.stack.pop().ok_or(VmExecError::StackUnderflow)?;
                    if !cond.is_truthy(&program.interner, &self.dyn_strs) {
                        pc = target;
                        continue;
                    }
                }
                VmOp::CallBuiltin {
                    method,
                    argc,
                    out_slots,
                } => {
                    let n = usize::from(argc);
                    let mut inline_args = [VmValue::Null; 12];
                    let ret = if n <= inline_args.len() {
                        self.pop_inline_args(n, &mut inline_args[..n])?;
                        self.exec_builtin(method, &inline_args[..n], &out_slots, locals, program, ctx)
                    } else {
                        let start = self
                            .stack
                            .len()
                            .checked_sub(n)
                            .ok_or(VmExecError::StackUnderflow)?;
                        let overflow: Vec<VmValue> = self.stack.drain(start..).collect();
                        self.exec_builtin(method, &overflow, &out_slots, locals, program, ctx)
                    };
                    self.stack.push(ret);
                }
                VmOp::CallLocalMethod { name, argc } => {
                    let n = usize::from(argc);
                    let mut inline_args = [VmValue::Null; 12];
                    if n <= inline_args.len() {
                        self.pop_inline_args(n, &mut inline_args[..n])?;
                        let ret = if let Some(target_chain) =
                            program.chains_by_id.get(&(func.class_id, name))
                            && !target_chain.is_empty()
                        {
                            let mut helper_layers = 0usize;
                            self.exec_function_layer(
                                program,
                                target_chain,
                                target_chain.len() - 1,
                                &inline_args[..n],
                                depth + 1,
                                steps_used,
                                &mut helper_layers,
                                ctx,
                            )?
                        } else {
                            VmValue::Null
                        };
                        self.stack.push(ret);
                    } else {
                        let start = self
                            .stack
                            .len()
                            .checked_sub(n)
                            .ok_or(VmExecError::StackUnderflow)?;
                        let overflow: Vec<VmValue> = self.stack.drain(start..).collect();
                        let ret = if let Some(target_chain) =
                            program.chains_by_id.get(&(func.class_id, name))
                            && !target_chain.is_empty()
                        {
                            let mut helper_layers = 0usize;
                            self.exec_function_layer(
                                program,
                                target_chain,
                                target_chain.len() - 1,
                                &overflow,
                                depth + 1,
                                steps_used,
                                &mut helper_layers,
                                ctx,
                            )?
                        } else {
                            VmValue::Null
                        };
                        self.stack.push(ret);
                    }
                }
                VmOp::CallSuper { argc, .. } => {
                    let n = usize::from(argc);
                    let mut inline_args = [VmValue::Null; 12];
                    if n <= inline_args.len() {
                        self.pop_inline_args(n, &mut inline_args[..n])?;
                        let ret = if layer_pos > 0 {
                            self.exec_function_layer(
                                program,
                                chain,
                                layer_pos - 1,
                                &inline_args[..n],
                                depth + 1,
                                steps_used,
                                layers_run,
                                ctx,
                            )?
                        } else {
                            VmValue::Null
                        };
                        self.stack.push(ret);
                    } else {
                        let start = self
                            .stack
                            .len()
                            .checked_sub(n)
                            .ok_or(VmExecError::StackUnderflow)?;
                        let overflow: Vec<VmValue> = self.stack.drain(start..).collect();
                        let ret = if layer_pos > 0 {
                            self.exec_function_layer(
                                program,
                                chain,
                                layer_pos - 1,
                                &overflow,
                                depth + 1,
                                steps_used,
                                layers_run,
                                ctx,
                            )?
                        } else {
                            VmValue::Null
                        };
                        self.stack.push(ret);
                    }
                }
                VmOp::Return { has_value } => {
                    let val = if has_value {
                        self.stack.pop().unwrap_or(VmValue::Null)
                    } else {
                        VmValue::Null
                    };
                    return Ok(val);
                }
            }
            pc += 1;
        }
        Ok(VmValue::Null)
    }

    #[inline]
    fn pop_inline_args(&mut self, n: usize, dst: &mut [VmValue]) -> Result<(), VmExecError> {
        let start = self
            .stack
            .len()
            .checked_sub(n)
            .ok_or(VmExecError::StackUnderflow)?;
        dst.copy_from_slice(&self.stack[start..]);
        self.stack.truncate(start);
        Ok(())
    }

    fn exec_builtin(
        &mut self,
        method: BuiltinMethod,
        args: &[VmValue],
        out_slots: &[Option<u16>; 5],
        locals: &mut [VmValue],
        program: &CompiledScriptProgram,
        ctx: &mut VmExecContext,
    ) -> VmValue {
        match method {
            BuiltinMethod::GetGame => VmValue::Object(ObjectKind::Game),
            BuiltinMethod::GetWorld => VmValue::Object(ObjectKind::World),
            BuiltinMethod::CreateHive => VmValue::Object(ObjectKind::Hive),
            BuiltinMethod::InitOffline => {
                ctx.hive_initialized = true;
                VmValue::Null
            }
            BuiltinMethod::GetDate => {
                let vals = [
                    VmValue::Int(i64::from(ctx.world_date.year)),
                    VmValue::Int(i64::from(ctx.world_date.month)),
                    VmValue::Int(i64::from(ctx.world_date.day)),
                    VmValue::Int(i64::from(ctx.world_date.hour)),
                    VmValue::Int(i64::from(ctx.world_date.minute)),
                ];
                for (slot_opt, val) in out_slots.iter().zip(vals) {
                    if let Some(slot) = *slot_opt
                        && let Some(cell) = locals.get_mut(usize::from(slot))
                    {
                        *cell = val;
                    }
                }
                VmValue::Null
            }
            BuiltinMethod::SetDate => {
                // args: [world_receiver, year, month, day, hour, minute]
                if args.len() >= 6 {
                    let candidate = WorldDate::new(
                        args[1].as_i64() as i32,
                        args[2].as_i64() as i32,
                        args[3].as_i64() as i32,
                        args[4].as_i64() as i32,
                        args[5].as_i64() as i32,
                    );
                    if candidate.is_valid() {
                        ctx.world_date = candidate;
                        ctx.date_changed = true;
                    }
                }
                VmValue::Null
            }
            BuiltinMethod::CreatePlayer => VmValue::Object(ObjectKind::Player),
            BuiltinMethod::SelectPlayer => VmValue::Null,
            BuiltinMethod::CastTo => {
                if let (Some(slot), Some(&src)) = (out_slots[0], args.get(2))
                    && let Some(cell) = locals.get_mut(usize::from(slot))
                {
                    *cell = src;
                }
                VmValue::Bool(true)
            }
            BuiltinMethod::FindAttachmentBySlotName => {
                match args.get(1) {
                    Some(&VmValue::Str(id)) => VmValue::Object(ObjectKind::Item(id)),
                    other => {
                        let slot_str = other
                            .map(|v| value_to_string(v, &program.interner, &self.dyn_strs))
                            .unwrap_or_default();
                        let idx = self.dyn_strs.len();
                        self.dyn_strs.push(slot_str);
                        VmValue::Object(ObjectKind::DynItem(idx))
                    }
                }
            }
            BuiltinMethod::GetInventory => VmValue::Object(ObjectKind::Inventory),
            BuiltinMethod::CreateInInventory => {
                match args.get(1) {
                    Some(&VmValue::Str(id)) => {
                        let classname = program.interner.get(id);
                        if !classname.is_empty() {
                            ctx.starting_inventory.push(classname.to_string());
                        }
                        VmValue::Object(ObjectKind::Item(id))
                    }
                    other => {
                        let classname = other
                            .map(|v| value_to_string(v, &program.interner, &self.dyn_strs))
                            .unwrap_or_default();
                        if !classname.is_empty() {
                            ctx.starting_inventory.push(classname.clone());
                        }
                        let id = self.dyn_strs.len();
                        self.dyn_strs.push(classname);
                        VmValue::Object(ObjectKind::DynItem(id))
                    }
                }
            }
            BuiltinMethod::SetHealth | BuiltinMethod::SetHealth01 => {
                let raw = args.last().map_or(1.0, VmValue::as_f64) as f32;
                let normalized = if matches!(method, BuiltinMethod::SetHealth01) {
                    raw.clamp(0.0, 1.0)
                } else {
                    (raw / 100.0).clamp(0.0, 1.0)
                };
                match args.first() {
                    Some(VmValue::Object(ObjectKind::Player)) => {
                        ctx.player_health01 = normalized;
                    }
                    Some(VmValue::Object(ObjectKind::Item(id))) => {
                        let name = program.interner.get(*id);
                        ctx.item_healths.push((name.to_string(), normalized));
                    }
                    Some(VmValue::Object(ObjectKind::DynItem(idx))) => {
                        let name = self
                            .dyn_strs
                            .get(*idx)
                            .cloned()
                            .unwrap_or_else(|| "item".to_string());
                        ctx.item_healths.push((name, normalized));
                    }
                    _ => {}
                }
                VmValue::Null
            }
            BuiltinMethod::SetQuickBarEntityShortcut => {
                if args.len() >= 3 {
                    let name = match &args[1] {
                        VmValue::Object(ObjectKind::Item(id)) => {
                            program.interner.get(*id).to_string()
                        }
                        VmValue::Object(ObjectKind::DynItem(idx)) => self
                            .dyn_strs
                            .get(*idx)
                            .cloned()
                            .unwrap_or_default(),
                        other => value_to_string(other, &program.interner, &self.dyn_strs),
                    };
                    let slot_idx = args[2].as_i64() as i32;
                    if !name.is_empty() {
                        ctx.quickbar_shortcuts.push((name, slot_idx));
                    }
                }
                VmValue::Null
            }
            BuiltinMethod::RandomInt => {
                let lo = args.get(1).map_or(0, VmValue::as_i64);
                let hi = args.get(2).map_or(lo, VmValue::as_i64);
                VmValue::Int(ctx.random_int(lo, hi))
            }
            BuiltinMethod::RandomFloat | BuiltinMethod::RandomFloatInclusive => {
                let lo = args.get(1).map_or(0.0, VmValue::as_f64);
                let hi = args.get(2).map_or(lo, VmValue::as_f64);
                let incl = matches!(method, BuiltinMethod::RandomFloatInclusive);
                VmValue::Float(ctx.random_float(lo, hi, incl))
            }
            BuiltinMethod::GetRpcManager => VmValue::Object(ObjectKind::RpcManager),
            BuiltinMethod::SendRpc => {
                // Supports SendRPC(modName, funcName, params...) with optional receiver at args[0]
                let offset = if matches!(args.first(), Some(VmValue::Object(_))) {
                    1
                } else {
                    0
                };
                let mod_name = args
                    .get(offset)
                    .map(|v| value_to_string(v, &program.interner, &self.dyn_strs))
                    .unwrap_or_default();
                let func_name = args
                    .get(offset + 1)
                    .map(|v| value_to_string(v, &program.interner, &self.dyn_strs))
                    .unwrap_or_default();
                let params: Vec<ModParamValue> = args
                    .get(offset + 2..)
                    .unwrap_or(&[])
                    .iter()
                    .map(|v| value_to_param(v, &program.interner, &self.dyn_strs))
                    .collect();
                if !mod_name.is_empty() && !func_name.is_empty() {
                    ctx.emitted_cf_rpcs.push(CfRpcCall {
                        mod_name,
                        func_name,
                        params,
                    });
                }
                VmValue::Null
            }
            BuiltinMethod::Print => {
                if ctx.print_log.len() < MAX_VM_PRINT_LINES {
                    let msg = args
                        .first()
                        .map(|v| value_to_string(v, &program.interner, &self.dyn_strs))
                        .unwrap_or_default();
                    ctx.print_log.push(msg);
                }
                VmValue::Null
            }
        }
    }
}

fn value_to_string(v: &VmValue, interner: &StringInterner, dyn_strs: &[String]) -> String {
    match *v {
        VmValue::Null => String::new(),
        VmValue::Bool(b) => b.to_string(),
        VmValue::Int(i) => i.to_string(),
        VmValue::Float(f) => f.to_string(),
        VmValue::Str(id) => interner.get(id).to_string(),
        VmValue::DynamicStr(idx) => dyn_strs.get(idx).cloned().unwrap_or_default(),
        VmValue::Array(_) => "<array>".to_string(),
        VmValue::Object(kind) => match kind {
            ObjectKind::Item(id) => interner.get(id).to_string(),
            ObjectKind::DynItem(idx) => dyn_strs.get(idx).cloned().unwrap_or_default(),
            other => format!("{other:?}"),
        },
    }
}

fn value_to_param(
    v: &VmValue,
    interner: &StringInterner,
    dyn_strs: &[String],
) -> ModParamValue {
    match *v {
        VmValue::Bool(b) => ModParamValue::Bool(b),
        VmValue::Int(i) => ModParamValue::Int(i),
        VmValue::Float(f) => ModParamValue::Float(f),
        VmValue::Str(id) => ModParamValue::Str(interner.get(id).to_string()),
        VmValue::DynamicStr(idx) => {
            ModParamValue::Str(dyn_strs.get(idx).cloned().unwrap_or_default())
        }
        _ => ModParamValue::Str(value_to_string(v, interner, dyn_strs)),
    }
}

fn eval_binary(
    op: BinaryOp,
    lhs: VmValue,
    rhs: VmValue,
    interner: &StringInterner,
    dyn_strs: &mut Vec<String>,
) -> VmValue {
    match op {
        BinaryOp::And => VmValue::Bool(
            lhs.is_truthy(interner, dyn_strs) && rhs.is_truthy(interner, dyn_strs),
        ),
        BinaryOp::Or => VmValue::Bool(
            lhs.is_truthy(interner, dyn_strs) || rhs.is_truthy(interner, dyn_strs),
        ),
        BinaryOp::Eq | BinaryOp::Ne => {
            let eq = match (&lhs, &rhs) {
                (VmValue::Int(a), VmValue::Int(b)) => a == b,
                (VmValue::Float(_), _) | (_, VmValue::Float(_)) => {
                    (lhs.as_f64() - rhs.as_f64()).abs() < 1e-9
                }
                (VmValue::Bool(a), VmValue::Bool(b)) => a == b,
                (VmValue::Str(_), _)
                | (_, VmValue::Str(_))
                | (VmValue::DynamicStr(_), _)
                | (_, VmValue::DynamicStr(_)) => {
                    value_to_string(&lhs, interner, dyn_strs)
                        == value_to_string(&rhs, interner, dyn_strs)
                }
                (VmValue::Null, VmValue::Null) => true,
                _ => false,
            };
            VmValue::Bool(if matches!(op, BinaryOp::Eq) { eq } else { !eq })
        }
        BinaryOp::Add
            if matches!(lhs, VmValue::Str(_) | VmValue::DynamicStr(_))
                || matches!(rhs, VmValue::Str(_) | VmValue::DynamicStr(_)) =>
        {
            let mut s = value_to_string(&lhs, interner, dyn_strs);
            s.push_str(&value_to_string(&rhs, interner, dyn_strs));
            let idx = dyn_strs.len();
            dyn_strs.push(s);
            VmValue::DynamicStr(idx)
        }
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
            let is_float = matches!(lhs, VmValue::Float(_)) || matches!(rhs, VmValue::Float(_));
            let res = if is_float {
                let a = lhs.as_f64();
                let b = rhs.as_f64();
                match op {
                    BinaryOp::Lt => a < b,
                    BinaryOp::Le => a <= b,
                    BinaryOp::Gt => a > b,
                    BinaryOp::Ge => a >= b,
                    _ => false,
                }
            } else {
                let a = lhs.as_i64();
                let b = rhs.as_i64();
                match op {
                    BinaryOp::Lt => a < b,
                    BinaryOp::Le => a <= b,
                    BinaryOp::Gt => a > b,
                    BinaryOp::Ge => a >= b,
                    _ => false,
                }
            };
            VmValue::Bool(res)
        }
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
            if matches!(lhs, VmValue::Float(_)) || matches!(rhs, VmValue::Float(_)) {
                let a = lhs.as_f64();
                let b = rhs.as_f64();
                let out = match op {
                    BinaryOp::Add => a + b,
                    BinaryOp::Sub => a - b,
                    BinaryOp::Mul => a * b,
                    BinaryOp::Div => {
                        if b == 0.0 {
                            0.0
                        } else {
                            a / b
                        }
                    }
                    BinaryOp::Mod => {
                        if b == 0.0 {
                            0.0
                        } else {
                            a % b
                        }
                    }
                    _ => 0.0,
                };
                VmValue::Float(out)
            } else {
                let a = lhs.as_i64();
                let b = rhs.as_i64();
                let out = match op {
                    BinaryOp::Add => a.wrapping_add(b),
                    BinaryOp::Sub => a.wrapping_sub(b),
                    BinaryOp::Mul => a.wrapping_mul(b),
                    BinaryOp::Div => a.checked_div(b).unwrap_or(0),
                    BinaryOp::Mod => a.checked_rem(b).unwrap_or(0),
                    _ => 0,
                };
                VmValue::Int(out)
            }
        }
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

// ---------------------------------------------------------------------------
// Lexer Token Adapter + Single-Pass Bytecode Compiler
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Lexeme {
    text: String,
    kind: LexKind,
    offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum LexKind {
    Ident,
    IntLit(i64),
    FloatLit(f64),
    StringLit,
    Sym,
}

fn lex_script(source: &str) -> Result<Vec<Lexeme>, ScriptCompileError> {
    let bytes = source.as_bytes();
    let tokens: Vec<Token> = tokenize(bytes).map_err(|e| ScriptCompileError::Tokenize {
        offset: e.offset,
        message: e.to_string(),
    })?;

    let mut out = Vec::with_capacity(tokens.len() / 2);
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        match tok.kind {
            Kind::Bom | Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment
            | Kind::Directive => {
                i += 1;
            }
            Kind::Identifier => {
                let text = &source[tok.span.clone()];
                out.push(Lexeme {
                    text: text.to_string(),
                    kind: LexKind::Ident,
                    offset: tok.span.start,
                });
                i += 1;
            }
            Kind::DoubleQuoted | Kind::SingleQuoted => {
                let raw = &source[tok.span.start + 1..tok.span.end.saturating_sub(1)];
                out.push(Lexeme {
                    text: unescape_string(raw),
                    kind: LexKind::StringLit,
                    offset: tok.span.start,
                });
                i += 1;
            }
            Kind::Number => {
                let raw = &source[tok.span.clone()];
                let clean = raw.trim_end_matches(['f', 'F', 'u', 'U', 'l', 'L']);
                if clean.contains('.') || clean.contains('e') || clean.contains('E') {
                    let v = clean.parse::<f64>().map_err(|_| ScriptCompileError::Parse {
                        offset: tok.span.start,
                        message: format!("invalid float literal `{raw}`"),
                    })?;
                    out.push(Lexeme {
                        text: raw.to_string(),
                        kind: LexKind::FloatLit(v),
                        offset: tok.span.start,
                    });
                } else {
                    let v = if let Some(hex) =
                        clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X"))
                    {
                        i64::from_str_radix(hex, 16)
                    } else {
                        clean.parse::<i64>()
                    }
                    .map_err(|_| ScriptCompileError::Parse {
                        offset: tok.span.start,
                        message: format!("invalid integer literal `{raw}`"),
                    })?;
                    out.push(Lexeme {
                        text: raw.to_string(),
                        kind: LexKind::IntLit(v),
                        offset: tok.span.start,
                    });
                }
                i += 1;
            }
            Kind::Symbol => {
                if i + 1 < tokens.len()
                    && tokens[i + 1].kind == Kind::Symbol
                    && tok.span.end == tokens[i + 1].span.start
                {
                    let pair = &source[tok.span.start..tokens[i + 1].span.end];
                    if matches!(
                        pair,
                        "==" | "!=" | "<=" | ">=" | "&&" | "||" | "++" | "--" | "+=" | "-="
                            | "*=" | "/=" | "::"
                    ) {
                        out.push(Lexeme {
                            text: pair.to_string(),
                            kind: LexKind::Sym,
                            offset: tok.span.start,
                        });
                        i += 2;
                        continue;
                    }
                }
                out.push(Lexeme {
                    text: source[tok.span.clone()].to_string(),
                    kind: LexKind::Sym,
                    offset: tok.span.start,
                });
                i += 1;
            }
        }
    }
    Ok(out)
}

fn unescape_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some(other) => out.push(other),
                None => break,
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn compile_unit(
    origin_mod: &str,
    source: &str,
    interner: &mut StringInterner,
    functions: &mut Vec<CompiledFunction>,
    method_chains: &mut HashMap<(String, String), Vec<usize>>,
) -> Result<(), ScriptCompileError> {
    let lexemes = lex_script(source)?;
    let mut parser = ScriptParser {
        origin_mod: origin_mod.to_string(),
        lexemes: &lexemes,
        pos: 0,
        interner,
        functions,
        method_chains,
    };
    parser.parse_top_level()
}

struct ScriptParser<'a> {
    origin_mod: String,
    lexemes: &'a [Lexeme],
    pos: usize,
    interner: &'a mut StringInterner,
    functions: &'a mut Vec<CompiledFunction>,
    method_chains: &'a mut HashMap<(String, String), Vec<usize>>,
}

struct FnCompileCtx {
    locals: HashMap<String, u16>,
    ops: Vec<VmOp>,
}

impl FnCompileCtx {
    fn new() -> Self {
        Self {
            locals: HashMap::new(),
            ops: Vec::new(),
        }
    }

    fn declare_local(&mut self, name: &str) -> u16 {
        if let Some(&slot) = self.locals.get(name) {
            return slot;
        }
        let slot = self.locals.len() as u16;
        self.locals.insert(name.to_string(), slot);
        slot
    }

    fn local_slot(&self, name: &str) -> Option<u16> {
        self.locals.get(name).copied()
    }
}

impl<'a> ScriptParser<'a> {
    fn peek(&self) -> Option<&'a Lexeme> {
        self.lexemes.get(self.pos)
    }

    fn at_text(&self, text: &str) -> bool {
        self.peek().is_some_and(|l| l.text == text)
    }

    fn eat(&mut self, text: &str) -> bool {
        if self.at_text(text) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn err(&self, message: impl Into<String>) -> ScriptCompileError {
        let offset = self.peek().map_or(0, |l| l.offset);
        ScriptCompileError::Parse {
            offset,
            message: message.into(),
        }
    }

    fn expect(&mut self, text: &str) -> Result<(), ScriptCompileError> {
        if self.eat(text) {
            Ok(())
        } else {
            Err(self.err(format!("expected `{text}`")))
        }
    }

    fn parse_top_level(&mut self) -> Result<(), ScriptCompileError> {
        while let Some(tok) = self.peek() {
            if tok.text == "modded" || tok.text == "class" {
                self.parse_class()?;
                let _ = self.eat(";");
            } else if tok.kind == LexKind::Ident {
                self.parse_function("Global")?;
            } else {
                return Err(self.err(format!("unexpected top-level token `{}`", tok.text)));
            }
        }
        Ok(())
    }

    fn parse_class(&mut self) -> Result<(), ScriptCompileError> {
        let _is_modded = self.eat("modded");
        self.expect("class")?;
        let raw_name = self
            .peek()
            .filter(|l| l.kind == LexKind::Ident)
            .ok_or_else(|| self.err("expected class name"))?
            .text
            .clone();
        self.pos += 1;

        let mut class_key = normalize_class_key(&raw_name);
        if self.eat(":") || self.eat("extends") {
            let base = self
                .peek()
                .filter(|l| l.kind == LexKind::Ident)
                .ok_or_else(|| self.err("expected base class name"))?
                .text
                .clone();
            self.pos += 1;
            if base.eq_ignore_ascii_case("MissionServer")
                || base.eq_ignore_ascii_case("MissionBase")
            {
                class_key = "MissionServer".to_string();
            }
        }

        self.expect("{")?;
        while let Some(tok) = self.peek() {
            if self.eat("}") {
                break;
            }
            if tok.text == ";" {
                self.pos += 1;
                continue;
            }
            self.parse_class_member(&class_key)?;
        }
        Ok(())
    }

    fn parse_class_member(&mut self, class_name: &str) -> Result<(), ScriptCompileError> {
        // Skip optional qualifiers like `override`, `private`, `protected`, `static`, `ref`, `proto`, `native`
        let save_pos = self.pos;
        while let Some(t) = self.peek() {
            if matches!(
                t.text.as_str(),
                "override" | "private" | "protected" | "static" | "ref" | "autoptr" | "proto"
                    | "native" | "const"
            ) {
                self.pos += 1;
            } else {
                break;
            }
        }
        // Expect `<ReturnType> <Name> (...)` or field `<Type> <Name>;`
        if !self.peek().is_some_and(|l| l.kind == LexKind::Ident) {
            return Err(self.err("expected member declaration"));
        }
        self.pos += 1; // return type / field type
        while self.eat("<") {
            let mut depth = 1usize;
            while depth > 0 {
                if self.eat("<") {
                    depth += 1;
                } else if self.eat(">") {
                    depth -= 1;
                } else if self.peek().is_some() {
                    self.pos += 1;
                } else {
                    return Err(self.err("unterminated generic type"));
                }
            }
        }
        if !self.peek().is_some_and(|l| l.kind == LexKind::Ident) {
            self.pos = save_pos;
            return Err(self.err("expected member name"));
        }
        let name = self.lexemes[self.pos].text.clone();
        self.pos += 1;

        if self.at_text("(") {
            self.parse_function_after_name(class_name, &name)
        } else {
            // Class field declaration (`int m_count;` or `string m_tag = "x";`)
            while let Some(t) = self.peek() {
                if t.text == ";" {
                    self.pos += 1;
                    break;
                }
                self.pos += 1;
            }
            Ok(())
        }
    }

    fn parse_function(&mut self, class_name: &str) -> Result<(), ScriptCompileError> {
        while let Some(t) = self.peek() {
            if matches!(t.text.as_str(), "override" | "static" | "ref" | "private") {
                self.pos += 1;
            } else {
                break;
            }
        }
        if !self.peek().is_some_and(|l| l.kind == LexKind::Ident) {
            return Err(self.err("expected return type"));
        }
        self.pos += 1;
        let name = self
            .peek()
            .filter(|l| l.kind == LexKind::Ident)
            .ok_or_else(|| self.err("expected function name"))?
            .text
            .clone();
        self.pos += 1;
        self.parse_function_after_name(class_name, &name)
    }

    fn parse_function_after_name(
        &mut self,
        class_name: &str,
        method_name: &str,
    ) -> Result<(), ScriptCompileError> {
        let mut ctx = FnCompileCtx::new();
        let mut param_slots = Vec::new();
        self.expect("(")?;
        while !self.at_text(")") {
            // Param may have qualifiers + type + name
            let _ = self.eat("out") || self.eat("inout") || self.eat("ref");
            let mut last_ident: Option<String> = None;
            while let Some(t) = self.peek() {
                if t.text == "," || t.text == ")" {
                    break;
                }
                if t.kind == LexKind::Ident {
                    last_ident = Some(t.text.clone());
                }
                self.pos += 1;
            }
            if let Some(pname) = last_ident {
                param_slots.push(ctx.declare_local(&pname));
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;

        if self.eat(";") {
            return Ok(());
        }
        self.parse_block(&mut ctx)?;
        ctx.ops.push(VmOp::Return { has_value: false });

        let fn_idx = self.functions.len();
        let class_id = self.interner.intern(class_name);
        self.functions.push(CompiledFunction {
            origin_mod: self.origin_mod.clone(),
            class_id,
            class_name: class_name.to_string(),
            method_name: method_name.to_string(),
            param_slots,
            local_count: ctx.locals.len(),
            ops: ctx.ops,
        });
        self.method_chains
            .entry((class_name.to_string(), method_name.to_string()))
            .or_default()
            .push(fn_idx);
        Ok(())
    }

    fn parse_block(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.expect("{")?;
        while !self.eat("}") {
            if self.peek().is_none() {
                return Err(self.err("unterminated `{` block"));
            }
            self.parse_statement(ctx)?;
        }
        Ok(())
    }

    fn parse_statement(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        if self.at_text("{") {
            return self.parse_block(ctx);
        }
        if self.eat(";") {
            return Ok(());
        }
        if self.eat("if") {
            self.expect("(")?;
            self.parse_expr(ctx)?;
            self.expect(")")?;
            let jif_pos = ctx.ops.len();
            ctx.ops.push(VmOp::JumpIfFalse(0));
            self.parse_statement(ctx)?;
            if self.eat("else") {
                let jmp_end = ctx.ops.len();
                ctx.ops.push(VmOp::Jump(0));
                let else_pc = ctx.ops.len();
                ctx.ops[jif_pos] = VmOp::JumpIfFalse(else_pc);
                self.parse_statement(ctx)?;
                let end_pc = ctx.ops.len();
                ctx.ops[jmp_end] = VmOp::Jump(end_pc);
            } else {
                let end_pc = ctx.ops.len();
                ctx.ops[jif_pos] = VmOp::JumpIfFalse(end_pc);
            }
            return Ok(());
        }
        if self.eat("while") {
            let loop_start = ctx.ops.len();
            self.expect("(")?;
            self.parse_expr(ctx)?;
            self.expect(")")?;
            let jif_pos = ctx.ops.len();
            ctx.ops.push(VmOp::JumpIfFalse(0));
            self.parse_statement(ctx)?;
            ctx.ops.push(VmOp::Jump(loop_start));
            let end_pc = ctx.ops.len();
            ctx.ops[jif_pos] = VmOp::JumpIfFalse(end_pc);
            return Ok(());
        }
        if self.eat("for") {
            self.expect("(")?;
            if !self.at_text(";") {
                self.parse_statement(ctx)?;
            } else {
                self.pos += 1;
            }
            let cond_pc = ctx.ops.len();
            if !self.at_text(";") {
                self.parse_expr(ctx)?;
            } else {
                ctx.ops.push(VmOp::PushBool(true));
            }
            self.expect(";")?;
            let jif_exit = ctx.ops.len();
            ctx.ops.push(VmOp::JumpIfFalse(0));
            let jmp_body = ctx.ops.len();
            ctx.ops.push(VmOp::Jump(0));

            let step_pc = ctx.ops.len();
            if !self.at_text(")") {
                self.parse_expr(ctx)?;
                ctx.ops.push(VmOp::Pop);
            }
            ctx.ops.push(VmOp::Jump(cond_pc));
            self.expect(")")?;

            let body_pc = ctx.ops.len();
            ctx.ops[jmp_body] = VmOp::Jump(body_pc);
            self.parse_statement(ctx)?;
            ctx.ops.push(VmOp::Jump(step_pc));
            let end_pc = ctx.ops.len();
            ctx.ops[jif_exit] = VmOp::JumpIfFalse(end_pc);
            return Ok(());
        }
        if self.eat("return") {
            if self.eat(";") {
                ctx.ops.push(VmOp::Return { has_value: false });
            } else {
                self.parse_expr(ctx)?;
                self.expect(";")?;
                ctx.ops.push(VmOp::Return { has_value: true });
            }
            return Ok(());
        }

        if self.looks_like_var_decl() {
            self.parse_var_decl(ctx)?;
            return Ok(());
        }

        self.parse_expr(ctx)?;
        ctx.ops.push(VmOp::Pop);
        self.expect(";")
    }

    fn looks_like_var_decl(&self) -> bool {
        let Some(first) = self.peek() else {
            return false;
        };
        if first.kind != LexKind::Ident {
            return false;
        }
        if matches!(
            first.text.as_str(),
            "if" | "else" | "while" | "for" | "return" | "super" | "true" | "false" | "null" | "new"
        ) {
            return false;
        }
        if first.text == "ref" || first.text == "autoptr" || first.text == "const" {
            return true;
        }
        // `<Type> <Name>` where second token is also an Ident
        self.lexemes
            .get(self.pos + 1)
            .is_some_and(|next| next.kind == LexKind::Ident)
    }

    fn parse_var_decl(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        let _ = self.eat("ref") || self.eat("autoptr") || self.eat("const");
        self.pos += 1; // type name
        if self.eat("<") {
            while let Some(t) = self.peek() {
                if self.eat(">") {
                    break;
                }
                let _ = t;
                self.pos += 1;
            }
        }
        loop {
            let var_name = self
                .peek()
                .filter(|l| l.kind == LexKind::Ident)
                .ok_or_else(|| self.err("expected variable name"))?
                .text
                .clone();
            self.pos += 1;
            let slot = ctx.declare_local(&var_name);
            let is_array = if self.eat("[") {
                self.expect("]")?;
                true
            } else {
                false
            };

            if self.eat("=") {
                if is_array && self.eat("{") {
                    let mut count = 0usize;
                    while !self.at_text("}") {
                        self.parse_expr(ctx)?;
                        count += 1;
                        if !self.eat(",") {
                            break;
                        }
                    }
                    self.expect("}")?;
                    ctx.ops.push(VmOp::BuildArray(count));
                } else {
                    self.parse_expr(ctx)?;
                }
                ctx.ops.push(VmOp::StoreLocal(slot));
                ctx.ops.push(VmOp::Pop);
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")
    }

    fn parse_expr(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.parse_assign(ctx)
    }

    fn parse_assign(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        if let Some(tok) = self.peek()
            && tok.kind == LexKind::Ident
            && let Some(op_tok) = self.lexemes.get(self.pos + 1)
            && matches!(op_tok.text.as_str(), "=" | "+=" | "-=" | "*=" | "/=")
        {
            let name = tok.text.clone();
            let op_text = op_tok.text.clone();
            self.pos += 2;
            let slot = ctx.declare_local(&name);
            if op_text == "=" {
                self.parse_assign(ctx)?;
            } else {
                ctx.ops.push(VmOp::LoadLocal(slot));
                self.parse_assign(ctx)?;
                let bin = match op_text.as_str() {
                    "+=" => BinaryOp::Add,
                    "-=" => BinaryOp::Sub,
                    "*=" => BinaryOp::Mul,
                    "/=" => BinaryOp::Div,
                    _ => BinaryOp::Add,
                };
                ctx.ops.push(VmOp::Binary(bin));
            }
            ctx.ops.push(VmOp::StoreLocal(slot));
            return Ok(());
        }
        self.parse_or(ctx)
    }

    fn parse_or(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.parse_and(ctx)?;
        while self.eat("||") {
            self.parse_and(ctx)?;
            ctx.ops.push(VmOp::Binary(BinaryOp::Or));
        }
        Ok(())
    }

    fn parse_and(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.parse_eq(ctx)?;
        while self.eat("&&") {
            self.parse_eq(ctx)?;
            ctx.ops.push(VmOp::Binary(BinaryOp::And));
        }
        Ok(())
    }

    fn parse_eq(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.parse_rel(ctx)?;
        loop {
            if self.eat("==") {
                self.parse_rel(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Eq));
            } else if self.eat("!=") {
                self.parse_rel(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Ne));
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_rel(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.parse_add(ctx)?;
        loop {
            if self.eat("<") {
                self.parse_add(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Lt));
            } else if self.eat("<=") {
                self.parse_add(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Le));
            } else if self.eat(">") {
                self.parse_add(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Gt));
            } else if self.eat(">=") {
                self.parse_add(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Ge));
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_add(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.parse_mul(ctx)?;
        loop {
            if self.eat("+") {
                self.parse_mul(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Add));
            } else if self.eat("-") {
                self.parse_mul(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Sub));
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_mul(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.parse_unary(ctx)?;
        loop {
            if self.eat("*") {
                self.parse_unary(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Mul));
            } else if self.eat("/") {
                self.parse_unary(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Div));
            } else if self.eat("%") {
                self.parse_unary(ctx)?;
                ctx.ops.push(VmOp::Binary(BinaryOp::Mod));
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_unary(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        if self.eat("!") {
            self.parse_unary(ctx)?;
            ctx.ops.push(VmOp::Unary(UnaryOp::Not));
            return Ok(());
        }
        if self.eat("-") {
            self.parse_unary(ctx)?;
            ctx.ops.push(VmOp::Unary(UnaryOp::Neg));
            return Ok(());
        }
        if self.eat("+") {
            return self.parse_unary(ctx);
        }
        self.parse_postfix(ctx)
    }

    fn parse_postfix(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        self.parse_primary(ctx)?;
        loop {
            if self.eat(".") {
                let member = self
                    .peek()
                    .filter(|l| l.kind == LexKind::Ident)
                    .ok_or_else(|| self.err("expected member name after `.`"))?
                    .text
                    .clone();
                self.pos += 1;
                if self.at_text("(") {
                    let (argc, out_slots) = self.parse_call_args(ctx)?;
                    if let Some(builtin) = builtin_by_name(&member) {
                        ctx.ops.push(VmOp::CallBuiltin {
                            method: builtin,
                            argc: argc.saturating_add(1),
                            out_slots,
                        });
                    } else {
                        ctx.ops.push(VmOp::Pop);
                        let m_id = self.interner.intern(&member);
                        ctx.ops.push(VmOp::CallLocalMethod { name: m_id, argc });
                    }
                } else {
                    // Property access leaves receiver untouched for harmless chaining
                }
            } else if self.eat("[") {
                self.parse_expr(ctx)?;
                self.expect("]")?;
                ctx.ops.push(VmOp::IndexGet);
            } else if self.eat("++") {
                if let Some(VmOp::LoadLocal(slot)) = ctx.ops.last().copied() {
                    ctx.ops.push(VmOp::PushInt(1));
                    ctx.ops.push(VmOp::Binary(BinaryOp::Add));
                    ctx.ops.push(VmOp::StoreLocal(slot));
                }
            } else if self.eat("--") {
                if let Some(VmOp::LoadLocal(slot)) = ctx.ops.last().copied() {
                    ctx.ops.push(VmOp::PushInt(1));
                    ctx.ops.push(VmOp::Binary(BinaryOp::Sub));
                    ctx.ops.push(VmOp::StoreLocal(slot));
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_primary(&mut self, ctx: &mut FnCompileCtx) -> Result<(), ScriptCompileError> {
        let tok = self.peek().ok_or_else(|| self.err("unexpected EOF in expression"))?;
        let text = tok.text.clone();
        let kind = tok.kind;
        self.pos += 1;

        match kind {
            LexKind::IntLit(v) => {
                ctx.ops.push(VmOp::PushInt(v));
                Ok(())
            }
            LexKind::FloatLit(v) => {
                ctx.ops.push(VmOp::PushFloat(v));
                Ok(())
            }
            LexKind::StringLit => {
                let id = self.interner.intern(&text);
                ctx.ops.push(VmOp::PushStr(id));
                Ok(())
            }
            LexKind::Sym if text == "(" => {
                self.parse_expr(ctx)?;
                self.expect(")")
            }
            LexKind::Ident => {
                if text == "true" {
                    ctx.ops.push(VmOp::PushBool(true));
                    return Ok(());
                }
                if text == "false" {
                    ctx.ops.push(VmOp::PushBool(false));
                    return Ok(());
                }
                if text == "null" || text == "NULL" {
                    ctx.ops.push(VmOp::PushNull);
                    return Ok(());
                }
                if text == "new" {
                    // Skip constructor `<ClassName>(...)`
                    if self.peek().is_some_and(|l| l.kind == LexKind::Ident) {
                        self.pos += 1;
                    }
                    if self.at_text("(") {
                        let _ = self.parse_call_args(ctx)?;
                    }
                    ctx.ops.push(VmOp::PushNull);
                    return Ok(());
                }
                if text == "super" {
                    self.expect(".")?;
                    let method = self
                        .peek()
                        .filter(|l| l.kind == LexKind::Ident)
                        .ok_or_else(|| self.err("expected method name after `super.`"))?
                        .text
                        .clone();
                    self.pos += 1;
                    let (argc, _) = self.parse_call_args(ctx)?;
                    let m_id = self.interner.intern(&method);
                    ctx.ops.push(VmOp::CallSuper { method: m_id, argc });
                    return Ok(());
                }
                if text == "Math" {
                    ctx.ops.push(VmValue_Object_Math());
                    return Ok(());
                }
                if text == "Class" {
                    ctx.ops.push(VmOp::PushNull);
                    return Ok(());
                }
                if text == "CF" && self.eat("::") {
                    let next = self
                        .peek()
                        .filter(|l| l.kind == LexKind::Ident)
                        .ok_or_else(|| self.err("expected identifier after `CF::`"))?
                        .text
                        .clone();
                    self.pos += 1;
                    let _ = next;
                    ctx.ops.push(VmOp::PushNull);
                    return Ok(());
                }
                if self.at_text("(") {
                    let (argc, out_slots) = self.parse_call_args(ctx)?;
                    if let Some(builtin) = builtin_by_name(&text) {
                        ctx.ops.push(VmOp::CallBuiltin {
                            method: builtin,
                            argc,
                            out_slots,
                        });
                    } else {
                        let m_id = self.interner.intern(&text);
                        ctx.ops.push(VmOp::CallLocalMethod { name: m_id, argc });
                    }
                    return Ok(());
                }
                let slot = ctx.local_slot(&text).unwrap_or_else(|| ctx.declare_local(&text));
                ctx.ops.push(VmOp::LoadLocal(slot));
                Ok(())
            }
            _ => Err(self.err(format!("unexpected token `{text}` in expression"))),
        }
    }

    fn parse_call_args(
        &mut self,
        ctx: &mut FnCompileCtx,
    ) -> Result<(u8, [Option<u16>; 5]), ScriptCompileError> {
        self.expect("(")?;
        let mut argc = 0u8;
        let mut out_slots = [None; 5];
        while !self.at_text(")") {
            let arg_idx = usize::from(argc);
            let single_ident_slot = if let Some(tok) = self.peek()
                && tok.kind == LexKind::Ident
                && self
                    .lexemes
                    .get(self.pos + 1)
                    .is_some_and(|n| n.text == "," || n.text == ")")
            {
                Some(ctx.declare_local(&tok.text))
            } else {
                None
            };
            if arg_idx < out_slots.len() {
                out_slots[arg_idx] = single_ident_slot;
            }
            self.parse_expr(ctx)?;
            argc = argc.saturating_add(1);
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;
        Ok((argc, out_slots))
    }
}

#[allow(non_snake_case)]
fn VmValue_Object_Math() -> VmOp {
    // PushInt(0) acts as a lightweight namespace placeholder on the operand stack.
    VmOp::PushInt(0)
}

fn builtin_by_name(name: &str) -> Option<BuiltinMethod> {
    match name {
        "GetGame" => Some(BuiltinMethod::GetGame),
        "GetWorld" => Some(BuiltinMethod::GetWorld),
        "GetDate" => Some(BuiltinMethod::GetDate),
        "SetDate" => Some(BuiltinMethod::SetDate),
        "CreateHive" => Some(BuiltinMethod::CreateHive),
        "InitOffline" => Some(BuiltinMethod::InitOffline),
        "CreatePlayer" => Some(BuiltinMethod::CreatePlayer),
        "SelectPlayer" => Some(BuiltinMethod::SelectPlayer),
        "CastTo" => Some(BuiltinMethod::CastTo),
        "FindAttachmentBySlotName" => Some(BuiltinMethod::FindAttachmentBySlotName),
        "GetInventory" => Some(BuiltinMethod::GetInventory),
        "CreateInInventory" => Some(BuiltinMethod::CreateInInventory),
        "SetHealth" => Some(BuiltinMethod::SetHealth),
        "SetHealth01" => Some(BuiltinMethod::SetHealth01),
        "SetQuickBarEntityShortcut" => Some(BuiltinMethod::SetQuickBarEntityShortcut),
        "RandomInt" => Some(BuiltinMethod::RandomInt),
        "RandomFloat" => Some(BuiltinMethod::RandomFloat),
        "RandomFloatInclusive" => Some(BuiltinMethod::RandomFloatInclusive),
        "GetRPCManager" => Some(BuiltinMethod::GetRpcManager),
        "SendRPC" => Some(BuiltinMethod::SendRpc),
        "Print" => Some(BuiltinMethod::Print),
        _ => None,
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
