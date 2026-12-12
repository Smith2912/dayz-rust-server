//! Enforce Script Standard Library, Containers, Math, Vector, String, CastTo,
//! and DayZ Server Engine Bindings (`GetGame`, `GetHive`, `GetCEApi`, `PlayerBase`,
//! `GetRPCManager`, `CallQueue`, `ParamsReadContext`).

use super::{
    ast::parse_vector_literal,
    runtime::{
        BuiltinRef, ClassId, GameEntityKind, GameEntityObj, HeapObject, IdentityObj, LValue,
        MAX_CONTAINER_LEN, MAX_STRING_LEN, MapKey, ObjId, RegisteredRpc, RuntimeProgram,
        ScheduledCall, Val, VmCore, default_val_for_type,
    },
};
use crate::{
    mission_server::WorldDate,
    script_vm::{
        CfRpcCall, MAX_VM_PRINT_LINES, ModParamValue, StrId, StringInterner, VmExecContext,
        VmExecError,
    },
};
use std::cmp::Ordering;

/// Static constants on `Math` and `vector`.
pub(crate) fn eval_static_property(receiver: Val, member: &str) -> Option<Val> {
    match receiver {
        Val::Builtin(BuiltinRef::Math) => match member {
            "PI" => Some(Val::Float(std::f64::consts::PI)),
            "PI2" => Some(Val::Float(std::f64::consts::TAU)),
            "PI_HALF" => Some(Val::Float(std::f64::consts::FRAC_PI_2)),
            "DEG2RAD" => Some(Val::Float(std::f64::consts::PI / 180.0)),
            "RAD2DEG" => Some(Val::Float(180.0 / std::f64::consts::PI)),
            _ => None,
        },
        Val::Builtin(BuiltinRef::VectorNs) => match member {
            "Zero" => Some(Val::Vec3([0.0, 0.0, 0.0])),
            "Up" => Some(Val::Vec3([0.0, 1.0, 0.0])),
            "Forward" => Some(Val::Vec3([0.0, 0.0, 1.0])),
            "Aside" => Some(Val::Vec3([1.0, 0.0, 0.0])),
            _ => None,
        },
        _ => None,
    }
}

/// Evaluates global built-in functions (`GetGame`, `GetHive`, `CreateHive`, `GetCEApi`,
/// `GetRPCManager`, `Vector`, `CastTo`, `Print`, `PrintFormat`, `String`, etc.).
#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_global_builtin(
    vm: &mut VmCore,
    name_id: StrId,
    args: &[Val],
    arg_lvalues: &[Option<LValue>],
    arg_types: &[Option<String>],
    locals: &mut [Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    let name = interner.get(name_id);
    match name {
        "GetGame" => Ok(Some(Val::Builtin(BuiltinRef::Game))),
        "CreateHive" | "GetHive" => Ok(Some(Val::Builtin(BuiltinRef::Hive))),
        "GetCEApi" => Ok(Some(Val::Builtin(BuiltinRef::CeApi))),
        "GetRPCManager" => Ok(Some(Val::Builtin(BuiltinRef::RpcManager))),
        "Vector" => {
            let x = args.first().map_or(0.0, |v| v.as_f64()) as f32;
            let y = args.get(1).map_or(0.0, |v| v.as_f64()) as f32;
            let z = args.get(2).map_or(0.0, |v| v.as_f64()) as f32;
            Ok(Some(Val::Vec3([x, y, z])))
        }
        "String" => {
            let s = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            Ok(Some(vm.push_dyn_str(s)))
        }
        "Print" => {
            if ctx.print_log.len() < MAX_VM_PRINT_LINES {
                let msg = args
                    .first()
                    .map(|v| vm.val_to_string(*v, interner, program))
                    .unwrap_or_default();
                ctx.print_log.push(msg);
            }
            Ok(Some(Val::Null))
        }
        "PrintFormat" => {
            if ctx.print_log.len() < MAX_VM_PRINT_LINES {
                let fmt = args
                    .first()
                    .map(|v| vm.val_to_string(*v, interner, program))
                    .unwrap_or_default();
                let rendered = format_enforce_string(
                    &fmt,
                    args.get(1..).unwrap_or(&[]),
                    vm,
                    interner,
                    program,
                );
                ctx.print_log.push(rendered);
            }
            Ok(Some(Val::Null))
        }
        "CastTo" => Ok(Some(perform_cast_to(
            vm,
            None,
            args,
            arg_lvalues,
            arg_types,
            locals,
            program,
            interner,
        ))),
        "SendRPC" => {
            record_send_rpc(vm, args, interner, program, ctx);
            Ok(Some(Val::Null))
        }
        "typename" => {
            let s = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            Ok(Some(
                program
                    .lookup_class(&s)
                    .map(Val::ClassType)
                    .unwrap_or(Val::Null),
            ))
        }
        _ => Ok(None),
    }
}

