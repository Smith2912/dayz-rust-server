//! Enforce Script OOP Class Registry, Resolved IR Binder, Heap, and Sandboxed Evaluator.
//!
//! Compiles AST [`ProgramUnit`]s into a resolved [`RuntimeProgram`] with pre-interned [`StrId`]s,
//! O(1) indexed local slots, inheritance field layouts, ordered `modded class` dispatch chains,
//! and executes hooks inside [`VmCore`] with strict fuel, call-depth, heap, and string bounds.

use super::{
    ast::*,
    stdlib::{self, GlobalBuiltinKind, MethodBuiltinKind, StaticPropKind},
};
use crate::{
    fast_hash::{FxHashMap, FxHashSet, fx_hash_map_with_capacity},
    mission_server::config::WorldDate,
    script_vm::{
        CfRpcCall, CompiledFunction, DEFAULT_VM_MAX_STEPS, MAX_VM_CALL_DEPTH, ModParamValue,
        ScriptCompileError, StrId, StringInterner, VmExecContext, VmExecError, VmHookOutcome,
        VmRuntimeTelemetry,
    },
};
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

pub const DEFAULT_MAX_HEAP_OBJECTS: usize = 65_536;
pub const DEFAULT_MAX_DYN_STRS: usize = 8192;
pub const DEFAULT_MAX_DYN_STR_BYTES: usize = 16 * 1024 * 1024;
const DYN_STR_GC_THRESHOLD: usize = 512;
const DYN_STR_GC_BYTES_THRESHOLD: usize = 1024 * 1024;
const DYN_STR_POST_HOOK_GC_THRESHOLD: usize = 64;
const DYN_STR_POST_HOOK_GC_BYTES: usize = 64 * 1024;
pub const MAX_CONTAINER_LEN: usize = 65_536;
pub const MAX_STRING_LEN: usize = 1024 * 1024;
const MAX_TYPEDEF_DEPTH: usize = 32;

/// Per-`StrId` compile-time metadata bitflags.
pub(crate) const STR_FLAG_ANY_METHOD: u8 = 1 << 0;
pub(crate) const STR_FLAG_ANY_GLOBAL_FN: u8 = 1 << 1;
pub(crate) const STR_FLAG_MAY_NEED_LVALS: u8 = 1 << 2;
pub(crate) const STR_FLAG_MUTATES_RECV: u8 = 1 << 3;

static NEXT_PROGRAM_ID: AtomicU64 = AtomicU64::new(1);

/// Runtime handle to an object allocated on the Enforce VM heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjId(pub u32);

/// Compile-time class identifier inside [`RuntimeProgram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClassId(pub u32);

/// Compile-time function / method identifier inside [`RuntimeProgram`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncId(pub u32);

/// Pre-bound primitive coercion tag avoiding runtime `&str` type-name matches.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeCoerceKind {
    None = 0,
    Void = 1,
    Int = 2,
    Float = 3,
    Bool = 4,
    String = 5,
    Vector = 6,
}

impl TypeCoerceKind {
    #[inline]
    pub(crate) fn from_type_name(name: &str) -> Self {
        match name {
            "void" => Self::Void,
            "int" => Self::Int,
            "float" => Self::Float,
            "bool" => Self::Bool,
            "string" => Self::String,
            "vector" => Self::Vector,
            _ => Self::None,
        }
    }

    #[inline]
    pub(crate) fn default_val(self, empty_str_id: StrId) -> Val {
        match self {
            Self::Int => Val::Int(0),
            Self::Float => Val::Float(0.0),
            Self::Bool => Val::Bool(false),
            Self::Vector => Val::Vec3([0.0, 0.0, 0.0]),
            Self::String => Val::StaticStr(empty_str_id),
            Self::None | Self::Void => Val::Null,
        }
    }
}

/// Lightweight non-allocating built-in singleton or entity handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinRef {
    Game,
    World,
    Hive,
    CeApi,
    RpcManager,
    CallQueue,
    Math,
    ClassNs,
    VectorNs,
    StringNs,
    /// Zero-allocation fast item handle used when `ItemBase` has no modded script fields.
    StaticItem(StrId),
    /// Fast item handle with dynamic classname in `VmCore::dyn_strs`.
    DynItem(u32),
    /// Inventory proxy referencing either a heap entity (`Some`) or the active hook player (`None`).
    Inventory(Option<ObjId>),
    /// Zero-allocation handle for the hook player when `PlayerBase` has no modded fields.
    HookPlayer,
    /// Zero-allocation handle for the hook player's `PlayerIdentity`.
    HookIdentity,
}

/// Compact 16-byte `Copy` runtime value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Val {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Vec3([f32; 3]),
    StaticStr(StrId),
    DynStr(u32),
    Obj(ObjId),
    Builtin(BuiltinRef),
    ClassType(ClassId),
}

impl Val {
    #[inline]
    pub fn as_i64(self) -> i64 {
        match self {
            Self::Int(i) => i,
            Self::Float(f) => f as i64,
            Self::Bool(b) => i64::from(b),
            _ => 0,
        }
    }