/// Evaluates built-in methods on containers, primitives, namespaces, and engine objects.
#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_method_builtin(
    vm: &mut VmCore,
    receiver: Val,
    recv_lvalue: Option<&LValue>,
    method_id: StrId,
    args: &[Val],
    arg_lvalues: &[Option<LValue>],
    arg_types: &[Option<String>],
    is_stmt_expr: bool,
    locals: &mut [Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    let method = interner.get(method_id);

    // Universal reflection methods available on any object / handle
    match method {
        "Type" if !matches!(receiver, Val::ClassType(_)) => {
            return Ok(Some(
                vm.val_runtime_class(receiver, program)
                    .map(Val::ClassType)
                    .unwrap_or(Val::Null),
            ));
        }
        "IsInherited" => {
            let src_cid = match receiver {
                Val::ClassType(cid) => Some(cid),
                other => vm.val_runtime_class(other, program),
            };
            let target_cid = match args.first().copied() {
                Some(Val::ClassType(cid)) => Some(cid),
                Some(other) => {
                    let s = vm.val_to_string(other, interner, program);
                    program.lookup_class(&s)
                }
                None => None,
            };
            let res = match (src_cid, target_cid) {
                (Some(s), Some(t)) => program.is_subclass_of(s, t),
                _ => false,
            };
            return Ok(Some(Val::Bool(res)));
        }
        "IsKindOf" => {
            let target_name = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let mut matched = false;
            if let (Some(src_cid), Some(tgt_cid)) = (
                vm.val_runtime_class(receiver, program),
                program.lookup_class(&target_name),
            ) {
                matched = program.is_subclass_of(src_cid, tgt_cid);
            }
            if !matched {
                if let Val::Obj(oid) = receiver
                    && let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get(oid.0 as usize)
                {
                    matched = e.classname.eq_ignore_ascii_case(&target_name);
                } else if let Val::Builtin(BuiltinRef::StaticItem(id)) = receiver {
                    matched = interner.get(id).eq_ignore_ascii_case(&target_name);
                } else if let Val::Builtin(BuiltinRef::DynItem(idx)) = receiver {
                    matched = vm
                        .get_dyn_str(idx)
                        .is_some_and(|s| s.eq_ignore_ascii_case(&target_name));
                }
            }
            return Ok(Some(Val::Bool(matched)));
        }
        _ => {}
    }

    // Dispatch by receiver kind
    match receiver {
        Val::Int(_) | Val::Float(_) | Val::Bool(_) => match method {
            "ToString" => {
                let s = vm.val_to_string(receiver, interner, program);
                Ok(Some(vm.push_dyn_str(s)))
            }
            _ => Ok(None),
        },
        Val::Builtin(BuiltinRef::Math) => Ok(eval_math_method(method, args, ctx)),
        Val::Builtin(BuiltinRef::ClassNs) => match method {
            "CastTo" => Ok(Some(perform_cast_to(
                vm,
                None,
                args,
                arg_lvalues,
                arg_types,
                locals,
                program,
                interner,
            ))),
            "Cast" => Ok(Some(args.first().copied().unwrap_or(Val::Null))),
            _ => Ok(None),
        },
        Val::ClassType(cid) => match method {
            "CastTo" => Ok(Some(perform_cast_to(
                vm,
                Some(cid),
                args,
                arg_lvalues,
                arg_types,
                locals,
                program,
                interner,
            ))),
            "Cast" => {
                let src = args.first().copied().unwrap_or(Val::Null);
                if let Some(src_cid) = vm.val_runtime_class(src, program)
                    && program.is_subclass_of(src_cid, cid)
                {
                    Ok(Some(src))
                } else {
                    Ok(Some(Val::Null))
                }
            }
            "ToString" => {
                let name = program
                    .classes
                    .get(cid.0 as usize)
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                Ok(Some(vm.push_dyn_str(name)))
            }
            _ => Ok(None),
        },
        Val::Builtin(BuiltinRef::StringNs) => match method {
            "Format" => {
                let fmt = args
                    .first()
                    .map(|v| vm.val_to_string(*v, interner, program))
                    .unwrap_or_default();
                let out = format_enforce_string(
                    &fmt,
                    args.get(1..).unwrap_or(&[]),
                    vm,
                    interner,
                    program,
                );
                Ok(Some(vm.push_dyn_str(out)))
            }
            _ => Ok(None),
        },
        Val::Builtin(BuiltinRef::VectorNs) => Ok(eval_vector_static(vm, method, args, interner)),
        Val::Vec3(v) => Ok(eval_vector_instance(
            vm,
            v,
            recv_lvalue,
            method,
            args,
            locals,
            interner,
        )),
        Val::StaticStr(_) | Val::DynStr(_) => {
            // Allow vector methods on `"x y z"` vector strings as well!
            if matches!(
                method,
                "Normalized" | "Normalize" | "Distance" | "DistanceSq" | "Dot"
            ) && let Some(v) = vm.val_to_vec3(receiver, interner)
            {
                return Ok(eval_vector_instance(
                    vm,
                    v,
                    recv_lvalue,
                    method,
                    args,
                    locals,
                    interner,
                ));
            }
            eval_string_method(
                vm,
                receiver,
                recv_lvalue,
                method,
                args,
                arg_lvalues,
                is_stmt_expr,
                locals,
                program,
                interner,
            )
        }
        Val::Builtin(BuiltinRef::Game) => {
            eval_game_method(vm, method, args, arg_lvalues, locals, program, interner, ctx)
        }
        Val::Builtin(BuiltinRef::World) => {
            Ok(eval_world_method(vm, method, args, arg_lvalues, locals, interner, ctx))
        }
        Val::Builtin(BuiltinRef::Hive) => Ok(eval_hive_method(method, ctx)),
        Val::Builtin(BuiltinRef::CeApi) => Ok(eval_ce_api_method(vm, method, args, interner, program, ctx)),
        Val::Builtin(BuiltinRef::RpcManager) => {
            Ok(eval_rpc_manager_method(vm, method, args, interner, program, ctx))
        }
        Val::Builtin(BuiltinRef::CallQueue) => {
            Ok(eval_call_queue_method(vm, method, args, interner, program))
        }
        Val::Builtin(BuiltinRef::Inventory(owner)) => {
            eval_inventory_method(vm, owner, method, args, program, interner, ctx)
        }
        Val::Builtin(BuiltinRef::HookPlayer) => {
            eval_hook_player_method(vm, method, args, program, interner, ctx)
        }
        Val::Builtin(BuiltinRef::HookIdentity) => {
            Ok(eval_hook_identity_method(vm, method, ctx))
        }
        Val::Builtin(BuiltinRef::StaticItem(id)) => {
            let item_name = interner.get(id).to_string();
            eval_fast_item_method(vm, Some(id), &item_name, method, args, program, interner, ctx)
        }
        Val::Builtin(BuiltinRef::DynItem(idx)) => {
            let item_name = vm
                .get_dyn_str(idx)
                .unwrap_or("item")
                .to_string();
            eval_fast_item_method(vm, None, &item_name, method, args, program, interner, ctx)
        }
        Val::Obj(oid) => {
            let tag = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { .. }) => 1,
                Some(HeapObject::Map { .. }) => 2,
                Some(HeapObject::Set { .. }) => 3,
                Some(HeapObject::GameEntity(_)) => 4,
                Some(HeapObject::Identity(_)) => 5,
                Some(HeapObject::ParamsReadContext { .. }) => 6,
                Some(HeapObject::Instance { .. }) => 7,
                _ => 0,
            };
            match tag {
                1 => eval_array_method(vm, oid, method, args, interner, program, ctx),
                2 => eval_map_method(vm, oid, method, args, interner, program),
                3 => eval_set_method(vm, oid, method, args, interner, program),
                4 => eval_game_entity_method(vm, oid, method, args, program, interner, ctx),
                5 => Ok(eval_identity_obj_method(vm, oid, method)),
                6 => eval_params_read_ctx_method(
                    vm,
                    oid,
                    method,
                    args,
                    arg_lvalues,
                    arg_types,
                    locals,
                    program,
                    interner,
                ),
                7 => match method {
                    "GetType" => {
                        let name = vm
                            .val_runtime_class(Val::Obj(oid), program)
                            .map(|c| program.classes[c.0 as usize].name.clone())
                            .unwrap_or_default();
                        Ok(Some(vm.push_dyn_str(name)))
                    }
                    _ => Ok(None),
                },
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// CastTo with Runtime Class Hierarchy Verification
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(crate) fn perform_cast_to(
    vm: &mut VmCore,
    explicit_target: Option<ClassId>,
    args: &[Val],
    arg_lvalues: &[Option<LValue>],
    arg_types: &[Option<String>],
    locals: &mut [Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
) -> Val {
    let src = args.get(1).copied().unwrap_or(Val::Null);
    let dst_lval = arg_lvalues.first().and_then(Option::as_ref);

    if src == Val::Null {
        if let Some(lv) = dst_lval {
            vm.write_lvalue(lv, Val::Null, locals, interner);
        }
        return Val::Bool(false);
    }

    let declared_target_cid = arg_types
        .first()
        .and_then(Option::as_deref)
        .filter(|t| !t.is_empty() && *t != "auto" && *t != "Class")
        .and_then(|t| program.lookup_class(t));

    // Prefer explicit class (`PlayerBase.CastTo(dst, src)`) if more specific than `Class`,
    // otherwise use `dst`'s static declared type (`Class.CastTo(dst, src)`).
    let target_cid = match (explicit_target, declared_target_cid) {
        (Some(ec), _) if ec != program.builtins.class_root => Some(ec),
        (_, Some(dc)) => Some(dc),
        (Some(ec), None) => Some(ec),
        (None, None) => None,
    };

    let ok = match (vm.val_runtime_class(src, program), target_cid) {
        (Some(src_cid), Some(tgt_cid)) => program.is_subclass_of(src_cid, tgt_cid),
        (Some(_), None) => true,
        (None, _) => false,
    };

    if let Some(lv) = dst_lval {
        vm.write_lvalue(lv, if ok { src } else { Val::Null }, locals, interner);
    }
    Val::Bool(ok)
}

// ---------------------------------------------------------------------------
// Generic Containers: array<T>, map<K,V>, set<T>
// ---------------------------------------------------------------------------

fn eval_array_method(
    vm: &mut VmCore,
    oid: ObjId,
    method: &str,
    args: &[Val],
    interner: &StringInterner,
    program: &RuntimeProgram,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    match method {
        "Insert" => {
            let val = args.first().copied().unwrap_or(Val::Null);
            let idx = if let Some(Some(HeapObject::Array { items, .. })) =
                vm.heap.get_mut(oid.0 as usize)
            {
                if items.len() < MAX_CONTAINER_LEN {
                    let i = items.len() as i64;
                    items.push(val);
                    i
                } else {
                    -1
                }
            } else {
                -1
            };
            Ok(Some(Val::Int(idx)))
        }
        "InsertAt" => {
            let val = args.first().copied().unwrap_or(Val::Null);
            let raw_idx = args.get(1).map_or(0, |v| v.as_i64());
            let idx = if let Some(Some(HeapObject::Array { items, .. })) =
                vm.heap.get_mut(oid.0 as usize)
            {
                if items.len() < MAX_CONTAINER_LEN {
                    let pos = (raw_idx.max(0) as usize).min(items.len());
                    items.insert(pos, val);
                    pos as i64
                } else {
                    -1
                }
            } else {
                -1
            };
            Ok(Some(Val::Int(idx)))
        }
        "InsertArray" => {
            let other_items: Vec<Val> = match args.first().copied() {
                Some(Val::Obj(other_id)) => {
                    match vm.heap.get(other_id.0 as usize).and_then(Option::as_ref) {
                        Some(HeapObject::Array { items, .. }) => items.clone(),
                        _ => Vec::new(),
                    }
                }
                _ => Vec::new(),
            };
            if let Some(Some(HeapObject::Array { items, .. })) = vm.heap.get_mut(oid.0 as usize) {
                let space = MAX_CONTAINER_LEN.saturating_sub(items.len());
                items.extend(other_items.into_iter().take(space));
            }
            Ok(Some(Val::Null))
        }
        "Count" => {
            let len = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { items, .. }) => items.len() as i64,
                _ => 0,
            };
            Ok(Some(Val::Int(len)))
        }
        "Get" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            let out = if i >= 0
                && let Some(Some(HeapObject::Array { items, .. })) = vm.heap.get(oid.0 as usize)
            {
                items.get(i as usize).copied().unwrap_or(Val::Null)
            } else {
                Val::Null
            };
            Ok(Some(out))
        }
        "Set" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            let val = args.get(1).copied().unwrap_or(Val::Null);
            if i >= 0
                && let Some(Some(HeapObject::Array { items, .. })) =
                    vm.heap.get_mut(oid.0 as usize)
                && (i as usize) < items.len()
            {
                items[i as usize] = val;
            }
            Ok(Some(Val::Null))
        }
        "Remove" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            if i >= 0
                && let Some(Some(HeapObject::Array { items, .. })) =
                    vm.heap.get_mut(oid.0 as usize)
                && (i as usize) < items.len()
            {
                items.swap_remove(i as usize);
            }
            Ok(Some(Val::Null))
        }
        "RemoveOrdered" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            if i >= 0
                && let Some(Some(HeapObject::Array { items, .. })) =
                    vm.heap.get_mut(oid.0 as usize)
                && (i as usize) < items.len()
            {
                items.remove(i as usize);
            }
            Ok(Some(Val::Null))
        }
        "RemoveItem" => {
            let needle = args.first().copied().unwrap_or(Val::Null);
            let snapshot = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { items, .. }) => items.clone(),
                _ => Vec::new(),
            };
            let found = snapshot
                .iter()
                .position(|&v| vm.values_equal(v, needle, interner, program));
            if let Some(pos) = found
                && let Some(Some(HeapObject::Array { items, .. })) =
                    vm.heap.get_mut(oid.0 as usize)
                && pos < items.len()
            {
                items.remove(pos);
            }
            Ok(Some(Val::Null))
        }
        "Find" => {
            let needle = args.first().copied().unwrap_or(Val::Null);
            let snapshot = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { items, .. }) => items.clone(),
                _ => Vec::new(),
            };
            let pos = snapshot
                .iter()
                .position(|&v| vm.values_equal(v, needle, interner, program))
                .map(|i| i as i64)
                .unwrap_or(-1);
            Ok(Some(Val::Int(pos)))
        }
        "Contains" => {
            let needle = args.first().copied().unwrap_or(Val::Null);
            let snapshot = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { items, .. }) => items.clone(),
                _ => Vec::new(),
            };
            let found = snapshot
                .iter()
                .any(|&v| vm.values_equal(v, needle, interner, program));
            Ok(Some(Val::Bool(found)))
        }
        "Clear" => {
            if let Some(Some(HeapObject::Array { items, .. })) = vm.heap.get_mut(oid.0 as usize) {
                items.clear();
            }
            Ok(Some(Val::Null))
        }
        "GetRandomIndex" => {
            let len = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { items, .. }) => items.len(),
                _ => 0,
            };
            if len == 0 {
                Ok(Some(Val::Int(-1)))
            } else {
                Ok(Some(Val::Int(ctx.random_int(0, len as i64))))
            }
        }
        "GetRandomElement" => {
            let len = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { items, .. }) => items.len(),
                _ => 0,
            };
            if len == 0 {
                Ok(Some(Val::Null))
            } else {
                let idx = ctx.random_int(0, len as i64) as usize;
                let out = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                    Some(HeapObject::Array { items, .. }) => {
                        items.get(idx).copied().unwrap_or(Val::Null)
                    }
                    _ => Val::Null,
                };
                Ok(Some(out))
            }
        }
        "Sort" => {
            let reverse = args
                .first()
                .is_some_and(|v| vm.val_is_truthy(*v, interner));
            let mut snapshot = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Array { items, .. }) => items.clone(),
                _ => Vec::new(),
            };
            snapshot.sort_by(|&a, &b| {
                let ord = compare_vals(a, b, vm, interner, program);
                if reverse { ord.reverse() } else { ord }
            });
            if let Some(Some(HeapObject::Array { items, .. })) = vm.heap.get_mut(oid.0 as usize) {
                *items = snapshot;
            }
            Ok(Some(Val::Null))
        }
        "Invert" => {
            if let Some(Some(HeapObject::Array { items, .. })) = vm.heap.get_mut(oid.0 as usize) {
                items.reverse();
            }
            Ok(Some(Val::Null))
        }
        "Resize" => {
            let new_len = (args.first().map_or(0, |v| v.as_i64()).max(0) as usize)
                .min(MAX_CONTAINER_LEN);
            if let Some(Some(HeapObject::Array { elem_type, items })) =
                vm.heap.get_mut(oid.0 as usize)
            {
                let fill = default_val_for_type(elem_type, interner);
                items.resize(new_len, fill);
            }
            Ok(Some(Val::Null))
        }
        "Copy" => {
            if let Some(&Val::Obj(src_id)) = args.first() {
                let copied = match vm.heap.get(src_id.0 as usize).and_then(Option::as_ref) {
                    Some(HeapObject::Array { items, .. }) => items.clone(),
                    _ => Vec::new(),
                };
                if let Some(Some(HeapObject::Array { items, .. })) =
                    vm.heap.get_mut(oid.0 as usize)
                {
                    *items = copied;
                }
                Ok(Some(Val::Obj(oid)))
            } else {
                // 0-arg Copy(): return a fresh shallow clone
                let (elem_type, items) =
                    match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                        Some(HeapObject::Array { elem_type, items }) => {
                            (elem_type.clone(), items.clone())
                        }
                        _ => (String::new(), Vec::new()),
                    };
                let clone_id = vm.alloc_obj(HeapObject::Array { elem_type, items })?;
                Ok(Some(Val::Obj(clone_id)))
            }
        }
        _ => Ok(None),
    }
}