    #[inline]
    pub fn as_f64(self) -> f64 {
        match self {
            Self::Float(f) => f,
            Self::Int(i) => i as f64,
            Self::Bool(true) => 1.0,
            _ => 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MapKey {
    Null,
    Bool(bool),
    Int(i64),
    FloatBits(u64),
    Str(String),
    Obj(ObjId),
    ClassType(ClassId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameEntityKind {
    Player,
    Item,
    WorldObject,
}

#[derive(Debug, Clone)]
pub struct GameEntityObj {
    pub class_id: ClassId,
    pub classname: String,
    pub kind: GameEntityKind,
    pub position: [f32; 3],
    pub orientation: [f32; 3],
    pub health01: f32,
    pub max_health: f32,
    pub allow_damage: bool,
    pub identity: Option<ObjId>,
    pub attachments: Vec<(String, ObjId)>,
    pub inventory: Vec<ObjId>,
    pub quickbar: Vec<(ObjId, i32)>,
    pub alive: bool,
    pub is_hook_player: bool,
    pub fields: Vec<Val>,
}

#[derive(Debug, Clone)]
pub struct IdentityObj {
    pub uid: String,
    pub plain_id: String,
    pub name: String,
    pub player_id: i32,
}

#[derive(Debug, Clone)]
pub enum HeapObject {
    Instance {
        class_id: ClassId,
        fields: Vec<Val>,
    },
    Array {
        elem_type: String,
        items: Vec<Val>,
    },
    Map {
        key_type: String,
        val_type: String,
        entries: Vec<(MapKey, Val)>,
    },
    Set {
        elem_type: String,
        items: Vec<Val>,
    },
    Param {
        arity: u8,
        values: [Val; 4],
    },
    GameEntity(GameEntityObj),
    Identity(IdentityObj),
    ParamsReadContext {
        params: Vec<ModParamValue>,
        cursor: usize,
    },
    FuncRef {
        target: Option<ObjId>,
        class_id: Option<ClassId>,
        method_name: StrId,
    },
}

#[derive(Debug, Clone)]
pub struct ScheduledCall {
    pub target: Option<ObjId>,
    pub class_id: Option<ClassId>,
    pub method_name: StrId,
    pub delay_ms: u64,
    pub remaining_ms: u64,
    pub repeat: bool,
    pub args: Vec<Val>,
}

#[derive(Debug, Clone)]
pub struct RegisteredRpc {
    pub mod_name: String,
    pub func_name: String,
    pub target: Option<ObjId>,
    pub class_id: Option<ClassId>,
    pub method_name: StrId,
}

// ---------------------------------------------------------------------------
// Compile-time Resolved IR & Class Registry
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BuiltinClassIds {
    pub class_root: ClassId,
    pub managed: ClassId,
    pub object: ClassId,
    pub entity_ai: ClassId,
    pub item_base: ClassId,
    pub clothing: ClassId,
    pub weapon_base: ClassId,
    pub edible_base: ClassId,
    pub man: ClassId,
    pub dayz_player: ClassId,
    pub player_base: ClassId,
    pub mission: ClassId,
    pub mission_base: ClassId,
    pub mission_server: ClassId,
    pub player_identity: ClassId,
    pub game_inventory: ClassId,
    pub cgame: ClassId,
    pub world: ClassId,
    pub hive: ClassId,
    pub ce_api: ClassId,
    pub call_queue: ClassId,
    pub rpc_manager: ClassId,
    pub params_read_context: ClassId,
    pub param: ClassId,
    pub param1: ClassId,
    pub param2: ClassId,
    pub param3: ClassId,
    pub param4: ClassId,
    pub array: ClassId,
    pub map: ClassId,
    pub set: ClassId,
}

#[derive(Debug, Clone)]
pub struct FieldMeta {
    pub name: String,
    pub name_id: StrId,
    pub resolved_type: TypeRef,
    pub(crate) coerce_kind: TypeCoerceKind,
    pub(crate) default_val: Val,
    pub is_array: bool,
    pub array_size: Option<RExpr>,
    pub init: Option<RExpr>,
}

#[derive(Debug, Clone)]
pub struct StaticFieldMeta {
    pub slot: usize,
    pub name_id: StrId,
    pub resolved_type: TypeRef,
    pub(crate) coerce_kind: TypeCoerceKind,
    pub(crate) default_val: Val,
    pub is_array: bool,
    pub init: Option<RExpr>,
}

#[derive(Debug, Clone)]
pub struct ClassInfo {
    pub id: ClassId,
    pub name: String,
    pub name_id: StrId,
    pub base: Option<ClassId>,
    pub is_builtin: bool,
    /// Flattened instance fields (base -> derived -> modded).
    pub fields: Vec<FieldMeta>,
    /// Precomputed default field values matching `fields` 1-to-1.
    pub(crate) default_field_vals: Vec<Val>,
    pub(crate) field_index: FxHashMap<StrId, usize>,
    /// Own static fields mapped to indices in `VmCore::static_slots`.
    pub(crate) static_fields: FxHashMap<StrId, usize>,
    /// Own constructors (non-modded + modded layers).
    pub constructors: Vec<FuncId>,
    /// Own destructors (non-modded + modded layers).
    pub destructors: Vec<FuncId>,
    /// Flattened dispatch chains for every method reachable on this class.
    pub(crate) method_chains: FxHashMap<StrId, Vec<FuncId>>,
    /// True if script code added fields or modded methods on this class.
    pub has_script_fields: bool,
    pub has_script_methods: bool,
}

#[derive(Debug, Clone)]
pub struct ParamMeta {
    pub slot: u16,
    pub resolved_type: TypeRef,
    pub(crate) coerce_kind: TypeCoerceKind,
    pub(crate) default_val: Val,
    pub is_out: bool,
    pub is_inout: bool,
    pub default_value: Option<RExpr>,
}

#[derive(Debug, Clone)]
pub struct ResolvedFunc {
    pub id: FuncId,
    pub origin_mod: String,
    pub owner_class: Option<ClassId>,
    pub name: String,
    pub name_id: StrId,
    pub kind: MethodKind,
    pub is_proto: bool,
    pub return_type: TypeRef,
    pub(crate) ret_coerce: TypeCoerceKind,
    pub(crate) default_ret_val: Val,
    pub(crate) has_out_params: bool,
    pub params: Vec<ParamMeta>,
    pub local_count: usize,
    pub local_types: Vec<Option<String>>,
    pub(crate) local_coerce_kinds: Vec<TypeCoerceKind>,
    pub body: Option<Vec<RStmt>>,
    pub node_count: usize,
}

#[derive(Debug, Clone)]
pub enum RStmt {
    Block(Vec<RStmt>),
    Empty,
    VarInit {
        slot: u16,
        type_name: String,
        coerce_kind: TypeCoerceKind,
        default_val: Val,
        is_array: bool,
        array_size: Option<RExpr>,
        init: Option<RExpr>,
    },
    If {
        cond: RExpr,
        then_branch: Box<RStmt>,
        else_branch: Option<Box<RStmt>>,
    },
    While {
        cond: RExpr,
        body: Box<RStmt>,
    },
    DoWhile {
        body: Box<RStmt>,
        cond: RExpr,
    },
    For {
        init: Option<Box<RStmt>>,
        cond: Option<RExpr>,
        step: Vec<RExpr>,
        body: Box<RStmt>,
    },
    ForEach {
        key_slot: Option<u16>,
        val_slot: u16,
        iterable: RExpr,
        body: Box<RStmt>,
    },
    Switch {
        expr: RExpr,
        cases: Vec<RSwitchCase>,
    },
    Break,
    Continue,
    Return(Option<RExpr>),
    Delete(RExpr),
    ExprStmt(RExpr),
}

#[derive(Debug, Clone)]
pub enum RSwitchLabel {
    Case(RExpr),
    Default,
}

#[derive(Debug, Clone)]
pub struct RSwitchCase {
    pub labels: Vec<RSwitchLabel>,
    pub stmts: Vec<RStmt>,
}

#[derive(Debug, Clone)]
pub enum RExpr {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    VecLit([f32; 3]),
    Str(StrId),
    This,
    Super,
    Local(u16),
    Name(StrId),
    ArrayLit(Vec<RExpr>),
    Unary {
        op: UnOp,
        expr: Box<RExpr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<RExpr>,
        rhs: Box<RExpr>,
    },
    Assign {
        op: AssignOp,
        target: Box<RExpr>,
        value: Box<RExpr>,
    },
    Ternary {
        cond: Box<RExpr>,
        then_expr: Box<RExpr>,
        else_expr: Box<RExpr>,
    },
    Member {
        object: Box<RExpr>,
        member: StrId,
    },
    Scoped {
        base: Box<RExpr>,
        member: StrId,
    },
    Index {
        object: Box<RExpr>,
        index: Box<RExpr>,
    },
    Call {
        callee: Box<RExpr>,
        args: Vec<RExpr>,
    },
    MethodCall {
        object: Box<RExpr>,
        method: StrId,
        args: Vec<RExpr>,
    },
    SuperCall {
        method: StrId,
        args: Vec<RExpr>,
    },
    New {
        resolved_type: TypeRef,
        args: Vec<RExpr>,
    },
    Delete(Box<RExpr>),
    PrefixUpdate {
        op: UpdateOp,
        target: Box<RExpr>,
    },
    PostfixUpdate {
        op: UpdateOp,
        target: Box<RExpr>,
    },
    Cast {
        resolved_type: TypeRef,
        coerce_kind: TypeCoerceKind,
        expr: Box<RExpr>,
    },
}

/// Compile-time constant parameter for straight-line `SendRPC` superinstructions.
#[derive(Debug, Clone)]
pub(crate) enum FastConstParam {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(StrId),
    Vec3([f32; 3]),
}

/// Straight-line superinstruction lowered at compile time for pure-effect mission hooks.
#[derive(Debug, Clone)]
pub(crate) enum FastOp {
    SetDate {
        date: WorldDate,
    },
    SendRpcConst {
        mod_id: StrId,
        func_id: StrId,
        params: Vec<FastConstParam>,
    },
    CreateInInventoryStatic {
        item_id: StrId,
        is_attachment: bool,
    },
    HiveInit {
        online: bool,
    },
    PrintConst {
        msg_id: StrId,
    },
}

/// Pre-lowered straight-line execution plan for a `MissionServer` hook chain.
///
/// Always preserves exact `executed_layers`, `total_steps`, `max_depth` call-depth checks,
/// and `max_steps` fuel cutoffs (falling back to the step-by-step interpreter if fuel or
/// depth limits could trigger, or if dynamic `PlayerBase`/`ItemBase` script overrides exist).
#[derive(Debug, Clone)]
pub(crate) struct FastHookPlan {
    pub(crate) ops: Vec<FastOp>,
    pub(crate) executed_layers: usize,
    pub(crate) total_steps: u32,
    pub(crate) max_depth: usize,
    pub(crate) needs_builtin_hook_player: bool,
    pub(crate) uses_static_item: bool,
}

/// Pre-resolved `MissionServer` lifecycle hook chain for O(1) dispatch without hashing.
#[derive(Debug, Clone)]
pub(crate) struct HotHookEntry {
    pub(crate) method_id: StrId,
    pub(crate) chain: Vec<FuncId>,
    pub(crate) fast_plan: Option<FastHookPlan>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HotMissionHooks {
    pub(crate) on_init: Option<HotHookEntry>,
    pub(crate) starting_equip_setup: Option<HotHookEntry>,
    pub(crate) on_client_ready: Option<HotHookEntry>,
    pub(crate) on_client_disconnected: Option<HotHookEntry>,
    pub(crate) on_update: Option<HotHookEntry>,
    pub(crate) create_character: Option<HotHookEntry>,
    pub(crate) on_event: Option<HotHookEntry>,
}

/// Complete compiled Enforce Script runtime program.
#[derive(Debug, Clone)]
pub struct RuntimeProgram {
    pub program_id: u64,
    pub builtins: BuiltinClassIds,
    pub classes: Vec<ClassInfo>,
    pub(crate) class_by_name: FxHashMap<String, ClassId>,
    pub(crate) class_by_str: FxHashMap<StrId, ClassId>,
    pub functions: Vec<ResolvedFunc>,
    pub(crate) global_functions: FxHashMap<StrId, Vec<FuncId>>,
    pub global_vars: Vec<StaticFieldMeta>,
    pub(crate) global_var_index: FxHashMap<StrId, usize>,
    pub static_fields: Vec<StaticFieldMeta>,
    pub(crate) typedefs: FxHashMap<String, TypeRef>,
    pub(crate) scoped_enums: FxHashMap<(StrId, StrId), i64>,
    pub(crate) unscoped_enums_by_str: FxHashMap<StrId, i64>,
    pub mission_class: ClassId,
    pub create_custom_mission_fn: Option<FuncId>,
    pub total_nodes: usize,
    pub(crate) empty_str_id: StrId,
    pub(crate) cf_str_id: Option<StrId>,
    pub(crate) rpc_manager_str_id: Option<StrId>,
    pub(crate) global_builtin_by_str: Vec<GlobalBuiltinKind>,
    pub(crate) method_builtin_by_str: Vec<MethodBuiltinKind>,
    pub(crate) str_flags: Vec<u8>,
    pub(crate) builtin_ns_by_str: Vec<Option<BuiltinRef>>,
    pub(crate) static_prop_by_str: Vec<StaticPropKind>,
    pub(crate) hot_hooks: HotMissionHooks,
    pub(crate) player_base_has_script: bool,
    pub(crate) item_base_has_script: bool,
}

impl RuntimeProgram {
    #[inline]
    pub(crate) fn global_builtin(&self, id: StrId) -> GlobalBuiltinKind {
        self.global_builtin_by_str
            .get(id.0 as usize)
            .copied()
            .unwrap_or(GlobalBuiltinKind::None)
    }

    #[inline]
    pub(crate) fn method_builtin(&self, id: StrId) -> MethodBuiltinKind {
        self.method_builtin_by_str
            .get(id.0 as usize)
            .copied()
            .unwrap_or(MethodBuiltinKind::None)
    }

    #[inline]
    pub(crate) fn str_flags(&self, id: StrId) -> u8 {
        self.str_flags.get(id.0 as usize).copied().unwrap_or(0)
    }

    #[inline]
    pub(crate) fn builtin_ns(&self, id: StrId) -> Option<BuiltinRef> {
        self.builtin_ns_by_str.get(id.0 as usize).copied().flatten()
    }

    #[inline]
    pub(crate) fn static_prop(&self, id: StrId) -> StaticPropKind {
        self.static_prop_by_str
            .get(id.0 as usize)
            .copied()
            .unwrap_or(StaticPropKind::None)
    }

    #[inline]
    pub fn is_subclass_of(&self, sub: ClassId, target: ClassId) -> bool {
        let mut cur = Some(sub);
        let mut guard = 0usize;
        while let Some(cid) = cur {
            if cid == target {
                return true;
            }
            cur = self.classes.get(cid.0 as usize).and_then(|c| c.base);
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        false
    }

    #[inline]
    pub fn lookup_class(&self, name: &str) -> Option<ClassId> {
        if let Some(&cid) = self.class_by_name.get(name) {
            return Some(cid);
        }
        // Case-insensitive fallback for engine names
        self.classes
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
            .map(|c| c.id)
    }

    pub fn resolve_typedef(&self, ty: &TypeRef) -> TypeRef {
        resolve_typedef_type_depth(ty, &self.typedefs, 0)
    }

    #[inline]
    pub fn find_static_field(&self, class_id: ClassId, field_id: StrId) -> Option<usize> {
        let mut cur = Some(class_id);
        let mut guard = 0usize;
        while let Some(cid) = cur {
            let cls = &self.classes[cid.0 as usize];
            if let Some(&slot) = cls.static_fields.get(&field_id) {
                return Some(slot);
            }
            cur = cls.base;
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        None
    }

    #[inline]
    pub fn resolve_method_chain(&self, class_id: ClassId, method_id: StrId) -> &[FuncId] {
        self.classes
            .get(class_id.0 as usize)
            .and_then(|c| c.method_chains.get(&method_id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

// ---------------------------------------------------------------------------
// 3-Pass Compiler / Binder: AST -> RuntimeProgram + Legacy Metadata
// ---------------------------------------------------------------------------

struct PendingClass {
    id: ClassId,
    name: String,
    base_name: Option<String>,
    is_builtin: bool,
    own_fields: Vec<(VarDeclStmt, bool)>, // (decl, from_mod)
    own_methods: Vec<(String, FunctionDecl)>, // (origin_mod, decl)
    has_script_fields: bool,
    has_script_methods: bool,
}

pub fn build_runtime_program(
    units: &[ProgramUnit],
    interner: &mut StringInterner,
    legacy_functions: &mut Vec<CompiledFunction>,
    legacy_chains: &mut HashMap<(String, String), Vec<usize>>,
) -> Result<RuntimeProgram, ScriptCompileError> {
    let empty_str_id = interner.intern("");
    let mut pending_classes: Vec<PendingClass> = Vec::new();
    let mut class_by_name: FxHashMap<String, ClassId> = FxHashMap::default();

    let mut add_builtin = |name: &str, base: Option<&str>| -> ClassId {
        let id = ClassId(pending_classes.len() as u32);
        pending_classes.push(PendingClass {
            id,
            name: name.to_string(),
            base_name: base.map(str::to_string),
            is_builtin: true,
            own_fields: Vec::new(),
            own_methods: Vec::new(),
            has_script_fields: false,
            has_script_methods: false,
        });
        class_by_name.insert(name.to_string(), id);
        id
    };

    let class_root = add_builtin("Class", None);
    let managed = add_builtin("Managed", Some("Class"));
    let object = add_builtin("Object", Some("Managed"));
    let entity_ai = add_builtin("EntityAI", Some("Object"));
    let item_base = add_builtin("ItemBase", Some("EntityAI"));
    let clothing = add_builtin("Clothing", Some("ItemBase"));
    let weapon_base = add_builtin("Weapon_Base", Some("ItemBase"));
    let edible_base = add_builtin("Edible_Base", Some("ItemBase"));
    let man = add_builtin("Man", Some("EntityAI"));
    let dayz_player = add_builtin("DayZPlayer", Some("Man"));
    let player_base = add_builtin("PlayerBase", Some("DayZPlayer"));
    let mission = add_builtin("Mission", Some("Managed"));
    let mission_base = add_builtin("MissionBase", Some("Mission"));
    let mission_server = add_builtin("MissionServer", Some("MissionBase"));
    let player_identity = add_builtin("PlayerIdentity", Some("Managed"));
    let game_inventory = add_builtin("GameInventory", Some("Managed"));
    let cgame = add_builtin("CGame", Some("Managed"));
    let world = add_builtin("World", Some("Managed"));
    let hive = add_builtin("Hive", Some("Managed"));
    let ce_api = add_builtin("CEApi", Some("Managed"));
    let call_queue = add_builtin("ScriptCallQueue", Some("Managed"));
    let rpc_manager = add_builtin("RPCManager", Some("Managed"));
    let params_read_context = add_builtin("ParamsReadContext", Some("Managed"));
    let param = add_builtin("Param", Some("Managed"));
    let param1 = add_builtin("Param1", Some("Param"));
    let param2 = add_builtin("Param2", Some("Param"));
    let param3 = add_builtin("Param3", Some("Param"));
    let param4 = add_builtin("Param4", Some("Param"));
    let array = add_builtin("array", Some("Managed"));
    let map = add_builtin("map", Some("Managed"));
    let set = add_builtin("set", Some("Managed"));

    let builtins = BuiltinClassIds {
        class_root,
        managed,
        object,
        entity_ai,
        item_base,
        clothing,
        weapon_base,
        edible_base,
        man,
        dayz_player,
        player_base,
        mission,
        mission_base,
        mission_server,
        player_identity,
        game_inventory,
        cgame,
        world,
        hive,
        ce_api,
        call_queue,
        rpc_manager,
        params_read_context,
        param,
        param1,
        param2,
        param3,
        param4,
        array,
        map,
        set,
    };

    // Standard DayZ engine enums & constants (user scripts may override)
    let mut raw_scoped_enums: FxHashMap<(String, String), i64> = FxHashMap::default();
    let mut unscoped_enums: FxHashMap<String, i64> = FxHashMap::default();
    for (k, v) in [
        ("CALL_CATEGORY_SYSTEM", 0i64),
        ("CALL_CATEGORY_GUI", 1),
        ("CALL_CATEGORY_GAMEPLAY", 2),
        ("ECE_PLACE_ON_SURFACE", 1),
        ("ECE_INITAI", 2),
        ("ECE_CREATEPHYSICS", 4),
        ("ECE_KEEPHEIGHT", 8),
        ("ECE_SETUP", 16),
        ("ECE_LOCAL", 32),
        ("ECE_NONE", 0),
        ("RF_DEFAULT", 0),
        ("RF_LOCAL", 1),
        ("RF_IGNORE", 2),
        ("ClientNewEventTypeID", 1),
        ("ClientRespawnEventTypeID", 2),
        ("ClientReadyEventTypeID", 3),
        ("ClientDisconnectedEventTypeID", 4),
        ("ChatMessageEventTypeID", 5),
        ("StartupEventTypeID", 6),
    ] {
        unscoped_enums.insert(k.to_string(), v);
    }
    for (en, k, v) in [
        ("SingleplayerExecutionType", "Server", 0i64),
        ("SingleplayerExecutionType", "Client", 1),
        ("SingleplayerExecutionType", "Both", 2),
        ("CallType", "Server", 0),
        ("CallType", "Client", 1),
    ] {
        raw_scoped_enums.insert((en.to_string(), k.to_string()), v);
    }

    let mut typedefs: FxHashMap<String, TypeRef> = FxHashMap::default();
    let mut non_modded_enums: Vec<EnumDecl> = Vec::new();
    let mut modded_enums: Vec<EnumDecl> = Vec::new();
    let mut modded_classes: Vec<(String, ClassDecl)> = Vec::new();
    let mut raw_global_vars: Vec<VarDeclStmt> = Vec::new();
    let mut raw_global_funcs: Vec<(String, FunctionDecl)> = Vec::new();

    // Pass 1: Collect typedefs, enums, base classes, global vars, global functions
    for unit in units {
        for item in &unit.items {
            match item {
                TopLevelItem::Typedef(td) => {
                    typedefs.insert(td.alias.clone(), td.target.clone());
                }
                TopLevelItem::Enum(en) => {
                    if en.is_modded {
                        modded_enums.push(en.clone());
                    } else {
                        non_modded_enums.push(en.clone());
                    }
                }
                TopLevelItem::Class(cls) => {
                    if cls.modifiers.is_modded {
                        modded_classes.push((unit.origin.clone(), cls.clone()));
                        continue;
                    }
                    let cid = if let Some(&existing) = class_by_name.get(&cls.name) {
                        if !cls.is_forward
                            && let Some(ref b) = cls.base
                        {
                            pending_classes[existing.0 as usize].base_name = Some(b.name.clone());
                        }
                        existing
                    } else {
                        let id = ClassId(pending_classes.len() as u32);
                        let base_name = cls
                            .base
                            .as_ref()
                            .map(|b| b.name.clone())
                            .or_else(|| Some("Managed".to_string()));
                        pending_classes.push(PendingClass {
                            id,
                            name: cls.name.clone(),
                            base_name,
                            is_builtin: false,
                            own_fields: Vec::new(),
                            own_methods: Vec::new(),
                            has_script_fields: false,
                            has_script_methods: false,
                        });
                        class_by_name.insert(cls.name.clone(), id);
                        id
                    };
                    for member in &cls.members {
                        match member {
                            ClassMember::Field(f) => {
                                if !f.modifiers.is_static {
                                    pending_classes[cid.0 as usize].has_script_fields = true;
                                }
                                pending_classes[cid.0 as usize]
                                    .own_fields
                                    .push((f.clone(), false));
                            }
                            ClassMember::Method(m) => {
                                pending_classes[cid.0 as usize].has_script_methods = true;
                                pending_classes[cid.0 as usize]
                                    .own_methods
                                    .push((unit.origin.clone(), m.clone()));
                            }
                            ClassMember::Enum(en) => {
                                non_modded_enums.push(en.clone());
                            }
                            ClassMember::Typedef(td) => {
                                typedefs.insert(td.alias.clone(), td.target.clone());
                            }
                        }
                    }
                }
                TopLevelItem::GlobalVar(gv) => {
                    raw_global_vars.push(gv.clone());
                }
                TopLevelItem::Function(f) => {
                    raw_global_funcs.push((unit.origin.clone(), f.clone()));
                }
            }
        }
    }

    // Pass 2: Apply modded classes in deterministic load order
    for (origin, cls) in modded_classes {
        let cid = if let Some(&existing) = class_by_name.get(&cls.name) {
            existing
        } else {
            let id = ClassId(pending_classes.len() as u32);
            pending_classes.push(PendingClass {
                id,
                name: cls.name.clone(),
                base_name: cls
                    .base
                    .as_ref()
                    .map(|b| b.name.clone())
                    .or_else(|| Some("Managed".to_string())),
                is_builtin: false,
                own_fields: Vec::new(),
                own_methods: Vec::new(),
                has_script_fields: false,
                has_script_methods: false,
            });
            class_by_name.insert(cls.name.clone(), id);
            id
        };
        for member in &cls.members {
            match member {
                ClassMember::Field(f) => {
                    if !f.modifiers.is_static {
                        pending_classes[cid.0 as usize].has_script_fields = true;
                    }
                    pending_classes[cid.0 as usize]
                        .own_fields
                        .push((f.clone(), true));
                }
                ClassMember::Method(m) => {
                    pending_classes[cid.0 as usize].has_script_methods = true;
                    pending_classes[cid.0 as usize]
                        .own_methods
                        .push((origin.clone(), m.clone()));
                }
                ClassMember::Enum(en) => {
                    modded_enums.push(en.clone());
                }
                ClassMember::Typedef(td) => {
                    typedefs.insert(td.alias.clone(), td.target.clone());
                }
            }
        }
    }

    validate_typedefs_acyclic(&typedefs)?;

    // Evaluate enums (non-modded first, then modded)
    let mut enum_last_val: FxHashMap<String, i64> = FxHashMap::default();
    for en in non_modded_enums.iter().chain(modded_enums.iter()) {
        let mut next_val = if en.is_modded {
            enum_last_val
                .get(&en.name)
                .map(|v| v.wrapping_add(1))
                .unwrap_or(0)
        } else if let Some(ref base) = en.base {
            enum_last_val
                .get(base)
                .map(|v| v.wrapping_add(1))
                .unwrap_or(0)
        } else {
            0
        };
        for variant in &en.variants {
            let val = if let Some(ref expr) = variant.value {
                eval_const_enum_expr(expr, &raw_scoped_enums, &unscoped_enums)
            } else {
                next_val
            };
            if !en.name.is_empty() {
                raw_scoped_enums.insert((en.name.clone(), variant.name.clone()), val);
            }
            unscoped_enums.insert(variant.name.clone(), val);
            next_val = val.wrapping_add(1);
            enum_last_val.insert(en.name.clone(), val);
        }
    }

    let mut scoped_enums: FxHashMap<(StrId, StrId), i64> =
        fx_hash_map_with_capacity(raw_scoped_enums.len());
    for ((en, var), val) in raw_scoped_enums {
        let eid = interner.intern(&en);
        let vid = interner.intern(&var);
        scoped_enums.insert((eid, vid), val);
    }

    let mut unscoped_enums_by_str = fx_hash_map_with_capacity(unscoped_enums.len());
    for (k, &v) in &unscoped_enums {
        let id = interner.intern(k);
        unscoped_enums_by_str.insert(id, v);
    }

    // Resolve class base links & detect inheritance cycles
    let mut base_ids: Vec<Option<ClassId>> = vec![None; pending_classes.len()];
    for pc in &pending_classes {
        if let Some(ref bname) = pc.base_name {
            let resolved_base = resolve_typedef_name(bname, &typedefs);
            if let Some(&bid) = class_by_name.get(&resolved_base)
                && bid != pc.id
            {
                base_ids[pc.id.0 as usize] = Some(bid);
            } else if !pc.is_builtin {
                base_ids[pc.id.0 as usize] = Some(managed);
            }
        }
    }
    for i in 0..pending_classes.len() {
        let mut cur = base_ids[i];
        let mut seen = FxHashSet::default();
        seen.insert(ClassId(i as u32));
        while let Some(cid) = cur {
            if !seen.insert(cid) {
                return Err(ScriptCompileError::Parse {
                    offset: 0,
                    message: format!(
                        "cyclic class inheritance involving `{}`",
                        pending_classes[i].name
                    ),
                });
            }
            cur = base_ids[cid.0 as usize];
        }
    }

    // Build initial ClassInfo shells
    let mut class_by_str = fx_hash_map_with_capacity(pending_classes.len());
    let mut classes: Vec<ClassInfo> = pending_classes
        .iter()
        .map(|pc| {
            let name_id = interner.intern(&pc.name);
            class_by_str.insert(name_id, pc.id);
            ClassInfo {
                id: pc.id,
                name: pc.name.clone(),
                name_id,
                base: base_ids[pc.id.0 as usize],
                is_builtin: pc.is_builtin,
                fields: Vec::new(),
                default_field_vals: Vec::new(),
                field_index: FxHashMap::default(),
                static_fields: FxHashMap::default(),
                constructors: Vec::new(),
                destructors: Vec::new(),
                method_chains: FxHashMap::default(),
                has_script_fields: pc.has_script_fields,
                has_script_methods: pc.has_script_methods,
            }
        })
        .collect();

    // Propagate has_script_fields / has_script_methods down to subclasses
    for i in 0..classes.len() {
        let mut cur = classes[i].base;
        while let Some(bid) = cur {
            if classes[bid.0 as usize].has_script_fields {
                classes[i].has_script_fields = true;
            }
            if classes[bid.0 as usize].has_script_methods {
                classes[i].has_script_methods = true;
            }
            cur = classes[bid.0 as usize].base;
        }
    }

    // Compile static fields, global vars, instance fields, methods & functions
    let mut resolved_functions: Vec<ResolvedFunc> = Vec::new();
    let mut static_fields: Vec<StaticFieldMeta> = Vec::new();
    let mut own_methods_map: Vec<FxHashMap<StrId, Vec<FuncId>>> =
        vec![FxHashMap::default(); classes.len()];

    // Global variables
    let mut global_vars = Vec::new();
    let mut global_var_index = FxHashMap::default();
    for gv in &raw_global_vars {
        let resolved_ty = resolve_typedef_type(&gv.ty, &typedefs);
        let coerce_kind = TypeCoerceKind::from_type_name(&resolved_ty.name);
        let default_val = coerce_kind.default_val(empty_str_id);
        for decl in &gv.declarators {
            let slot = global_vars.len();
            let name_id = interner.intern(&decl.name);
            let init = decl
                .init
                .as_ref()
                .map(|e| bind_standalone_expr(e, interner, &typedefs, empty_str_id));
            global_vars.push(StaticFieldMeta {
                slot,
                name_id,
                resolved_type: resolved_ty.clone(),
                coerce_kind,
                default_val,
                is_array: decl.is_array,
                init,
            });
            global_var_index.insert(name_id, slot);
        }
    }

    // Class fields (instance + static) and methods
    // Build topological order (base before derived) for field layout flattening
    let topo = topo_sort_classes(&classes);
    for &cid in &topo {
        let mut fields = Vec::new();
        let mut default_field_vals = Vec::new();
        let mut field_index = FxHashMap::default();
        if let Some(bid) = classes[cid.0 as usize].base {
            fields = classes[bid.0 as usize].fields.clone();
            default_field_vals = classes[bid.0 as usize].default_field_vals.clone();
            field_index = classes[bid.0 as usize].field_index.clone();
        }
        let pc = &pending_classes[cid.0 as usize];
        for (fdecl, _) in &pc.own_fields {
            let resolved_ty = resolve_typedef_type(&fdecl.ty, &typedefs);
            let coerce_kind = TypeCoerceKind::from_type_name(&resolved_ty.name);
            let default_val = coerce_kind.default_val(empty_str_id);
            for decl in &fdecl.declarators {
                let name_id = interner.intern(&decl.name);
                let init = decl
                    .init
                    .as_ref()
                    .map(|e| bind_standalone_expr(e, interner, &typedefs, empty_str_id));
                if fdecl.modifiers.is_static || fdecl.modifiers.is_const {
                    let slot = static_fields.len();
                    static_fields.push(StaticFieldMeta {
                        slot,
                        name_id,
                        resolved_type: resolved_ty.clone(),
                        coerce_kind,
                        default_val,
                        is_array: decl.is_array,
                        init,
                    });
                    classes[cid.0 as usize].static_fields.insert(name_id, slot);
                } else {
                    let array_size = decl
                        .array_size
                        .as_ref()
                        .map(|e| bind_standalone_expr(e, interner, &typedefs, empty_str_id));
                    let fmeta = FieldMeta {
                        name: decl.name.clone(),
                        name_id,
                        resolved_type: resolved_ty.clone(),
                        coerce_kind,
                        default_val,
                        is_array: decl.is_array,
                        array_size,
                        init,
                    };
                    if let Some(&existing_idx) = field_index.get(&name_id) {
                        fields[existing_idx] = fmeta;
                        default_field_vals[existing_idx] = default_val;
                    } else {
                        let idx = fields.len();
                        fields.push(fmeta);
                        default_field_vals.push(default_val);
                        field_index.insert(name_id, idx);
                    }
                }
            }
        }
        classes[cid.0 as usize].fields = fields;
        classes[cid.0 as usize].default_field_vals = default_field_vals;
        classes[cid.0 as usize].field_index = field_index;

        for (origin, mdecl) in &pc.own_methods {
            let func_id = FuncId(resolved_functions.len() as u32);
            let rf = bind_function(
                func_id,
                origin,
                Some(cid),
                mdecl,
                interner,
                &typedefs,
                empty_str_id,
            );
            let name_id = rf.name_id;
            match mdecl.kind {
                MethodKind::Constructor => classes[cid.0 as usize].constructors.push(func_id),
                MethodKind::Destructor => classes[cid.0 as usize].destructors.push(func_id),
                MethodKind::Normal => {
                    own_methods_map[cid.0 as usize]
                        .entry(name_id)
                        .or_default()
                        .push(func_id);
                }
            }
            resolved_functions.push(rf);
        }
    }

    // Flatten method dispatch chains (base -> derived -> modded layers)
    for &cid in &topo {
        let mut chains: FxHashMap<StrId, Vec<FuncId>> =
            if let Some(bid) = classes[cid.0 as usize].base {
                classes[bid.0 as usize].method_chains.clone()
            } else {
                FxHashMap::default()
            };
        for (&mid, own_layers) in &own_methods_map[cid.0 as usize] {
            chains
                .entry(mid)
                .or_default()
                .extend(own_layers.iter().copied());
        }
        classes[cid.0 as usize].method_chains = chains;
    }

    // Global functions
    let mut global_functions: FxHashMap<StrId, Vec<FuncId>> = FxHashMap::default();
    let mut create_custom_mission_fn: Option<FuncId> = None;
    for (origin, fdecl) in &raw_global_funcs {
        let func_id = FuncId(resolved_functions.len() as u32);
        let rf = bind_function(
            func_id,
            origin,
            None,
            fdecl,
            interner,
            &typedefs,
            empty_str_id,
        );
        let name_id = rf.name_id;
        if fdecl.name == "CreateCustomMission" {
            create_custom_mission_fn = Some(func_id);
        }
        global_functions.entry(name_id).or_default().push(func_id);
        resolved_functions.push(rf);
    }

    // Determine primary mission class (last user subclass of MissionServer/MissionBase/Mission, else MissionServer)
    let mut mission_class = mission_server;
    for cls in &classes {
        if !cls.is_builtin
            && (is_subclass_in_vec(&classes, cls.id, mission_server)
                || is_subclass_in_vec(&classes, cls.id, mission_base)
                || is_subclass_in_vec(&classes, cls.id, mission))
        {
            mission_class = cls.id;
        }
    }

    // Populate backwards-compatible CompiledFunction list & method_chains
    let mut total_nodes = 0usize;
    let mut func_to_legacy_idx: Vec<usize> = Vec::with_capacity(resolved_functions.len());
    for rf in &resolved_functions {
        total_nodes += rf.node_count.max(1);
        let legacy_idx = legacy_functions.len();
        func_to_legacy_idx.push(legacy_idx);
        let class_name = match rf.owner_class {
            Some(cid) => {
                let raw = &classes[cid.0 as usize].name;
                if cid == mission_class
                    || raw.eq_ignore_ascii_case("CustomMission")
                    || raw.eq_ignore_ascii_case("MissionServer")
                    || raw.eq_ignore_ascii_case("MissionBase")
                {
                    "MissionServer".to_string()
                } else {
                    raw.clone()
                }
            }
            None => "Global".to_string(),
        };
        let class_id = interner.intern(&class_name);
        legacy_functions.push(CompiledFunction {
            origin_mod: rf.origin_mod.clone(),
            class_id,
            class_name,
            method_name: rf.name.clone(),
            param_slots: rf.params.iter().map(|p| p.slot).collect(),
            local_count: rf.local_count,
            ops: Vec::new(),
        });
    }

    // Populate legacy_chains for all classes & globals & normalized MissionServer
    for (mid, fids) in &global_functions {
        let mname = interner.get(*mid).to_string();
        let indices: Vec<usize> = fids
            .iter()
            .map(|f| func_to_legacy_idx[f.0 as usize])
            .collect();
        legacy_chains.insert(("Global".to_string(), mname), indices);
    }
    for cls in &classes {
        for (&mid, fids) in &cls.method_chains {
            let mname = interner.get(mid).to_string();
            let indices: Vec<usize> = fids
                .iter()
                .map(|f| func_to_legacy_idx[f.0 as usize])
                .collect();
            if !indices.is_empty() {
                legacy_chains.insert((cls.name.clone(), mname.clone()), indices.clone());
                if cls.id == mission_class {
                    legacy_chains.insert(("MissionServer".to_string(), mname), indices);
                }
            }
        }
    }

    // Build dense O(1) StrId-indexed lookup tables for builtins, namespaces, static props, and call flags
    let str_count = interner.len();
    let mut global_builtin_by_str = Vec::with_capacity(str_count);
    let mut method_builtin_by_str = Vec::with_capacity(str_count);
    let mut str_flags = Vec::with_capacity(str_count);
    let mut builtin_ns_by_str = Vec::with_capacity(str_count);
    let mut static_prop_by_str = Vec::with_capacity(str_count);
    for raw_id in 0..str_count {
        let s = interner.get(StrId(raw_id as u32));
        let gk = GlobalBuiltinKind::from_name(s);
        let mk = MethodBuiltinKind::from_name(s);
        let sp = StaticPropKind::from_name(s);
        let ns = match s {
            "Math" => Some(BuiltinRef::Math),
            "Class" => Some(BuiltinRef::ClassNs),
            "vector" => Some(BuiltinRef::VectorNs),
            "string" => Some(BuiltinRef::StringNs),
            _ => None,
        };
        let mut flags = 0u8;
        if mk.may_need_lvals() || gk == GlobalBuiltinKind::CastTo {
            flags |= STR_FLAG_MAY_NEED_LVALS;
        }
        if mk.mutates_receiver() {
            flags |= STR_FLAG_MUTATES_RECV;
        }
        global_builtin_by_str.push(gk);
        method_builtin_by_str.push(mk);
        static_prop_by_str.push(sp);
        builtin_ns_by_str.push(ns);
        str_flags.push(flags);
    }

    for cls in &classes {
        for (&mid, fids) in &cls.method_chains {
            if !fids.is_empty()
                && let Some(cell) = str_flags.get_mut(mid.0 as usize)
            {
                *cell |= STR_FLAG_ANY_METHOD;
                if fids.iter().any(|f| resolved_functions[f.0 as usize].has_out_params) {
                    *cell |= STR_FLAG_MAY_NEED_LVALS;
                }
            }
        }
    }
    for (&gid, fids) in &global_functions {
        if !fids.is_empty()
            && let Some(cell) = str_flags.get_mut(gid.0 as usize)
        {
            *cell |= STR_FLAG_ANY_GLOBAL_FN;
            if fids.iter().any(|f| resolved_functions[f.0 as usize].has_out_params) {
                *cell |= STR_FLAG_MAY_NEED_LVALS;
            }
        }
    }

    let resolve_hot = |name: &str, has_player_param0: bool| -> Option<HotHookEntry> {
        let mid = interner.get_id(name)?;
        let chain = classes[mission_class.0 as usize].method_chains.get(&mid)?;
        if chain.is_empty() {
            None
        } else {
            let fast_plan = compile_fast_hook_plan(
                mid,
                chain,
                has_player_param0,
                &resolved_functions,
                &global_builtin_by_str,
                &method_builtin_by_str,
                &str_flags,
                interner,
            );
            Some(HotHookEntry {
                method_id: mid,
                chain: chain.clone(),
                fast_plan,
            })
        }
    };
    let hot_hooks = HotMissionHooks {
        on_init: resolve_hot("OnInit", false),
        starting_equip_setup: resolve_hot("StartingEquipSetup", true),
        on_client_ready: resolve_hot("OnClientReady", false),
        on_client_disconnected: resolve_hot("OnClientDisconnected", false),
        on_update: resolve_hot("OnUpdate", false),
        create_character: resolve_hot("CreateCharacter", false),
        on_event: resolve_hot("OnEvent", false),
    };

    let player_base_has_script = classes[player_base.0 as usize].has_script_fields
        || classes[player_base.0 as usize].has_script_methods;
    let item_base_has_script = classes[item_base.0 as usize].has_script_fields
        || classes[item_base.0 as usize].has_script_methods;
    let cf_str_id = interner.get_id("CF");
    let rpc_manager_str_id = interner.get_id("RPCManager");

    let program_id = NEXT_PROGRAM_ID.fetch_add(1, Ordering::Relaxed);
    Ok(RuntimeProgram {
        program_id,
        builtins,
        classes,
        class_by_name,
        class_by_str,
        functions: resolved_functions,
        global_functions,
        global_vars,
        global_var_index,
        static_fields,
        typedefs,
        scoped_enums,
        unscoped_enums_by_str,
        mission_class,
        create_custom_mission_fn,
        total_nodes,
        empty_str_id,
        cf_str_id,
        rpc_manager_str_id,
        global_builtin_by_str,
        method_builtin_by_str,
        str_flags,
        builtin_ns_by_str,
        static_prop_by_str,
        hot_hooks,
        player_base_has_script,
        item_base_has_script,
    })
}

#[allow(clippy::too_many_arguments)]
fn compile_fast_hook_plan(
    hook_method_id: StrId,
    chain: &[FuncId],
    has_player_param0: bool,
    functions: &[ResolvedFunc],
    global_builtin_by_str: &[GlobalBuiltinKind],
    method_builtin_by_str: &[MethodBuiltinKind],
    str_flags: &[u8],
    interner: &StringInterner,
) -> Option<FastHookPlan> {
    struct PlanBuilder<'a> {
        hook_method_id: StrId,
        chain: &'a [FuncId],
        has_player_param0: bool,
        functions: &'a [ResolvedFunc],
        global_builtin_by_str: &'a [GlobalBuiltinKind],
        method_builtin_by_str: &'a [MethodBuiltinKind],
        str_flags: &'a [u8],
        interner: &'a StringInterner,
        ops: Vec<FastOp>,
        executed_layers: usize,
        total_steps: u32,
        max_depth: usize,
        needs_builtin_hook_player: bool,
        uses_static_item: bool,
    }

    impl PlanBuilder<'_> {
        fn bump(&mut self, n: u32) -> Option<()> {
            self.total_steps = self.total_steps.checked_add(n)?;
            Some(())
        }

        fn is_pure_global_builtin(&self, expr: &RExpr, kind: GlobalBuiltinKind) -> bool {
            let RExpr::Call { callee, args } = expr else {
                return false;
            };
            if !args.is_empty() {
                return false;
            }
            let RExpr::Name(id) = callee.as_ref() else {
                return false;
            };
            let idx = id.0 as usize;
            let flags = self.str_flags.get(idx).copied().unwrap_or(0);
            (flags & (STR_FLAG_ANY_METHOD | STR_FLAG_ANY_GLOBAL_FN)) == 0
                && self.global_builtin_by_str.get(idx).copied() == Some(kind)
        }

        fn is_pure_scalar_literal(expr: &RExpr) -> bool {
            matches!(
                expr,
                RExpr::Null
                    | RExpr::Bool(_)
                    | RExpr::Int(_)
                    | RExpr::Float(_)
                    | RExpr::VecLit(_)
                    | RExpr::Str(_)
            )
        }

        fn literal_as_i32(expr: &RExpr) -> Option<i32> {
            match expr {
                RExpr::Int(i) => Some(*i as i32),
                RExpr::Float(f) => Some((*f as i64) as i32),
                RExpr::Bool(b) => Some(i32::from(*b)),
                _ => None,
            }
        }

        fn literal_as_fast_param(expr: &RExpr) -> Option<FastConstParam> {
            match expr {
                RExpr::Bool(b) => Some(FastConstParam::Bool(*b)),
                RExpr::Int(i) => Some(FastConstParam::Int(*i)),
                RExpr::Float(f) => Some(FastConstParam::Float(*f)),
                RExpr::Str(id) => Some(FastConstParam::Str(*id)),
                RExpr::VecLit(v) => Some(FastConstParam::Vec3(*v)),
                _ => None,
            }
        }

        fn lower_layer(&mut self, pos: usize, depth: usize) -> Option<()> {
            let fid = *self.chain.get(pos)?;
            let func = self.functions.get(fid.0 as usize)?;
            if func.has_out_params {
                return None;
            }
            let Some(ref body) = func.body else {
                // Stub without body: returns default without bumping layers_run or steps.
                return Some(());
            };
            if self.has_player_param0 {
                if func.params.len() > 2 {
                    return None;
                }
                if let Some(p0) = func.params.first()
                    && (p0.coerce_kind != TypeCoerceKind::None || p0.default_value.is_some())
                {
                    return None;
                }
                if let Some(p1) = func.params.get(1)
                    && (p1.default_value.is_some()
                        || !matches!(
                            p1.coerce_kind,
                            TypeCoerceKind::Bool | TypeCoerceKind::Int | TypeCoerceKind::None
                        ))
                {
                    return None;
                }
            } else if !func.params.is_empty() {
                return None;
            }

            self.executed_layers += 1;
            self.max_depth = self.max_depth.max(depth);
            let player_slot = if self.has_player_param0 {
                func.params.first().map(|p| p.slot)
            } else {
                None
            };
            let second_param_slot = if self.has_player_param0 {
                func.params.get(1).map(|p| p.slot)
            } else {
                None
            };

            for stmt in body {
                match stmt {
                    RStmt::Empty => self.bump(1)?,
                    RStmt::Return(None) => {
                        self.bump(1)?;
                        break;
                    }
                    RStmt::VarInit {
                        slot,
                        coerce_kind,
                        is_array: false,
                        init,
                        ..
                    } => {
                        if Some(*slot) == player_slot
                            || Some(*slot) == second_param_slot
                            || *coerce_kind == TypeCoerceKind::String
                        {
                            return None;
                        }
                        if let Some(init_expr) = init
                            && !Self::is_pure_scalar_literal(init_expr)
                        {
                            return None;
                        }
                        self.bump(1)?;
                    }
                    RStmt::ExprStmt(expr) => {
                        self.bump(1)?;
                        match expr {
                            RExpr::SuperCall { method, args } if *method == self.hook_method_id => {
                                let args_ok = if args.is_empty() {
                                    true
                                } else if self.has_player_param0 && args.len() == 2 {
                                    matches!(args[0], RExpr::Local(s) if Some(s) == player_slot)
                                        && matches!(args[1], RExpr::Local(s) if Some(s) == second_param_slot)
                                } else {
                                    false
                                };
                                if !args_ok {
                                    return None;
                                }
                                self.bump(1)?;
                                if pos > 0 {
                                    self.lower_layer(pos - 1, depth + 1)?;
                                } else {
                                    let mkind = self
                                        .method_builtin_by_str
                                        .get(method.0 as usize)
                                        .copied()
                                        .unwrap_or(MethodBuiltinKind::None);
                                    if mkind != MethodBuiltinKind::None {
                                        return None;
                                    }
                                }
                            }
                            RExpr::MethodCall {
                                object,
                                method,
                                args,
                            } => {
                                let midx = method.0 as usize;
                                let mkind = self
                                    .method_builtin_by_str
                                    .get(midx)
                                    .copied()
                                    .unwrap_or(MethodBuiltinKind::None);
                                let mflags = self.str_flags.get(midx).copied().unwrap_or(0);
                                if (mflags & (STR_FLAG_MAY_NEED_LVALS | STR_FLAG_MUTATES_RECV)) != 0
                                {
                                    return None;
                                }
                                match mkind {
                                    MethodBuiltinKind::SetDate => {
                                        let RExpr::MethodCall {
                                            object: game_expr,
                                            method: gw_mid,
                                            args: gw_args,
                                        } = object.as_ref()
                                        else {
                                            return None;
                                        };
                                        if !gw_args.is_empty()
                                            || self
                                                .method_builtin_by_str
                                                .get(gw_mid.0 as usize)
                                                .copied()
                                                != Some(MethodBuiltinKind::GetWorld)
                                            || !self.is_pure_global_builtin(
                                                game_expr,
                                                GlobalBuiltinKind::GetGame,
                                            )
                                        {
                                            return None;
                                        }
                                        if args.len() < 5
                                            || !args.iter().all(Self::is_pure_scalar_literal)
                                        {
                                            return None;
                                        }
                                        let date = WorldDate::new(
                                            Self::literal_as_i32(&args[0])?,
                                            Self::literal_as_i32(&args[1])?,
                                            Self::literal_as_i32(&args[2])?,
                                            Self::literal_as_i32(&args[3])?,
                                            Self::literal_as_i32(&args[4])?,
                                        );
                                        self.bump(3)?;
                                        if date.is_valid() {
                                            self.ops.push(FastOp::SetDate { date });
                                        }
                                    }
                                    MethodBuiltinKind::SendRpc => {
                                        if !self.is_pure_global_builtin(
                                            object,
                                            GlobalBuiltinKind::GetRpcManager,
                                        ) {
                                            return None;
                                        }
                                        if args.len() < 2 {
                                            return None;
                                        }
                                        let RExpr::Str(mod_id) = args[0] else {
                                            return None;
                                        };
                                        let RExpr::Str(func_id) = args[1] else {
                                            return None;
                                        };
                                        let mut params = Vec::with_capacity(args.len() - 2);
                                        for a in &args[2..] {
                                            params.push(Self::literal_as_fast_param(a)?);
                                        }
                                        self.bump(2)?;
                                        if !self.interner.get(mod_id).is_empty()
                                            && !self.interner.get(func_id).is_empty()
                                        {
                                            self.ops.push(FastOp::SendRpcConst {
                                                mod_id,
                                                func_id,
                                                params,
                                            });
                                        }
                                    }
                                    MethodBuiltinKind::CreateInInventory
                                    | MethodBuiltinKind::CreateAttachment => {
                                        if !self.has_player_param0 || args.len() != 1 {
                                            return None;
                                        }
                                        let RExpr::Str(item_id) = args[0] else {
                                            return None;
                                        };
                                        let RExpr::MethodCall {
                                            object: p_expr,
                                            method: gi_mid,
                                            args: gi_args,
                                        } = object.as_ref()
                                        else {
                                            return None;
                                        };
                                        if !gi_args.is_empty()
                                            || self
                                                .method_builtin_by_str
                                                .get(gi_mid.0 as usize)
                                                .copied()
                                                != Some(MethodBuiltinKind::GetInventory)
                                            || !matches!(p_expr.as_ref(), RExpr::Local(s) if Some(*s) == player_slot)
                                        {
                                            return None;
                                        }
                                        self.needs_builtin_hook_player = true;
                                        self.uses_static_item = true;
                                        self.bump(2)?;
                                        if !self.interner.get(item_id).is_empty() {
                                            self.ops.push(FastOp::CreateInInventoryStatic {
                                                item_id,
                                                is_attachment: mkind
                                                    == MethodBuiltinKind::CreateAttachment,
                                            });
                                        }
                                    }
                                    MethodBuiltinKind::InitOffline
                                    | MethodBuiltinKind::InitOnline => {
                                        if !args.is_empty()
                                            || !self.is_pure_global_builtin(
                                                object,
                                                GlobalBuiltinKind::GetHive,
                                            )
                                        {
                                            return None;
                                        }
                                        self.bump(2)?;
                                        self.ops.push(FastOp::HiveInit {
                                            online: mkind == MethodBuiltinKind::InitOnline,
                                        });
                                    }
                                    _ => return None,
                                }
                            }
                            RExpr::Call { callee, args } => {
                                let RExpr::Name(fn_id) = callee.as_ref() else {
                                    return None;
                                };
                                let idx = fn_id.0 as usize;
                                let flags = self.str_flags.get(idx).copied().unwrap_or(0);
                                if (flags & (STR_FLAG_ANY_METHOD | STR_FLAG_ANY_GLOBAL_FN)) == 0
                                    && self.global_builtin_by_str.get(idx).copied()
                                        == Some(GlobalBuiltinKind::Print)
                                    && args.len() == 1
                                    && let RExpr::Str(msg_id) = args[0]
                                {
                                    self.bump(1)?;
                                    self.ops.push(FastOp::PrintConst { msg_id });
                                } else {
                                    return None;
                                }
                            }
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            }
            Some(())
        }
    }

    if chain.is_empty() {
        return None;
    }
    let mut builder = PlanBuilder {
        hook_method_id,
        chain,
        has_player_param0,
        functions,
        global_builtin_by_str,
        method_builtin_by_str,
        str_flags,
        interner,
        ops: Vec::new(),
        executed_layers: 0,
        total_steps: 0,
        max_depth: 0,
        needs_builtin_hook_player: false,
        uses_static_item: false,
    };
    builder.lower_layer(chain.len() - 1, 0)?;
    Some(FastHookPlan {
        ops: builder.ops,
        executed_layers: builder.executed_layers,
        total_steps: builder.total_steps,
        max_depth: builder.max_depth,
        needs_builtin_hook_player: builder.needs_builtin_hook_player,
        uses_static_item: builder.uses_static_item,
    })
}

fn is_subclass_in_vec(classes: &[ClassInfo], sub: ClassId, target: ClassId) -> bool {
    let mut cur = Some(sub);
    let mut guard = 0usize;
    while let Some(cid) = cur {
        if cid == target {
            return true;
        }
        cur = classes[cid.0 as usize].base;
        guard += 1;
        if guard > 64 {
            break;
        }
    }
    false
}

fn topo_sort_classes(classes: &[ClassInfo]) -> Vec<ClassId> {
    let mut visited = vec![false; classes.len()];
    let mut order = Vec::with_capacity(classes.len());
    fn visit(cid: ClassId, classes: &[ClassInfo], visited: &mut [bool], order: &mut Vec<ClassId>) {
        if visited[cid.0 as usize] {
            return;
        }
        visited[cid.0 as usize] = true;
        if let Some(bid) = classes[cid.0 as usize].base {
            visit(bid, classes, visited, order);
        }
        order.push(cid);
    }
    for c in classes {
        visit(c.id, classes, &mut visited, &mut order);
    }
    order
}

fn resolve_typedef_name(name: &str, typedefs: &FxHashMap<String, TypeRef>) -> String {
    let mut cur = name.to_string();
    for _ in 0..MAX_TYPEDEF_DEPTH {
        if let Some(mapped) = typedefs.get(&cur) {
            cur = mapped.name.clone();
        } else {
            break;
        }
    }
    cur
}

fn validate_typedefs_acyclic(
    typedefs: &FxHashMap<String, TypeRef>,
) -> Result<(), ScriptCompileError> {
    fn check_type(
        ty: &TypeRef,
        typedefs: &FxHashMap<String, TypeRef>,
        visiting: &mut FxHashSet<String>,
        visited: &mut FxHashSet<String>,
        depth: usize,
    ) -> Result<(), ScriptCompileError> {
        if depth > MAX_TYPEDEF_DEPTH {
            return Err(ScriptCompileError::Parse {
                offset: 0,
                message: format!("typedef nesting limit exceeded at `{}`", ty.name),
            });
        }
        if visiting.contains(&ty.name) {
            return Err(ScriptCompileError::Parse {
                offset: 0,
                message: format!("cyclic typedef involving `{}`", ty.name),
            });
        }
        if let Some(target) = typedefs.get(&ty.name)
            && !visited.contains(&ty.name)
        {
            visiting.insert(ty.name.clone());
            check_type(target, typedefs, visiting, visited, depth + 1)?;
            visiting.remove(&ty.name);
            visited.insert(ty.name.clone());
        }
        for arg in &ty.type_args {
            check_type(arg, typedefs, visiting, visited, depth + 1)?;
        }
        Ok(())
    }

    let mut visiting = FxHashSet::default();
    let mut visited = FxHashSet::default();
    for (alias, target) in typedefs {
        if visited.contains(alias) {
            continue;
        }
        visiting.insert(alias.clone());
        check_type(target, typedefs, &mut visiting, &mut visited, 1)?;
        visiting.remove(alias);
        visited.insert(alias.clone());
    }
    Ok(())
}

fn resolve_typedef_type(ty: &TypeRef, typedefs: &FxHashMap<String, TypeRef>) -> TypeRef {
    resolve_typedef_type_depth(ty, typedefs, 0)
}

fn resolve_typedef_type_depth(
    ty: &TypeRef,
    typedefs: &FxHashMap<String, TypeRef>,
    depth: usize,
) -> TypeRef {
    if depth >= MAX_TYPEDEF_DEPTH {
        return ty.clone();
    }
    let mut cur = ty.clone();
    let mut d = depth;
    while d < MAX_TYPEDEF_DEPTH {
        if let Some(mapped) = typedefs.get(&cur.name) {
            let mut next = mapped.clone();
            if cur.is_array {
                next.is_array = true;
            }
            if next.type_args.is_empty() && !cur.type_args.is_empty() {
                next.type_args = cur.type_args.clone();
            }
            cur = next;
            d += 1;
        } else {
            break;
        }
    }
    if d < MAX_TYPEDEF_DEPTH {
        cur.type_args = cur
            .type_args
            .iter()
            .map(|a| resolve_typedef_type_depth(a, typedefs, d + 1))
            .collect();
    }
    cur
}

fn eval_const_enum_expr(
    expr: &Expr,
    scoped: &FxHashMap<(String, String), i64>,
    unscoped: &FxHashMap<String, i64>,
) -> i64 {
    match expr {
        Expr::Int(v) => *v,
        Expr::Float(v) => *v as i64,
        Expr::Bool(b) => i64::from(*b),
        Expr::Ident(name) => unscoped.get(name).copied().unwrap_or(0),
        Expr::Member { object, member } | Expr::Scoped { base: object, member } => {
            if let Expr::Ident(en) = object.as_ref() {
                scoped
                    .get(&(en.clone(), member.clone()))
                    .copied()
                    .unwrap_or(0)
            } else {
                0
            }
        }
        Expr::Unary { op, expr } => {
            let v = eval_const_enum_expr(expr, scoped, unscoped);
            match op {
                UnOp::Neg => v.wrapping_neg(),
                UnOp::Pos => v,
                UnOp::Not => i64::from(v == 0),
                UnOp::BitNot => !v,
            }
        }
        Expr::Binary { op, lhs, rhs } => {
            let a = eval_const_enum_expr(lhs, scoped, unscoped);
            let b = eval_const_enum_expr(rhs, scoped, unscoped);
            match op {
                BinOp::Add => a.wrapping_add(b),
                BinOp::Sub => a.wrapping_sub(b),
                BinOp::Mul => a.wrapping_mul(b),
                BinOp::Div => a.checked_div(b).unwrap_or(0),
                BinOp::Mod => a.checked_rem(b).unwrap_or(0),
                BinOp::BitOr => a | b,
                BinOp::BitAnd => a & b,
                BinOp::BitXor => a ^ b,
                BinOp::Shl => a.wrapping_shl((b & 63) as u32),
                BinOp::Shr => a.wrapping_shr((b & 63) as u32),
                BinOp::Eq => i64::from(a == b),
                BinOp::Ne => i64::from(a != b),
                BinOp::Lt => i64::from(a < b),
                BinOp::Le => i64::from(a <= b),
                BinOp::Gt => i64::from(a > b),
                BinOp::Ge => i64::from(a >= b),
                BinOp::LogicalAnd => i64::from(a != 0 && b != 0),
                BinOp::LogicalOr => i64::from(a != 0 || b != 0),
            }
        }
        Expr::Ternary {
            cond,
            then_expr,
            else_expr,
        } => {
            if eval_const_enum_expr(cond, scoped, unscoped) != 0 {
                eval_const_enum_expr(then_expr, scoped, unscoped)
            } else {
                eval_const_enum_expr(else_expr, scoped, unscoped)
            }
        }
        _ => 0,
    }
}

struct FnBinder<'a> {
    interner: &'a mut StringInterner,
    typedefs: &'a FxHashMap<String, TypeRef>,
    empty_str_id: StrId,
    scopes: Vec<FxHashMap<String, u16>>,
    local_types: Vec<Option<String>>,
    local_coerce_kinds: Vec<TypeCoerceKind>,
    node_count: usize,
}

impl<'a> FnBinder<'a> {
    fn new(
        interner: &'a mut StringInterner,
        typedefs: &'a FxHashMap<String, TypeRef>,
        empty_str_id: StrId,
    ) -> Self {
        Self {
            interner,
            typedefs,
            empty_str_id,
            scopes: vec![FxHashMap::default()],
            local_types: Vec::new(),
            local_coerce_kinds: Vec::new(),
            node_count: 0,
        }
    }

    fn declare(&mut self, name: &str, type_name: Option<String>) -> u16 {
        let slot = self.local_types.len() as u16;
        let coerce = type_name
            .as_deref()
            .map(TypeCoerceKind::from_type_name)
            .unwrap_or(TypeCoerceKind::None);
        self.local_types.push(type_name);
        self.local_coerce_kinds.push(coerce);
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), slot);
        }
        slot
    }

    fn lookup(&self, name: &str) -> Option<u16> {
        for scope in self.scopes.iter().rev() {
            if let Some(&slot) = scope.get(name) {
                return Some(slot);
            }
        }
        None
    }

    fn push_scope(&mut self) {
        self.scopes.push(FxHashMap::default());
    }

    fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
    }

    fn bind_stmts(&mut self, stmts: &[Stmt]) -> Vec<RStmt> {
        stmts.iter().map(|s| self.bind_stmt(s)).collect()
    }

    fn bind_stmt(&mut self, stmt: &Stmt) -> RStmt {
        self.node_count += 1;
        match stmt {
            Stmt::Block(list) => {
                self.push_scope();
                let out = self.bind_stmts(list);
                self.pop_scope();
                RStmt::Block(out)
            }
            Stmt::Empty => RStmt::Empty,
            Stmt::VarDecl(vd) => {
                let resolved_ty = resolve_typedef_type(&vd.ty, self.typedefs);
                let mut inits = Vec::with_capacity(vd.declarators.len());
                for d in &vd.declarators {
                    let init = d.init.as_ref().map(|e| self.bind_expr(e));
                    let array_size = d.array_size.as_ref().map(|e| self.bind_expr(e));
                    let effective_type = if d.is_array {
                        "array".to_string()
                    } else {
                        resolved_ty.name.clone()
                    };
                    let coerce_kind = TypeCoerceKind::from_type_name(&effective_type);
                    let default_val = coerce_kind.default_val(self.empty_str_id);
                    let slot = self.declare(&d.name, Some(effective_type.clone()));
                    inits.push(RStmt::VarInit {
                        slot,
                        type_name: effective_type,
                        coerce_kind,
                        default_val,
                        is_array: d.is_array,
                        array_size,
                        init,
                    });
                }
                if inits.len() == 1 {
                    inits.pop().unwrap()
                } else {
                    RStmt::Block(inits)
                }
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
            } => RStmt::If {
                cond: self.bind_expr(cond),
                then_branch: Box::new(self.bind_stmt(then_branch)),
                else_branch: else_branch.as_ref().map(|e| Box::new(self.bind_stmt(e))),
            },
            Stmt::While { cond, body } => RStmt::While {
                cond: self.bind_expr(cond),
                body: Box::new(self.bind_stmt(body)),
            },
            Stmt::DoWhile { body, cond } => RStmt::DoWhile {
                body: Box::new(self.bind_stmt(body)),
                cond: self.bind_expr(cond),
            },
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                self.push_scope();
                let r_init = init.as_ref().map(|s| Box::new(self.bind_stmt(s)));
                let r_cond = cond.as_ref().map(|e| self.bind_expr(e));
                let r_step = step.iter().map(|e| self.bind_expr(e)).collect();
                let r_body = Box::new(self.bind_stmt(body));
                self.pop_scope();
                RStmt::For {
                    init: r_init,
                    cond: r_cond,
                    step: r_step,
                    body: r_body,
                }
            }
            Stmt::ForEach {
                key_var,
                val_var,
                iterable,
                body,
            } => {
                let r_iter = self.bind_expr(iterable);
                self.push_scope();
                let key_slot = key_var.as_ref().map(|kv| {
                    let tn = kv
                        .ty
                        .as_ref()
                        .map(|t| resolve_typedef_type(t, self.typedefs).name);
                    self.declare(&kv.name, tn)
                });
                let vtn = val_var
                    .ty
                    .as_ref()
                    .map(|t| resolve_typedef_type(t, self.typedefs).name);
                let val_slot = self.declare(&val_var.name, vtn);
                let r_body = Box::new(self.bind_stmt(body));
                self.pop_scope();
                RStmt::ForEach {
                    key_slot,
                    val_slot,
                    iterable: r_iter,
                    body: r_body,
                }
            }
            Stmt::Switch { expr, cases } => {
                let r_expr = self.bind_expr(expr);
                self.push_scope();
                let r_cases = cases
                    .iter()
                    .map(|c| RSwitchCase {
                        labels: c
                            .labels
                            .iter()
                            .map(|l| match l {
                                SwitchLabel::Case(e) => RSwitchLabel::Case(self.bind_expr(e)),
                                SwitchLabel::Default => RSwitchLabel::Default,
                            })
                            .collect(),
                        stmts: self.bind_stmts(&c.stmts),
                    })
                    .collect();
                self.pop_scope();
                RStmt::Switch {
                    expr: r_expr,
                    cases: r_cases,
                }
            }
            Stmt::Break => RStmt::Break,
            Stmt::Continue => RStmt::Continue,
            Stmt::Return(e) => RStmt::Return(e.as_ref().map(|x| self.bind_expr(x))),
            Stmt::Delete(e) => RStmt::Delete(self.bind_expr(e)),
            Stmt::ExprStmt(e) => RStmt::ExprStmt(self.bind_expr(e)),
        }
    }

    fn bind_expr(&mut self, expr: &Expr) -> RExpr {
        self.node_count += 1;
        match expr {
            Expr::Null => RExpr::Null,
            Expr::Bool(b) => RExpr::Bool(*b),
            Expr::Int(i) => RExpr::Int(*i),
            Expr::Float(f) => RExpr::Float(*f),
            Expr::VecLit(v) => RExpr::VecLit(*v),
            Expr::Str(s) => RExpr::Str(self.interner.intern(s)),
            Expr::This => RExpr::This,
            Expr::Super => RExpr::Super,
            Expr::Ident(name) => {
                if let Some(slot) = self.lookup(name) {
                    RExpr::Local(slot)
                } else {
                    RExpr::Name(self.interner.intern(name))
                }
            }
            Expr::ArrayLit(items) => {
                RExpr::ArrayLit(items.iter().map(|e| self.bind_expr(e)).collect())
            }
            Expr::Unary { op, expr } => RExpr::Unary {
                op: *op,
                expr: Box::new(self.bind_expr(expr)),
            },
            Expr::Binary { op, lhs, rhs } => RExpr::Binary {
                op: *op,
                lhs: Box::new(self.bind_expr(lhs)),
                rhs: Box::new(self.bind_expr(rhs)),
            },
            Expr::Assign { op, target, value } => RExpr::Assign {
                op: *op,
                target: Box::new(self.bind_expr(target)),
                value: Box::new(self.bind_expr(value)),
            },
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => RExpr::Ternary {
                cond: Box::new(self.bind_expr(cond)),
                then_expr: Box::new(self.bind_expr(then_expr)),
                else_expr: Box::new(self.bind_expr(else_expr)),
            },
            Expr::Member { object, member } => RExpr::Member {
                object: Box::new(self.bind_expr(object)),
                member: self.interner.intern(member),
            },
            Expr::Scoped { base, member } => RExpr::Scoped {
                base: Box::new(self.bind_expr(base)),
                member: self.interner.intern(member),
            },
            Expr::Index { object, index } => RExpr::Index {
                object: Box::new(self.bind_expr(object)),
                index: Box::new(self.bind_expr(index)),
            },
            Expr::Call { callee, args } => {
                let r_args: Vec<RExpr> = args.iter().map(|a| self.bind_expr(a)).collect();
                match callee.as_ref() {
                    Expr::Member { object, member } => {
                        if matches!(object.as_ref(), Expr::Super) {
                            RExpr::SuperCall {
                                method: self.interner.intern(member),
                                args: r_args,
                            }
                        } else {
                            RExpr::MethodCall {
                                object: Box::new(self.bind_expr(object)),
                                method: self.interner.intern(member),
                                args: r_args,
                            }
                        }
                    }
                    Expr::Scoped { base, member } => RExpr::MethodCall {
                        object: Box::new(self.bind_expr(base)),
                        method: self.interner.intern(member),
                        args: r_args,
                    },
                    other => RExpr::Call {
                        callee: Box::new(self.bind_expr(other)),
                        args: r_args,
                    },
                }
            }
            Expr::New { ty, args } => RExpr::New {
                resolved_type: resolve_typedef_type(ty, self.typedefs),
                args: args.iter().map(|a| self.bind_expr(a)).collect(),
            },
            Expr::Delete(e) => RExpr::Delete(Box::new(self.bind_expr(e))),
            Expr::PrefixUpdate { op, target } => RExpr::PrefixUpdate {
                op: *op,
                target: Box::new(self.bind_expr(target)),
            },
            Expr::PostfixUpdate { op, target } => RExpr::PostfixUpdate {
                op: *op,
                target: Box::new(self.bind_expr(target)),
            },
            Expr::Cast { ty, expr } => {
                let resolved_type = resolve_typedef_type(ty, self.typedefs);
                let coerce_kind = TypeCoerceKind::from_type_name(&resolved_type.name);
                RExpr::Cast {
                    resolved_type,
                    coerce_kind,
                    expr: Box::new(self.bind_expr(expr)),
                }
            }
        }
    }
}

fn bind_standalone_expr(
    expr: &Expr,
    interner: &mut StringInterner,
    typedefs: &FxHashMap<String, TypeRef>,
    empty_str_id: StrId,
) -> RExpr {
    let mut b = FnBinder::new(interner, typedefs, empty_str_id);
    b.bind_expr(expr)
}

fn bind_function(
    id: FuncId,
    origin_mod: &str,
    owner_class: Option<ClassId>,
    decl: &FunctionDecl,
    interner: &mut StringInterner,
    typedefs: &FxHashMap<String, TypeRef>,
    empty_str_id: StrId,
) -> ResolvedFunc {
    let name_id = interner.intern(&decl.name);
    let return_type = resolve_typedef_type(&decl.return_type, typedefs);
    let ret_coerce = TypeCoerceKind::from_type_name(&return_type.name);
    let default_ret_val = ret_coerce.default_val(empty_str_id);
    let mut binder = FnBinder::new(interner, typedefs, empty_str_id);

    let mut params = Vec::with_capacity(decl.params.len());
    let mut has_out_params = false;
    for p in &decl.params {
        let resolved_type = resolve_typedef_type(&p.ty, typedefs);
        let coerce_kind = TypeCoerceKind::from_type_name(&resolved_type.name);
        let default_val = coerce_kind.default_val(empty_str_id);
        let default_value = p.default_value.as_ref().map(|e| binder.bind_expr(e));
        let slot = binder.declare(&p.name, Some(resolved_type.name.clone()));
        if p.modifiers.is_out || p.modifiers.is_inout {
            has_out_params = true;
        }
        params.push(ParamMeta {
            slot,
            resolved_type,
            coerce_kind,
            default_val,
            is_out: p.modifiers.is_out,
            is_inout: p.modifiers.is_inout,
            default_value,
        });
    }

    let body = decl.body.as_ref().map(|stmts| binder.bind_stmts(stmts));
    let local_count = binder.local_types.len();
    let local_types = binder.local_types;
    let local_coerce_kinds = binder.local_coerce_kinds;
    let node_count = binder.node_count;

    ResolvedFunc {
        id,
        origin_mod: origin_mod.to_string(),
        owner_class,
        name: decl.name.clone(),
        name_id,
        kind: decl.kind,
        is_proto: decl.modifiers.is_proto || decl.modifiers.is_native || decl.modifiers.is_external,
        return_type,
        ret_coerce,
        default_ret_val,
        has_out_params,
        params,
        local_count,
        local_types,
        local_coerce_kinds,
        body,
        node_count,
    }
}

// ---------------------------------------------------------------------------
// VM Execution Engine (`VmCore`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum LValue {
    Local(u16),
    InstanceField { obj: ObjId, field_idx: usize },
    ParamSlot { obj: ObjId, slot: usize },
    StaticField(usize),
    GlobalVar(usize),
    Index { target: Val, index: Val },
    VecComponent { base: Box<LValue>, component: usize },
}

enum Flow {
    Normal,
    Break,
    Continue,
    Return(Val),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CallFrameContext<'a> {
    pub(crate) this_val: Val,
    pub(crate) this_class: Option<ClassId>,
    pub(crate) defining_class: Option<ClassId>,
    pub(crate) active_chain_class: Option<ClassId>,
    pub(crate) active_chain: &'a [FuncId],
    pub(crate) active_method: Option<StrId>,
    pub(crate) active_layer_pos: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameEnv<'a> {
    pub(crate) local_base: usize,
    pub(crate) local_types: &'a [Option<String>],
    pub(crate) local_coerce_kinds: &'a [TypeCoerceKind],
    pub(crate) frame: CallFrameContext<'a>,
    pub(crate) depth: usize,
}

pub(crate) struct ExecEnv<'a, 'b> {
    pub(crate) program: &'a RuntimeProgram,
    pub(crate) interner: &'a StringInterner,
    pub(crate) ctx: &'b mut VmExecContext,
    pub(crate) steps_used: u32,
    pub(crate) layers_run: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GcRoot {
    Obj(ObjId),
    DynStr(u32),
}

#[derive(Debug, Clone)]
pub struct VmCore {
    pub max_steps: u32,
    pub max_call_depth: usize,
    pub max_heap_objects: usize,
    pub telemetry: VmRuntimeTelemetry,
    pub bound_program_id: Option<u64>,
    pub heap: Vec<Option<HeapObject>>,
    free_slots: Vec<u32>,
    pub live_objects: usize,
    pub dyn_strs: Vec<Option<String>>,
    free_dyn_str_slots: Vec<u32>,
    pub live_dyn_strs: usize,
    pub live_dyn_str_bytes: usize,
    pub max_dyn_strs: usize,
    pub max_dyn_str_bytes: usize,
    dyn_str_limit_error: Option<(usize, usize)>,
    /// Flat contiguous register window for all live call frames (scanned directly by GC).
    locals_stack: Vec<Val>,
    active_frames: usize,
    /// Reusable LValue scratch pool used only on calls whose callee may inspect `arg_lvalues`.
    lvals_pool: Vec<Vec<Option<LValue>>>,
    pub global_slots: Vec<Val>,
    pub static_slots: Vec<Val>,
    pub mission_instance: Option<ObjId>,
    mission_class: Option<ClassId>,
    pub hook_player_obj: Option<ObjId>,
    pub hook_identity_obj: Option<ObjId>,
    pub players: Vec<ObjId>,
    pub world_objects: Vec<ObjId>,
    pub call_queue: Vec<ScheduledCall>,
    pub rpc_handlers: Vec<RegisteredRpc>,
    /// Active temporary roots (this, in-flight call args / array lit elements / dynamic strings).
    active_roots: Vec<GcRoot>,
}

impl Default for VmCore {
    fn default() -> Self {
        Self::new(DEFAULT_VM_MAX_STEPS)
    }
}

impl VmCore {
    pub fn new(max_steps: u32) -> Self {
        Self {
            max_steps: max_steps.max(1),
            max_call_depth: MAX_VM_CALL_DEPTH,
            max_heap_objects: DEFAULT_MAX_HEAP_OBJECTS,
            telemetry: VmRuntimeTelemetry::default(),
            bound_program_id: None,
            heap: Vec::with_capacity(64),
            free_slots: Vec::new(),
            live_objects: 0,
            dyn_strs: Vec::with_capacity(32),
            free_dyn_str_slots: Vec::new(),
            live_dyn_strs: 0,
            live_dyn_str_bytes: 0,
            max_dyn_strs: DEFAULT_MAX_DYN_STRS,
            max_dyn_str_bytes: DEFAULT_MAX_DYN_STR_BYTES,
            dyn_str_limit_error: None,
            locals_stack: Vec::with_capacity(64),
            active_frames: 0,
            lvals_pool: Vec::new(),
            global_slots: Vec::new(),
            static_slots: Vec::new(),
            mission_instance: None,
            mission_class: None,
            hook_player_obj: None,
            hook_identity_obj: None,
            players: Vec::new(),
            world_objects: Vec::new(),
            call_queue: Vec::new(),
            rpc_handlers: Vec::new(),
            active_roots: Vec::with_capacity(32),
        }
    }

    pub fn reset_for_program(&mut self, program_id: u64) {
        self.bound_program_id = Some(program_id);
        self.heap.clear();
        self.free_slots.clear();
        self.live_objects = 0;
        self.dyn_strs.clear();
        self.free_dyn_str_slots.clear();
        self.live_dyn_strs = 0;
        self.live_dyn_str_bytes = 0;
        self.dyn_str_limit_error = None;
        self.locals_stack.clear();
        self.active_frames = 0;
        self.global_slots.clear();
        self.static_slots.clear();
        self.mission_instance = None;
        self.mission_class = None;
        self.hook_player_obj = None;
        self.hook_identity_obj = None;
        self.players.clear();
        self.world_objects.clear();
        self.call_queue.clear();
        self.rpc_handlers.clear();
        self.active_roots.clear();
    }

    #[inline(always)]
    fn get_local(&self, local_base: usize, slot: u16) -> Val {
        self.locals_stack
            .get(local_base + usize::from(slot))
            .copied()
            .unwrap_or(Val::Null)
    }

    #[inline(always)]
    fn set_local(&mut self, local_base: usize, slot: u16, val: Val) {
        if let Some(cell) = self.locals_stack.get_mut(local_base + usize::from(slot)) {
            *cell = val;
        }
    }

    #[inline]
    pub(crate) fn root_mark(&self) -> usize {
        self.active_roots.len()
    }

    #[inline]
    pub(crate) fn truncate_roots(&mut self, mark: usize) {
        self.active_roots.truncate(mark);
    }

    #[inline]
    fn pin_obj(&mut self, id: ObjId) {
        self.active_roots.push(GcRoot::Obj(id));
    }

    #[inline]
    pub(crate) fn pin_val(&mut self, val: Val) {
        match val {
            Val::Obj(id) | Val::Builtin(BuiltinRef::Inventory(Some(id))) => {
                self.active_roots.push(GcRoot::Obj(id));
            }
            Val::DynStr(idx) | Val::Builtin(BuiltinRef::DynItem(idx)) => {
                self.active_roots.push(GcRoot::DynStr(idx));
            }
            _ => {}
        }
    }

    fn pin_lvalue(&mut self, lv: &LValue) {
        match lv {
            LValue::InstanceField { obj, .. } | LValue::ParamSlot { obj, .. } => {
                self.pin_obj(*obj);
            }
            LValue::Index { target, index } => {
                self.pin_val(*target);
                self.pin_val(*index);
            }
            LValue::VecComponent { base, .. } => self.pin_lvalue(base),
            _ => {}
        }
    }

    #[inline]
    pub fn get_dyn_str(&self, idx: u32) -> Option<&str> {
        self.dyn_strs.get(idx as usize).and_then(Option::as_deref)
    }

    pub fn alloc_dyn_str_idx(&mut self, mut s: String) -> u32 {
        if s.len() > MAX_STRING_LEN {
            // Truncate on UTF-8 char boundary safely
            let mut end = MAX_STRING_LEN;
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            s.truncate(end);
        }
        let need_gc = self.live_dyn_strs >= DYN_STR_GC_THRESHOLD
            || self.live_dyn_strs >= self.max_dyn_strs
            || self.live_dyn_str_bytes.saturating_add(s.len()) >= DYN_STR_GC_BYTES_THRESHOLD
            || self.live_dyn_str_bytes.saturating_add(s.len()) > self.max_dyn_str_bytes;
        if need_gc {
            self.run_gc();
        }
        if self.live_dyn_strs >= self.max_dyn_strs {
            self.dyn_str_limit_error
                .get_or_insert((self.live_dyn_strs, self.max_dyn_strs));
            return u32::MAX;
        }
        let new_bytes = self.live_dyn_str_bytes.saturating_add(s.len());
        if new_bytes > self.max_dyn_str_bytes {
            self.dyn_str_limit_error
                .get_or_insert((new_bytes, self.max_dyn_str_bytes));
            return u32::MAX;
        }
        self.live_dyn_strs += 1;
        self.live_dyn_str_bytes = new_bytes;
        if let Some(slot) = self.free_dyn_str_slots.pop() {
            self.dyn_strs[slot as usize] = Some(s);
            slot
        } else {
            let idx = self.dyn_strs.len() as u32;
            self.dyn_strs.push(Some(s));
            idx
        }
    }

    pub fn push_dyn_str(&mut self, s: String) -> Val {
        Val::DynStr(self.alloc_dyn_str_idx(s))
    }

    #[inline]
    pub fn get_str<'a>(&'a self, val: Val, interner: &'a StringInterner) -> Option<&'a str> {
        match val {
            Val::StaticStr(id) => Some(interner.get(id)),
            Val::DynStr(idx) => self.get_dyn_str(idx),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn val_to_cow_str<'a>(
        &'a self,
        val: Val,
        interner: &'a StringInterner,
        program: &'a RuntimeProgram,
    ) -> Cow<'a, str> {
        match val {
            Val::StaticStr(id) => Cow::Borrowed(interner.get(id)),
            Val::DynStr(idx) => Cow::Borrowed(self.get_dyn_str(idx).unwrap_or("")),
            Val::Builtin(BuiltinRef::StaticItem(id)) => Cow::Borrowed(interner.get(id)),
            Val::Builtin(BuiltinRef::DynItem(idx)) => {
                Cow::Borrowed(self.get_dyn_str(idx).unwrap_or(""))
            }
            Val::Null => Cow::Borrowed(""),
            Val::Bool(b) => Cow::Borrowed(if b { "true" } else { "false" }),
            _ => Cow::Owned(self.val_to_string(val, interner, program)),
        }
    }

    pub fn val_to_string(&self, val: Val, interner: &StringInterner, program: &RuntimeProgram) -> String {
        match val {
            Val::Null => String::new(),
            Val::Bool(b) => if b { "true".to_string() } else { "false".to_string() },
            Val::Int(i) => i.to_string(),
            Val::Float(f) => {
                if f.fract() == 0.0 && f.abs() < 1e15 {
                    format!("{f}")
                } else {
                    f.to_string()
                }
            }
            Val::Vec3([x, y, z]) => format!("{x} {y} {z}"),
            Val::StaticStr(id) => interner.get(id).to_string(),
            Val::DynStr(idx) => self.get_dyn_str(idx).unwrap_or_default().to_string(),
            Val::ClassType(cid) => program
                .classes
                .get(cid.0 as usize)
                .map(|c| c.name.clone())
                .unwrap_or_default(),
            Val::Builtin(b) => match b {
                BuiltinRef::StaticItem(id) => interner.get(id).to_string(),
                BuiltinRef::DynItem(idx) => self.get_dyn_str(idx).unwrap_or_default().to_string(),
                other => format!("{other:?}"),
            },
            Val::Obj(oid) => match self.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => e.classname.clone(),
                Some(HeapObject::Identity(id)) => id.name.clone(),
                Some(HeapObject::Instance { class_id, .. }) => program
                    .classes
                    .get(class_id.0 as usize)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| "<object>".to_string()),
                Some(HeapObject::Array { .. }) => "<array>".to_string(),
                Some(HeapObject::Map { .. }) => "<map>".to_string(),
                Some(HeapObject::Set { .. }) => "<set>".to_string(),
                Some(HeapObject::Param { .. }) => "<Param>".to_string(),
                Some(HeapObject::ParamsReadContext { .. }) => "<ParamsReadContext>".to_string(),
                Some(HeapObject::FuncRef { method_name, .. }) => interner.get(*method_name).to_string(),
                None => String::new(),
            },
        }
    }

    pub fn val_is_truthy(&self, val: Val, interner: &StringInterner) -> bool {
        match val {
            Val::Null => false,
            Val::Bool(b) => b,
            Val::Int(i) => i != 0,
            Val::Float(f) => f != 0.0,
            Val::Vec3([x, y, z]) => x != 0.0 || y != 0.0 || z != 0.0,
            Val::StaticStr(id) => !interner.get(id).is_empty(),
            Val::DynStr(idx) => self.get_dyn_str(idx).is_some_and(|s| !s.is_empty()),
            Val::Obj(oid) => self.heap.get(oid.0 as usize).and_then(Option::as_ref).is_some(),
            Val::Builtin(_) | Val::ClassType(_) => true,
        }
    }

    pub fn val_to_vec3(&self, val: Val, interner: &StringInterner) -> Option<[f32; 3]> {
        match val {
            Val::Vec3(v) => Some(v),
            Val::StaticStr(id) => parse_vector_literal(interner.get(id)),
            Val::DynStr(idx) => self.get_dyn_str(idx).and_then(parse_vector_literal),
            _ => None,
        }
    }

    pub fn val_to_map_key(&self, val: Val, interner: &StringInterner) -> MapKey {
        match val {
            Val::Null => MapKey::Null,
            Val::Bool(b) => MapKey::Bool(b),
            Val::Int(i) => MapKey::Int(i),
            Val::Float(f) => MapKey::FloatBits(if f == 0.0 { 0.0f64.to_bits() } else { f.to_bits() }),
            Val::StaticStr(id) => MapKey::Str(interner.get(id).to_string()),
            Val::DynStr(idx) => MapKey::Str(self.get_dyn_str(idx).unwrap_or_default().to_string()),
            Val::Obj(oid) => MapKey::Obj(oid),
            Val::ClassType(cid) => MapKey::ClassType(cid),
            Val::Vec3([x, y, z]) => MapKey::Str(format!("{x} {y} {z}")),
            Val::Builtin(b) => MapKey::Str(format!("{b:?}")),
        }
    }

    pub fn map_key_to_val(&mut self, key: &MapKey) -> Val {
        match key {
            MapKey::Null => Val::Null,
            MapKey::Bool(b) => Val::Bool(*b),
            MapKey::Int(i) => Val::Int(*i),
            MapKey::FloatBits(bits) => Val::Float(f64::from_bits(*bits)),
            MapKey::Str(s) => self.push_dyn_str(s.clone()),
            MapKey::Obj(oid) => Val::Obj(*oid),
            MapKey::ClassType(cid) => Val::ClassType(*cid),
        }
    }

    pub fn val_to_mod_param(
        &self,
        val: Val,
        interner: &StringInterner,
        program: &RuntimeProgram,
    ) -> ModParamValue {
        match val {
            Val::Bool(b) => ModParamValue::Bool(b),
            Val::Int(i) => ModParamValue::Int(i),
            Val::Float(f) => ModParamValue::Float(f),
            Val::Vec3(v) => ModParamValue::Vec3(v),
            Val::StaticStr(id) => ModParamValue::Str(interner.get(id).to_string()),
            Val::DynStr(idx) => ModParamValue::Str(self.get_dyn_str(idx).unwrap_or_default().to_string()),
            other => ModParamValue::Str(self.val_to_string(other, interner, program)),
        }
    }

    pub fn mod_param_to_val(&mut self, param: &ModParamValue) -> Val {
        match param {
            ModParamValue::Bool(b) => Val::Bool(*b),
            ModParamValue::Int(i) => Val::Int(*i),
            ModParamValue::Float(f) => Val::Float(*f),
            ModParamValue::Str(s) => self.push_dyn_str(s.clone()),
            ModParamValue::Vec3(v) => Val::Vec3(*v),
        }
    }

    pub fn val_runtime_class(&self, val: Val, program: &RuntimeProgram) -> Option<ClassId> {
        match val {
            Val::Obj(oid) => match self.heap.get(oid.0 as usize).and_then(Option::as_ref)? {
                HeapObject::Instance { class_id, .. } => Some(*class_id),
                HeapObject::GameEntity(e) => Some(e.class_id),
                HeapObject::Identity(_) => Some(program.builtins.player_identity),
                HeapObject::Array { .. } => Some(program.builtins.array),
                HeapObject::Map { .. } => Some(program.builtins.map),
                HeapObject::Set { .. } => Some(program.builtins.set),
                HeapObject::Param { arity, .. } => Some(match arity {
                    1 => program.builtins.param1,
                    2 => program.builtins.param2,
                    3 => program.builtins.param3,
                    4 => program.builtins.param4,
                    _ => program.builtins.param,
                }),
                HeapObject::ParamsReadContext { .. } => Some(program.builtins.params_read_context),
                HeapObject::FuncRef { .. } => Some(program.builtins.managed),
            },
            Val::Builtin(b) => match b {
                BuiltinRef::Game => Some(program.builtins.cgame),
                BuiltinRef::World => Some(program.builtins.world),
                BuiltinRef::Hive => Some(program.builtins.hive),
                BuiltinRef::CeApi => Some(program.builtins.ce_api),
                BuiltinRef::RpcManager => Some(program.builtins.rpc_manager),
                BuiltinRef::CallQueue => Some(program.builtins.call_queue),
                BuiltinRef::StaticItem(_) | BuiltinRef::DynItem(_) => Some(program.builtins.item_base),
                BuiltinRef::Inventory(_) => Some(program.builtins.game_inventory),
                BuiltinRef::HookPlayer => Some(program.builtins.player_base),
                BuiltinRef::HookIdentity => Some(program.builtins.player_identity),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn alloc_obj(&mut self, obj: HeapObject) -> Result<ObjId, VmExecError> {
        if self.live_objects >= self.max_heap_objects {
            self.run_gc();
            if self.live_objects >= self.max_heap_objects {
                return Err(VmExecError::HeapLimitExceeded {
                    objects: self.live_objects,
                    max_objects: self.max_heap_objects,
                });
            }
        }
        self.live_objects += 1;
        if let Some(slot) = self.free_slots.pop() {
            self.heap[slot as usize] = Some(obj);
            Ok(ObjId(slot))
        } else {
            let id = ObjId(self.heap.len() as u32);
            self.heap.push(Some(obj));
            Ok(id)
        }
    }

    pub fn free_obj(&mut self, oid: ObjId) {
        if let Some(slot) = self.heap.get_mut(oid.0 as usize)
            && slot.is_some()
        {
            *slot = None;
            self.live_objects = self.live_objects.saturating_sub(1);
            self.free_slots.push(oid.0);
        }
    }

    pub fn run_gc(&mut self) {
        let mut marked = vec![false; self.heap.len()];
        let mut marked_strs = vec![false; self.dyn_strs.len()];
        let mut worklist: Vec<ObjId> = Vec::new();

        let push_val = |v: Val, wl: &mut Vec<ObjId>, ms: &mut [bool]| match v {
            Val::Obj(id) | Val::Builtin(BuiltinRef::Inventory(Some(id))) => wl.push(id),
            Val::DynStr(idx) | Val::Builtin(BuiltinRef::DynItem(idx)) => {
                if let Some(slot) = ms.get_mut(idx as usize) {
                    *slot = true;
                }
            }
            _ => {}
        };

        for &v in &self.global_slots {
            push_val(v, &mut worklist, &mut marked_strs);
        }
        for &v in &self.static_slots {
            push_val(v, &mut worklist, &mut marked_strs);
        }
        if let Some(id) = self.mission_instance {
            worklist.push(id);
        }
        if let Some(id) = self.hook_player_obj {
            worklist.push(id);
        }
        if let Some(id) = self.hook_identity_obj {
            worklist.push(id);
        }
        for &id in &self.players {
            worklist.push(id);
        }
        for &id in &self.world_objects {
            worklist.push(id);
        }
        for &root in &self.active_roots {
            match root {
                GcRoot::Obj(id) => worklist.push(id),
                GcRoot::DynStr(idx) => {
                    if let Some(slot) = marked_strs.get_mut(idx as usize) {
                        *slot = true;
                    }
                }
            }
        }
        for &v in &self.locals_stack {
            push_val(v, &mut worklist, &mut marked_strs);
        }
        for sc in &self.call_queue {
            if let Some(id) = sc.target {
                worklist.push(id);
            }
            for &a in &sc.args {
                push_val(a, &mut worklist, &mut marked_strs);
            }
        }
        for rpc in &self.rpc_handlers {
            if let Some(id) = rpc.target {
                worklist.push(id);
            }
        }

        while let Some(oid) = worklist.pop() {
            let idx = oid.0 as usize;
            if idx >= marked.len() || marked[idx] {
                continue;
            }
            marked[idx] = true;
            if let Some(ref obj) = self.heap[idx] {
                match obj {
                    HeapObject::Instance { fields, .. } => {
                        for &v in fields {
                            push_val(v, &mut worklist, &mut marked_strs);
                        }
                    }
                    HeapObject::Array { items, .. } | HeapObject::Set { items, .. } => {
                        for &v in items {
                            push_val(v, &mut worklist, &mut marked_strs);
                        }
                    }
                    HeapObject::Map { entries, .. } => {
                        for (k, v) in entries {
                            if let MapKey::Obj(kid) = k {
                                worklist.push(*kid);
                            }
                            push_val(*v, &mut worklist, &mut marked_strs);
                        }
                    }
                    HeapObject::Param { arity, values } => {
                        for &v in &values[..(*arity as usize).min(4)] {
                            push_val(v, &mut worklist, &mut marked_strs);
                        }
                    }
                    HeapObject::GameEntity(e) => {
                        if let Some(id) = e.identity {
                            worklist.push(id);
                        }
                        for (_, aid) in &e.attachments {
                            worklist.push(*aid);
                        }
                        for &iid in &e.inventory {
                            worklist.push(iid);
                        }
                        for &(qid, _) in &e.quickbar {
                            worklist.push(qid);
                        }
                        for &fv in &e.fields {
                            push_val(fv, &mut worklist, &mut marked_strs);
                        }
                    }
                    HeapObject::FuncRef { target, .. } => {
                        if let Some(tid) = target {
                            worklist.push(*tid);
                        }
                    }
                    HeapObject::Identity(_) | HeapObject::ParamsReadContext { .. } => {}
                }
            }
        }

        for idx in 0..self.heap.len() {
            if !marked[idx] && self.heap[idx].is_some() {
                self.heap[idx] = None;
                self.live_objects = self.live_objects.saturating_sub(1);
                self.free_slots.push(idx as u32);
            }
        }

        for (idx, is_marked) in marked_strs.iter().copied().enumerate() {
            if !is_marked && let Some(s) = self.dyn_strs[idx].take() {
                self.live_dyn_strs = self.live_dyn_strs.saturating_sub(1);
                self.live_dyn_str_bytes = self.live_dyn_str_bytes.saturating_sub(s.len());
            }
        }
        while matches!(self.dyn_strs.last(), Some(None)) {
            self.dyn_strs.pop();
        }
        self.free_dyn_str_slots.clear();
        for (idx, slot) in self.dyn_strs.iter().enumerate() {
            if slot.is_none() {
                self.free_dyn_str_slots.push(idx as u32);
            }
        }
        if self.live_dyn_strs == 0 {
            self.live_dyn_str_bytes = 0;
        }
    }

    #[inline]
    pub fn ensure_initialized(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        ctx: &mut VmExecContext,
    ) -> Result<(), VmExecError> {
        if self.bound_program_id == Some(program.program_id) {
            return Ok(());
        }
        self.initialize_for_program(program, interner, ctx)
    }

    #[cold]
    #[inline(never)]
    fn initialize_for_program(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        ctx: &mut VmExecContext,
    ) -> Result<(), VmExecError> {
        self.reset_for_program(program.program_id);
        self.global_slots = vec![Val::Null; program.global_vars.len()];
        self.static_slots = vec![Val::Null; program.static_fields.len()];

        // Initialize globals & statics
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: 0,
            layers_run: 0,
        };
        let dummy_fenv = FrameEnv {
            local_base: self.locals_stack.len(),
            local_types: &[],
            local_coerce_kinds: &[],
            frame: CallFrameContext {
                this_val: Val::Null,
                this_class: None,
                defining_class: None,
                active_chain_class: None,
                active_chain: &[],
                active_method: None,
                active_layer_pos: 0,
            },
            depth: 0,
        };

        for gv in &program.global_vars {
            let val = if let Some(ref init_expr) = gv.init {
                let raw = self.eval_expr(init_expr, &dummy_fenv, &mut env)?;
                self.coerce_for_kind(raw, gv.coerce_kind, interner, program.empty_str_id)
            } else {
                gv.default_val
            };
            self.global_slots[gv.slot] = val;
        }
        for sf in &program.static_fields {
            let val = if let Some(ref init_expr) = sf.init {
                let raw = self.eval_expr(init_expr, &dummy_fenv, &mut env)?;
                self.coerce_for_kind(raw, sf.coerce_kind, interner, program.empty_str_id)
            } else {
                sf.default_val
            };
            self.static_slots[sf.slot] = val;
        }
        Ok(())
    }

    #[inline]
    pub fn ensure_mission_instance(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        mission_path: &str,
        ctx: &mut VmExecContext,
        steps_used: &mut u32,
        layers_run: &mut usize,
    ) -> Result<ObjId, VmExecError> {
        if self.bound_program_id == Some(program.program_id)
            && let Some(id) = self.mission_instance
        {
            return Ok(id);
        }
        self.ensure_mission_instance_slow(
            program,
            interner,
            mission_path,
            ctx,
            steps_used,
            layers_run,
        )
    }

    #[cold]
    #[inline(never)]
    fn ensure_mission_instance_slow(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        mission_path: &str,
        ctx: &mut VmExecContext,
        steps_used: &mut u32,
        layers_run: &mut usize,
    ) -> Result<ObjId, VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        if let Some(id) = self.mission_instance {
            return Ok(id);
        }
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: *steps_used,
            layers_run: *layers_run,
        };
        if let Some(ccm_fn) = program.create_custom_mission_fn {
            let root_mark = self.active_roots.len();
            let path_val = self.push_dyn_str(mission_path.to_string());
            self.pin_val(path_val);
            let ret = self.exec_func_inner(
                ccm_fn,
                &[path_val],
                &[],
                None,
                Val::Null,
                None,
                None,
                &[],
                None,
                0,
                0,
                &mut env,
            );
            self.active_roots.truncate(root_mark);
            *steps_used = env.steps_used;
            *layers_run = env.layers_run;
            if let Val::Obj(oid) = ret? {
                self.mission_instance = Some(oid);
                self.mission_class = self.val_runtime_class(Val::Obj(oid), program);
                return Ok(oid);
            }
        }
        let oid = self.instantiate_class_inner(program.mission_class, &[], 0, &mut env)?;
        *steps_used = env.steps_used;
        *layers_run = env.layers_run;
        self.mission_instance = Some(oid);
        self.mission_class = Some(program.mission_class);
        Ok(oid)
    }

    #[inline]
    pub fn ensure_hook_player(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        ctx: &mut VmExecContext,
    ) -> Result<Val, VmExecError> {
        if self.hook_player_obj.is_none() && !program.player_base_has_script {
            return Ok(Val::Builtin(BuiltinRef::HookPlayer));
        }
        self.ensure_hook_player_slow(program, interner, ctx)
    }

    #[cold]
    #[inline(never)]
    fn ensure_hook_player_slow(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        ctx: &mut VmExecContext,
    ) -> Result<Val, VmExecError> {
        if let Some(pid) = self.hook_player_obj
            && self.heap.get(pid.0 as usize).and_then(Option::as_ref).is_some()
        {
            if let Some(Some(HeapObject::GameEntity(e))) = self.heap.get_mut(pid.0 as usize) {
                e.is_hook_player = true;
            }
            return Ok(Val::Obj(pid));
        }
        let pb_cls = &program.classes[program.builtins.player_base.0 as usize];
        if !program.player_base_has_script {
            return Ok(Val::Builtin(BuiltinRef::HookPlayer));
        }
        let ident_id = if let Some(iid) = self.hook_identity_obj {
            if let Some(Some(HeapObject::Identity(ident))) = self.heap.get_mut(iid.0 as usize) {
                ident.uid = ctx.player_uid.clone();
                ident.plain_id = ctx.player_uid.clone();
                ident.name = if ctx.player_name.is_empty() {
                    ctx.player_uid.clone()
                } else {
                    ctx.player_name.clone()
                };
            }
            iid
        } else {
            let id = self.alloc_obj(HeapObject::Identity(IdentityObj {
                uid: ctx.player_uid.clone(),
                plain_id: ctx.player_uid.clone(),
                name: if ctx.player_name.is_empty() {
                    ctx.player_uid.clone()
                } else {
                    ctx.player_name.clone()
                },
                player_id: 1,
            }))?;
            self.hook_identity_obj = Some(id);
            id
        };
        let fields = pb_cls.default_field_vals.clone();
        let pid = self.alloc_obj(HeapObject::GameEntity(GameEntityObj {
            class_id: program.builtins.player_base,
            classname: "SurvivorM_Mirek".to_string(),
            kind: GameEntityKind::Player,
            position: ctx.player_position,
            orientation: ctx.player_orientation,
            health01: ctx.player_health01,
            max_health: 100.0,
            allow_damage: true,
            identity: Some(ident_id),
            attachments: Vec::new(),
            inventory: Vec::new(),
            quickbar: Vec::new(),
            alive: true,
            is_hook_player: true,
            fields,
        }))?;
        self.hook_player_obj = Some(pid);
        self.init_entity_script_fields(pid, program.builtins.player_base, program, interner, ctx)?;
        Ok(Val::Obj(pid))
    }

    pub(crate) fn init_entity_script_fields(
        &mut self,
        oid: ObjId,
        class_id: ClassId,
        program: &RuntimeProgram,
        interner: &StringInterner,
        ctx: &mut VmExecContext,
    ) -> Result<(), VmExecError> {
        let cls = &program.classes[class_id.0 as usize];
        if !cls.has_script_fields && cls.constructors.is_empty() {
            return Ok(());
        }
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: 0,
            layers_run: 0,
        };
        self.pin_obj(oid);
        let res = self.init_instance_fields_and_ctors(oid, class_id, &[], 0, &mut env);
        self.active_roots.pop();
        res
    }

    pub fn run_create_custom_mission(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        mission_path: &str,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        self.dyn_str_limit_error = None;
        self.mission_instance = None;
        self.mission_class = None;
        self.telemetry.hooks_executed += 1;
        let mut steps_used = 0u32;
        let mut layers_run = 0usize;
        let res = self.ensure_mission_instance(
            program,
            interner,
            mission_path,
            ctx,
            &mut steps_used,
            &mut layers_run,
        );
        self.finalize_outcome(res.map(|_| ()), layers_run, steps_used)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_create_character(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        uid: &str,
        name: &str,
        pos: [f32; 3],
        character_name: &str,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        self.dyn_str_limit_error = None;
        ctx.player_uid = uid.to_string();
        ctx.player_name = name.to_string();
        ctx.player_position = pos;
        let root_mark = self.active_roots.len();
        let res = (|| -> Result<VmHookOutcome, VmExecError> {
            let ident_id = self.alloc_obj(HeapObject::Identity(IdentityObj {
                uid: uid.to_string(),
                plain_id: uid.to_string(),
                name: name.to_string(),
                player_id: (self.players.len() as i32) + 1,
            }))?;
            self.pin_obj(ident_id);
            self.hook_identity_obj = Some(ident_id);
            let read_ctx_id = self.alloc_obj(HeapObject::ParamsReadContext {
                params: Vec::new(),
                cursor: 0,
            })?;
            self.pin_obj(read_ctx_id);
            let char_val = self.push_dyn_str(character_name.to_string());
            self.pin_val(char_val);
            let args = [
                Val::Obj(ident_id),
                Val::Vec3(pos),
                Val::Obj(read_ctx_id),
                char_val,
            ];
            self.run_mission_hook(program, interner, "CreateCharacter", Some(&args), ctx)
        })();
        self.active_roots.truncate(root_mark);
        self.maybe_post_hook_gc();
        res
    }

    pub fn run_on_event(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        event_type_id: i64,
        params: &[ModParamValue],
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        self.dyn_str_limit_error = None;
        let root_mark = self.active_roots.len();
        let res = (|| -> Result<VmHookOutcome, VmExecError> {
            let param_val = if params.is_empty() {
                Val::Null
            } else {
                let arity = params.len().clamp(1, 4) as u8;
                let mut values = [Val::Null; 4];
                for (i, p) in params.iter().take(4).enumerate() {
                    let pv = self.mod_param_to_val(p);
                    self.pin_val(pv);
                    values[i] = pv;
                }
                let pobj = self.alloc_obj(HeapObject::Param { arity, values })?;
                self.pin_obj(pobj);
                Val::Obj(pobj)
            };
            let args = [Val::Int(event_type_id), param_val];
            self.run_mission_hook(program, interner, "OnEvent", Some(&args), ctx)
        })();
        self.active_roots.truncate(root_mark);
        self.maybe_post_hook_gc();
        res
    }

    pub fn run_mission_hook_with_params(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        method_name: &str,
        params: &[ModParamValue],
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        self.dyn_str_limit_error = None;
        let root_mark = self.active_roots.len();
        let mut vals = Vec::with_capacity(params.len());
        for p in params {
            let v = self.mod_param_to_val(p);
            self.pin_val(v);
            vals.push(v);
        }
        let res = self.run_mission_hook(program, interner, method_name, Some(&vals), ctx);
        self.active_roots.truncate(root_mark);
        self.maybe_post_hook_gc();
        res
    }

    pub fn run_main(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        self.dyn_str_limit_error = None;
        let Some(main_id) = interner.get_id("main") else {
            return Ok(VmHookOutcome {
                executed_layers: 0,
                steps_used: 0,
            });
        };
        let Some(chain) = program.global_functions.get(&main_id) else {
            return Ok(VmHookOutcome {
                executed_layers: 0,
                steps_used: 0,
            });
        };
        let Some(&top_fn) = chain.last() else {
            return Ok(VmHookOutcome {
                executed_layers: 0,
                steps_used: 0,
            });
        };

        self.telemetry.hooks_executed += 1;
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: 0,
            layers_run: 0,
        };
        let res = self.exec_func_inner(
            top_fn,
            &[],
            &[],
            None,
            Val::Null,
            None,
            None,
            &[],
            Some(main_id),
            0,
            0,
            &mut env,
        );
        let (layers_run, steps_used) = (env.layers_run, env.steps_used);
        self.finalize_outcome(res.map(|_| ()), layers_run, steps_used)
    }

    #[inline]
    fn exec_fast_hook_plan(
        &mut self,
        plan: &FastHookPlan,
        interner: &StringInterner,
        ctx: &mut VmExecContext,
    ) -> VmHookOutcome {
        for op in &plan.ops {
            match op {
                FastOp::SetDate { date } => {
                    ctx.world_date = *date;
                    ctx.date_changed = true;
                }
                FastOp::SendRpcConst {
                    mod_id,
                    func_id,
                    params,
                } => {
                    let mut out = Vec::with_capacity(params.len());
                    for p in params {
                        out.push(match p {
                            FastConstParam::Bool(b) => ModParamValue::Bool(*b),
                            FastConstParam::Int(i) => ModParamValue::Int(*i),
                            FastConstParam::Float(f) => ModParamValue::Float(*f),
                            FastConstParam::Str(id) => {
                                ModParamValue::Str(interner.get(*id).to_owned())
                            }
                            FastConstParam::Vec3(v) => ModParamValue::Vec3(*v),
                        });
                    }
                    ctx.emitted_cf_rpcs.push(CfRpcCall {
                        mod_name: interner.get(*mod_id).to_owned(),
                        func_name: interner.get(*func_id).to_owned(),
                        params: out,
                    });
                }
                FastOp::CreateInInventoryStatic {
                    item_id,
                    is_attachment,
                } => {
                    let name = interner.get(*item_id);
                    if *is_attachment {
                        ctx.player_attachments
                            .push((name.to_owned(), name.to_owned()));
                    } else {
                        ctx.starting_inventory.push(name.to_owned());
                    }
                }
                FastOp::HiveInit { online } => {
                    ctx.hive_initialized = true;
                    ctx.hive_online = *online;
                }
                FastOp::PrintConst { msg_id } => {
                    ctx.print_log.push(interner.get(*msg_id).to_owned());
                }
            }
        }
        self.telemetry.hooks_executed += 1;
        self.telemetry.steps_executed += u64::from(plan.total_steps);
        self.maybe_post_hook_gc();
        VmHookOutcome {
            executed_layers: plan.executed_layers,
            steps_used: plan.total_steps,
        }
    }

    #[inline]
    pub fn run_mission_hook(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        method_name: &str,
        explicit_args: Option<&[Val]>,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        if self.dyn_str_limit_error.is_some() {
            self.dyn_str_limit_error = None;
        }
        if self.bound_program_id == Some(program.program_id)
            && self.mission_instance.is_some()
            && self.mission_class == Some(program.mission_class)
            && explicit_args.is_none()
        {
            let hot_entry: Option<&HotHookEntry> = match method_name.len() {
                6 if method_name == "OnInit" => match program.hot_hooks.on_init.as_ref() {
                    Some(h) => Some(h),
                    None => {
                        return Ok(VmHookOutcome {
                            executed_layers: 0,
                            steps_used: 0,
                        });
                    }
                },
                18 if method_name == "StartingEquipSetup" => {
                    match program.hot_hooks.starting_equip_setup.as_ref() {
                        Some(h) => Some(h),
                        None => {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        }
                    }
                }
                8 if method_name == "OnUpdate" => match program.hot_hooks.on_update.as_ref() {
                    Some(h) => Some(h),
                    None => {
                        return Ok(VmHookOutcome {
                            executed_layers: 0,
                            steps_used: 0,
                        });
                    }
                },
                13 if method_name == "OnClientReady" => {
                    match program.hot_hooks.on_client_ready.as_ref() {
                        Some(h) => Some(h),
                        None => {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        }
                    }
                }
                20 if method_name == "OnClientDisconnected" => {
                    match program.hot_hooks.on_client_disconnected.as_ref() {
                        Some(h) => Some(h),
                        None => {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        }
                    }
                }
                15 if method_name == "CreateCharacter" => {
                    match program.hot_hooks.create_character.as_ref() {
                        Some(h) => Some(h),
                        None => {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        }
                    }
                }
                7 if method_name == "OnEvent" => match program.hot_hooks.on_event.as_ref() {
                    Some(h) => Some(h),
                    None => {
                        return Ok(VmHookOutcome {
                            executed_layers: 0,
                            steps_used: 0,
                        });
                    }
                },
                _ => None,
            };
            if let Some(h) = hot_entry
                && let Some(ref plan) = h.fast_plan
                && plan.total_steps <= self.max_steps
                && plan.max_depth < self.max_call_depth
                && (!plan.needs_builtin_hook_player
                    || (self.hook_player_obj.is_none() && !program.player_base_has_script))
                && (!plan.uses_static_item || !program.item_base_has_script)
            {
                return Ok(self.exec_fast_hook_plan(plan, interner, ctx));
            }
        }
        self.run_mission_hook_general(program, interner, method_name, explicit_args, ctx)
    }

    fn run_mission_hook_general(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        method_name: &str,
        explicit_args: Option<&[Val]>,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum HotMissionHook {
            OnInit,
            StartingEquipSetup,
            OnClientReady,
            OnClientDisconnected,
            OnUpdate,
            CreateCharacter,
            OnEvent,
            Other,
        }

        #[inline]
        fn classify_hook_icase(method_name: &str) -> HotMissionHook {
            if method_name.eq_ignore_ascii_case("StartingEquipSetup") {
                HotMissionHook::StartingEquipSetup
            } else if method_name.eq_ignore_ascii_case("OnClientReady") {
                HotMissionHook::OnClientReady
            } else if method_name.eq_ignore_ascii_case("OnClientDisconnected") {
                HotMissionHook::OnClientDisconnected
            } else if method_name.eq_ignore_ascii_case("OnUpdate") {
                HotMissionHook::OnUpdate
            } else if method_name.eq_ignore_ascii_case("CreateCharacter") {
                HotMissionHook::CreateCharacter
            } else {
                HotMissionHook::Other
            }
        }

        self.ensure_initialized(program, interner, ctx)?;
        let mission_obj = if let Some(id) = self.mission_instance {
            id
        } else {
            let mut init_steps = 0u32;
            let mut init_layers = 0usize;
            self.ensure_mission_instance_slow(
                program,
                interner,
                "mpmissions\\dayzOffline.chernarusplus",
                ctx,
                &mut init_steps,
                &mut init_layers,
            )?
        };
        let mission_cls = self.mission_class.unwrap_or(program.mission_class);

        let (mid, chain, hook_kind): (StrId, &[FuncId], HotMissionHook) =
            if mission_cls == program.mission_class {
                match method_name.len() {
                    6 if method_name == "OnInit" => match program.hot_hooks.on_init.as_ref() {
                        Some(h) => (h.method_id, h.chain.as_slice(), HotMissionHook::OnInit),
                        None => {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        }
                    },
                    18 if method_name == "StartingEquipSetup" => {
                        match program.hot_hooks.starting_equip_setup.as_ref() {
                            Some(h) => (
                                h.method_id,
                                h.chain.as_slice(),
                                HotMissionHook::StartingEquipSetup,
                            ),
                            None => {
                                return Ok(VmHookOutcome {
                                    executed_layers: 0,
                                    steps_used: 0,
                                });
                            }
                        }
                    }
                    8 if method_name == "OnUpdate" => match program.hot_hooks.on_update.as_ref() {
                        Some(h) => (h.method_id, h.chain.as_slice(), HotMissionHook::OnUpdate),
                        None => {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        }
                    },
                    13 if method_name == "OnClientReady" => {
                        match program.hot_hooks.on_client_ready.as_ref() {
                            Some(h) => (
                                h.method_id,
                                h.chain.as_slice(),
                                HotMissionHook::OnClientReady,
                            ),
                            None => {
                                return Ok(VmHookOutcome {
                                    executed_layers: 0,
                                    steps_used: 0,
                                });
                            }
                        }
                    }
                    20 if method_name == "OnClientDisconnected" => {
                        match program.hot_hooks.on_client_disconnected.as_ref() {
                            Some(h) => (
                                h.method_id,
                                h.chain.as_slice(),
                                HotMissionHook::OnClientDisconnected,
                            ),
                            None => {
                                return Ok(VmHookOutcome {
                                    executed_layers: 0,
                                    steps_used: 0,
                                });
                            }
                        }
                    }
                    15 if method_name == "CreateCharacter" => {
                        match program.hot_hooks.create_character.as_ref() {
                            Some(h) => (
                                h.method_id,
                                h.chain.as_slice(),
                                HotMissionHook::CreateCharacter,
                            ),
                            None => {
                                return Ok(VmHookOutcome {
                                    executed_layers: 0,
                                    steps_used: 0,
                                });
                            }
                        }
                    }
                    7 if method_name == "OnEvent" => match program.hot_hooks.on_event.as_ref() {
                        Some(h) => (h.method_id, h.chain.as_slice(), HotMissionHook::OnEvent),
                        None => {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        }
                    },
                    _ => {
                        let Some(mid) = interner.get_id(method_name) else {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        };
                        let chain = program.resolve_method_chain(mission_cls, mid);
                        if chain.is_empty() {
                            return Ok(VmHookOutcome {
                                executed_layers: 0,
                                steps_used: 0,
                            });
                        }
                        (mid, chain, classify_hook_icase(method_name))
                    }
                }
            } else {
                let Some(mid) = interner.get_id(method_name) else {
                    return Ok(VmHookOutcome {
                        executed_layers: 0,
                        steps_used: 0,
                    });
                };
                let chain = program.resolve_method_chain(mission_cls, mid);
                if chain.is_empty() {
                    return Ok(VmHookOutcome {
                        executed_layers: 0,
                        steps_used: 0,
                    });
                }
                (mid, chain, classify_hook_icase(method_name))
            };

        let mut default_args_buf = [Val::Null; 4];
        let mut disconnect_root_mark: Option<usize> = None;
        let args: &[Val] = if let Some(a) = explicit_args {
            a
        } else {
            match hook_kind {
                HotMissionHook::StartingEquipSetup => {
                    let player = self.ensure_hook_player(program, interner, ctx)?;
                    default_args_buf[0] = player;
                    default_args_buf[1] = Val::Bool(false);
                    &default_args_buf[..2]
                }
                HotMissionHook::OnInit
                | HotMissionHook::CreateCharacter
                | HotMissionHook::OnEvent
                | HotMissionHook::Other => &[],
                HotMissionHook::OnUpdate => {
                    default_args_buf[0] = Val::Float(0.033);
                    &default_args_buf[..1]
                }
                HotMissionHook::OnClientReady => {
                    let player = self.ensure_hook_player(program, interner, ctx)?;
                    default_args_buf[0] = self
                        .hook_identity_obj
                        .map(Val::Obj)
                        .unwrap_or(Val::Builtin(BuiltinRef::HookIdentity));
                    default_args_buf[1] = player;
                    &default_args_buf[..2]
                }
                HotMissionHook::OnClientDisconnected => {
                    let player = self.ensure_hook_player(program, interner, ctx)?;
                    let mark = self.active_roots.len();
                    let uid_val = self.push_dyn_str(ctx.player_uid.clone());
                    self.pin_val(uid_val);
                    disconnect_root_mark = Some(mark);
                    default_args_buf[0] = self
                        .hook_identity_obj
                        .map(Val::Obj)
                        .unwrap_or(Val::Builtin(BuiltinRef::HookIdentity));
                    default_args_buf[1] = player;
                    default_args_buf[2] = uid_val;
                    default_args_buf[3] = Val::Int(15);
                    &default_args_buf[..4]
                }
            }
        };

        self.telemetry.hooks_executed += 1;
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: 0,
            layers_run: 0,
        };
        let top_pos = chain.len() - 1;
        let top_fn = chain[top_pos];
        let res = self.exec_func_inner(
            top_fn,
            args,
            &[],
            None,
            Val::Obj(mission_obj),
            Some(mission_cls),
            Some(mission_cls),
            chain,
            Some(mid),
            top_pos,
            0,
            &mut env,
        );
        if let Some(mark) = disconnect_root_mark {
            self.active_roots.truncate(mark);
        }
        if hook_kind == HotMissionHook::CreateCharacter
            && let Ok(Val::Obj(ret_oid)) = res
        {
            self.hook_player_obj = Some(ret_oid);
            if !self.players.contains(&ret_oid) {
                self.players.push(ret_oid);
            }
        }
        let (layers_run, steps_used) = (env.layers_run, env.steps_used);
        self.finalize_outcome(res.map(|_| ()), layers_run, steps_used)
    }

    pub fn call_global_fn(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        func_name: &str,
        args: &[ModParamValue],
        ctx: &mut VmExecContext,
    ) -> Result<(ModParamValue, VmHookOutcome), VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        self.dyn_str_limit_error = None;
        let Some(fid) = interner.get_id(func_name) else {
            return Ok((
                ModParamValue::Int(0),
                VmHookOutcome {
                    executed_layers: 0,
                    steps_used: 0,
                },
            ));
        };
        let Some(chain) = program.global_functions.get(&fid) else {
            return Ok((
                ModParamValue::Int(0),
                VmHookOutcome {
                    executed_layers: 0,
                    steps_used: 0,
                },
            ));
        };
        let Some(&top_fn) = chain.last() else {
            return Ok((
                ModParamValue::Int(0),
                VmHookOutcome {
                    executed_layers: 0,
                    steps_used: 0,
                },
            ));
        };
        let root_mark = self.active_roots.len();
        let mut val_args = Vec::with_capacity(args.len());
        for p in args {
            let v = self.mod_param_to_val(p);
            self.pin_val(v);
            val_args.push(v);
        }
        self.telemetry.hooks_executed += 1;
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: 0,
            layers_run: 0,
        };
        let mut res = self.exec_func_inner(
            top_fn,
            &val_args,
            &[],
            None,
            Val::Null,
            None,
            None,
            &[],
            Some(fid),
            0,
            0,
            &mut env,
        );
        let (layers_run, steps_used) = (env.layers_run, env.steps_used);
        self.active_roots.truncate(root_mark);
        if let Some((used, limit)) = self.dyn_str_limit_error.take()
            && res.is_ok()
        {
            res = Err(VmExecError::HeapLimitExceeded {
                objects: used,
                max_objects: limit,
            });
        }
        let outcome = match res {
            Ok(val) => {
                self.telemetry.steps_executed += u64::from(steps_used);
                let out_param = self.val_to_mod_param(val, interner, program);
                Ok((
                    out_param,
                    VmHookOutcome {
                        executed_layers: layers_run,
                        steps_used,
                    },
                ))
            }
            Err(e) => {
                self.telemetry.steps_executed += u64::from(steps_used);
                if matches!(e, VmExecError::FuelExhausted { .. }) {
                    self.telemetry.fuel_cutoffs += 1;
                }
                Err(e)
            }
        };
        self.maybe_post_hook_gc();
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_script_rpc(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        mod_name: &str,
        func_name: &str,
        sender_uid: &str,
        params: &[ModParamValue],
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        self.dyn_str_limit_error = None;
        let matching: Vec<RegisteredRpc> = self
            .rpc_handlers
            .iter()
            .filter(|h| {
                h.mod_name.eq_ignore_ascii_case(mod_name)
                    && h.func_name.eq_ignore_ascii_case(func_name)
            })
            .cloned()
            .collect();
        if matching.is_empty() {
            return Ok(VmHookOutcome {
                executed_layers: 0,
                steps_used: 0,
            });
        }

        let root_mark = self.active_roots.len();
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: 0,
            layers_run: 0,
        };
        let exec_res = (|| -> Result<(), VmExecError> {
            let sender_obj = self.alloc_obj(HeapObject::Identity(IdentityObj {
                uid: sender_uid.to_string(),
                plain_id: sender_uid.to_string(),
                name: sender_uid.to_string(),
                player_id: 1,
            }))?;
            self.pin_obj(sender_obj);
            let read_ctx_obj = self.alloc_obj(HeapObject::ParamsReadContext {
                params: params.to_vec(),
                cursor: 0,
            })?;
            self.pin_obj(read_ctx_obj);

            self.telemetry.hooks_executed += 1;

            for handler in matching {
                let target_val = handler.target.map(Val::Obj).unwrap_or(Val::Null);
                let target_cls = handler
                    .target
                    .and_then(|o| self.val_runtime_class(Val::Obj(o), program))
                    .or(handler.class_id);

                let maybe_fn = if let Some(cid) = target_cls {
                    let chain = program.resolve_method_chain(cid, handler.method_name);
                    chain
                        .last()
                        .copied()
                        .map(|fid| (fid, Some(cid), chain, chain.len() - 1))
                } else {
                    program
                        .global_functions
                        .get(&handler.method_name)
                        .and_then(|c| c.last().copied())
                        .map(|fid| (fid, None, [].as_slice(), 0))
                };

                let Some((fid, chain_cls, active_chain, layer_pos)) = maybe_fn else {
                    continue;
                };
                let handler_mark = self.active_roots.len();
                let param_count = program.functions[fid.0 as usize].params.len();
                let call_args: Vec<Val> = if param_count == 4 {
                    // Standard @CF signature: (CallType type, ParamsReadContext ctx, PlayerIdentity sender, Object target)
                    vec![
                        Val::Int(0), // CallType.Server
                        Val::Obj(read_ctx_obj),
                        Val::Obj(sender_obj),
                        target_val,
                    ]
                } else if param_count == 1
                    && program.functions[fid.0 as usize].params[0]
                        .resolved_type
                        .name
                        .starts_with("Param")
                {
                    let mut arr = [Val::Null; 4];
                    let arity = params.len().clamp(1, 4) as u8;
                    for (i, p) in params.iter().take(4).enumerate() {
                        let pv = self.mod_param_to_val(p);
                        self.pin_val(pv);
                        arr[i] = pv;
                    }
                    let pobj = self.alloc_obj(HeapObject::Param { arity, values: arr })?;
                    self.pin_obj(pobj);
                    vec![Val::Obj(pobj)]
                } else {
                    let mut out = Vec::with_capacity(params.len());
                    for p in params {
                        let pv = self.mod_param_to_val(p);
                        self.pin_val(pv);
                        out.push(pv);
                    }
                    out
                };

                let res = self.exec_func_inner(
                    fid,
                    &call_args,
                    &[],
                    None,
                    target_val,
                    target_cls,
                    chain_cls,
                    active_chain,
                    Some(handler.method_name),
                    layer_pos,
                    0,
                    &mut env,
                );
                self.active_roots.truncate(handler_mark);
                res?;
            }
            Ok(())
        })();
        let (layers_run, steps_used) = (env.layers_run, env.steps_used);
        self.active_roots.truncate(root_mark);
        self.finalize_outcome(exec_res, layers_run, steps_used)
    }

    pub fn tick_call_queue(
        &mut self,
        program: &RuntimeProgram,
        interner: &StringInterner,
        elapsed_ms: u64,
        ctx: &mut VmExecContext,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.ensure_initialized(program, interner, ctx)?;
        self.dyn_str_limit_error = None;
        ctx.game_time_ms = ctx.game_time_ms.saturating_add(elapsed_ms);
        if self.call_queue.is_empty() {
            return Ok(VmHookOutcome {
                executed_layers: 0,
                steps_used: 0,
            });
        }

        let mut due = Vec::new();
        let mut keep = Vec::with_capacity(self.call_queue.len());
        let old_queue = std::mem::take(&mut self.call_queue);
        for mut item in old_queue {
            if item.remaining_ms <= elapsed_ms {
                due.push(item.clone());
                if item.repeat {
                    item.remaining_ms = item.delay_ms.max(1);
                    keep.push(item);
                }
            } else {
                item.remaining_ms -= elapsed_ms;
                keep.push(item);
            }
        }
        self.call_queue = keep;

        if due.is_empty() {
            return Ok(VmHookOutcome {
                executed_layers: 0,
                steps_used: 0,
            });
        }

        self.telemetry.hooks_executed += 1;
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: 0,
            layers_run: 0,
        };

        let root_mark = self.active_roots.len();
        for call in &due {
            if let Some(tid) = call.target {
                self.pin_obj(tid);
            }
            for &a in &call.args {
                self.pin_val(a);
            }
        }
        let exec_res = (|| -> Result<(), VmExecError> {
            for call in due {
                let target_val = call.target.map(Val::Obj).unwrap_or(Val::Null);
                let target_cls = call
                    .target
                    .and_then(|o| self.val_runtime_class(Val::Obj(o), program))
                    .or(call.class_id);
                if let Some(cid) = target_cls {
                    let chain = program.resolve_method_chain(cid, call.method_name);
                    if let Some(&fid) = chain.last() {
                        self.exec_func_inner(
                            fid,
                            &call.args,
                            &[],
                            None,
                            target_val,
                            Some(cid),
                            Some(cid),
                            chain,
                            Some(call.method_name),
                            chain.len() - 1,
                            0,
                            &mut env,
                        )?;
                    }
                } else if let Some(chain) = program.global_functions.get(&call.method_name)
                    && let Some(&fid) = chain.last()
                {
                    self.exec_func_inner(
                        fid,
                        &call.args,
                        &[],
                        None,
                        Val::Null,
                        None,
                        None,
                        &[],
                        Some(call.method_name),
                        0,
                        0,
                        &mut env,
                    )?;
                }
            }
            Ok(())
        })();
        let (layers_run, steps_used) = (env.layers_run, env.steps_used);
        self.active_roots.truncate(root_mark);
        self.finalize_outcome(exec_res, layers_run, steps_used)
    }

    #[inline]
    fn maybe_post_hook_gc(&mut self) {
        if (self.live_dyn_strs >= DYN_STR_POST_HOOK_GC_THRESHOLD
            || self.live_dyn_str_bytes >= DYN_STR_POST_HOOK_GC_BYTES)
            && self.active_frames == 0
            && self.active_roots.is_empty()
        {
            self.run_gc();
        }
    }

    #[inline]
    fn finalize_outcome(
        &mut self,
        mut res: Result<(), VmExecError>,
        layers_run: usize,
        steps_used: u32,
    ) -> Result<VmHookOutcome, VmExecError> {
        self.telemetry.steps_executed += u64::from(steps_used);
        if let Some((used, limit)) = self.dyn_str_limit_error.take()
            && res.is_ok()
        {
            res = Err(VmExecError::HeapLimitExceeded {
                objects: used,
                max_objects: limit,
            });
        }
        self.maybe_post_hook_gc();
        match res {
            Ok(()) => Ok(VmHookOutcome {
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

    #[cold]
    #[inline(never)]
    fn fuel_exhausted_err(steps: u32, max_steps: u32) -> VmExecError {
        VmExecError::FuelExhausted { steps, max_steps }
    }

    #[cold]
    #[inline(never)]
    fn call_depth_err(depth: usize, max_depth: usize) -> VmExecError {
        VmExecError::CallDepthExceeded { depth, max_depth }
    }

    #[cold]
    #[inline(never)]
    fn dyn_str_limit_err(&self) -> VmExecError {
        let (objects, max_objects) = self.dyn_str_limit_error.unwrap_or((0, 0));
        VmExecError::HeapLimitExceeded {
            objects,
            max_objects,
        }
    }

    #[inline(always)]
    pub fn bump_step(&self, steps_used: &mut u32) -> Result<(), VmExecError> {
        if self.dyn_str_limit_error.is_none() {
            let next = steps_used.saturating_add(1);
            *steps_used = next;
            if next <= self.max_steps {
                return Ok(());
            }
            return Err(Self::fuel_exhausted_err(next, self.max_steps));
        }
        Err(self.dyn_str_limit_err())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn instantiate_class(
        &mut self,
        class_id: ClassId,
        args: &[Val],
        program: &RuntimeProgram,
        interner: &StringInterner,
        depth: usize,
        steps_used: &mut u32,
        layers_run: &mut usize,
        ctx: &mut VmExecContext,
    ) -> Result<ObjId, VmExecError> {
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: *steps_used,
            layers_run: *layers_run,
        };
        let res = self.instantiate_class_inner(class_id, args, depth, &mut env);
        *steps_used = env.steps_used;
        *layers_run = env.layers_run;
        res
    }

    fn instantiate_class_inner(
        &mut self,
        class_id: ClassId,
        args: &[Val],
        depth: usize,
        env: &mut ExecEnv<'_, '_>,
    ) -> Result<ObjId, VmExecError> {
        let program = env.program;
        let cls = &program.classes[class_id.0 as usize];
        let fields = cls.default_field_vals.clone();

        let oid = if program.is_subclass_of(class_id, program.builtins.player_base) {
            self.alloc_obj(HeapObject::GameEntity(GameEntityObj {
                class_id,
                classname: cls.name.clone(),
                kind: GameEntityKind::Player,
                position: [0.0; 3],
                orientation: [0.0; 3],
                health01: 1.0,
                max_health: 100.0,
                allow_damage: true,
                identity: None,
                attachments: Vec::new(),
                inventory: Vec::new(),
                quickbar: Vec::new(),
                alive: true,
                is_hook_player: false,
                fields,
            }))?
        } else if program.is_subclass_of(class_id, program.builtins.entity_ai) {
            self.alloc_obj(HeapObject::GameEntity(GameEntityObj {
                class_id,
                classname: cls.name.clone(),
                kind: GameEntityKind::Item,
                position: [0.0; 3],
                orientation: [0.0; 3],
                health01: 1.0,
                max_health: 100.0,
                allow_damage: true,
                identity: None,
                attachments: Vec::new(),
                inventory: Vec::new(),
                quickbar: Vec::new(),
                alive: true,
                is_hook_player: false,
                fields,
            }))?
        } else {
            self.alloc_obj(HeapObject::Instance { class_id, fields })?
        };

        self.pin_obj(oid);
        let init_res = self.init_instance_fields_and_ctors(oid, class_id, args, depth, env);
        self.active_roots.pop();
        init_res?;
        Ok(oid)
    }

    fn init_instance_fields_and_ctors(
        &mut self,
        oid: ObjId,
        class_id: ClassId,
        args: &[Val],
        depth: usize,
        env: &mut ExecEnv<'_, '_>,
    ) -> Result<(), VmExecError> {
        let program = env.program;
        let fenv = FrameEnv {
            local_base: self.locals_stack.len(),
            local_types: &[],
            local_coerce_kinds: &[],
            frame: CallFrameContext {
                this_val: Val::Obj(oid),
                this_class: Some(class_id),
                defining_class: Some(class_id),
                active_chain_class: Some(class_id),
                active_chain: &[],
                active_method: None,
                active_layer_pos: 0,
            },
            depth,
        };

        // Run field initializers (base -> derived -> modded order)
        let field_count = program.classes[class_id.0 as usize].fields.len();
        for fidx in 0..field_count {
            let fmeta = &program.classes[class_id.0 as usize].fields[fidx];
            let val = if let Some(ref init_expr) = fmeta.init {
                let raw = self.eval_expr(init_expr, &fenv, env)?;
                self.coerce_for_kind(raw, fmeta.coerce_kind, env.interner, program.empty_str_id)
            } else if fmeta.is_array {
                let len = if let Some(ref sz_expr) = fmeta.array_size {
                    let v = self.eval_expr(sz_expr, &fenv, env)?;
                    (v.as_i64().max(0) as usize).min(MAX_CONTAINER_LEN)
                } else {
                    0
                };
                let arr_id = self.alloc_obj(HeapObject::Array {
                    elem_type: fmeta.resolved_type.name.clone(),
                    items: vec![fmeta.default_val; len],
                })?;
                Val::Obj(arr_id)
            } else {
                continue;
            };
            self.write_instance_field(oid, fidx, val);
        }

        // Collect constructor chain base -> derived
        let mut chain_classes = Vec::new();
        let mut cur = Some(class_id);
        let mut guard = 0usize;
        while let Some(cid) = cur {
            chain_classes.push(cid);
            cur = program.classes[cid.0 as usize].base;
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        chain_classes.reverse();

        // Determine which class owns the most-derived constructor (receives `args`)
        let target_ctor_class = chain_classes
            .iter()
            .rev()
            .find(|&&cid| !program.classes[cid.0 as usize].constructors.is_empty())
            .copied();

        for cid in chain_classes {
            let ctors = &program.classes[cid.0 as usize].constructors;
            if ctors.is_empty() {
                continue;
            }
            let ctor_args: &[Val] = if Some(cid) == target_ctor_class {
                args
            } else {
                &[]
            };
            for &ctor_fid in ctors {
                let saved_layers = env.layers_run;
                let res = self.exec_func_inner(
                    ctor_fid,
                    ctor_args,
                    &[],
                    None,
                    Val::Obj(oid),
                    Some(class_id),
                    Some(class_id),
                    &[],
                    Some(program.functions[ctor_fid.0 as usize].name_id),
                    0,
                    depth + 1,
                    env,
                );
                env.layers_run = saved_layers;
                res?;
            }
        }
        Ok(())
    }

    fn run_destructor_and_delete(
        &mut self,
        oid: ObjId,
        depth: usize,
        env: &mut ExecEnv<'_, '_>,
    ) -> Result<(), VmExecError> {
        let program = env.program;
        let maybe_cls = self.val_runtime_class(Val::Obj(oid), program);
        if let Some(mut cur_cls) = maybe_cls {
            let root_mark = self.active_roots.len();
            self.pin_obj(oid);
            let dtor_res = (|| -> Result<(), VmExecError> {
                let mut guard = 0usize;
                loop {
                    let dtors = &program.classes[cur_cls.0 as usize].destructors;
                    for &dtor_fid in dtors.iter().rev() {
                        let saved_layers = env.layers_run;
                        let res = self.exec_func_inner(
                            dtor_fid,
                            &[],
                            &[],
                            None,
                            Val::Obj(oid),
                            Some(cur_cls),
                            Some(cur_cls),
                            &[],
                            Some(program.functions[dtor_fid.0 as usize].name_id),
                            0,
                            depth + 1,
                            env,
                        );
                        env.layers_run = saved_layers;
                        res?;
                    }
                    match program.classes[cur_cls.0 as usize].base {
                        Some(b) if guard < 64 => {
                            cur_cls = b;
                            guard += 1;
                        }
                        _ => break,
                    }
                }
                Ok(())
            })();
            self.active_roots.truncate(root_mark);
            dtor_res?;
        }
        self.players.retain(|&p| p != oid);
        self.world_objects.retain(|&w| w != oid);
        self.free_obj(oid);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn exec_func_by_id(
        &mut self,
        func_id: FuncId,
        args: &[Val],
        this_val: Val,
        this_class: Option<ClassId>,
        active_chain_class: Option<ClassId>,
        active_method: Option<StrId>,
        active_layer_pos: usize,
        program: &RuntimeProgram,
        interner: &StringInterner,
        depth: usize,
        steps_used: &mut u32,
        layers_run: &mut usize,
        ctx: &mut VmExecContext,
    ) -> Result<Val, VmExecError> {
        let active_chain = match (active_chain_class, active_method) {
            (Some(cid), Some(mid)) => program.resolve_method_chain(cid, mid),
            _ => &[],
        };
        let mut env = ExecEnv {
            program,
            interner,
            ctx,
            steps_used: *steps_used,
            layers_run: *layers_run,
        };
        let res = self.exec_func_inner(
            func_id,
            args,
            &[],
            None,
            this_val,
            this_class,
            active_chain_class,
            active_chain,
            active_method,
            active_layer_pos,
            depth,
            &mut env,
        );
        *steps_used = env.steps_used;
        *layers_run = env.layers_run;
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_func_inner<'a>(
        &mut self,
        func_id: FuncId,
        args: &[Val],
        arg_lvalues: &[Option<LValue>],
        caller_local_base: Option<usize>,
        this_val: Val,
        this_class: Option<ClassId>,
        active_chain_class: Option<ClassId>,
        active_chain: &'a [FuncId],
        active_method: Option<StrId>,
        active_layer_pos: usize,
        depth: usize,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Val, VmExecError> {
        if depth >= self.max_call_depth {
            return Err(Self::call_depth_err(depth, self.max_call_depth));
        }
        let program = env.program;
        let func = &program.functions[func_id.0 as usize];
        let Some(ref body) = func.body else {
            // `proto` / `native` / `external` stub without body: return safe default
            return Ok(func.default_ret_val);
        };

        env.layers_run += 1;
        let local_base = self.locals_stack.len();
        match func.local_count {
            0 => {}
            1 => self.locals_stack.push(Val::Null),
            n => self.locals_stack.resize(local_base + n, Val::Null),
        }
        self.active_frames += 1;

        let root_mark = self.active_roots.len();
        if let Val::Obj(id) = this_val
            && self.mission_instance != Some(id)
        {
            self.pin_obj(id);
        }

        let fenv = FrameEnv {
            local_base,
            local_types: &func.local_types,
            local_coerce_kinds: &func.local_coerce_kinds,
            frame: CallFrameContext {
                this_val,
                this_class,
                defining_class: func.owner_class,
                active_chain_class,
                active_chain,
                active_method,
                active_layer_pos,
            },
            depth,
        };

        let mut ret_val = func.default_ret_val;
        let exec_res = (|| -> Result<(), VmExecError> {
            // Bind parameters (including default values!)
            if !func.params.is_empty() {
                for (i, pm) in func.params.iter().enumerate() {
                    let val = if let Some(&arg) = args.get(i) {
                        self.coerce_for_kind(
                            arg,
                            pm.coerce_kind,
                            env.interner,
                            program.empty_str_id,
                        )
                    } else if let Some(ref def_expr) = pm.default_value {
                        let raw = self.eval_expr(def_expr, &fenv, env)?;
                        self.coerce_for_kind(
                            raw,
                            pm.coerce_kind,
                            env.interner,
                            program.empty_str_id,
                        )
                    } else {
                        pm.default_val
                    };
                    self.set_local(local_base, pm.slot, val);
                }
            }

            for stmt in body {
                match self.exec_stmt(stmt, &fenv, env)? {
                    Flow::Normal => {}
                    Flow::Return(v) => {
                        ret_val = if func.ret_coerce == TypeCoerceKind::Void {
                            Val::Null
                        } else {
                            self.coerce_for_kind(
                                v,
                                func.ret_coerce,
                                env.interner,
                                program.empty_str_id,
                            )
                        };
                        break;
                    }
                    Flow::Break | Flow::Continue => break,
                }
            }
            Ok(())
        })();

        // Write back `out` / `inout` parameters BEFORE truncating callee locals!
        if exec_res.is_ok() && func.has_out_params && !arg_lvalues.is_empty() {
            for (i, pm) in func.params.iter().enumerate() {
                if (pm.is_out || pm.is_inout)
                    && let Some(Some(lv)) = arg_lvalues.get(i)
                    && let Some(&out_val) =
                        self.locals_stack.get(local_base + usize::from(pm.slot))
                {
                    if let Some(cbase) = caller_local_base {
                        self.write_lvalue(lv, out_val, cbase, env.interner);
                    } else if !matches!(lv, LValue::Local(_)) {
                        self.write_non_local_lvalue(lv, out_val, env.interner);
                    }
                }
            }
        }

        self.locals_stack.truncate(local_base);
        self.active_frames -= 1;
        self.active_roots.truncate(root_mark);

        exec_res?;
        Ok(ret_val)
    }

    fn exec_stmt<'a>(
        &mut self,
        stmt: &RStmt,
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Flow, VmExecError> {
        self.bump_step(&mut env.steps_used)?;
        match stmt {
            RStmt::Empty => Ok(Flow::Normal),
            RStmt::Block(stmts) => {
                for s in stmts {
                    let flow = self.exec_stmt(s, fenv, env)?;
                    if !matches!(flow, Flow::Normal) {
                        return Ok(flow);
                    }
                }
                Ok(Flow::Normal)
            }
            RStmt::VarInit {
                slot,
                type_name,
                coerce_kind,
                default_val,
                is_array,
                array_size,
                init,
            } => {
                let val = if let Some(init_expr) = init {
                    let raw = self.eval_expr(init_expr, fenv, env)?;
                    self.coerce_for_kind(raw, *coerce_kind, env.interner, env.program.empty_str_id)
                } else if *is_array {
                    let len = if let Some(sz) = array_size {
                        let v = self.eval_expr(sz, fenv, env)?;
                        (v.as_i64().max(0) as usize).min(MAX_CONTAINER_LEN)
                    } else {
                        0
                    };
                    let oid = self.alloc_obj(HeapObject::Array {
                        elem_type: type_name.clone(),
                        items: vec![Val::Null; len],
                    })?;
                    Val::Obj(oid)
                } else {
                    *default_val
                };
                self.set_local(fenv.local_base, *slot, val);
                Ok(Flow::Normal)
            }
            RStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = self.eval_expr(cond, fenv, env)?;
                if self.val_is_truthy(c, env.interner) {
                    self.exec_stmt(then_branch, fenv, env)
                } else if let Some(eb) = else_branch {
                    self.exec_stmt(eb, fenv, env)
                } else {
                    Ok(Flow::Normal)
                }
            }
            RStmt::While { cond, body } => {
                loop {
                    self.bump_step(&mut env.steps_used)?;
                    let c = self.eval_expr(cond, fenv, env)?;
                    if !self.val_is_truthy(c, env.interner) {
                        break;
                    }
                    match self.exec_stmt(body, fenv, env)? {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::Normal)
            }
            RStmt::DoWhile { body, cond } => {
                loop {
                    self.bump_step(&mut env.steps_used)?;
                    match self.exec_stmt(body, fenv, env)? {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                    let c = self.eval_expr(cond, fenv, env)?;
                    if !self.val_is_truthy(c, env.interner) {
                        break;
                    }
                }
                Ok(Flow::Normal)
            }
            RStmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(init_stmt) = init {
                    let flow = self.exec_stmt(init_stmt, fenv, env)?;
                    if !matches!(flow, Flow::Normal) {
                        return Ok(flow);
                    }
                }
                loop {
                    self.bump_step(&mut env.steps_used)?;
                    if let Some(cond_expr) = cond {
                        let c = self.eval_expr(cond_expr, fenv, env)?;
                        if !self.val_is_truthy(c, env.interner) {
                            break;
                        }
                    }
                    match self.exec_stmt(body, fenv, env)? {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                    for s in step {
                        self.eval_expr(s, fenv, env)?;
                    }
                }
                Ok(Flow::Normal)
            }
            RStmt::ForEach {
                key_slot,
                val_slot,
                iterable,
                body,
            } => {
                let root_mark = self.active_roots.len();
                let res = (|| -> Result<Flow, VmExecError> {
                    let iter_val = self.eval_expr(iterable, fenv, env)?;
                    self.pin_val(iter_val);
                    let pairs: Vec<(Val, Val)> = match iter_val {
                        Val::Obj(oid) => match self.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                            Some(HeapObject::Array { items, .. })
                            | Some(HeapObject::Set { items, .. }) => items
                                .iter()
                                .enumerate()
                                .map(|(i, &v)| (Val::Int(i as i64), v))
                                .collect(),
                            Some(HeapObject::Map { entries, .. }) => {
                                let cloned: Vec<(MapKey, Val)> = entries.clone();
                                let mut out = Vec::with_capacity(cloned.len());
                                for (k, v) in cloned {
                                    let kv = self.map_key_to_val(&k);
                                    self.pin_val(kv);
                                    self.pin_val(v);
                                    out.push((kv, v));
                                }
                                out
                            }
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    };
                    for &(k, v) in &pairs {
                        self.pin_val(k);
                        self.pin_val(v);
                    }
                    for (k, v) in pairs {
                        self.bump_step(&mut env.steps_used)?;
                        if let Some(ks) = key_slot {
                            self.set_local(fenv.local_base, *ks, k);
                        }
                        self.set_local(fenv.local_base, *val_slot, v);
                        match self.exec_stmt(body, fenv, env)? {
                            Flow::Normal | Flow::Continue => {}
                            Flow::Break => break,
                            Flow::Return(rv) => return Ok(Flow::Return(rv)),
                        }
                    }
                    Ok(Flow::Normal)
                })();
                self.active_roots.truncate(root_mark);
                res
            }
            RStmt::Switch { expr, cases } => {
                let root_mark = self.active_roots.len();
                let disc = self.eval_expr(expr, fenv, env)?;
                self.pin_val(disc);
                let match_res = (|| -> Result<Option<usize>, VmExecError> {
                    let mut matched_idx = None;
                    let mut default_idx = None;
                    'search: for (idx, case) in cases.iter().enumerate() {
                        for label in &case.labels {
                            match label {
                                RSwitchLabel::Case(ce) => {
                                    let cv = self.eval_expr(ce, fenv, env)?;
                                    if self.values_equal(disc, cv, env.interner, env.program) {
                                        matched_idx = Some(idx);
                                        break 'search;
                                    }
                                }
                                RSwitchLabel::Default => {
                                    if default_idx.is_none() {
                                        default_idx = Some(idx);
                                    }
                                }
                            }
                        }
                    }
                    Ok(matched_idx.or(default_idx))
                })();
                self.active_roots.truncate(root_mark);
                if let Some(start) = match_res? {
                    for case in &cases[start..] {
                        for s in &case.stmts {
                            match self.exec_stmt(s, fenv, env)? {
                                Flow::Normal => {}
                                Flow::Break => return Ok(Flow::Normal),
                                Flow::Continue => return Ok(Flow::Continue),
                                Flow::Return(v) => return Ok(Flow::Return(v)),
                            }
                        }
                    }
                }
                Ok(Flow::Normal)
            }
            RStmt::Break => Ok(Flow::Break),
            RStmt::Continue => Ok(Flow::Continue),
            RStmt::Return(expr) => {
                let val = if let Some(e) = expr {
                    self.eval_expr(e, fenv, env)?
                } else {
                    Val::Null
                };
                Ok(Flow::Return(val))
            }
            RStmt::Delete(expr) => {
                self.eval_delete(expr, fenv, env)?;
                Ok(Flow::Normal)
            }
            RStmt::ExprStmt(expr) => {
                match expr {
                    RExpr::MethodCall {
                        object,
                        method,
                        args,
                    } => {
                        self.eval_method_call(object, *method, args, true, fenv, env)?;
                    }
                    RExpr::SuperCall { method, args } => {
                        self.eval_super_call(*method, args, fenv, env)?;
                    }
                    _ => {
                        self.eval_expr(expr, fenv, env)?;
                    }
                }
                Ok(Flow::Normal)
            }
        }
    }

    fn eval_delete<'a>(
        &mut self,
        expr: &RExpr,
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<(), VmExecError> {
        let lv = self.resolve_lvalue(expr, fenv, env)?;
        let val = if let Some(ref lval) = lv {
            self.read_lvalue(lval, fenv.local_base, env.interner)
        } else {
            self.eval_expr(expr, fenv, env)?
        };
        if let Val::Obj(oid) = val {
            self.run_destructor_and_delete(oid, fenv.depth, env)?;
        }
        if let Some(lval) = lv {
            self.write_lvalue(&lval, Val::Null, fenv.local_base, env.interner);
        }
        Ok(())
    }

    fn eval_expr<'a>(
        &mut self,
        expr: &RExpr,
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Val, VmExecError> {
        match expr {
            RExpr::Null => Ok(Val::Null),
            RExpr::Bool(b) => Ok(Val::Bool(*b)),
            RExpr::Int(i) => Ok(Val::Int(*i)),
            RExpr::Float(f) => Ok(Val::Float(*f)),
            RExpr::VecLit(v) => Ok(Val::Vec3(*v)),
            RExpr::Str(id) => Ok(Val::StaticStr(*id)),
            RExpr::This | RExpr::Super => Ok(fenv.frame.this_val),
            RExpr::Local(slot) => Ok(self.get_local(fenv.local_base, *slot)),
            RExpr::Name(name_id) => self.eval_name(*name_id, fenv.frame, env.program),
            RExpr::MethodCall {
                object,
                method,
                args,
            } => self.eval_method_call(object, *method, args, false, fenv, env),
            RExpr::Call { callee, args } => self.eval_free_call(callee, args, fenv, env),
            RExpr::SuperCall { method, args } => self.eval_super_call(*method, args, fenv, env),
            RExpr::New {
                resolved_type,
                args,
            } => self.eval_new_expr(resolved_type, args, fenv, env),
            RExpr::ArrayLit(items) => {
                let root_mark = self.active_roots.len();
                let res = (|| -> Result<Val, VmExecError> {
                    let mut vals = Vec::with_capacity(items.len());
                    for item in items {
                        let v = self.eval_expr(item, fenv, env)?;
                        self.pin_val(v);
                        vals.push(v);
                    }
                    let oid = self.alloc_obj(HeapObject::Array {
                        elem_type: String::new(),
                        items: vals,
                    })?;
                    Ok(Val::Obj(oid))
                })();
                self.active_roots.truncate(root_mark);
                res
            }
            RExpr::Unary { op, expr } => {
                let v = self.eval_expr(expr, fenv, env)?;
                Ok(match op {
                    UnOp::Neg => match v {
                        Val::Int(i) => Val::Int(i.wrapping_neg()),
                        Val::Float(f) => Val::Float(-f),
                        Val::Vec3([x, y, z]) => Val::Vec3([-x, -y, -z]),
                        _ => Val::Int(0),
                    },
                    UnOp::Pos => v,
                    UnOp::Not => Val::Bool(!self.val_is_truthy(v, env.interner)),
                    UnOp::BitNot => Val::Int(!v.as_i64()),
                })
            }
            RExpr::Binary { op, lhs, rhs } => {
                self.bump_step(&mut env.steps_used)?;
                // Short-circuit logical operators!
                if matches!(op, BinOp::LogicalAnd) {
                    let lv = self.eval_expr(lhs, fenv, env)?;
                    if !self.val_is_truthy(lv, env.interner) {
                        return Ok(Val::Bool(false));
                    }
                    let rv = self.eval_expr(rhs, fenv, env)?;
                    return Ok(Val::Bool(self.val_is_truthy(rv, env.interner)));
                }
                if matches!(op, BinOp::LogicalOr) {
                    let lv = self.eval_expr(lhs, fenv, env)?;
                    if self.val_is_truthy(lv, env.interner) {
                        return Ok(Val::Bool(true));
                    }
                    let rv = self.eval_expr(rhs, fenv, env)?;
                    return Ok(Val::Bool(self.val_is_truthy(rv, env.interner)));
                }
                let root_mark = self.active_roots.len();
                let res = (|| -> Result<Val, VmExecError> {
                    let lv = self.eval_expr(lhs, fenv, env)?;
                    self.pin_val(lv);
                    let rv = self.eval_expr(rhs, fenv, env)?;
                    self.pin_val(rv);
                    Ok(self.eval_binary_op(*op, lv, rv, env.interner, env.program))
                })();
                self.active_roots.truncate(root_mark);
                res
            }
            RExpr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                let c = self.eval_expr(cond, fenv, env)?;
                if self.val_is_truthy(c, env.interner) {
                    self.eval_expr(then_expr, fenv, env)
                } else {
                    self.eval_expr(else_expr, fenv, env)
                }
            }
            RExpr::Assign { op, target, value } => {
                // Ultra-fast path for direct local assignment (`x = expr` / `x += expr`)
                if let RExpr::Local(slot) = target.as_ref() {
                    let rhs = self.eval_expr(value, fenv, env)?;
                    let coerce = fenv
                        .local_coerce_kinds
                        .get(usize::from(*slot))
                        .copied()
                        .unwrap_or(TypeCoerceKind::None);
                    let final_val = if *op == AssignOp::Assign {
                        self.coerce_for_kind(rhs, coerce, env.interner, env.program.empty_str_id)
                    } else {
                        let cur = self.get_local(fenv.local_base, *slot);
                        let computed = self.eval_binary_op(
                            assign_to_bin_op(*op),
                            cur,
                            rhs,
                            env.interner,
                            env.program,
                        );
                        self.coerce_for_kind(
                            computed,
                            coerce,
                            env.interner,
                            env.program.empty_str_id,
                        )
                    };
                    self.set_local(fenv.local_base, *slot, final_val);
                    return Ok(final_val);
                }
                let root_mark = self.active_roots.len();
                let res = (|| -> Result<Val, VmExecError> {
                    let lv = self.resolve_lvalue(target, fenv, env)?;
                    if let Some(ref lval) = lv {
                        self.pin_lvalue(lval);
                    }
                    let rhs = self.eval_expr(value, fenv, env)?;
                    let target_coerce =
                        infer_expr_type(target, fenv.local_types, fenv.frame, env.program)
                            .map(TypeCoerceKind::from_type_name)
                            .unwrap_or(TypeCoerceKind::None);
                    let final_val = if *op == AssignOp::Assign {
                        self.coerce_for_kind(
                            rhs,
                            target_coerce,
                            env.interner,
                            env.program.empty_str_id,
                        )
                    } else {
                        let cur = lv
                            .as_ref()
                            .map(|l| self.read_lvalue(l, fenv.local_base, env.interner))
                            .unwrap_or(Val::Int(0));
                        let computed = self.eval_binary_op(
                            assign_to_bin_op(*op),
                            cur,
                            rhs,
                            env.interner,
                            env.program,
                        );
                        self.coerce_for_kind(
                            computed,
                            target_coerce,
                            env.interner,
                            env.program.empty_str_id,
                        )
                    };
                    if let Some(lval) = lv {
                        self.write_lvalue(&lval, final_val, fenv.local_base, env.interner);
                    }
                    Ok(final_val)
                })();
                self.active_roots.truncate(root_mark);
                res
            }
            RExpr::PrefixUpdate { op, target } => {
                let delta = if *op == UpdateOp::Inc { 1 } else { -1 };
                if let RExpr::Local(slot) = target.as_ref() {
                    let cur = self.get_local(fenv.local_base, *slot);
                    let next = match cur {
                        Val::Float(f) => Val::Float(f + delta as f64),
                        other => Val::Int(other.as_i64().wrapping_add(delta)),
                    };
                    self.set_local(fenv.local_base, *slot, next);
                    return Ok(next);
                }
                let lv = self.resolve_lvalue(target, fenv, env)?;
                let cur = lv
                    .as_ref()
                    .map(|l| self.read_lvalue(l, fenv.local_base, env.interner))
                    .unwrap_or(Val::Int(0));
                let next = match cur {
                    Val::Float(f) => Val::Float(f + delta as f64),
                    other => Val::Int(other.as_i64().wrapping_add(delta)),
                };
                if let Some(lval) = lv {
                    self.write_lvalue(&lval, next, fenv.local_base, env.interner);
                }
                Ok(next)
            }
            RExpr::PostfixUpdate { op, target } => {
                let delta = if *op == UpdateOp::Inc { 1 } else { -1 };
                if let RExpr::Local(slot) = target.as_ref() {
                    let cur = self.get_local(fenv.local_base, *slot);
                    let next = match cur {
                        Val::Float(f) => Val::Float(f + delta as f64),
                        other => Val::Int(other.as_i64().wrapping_add(delta)),
                    };
                    self.set_local(fenv.local_base, *slot, next);
                    return Ok(cur);
                }
                let lv = self.resolve_lvalue(target, fenv, env)?;
                let cur = lv
                    .as_ref()
                    .map(|l| self.read_lvalue(l, fenv.local_base, env.interner))
                    .unwrap_or(Val::Int(0));
                let next = match cur {
                    Val::Float(f) => Val::Float(f + delta as f64),
                    other => Val::Int(other.as_i64().wrapping_add(delta)),
                };
                if let Some(lval) = lv {
                    self.write_lvalue(&lval, next, fenv.local_base, env.interner);
                }
                Ok(cur)
            }
            RExpr::Member { object, member } | RExpr::Scoped { base: object, member } => {
                // Check scoped enum `EnumName.Variant` or `EnumName::Variant` first (zero alloc!)
                if let RExpr::Name(base_id) = object.as_ref() {
                    if let Some(&ev) = env.program.scoped_enums.get(&(*base_id, *member)) {
                        return Ok(Val::Int(ev));
                    }
                    // CF::RPCManager namespace compatibility
                    if env.program.cf_str_id == Some(*base_id)
                        && env.program.rpc_manager_str_id == Some(*member)
                    {
                        return Ok(Val::Builtin(BuiltinRef::RpcManager));
                    }
                }
                let obj_val = self.eval_expr(object, fenv, env)?;
                self.read_member(obj_val, *member, env.program)
            }
            RExpr::Index { object, index } => {
                let root_mark = self.active_roots.len();
                let res = (|| -> Result<Val, VmExecError> {
                    let obj_val = self.eval_expr(object, fenv, env)?;
                    self.pin_val(obj_val);
                    let idx_val = self.eval_expr(index, fenv, env)?;
                    Ok(self.read_index(obj_val, idx_val, env.interner))
                })();
                self.active_roots.truncate(root_mark);
                res
            }
            RExpr::Delete(inner) => {
                self.eval_delete(inner, fenv, env)?;
                Ok(Val::Null)
            }
            RExpr::Cast {
                resolved_type,
                coerce_kind,
                expr,
            } => {
                let v = self.eval_expr(expr, fenv, env)?;
                match coerce_kind {
                    TypeCoerceKind::Int => Ok(Val::Int(match v {
                        Val::StaticStr(id) => {
                            env.interner.get(id).trim().parse::<i64>().unwrap_or(0)
                        }
                        Val::DynStr(idx) => self
                            .get_dyn_str(idx)
                            .and_then(|s| s.trim().parse::<i64>().ok())
                            .unwrap_or(0),
                        other => other.as_i64(),
                    })),
                    TypeCoerceKind::Float => Ok(Val::Float(match v {
                        Val::StaticStr(id) => {
                            env.interner.get(id).trim().parse::<f64>().unwrap_or(0.0)
                        }
                        Val::DynStr(idx) => self
                            .get_dyn_str(idx)
                            .and_then(|s| s.trim().parse::<f64>().ok())
                            .unwrap_or(0.0),
                        other => other.as_f64(),
                    })),
                    TypeCoerceKind::Bool => Ok(Val::Bool(self.val_is_truthy(v, env.interner))),
                    TypeCoerceKind::String => {
                        let s = self.val_to_string(v, env.interner, env.program);
                        Ok(self.push_dyn_str(s))
                    }
                    TypeCoerceKind::Vector => Ok(Val::Vec3(
                        self.val_to_vec3(v, env.interner).unwrap_or([0.0, 0.0, 0.0]),
                    )),
                    TypeCoerceKind::None | TypeCoerceKind::Void => {
                        if v == Val::Null {
                            return Ok(Val::Null);
                        }
                        if let (Some(src_cid), Some(tgt_cid)) = (
                            self.val_runtime_class(v, env.program),
                            env.program.lookup_class(&resolved_type.name),
                        ) {
                            if env.program.is_subclass_of(src_cid, tgt_cid) {
                                Ok(v)
                            } else {
                                Ok(Val::Null)
                            }
                        } else {
                            Ok(v)
                        }
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn eval_arg_fast<'a>(
        &mut self,
        a: &RExpr,
        pin_locals: bool,
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Val, VmExecError> {
        match a {
            RExpr::Int(i) => Ok(Val::Int(*i)),
            RExpr::Float(f) => Ok(Val::Float(*f)),
            RExpr::Bool(b) => Ok(Val::Bool(*b)),
            RExpr::Str(id) => Ok(Val::StaticStr(*id)),
            RExpr::Null => Ok(Val::Null),
            RExpr::VecLit(v) => Ok(Val::Vec3(*v)),
            RExpr::Local(slot) => {
                let v = self.get_local(fenv.local_base, *slot);
                if pin_locals {
                    self.pin_val(v);
                }
                Ok(v)
            }
            RExpr::This | RExpr::Super => {
                let v = fenv.frame.this_val;
                if pin_locals {
                    self.pin_val(v);
                }
                Ok(v)
            }
            _ => {
                let v = self.eval_expr(a, fenv, env)?;
                self.pin_val(v);
                Ok(v)
            }
        }
    }

    fn eval_super_call<'a>(
        &mut self,
        method: StrId,
        args: &[RExpr],
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Val, VmExecError> {
        self.bump_step(&mut env.steps_used)?;
        let program = env.program;

        // Ultra-fast 0-arg `super.SameMethod()` path (e.g. `super.OnInit()`) — zero arg buffer, zero hashing!
        if args.is_empty() && Some(method) == fenv.frame.active_method {
            let Some(chain_cls) = fenv.frame.active_chain_class.or(fenv.frame.this_class) else {
                return Ok(Val::Null);
            };
            if fenv.frame.active_layer_pos > 0 {
                let next_pos = fenv.frame.active_layer_pos - 1;
                let fid = fenv.frame.active_chain[next_pos];
                return self.exec_func_inner(
                    fid,
                    &[],
                    &[],
                    Some(fenv.local_base),
                    fenv.frame.this_val,
                    fenv.frame.this_class,
                    Some(chain_cls),
                    fenv.frame.active_chain,
                    Some(method),
                    next_pos,
                    fenv.depth + 1,
                    env,
                );
            }
            let mkind = program.method_builtin(method);
            if mkind == MethodBuiltinKind::None
                && !matches!(fenv.frame.this_val, Val::Builtin(BuiltinRef::CeApi))
            {
                return Ok(Val::Null);
            }
            if let Some(v) = stdlib::eval_method_builtin(
                self,
                fenv.frame.this_val,
                None,
                method,
                mkind,
                &[],
                &[],
                &[],
                false,
                fenv,
                program,
                env.interner,
                env.ctx,
            )? {
                return Ok(v);
            }
            return Ok(Val::Null);
        }

        let need_lvals = !args.is_empty() && (program.str_flags(method) & STR_FLAG_MAY_NEED_LVALS) != 0;
        let root_mark = self.active_roots.len();
        let mut lvals = if need_lvals {
            let mut v = self.lvals_pool.pop().unwrap_or_default();
            v.clear();
            Some(v)
        } else {
            None
        };

        let res = (|| -> Result<Val, VmExecError> {
            let mut inline_buf = [Val::Null; 8];
            let mut heap_vals = Vec::new();
            let arg_vals: &[Val] = if args.is_empty() {
                &[]
            } else if let Some(ref mut lv_vec) = lvals {
                heap_vals.reserve(args.len());
                self.eval_call_args_with_lvals(args, &mut heap_vals, lv_vec, fenv, env)?;
                &heap_vals
            } else if args.len() <= 8 {
                let pin_locals = args.len() > 1;
                for (i, a) in args.iter().enumerate() {
                    inline_buf[i] = self.eval_arg_fast(a, pin_locals, fenv, env)?;
                }
                &inline_buf[..args.len()]
            } else {
                heap_vals.reserve(args.len());
                for a in args {
                    heap_vals.push(self.eval_arg_fast(a, true, fenv, env)?);
                }
                &heap_vals
            };
            let arg_lvals: &[Option<LValue>] = lvals.as_deref().unwrap_or(&[]);

            let Some(chain_cls) = fenv.frame.active_chain_class.or(fenv.frame.this_class) else {
                return Ok(Val::Null);
            };
            if Some(method) == fenv.frame.active_method {
                if fenv.frame.active_layer_pos > 0 {
                    let next_pos = fenv.frame.active_layer_pos - 1;
                    let fid = fenv.frame.active_chain[next_pos];
                    return self.exec_func_inner(
                        fid,
                        arg_vals,
                        arg_lvals,
                        Some(fenv.local_base),
                        fenv.frame.this_val,
                        fenv.frame.this_class,
                        Some(chain_cls),
                        fenv.frame.active_chain,
                        Some(method),
                        next_pos,
                        fenv.depth + 1,
                        env,
                    );
                }
                let mkind = program.method_builtin(method);
                if (mkind != MethodBuiltinKind::None
                    || matches!(fenv.frame.this_val, Val::Builtin(BuiltinRef::CeApi)))
                    && let Some(v) = stdlib::eval_method_builtin(
                        self,
                        fenv.frame.this_val,
                        None,
                        method,
                        mkind,
                        arg_vals,
                        arg_lvals,
                        args,
                        false,
                        fenv,
                        program,
                        env.interner,
                        env.ctx,
                    )?
                {
                    return Ok(v);
                }
                return Ok(Val::Null);
            }
            // `super.OtherMethod(...)` -> dispatch to defining class's base chain
            let base_cls = fenv
                .frame
                .defining_class
                .or(fenv.frame.this_class)
                .and_then(|c| program.classes[c.0 as usize].base);
            if let Some(bc) = base_cls {
                let bchain = program.resolve_method_chain(bc, method);
                if let Some(&fid) = bchain.last() {
                    return self.exec_func_inner(
                        fid,
                        arg_vals,
                        arg_lvals,
                        Some(fenv.local_base),
                        fenv.frame.this_val,
                        fenv.frame.this_class,
                        Some(bc),
                        bchain,
                        Some(method),
                        bchain.len() - 1,
                        fenv.depth + 1,
                        env,
                    );
                }
            }
            Ok(Val::Null)
        })();

        if let Some(mut lv_vec) = lvals {
            lv_vec.clear();
            self.lvals_pool.push(lv_vec);
        }
        self.active_roots.truncate(root_mark);
        res
    }

    fn eval_method_call<'a>(
        &mut self,
        object: &RExpr,
        method: StrId,
        args: &[RExpr],
        is_stmt_expr: bool,
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Val, VmExecError> {
        self.bump_step(&mut env.steps_used)?;
        let program = env.program;
        let flags = program.str_flags(method);
        let mkind = program.method_builtin(method);

        let recv_lvalue = if is_stmt_expr && (flags & STR_FLAG_MUTATES_RECV) != 0 {
            self.resolve_lvalue(object, fenv, env)?
        } else {
            None
        };

        // Fast zero-arg builtin singleton path (e.g. `GetGame().GetWorld()`, `player.GetInventory()`)
        if recv_lvalue.is_none() && args.is_empty() {
            let receiver = self.eval_expr(object, fenv, env)?;
            if let Val::Builtin(b) = receiver {
                match (b, mkind) {
                    (BuiltinRef::Game, MethodBuiltinKind::GetWorld) => {
                        return Ok(Val::Builtin(BuiltinRef::World));
                    }
                    (BuiltinRef::HookPlayer, MethodBuiltinKind::GetInventory) => {
                        return Ok(Val::Builtin(BuiltinRef::Inventory(None)));
                    }
                    (BuiltinRef::Game, MethodBuiltinKind::GetCallQueue) => {
                        return Ok(Val::Builtin(BuiltinRef::CallQueue));
                    }
                    (BuiltinRef::Game, MethodBuiltinKind::GetMission) => {
                        return Ok(self.mission_instance.map(Val::Obj).unwrap_or(Val::Null));
                    }
                    (
                        BuiltinRef::Game,
                        MethodBuiltinKind::IsServer
                        | MethodBuiltinKind::IsDedicatedServer
                        | MethodBuiltinKind::IsMultiplayer,
                    ) => return Ok(Val::Bool(true)),
                    _ => {}
                }
                let root_mark = self.active_roots.len();
                self.pin_val(receiver);
                let res = stdlib::eval_method_builtin(
                    self,
                    receiver,
                    None,
                    method,
                    mkind,
                    &[],
                    &[],
                    &[],
                    is_stmt_expr,
                    fenv,
                    program,
                    env.interner,
                    env.ctx,
                );
                self.active_roots.truncate(root_mark);
                return Ok(res?.unwrap_or(Val::Null));
            }
            return self.dispatch_method_call_with_args(
                receiver,
                None,
                method,
                mkind,
                flags,
                &[],
                &[],
                &[],
                is_stmt_expr,
                fenv,
                env,
            );
        }

        let need_lvals = !args.is_empty() && (flags & STR_FLAG_MAY_NEED_LVALS) != 0;

        // Fast 1-arg path (e.g. `CreateInInventory("Apple")`, `Insert(x)`, `Get(i)`) without 128B buffer zeroing
        if recv_lvalue.is_none() && !need_lvals && args.len() == 1 {
            let root_mark = self.active_roots.len();
            let res = (|| -> Result<Val, VmExecError> {
                let receiver = self.eval_expr(object, fenv, env)?;
                self.pin_val(receiver);
                let arg0 = self.eval_arg_fast(&args[0], false, fenv, env)?;
                let arg_slice = [arg0];
                self.dispatch_method_call_with_args(
                    receiver,
                    None,
                    method,
                    mkind,
                    flags,
                    &arg_slice,
                    &[],
                    args,
                    is_stmt_expr,
                    fenv,
                    env,
                )
            })();
            if self.active_roots.len() > root_mark {
                self.active_roots.truncate(root_mark);
            }
            return res;
        }

        let root_mark = self.active_roots.len();
        if let Some(ref lv) = recv_lvalue {
            self.pin_lvalue(lv);
        }
        let mut lvals = if need_lvals {
            let mut v = self.lvals_pool.pop().unwrap_or_default();
            v.clear();
            Some(v)
        } else {
            None
        };

        let res = (|| -> Result<Val, VmExecError> {
            let receiver = self.eval_expr(object, fenv, env)?;
            self.pin_val(receiver);

            let mut inline_buf = [Val::Null; 8];
            let mut heap_vals = Vec::new();
            let arg_vals: &[Val] = if args.is_empty() {
                &[]
            } else if let Some(ref mut lv_vec) = lvals {
                heap_vals.reserve(args.len());
                self.eval_call_args_with_lvals(args, &mut heap_vals, lv_vec, fenv, env)?;
                &heap_vals
            } else if args.len() <= 8 {
                let pin_locals = args.len() > 1;
                for (i, a) in args.iter().enumerate() {
                    inline_buf[i] = self.eval_arg_fast(a, pin_locals, fenv, env)?;
                }
                &inline_buf[..args.len()]
            } else {
                heap_vals.reserve(args.len());
                for a in args {
                    heap_vals.push(self.eval_arg_fast(a, true, fenv, env)?);
                }
                &heap_vals
            };
            let arg_lvals: &[Option<LValue>] = lvals.as_deref().unwrap_or(&[]);

            self.dispatch_method_call_with_args(
                receiver,
                recv_lvalue.as_ref(),
                method,
                mkind,
                flags,
                arg_vals,
                arg_lvals,
                args,
                is_stmt_expr,
                fenv,
                env,
            )
        })();

        if let Some(mut lv_vec) = lvals {
            lv_vec.clear();
            self.lvals_pool.push(lv_vec);
        }
        if self.active_roots.len() > root_mark {
            self.active_roots.truncate(root_mark);
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn dispatch_method_call_with_args<'a>(
        &mut self,
        receiver: Val,
        recv_lvalue: Option<&LValue>,
        method: StrId,
        mkind: MethodBuiltinKind,
        flags: u8,
        arg_vals: &[Val],
        arg_lvals: &[Option<LValue>],
        arg_exprs: &[RExpr],
        is_stmt_expr: bool,
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Val, VmExecError> {
        let program = env.program;

        match receiver {
            // 1. Built-in singleton / handle -> straight to stdlib (never ClassType or Obj script method)
            Val::Builtin(_) | Val::StaticStr(_) | Val::DynStr(_) | Val::Vec3(_)
            | Val::Int(_) | Val::Float(_) | Val::Bool(_) => {
                if let Some(v) = stdlib::eval_method_builtin(
                    self,
                    receiver,
                    recv_lvalue,
                    method,
                    mkind,
                    arg_vals,
                    arg_lvals,
                    arg_exprs,
                    is_stmt_expr,
                    fenv,
                    program,
                    env.interner,
                    env.ctx,
                )? {
                    return Ok(v);
                }
                Ok(Val::Null)
            }
            // 2. Static method call on a ClassType (`MyClass.StaticMethod(...)` or `PlayerBase.CastTo(...)`)
            Val::ClassType(cid) => {
                if mkind == MethodBuiltinKind::Spawn {
                    let saved_layers = env.layers_run;
                    let oid = self.instantiate_class_inner(cid, arg_vals, fenv.depth + 1, env);
                    env.layers_run = saved_layers;
                    return Ok(Val::Obj(oid?));
                }
                if matches!(
                    mkind,
                    MethodBuiltinKind::CastTo
                        | MethodBuiltinKind::Cast
                        | MethodBuiltinKind::IsInherited
                        | MethodBuiltinKind::ToString
                ) && let Some(v) = stdlib::eval_method_builtin(
                    self,
                    receiver,
                    recv_lvalue,
                    method,
                    mkind,
                    arg_vals,
                    arg_lvals,
                    arg_exprs,
                    is_stmt_expr,
                    fenv,
                    program,
                    env.interner,
                    env.ctx,
                )? {
                    return Ok(v);
                }
                if (flags & STR_FLAG_ANY_METHOD) != 0 {
                    let chain = program.resolve_method_chain(cid, method);
                    if let Some(&fid) = chain.last() {
                        let saved_layers = env.layers_run;
                        let res = self.exec_func_inner(
                            fid,
                            arg_vals,
                            arg_lvals,
                            Some(fenv.local_base),
                            Val::Null,
                            Some(cid),
                            Some(cid),
                            chain,
                            Some(method),
                            chain.len() - 1,
                            fenv.depth + 1,
                            env,
                        );
                        env.layers_run = saved_layers;
                        return res;
                    }
                }
                Ok(Val::Null)
            }
            // 3. Dynamic script method dispatch on heap instance or modded GameEntity, then stdlib fallback
            Val::Obj(oid) => {
                if (flags & STR_FLAG_ANY_METHOD) != 0
                    && let Some(rcid) = self.val_runtime_class(Val::Obj(oid), program)
                {
                    let chain = program.resolve_method_chain(rcid, method);
                    if let Some(&fid) = chain.last()
                        && program.functions[fid.0 as usize].body.is_some()
                    {
                        let saved_layers = env.layers_run;
                        let res = self.exec_func_inner(
                            fid,
                            arg_vals,
                            arg_lvals,
                            Some(fenv.local_base),
                            receiver,
                            Some(rcid),
                            Some(rcid),
                            chain,
                            Some(method),
                            chain.len() - 1,
                            fenv.depth + 1,
                            env,
                        );
                        env.layers_run = saved_layers;
                        return res;
                    }
                }
                if mkind != MethodBuiltinKind::None
                    && let Some(v) = stdlib::eval_method_builtin(
                        self,
                        receiver,
                        recv_lvalue,
                        method,
                        mkind,
                        arg_vals,
                        arg_lvals,
                        arg_exprs,
                        is_stmt_expr,
                        fenv,
                        program,
                        env.interner,
                        env.ctx,
                    )?
                {
                    return Ok(v);
                }
                Ok(Val::Null)
            }
            Val::Null => Ok(Val::Null),
        }
    }

    fn eval_free_call<'a>(
        &mut self,
        callee: &RExpr,
        args: &[RExpr],
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Val, VmExecError> {
        self.bump_step(&mut env.steps_used)?;
        let program = env.program;

        if let RExpr::Name(name_id) = callee {
            let flags = program.str_flags(*name_id);

            // Ultra-fast 0-arg global engine singleton path (`GetGame()`, `GetRPCManager()`, `GetHive()`, `GetCEApi()`)
            if args.is_empty() && (flags & (STR_FLAG_ANY_METHOD | STR_FLAG_ANY_GLOBAL_FN)) == 0 {
                match program.global_builtin(*name_id) {
                    GlobalBuiltinKind::GetGame => return Ok(Val::Builtin(BuiltinRef::Game)),
                    GlobalBuiltinKind::GetRpcManager => {
                        return Ok(Val::Builtin(BuiltinRef::RpcManager));
                    }
                    GlobalBuiltinKind::GetHive => return Ok(Val::Builtin(BuiltinRef::Hive)),
                    GlobalBuiltinKind::GetCeApi => return Ok(Val::Builtin(BuiltinRef::CeApi)),
                    _ => {}
                }
            }

            let need_lvals = !args.is_empty() && (flags & STR_FLAG_MAY_NEED_LVALS) != 0;
            let root_mark = self.active_roots.len();
            let mut lvals = if need_lvals {
                let mut v = self.lvals_pool.pop().unwrap_or_default();
                v.clear();
                Some(v)
            } else {
                None
            };

            let res = (|| -> Result<Val, VmExecError> {
                let mut inline_buf = [Val::Null; 8];
                let mut heap_vals = Vec::new();
                let arg_vals: &[Val] = if args.is_empty() {
                    &[]
                } else if let Some(ref mut lv_vec) = lvals {
                    heap_vals.reserve(args.len());
                    self.eval_call_args_with_lvals(args, &mut heap_vals, lv_vec, fenv, env)?;
                    &heap_vals
                } else if args.len() <= 8 {
                    let pin_locals = args.len() > 1;
                    for (i, a) in args.iter().enumerate() {
                        inline_buf[i] = self.eval_arg_fast(a, pin_locals, fenv, env)?;
                    }
                    &inline_buf[..args.len()]
                } else {
                    heap_vals.reserve(args.len());
                    for a in args {
                        heap_vals.push(self.eval_arg_fast(a, true, fenv, env)?);
                    }
                    &heap_vals
                };
                let arg_lvals: &[Option<LValue>] = lvals.as_deref().unwrap_or(&[]);

                // 1. Method on current `this` class
                if (flags & STR_FLAG_ANY_METHOD) != 0
                    && let Some(tcid) = fenv.frame.this_class
                {
                    let chain = program.resolve_method_chain(tcid, *name_id);
                    if let Some(&fid) = chain.last()
                        && program.functions[fid.0 as usize].body.is_some()
                    {
                        let saved_layers = env.layers_run;
                        let r = self.exec_func_inner(
                            fid,
                            arg_vals,
                            arg_lvals,
                            Some(fenv.local_base),
                            fenv.frame.this_val,
                            Some(tcid),
                            Some(tcid),
                            chain,
                            Some(*name_id),
                            chain.len() - 1,
                            fenv.depth + 1,
                            env,
                        );
                        env.layers_run = saved_layers;
                        return r;
                    }
                }
                // 2. Global script function
                if (flags & STR_FLAG_ANY_GLOBAL_FN) != 0
                    && let Some(gchain) = program.global_functions.get(name_id)
                    && let Some(&fid) = gchain.last()
                    && program.functions[fid.0 as usize].body.is_some()
                {
                    let saved_layers = env.layers_run;
                    let r = self.exec_func_inner(
                        fid,
                        arg_vals,
                        arg_lvals,
                        Some(fenv.local_base),
                        Val::Null,
                        None,
                        None,
                        &[],
                        Some(*name_id),
                        gchain.len() - 1,
                        fenv.depth + 1,
                        env,
                    );
                    env.layers_run = saved_layers;
                    return r;
                }
                // 3. Global stdlib / engine builtin function
                let gkind = program.global_builtin(*name_id);
                if gkind != GlobalBuiltinKind::None
                    && let Some(v) = stdlib::eval_global_builtin(
                        self,
                        gkind,
                        arg_vals,
                        arg_lvals,
                        args,
                        fenv,
                        program,
                        env.interner,
                        env.ctx,
                    )?
                {
                    return Ok(v);
                }
                // 4. Builtin method on implicit `this`
                if fenv.frame.this_val != Val::Null {
                    let mkind = program.method_builtin(*name_id);
                    if (mkind != MethodBuiltinKind::None
                        || matches!(fenv.frame.this_val, Val::Builtin(BuiltinRef::CeApi)))
                        && let Some(v) = stdlib::eval_method_builtin(
                            self,
                            fenv.frame.this_val,
                            None,
                            *name_id,
                            mkind,
                            arg_vals,
                            arg_lvals,
                            args,
                            false,
                            fenv,
                            program,
                            env.interner,
                            env.ctx,
                        )?
                    {
                        return Ok(v);
                    }
                }
                // 5. Proto / native / unknown stub -> return safe default
                if (flags & STR_FLAG_ANY_GLOBAL_FN) != 0
                    && let Some(gchain) = program.global_functions.get(name_id)
                    && let Some(&fid) = gchain.last()
                {
                    return Ok(program.functions[fid.0 as usize].default_ret_val);
                }
                Ok(Val::Null)
            })();

            if let Some(mut lv_vec) = lvals {
                lv_vec.clear();
                self.lvals_pool.push(lv_vec);
            }
            self.active_roots.truncate(root_mark);
            return res;
        }

        // Indirect call via FuncRef value
        let root_mark = self.active_roots.len();
        let mut lv_vec = self.lvals_pool.pop().unwrap_or_default();
        lv_vec.clear();
        let res = (|| -> Result<Val, VmExecError> {
            let mut arg_vals = Vec::with_capacity(args.len());
            self.eval_call_args_with_lvals(args, &mut arg_vals, &mut lv_vec, fenv, env)?;
            let callee_val = self.eval_expr(callee, fenv, env)?;
            self.pin_val(callee_val);
            if let Val::Obj(oid) = callee_val
                && let Some(Some(HeapObject::FuncRef {
                    target,
                    class_id,
                    method_name,
                })) = self.heap.get(oid.0 as usize)
            {
                let (target, class_id, method_name) = (*target, *class_id, *method_name);
                if let Some(cid) = class_id {
                    let chain = program.resolve_method_chain(cid, method_name);
                    if let Some(&fid) = chain.last() {
                        let saved_layers = env.layers_run;
                        let r = self.exec_func_inner(
                            fid,
                            &arg_vals,
                            &lv_vec,
                            Some(fenv.local_base),
                            target.map(Val::Obj).unwrap_or(Val::Null),
                            Some(cid),
                            Some(cid),
                            chain,
                            Some(method_name),
                            chain.len() - 1,
                            fenv.depth + 1,
                            env,
                        );
                        env.layers_run = saved_layers;
                        return r;
                    }
                } else if let Some(gchain) = program.global_functions.get(&method_name)
                    && let Some(&fid) = gchain.last()
                {
                    let saved_layers = env.layers_run;
                    let r = self.exec_func_inner(
                        fid,
                        &arg_vals,
                        &lv_vec,
                        Some(fenv.local_base),
                        Val::Null,
                        None,
                        None,
                        &[],
                        Some(method_name),
                        gchain.len() - 1,
                        fenv.depth + 1,
                        env,
                    );
                    env.layers_run = saved_layers;
                    return r;
                }
            }
            Ok(Val::Null)
        })();
        lv_vec.clear();
        self.lvals_pool.push(lv_vec);
        self.active_roots.truncate(root_mark);
        res
    }

    fn eval_new_expr<'a>(
        &mut self,
        resolved_type: &TypeRef,
        args: &[RExpr],
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Val, VmExecError> {
        self.bump_step(&mut env.steps_used)?;
        let program = env.program;
        let root_mark = self.active_roots.len();
        let res = (|| -> Result<Val, VmExecError> {
            let mut inline_buf = [Val::Null; 8];
            let mut heap_vals = Vec::new();
            let arg_vals: &[Val] = if args.is_empty() {
                &[]
            } else if args.len() <= 8 {
                let pin_locals = args.len() > 1;
                for (i, a) in args.iter().enumerate() {
                    inline_buf[i] = self.eval_arg_fast(a, pin_locals, fenv, env)?;
                }
                &inline_buf[..args.len()]
            } else {
                heap_vals.reserve(args.len());
                for a in args {
                    heap_vals.push(self.eval_arg_fast(a, true, fenv, env)?);
                }
                &heap_vals
            };
            match resolved_type.name.as_str() {
                "array" => {
                    let elem_type = resolved_type
                        .type_args
                        .first()
                        .map(|t| t.name.clone())
                        .unwrap_or_default();
                    let oid = self.alloc_obj(HeapObject::Array {
                        elem_type,
                        items: Vec::new(),
                    })?;
                    Ok(Val::Obj(oid))
                }
                "map" => {
                    let key_type = resolved_type
                        .type_args
                        .first()
                        .map(|t| t.name.clone())
                        .unwrap_or_default();
                    let val_type = resolved_type
                        .type_args
                        .get(1)
                        .map(|t| t.name.clone())
                        .unwrap_or_default();
                    let oid = self.alloc_obj(HeapObject::Map {
                        key_type,
                        val_type,
                        entries: Vec::new(),
                    })?;
                    Ok(Val::Obj(oid))
                }
                "set" => {
                    let elem_type = resolved_type
                        .type_args
                        .first()
                        .map(|t| t.name.clone())
                        .unwrap_or_default();
                    let oid = self.alloc_obj(HeapObject::Set {
                        elem_type,
                        items: Vec::new(),
                    })?;
                    Ok(Val::Obj(oid))
                }
                "Param1" | "Param2" | "Param3" | "Param4" => {
                    let arity: u8 = match resolved_type.name.as_str() {
                        "Param1" => 1,
                        "Param2" => 2,
                        "Param3" => 3,
                        _ => 4,
                    };
                    let mut values = [Val::Null; 4];
                    for (i, slot) in values.iter_mut().enumerate().take(usize::from(arity)) {
                        if let Some(&a) = arg_vals.get(i) {
                            *slot = a;
                        } else if let Some(ta) = resolved_type.type_args.get(i) {
                            *slot = default_val_for_type(&ta.name, env.interner);
                        }
                    }
                    let oid = self.alloc_obj(HeapObject::Param { arity, values })?;
                    Ok(Val::Obj(oid))
                }
                other => {
                    if let Some(cid) = program.lookup_class(other) {
                        let saved_layers = env.layers_run;
                        let oid =
                            self.instantiate_class_inner(cid, arg_vals, fenv.depth + 1, env);
                        env.layers_run = saved_layers;
                        Ok(Val::Obj(oid?))
                    } else {
                        Ok(Val::Null)
                    }
                }
            }
        })();
        self.active_roots.truncate(root_mark);
        res
    }

    fn eval_call_args_with_lvals<'a>(
        &mut self,
        args: &[RExpr],
        vals: &mut Vec<Val>,
        lvals: &mut Vec<Option<LValue>>,
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<(), VmExecError> {
        let program = env.program;
        for a in args {
            match a {
                RExpr::Index { object, index } => {
                    let target = self.eval_expr(object, fenv, env)?;
                    self.pin_val(target);
                    let idx_val = self.eval_expr(index, fenv, env)?;
                    self.pin_val(idx_val);
                    let v = self.read_index(target, idx_val, env.interner);
                    self.pin_val(v);
                    vals.push(v);
                    lvals.push(Some(LValue::Index {
                        target,
                        index: idx_val,
                    }));
                }
                RExpr::Member { object, member } => {
                    if let RExpr::Name(base_id) = object.as_ref()
                        && let Some(&ev) = program.scoped_enums.get(&(*base_id, *member))
                    {
                        vals.push(Val::Int(ev));
                        lvals.push(None);
                        continue;
                    }
                    let recv = self.eval_expr(object, fenv, env)?;
                    self.pin_val(recv);
                    let lv = self.member_lvalue(recv, *member, program);
                    let v = self.read_member(recv, *member, program)?;
                    self.pin_val(v);
                    vals.push(v);
                    lvals.push(lv);
                }
                other => {
                    let lv = self.resolve_lvalue_if_simple(
                        other,
                        fenv.local_base,
                        fenv.frame,
                        program,
                    );
                    let v = self.eval_expr(other, fenv, env)?;
                    self.pin_val(v);
                    if let Some(ref lval) = lv {
                        self.pin_lvalue(lval);
                    }
                    vals.push(v);
                    lvals.push(lv);
                }
            }
        }
        Ok(())
    }

    fn eval_name(
        &mut self,
        name_id: StrId,
        frame: CallFrameContext<'_>,
        program: &RuntimeProgram,
    ) -> Result<Val, VmExecError> {
        // 1. Instance field on `this`
        if let (Val::Obj(oid), Some(tcid)) = (frame.this_val, frame.this_class)
            && let Some(&fidx) = program.classes[tcid.0 as usize].field_index.get(&name_id)
        {
            return Ok(self.read_instance_field(oid, fidx));
        }
        // 2. Static field on `this` class or base classes
        if let Some(tcid) = frame.this_class
            && let Some(slot) = program.find_static_field(tcid, name_id)
        {
            return Ok(self.static_slots.get(slot).copied().unwrap_or(Val::Null));
        }
        // 3. Global variable
        if let Some(&slot) = program.global_var_index.get(&name_id) {
            return Ok(self.global_slots.get(slot).copied().unwrap_or(Val::Null));
        }
        // 4. Unscoped enum constant
        if let Some(&ev) = program.unscoped_enums_by_str.get(&name_id) {
            return Ok(Val::Int(ev));
        }
        // 5. Builtin namespaces (O(1) array load!)
        if let Some(ns) = program.builtin_ns(name_id) {
            return Ok(Val::Builtin(ns));
        }
        // 6. Class type name (for `MyClass.StaticMethod()`, `MyClass.CastTo(...)`, `typename t = MyClass;`)
        if let Some(&cid) = program.class_by_str.get(&name_id) {
            return Ok(Val::ClassType(cid));
        }
        let flags = program.str_flags(name_id);
        // 7. Method reference on `this` (e.g. `CallLater(MyMethod, 1000)`)
        if (flags & STR_FLAG_ANY_METHOD) != 0
            && let Some(tcid) = frame.this_class
            && !program.resolve_method_chain(tcid, name_id).is_empty()
        {
            let target = match frame.this_val {
                Val::Obj(oid) => Some(oid),
                _ => None,
            };
            let fref = self.alloc_obj(HeapObject::FuncRef {
                target,
                class_id: Some(tcid),
                method_name: name_id,
            })?;
            return Ok(Val::Obj(fref));
        }
        // 8. Global function reference (e.g. `CallLater(GlobalTick, 1000)`)
        if (flags & STR_FLAG_ANY_GLOBAL_FN) != 0 && program.global_functions.contains_key(&name_id) {
            let fref = self.alloc_obj(HeapObject::FuncRef {
                target: None,
                class_id: None,
                method_name: name_id,
            })?;
            return Ok(Val::Obj(fref));
        }
        Ok(Val::Null)
    }

    fn read_member(
        &mut self,
        obj_val: Val,
        member: StrId,
        program: &RuntimeProgram,
    ) -> Result<Val, VmExecError> {
        let prop = program.static_prop(member);
        // Static constants on Math / vector
        if let Some(v) = stdlib::eval_static_property(obj_val, prop) {
            return Ok(v);
        }
        match obj_val {
            Val::ClassType(cid) => {
                if let Some(slot) = program.find_static_field(cid, member) {
                    return Ok(self.static_slots.get(slot).copied().unwrap_or(Val::Null));
                }
                if (program.str_flags(member) & STR_FLAG_ANY_METHOD) != 0
                    && !program.resolve_method_chain(cid, member).is_empty()
                {
                    let fref = self.alloc_obj(HeapObject::FuncRef {
                        target: None,
                        class_id: Some(cid),
                        method_name: member,
                    })?;
                    return Ok(Val::Obj(fref));
                }
                Ok(Val::Null)
            }
            Val::Obj(oid) => match self.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Param { arity, values }) => {
                    if let Some(s) = prop.param_slot()
                        && s < usize::from(*arity)
                    {
                        return Ok(values[s]);
                    }
                    Ok(Val::Null)
                }
                Some(HeapObject::Instance { class_id, fields }) => {
                    let cid = *class_id;
                    if let Some(&fidx) = program.classes[cid.0 as usize].field_index.get(&member) {
                        return Ok(fields.get(fidx).copied().unwrap_or(Val::Null));
                    }
                    if let Some(slot) = program.find_static_field(cid, member) {
                        return Ok(self.static_slots.get(slot).copied().unwrap_or(Val::Null));
                    }
                    if (program.str_flags(member) & STR_FLAG_ANY_METHOD) != 0
                        && !program.resolve_method_chain(cid, member).is_empty()
                    {
                        let fref = self.alloc_obj(HeapObject::FuncRef {
                            target: Some(oid),
                            class_id: Some(cid),
                            method_name: member,
                        })?;
                        return Ok(Val::Obj(fref));
                    }
                    Ok(Val::Null)
                }
                Some(HeapObject::GameEntity(e)) => {
                    let cid = e.class_id;
                    if let Some(&fidx) = program.classes[cid.0 as usize].field_index.get(&member) {
                        return Ok(e.fields.get(fidx).copied().unwrap_or(Val::Null));
                    }
                    if let Some(slot) = program.find_static_field(cid, member) {
                        return Ok(self.static_slots.get(slot).copied().unwrap_or(Val::Null));
                    }
                    if (program.str_flags(member) & STR_FLAG_ANY_METHOD) != 0
                        && !program.resolve_method_chain(cid, member).is_empty()
                    {
                        let fref = self.alloc_obj(HeapObject::FuncRef {
                            target: Some(oid),
                            class_id: Some(cid),
                            method_name: member,
                        })?;
                        return Ok(Val::Obj(fref));
                    }
                    Ok(Val::Null)
                }
                _ => Ok(Val::Null),
            },
            _ => Ok(Val::Null),
        }
    }

    fn read_index(&mut self, obj_val: Val, idx_val: Val, interner: &StringInterner) -> Val {
        match obj_val {
            Val::Vec3(v) => match idx_val.as_i64() {
                0 => Val::Float(f64::from(v[0])),
                1 => Val::Float(f64::from(v[1])),
                2 => Val::Float(f64::from(v[2])),
                _ => Val::Float(0.0),
            },
            Val::StaticStr(id) => {
                let idx = idx_val.as_i64();
                if idx < 0 {
                    self.push_dyn_str(String::new())
                } else {
                    let s = interner.get(id);
                    match s.chars().nth(idx as usize) {
                        Some(ch) => self.push_dyn_str(ch.to_string()),
                        None => self.push_dyn_str(String::new()),
                    }
                }
            }
            Val::DynStr(didx) => {
                let idx = idx_val.as_i64();
                let ch = if idx >= 0 {
                    self.get_dyn_str(didx)
                        .and_then(|s| s.chars().nth(idx as usize))
                } else {
                    None
                };
                self.push_dyn_str(ch.map(|c| c.to_string()).unwrap_or_default())
            }
            Val::Obj(oid) => match self.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { items, .. }) | Some(HeapObject::Set { items, .. }) => {
                    let i = idx_val.as_i64();
                    if i < 0 {
                        Val::Null
                    } else {
                        items.get(i as usize).copied().unwrap_or(Val::Null)
                    }
                }
                Some(HeapObject::Map { entries, .. }) => {
                    let key = self.val_to_map_key(idx_val, interner);
                    entries
                        .iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| *v)
                        .unwrap_or(Val::Null)
                }
                _ => Val::Null,
            },
            _ => Val::Null,
        }
    }

    fn resolve_lvalue_if_simple(
        &self,
        expr: &RExpr,
        local_base: usize,
        frame: CallFrameContext<'_>,
        program: &RuntimeProgram,
    ) -> Option<LValue> {
        match expr {
            RExpr::Local(slot) => Some(LValue::Local(*slot)),
            RExpr::Name(name_id) => {
                if let (Val::Obj(oid), Some(tcid)) = (frame.this_val, frame.this_class)
                    && let Some(&fidx) = program.classes[tcid.0 as usize].field_index.get(name_id)
                {
                    return Some(LValue::InstanceField {
                        obj: oid,
                        field_idx: fidx,
                    });
                }
                if let Some(tcid) = frame.this_class
                    && let Some(slot) = program.find_static_field(tcid, *name_id)
                {
                    return Some(LValue::StaticField(slot));
                }
                if let Some(&slot) = program.global_var_index.get(name_id) {
                    return Some(LValue::GlobalVar(slot));
                }
                None
            }
            RExpr::Member { object, member } => {
                let recv = match object.as_ref() {
                    RExpr::This => frame.this_val,
                    RExpr::Local(s) => self.get_local(local_base, *s),
                    _ => return None,
                };
                self.member_lvalue(recv, *member, program)
            }
            _ => None,
        }
    }

    fn member_lvalue(
        &self,
        recv: Val,
        member: StrId,
        program: &RuntimeProgram,
    ) -> Option<LValue> {
        match recv {
            Val::ClassType(cid) => program
                .find_static_field(cid, member)
                .map(LValue::StaticField),
            Val::Obj(oid) => match self.heap.get(oid.0 as usize).and_then(Option::as_ref)? {
                HeapObject::Param { .. } => {
                    let slot = program.static_prop(member).param_slot()?;
                    Some(LValue::ParamSlot { obj: oid, slot })
                }
                HeapObject::Instance { class_id, .. } => {
                    if let Some(&fidx) = program.classes[class_id.0 as usize].field_index.get(&member)
                    {
                        Some(LValue::InstanceField {
                            obj: oid,
                            field_idx: fidx,
                        })
                    } else {
                        program
                            .find_static_field(*class_id, member)
                            .map(LValue::StaticField)
                    }
                }
                HeapObject::GameEntity(e) => {
                    if let Some(&fidx) = program.classes[e.class_id.0 as usize].field_index.get(&member)
                    {
                        Some(LValue::InstanceField {
                            obj: oid,
                            field_idx: fidx,
                        })
                    } else {
                        program
                            .find_static_field(e.class_id, member)
                            .map(LValue::StaticField)
                    }
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn resolve_lvalue<'a>(
        &mut self,
        expr: &RExpr,
        fenv: &FrameEnv<'a>,
        env: &mut ExecEnv<'a, '_>,
    ) -> Result<Option<LValue>, VmExecError> {
        match expr {
            RExpr::Local(slot) => Ok(Some(LValue::Local(*slot))),
            RExpr::Name(name_id) => Ok(self.resolve_lvalue_if_simple(
                &RExpr::Name(*name_id),
                fenv.local_base,
                fenv.frame,
                env.program,
            )),
            RExpr::Member { object, member } | RExpr::Scoped { base: object, member } => {
                let recv = self.eval_expr(object, fenv, env)?;
                Ok(self.member_lvalue(recv, *member, env.program))
            }
            RExpr::Index { object, index } => {
                let root_mark = self.active_roots.len();
                let res = (|| -> Result<Option<LValue>, VmExecError> {
                    let idx_val = self.eval_expr(index, fenv, env)?;
                    self.pin_val(idx_val);
                    let target = self.eval_expr(object, fenv, env)?;
                    if matches!(target, Val::Vec3(_)) {
                        let comp = idx_val.as_i64();
                        if (0..=2).contains(&comp)
                            && let Some(base_lv) = self.resolve_lvalue(object, fenv, env)?
                        {
                            return Ok(Some(LValue::VecComponent {
                                base: Box::new(base_lv),
                                component: comp as usize,
                            }));
                        }
                        return Ok(None);
                    }
                    Ok(Some(LValue::Index {
                        target,
                        index: idx_val,
                    }))
                })();
                self.active_roots.truncate(root_mark);
                res
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn read_lvalue(
        &mut self,
        lv: &LValue,
        local_base: usize,
        interner: &StringInterner,
    ) -> Val {
        match lv {
            LValue::Local(slot) => self.get_local(local_base, *slot),
            LValue::InstanceField { obj, field_idx } => self.read_instance_field(*obj, *field_idx),
            LValue::ParamSlot { obj, slot } => {
                match self.heap.get(obj.0 as usize).and_then(Option::as_ref) {
                    Some(HeapObject::Param { values, .. }) => {
                        values.get(*slot).copied().unwrap_or(Val::Null)
                    }
                    _ => Val::Null,
                }
            }
            LValue::StaticField(slot) => self.static_slots.get(*slot).copied().unwrap_or(Val::Null),
            LValue::GlobalVar(slot) => self.global_slots.get(*slot).copied().unwrap_or(Val::Null),
            LValue::Index { target, index } => self.read_index(*target, *index, interner),
            LValue::VecComponent { base, component } => {
                let v = self.read_lvalue(base, local_base, interner);
                match v {
                    Val::Vec3(arr) => Val::Float(f64::from(arr[*component])),
                    _ => Val::Float(0.0),
                }
            }
        }
    }

    pub(crate) fn write_lvalue(
        &mut self,
        lv: &LValue,
        val: Val,
        local_base: usize,
        interner: &StringInterner,
    ) {
        match lv {
            LValue::Local(slot) => {
                self.set_local(local_base, *slot, val);
            }
            LValue::VecComponent { base, component } => {
                let cur = self.read_lvalue(base, local_base, interner);
                let mut arr = match cur {
                    Val::Vec3(a) => a,
                    _ => [0.0; 3],
                };
                if *component < 3 {
                    arr[*component] = val.as_f64() as f32;
                }
                self.write_lvalue(base, Val::Vec3(arr), local_base, interner);
            }
            other => self.write_non_local_lvalue(other, val, interner),
        }
    }

    fn write_non_local_lvalue(&mut self, lv: &LValue, val: Val, interner: &StringInterner) {
        match lv {
            LValue::InstanceField { obj, field_idx } => {
                self.write_instance_field(*obj, *field_idx, val);
            }
            LValue::ParamSlot { obj, slot } => {
                if let Some(Some(HeapObject::Param { arity, values })) =
                    self.heap.get_mut(obj.0 as usize)
                    && *slot < usize::from(*arity)
                {
                    values[*slot] = val;
                }
            }
            LValue::StaticField(slot) => {
                if let Some(cell) = self.static_slots.get_mut(*slot) {
                    *cell = val;
                }
            }
            LValue::GlobalVar(slot) => {
                if let Some(cell) = self.global_slots.get_mut(*slot) {
                    *cell = val;
                }
            }
            LValue::Index { target, index } => {
                if let Val::Obj(oid) = *target {
                    let key = self.val_to_map_key(*index, interner);
                    match self.heap.get_mut(oid.0 as usize).and_then(Option::as_mut) {
                        Some(HeapObject::Array { items, .. }) => {
                            let i = index.as_i64();
                            if i >= 0 && (i as usize) < items.len() {
                                items[i as usize] = val;
                            }
                        }
                        Some(HeapObject::Map { entries, .. }) => {
                            if let Some(e) = entries.iter_mut().find(|(k, _)| *k == key) {
                                e.1 = val;
                            } else if entries.len() < MAX_CONTAINER_LEN {
                                entries.push((key, val));
                            }
                        }
                        _ => {}
                    }
                }
            }
            LValue::Local(_) | LValue::VecComponent { .. } => {}
        }
    }

    #[inline]
    fn read_instance_field(&self, oid: ObjId, field_idx: usize) -> Val {
        match self.heap.get(oid.0 as usize).and_then(Option::as_ref) {
            Some(HeapObject::Instance { fields, .. }) => {
                fields.get(field_idx).copied().unwrap_or(Val::Null)
            }
            Some(HeapObject::GameEntity(e)) => {
                e.fields.get(field_idx).copied().unwrap_or(Val::Null)
            }
            _ => Val::Null,
        }
    }

    #[inline]
    fn write_instance_field(&mut self, oid: ObjId, field_idx: usize, val: Val) {
        match self.heap.get_mut(oid.0 as usize).and_then(Option::as_mut) {
            Some(HeapObject::Instance { fields, .. }) => {
                if let Some(cell) = fields.get_mut(field_idx) {
                    *cell = val;
                }
            }
            Some(HeapObject::GameEntity(e)) => {
                if let Some(cell) = e.fields.get_mut(field_idx) {
                    *cell = val;
                }
            }
            _ => {}
        }
    }

    #[inline(always)]
    pub(crate) fn coerce_for_kind(
        &self,
        val: Val,
        kind: TypeCoerceKind,
        interner: &StringInterner,
        empty_str_id: StrId,
    ) -> Val {
        match kind {
            TypeCoerceKind::None | TypeCoerceKind::Void => val,
            TypeCoerceKind::Int => match val {
                Val::Int(_) => val,
                Val::Float(f) => Val::Int(f as i64),
                Val::Bool(b) => Val::Int(i64::from(b)),
                Val::Null => Val::Int(0),
                _ => val,
            },
            TypeCoerceKind::Float => match val {
                Val::Float(_) => val,
                Val::Int(i) => Val::Float(i as f64),
                Val::Bool(b) => Val::Float(if b { 1.0 } else { 0.0 }),
                Val::Null => Val::Float(0.0),
                _ => val,
            },
            TypeCoerceKind::Bool => match val {
                Val::Bool(_) => val,
                Val::Int(i) => Val::Bool(i != 0),
                Val::Null => Val::Bool(false),
                _ => val,
            },
            TypeCoerceKind::String => match val {
                Val::Null => Val::StaticStr(empty_str_id),
                _ => val,
            },
            TypeCoerceKind::Vector => match val {
                Val::Vec3(_) => val,
                Val::Null => Val::Vec3([0.0, 0.0, 0.0]),
                _ => self
                    .val_to_vec3(val, interner)
                    .map(Val::Vec3)
                    .unwrap_or(val),
            },
        }
    }

    pub fn coerce_for_type(&self, val: Val, type_name: &str, interner: &StringInterner) -> Val {
        let kind = TypeCoerceKind::from_type_name(type_name);
        if kind == TypeCoerceKind::String && val == Val::Null {
            return default_val_for_type("string", interner);
        }
        self.coerce_for_kind(val, kind, interner, StrId(0))
    }

    pub fn values_equal(
        &self,
        lhs: Val,
        rhs: Val,
        interner: &StringInterner,
        program: &RuntimeProgram,
    ) -> bool {
        match (lhs, rhs) {
            (Val::Null, Val::Null) => true,
            (Val::Bool(a), Val::Bool(b)) => a == b,
            (Val::Int(a), Val::Int(b)) => a == b,
            (Val::Float(_), Val::Int(_))
            | (Val::Int(_), Val::Float(_))
            | (Val::Float(_), Val::Float(_)) => (lhs.as_f64() - rhs.as_f64()).abs() < 1e-9,
            (Val::Vec3(a), Val::Vec3(b)) => {
                (a[0] - b[0]).abs() < 1e-5
                    && (a[1] - b[1]).abs() < 1e-5
                    && (a[2] - b[2]).abs() < 1e-5
            }
            (Val::Vec3(a), Val::StaticStr(_))
            | (Val::Vec3(a), Val::DynStr(_)) => {
                if let Some(b) = self.val_to_vec3(rhs, interner) {
                    (a[0] - b[0]).abs() < 1e-5
                        && (a[1] - b[1]).abs() < 1e-5
                        && (a[2] - b[2]).abs() < 1e-5
                } else {
                    false
                }
            }
            (Val::StaticStr(_), Val::Vec3(b))
            | (Val::DynStr(_), Val::Vec3(b)) => {
                if let Some(a) = self.val_to_vec3(lhs, interner) {
                    (a[0] - b[0]).abs() < 1e-5
                        && (a[1] - b[1]).abs() < 1e-5
                        && (a[2] - b[2]).abs() < 1e-5
                } else {
                    false
                }
            }
            (Val::StaticStr(a), Val::StaticStr(b)) => a == b || interner.get(a) == interner.get(b),
            (Val::StaticStr(_), _)
            | (_, Val::StaticStr(_))
            | (Val::DynStr(_), _)
            | (_, Val::DynStr(_)) => {
                if matches!(lhs, Val::Null) || matches!(rhs, Val::Null) {
                    return false;
                }
                self.val_to_cow_str(lhs, interner, program).as_ref()
                    == self.val_to_cow_str(rhs, interner, program).as_ref()
            }
            (Val::Obj(a), Val::Obj(b)) => a == b,
            (Val::Builtin(a), Val::Builtin(b)) => a == b,
            (Val::ClassType(a), Val::ClassType(b)) => a == b,
            (Val::Bool(a), Val::Int(b)) | (Val::Int(b), Val::Bool(a)) => i64::from(a) == b,
            _ => false,
        }
    }

    fn eval_binary_op(
        &mut self,
        op: BinOp,
        lhs: Val,
        rhs: Val,
        interner: &StringInterner,
        program: &RuntimeProgram,
    ) -> Val {
        match op {
            BinOp::Eq => Val::Bool(self.values_equal(lhs, rhs, interner, program)),
            BinOp::Ne => Val::Bool(!self.values_equal(lhs, rhs, interner, program)),
            BinOp::Add => {
                if matches!(lhs, Val::Vec3(_)) || matches!(rhs, Val::Vec3(_)) {
                    let a = self.val_to_vec3(lhs, interner).unwrap_or([0.0; 3]);
                    let b = self.val_to_vec3(rhs, interner).unwrap_or([0.0; 3]);
                    return Val::Vec3([a[0] + b[0], a[1] + b[1], a[2] + b[2]]);
                }
                if matches!(lhs, Val::StaticStr(_) | Val::DynStr(_))
                    || matches!(rhs, Val::StaticStr(_) | Val::DynStr(_))
                {
                    let combined = {
                        let a = self.val_to_cow_str(lhs, interner, program);
                        let b = self.val_to_cow_str(rhs, interner, program);
                        let cap = a.len().saturating_add(b.len()).min(MAX_STRING_LEN);
                        let mut s = String::with_capacity(cap);
                        s.push_str(&a);
                        s.push_str(&b);
                        s
                    };
                    return self.push_dyn_str(combined);
                }
                if matches!(lhs, Val::Float(_)) || matches!(rhs, Val::Float(_)) {
                    Val::Float(lhs.as_f64() + rhs.as_f64())
                } else {
                    Val::Int(lhs.as_i64().wrapping_add(rhs.as_i64()))
                }
            }
            BinOp::Sub => {
                if matches!(lhs, Val::Vec3(_)) || matches!(rhs, Val::Vec3(_)) {
                    let a = self.val_to_vec3(lhs, interner).unwrap_or([0.0; 3]);
                    let b = self.val_to_vec3(rhs, interner).unwrap_or([0.0; 3]);
                    return Val::Vec3([a[0] - b[0], a[1] - b[1], a[2] - b[2]]);
                }
                if matches!(lhs, Val::Float(_)) || matches!(rhs, Val::Float(_)) {
                    Val::Float(lhs.as_f64() - rhs.as_f64())
                } else {
                    Val::Int(lhs.as_i64().wrapping_sub(rhs.as_i64()))
                }
            }
            BinOp::Mul => {
                if let Val::Vec3(v) = lhs {
                    if let Val::Vec3(b) = rhs {
                        return Val::Vec3([v[0] * b[0], v[1] * b[1], v[2] * b[2]]);
                    }
                    let s = rhs.as_f64() as f32;
                    return Val::Vec3([v[0] * s, v[1] * s, v[2] * s]);
                }
                if let Val::Vec3(v) = rhs {
                    let s = lhs.as_f64() as f32;
                    return Val::Vec3([v[0] * s, v[1] * s, v[2] * s]);
                }
                if matches!(lhs, Val::Float(_)) || matches!(rhs, Val::Float(_)) {
                    Val::Float(lhs.as_f64() * rhs.as_f64())
                } else {
                    Val::Int(lhs.as_i64().wrapping_mul(rhs.as_i64()))
                }
            }
            BinOp::Div => {
                if let Val::Vec3(v) = lhs {
                    let s = rhs.as_f64() as f32;
                    if s == 0.0 {
                        return Val::Vec3([0.0; 3]);
                    }
                    return Val::Vec3([v[0] / s, v[1] / s, v[2] / s]);
                }
                if matches!(lhs, Val::Float(_)) || matches!(rhs, Val::Float(_)) {
                    let b = rhs.as_f64();
                    Val::Float(if b == 0.0 { 0.0 } else { lhs.as_f64() / b })
                } else {
                    Val::Int(lhs.as_i64().checked_div(rhs.as_i64()).unwrap_or(0))
                }
            }
            BinOp::Mod => {
                if matches!(lhs, Val::Float(_)) || matches!(rhs, Val::Float(_)) {
                    let b = rhs.as_f64();
                    Val::Float(if b == 0.0 { 0.0 } else { lhs.as_f64() % b })
                } else {
                    Val::Int(lhs.as_i64().checked_rem(rhs.as_i64()).unwrap_or(0))
                }
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if matches!(lhs, Val::StaticStr(_) | Val::DynStr(_))
                    && matches!(rhs, Val::StaticStr(_) | Val::DynStr(_))
                {
                    let a = self.val_to_cow_str(lhs, interner, program);
                    let b = self.val_to_cow_str(rhs, interner, program);
                    return Val::Bool(match op {
                        BinOp::Lt => a.as_ref() < b.as_ref(),
                        BinOp::Le => a.as_ref() <= b.as_ref(),
                        BinOp::Gt => a.as_ref() > b.as_ref(),
                        BinOp::Ge => a.as_ref() >= b.as_ref(),
                        _ => false,
                    });
                }
                if matches!(lhs, Val::Float(_)) || matches!(rhs, Val::Float(_)) {
                    let a = lhs.as_f64();
                    let b = rhs.as_f64();
                    Val::Bool(match op {
                        BinOp::Lt => a < b,
                        BinOp::Le => a <= b,
                        BinOp::Gt => a > b,
                        BinOp::Ge => a >= b,
                        _ => false,
                    })
                } else {
                    let a = lhs.as_i64();
                    let b = rhs.as_i64();
                    Val::Bool(match op {
                        BinOp::Lt => a < b,
                        BinOp::Le => a <= b,
                        BinOp::Gt => a > b,
                        BinOp::Ge => a >= b,
                        _ => false,
                    })
                }
            }
            BinOp::BitAnd => Val::Int(lhs.as_i64() & rhs.as_i64()),
            BinOp::BitOr => Val::Int(lhs.as_i64() | rhs.as_i64()),
            BinOp::BitXor => Val::Int(lhs.as_i64() ^ rhs.as_i64()),
            BinOp::Shl => Val::Int(lhs.as_i64().wrapping_shl((rhs.as_i64() & 63) as u32)),
            BinOp::Shr => Val::Int(lhs.as_i64().wrapping_shr((rhs.as_i64() & 63) as u32)),
            BinOp::LogicalAnd => Val::Bool(
                self.val_is_truthy(lhs, interner) && self.val_is_truthy(rhs, interner),
            ),
            BinOp::LogicalOr => Val::Bool(
                self.val_is_truthy(lhs, interner) || self.val_is_truthy(rhs, interner),
            ),
        }
    }
}

#[inline(always)]
fn assign_to_bin_op(op: AssignOp) -> BinOp {
    match op {
        AssignOp::AddAssign | AssignOp::Assign => BinOp::Add,
        AssignOp::SubAssign => BinOp::Sub,
        AssignOp::MulAssign => BinOp::Mul,
        AssignOp::DivAssign => BinOp::Div,
        AssignOp::ModAssign => BinOp::Mod,
        AssignOp::BitAndAssign => BinOp::BitAnd,
        AssignOp::BitOrAssign => BinOp::BitOr,
        AssignOp::BitXorAssign => BinOp::BitXor,
        AssignOp::ShlAssign => BinOp::Shl,
        AssignOp::ShrAssign => BinOp::Shr,
    }
}

pub(crate) fn infer_expr_type<'a>(
    expr: &RExpr,
    local_types: &'a [Option<String>],
    frame: CallFrameContext<'_>,
    program: &'a RuntimeProgram,
) -> Option<&'a str> {
    match expr {
        RExpr::Local(slot) => local_types.get(usize::from(*slot)).and_then(Option::as_deref),
        RExpr::Name(name_id) => {
            if let Some(tcid) = frame.this_class {
                if let Some(&fidx) = program.classes[tcid.0 as usize].field_index.get(name_id) {
                    return Some(
                        program.classes[tcid.0 as usize].fields[fidx]
                            .resolved_type
                            .name
                            .as_str(),
                    );
                }
                if let Some(slot) = program.find_static_field(tcid, *name_id) {
                    return Some(program.static_fields[slot].resolved_type.name.as_str());
                }
            }
            if let Some(&slot) = program.global_var_index.get(name_id) {
                return Some(program.global_vars[slot].resolved_type.name.as_str());
            }
            None
        }
        RExpr::Member { object, member } => {
            let obj_type = infer_expr_type(object, local_types, frame, program)?;
            let cid = program.lookup_class(obj_type)?;
            if let Some(&fidx) = program.classes[cid.0 as usize].field_index.get(member) {
                return Some(
                    program.classes[cid.0 as usize].fields[fidx]
                        .resolved_type
                        .name
                        .as_str(),
                );
            }
            if let Some(slot) = program.find_static_field(cid, *member) {
                return Some(program.static_fields[slot].resolved_type.name.as_str());
            }
            None
        }
        RExpr::This => frame
            .this_class
            .map(|cid| program.classes[cid.0 as usize].name.as_str()),
        _ => None,
    }
}

pub fn default_val_for_type(type_name: &str, interner: &StringInterner) -> Val {
    match type_name {
        "int" => Val::Int(0),
        "float" => Val::Float(0.0),
        "bool" => Val::Bool(false),
        "vector" => Val::Vec3([0.0, 0.0, 0.0]),
        "string" => {
            if let Some(id) = interner.get_id("") {
                Val::StaticStr(id)
            } else {
                Val::Null
            }
        }
        _ => Val::Null,
    }
}