fn compare_vals(
    a: Val,
    b: Val,
    vm: &VmCore,
    interner: &StringInterner,
    program: &RuntimeProgram,
) -> Ordering {
    match (a, b) {
        (Val::Int(x), Val::Int(y)) => x.cmp(&y),
        (Val::Float(_), Val::Int(_))
        | (Val::Int(_), Val::Float(_))
        | (Val::Float(_), Val::Float(_)) => a.as_f64().total_cmp(&b.as_f64()),
        (Val::StaticStr(_), _)
        | (_, Val::StaticStr(_))
        | (Val::DynStr(_), _)
        | (_, Val::DynStr(_)) => {
            let sa = vm.val_to_string(a, interner, program);
            let sb = vm.val_to_string(b, interner, program);
            sa.cmp(&sb)
        }
        (Val::Bool(x), Val::Bool(y)) => x.cmp(&y),
        _ => Ordering::Equal,
    }
}

fn eval_map_method(
    vm: &mut VmCore,
    oid: ObjId,
    method: &str,
    args: &[Val],
    interner: &StringInterner,
    _program: &RuntimeProgram,
) -> Result<Option<Val>, VmExecError> {
    match method {
        "Insert" => {
            let k = vm.val_to_map_key(args.first().copied().unwrap_or(Val::Null), interner);
            let v = args.get(1).copied().unwrap_or(Val::Null);
            let inserted = if let Some(Some(HeapObject::Map { entries, .. })) =
                vm.heap.get_mut(oid.0 as usize)
            {
                if entries.iter().any(|(ek, _)| *ek == k) || entries.len() >= MAX_CONTAINER_LEN {
                    false
                } else {
                    entries.push((k, v));
                    true
                }
            } else {
                false
            };
            Ok(Some(Val::Bool(inserted)))
        }
        "Set" => {
            let k = vm.val_to_map_key(args.first().copied().unwrap_or(Val::Null), interner);
            let v = args.get(1).copied().unwrap_or(Val::Null);
            if let Some(Some(HeapObject::Map { entries, .. })) = vm.heap.get_mut(oid.0 as usize) {
                if let Some(e) = entries.iter_mut().find(|(ek, _)| *ek == k) {
                    e.1 = v;
                } else if entries.len() < MAX_CONTAINER_LEN {
                    entries.push((k, v));
                }
            }
            Ok(Some(Val::Null))
        }
        "Get" => {
            let k = vm.val_to_map_key(args.first().copied().unwrap_or(Val::Null), interner);
            let out = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Map {
                    val_type, entries, ..
                }) => entries
                    .iter()
                    .find(|(ek, _)| *ek == k)
                    .map(|(_, v)| *v)
                    .unwrap_or_else(|| default_val_for_type(val_type, interner)),
                _ => Val::Null,
            };
            Ok(Some(out))
        }
        "Contains" => {
            let k = vm.val_to_map_key(args.first().copied().unwrap_or(Val::Null), interner);
            let has = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Map { entries, .. }) => entries.iter().any(|(ek, _)| *ek == k),
                _ => false,
            };
            Ok(Some(Val::Bool(has)))
        }
        "Remove" => {
            let k = vm.val_to_map_key(args.first().copied().unwrap_or(Val::Null), interner);
            if let Some(Some(HeapObject::Map { entries, .. })) = vm.heap.get_mut(oid.0 as usize)
                && let Some(pos) = entries.iter().position(|(ek, _)| *ek == k)
            {
                entries.remove(pos);
            }
            Ok(Some(Val::Null))
        }
        "RemoveElement" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            if i >= 0
                && let Some(Some(HeapObject::Map { entries, .. })) =
                    vm.heap.get_mut(oid.0 as usize)
                && (i as usize) < entries.len()
            {
                entries.remove(i as usize);
            }
            Ok(Some(Val::Null))
        }
        "Count" => {
            let n = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Map { entries, .. }) => entries.len() as i64,
                _ => 0,
            };
            Ok(Some(Val::Int(n)))
        }
        "Clear" => {
            if let Some(Some(HeapObject::Map { entries, .. })) = vm.heap.get_mut(oid.0 as usize) {
                entries.clear();
            }
            Ok(Some(Val::Null))
        }
        "GetKey" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            let key_opt = if i >= 0
                && let Some(Some(HeapObject::Map { entries, .. })) = vm.heap.get(oid.0 as usize)
            {
                entries.get(i as usize).map(|(k, _)| k.clone())
            } else {
                None
            };
            Ok(Some(
                key_opt
                    .map(|k| vm.map_key_to_val(&k))
                    .unwrap_or(Val::Null),
            ))
        }
        "GetElement" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            let out = if i >= 0
                && let Some(Some(HeapObject::Map { entries, .. })) = vm.heap.get(oid.0 as usize)
            {
                entries.get(i as usize).map(|(_, v)| *v).unwrap_or(Val::Null)
            } else {
                Val::Null
            };
            Ok(Some(out))
        }
        "GetKeyArray" => {
            let (key_type, keys): (String, Vec<MapKey>) =
                match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                    Some(HeapObject::Map {
                        key_type, entries, ..
                    }) => (
                        key_type.clone(),
                        entries.iter().map(|(k, _)| k.clone()).collect(),
                    ),
                    _ => (String::new(), Vec::new()),
                };
            let root_mark = vm.root_mark();
            let res = (|| -> Result<Option<Val>, VmExecError> {
                let mut items = Vec::with_capacity(keys.len());
                for k in &keys {
                    let kv = vm.map_key_to_val(k);
                    vm.pin_val(kv);
                    items.push(kv);
                }
                let arr_id = vm.alloc_obj(HeapObject::Array {
                    elem_type: key_type,
                    items,
                })?;
                Ok(Some(Val::Obj(arr_id)))
            })();
            vm.truncate_roots(root_mark);
            res
        }
        "GetValueArray" => {
            let (val_type, items): (String, Vec<Val>) =
                match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                    Some(HeapObject::Map {
                        val_type, entries, ..
                    }) => (val_type.clone(), entries.iter().map(|(_, v)| *v).collect()),
                    _ => (String::new(), Vec::new()),
                };
            let arr_id = vm.alloc_obj(HeapObject::Array {
                elem_type: val_type,
                items,
            })?;
            Ok(Some(Val::Obj(arr_id)))
        }
        _ => Ok(None),
    }
}

fn eval_set_method(
    vm: &mut VmCore,
    oid: ObjId,
    method: &str,
    args: &[Val],
    interner: &StringInterner,
    program: &RuntimeProgram,
) -> Result<Option<Val>, VmExecError> {
    match method {
        "Insert" => {
            let val = args.first().copied().unwrap_or(Val::Null);
            let snapshot = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Set { items, .. }) => items.clone(),
                _ => Vec::new(),
            };
            if snapshot
                .iter()
                .any(|&v| vm.values_equal(v, val, interner, program))
            {
                return Ok(Some(Val::Int(-1)));
            }
            let idx = if let Some(Some(HeapObject::Set { items, .. })) =
                vm.heap.get_mut(oid.0 as usize)
            {
                if items.len() < MAX_CONTAINER_LEN {
                    let i = items.len() as i64;
                    items.push(val);
                    i
                } else {
                    -1
                }
            } else {
                -1
            };
            Ok(Some(Val::Int(idx)))
        }
        "Remove" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            if i >= 0
                && let Some(Some(HeapObject::Set { items, .. })) = vm.heap.get_mut(oid.0 as usize)
                && (i as usize) < items.len()
            {
                items.remove(i as usize);
            }
            Ok(Some(Val::Null))
        }
        "RemoveItem" => {
            let needle = args.first().copied().unwrap_or(Val::Null);
            let snapshot = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Set { items, .. }) => items.clone(),
                _ => Vec::new(),
            };
            if let Some(pos) = snapshot
                .iter()
                .position(|&v| vm.values_equal(v, needle, interner, program))
                && let Some(Some(HeapObject::Set { items, .. })) = vm.heap.get_mut(oid.0 as usize)
                && pos < items.len()
            {
                items.remove(pos);
            }
            Ok(Some(Val::Null))
        }
        "Find" => {
            let needle = args.first().copied().unwrap_or(Val::Null);
            let snapshot = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Set { items, .. }) => items.clone(),
                _ => Vec::new(),
            };
            let pos = snapshot
                .iter()
                .position(|&v| vm.values_equal(v, needle, interner, program))
                .map(|i| i as i64)
                .unwrap_or(-1);
            Ok(Some(Val::Int(pos)))
        }
        "Contains" => {
            let needle = args.first().copied().unwrap_or(Val::Null);
            let snapshot = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Set { items, .. }) => items.clone(),
                _ => Vec::new(),
            };
            let found = snapshot
                .iter()
                .any(|&v| vm.values_equal(v, needle, interner, program));
            Ok(Some(Val::Bool(found)))
        }
        "Count" => {
            let n = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::Set { items, .. }) => items.len() as i64,
                _ => 0,
            };
            Ok(Some(Val::Int(n)))
        }
        "Clear" => {
            if let Some(Some(HeapObject::Set { items, .. })) = vm.heap.get_mut(oid.0 as usize) {
                items.clear();
            }
            Ok(Some(Val::Null))
        }
        "Get" => {
            let i = args.first().map_or(-1, |v| v.as_i64());
            let out = if i >= 0
                && let Some(Some(HeapObject::Set { items, .. })) = vm.heap.get(oid.0 as usize)
            {
                items.get(i as usize).copied().unwrap_or(Val::Null)
            } else {
                Val::Null
            };
            Ok(Some(out))
        }
        _ => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// String Methods & PrintFormat
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn eval_string_method(
    vm: &mut VmCore,
    receiver: Val,
    recv_lvalue: Option<&LValue>,
    method: &str,
    args: &[Val],
    arg_lvalues: &[Option<LValue>],
    is_stmt_expr: bool,
    locals: &mut [Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
) -> Result<Option<Val>, VmExecError> {
    let s = vm.val_to_string(receiver, interner, program);
    match method {
        "Length" => Ok(Some(Val::Int(s.chars().count() as i64))),
        "Substring" => {
            let start = args.first().map_or(0, |v| v.as_i64()).max(0) as usize;
            let chars: Vec<char> = s.chars().collect();
            if start >= chars.len() {
                return Ok(Some(vm.push_dyn_str(String::new())));
            }
            let len = args
                .get(1)
                .map(|v| v.as_i64().max(0) as usize)
                .unwrap_or(chars.len() - start);
            let end = start.saturating_add(len).min(chars.len());
            let sub: String = chars[start..end].iter().collect();
            Ok(Some(vm.push_dyn_str(sub)))
        }
        "Contains" => {
            let needle = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            Ok(Some(Val::Bool(s.contains(&needle))))
        }
        "IndexOf" => {
            let needle = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let pos = s
                .find(&needle)
                .map(|byte_idx| s[..byte_idx].chars().count() as i64)
                .unwrap_or(-1);
            Ok(Some(Val::Int(pos)))
        }
        "IndexOfFrom" => {
            let from = args.first().map_or(0, |v| v.as_i64()).max(0) as usize;
            let needle = args
                .get(1)
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let start_byte = s
                .char_indices()
                .nth(from)
                .map(|(b, _)| b)
                .unwrap_or(s.len());
            let pos = if start_byte <= s.len() {
                s[start_byte..]
                    .find(&needle)
                    .map(|rel| (from + s[start_byte..start_byte + rel].chars().count()) as i64)
                    .unwrap_or(-1)
            } else {
                -1
            };
            Ok(Some(Val::Int(pos)))
        }
        "LastIndexOf" => {
            let needle = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let pos = s
                .rfind(&needle)
                .map(|byte_idx| s[..byte_idx].chars().count() as i64)
                .unwrap_or(-1);
            Ok(Some(Val::Int(pos)))
        }
        "ToLower" => {
            let lowered = s.to_lowercase();
            let val = vm.push_dyn_str(lowered);
            if is_stmt_expr
                && let Some(lv) = recv_lvalue
            {
                vm.write_lvalue(lv, val, locals, interner);
            }
            Ok(Some(val))
        }
        "ToUpper" => {
            let uppered = s.to_uppercase();
            let val = vm.push_dyn_str(uppered);
            if is_stmt_expr
                && let Some(lv) = recv_lvalue
            {
                vm.write_lvalue(lv, val, locals, interner);
            }
            Ok(Some(val))
        }
        "Trim" => Ok(Some(vm.push_dyn_str(s.trim().to_string()))),
        "Split" => {
            let delim = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let parts: Vec<String> = if delim.is_empty() {
                vec![s]
            } else {
                s.split(&delim).map(str::to_string).collect()
            };
            let mut vals = Vec::with_capacity(parts.len().min(MAX_CONTAINER_LEN));
            let root_mark = vm.root_mark();
            let res = (|| -> Result<Option<Val>, VmExecError> {
                for p in parts.into_iter().take(MAX_CONTAINER_LEN) {
                    let dv = vm.push_dyn_str(p);
                    vm.pin_val(dv);
                    vals.push(dv);
                }
                // Support 2-arg Enforce idiom `str.Split(",", outArr)` AND 1-arg `str.Split(",")`
                if let Some(&arg1) = args.get(1) {
                    if let Val::Obj(arr_id) = arg1
                        && let Some(Some(HeapObject::Array { items, .. })) =
                            vm.heap.get_mut(arr_id.0 as usize)
                    {
                        *items = vals;
                        return Ok(Some(Val::Obj(arr_id)));
                    }
                    let arr_id = vm.alloc_obj(HeapObject::Array {
                        elem_type: "string".to_string(),
                        items: vals,
                    })?;
                    if let Some(Some(lv)) = arg_lvalues.get(1) {
                        vm.write_lvalue(lv, Val::Obj(arr_id), locals, interner);
                    }
                    Ok(Some(Val::Obj(arr_id)))
                } else {
                    let arr_id = vm.alloc_obj(HeapObject::Array {
                        elem_type: "string".to_string(),
                        items: vals,
                    })?;
                    Ok(Some(Val::Obj(arr_id)))
                }
            })();
            vm.truncate_roots(root_mark);
            res
        }
        "Replace" => {
            let from = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let to = args
                .get(1)
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let replaced = if from.is_empty() {
                s
            } else {
                // Guard against exponential expansion during Replace
                let matches = s.matches(&from).count();
                let est = s
                    .len()
                    .saturating_add(matches.saturating_mul(to.len().saturating_sub(from.len())));
                if est > MAX_STRING_LEN {
                    s
                } else {
                    s.replace(&from, &to)
                }
            };
            let val = vm.push_dyn_str(replaced);
            if is_stmt_expr
                && let Some(lv) = recv_lvalue
            {
                vm.write_lvalue(lv, val, locals, interner);
            }
            Ok(Some(val))
        }
        "ToInt" => {
            let trimmed = s.trim();
            let parsed = if let Some(hex) =
                trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X"))
            {
                i64::from_str_radix(hex, 16).unwrap_or(0)
            } else {
                trimmed
                    .parse::<i64>()
                    .or_else(|_| trimmed.parse::<f64>().map(|f| f as i64))
                    .unwrap_or(0)
            };
            Ok(Some(Val::Int(parsed)))
        }
        "ToFloat" => {
            let parsed = s.trim().parse::<f64>().unwrap_or(0.0);
            Ok(Some(Val::Float(if parsed.is_finite() { parsed } else { 0.0 })))
        }
        "Get" => {
            let idx = args.first().map_or(-1, |v| v.as_i64());
            let out = if idx >= 0 {
                s.chars()
                    .nth(idx as usize)
                    .map(|c| c.to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            Ok(Some(vm.push_dyn_str(out)))
        }
        "ToVector" => Ok(Some(Val::Vec3(
            parse_vector_literal(&s).unwrap_or([0.0, 0.0, 0.0]),
        ))),
        "ToType" => Ok(Some(
            program
                .lookup_class(s.trim())
                .map(Val::ClassType)
                .unwrap_or(Val::Null),
        )),
        "ToString" => Ok(Some(receiver)),
        _ => Ok(None),
    }
}

pub(crate) fn format_enforce_string(
    fmt: &str,
    args: &[Val],
    vm: &VmCore,
    interner: &StringInterner,
    program: &RuntimeProgram,
) -> String {
    let rendered_args: Vec<String> = args
        .iter()
        .map(|v| vm.val_to_string(*v, interner, program))
        .collect();
    let mut out = String::with_capacity(fmt.len() + 16);
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0usize;
    let mut seq_idx = 0usize;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if next == '%' {
                out.push('%');
                i += 2;
                continue;
            }
            if let Some(digit) = next.to_digit(10)
                && digit >= 1
            {
                if let Some(arg_s) = rendered_args.get((digit - 1) as usize) {
                    out.push_str(arg_s);
                }
                i += 2;
                continue;
            }
            if matches!(next, 's' | 'd' | 'i' | 'f' | 'v') {
                if let Some(arg_s) = rendered_args.get(seq_idx) {
                    out.push_str(arg_s);
                    seq_idx += 1;
                }
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
        if out.len() >= MAX_STRING_LEN {
            break;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Math Methods
// ---------------------------------------------------------------------------

fn eval_math_method(method: &str, args: &[Val], ctx: &mut VmExecContext) -> Option<Val> {
    match method {
        "RandomInt" => {
            let lo = args.first().map_or(0, |v| v.as_i64());
            let hi = args.get(1).map_or(lo, |v| v.as_i64());
            Some(Val::Int(ctx.random_int(lo, hi)))
        }
        "RandomIntInclusive" => {
            let lo = args.first().map_or(0, |v| v.as_i64());
            let hi = args.get(1).map_or(lo, |v| v.as_i64());
            Some(Val::Int(ctx.random_int(lo, hi.saturating_add(1))))
        }
        "RandomFloat" => {
            let lo = args.first().map_or(0.0, |v| v.as_f64());
            let hi = args.get(1).map_or(lo, |v| v.as_f64());
            Some(Val::Float(ctx.random_float(lo, hi, false)))
        }
        "RandomFloatInclusive" => {
            let lo = args.first().map_or(0.0, |v| v.as_f64());
            let hi = args.get(1).map_or(lo, |v| v.as_f64());
            Some(Val::Float(ctx.random_float(lo, hi, true)))
        }
        "RandomFloat01" => Some(Val::Float(ctx.random_float(0.0, 1.0, true))),
        "AbsInt" => Some(Val::Int(args.first().map_or(0, |v| v.as_i64()).wrapping_abs())),
        "AbsFloat" => Some(Val::Float(args.first().map_or(0.0, |v| v.as_f64()).abs())),
        "Min" => {
            let a = args.first().copied().unwrap_or(Val::Int(0));
            let b = args.get(1).copied().unwrap_or(Val::Int(0));
            if matches!(a, Val::Int(_)) && matches!(b, Val::Int(_)) {
                Some(Val::Int(a.as_i64().min(b.as_i64())))
            } else {
                Some(Val::Float(a.as_f64().min(b.as_f64())))
            }
        }
        "Max" => {
            let a = args.first().copied().unwrap_or(Val::Int(0));
            let b = args.get(1).copied().unwrap_or(Val::Int(0));
            if matches!(a, Val::Int(_)) && matches!(b, Val::Int(_)) {
                Some(Val::Int(a.as_i64().max(b.as_i64())))
            } else {
                Some(Val::Float(a.as_f64().max(b.as_f64())))
            }
        }
        "Clamp" => {
            let v = args.first().copied().unwrap_or(Val::Float(0.0));
            let lo = args.get(1).copied().unwrap_or(Val::Float(0.0));
            let hi = args.get(2).copied().unwrap_or(Val::Float(1.0));
            if matches!(v, Val::Int(_)) && matches!(lo, Val::Int(_)) && matches!(hi, Val::Int(_)) {
                let (a, b) = (lo.as_i64(), hi.as_i64());
                let (mn, mx) = if a <= b { (a, b) } else { (b, a) };
                Some(Val::Int(v.as_i64().clamp(mn, mx)))
            } else {
                let (a, b) = (lo.as_f64(), hi.as_f64());
                let (mn, mx) = if a <= b { (a, b) } else { (b, a) };
                Some(Val::Float(v.as_f64().clamp(mn, mx)))
            }
        }
        "Floor" => Some(Val::Float(args.first().map_or(0.0, |v| v.as_f64()).floor())),
        "Ceil" => Some(Val::Float(args.first().map_or(0.0, |v| v.as_f64()).ceil())),
        "Round" => Some(Val::Float(args.first().map_or(0.0, |v| v.as_f64()).round())),
        "Sqrt" => {
            let x = args.first().map_or(0.0, |v| v.as_f64());
            Some(Val::Float(if x <= 0.0 { 0.0 } else { x.sqrt() }))
        }
        "Pow" => {
            let a = args.first().map_or(0.0, |v| v.as_f64());
            let b = args.get(1).map_or(1.0, |v| v.as_f64());
            let r = a.powf(b);
            Some(Val::Float(if r.is_finite() { r } else { 0.0 }))
        }
        "Sin" => Some(Val::Float(args.first().map_or(0.0, |v| v.as_f64()).sin())),
        "Cos" => Some(Val::Float(args.first().map_or(0.0, |v| v.as_f64()).cos())),
        "Tan" => Some(Val::Float(args.first().map_or(0.0, |v| v.as_f64()).tan())),
        "Asin" => Some(Val::Float(
            args.first().map_or(0.0, |v| v.as_f64()).clamp(-1.0, 1.0).asin(),
        )),
        "Acos" => Some(Val::Float(
            args.first().map_or(0.0, |v| v.as_f64()).clamp(-1.0, 1.0).acos(),
        )),
        "Atan" => Some(Val::Float(args.first().map_or(0.0, |v| v.as_f64()).atan())),
        "Atan2" => {
            let y = args.first().map_or(0.0, |v| v.as_f64());
            let x = args.get(1).map_or(0.0, |v| v.as_f64());
            Some(Val::Float(y.atan2(x)))
        }
        "Lerp" => {
            let a = args.first().map_or(0.0, |v| v.as_f64());
            let b = args.get(1).map_or(0.0, |v| v.as_f64());
            let t = args.get(2).map_or(0.0, |v| v.as_f64());
            Some(Val::Float(a + (b - a) * t))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Vector Methods
// ---------------------------------------------------------------------------

fn eval_vector_static(
    vm: &VmCore,
    method: &str,
    args: &[Val],
    interner: &StringInterner,
) -> Option<Val> {
    let a = args
        .first()
        .and_then(|v| vm.val_to_vec3(*v, interner))
        .unwrap_or([0.0; 3]);
    let b = args
        .get(1)
        .and_then(|v| vm.val_to_vec3(*v, interner))
        .unwrap_or([0.0; 3]);
    match method {
        "Distance" => {
            let dx = f64::from(a[0] - b[0]);
            let dy = f64::from(a[1] - b[1]);
            let dz = f64::from(a[2] - b[2]);
            Some(Val::Float((dx * dx + dy * dy + dz * dz).sqrt()))
        }
        "DistanceSq" => {
            let dx = f64::from(a[0] - b[0]);
            let dy = f64::from(a[1] - b[1]);
            let dz = f64::from(a[2] - b[2]);
            Some(Val::Float(dx * dx + dy * dy + dz * dz))
        }
        "Distance2D" => {
            let dx = f64::from(a[0] - b[0]);
            let dz = f64::from(a[2] - b[2]);
            Some(Val::Float((dx * dx + dz * dz).sqrt()))
        }
        "Dot" => Some(Val::Float(
            f64::from(a[0]) * f64::from(b[0])
                + f64::from(a[1]) * f64::from(b[1])
                + f64::from(a[2]) * f64::from(b[2]),
        )),
        _ => None,
    }
}

fn eval_vector_instance(
    vm: &mut VmCore,
    v: [f32; 3],
    recv_lvalue: Option<&LValue>,
    method: &str,
    args: &[Val],
    locals: &mut [Val],
    interner: &StringInterner,
) -> Option<Val> {
    match method {
        "Length" => {
            let len = (f64::from(v[0]).powi(2)
                + f64::from(v[1]).powi(2)
                + f64::from(v[2]).powi(2))
            .sqrt();
            Some(Val::Float(len))
        }
        "LengthSq" => {
            let len_sq =
                f64::from(v[0]).powi(2) + f64::from(v[1]).powi(2) + f64::from(v[2]).powi(2);
            Some(Val::Float(len_sq))
        }
        "Normalized" => {
            let len = (f64::from(v[0]).powi(2)
                + f64::from(v[1]).powi(2)
                + f64::from(v[2]).powi(2))
            .sqrt();
            if len <= 1e-12 {
                Some(Val::Vec3([0.0, 0.0, 0.0]))
            } else {
                Some(Val::Vec3([
                    (f64::from(v[0]) / len) as f32,
                    (f64::from(v[1]) / len) as f32,
                    (f64::from(v[2]) / len) as f32,
                ]))
            }
        }
        "Normalize" => {
            let len = (f64::from(v[0]).powi(2)
                + f64::from(v[1]).powi(2)
                + f64::from(v[2]).powi(2))
            .sqrt();
            let norm = if len <= 1e-12 {
                [0.0, 0.0, 0.0]
            } else {
                [
                    (f64::from(v[0]) / len) as f32,
                    (f64::from(v[1]) / len) as f32,
                    (f64::from(v[2]) / len) as f32,
                ]
            };
            if let Some(lv) = recv_lvalue {
                vm.write_lvalue(lv, Val::Vec3(norm), locals, interner);
            }
            Some(Val::Float(len))
        }
        "Dot" => {
            let b = args
                .first()
                .and_then(|x| vm.val_to_vec3(*x, interner))
                .unwrap_or([0.0; 3]);
            Some(Val::Float(
                f64::from(v[0]) * f64::from(b[0])
                    + f64::from(v[1]) * f64::from(b[1])
                    + f64::from(v[2]) * f64::from(b[2]),
            ))
        }
        "Distance" => {
            let b = args
                .first()
                .and_then(|x| vm.val_to_vec3(*x, interner))
                .unwrap_or([0.0; 3]);
            let dx = f64::from(v[0] - b[0]);
            let dy = f64::from(v[1] - b[1]);
            let dz = f64::from(v[2] - b[2]);
            Some(Val::Float((dx * dx + dy * dy + dz * dz).sqrt()))
        }
        "DistanceSq" => {
            let b = args
                .first()
                .and_then(|x| vm.val_to_vec3(*x, interner))
                .unwrap_or([0.0; 3]);
            let dx = f64::from(v[0] - b[0]);
            let dy = f64::from(v[1] - b[1]);
            let dz = f64::from(v[2] - b[2]);
            Some(Val::Float(dx * dx + dy * dy + dz * dz))
        }
        "ToString" => {
            let beautify = args
                .first()
                .is_some_and(|a| vm.val_is_truthy(*a, interner));
            let s = if beautify {
                format!("<{}, {}, {}>", v[0], v[1], v[2])
            } else {
                format!("{} {} {}", v[0], v[1], v[2])
            };
            Some(vm.push_dyn_str(s))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Engine Singletons: CGame, World, Hive, CEApi, RPCManager, CallQueue
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn eval_game_method(
    vm: &mut VmCore,
    method: &str,
    args: &[Val],
    arg_lvalues: &[Option<LValue>],
    locals: &mut [Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    match method {
        "GetWorld" => Ok(Some(Val::Builtin(BuiltinRef::World))),
        "GetCallQueue" => Ok(Some(Val::Builtin(BuiltinRef::CallQueue))),
        "GetMission" => Ok(Some(vm.mission_instance.map(Val::Obj).unwrap_or(Val::Null))),
        "GetTime" => Ok(Some(Val::Int(ctx.game_time_ms as i64))),
        "GetTickTime" => Ok(Some(Val::Float(ctx.game_time_ms as f64 / 1000.0))),
        "IsServer" | "IsDedicatedServer" | "IsMultiplayer" => Ok(Some(Val::Bool(true))),
        "IsClient" => Ok(Some(Val::Bool(false))),
        "CreateRandomPlayer" => Ok(Some(vm.push_dyn_str("SurvivorM_Mirek".to_string()))),
        "GetWorldName" => {
            let wname = vm.push_dyn_str("chernarusplus".to_string());
            if let Some(Some(lv)) = arg_lvalues.first() {
                vm.write_lvalue(lv, wname, locals, interner);
            }
            Ok(Some(wname))
        }
        "CreatePlayer" => {
            // CreatePlayer(PlayerIdentity identity, string name, vector pos, float radius, string type)
            let identity_oid = match args.first().copied() {
                Some(Val::Obj(id)) => Some(id),
                Some(Val::Builtin(BuiltinRef::HookIdentity)) => {
                    let id = vm.alloc_obj(HeapObject::Identity(IdentityObj {
                        uid: ctx.player_uid.clone(),
                        plain_id: ctx.player_uid.clone(),
                        name: if ctx.player_name.is_empty() {
                            ctx.player_uid.clone()
                        } else {
                            ctx.player_name.clone()
                        },
                        player_id: (vm.players.len() as i32) + 1,
                    }))?;
                    Some(id)
                }
                _ => None,
            };
            let char_name = args
                .get(1)
                .map(|v| vm.val_to_string(*v, interner, program))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "SurvivorM_Mirek".to_string());
            let pos = args
                .get(2)
                .and_then(|v| vm.val_to_vec3(*v, interner))
                .unwrap_or(ctx.player_position);

            let pb_cls = program.builtins.player_base;
            let field_count = program.classes[pb_cls.0 as usize].fields.len();
            let mut fields = vec![Val::Null; field_count];
            for (idx, f) in program.classes[pb_cls.0 as usize].fields.iter().enumerate() {
                fields[idx] = default_val_for_type(&f.resolved_type.name, interner);
            }
            let pid = vm.alloc_obj(HeapObject::GameEntity(GameEntityObj {
                class_id: pb_cls,
                classname: char_name.clone(),
                kind: GameEntityKind::Player,
                position: pos,
                orientation: [0.0; 3],
                health01: 1.0,
                max_health: 100.0,
                allow_damage: true,
                identity: identity_oid,
                attachments: Vec::new(),
                inventory: Vec::new(),
                quickbar: Vec::new(),
                alive: true,
                is_hook_player: true,
                fields,
            }))?;
            vm.players.push(pid);
            vm.init_entity_script_fields(pid, pb_cls, program, interner, ctx)?;
            ctx.player_position = pos;
            ctx.spawned_objects.push((char_name, pos));
            Ok(Some(Val::Obj(pid)))
        }
        "SelectPlayer" => {
            // SelectPlayer(PlayerIdentity identity, Man player)
            let uid = match args.first().copied() {
                Some(Val::Obj(id)) => match vm.heap.get(id.0 as usize).and_then(Option::as_ref) {
                    Some(HeapObject::Identity(ident)) => Some(ident.uid.clone()),
                    _ => None,
                },
                Some(Val::Builtin(BuiltinRef::HookIdentity)) => Some(ctx.player_uid.clone()),
                _ => None,
            };
            if let Some(u) = uid {
                ctx.selected_player_uid = Some(u);
            }
            if let Some(&Val::Obj(pid)) = args.get(1) {
                vm.hook_player_obj = Some(pid);
                if !vm.players.contains(&pid) {
                    vm.players.push(pid);
                }
            }
            Ok(Some(Val::Null))
        }
        "CreateObject" | "CreateObjectEx" => {
            let classname = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let pos = args
                .get(1)
                .and_then(|v| vm.val_to_vec3(*v, interner))
                .unwrap_or([0.0; 3]);
            let cid = program
                .lookup_class(&classname)
                .unwrap_or(program.builtins.item_base);
            let field_count = program.classes[cid.0 as usize].fields.len();
            let mut fields = vec![Val::Null; field_count];
            for (idx, f) in program.classes[cid.0 as usize].fields.iter().enumerate() {
                fields[idx] = default_val_for_type(&f.resolved_type.name, interner);
            }
            let oid = vm.alloc_obj(HeapObject::GameEntity(GameEntityObj {
                class_id: cid,
                classname: classname.clone(),
                kind: GameEntityKind::WorldObject,
                position: pos,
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
            }))?;
            vm.world_objects.push(oid);
            vm.init_entity_script_fields(oid, cid, program, interner, ctx)?;
            if !classname.is_empty() {
                ctx.spawned_objects.push((classname, pos));
            }
            Ok(Some(Val::Obj(oid)))
        }
        "ObjectDelete" => {
            if let Some(&Val::Obj(oid)) = args.first() {
                if let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get(oid.0 as usize) {
                    ctx.deleted_objects.push(e.classname.clone());
                }
                vm.players.retain(|&p| p != oid);
                vm.world_objects.retain(|&w| w != oid);
                vm.free_obj(oid);
            }
            Ok(Some(Val::Null))
        }
        "GetPlayers" => {
            let player_vals: Vec<Val> = vm.players.iter().copied().map(Val::Obj).collect();
            if let Some(&Val::Obj(arr_id)) = args.first()
                && let Some(Some(HeapObject::Array { items, .. })) =
                    vm.heap.get_mut(arr_id.0 as usize)
            {
                *items = player_vals;
                return Ok(Some(Val::Null));
            }
            let arr_id = vm.alloc_obj(HeapObject::Array {
                elem_type: "Man".to_string(),
                items: player_vals,
            })?;
            if let Some(Some(lv)) = arg_lvalues.first() {
                vm.write_lvalue(lv, Val::Obj(arr_id), locals, interner);
                Ok(Some(Val::Null))
            } else {
                Ok(Some(Val::Obj(arr_id)))
            }
        }
        "ConfigIsExisting" => Ok(Some(Val::Bool(false))),
        "ConfigGetInt" => Ok(Some(Val::Int(0))),
        "ConfigGetText" => Ok(Some(Val::Bool(false))),
        _ => Ok(None),
    }
}

fn eval_world_method(
    vm: &mut VmCore,
    method: &str,
    args: &[Val],
    arg_lvalues: &[Option<LValue>],
    locals: &mut [Val],
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Option<Val> {
    match method {
        "GetDate" => {
            let vals = [
                Val::Int(i64::from(ctx.world_date.year)),
                Val::Int(i64::from(ctx.world_date.month)),
                Val::Int(i64::from(ctx.world_date.day)),
                Val::Int(i64::from(ctx.world_date.hour)),
                Val::Int(i64::from(ctx.world_date.minute)),
            ];
            for (lv_opt, val) in arg_lvalues.iter().zip(vals) {
                if let Some(lv) = lv_opt {
                    vm.write_lvalue(lv, val, locals, interner);
                }
            }
            Some(Val::Null)
        }
        "SetDate" => {
            if args.len() >= 5 {
                let candidate = WorldDate::new(
                    args[0].as_i64() as i32,
                    args[1].as_i64() as i32,
                    args[2].as_i64() as i32,
                    args[3].as_i64() as i32,
                    args[4].as_i64() as i32,
                );
                if candidate.is_valid() {
                    ctx.world_date = candidate;
                    ctx.date_changed = true;
                }
            }
            Some(Val::Null)
        }
        "GetWorldName" => Some(vm.push_dyn_str("chernarusplus".to_string())),
        _ => None,
    }
}

fn eval_hive_method(method: &str, ctx: &mut VmExecContext) -> Option<Val> {
    match method {
        "InitOffline" => {
            ctx.hive_initialized = true;
            ctx.hive_online = false;
            Some(Val::Null)
        }
        "InitOnline" => {
            ctx.hive_initialized = true;
            ctx.hive_online = true;
            Some(Val::Null)
        }
        "InitSandbox" => {
            ctx.hive_initialized = true;
            Some(Val::Null)
        }
        _ => None,
    }
}

fn eval_ce_api_method(
    vm: &VmCore,
    method: &str,
    args: &[Val],
    interner: &StringInterner,
    program: &RuntimeProgram,
    ctx: &mut VmExecContext,
) -> Option<Val> {
    let summary = if args.is_empty() {
        method.to_string()
    } else {
        let first = vm.val_to_string(args[0], interner, program);
        format!("{method}({first})")
    };
    ctx.ce_api_calls.push(summary);
    match method {
        "CountTotal" => Some(Val::Int(0)),
        "ExportProxyData" | "ExportClusterData" | "AvoidPlayer" | "RadiusLifetimeReset" => {
            Some(Val::Bool(true))
        }
        _ => Some(Val::Null),
    }
}

fn eval_rpc_manager_method(
    vm: &mut VmCore,
    method: &str,
    args: &[Val],
    interner: &StringInterner,
    program: &RuntimeProgram,
    ctx: &mut VmExecContext,
) -> Option<Val> {
    match method {
        "AddRPC" => {
            // AddRPC(string modName, string funcName, Class instance, int execType = 0)
            let mod_name = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let func_name = args
                .get(1)
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let instance_val = args.get(2).copied().unwrap_or(Val::Null);
            let target = match instance_val {
                Val::Obj(oid) => Some(oid),
                _ => None,
            };
            let class_id = vm.val_runtime_class(instance_val, program);
            if !mod_name.is_empty() && !func_name.is_empty() {
                if let Some(mid) = interner.get_id(&func_name) {
                    vm.rpc_handlers.push(RegisteredRpc {
                        mod_name: mod_name.clone(),
                        func_name: func_name.clone(),
                        target,
                        class_id,
                        method_name: mid,
                    });
                }
                ctx.registered_rpcs.push((mod_name, func_name));
            }
            Some(Val::Bool(true))
        }
        "SendRPC" => {
            record_send_rpc(vm, args, interner, program, ctx);
            Some(Val::Null)
        }
        _ => None,
    }
}

fn record_send_rpc(
    vm: &VmCore,
    args: &[Val],
    interner: &StringInterner,
    program: &RuntimeProgram,
    ctx: &mut VmExecContext,
) {
    let mod_name = args
        .first()
        .map(|v| vm.val_to_string(*v, interner, program))
        .unwrap_or_default();
    let func_name = args
        .get(1)
        .map(|v| vm.val_to_string(*v, interner, program))
        .unwrap_or_default();
    if mod_name.is_empty() || func_name.is_empty() {
        return;
    }
    let mut params = Vec::new();
    if let Some(&Val::Obj(oid)) = args.get(2)
        && let Some(Some(HeapObject::Param { arity, values })) = vm.heap.get(oid.0 as usize)
    {
        for &v in &values[..(*arity as usize).min(4)] {
            params.push(vm.val_to_mod_param(v, interner, program));
        }
    } else if let Some(rest) = args.get(2..) {
        for &v in rest {
            params.push(vm.val_to_mod_param(v, interner, program));
        }
    }
    ctx.emitted_cf_rpcs.push(CfRpcCall {
        mod_name,
        func_name,
        params,
    });
}

fn eval_call_queue_method(
    vm: &mut VmCore,
    method: &str,
    args: &[Val],
    interner: &StringInterner,
    program: &RuntimeProgram,
) -> Option<Val> {
    match method {
        "CallLater" => {
            // CallLater(func fn, int delay_ms = 0, bool repeat = false, params...)
            let fn_val = args.first().copied().unwrap_or(Val::Null);
            let delay_ms = args.get(1).map_or(0, |v| v.as_i64().max(0) as u64);
            let repeat = args
                .get(2)
                .is_some_and(|v| vm.val_is_truthy(*v, interner));
            let extra_args: Vec<Val> = args.get(3..).unwrap_or(&[]).to_vec();

            let resolved = match fn_val {
                Val::Obj(oid) => match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                    Some(HeapObject::FuncRef {
                        target,
                        class_id,
                        method_name,
                    }) => Some((*target, *class_id, *method_name)),
                    _ => None,
                },
                Val::StaticStr(id) => Some((vm.mission_instance, None, id)),
                Val::DynStr(_) => {
                    let s = vm.val_to_string(fn_val, interner, program);
                    interner.get_id(&s).map(|id| (vm.mission_instance, None, id))
                }
                _ => None,
            };

            if let Some((target, class_id, method_name)) = resolved {
                vm.call_queue.push(ScheduledCall {
                    target,
                    class_id,
                    method_name,
                    delay_ms,
                    remaining_ms: delay_ms,
                    repeat,
                    args: extra_args,
                });
            }
            Some(Val::Null)
        }
        "CallLaterByName" => {
            // CallLaterByName(Class obj, string fnName, int delay = 0, bool repeat = false, Param param = null)
            let obj_val = args.first().copied().unwrap_or(Val::Null);
            let fn_name = args
                .get(1)
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            let delay_ms = args.get(2).map_or(0, |v| v.as_i64().max(0) as u64);
            let repeat = args
                .get(3)
                .is_some_and(|v| vm.val_is_truthy(*v, interner));
            let extra_args: Vec<Val> = args.get(4..).unwrap_or(&[]).to_vec();
            let target = match obj_val {
                Val::Obj(oid) => Some(oid),
                _ => None,
            };
            let class_id = vm.val_runtime_class(obj_val, program);
            if let Some(mid) = interner.get_id(&fn_name) {
                vm.call_queue.push(ScheduledCall {
                    target,
                    class_id,
                    method_name: mid,
                    delay_ms,
                    remaining_ms: delay_ms,
                    repeat,
                    args: extra_args,
                });
            }
            Some(Val::Null)
        }
        "Remove" => {
            if let Some(&Val::Obj(oid)) = args.first()
                && let Some(Some(HeapObject::FuncRef {
                    target,
                    method_name,
                    ..
                })) = vm.heap.get(oid.0 as usize).cloned()
            {
                vm.call_queue
                    .retain(|c| !(c.target == target && c.method_name == method_name));
            }
            Some(Val::Null)
        }
        "RemoveByName" => {
            let target = match args.first().copied() {
                Some(Val::Obj(oid)) => Some(oid),
                _ => None,
            };
            let fn_name = args
                .get(1)
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            if let Some(mid) = interner.get_id(&fn_name) {
                vm.call_queue
                    .retain(|c| !(c.target == target && c.method_name == mid));
            }
            Some(Val::Null)
        }
        "Clear" => {
            vm.call_queue.clear();
            Some(Val::Null)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// PlayerBase, GameInventory, EntityAI / ItemBase, PlayerIdentity, ParamsReadContext
// ---------------------------------------------------------------------------

fn eval_inventory_method(
    vm: &mut VmCore,
    owner: Option<ObjId>,
    method: &str,
    args: &[Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    match method {
        "CreateInInventory" => create_item_for_owner(vm, owner, false, args, program, interner, ctx),
        "CreateAttachment" => create_item_for_owner(vm, owner, true, args, program, interner, ctx),
        "FindAttachmentBySlotName" => {
            find_attachment_for_owner(vm, owner, args, program, interner)
        }
        _ => Ok(None),
    }
}

fn create_item_for_owner(
    vm: &mut VmCore,
    owner: Option<ObjId>,
    is_attachment: bool,
    args: &[Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    let item_cls = &program.classes[program.builtins.item_base.0 as usize];
    let needs_heap_item = owner.is_some() || item_cls.has_script_fields || item_cls.has_script_methods;

    if !needs_heap_item {
        // Zero-allocation fast path for StartingEquipSetup benchmark & vanilla init.c!
        match args.first().copied() {
            Some(Val::StaticStr(id)) => {
                let classname = interner.get(id);
                if !classname.is_empty() {
                    if is_attachment {
                        ctx.player_attachments
                            .push((classname.to_string(), classname.to_string()));
                    } else {
                        ctx.starting_inventory.push(classname.to_string());
                    }
                }
                return Ok(Some(Val::Builtin(BuiltinRef::StaticItem(id))));
            }
            other => {
                let classname = other
                    .map(|v| vm.val_to_string(v, interner, program))
                    .unwrap_or_default();
                if !classname.is_empty() {
                    if is_attachment {
                        ctx.player_attachments
                            .push((classname.clone(), classname.clone()));
                    } else {
                        ctx.starting_inventory.push(classname.clone());
                    }
                }
                let idx = vm.alloc_dyn_str_idx(classname);
                return Ok(Some(Val::Builtin(BuiltinRef::DynItem(idx))));
            }
        }
    }

    let classname = args
        .first()
        .map(|v| vm.val_to_string(*v, interner, program))
        .unwrap_or_default();
    let cid = program
        .lookup_class(&classname)
        .unwrap_or(program.builtins.item_base);
    let field_count = program.classes[cid.0 as usize].fields.len();
    let mut fields = vec![Val::Null; field_count];
    for (idx, f) in program.classes[cid.0 as usize].fields.iter().enumerate() {
        fields[idx] = default_val_for_type(&f.resolved_type.name, interner);
    }
    let item_id = vm.alloc_obj(HeapObject::GameEntity(GameEntityObj {
        class_id: cid,
        classname: classname.clone(),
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
    }))?;

    let mut sync_ctx = owner.is_none();
    if let Some(owner_id) = owner
        && let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get_mut(owner_id.0 as usize)
    {
        if is_attachment {
            e.attachments.push((classname.clone(), item_id));
        } else {
            e.inventory.push(item_id);
        }
        sync_ctx = e.is_hook_player;
    }
    if sync_ctx && !classname.is_empty() {
        if is_attachment {
            ctx.player_attachments
                .push((classname.clone(), classname));
        } else {
            ctx.starting_inventory.push(classname);
        }
    }
    Ok(Some(Val::Obj(item_id)))
}

fn find_attachment_for_owner(
    vm: &mut VmCore,
    owner: Option<ObjId>,
    args: &[Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
) -> Result<Option<Val>, VmExecError> {
    let slot_name = args
        .first()
        .map(|v| vm.val_to_string(*v, interner, program))
        .unwrap_or_default();

    if let Some(owner_id) = owner
        && let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get(owner_id.0 as usize)
    {
        if let Some((_, aid)) = e.attachments.iter().find(|(slot, aid)| {
            slot.eq_ignore_ascii_case(&slot_name)
                || vm
                    .heap
                    .get(aid.0 as usize)
                    .and_then(Option::as_ref)
                    .is_some_and(|o| match o {
                        HeapObject::GameEntity(ae) => ae.classname.eq_ignore_ascii_case(&slot_name),
                        _ => false,
                    })
        }) {
            return Ok(Some(Val::Obj(*aid)));
        }
        if !e.is_hook_player {
            return Ok(Some(Val::Null));
        }
    }

    // Vanilla hook player default clothing slots (e.g., "Body") return lightweight item handle
    match args.first().copied() {
        Some(Val::StaticStr(id)) => Ok(Some(Val::Builtin(BuiltinRef::StaticItem(id)))),
        _ => {
            let idx = vm.alloc_dyn_str_idx(slot_name);
            Ok(Some(Val::Builtin(BuiltinRef::DynItem(idx))))
        }
    }
}

fn eval_hook_player_method(
    vm: &mut VmCore,
    method: &str,
    args: &[Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    match method {
        "GetInventory" => Ok(Some(Val::Builtin(BuiltinRef::Inventory(None)))),
        "CreateInInventory" => create_item_for_owner(vm, None, false, args, program, interner, ctx),
        "CreateAttachment" => create_item_for_owner(vm, None, true, args, program, interner, ctx),
        "FindAttachmentBySlotName" => find_attachment_for_owner(vm, None, args, program, interner),
        "RemoveAllItems" => {
            ctx.starting_inventory.clear();
            ctx.player_attachments.clear();
            ctx.quickbar_shortcuts.clear();
            Ok(Some(Val::Null))
        }
        "SetHealth" => {
            let raw = args.last().map_or(100.0, |v| v.as_f64()) as f32;
            ctx.player_health01 = (raw / 100.0).clamp(0.0, 1.0);
            Ok(Some(Val::Null))
        }
        "SetHealth01" => {
            let raw = args.last().map_or(1.0, |v| v.as_f64()) as f32;
            ctx.player_health01 = raw.clamp(0.0, 1.0);
            Ok(Some(Val::Null))
        }
        "GetHealth" => Ok(Some(Val::Float(f64::from(ctx.player_health01 * 100.0)))),
        "GetHealth01" => Ok(Some(Val::Float(f64::from(ctx.player_health01)))),
        "SetPosition" => {
            if let Some(pos) = args.first().and_then(|v| vm.val_to_vec3(*v, interner)) {
                ctx.player_position = pos;
            }
            Ok(Some(Val::Null))
        }
        "GetPosition" => Ok(Some(Val::Vec3(ctx.player_position))),
        "SetOrientation" => {
            if let Some(ori) = args.first().and_then(|v| vm.val_to_vec3(*v, interner)) {
                ctx.player_orientation = ori;
            }
            Ok(Some(Val::Null))
        }
        "GetOrientation" => Ok(Some(Val::Vec3(ctx.player_orientation))),
        "SetQuickBarEntityShortcut" => {
            if args.len() >= 2 {
                let name = vm.val_to_string(args[0], interner, program);
                let slot = args[1].as_i64() as i32;
                if !name.is_empty() {
                    ctx.quickbar_shortcuts.push((name, slot));
                }
            }
            Ok(Some(Val::Null))
        }
        "GetIdentity" => Ok(Some(Val::Builtin(BuiltinRef::HookIdentity))),
        "MessageStatus" => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            ctx.player_messages.push(("status".to_string(), msg));
            Ok(Some(Val::Null))
        }
        "MessageAction" => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            ctx.player_messages.push(("action".to_string(), msg));
            Ok(Some(Val::Null))
        }
        "MessageFriendly" => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            ctx.player_messages.push(("friendly".to_string(), msg));
            Ok(Some(Val::Null))
        }
        "MessageImportant" => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            ctx.player_messages.push(("important".to_string(), msg));
            Ok(Some(Val::Null))
        }
        "GetType" => Ok(Some(vm.push_dyn_str("SurvivorM_Mirek".to_string()))),
        "IsAlive" => Ok(Some(Val::Bool(ctx.player_health01 > 0.0))),
        _ => Ok(None),
    }
}

fn eval_hook_identity_method(vm: &mut VmCore, method: &str, ctx: &VmExecContext) -> Option<Val> {
    match method {
        "GetId" | "GetPlainId" => Some(vm.push_dyn_str(ctx.player_uid.clone())),
        "GetName" => {
            let n = if ctx.player_name.is_empty() {
                ctx.player_uid.clone()
            } else {
                ctx.player_name.clone()
            };
            Some(vm.push_dyn_str(n))
        }
        "GetPlayerId" => Some(Val::Int(1)),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_fast_item_method(
    vm: &mut VmCore,
    static_id: Option<StrId>,
    item_name: &str,
    method: &str,
    args: &[Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    match method {
        "GetInventory" => Ok(Some(Val::Builtin(BuiltinRef::Inventory(None)))),
        "CreateInInventory" => create_item_for_owner(vm, None, false, args, program, interner, ctx),
        "CreateAttachment" => create_item_for_owner(vm, None, true, args, program, interner, ctx),
        "SetHealth" => {
            let raw = args.last().map_or(100.0, |v| v.as_f64()) as f32;
            ctx.item_healths
                .push((item_name.to_string(), (raw / 100.0).clamp(0.0, 1.0)));
            Ok(Some(Val::Null))
        }
        "SetHealth01" => {
            let raw = args.last().map_or(1.0, |v| v.as_f64()) as f32;
            ctx.item_healths
                .push((item_name.to_string(), raw.clamp(0.0, 1.0)));
            Ok(Some(Val::Null))
        }
        "GetHealth" => Ok(Some(Val::Float(100.0))),
        "GetHealth01" => Ok(Some(Val::Float(1.0))),
        "GetType" => Ok(Some(match static_id {
            Some(id) => Val::StaticStr(id),
            None => vm.push_dyn_str(item_name.to_string()),
        })),
        "IsAlive" => Ok(Some(Val::Bool(true))),
        _ => Ok(None),
    }
}

fn eval_game_entity_method(
    vm: &mut VmCore,
    oid: ObjId,
    method: &str,
    args: &[Val],
    program: &RuntimeProgram,
    interner: &StringInterner,
    ctx: &mut VmExecContext,
) -> Result<Option<Val>, VmExecError> {
    match method {
        "GetInventory" => Ok(Some(Val::Builtin(BuiltinRef::Inventory(Some(oid))))),
        "CreateInInventory" => {
            create_item_for_owner(vm, Some(oid), false, args, program, interner, ctx)
        }
        "CreateAttachment" => {
            create_item_for_owner(vm, Some(oid), true, args, program, interner, ctx)
        }
        "FindAttachmentBySlotName" => {
            find_attachment_for_owner(vm, Some(oid), args, program, interner)
        }
        "RemoveAllItems" => {
            let mut sync_ctx = false;
            if let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get_mut(oid.0 as usize) {
                e.inventory.clear();
                e.attachments.clear();
                e.quickbar.clear();
                sync_ctx = e.is_hook_player;
            }
            if sync_ctx {
                ctx.starting_inventory.clear();
                ctx.player_attachments.clear();
                ctx.quickbar_shortcuts.clear();
            }
            Ok(Some(Val::Null))
        }
        "SetHealth" => {
            let raw = args.last().map_or(100.0, |v| v.as_f64()) as f32;
            if let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get_mut(oid.0 as usize) {
                let norm = (raw / e.max_health.max(1.0)).clamp(0.0, 1.0);
                e.health01 = norm;
                if e.kind == GameEntityKind::Player && e.is_hook_player {
                    ctx.player_health01 = norm;
                } else if e.kind == GameEntityKind::Item {
                    ctx.item_healths.push((e.classname.clone(), norm));
                }
            }
            Ok(Some(Val::Null))
        }
        "SetHealth01" => {
            let raw = args.last().map_or(1.0, |v| v.as_f64()) as f32;
            let norm = raw.clamp(0.0, 1.0);
            if let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get_mut(oid.0 as usize) {
                e.health01 = norm;
                if e.kind == GameEntityKind::Player && e.is_hook_player {
                    ctx.player_health01 = norm;
                } else if e.kind == GameEntityKind::Item {
                    ctx.item_healths.push((e.classname.clone(), norm));
                }
            }
            Ok(Some(Val::Null))
        }
        "GetHealth" => {
            let hp = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => f64::from(e.health01 * e.max_health),
                _ => 0.0,
            };
            Ok(Some(Val::Float(hp)))
        }
        "GetHealth01" => {
            let hp = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => f64::from(e.health01),
                _ => 0.0,
            };
            Ok(Some(Val::Float(hp)))
        }
        "SetPosition" => {
            if let Some(pos) = args.first().and_then(|v| vm.val_to_vec3(*v, interner))
                && let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get_mut(oid.0 as usize)
            {
                e.position = pos;
                if e.is_hook_player {
                    ctx.player_position = pos;
                }
            }
            Ok(Some(Val::Null))
        }
        "GetPosition" => {
            let pos = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => e.position,
                _ => [0.0; 3],
            };
            Ok(Some(Val::Vec3(pos)))
        }
        "SetOrientation" => {
            if let Some(ori) = args.first().and_then(|v| vm.val_to_vec3(*v, interner))
                && let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get_mut(oid.0 as usize)
            {
                e.orientation = ori;
                if e.is_hook_player {
                    ctx.player_orientation = ori;
                }
            }
            Ok(Some(Val::Null))
        }
        "GetOrientation" => {
            let ori = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => e.orientation,
                _ => [0.0; 3],
            };
            Ok(Some(Val::Vec3(ori)))
        }
        "SetQuickBarEntityShortcut" => {
            if args.len() >= 2 {
                let name = vm.val_to_string(args[0], interner, program);
                let slot = args[1].as_i64() as i32;
                if let Val::Obj(item_oid) = args[0]
                    && let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get_mut(oid.0 as usize)
                {
                    e.quickbar.push((item_oid, slot));
                }
                if !name.is_empty() {
                    ctx.quickbar_shortcuts.push((name, slot));
                }
            }
            Ok(Some(Val::Null))
        }
        "GetIdentity" => {
            let ident = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => e.identity,
                _ => None,
            };
            Ok(Some(
                ident
                    .map(Val::Obj)
                    .unwrap_or(Val::Builtin(BuiltinRef::HookIdentity)),
            ))
        }
        "MessageStatus" => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            ctx.player_messages.push(("status".to_string(), msg));
            Ok(Some(Val::Null))
        }
        "MessageAction" => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            ctx.player_messages.push(("action".to_string(), msg));
            Ok(Some(Val::Null))
        }
        "MessageFriendly" => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            ctx.player_messages.push(("friendly".to_string(), msg));
            Ok(Some(Val::Null))
        }
        "MessageImportant" => {
            let msg = args
                .first()
                .map(|v| vm.val_to_string(*v, interner, program))
                .unwrap_or_default();
            ctx.player_messages.push(("important".to_string(), msg));
            Ok(Some(Val::Null))
        }
        "GetType" => {
            let cname = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => e.classname.clone(),
                _ => String::new(),
            };
            Ok(Some(vm.push_dyn_str(cname)))
        }
        "IsAlive" => {
            let alive = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => e.alive && e.health01 > 0.0,
                _ => false,
            };
            Ok(Some(Val::Bool(alive)))
        }
        "SetAllowDamage" => {
            let allow = args
                .first()
                .is_some_and(|v| vm.val_is_truthy(*v, interner));
            if let Some(Some(HeapObject::GameEntity(e))) = vm.heap.get_mut(oid.0 as usize) {
                e.allow_damage = allow;
            }
            Ok(Some(Val::Null))
        }
        "GetAllowDamage" => {
            let allow = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
                Some(HeapObject::GameEntity(e)) => e.allow_damage,
                _ => true,
            };
            Ok(Some(Val::Bool(allow)))
        }
        _ => Ok(None),
    }
}

fn eval_identity_obj_method(vm: &mut VmCore, oid: ObjId, method: &str) -> Option<Val> {
    let ident = match vm.heap.get(oid.0 as usize).and_then(Option::as_ref) {
        Some(HeapObject::Identity(id)) => id.clone(),
        _ => return None,
    };
    match method {
        "GetId" => Some(vm.push_dyn_str(ident.uid)),
        "GetPlainId" => Some(vm.push_dyn_str(ident.plain_id)),
        "GetName" => Some(vm.push_dyn_str(ident.name)),
        "GetPlayerId" => Some(Val::Int(i64::from(ident.player_id))),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_params_read_ctx_method(
    vm: &mut VmCore,
    oid: ObjId,
    method: &str,
    _args: &[Val],
    arg_lvalues: &[Option<LValue>],
    arg_types: &[Option<String>],
    locals: &mut [Val],
    _program: &RuntimeProgram,
    interner: &StringInterner,
) -> Result<Option<Val>, VmExecError> {
    if method != "Read" {
        return Ok(None);
    }
    let Some(Some(dst_lv)) = arg_lvalues.first() else {
        return Ok(Some(Val::Bool(false)));
    };
    let dst_type = arg_types.first().and_then(Option::as_deref).unwrap_or("");
    let arity: Option<u8> = match dst_type {
        "Param1" => Some(1),
        "Param2" => Some(2),
        "Param3" => Some(3),
        "Param4" => Some(4),
        _ => None,
    };

    if let Some(n) = arity {
        let slice_opt: Option<Vec<ModParamValue>> =
            if let Some(Some(HeapObject::ParamsReadContext { params, cursor })) =
                vm.heap.get_mut(oid.0 as usize)
            {
                let start = *cursor;
                let end = start + usize::from(n);
                if end <= params.len() {
                    *cursor = end;
                    Some(params[start..end].to_vec())
                } else {
                    None
                }
            } else {
                None
            };
        let Some(slice) = slice_opt else {
            return Ok(Some(Val::Bool(false)));
        };
        let mut values = [Val::Null; 4];
        for (i, p) in slice.iter().enumerate() {
            values[i] = vm.mod_param_to_val(p);
        }
        let pobj = vm.alloc_obj(HeapObject::Param { arity: n, values })?;
        vm.write_lvalue(dst_lv, Val::Obj(pobj), locals, interner);
        return Ok(Some(Val::Bool(true)));
    }

    // Scalar sequential read
    let next_param: Option<ModParamValue> =
        if let Some(Some(HeapObject::ParamsReadContext { params, cursor })) =
            vm.heap.get_mut(oid.0 as usize)
        {
            if *cursor < params.len() {
                let p = params[*cursor].clone();
                *cursor += 1;
                Some(p)
            } else {
                None
            }
        } else {
            None
        };
    let Some(p) = next_param else {
        return Ok(Some(Val::Bool(false)));
    };
    let raw = vm.mod_param_to_val(&p);
    let coerced = vm.coerce_for_type(raw, dst_type, interner);
    vm.write_lvalue(dst_lv, coerced, locals, interner);
    Ok(Some(Val::Bool(true)))
}
