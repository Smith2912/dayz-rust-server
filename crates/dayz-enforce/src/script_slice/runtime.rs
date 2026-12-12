//! One private typed evaluator, budget owner and transactional working state.
use super::CoreValue as Value;
use super::*;
use crate::mission_entry::predicates::{
    self, MissionPredicateReport, PredicateLimits, PredicateSourceRole, PredicateSourceVisit,
    PredicateStage, ResolvedMissionPredicate,
};
use crate::mission_entry::respawn_flag::{self, *};
use crate::mission_entry::*;
use crate::mission_entry::{MissionCode, MissionMainProgram};
use crate::player_stance::{self, *};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreErrorKind {
    Steps,
    Depth,
    HostCalls,
    Entries,
    TraceEvents,
    Memory,
    Allocation,
    MissingKey,
    Type,
    InvalidProgram,
    Environment,
    Receiver,
    HostFailure,
    Frames,
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct CoreError {
    kind: CoreErrorKind,
    span: Range<usize>,
    message: &'static str,
}
impl CoreError {
    fn legacy(self) -> super::ExecutionError {
        super::ExecutionError {
            kind: match self.kind {
                CoreErrorKind::Steps => super::ExecutionErrorKind::Steps,
                CoreErrorKind::Depth => super::ExecutionErrorKind::Depth,
                CoreErrorKind::HostCalls => super::ExecutionErrorKind::HostCalls,
                CoreErrorKind::Entries => super::ExecutionErrorKind::Entries,
                CoreErrorKind::TraceEvents => super::ExecutionErrorKind::TraceEvents,
                CoreErrorKind::Memory => super::ExecutionErrorKind::Memory,
                CoreErrorKind::Allocation => super::ExecutionErrorKind::Allocation,
                CoreErrorKind::MissingKey => super::ExecutionErrorKind::MissingKey,
                CoreErrorKind::Type => super::ExecutionErrorKind::Type,
                _ => super::ExecutionErrorKind::InvalidProgram,
            },
            span: self.span,
            message: self.message,
        }
    }
}
struct MissionFrame {
    function: usize,
    base: usize,
}
struct MissionWorking {
    host: ControlledMissionHost,
    frames: Vec<MissionFrame>,
    max_frames: usize,
    frame_limit: usize,
    script_calls: usize,
    error_origin: Option<MissionOrigin>,
    failed_operation: Option<MissionHostOperation>,
}

const FRAME_BYTES: usize = size_of::<(usize, Range<usize>, Value)>();
#[derive(Clone, Copy)]
struct LocalCell {
    initialized: bool,
    value: Value,
}
#[derive(Clone, Copy)]
struct PredicateContext {
    root: usize,
    end: usize,
    origin: MissionOrigin,
}
#[derive(Clone)]
struct FlagContext {
    root: usize,
    end: usize,
    origin: MissionOrigin,
    value: bool,
    destination: Range<usize>,
    closing: usize,
    writes: usize,
    set: bool,
}
enum Working {
    Map(Vec<(i32, i32)>),
    Array(Vec<i32>),
    Mission(Vec<MissionWorking>),
    Predicate(Vec<PredicateContext>),
    Flag(Vec<FlagContext>),
    Stance(Vec<PredicateContext>),
}
impl Working {
    fn domain(&self) -> Domain {
        match self {
            Self::Map(_) => Domain::Map,
            Self::Array(_) => Domain::Array,
            Self::Mission(_) => Domain::Mission,
            Self::Predicate(_) => Domain::Predicate,
            Self::Flag(_) => Domain::Flag,
            Self::Stance(_) => Domain::Stance,
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Map(v) => v.len(),
            Self::Array(v) => v.len(),
            Self::Mission(v) => v.len(),
            Self::Predicate(v) => v.len(),
            Self::Flag(v) => v.len(),
            Self::Stance(v) => v.len(),
        }
    }
    fn capacity(&self) -> usize {
        match self {
            Self::Map(v) => v.capacity(),
            Self::Array(v) => v.capacity(),
            Self::Mission(v) => v.capacity(),
            Self::Predicate(v) => v.capacity(),
            Self::Flag(v) => v.capacity(),
            Self::Stance(v) => v.capacity(),
        }
    }
    fn entry_bytes(&self) -> usize {
        match self {
            Self::Map(_) => size_of::<(i32, i32)>(),
            Self::Array(_) => size_of::<i32>(),
            Self::Mission(_) => size_of::<MissionWorking>(),
            Self::Predicate(_) => size_of::<PredicateContext>(),
            Self::Flag(_) => size_of::<FlagContext>(),
            Self::Stance(_) => size_of::<PredicateContext>(),
        }
    }
    fn reserve(&mut self, n: usize) -> Result<(), ()> {
        match self {
            Self::Map(v) => v.try_reserve_exact(n).map_err(|_| ()),
            Self::Array(v) => v.try_reserve_exact(n).map_err(|_| ()),
            Self::Mission(v) => v.try_reserve_exact(n).map_err(|_| ()),
            Self::Predicate(v) => v.try_reserve_exact(n).map_err(|_| ()),
            Self::Flag(v) => v.try_reserve_exact(n).map_err(|_| ()),
            Self::Stance(v) => v.try_reserve_exact(n).map_err(|_| ()),
        }
    }
}
enum Input<'a> {
    Map(&'a ControlledIntMap),
    Array(&'a ControlledIntArray),
    Mission(&'a ControlledMissionHost, usize),
    Predicate(PredicateContext),
    Flag(FlagContext),
    Stance(PredicateContext),
}
impl Input<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Map(m) => m.pairs.len(),
            Self::Array(a) => a.values.len(),
            Self::Mission(_, _) => 1,
            Self::Predicate(_) => 1,
            Self::Flag(_) => 1,
            Self::Stance(_) => 1,
        }
    }
    fn limit(&self) -> usize {
        match self {
            Self::Map(m) => m.limit,
            Self::Array(a) => a.limit,
            Self::Mission(_, _) => 1,
            Self::Predicate(_) => 1,
            Self::Flag(_) => 1,
            Self::Stance(_) => 1,
        }
    }
    fn empty_work(&self) -> Working {
        match self {
            Self::Map(_) => Working::Map(Vec::new()),
            Self::Array(_) => Working::Array(Vec::new()),
            Self::Mission(_, _) => Working::Mission(Vec::new()),
            Self::Predicate(_) => Working::Predicate(Vec::new()),
            Self::Flag(_) => Working::Flag(Vec::new()),
            Self::Stance(_) => Working::Stance(Vec::new()),
        }
    }
    fn copy_into(&self, w: &mut Working) {
        match (self, w) {
            (Self::Map(m), Working::Map(v)) => v.extend_from_slice(&m.pairs),
            (Self::Array(a), Working::Array(v)) => v.extend_from_slice(&a.values),
            (Self::Mission(host, frame_limit), Working::Mission(v)) => v.push(MissionWorking {
                host: (*host).clone(),
                frames: Vec::new(),
                max_frames: 0,
                frame_limit: *frame_limit,
                script_calls: 0,
                error_origin: None,
                failed_operation: None,
            }),
            (Self::Predicate(context), Working::Predicate(v)) => v.push(*context),
            (Self::Flag(context), Working::Flag(v)) => v.push(context.clone()),
            (Self::Stance(context), Working::Stance(v)) => v.push(*context),
            _ => unreachable!("checked host domain"),
        }
    }
}
enum Trace {
    Map(Vec<TraceEvent>),
    Array(Vec<ArrayTraceEvent>),
    Mission(Vec<MissionTraceEvent>),
    Predicate(Vec<PredicateSourceVisit>),
    Flag(Vec<FlagTraceEvent>),
    Stance(Vec<StanceSourceVisit>),
}
impl Trace {
    fn domain(&self) -> Domain {
        match self {
            Self::Map(_) => Domain::Map,
            Self::Array(_) => Domain::Array,
            Self::Mission(_) => Domain::Mission,
            Self::Predicate(_) => Domain::Predicate,
            Self::Flag(_) => Domain::Flag,
            Self::Stance(_) => Domain::Stance,
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Map(v) => v.len(),
            Self::Array(v) => v.len(),
            Self::Mission(v) => v.len(),
            Self::Predicate(v) => v.len(),
            Self::Flag(v) => v.len(),
            Self::Stance(v) => v.len(),
        }
    }
    fn capacity(&self) -> usize {
        match self {
            Self::Map(v) => v.capacity(),
            Self::Array(v) => v.capacity(),
            Self::Mission(v) => v.capacity(),
            Self::Predicate(v) => v.capacity(),
            Self::Flag(v) => v.capacity(),
            Self::Stance(v) => v.capacity(),
        }
    }
    fn item_bytes(&self) -> usize {
        match self {
            Self::Map(_) => size_of::<TraceEvent>(),
            Self::Array(_) => size_of::<ArrayTraceEvent>(),
            Self::Mission(_) => size_of::<MissionTraceEvent>(),
            Self::Predicate(_) => size_of::<PredicateSourceVisit>(),
            Self::Flag(_) => size_of::<FlagTraceEvent>(),
            Self::Stance(_) => size_of::<StanceSourceVisit>(),
        }
    }
    fn reserve(&mut self, additional: usize) -> Result<(), ()> {
        match self {
            Self::Map(v) => v.try_reserve_exact(additional).map_err(|_| ()),
            Self::Array(v) => v.try_reserve_exact(additional).map_err(|_| ()),
            Self::Mission(v) => v.try_reserve_exact(additional).map_err(|_| ()),
            Self::Predicate(v) => v.try_reserve_exact(additional).map_err(|_| ()),
            Self::Flag(v) => v.try_reserve_exact(additional).map_err(|_| ()),
            Self::Stance(v) => v.try_reserve_exact(additional).map_err(|_| ()),
        }
    }
    fn visit(
        &mut self,
        role: Role,
        span: Range<usize>,
        depth: usize,
        step: usize,
        mission: Option<(usize, usize, usize, MissionOrigin)>,
    ) -> Result<(), CoreError> {
        match self {
            Self::Stance(v) => {
                let (node_id, _, _, origin) = mission.ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &span,
                        "stance provenance missing",
                    )
                })?;
                let role = match role {
                    Role::Block => StanceSourceRole::Block,
                    Role::Return => StanceSourceRole::Return,
                    Role::StanceNotEqual => StanceSourceRole::NotEqual,
                    Role::StanceBitAnd => StanceSourceRole::BitAnd,
                    Role::StanceShift => StanceSourceRole::ShiftLeft,
                    Role::DecimalI32(1) => StanceSourceRole::LiteralOne,
                    Role::DecimalI32(0) => StanceSourceRole::LiteralZero,
                    Role::Argument(0) => StanceSourceRole::ArgumentStance,
                    Role::Argument(1) => StanceSourceRole::ArgumentMask,
                    _ => {
                        return Err(error(
                            CoreErrorKind::InvalidProgram,
                            &span,
                            "unsupported stance source role",
                        ));
                    }
                };
                v.push(StanceSourceVisit {
                    node_id,
                    role,
                    span: MissionSpan::new(origin, span),
                    depth,
                    step,
                });
            }
            Self::Flag(v) => {
                let (node_id, _, _, origin) = mission.ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &span,
                        "field provenance missing",
                    )
                })?;
                let role = match role {
                    Role::Block => FlagSourceRole::Block,
                    Role::FieldStore(0) => FlagSourceRole::FieldStore,
                    Role::Argument(0) => FlagSourceRole::ParameterRead,
                    Role::Return => FlagSourceRole::Return,
                    Role::FieldRead(0) => FlagSourceRole::FieldRead,
                    _ => {
                        return Err(error(
                            CoreErrorKind::InvalidProgram,
                            &span,
                            "unsupported field role",
                        ));
                    }
                };
                v.push(FlagTraceEvent::SourceVisit {
                    node_id,
                    role,
                    span: MissionSpan::new(origin, span),
                    depth,
                    step,
                });
            }
            Self::Predicate(v) => {
                let (node_id, _, _, origin) = mission.ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &span,
                        "predicate provenance missing",
                    )
                })?;
                let role = match role {
                    Role::Block => PredicateSourceRole::Block,
                    Role::Return => PredicateSourceRole::Return,
                    Role::Boolean(b) => PredicateSourceRole::Boolean(b),
                    _ => {
                        return Err(error(
                            CoreErrorKind::InvalidProgram,
                            &span,
                            "non-pure predicate role",
                        ));
                    }
                };
                v.push(PredicateSourceVisit {
                    node_id,
                    role,
                    span: MissionSpan::new(origin, span),
                    depth,
                    step,
                });
            }
            Self::Mission(v) => {
                let (node_id, function, base, origin) = mission.ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &span,
                        "mission frame missing",
                    )
                })?;
                let role = mission_role(role).ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &span,
                        "invalid mission source role",
                    )
                })?;
                v.push(MissionTraceEvent::SourceVisit {
                    node_id,
                    function,
                    role,
                    span: MissionSpan::new(origin, span),
                    depth,
                    source_depth: depth.saturating_sub(base),
                    step,
                });
            }
            Self::Map(v) => {
                let role = match role {
                    Role::Block => SourceRole::Block,
                    Role::If => SourceRole::If,
                    Role::ExprStmt => SourceRole::ExprStmt,
                    Role::Return => SourceRole::Return,
                    Role::Argument(0) => SourceRole::Argument(ArgSlot::OldKey),
                    Role::Argument(1) => SourceRole::Argument(ArgSlot::NewKey),
                    Role::Boolean(b) => SourceRole::Boolean(b),
                    Role::Call(Operation::Map(op)) => SourceRole::Call(op),
                    _ => {
                        return Err(error(
                            CoreErrorKind::InvalidProgram,
                            &span,
                            "non-map role in map projection",
                        ));
                    }
                };
                v.push(TraceEvent::SourceVisit {
                    role,
                    span,
                    depth,
                    step,
                });
            }
            Self::Array(v) => {
                let role = match role {
                    Role::Block => ArraySourceRole::Block,
                    Role::If => ArraySourceRole::If,
                    Role::ExprStmt => ArraySourceRole::ExprStmt,
                    Role::Argument(0) => ArraySourceRole::ArgumentValue,
                    Role::LocalInit(s) => ArraySourceRole::LocalInit(s),
                    Role::LocalRead(s) => ArraySourceRole::LocalRead(s),
                    Role::DecimalI32(n) => ArraySourceRole::DecimalI32(n),
                    Role::CompareGe => ArraySourceRole::CompareGe,
                    Role::Call(Operation::Array(op)) => ArraySourceRole::Call(op),
                    _ => {
                        return Err(error(
                            CoreErrorKind::InvalidProgram,
                            &span,
                            "non-array role in array projection",
                        ));
                    }
                };
                v.push(ArrayTraceEvent::SourceVisit {
                    role,
                    span,
                    depth,
                    step,
                });
            }
        }
        Ok(())
    }
    fn host(
        &mut self,
        op: Operation,
        args: [Value; 2],
        argc: usize,
        span: Range<usize>,
        after_step: usize,
        call_depth: usize,
    ) -> Result<(), CoreError> {
        match (self, op) {
            (Self::Map(v), Operation::Map(operation)) => v.push(TraceEvent::HostCall {
                operation,
                args: legacy_args(args, &span)?,
                argc,
                result: None,
                span,
                after_step,
                call_depth,
            }),
            (Self::Array(v), Operation::Array(operation)) => v.push(ArrayTraceEvent::HostCall {
                operation,
                args: legacy_args(args, &span)?,
                argc,
                result: None,
                span,
                after_step,
                call_depth,
            }),
            _ => {
                return Err(error(
                    CoreErrorKind::InvalidProgram,
                    &span,
                    "host/trace domain differs",
                ));
            }
        }
        Ok(())
    }
    fn host_result(
        &mut self,
        index: usize,
        value: Value,
        span: &Range<usize>,
    ) -> Result<(), CoreError> {
        let value = super::Value::try_from(value)
            .map_err(|_| error(CoreErrorKind::Type, span, "mission result in legacy trace"))?;
        let result = match self {
            Self::Map(v) => {
                if let Some(TraceEvent::HostCall { result, .. }) = v.get_mut(index) {
                    result
                } else {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        span,
                        "map host event unavailable",
                    ));
                }
            }
            Self::Array(v) => {
                if let Some(ArrayTraceEvent::HostCall { result, .. }) = v.get_mut(index) {
                    result
                } else {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        span,
                        "array host event unavailable",
                    ));
                }
            }
            Self::Mission(_) | Self::Predicate(_) | Self::Flag(_) | Self::Stance(_) => {
                return Err(error(
                    CoreErrorKind::InvalidProgram,
                    span,
                    "legacy result in mission trace",
                ));
            }
        };
        *result = Some(value);
        Ok(())
    }
    fn store(
        &mut self,
        slot: usize,
        value: Value,
        span: Range<usize>,
        after_step: usize,
    ) -> Result<(), CoreError> {
        match self {
            Self::Array(v) => {
                v.push(ArrayTraceEvent::LocalStore {
                    slot,
                    value: super::Value::try_from(value).map_err(|_| {
                        error(
                            CoreErrorKind::Type,
                            &span,
                            "mission value in legacy local trace",
                        )
                    })?,
                    span,
                    after_step,
                });
                Ok(())
            }
            Self::Map(_)
            | Self::Mission(_)
            | Self::Predicate(_)
            | Self::Flag(_)
            | Self::Stance(_) => Err(error(
                CoreErrorKind::InvalidProgram,
                &span,
                "local store in map projection",
            )),
        }
    }
}
struct Run {
    limits: ExecutionLimits,
    args: [Value; 2],
    work: Working,
    trace: Trace,
    locals: Vec<LocalCell>,
    steps: usize,
    max_depth: usize,
    host_calls: usize,
    peak_entries: usize,
    charged_bytes: usize,
    fixed: usize,
    pending_bytes: usize,
    current_depth: usize,
    result: Option<(Value, Range<usize>)>,
    error: Option<CoreError>,
}
enum Flow {
    Value(Value),
    Return(Value, Range<usize>),
}
fn error(kind: CoreErrorKind, span: &Range<usize>, message: &'static str) -> CoreError {
    CoreError {
        kind,
        span: span.clone(),
        message,
    }
}
impl Run {
    fn charge(
        &mut self,
        map_capacity: usize,
        trace_capacity: usize,
        depth: usize,
        pending: usize,
        local_capacity: usize,
        span: &Range<usize>,
    ) -> Result<(), CoreError> {
        let bytes = map_capacity
            .checked_mul(self.work.entry_bytes())
            .and_then(|m| {
                trace_capacity
                    .checked_mul(self.trace.item_bytes())
                    .and_then(|t| m.checked_add(t))
            })
            .and_then(|n| {
                depth
                    .checked_mul(FRAME_BYTES)
                    .and_then(|d| n.checked_add(d))
            })
            .and_then(|n| {
                local_capacity
                    .checked_mul(size_of::<LocalCell>())
                    .and_then(|l| n.checked_add(l))
            })
            .and_then(|n| n.checked_add(pending))
            .and_then(|n| n.checked_add(self.fixed))
            .and_then(|n| n.checked_add(self.mission_frame_bytes()?))
            .ok_or_else(|| {
                error(
                    CoreErrorKind::Memory,
                    span,
                    "logical memory arithmetic overflow",
                )
            })?;
        if bytes > self.limits.max_memory_bytes {
            return Err(error(
                CoreErrorKind::Memory,
                span,
                "logical execution memory exceeds limit",
            ));
        }
        self.charged_bytes = self.charged_bytes.max(bytes);
        Ok(())
    }
    fn trace_storage(&mut self, depth: usize, span: &Range<usize>) -> Result<(), CoreError> {
        self.trace_batch(1, depth, span)
    }
    fn trace_batch(
        &mut self,
        additional: usize,
        depth: usize,
        span: &Range<usize>,
    ) -> Result<(), CoreError> {
        if self
            .trace
            .len()
            .checked_add(additional)
            .is_none_or(|n| n > self.limits.max_trace_events)
        {
            return Err(error(CoreErrorKind::TraceEvents, span, "trace event limit"));
        }
        let need = self
            .trace
            .len()
            .checked_add(additional)
            .ok_or_else(|| error(CoreErrorKind::TraceEvents, span, "trace count overflow"))?;
        self.charge(
            self.work.capacity(),
            self.trace.capacity().max(need),
            depth,
            self.pending_bytes,
            self.locals.capacity(),
            span,
        )?;
        if need > self.trace.capacity() {
            self.trace
                .reserve(need - self.trace.len())
                .map_err(|_| error(CoreErrorKind::Allocation, span, "trace allocation failed"))?;
        }
        self.charge(
            self.work.capacity(),
            self.trace.capacity(),
            depth,
            self.pending_bytes,
            self.locals.capacity(),
            span,
        )
    }
    fn visit(
        &mut self,
        role: Role,
        span: &Range<usize>,
        depth: usize,
        mission: Option<(usize, usize, usize, MissionOrigin)>,
    ) -> Result<(), CoreError> {
        if depth > self.limits.max_depth {
            return Err(error(CoreErrorKind::Depth, span, "evaluation depth limit"));
        }
        if self.steps >= self.limits.max_steps {
            return Err(error(CoreErrorKind::Steps, span, "source step limit"));
        }
        self.trace_storage(depth, span)?;
        let step = self
            .steps
            .checked_add(1)
            .ok_or_else(|| error(CoreErrorKind::Steps, span, "step counter overflow"))?;
        self.trace.visit(role, span.clone(), depth, step, mission)?;
        self.steps = step;
        self.max_depth = self.max_depth.max(depth);
        self.current_depth = depth;
        Ok(())
    }
    fn eval(
        &mut self,
        program: &Program,
        id: usize,
        depth: usize,
        pending_calls: usize,
        mission: Option<&MissionCode>,
    ) -> Result<Flow, CoreError> {
        let result = self.eval_node(program, id, depth, pending_calls, mission);
        if result.is_err()
            && let (Some(code), Working::Mission(v)) = (mission, &mut self.work)
            && let Some(w) = v.first_mut()
            && w.error_origin.is_none()
        {
            w.error_origin = code.function_for(id).map(|i| code.functions[i].origin);
        }
        result
    }
    fn eval_node(
        &mut self,
        program: &Program,
        id: usize,
        depth: usize,
        pending_calls: usize,
        mission: Option<&MissionCode>,
    ) -> Result<Flow, CoreError> {
        let n = program.nodes.get(id).ok_or_else(|| {
            error(
                CoreErrorKind::InvalidProgram,
                &program.span,
                "IR node unavailable",
            )
        })?;
        let context = if let Some(code) = mission {
            let function = code.function_for(id).ok_or_else(|| {
                error(
                    CoreErrorKind::InvalidProgram,
                    &n.span,
                    "node function missing",
                )
            })?;
            let frame = self
                .mission_work()?
                .frames
                .last()
                .ok_or_else(|| error(CoreErrorKind::Frames, &n.span, "active frame missing"))?;
            if frame.function != function {
                return Err(error(
                    CoreErrorKind::InvalidProgram,
                    &n.span,
                    "active function differs",
                ));
            }
            Some((id, function, frame.base, code.functions[function].origin))
        } else if let Working::Flag(v) = &self.work {
            let context = v
                .first()
                .filter(|c| id >= c.root && id < c.end)
                .ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "field root/provenance differs",
                    )
                })?;
            Some((id, 0, 0, context.origin))
        } else if let Working::Predicate(v) | Working::Stance(v) = &self.work {
            let context = v
                .first()
                .filter(|c| id >= c.root && id < c.end)
                .ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "predicate root/provenance differs",
                    )
                })?;
            Some((id, 0, 0, context.origin))
        } else {
            None
        };
        self.visit(n.role, &n.span, depth, context)?;
        let children = program.edges.get(n.children.clone()).ok_or_else(|| {
            error(
                CoreErrorKind::InvalidProgram,
                &n.span,
                "IR child range unavailable",
            )
        })?;
        let child = |i: usize| {
            children.get(i).copied().ok_or_else(|| {
                error(
                    CoreErrorKind::InvalidProgram,
                    &n.span,
                    "IR child unavailable",
                )
            })
        };
        match n.role {
            Role::Block => {
                for &id in children {
                    if let Flow::Return(v, span) =
                        self.eval(program, id, depth + 1, pending_calls, mission)?
                    {
                        return Ok(Flow::Return(v, span));
                    }
                }
                Ok(Flow::Value(Value::Unit))
            }
            Role::If => match self.value(program, child(0)?, depth + 1, pending_calls, mission)? {
                Value::Bool(true) | Value::Hive(_) if program.domain == Domain::Mission => {
                    self.eval(program, child(1)?, depth + 1, pending_calls, mission)
                }
                Value::Bool(true) => {
                    self.eval(program, child(1)?, depth + 1, pending_calls, mission)
                }
                Value::NullHive if program.domain == Domain::Mission => {
                    if children.len() == 3 {
                        self.eval(program, child(2)?, depth + 1, pending_calls, mission)
                    } else {
                        Ok(Flow::Value(Value::Unit))
                    }
                }
                Value::Bool(false) => {
                    if children.len() == 3 {
                        self.eval(program, child(2)?, depth + 1, pending_calls, mission)
                    } else {
                        Ok(Flow::Value(Value::Unit))
                    }
                }
                _ => Err(error(
                    CoreErrorKind::Type,
                    &n.span,
                    "if condition is not Bool",
                )),
            },
            Role::ExprStmt => {
                if self.value(program, child(0)?, depth + 1, pending_calls, mission)? != Value::Unit
                {
                    return Err(error(
                        CoreErrorKind::Type,
                        &n.span,
                        "statement result is not Unit",
                    ));
                }
                Ok(Flow::Value(Value::Unit))
            }
            Role::Return => {
                match self.value(program, child(0)?, depth + 1, pending_calls, mission)? {
                    value if program.domain == Domain::Mission => {
                        Ok(Flow::Return(value, n.span.clone()))
                    }
                    Value::Bool(v) => Ok(Flow::Return(Value::Bool(v), n.span.clone())),
                    _ => Err(error(CoreErrorKind::Type, &n.span, "return is not Bool")),
                }
            }
            Role::Argument(slot) => {
                self.args
                    .get(slot)
                    .copied()
                    .map(Flow::Value)
                    .ok_or_else(|| {
                        error(
                            CoreErrorKind::InvalidProgram,
                            &n.span,
                            "argument slot unavailable",
                        )
                    })
            }
            Role::FieldRead(slot) => {
                let Working::Flag(v) = &self.work else {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "field context missing",
                    ));
                };
                let c = v.first().filter(|_| slot == 0).ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "field slot unavailable",
                    )
                })?;
                Ok(Flow::Value(Value::Bool(c.value)))
            }
            Role::FieldStore(slot) => {
                let Value::Bool(value) =
                    self.value(program, child(0)?, depth + 1, pending_calls, mission)?
                else {
                    return Err(error(
                        CoreErrorKind::Type,
                        &n.span,
                        "field assignment requires Bool",
                    ));
                };
                let Working::Flag(v) = &self.work else {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "field context missing",
                    ));
                };
                let c = v.first().filter(|c| slot == 0 && c.set).ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "field store unavailable",
                    )
                })?;
                let (before, origin, destination) = (c.value, c.origin, c.destination.clone());
                // Admit the write event before changing the working cell.
                self.trace_storage(depth, &n.span)?;
                let Trace::Flag(t) = &mut self.trace else {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "field trace missing",
                    ));
                };
                t.push(FlagTraceEvent::FieldWrite {
                    destination: MissionSpan::new(origin, destination),
                    statement: MissionSpan::new(origin, n.span.clone()),
                    before,
                    after: value,
                    after_step: self.steps,
                });
                let Working::Flag(v) = &mut self.work else {
                    unreachable!()
                };
                v[0].value = value;
                v[0].writes += 1;
                Ok(Flow::Value(Value::Unit))
            }
            Role::StanceShift | Role::StanceBitAnd | Role::StanceNotEqual => {
                if program.domain != Domain::Stance {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "stance operator in other domain",
                    ));
                }
                let left = self.value(program, child(0)?, depth + 1, pending_calls, mission)?;
                let right = self.value(program, child(1)?, depth + 1, pending_calls, mission)?;
                let (Value::I32(l), Value::I32(r)) = (left, right) else {
                    return Err(error(
                        CoreErrorKind::Type,
                        &n.span,
                        "stance operator requires I32",
                    ));
                };
                let value = match n.role {
                    Role::StanceShift => {
                        let amount = u32::try_from(r)
                            .map_err(|_| error(CoreErrorKind::Type, &n.span, "negative shift"))?;
                        Value::I32(l.checked_shl(amount).ok_or_else(|| {
                            error(CoreErrorKind::Type, &n.span, "shift out of range")
                        })?)
                    }
                    Role::StanceBitAnd => Value::I32(l & r),
                    Role::StanceNotEqual => Value::Bool(l != r),
                    _ => unreachable!(),
                };
                Ok(Flow::Value(value))
            }
            Role::Boolean(v) => Ok(Flow::Value(Value::Bool(v))),
            Role::DecimalI32(v) => Ok(Flow::Value(Value::I32(v))),
            Role::CompareGe => {
                let l = self.value(program, child(0)?, depth + 1, pending_calls, mission)?;
                let r = self.value(program, child(1)?, depth + 1, pending_calls, mission)?;
                match (l, r) {
                    (Value::I32(l), Value::I32(r)) => Ok(Flow::Value(Value::Bool(l >= r))),
                    _ => Err(error(
                        CoreErrorKind::Type,
                        &n.span,
                        "comparison operands are not I32",
                    )),
                }
            }
            Role::LocalRead(slot) => {
                let cell = self
                    .locals
                    .get(slot)
                    .filter(|c| c.initialized)
                    .ok_or_else(|| {
                        error(
                            CoreErrorKind::InvalidProgram,
                            &n.span,
                            "local is uninitialized or unavailable",
                        )
                    })?;
                Ok(Flow::Value(cell.value))
            }
            Role::LocalInit(slot) => {
                if self.locals.get(slot).is_none_or(|c| c.initialized) {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "invalid local initialization",
                    ));
                }
                let value = self.value(program, child(0)?, depth + 1, pending_calls, mission)?;
                if !matches!(value, Value::I32(_)) {
                    return Err(error(
                        CoreErrorKind::Type,
                        &n.span,
                        "local initializer is not I32",
                    ));
                }
                self.current_depth = depth;
                self.trace_storage(depth, &n.span)?;
                self.trace.store(slot, value, n.span.clone(), self.steps)?;
                self.locals[slot] = LocalCell {
                    initialized: true,
                    value,
                };
                Ok(Flow::Value(Value::Unit))
            }
            Role::MissionDecl(group) => self.mission_declare(
                program,
                mission.ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "missing mission metadata",
                    )
                })?,
                group,
                depth,
                pending_calls,
                &n.span,
            ),
            Role::GlobalRead => {
                if !self.mission_work()?.host.valid_environment {
                    return Err(error(
                        CoreErrorKind::Environment,
                        &n.span,
                        "global binding invalid",
                    ));
                }
                Ok(Flow::Value(Value::Game(1)))
            }
            Role::LocalPlace(slot) => {
                let c = self
                    .locals
                    .get(slot)
                    .filter(|c| c.initialized && matches!(c.value, Value::I32(_)))
                    .ok_or_else(|| {
                        error(
                            CoreErrorKind::Type,
                            &n.span,
                            "out place is not initialized I32",
                        )
                    })?;
                let _ = c;
                Ok(Flow::Value(Value::Place(u32::try_from(slot).map_err(
                    |_| error(CoreErrorKind::Type, &n.span, "place index overflow"),
                )?)))
            }
            Role::Binary(op) => self.binary(
                program,
                op,
                child(0)?,
                child(1)?,
                depth,
                pending_calls,
                mission,
                &n.span,
            ),
            Role::ScriptCall(function) => self.script_call(
                program,
                mission.ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "missing script metadata",
                    )
                })?,
                function,
                depth,
                pending_calls,
                &n.span,
            ),
            Role::Call(Operation::Mission(operation)) => self.mission_call(
                program,
                mission.ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "missing mission metadata",
                    )
                })?,
                operation,
                children,
                depth,
                pending_calls,
                &n.span,
            ),
            Role::Call(operation) => {
                if operation.domain() != program.domain {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        &n.span,
                        "IR call host domain mismatch",
                    ));
                }
                let before = self.pending_bytes;
                let pending = before.checked_add(size_of::<[Value; 2]>()).ok_or_else(|| {
                    error(
                        CoreErrorKind::Memory,
                        &n.span,
                        "pending argument bytes overflow",
                    )
                })?;
                self.charge(
                    self.work.capacity(),
                    self.trace.capacity(),
                    depth,
                    pending,
                    self.locals.capacity(),
                    &n.span,
                )?;
                self.pending_bytes = pending;
                let result = (|| {
                    let mut args = [Value::Unit; 2];
                    if children.len() > 2 {
                        return Err(error(
                            CoreErrorKind::InvalidProgram,
                            &n.span,
                            "excess IR call arguments",
                        ));
                    }
                    for (i, &id) in children.iter().enumerate() {
                        args[i] = self.value(program, id, depth + 1, pending_calls + 1, mission)?;
                    }
                    self.current_depth = depth;
                    self.host(operation, args, children.len(), &n.span, pending_calls + 1)
                        .map(Flow::Value)
                })();
                self.pending_bytes = before;
                result
            }
        }
    }
    fn value(
        &mut self,
        p: &Program,
        id: usize,
        depth: usize,
        calls: usize,
        mission: Option<&MissionCode>,
    ) -> Result<Value, CoreError> {
        match self.eval(p, id, depth, calls, mission)? {
            Flow::Value(v) => Ok(v),
            _ => Err(error(
                CoreErrorKind::InvalidProgram,
                &p.span,
                "return inside expression",
            )),
        }
    }
    fn host(
        &mut self,
        op: Operation,
        args: [Value; 2],
        argc: usize,
        span: &Range<usize>,
        call_depth: usize,
    ) -> Result<Value, CoreError> {
        if op.domain() != self.work.domain() || op.domain() != self.trace.domain() {
            return Err(error(
                CoreErrorKind::InvalidProgram,
                span,
                "host/projection domain differs",
            ));
        }
        if self.host_calls >= self.limits.max_host_calls {
            return Err(error(CoreErrorKind::HostCalls, span, "host dispatch limit"));
        }
        self.trace_storage(self.current_depth, span)?;
        let calls = self
            .host_calls
            .checked_add(1)
            .ok_or_else(|| error(CoreErrorKind::HostCalls, span, "host counter overflow"))?;
        let event = self.trace.len();
        self.trace
            .host(op, args, argc, span.clone(), self.steps, call_depth)?;
        self.host_calls = calls;
        let result = self.dispatch(op, args, argc, span);
        if let Ok(v) = result {
            self.trace.host_result(event, v, span)?;
        }
        result
    }
    fn dispatch(
        &mut self,
        op: Operation,
        args: [Value; 2],
        argc: usize,
        span: &Range<usize>,
    ) -> Result<Value, CoreError> {
        let expected = if op == Operation::Map(HostOperation::Set) {
            2
        } else {
            1
        };
        if argc != expected {
            return Err(error(
                CoreErrorKind::Type,
                span,
                "host argument count differs",
            ));
        }
        let Value::I32(key) = args[0] else {
            return Err(error(CoreErrorKind::Type, span, "host argument is not I32"));
        };
        match op {
            Operation::Mission(_) => Err(error(
                CoreErrorKind::InvalidProgram,
                span,
                "mission operation through legacy dispatch",
            )),
            Operation::Array(operation) => {
                let Working::Array(v) = &mut self.work else {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        span,
                        "array call on map host",
                    ));
                };
                match operation {
                    ArrayHostOperation::Find => {
                        let index = v
                            .iter()
                            .position(|&n| n == key)
                            .map(i32::try_from)
                            .transpose()
                            .map_err(|_| {
                                error(
                                    CoreErrorKind::InvalidProgram,
                                    span,
                                    "array index outside controlled I32",
                                )
                            })?
                            .unwrap_or(-1);
                        Ok(Value::I32(index))
                    }
                    ArrayHostOperation::RemoveOrdered => {
                        let index = usize::try_from(key)
                            .ok()
                            .filter(|&i| i < v.len())
                            .ok_or_else(|| {
                                error(
                                    CoreErrorKind::InvalidProgram,
                                    span,
                                    "invalid controlled array index",
                                )
                            })?;
                        v.remove(index);
                        Ok(Value::Unit)
                    }
                }
            }
            Operation::Map(operation) => {
                let Working::Map(v) = &self.work else {
                    return Err(error(
                        CoreErrorKind::InvalidProgram,
                        span,
                        "map call on array host",
                    ));
                };
                let found = v.binary_search_by_key(&key, |p| p.0);
                match operation {
                    HostOperation::Contains => Ok(Value::Bool(found.is_ok())),
                    HostOperation::Get => found.map(|i| Value::I32(v[i].1)).map_err(|_| {
                        error(CoreErrorKind::MissingKey, span, "controlled Get key absent")
                    }),
                    HostOperation::Remove => {
                        if let Ok(i) = found
                            && let Working::Map(v) = &mut self.work
                        {
                            v.remove(i);
                        }
                        Ok(Value::Unit)
                    }
                    HostOperation::Set => {
                        let Value::I32(value) = args[1] else {
                            return Err(error(CoreErrorKind::Type, span, "host value is not I32"));
                        };
                        match found {
                            Ok(i) => {
                                if let Working::Map(v) = &mut self.work {
                                    v[i].1 = value;
                                }
                            }
                            Err(i) => {
                                if self.work.len() >= self.limits.max_entries {
                                    return Err(error(
                                        CoreErrorKind::Entries,
                                        span,
                                        "transient upsert entry limit",
                                    ));
                                }
                                let need = self.work.len().checked_add(1).ok_or_else(|| {
                                    error(CoreErrorKind::Entries, span, "map entry overflow")
                                })?;
                                self.charge(
                                    self.work.capacity().max(need),
                                    self.trace.capacity(),
                                    self.current_depth,
                                    self.pending_bytes,
                                    self.locals.capacity(),
                                    span,
                                )?;
                                if need > self.work.capacity() {
                                    self.work.reserve(1).map_err(|_| {
                                        error(
                                            CoreErrorKind::Allocation,
                                            span,
                                            "working map growth failed",
                                        )
                                    })?;
                                }
                                self.charge(
                                    self.work.capacity(),
                                    self.trace.capacity(),
                                    self.current_depth,
                                    self.pending_bytes,
                                    self.locals.capacity(),
                                    span,
                                )?;
                                if let Working::Map(v) = &mut self.work {
                                    v.insert(i, (key, value));
                                }
                                self.peak_entries = self.peak_entries.max(self.work.len());
                            }
                        }
                        Ok(Value::Unit)
                    }
                }
            }
        }
    }
}
fn run(
    program: &Program,
    input: Input<'_>,
    args: [Value; 2],
    limits: ExecutionLimits,
    mission: Option<&MissionCode>,
) -> Run {
    let limits = limits.bounded();
    let work = input.empty_work();
    let trace = match &input {
        Input::Map(_) => Trace::Map(Vec::new()),
        Input::Array(_) => Trace::Array(Vec::new()),
        Input::Mission(_, _) => Trace::Mission(Vec::new()),
        Input::Predicate(_) => Trace::Predicate(Vec::new()),
        Input::Flag(_) => Trace::Flag(Vec::new()),
        Input::Stance(_) => Trace::Stance(Vec::new()),
    };
    let fixed = program.charged.checked_add(size_of::<Run>()).and_then(|n| {
        if mission.is_some() {
            n.checked_add(size_of::<MissionExecutionReport>())
        } else if program.domain == Domain::Stance {
            n.checked_add(size_of::<StanceReport>())
                .and_then(|v| v.checked_add(size_of::<[i32; 2]>()))
        } else if program.domain == Domain::Flag {
            n.checked_add(size_of::<ResolvedFlagMethod<'_, '_>>())
                .and_then(|v| v.checked_add(size_of::<RespawnFlagState<'_, '_>>()))
                .and_then(|v| v.checked_add(size_of::<FlagReport>()))
                .and_then(|v| v.checked_add(size_of::<FlagArguments>()))
        } else if program.domain == Domain::Predicate {
            n.checked_add(size_of::<ResolvedMissionPredicate<'_, '_>>())
                .and_then(|v| v.checked_add(size_of::<MissionPredicateReport>()))
        } else {
            Some(n)
        }
    });
    let mut r = Run {
        limits,
        args,
        work,
        trace,
        locals: Vec::new(),
        steps: 0,
        max_depth: 0,
        host_calls: 0,
        peak_entries: input.len(),
        charged_bytes: 0,
        fixed: fixed.unwrap_or(0),
        pending_bytes: 0,
        current_depth: 0,
        result: None,
        error: None,
    };
    let result = (|| {
        for (value, kind) in [
            (limits.max_steps, CoreErrorKind::Steps),
            (limits.max_depth, CoreErrorKind::Depth),
            (limits.max_host_calls, CoreErrorKind::HostCalls),
            (limits.max_entries, CoreErrorKind::Entries),
            (limits.max_trace_events, CoreErrorKind::TraceEvents),
            (limits.max_memory_bytes, CoreErrorKind::Memory),
        ] {
            if matches!(
                program.domain,
                Domain::Predicate | Domain::Flag | Domain::Stance
            ) && kind == CoreErrorKind::HostCalls
            {
                continue;
            }
            if value == 0 {
                return Err(error(kind, &program.span, "zero execution limit"));
            }
        }
        if fixed.is_none() {
            return Err(error(
                CoreErrorKind::Memory,
                &program.span,
                "fixed memory arithmetic overflow",
            ));
        }
        if program.domain != r.work.domain()
            || (program.domain != Domain::Mission
                && program.locals != usize::from(program.domain == Domain::Array))
        {
            return Err(error(
                CoreErrorKind::InvalidProgram,
                &program.span,
                "program/host/local frame domain differs",
            ));
        }
        r.limits.max_entries = r.limits.max_entries.min(input.limit());
        if input.len() > r.limits.max_entries {
            return Err(error(
                CoreErrorKind::Entries,
                &program.span,
                "initial host exceeds execution entry limit",
            ));
        }
        r.charge(input.len(), 0, 0, 0, program.locals, &program.span)?;
        r.locals.try_reserve_exact(program.locals).map_err(|_| {
            error(
                CoreErrorKind::Allocation,
                &program.span,
                "local frame allocation failed",
            )
        })?;
        r.work.reserve(input.len()).map_err(|_| {
            error(
                CoreErrorKind::Allocation,
                &program.span,
                "working state copy allocation failed",
            )
        })?;
        r.charge(
            r.work.capacity(),
            0,
            0,
            0,
            r.locals.capacity(),
            &program.span,
        )?;
        r.locals.resize(
            program.locals,
            LocalCell {
                initialized: false,
                value: Value::Unit,
            },
        );
        input.copy_into(&mut r.work);
        let root = if let Some(code) = mission {
            r.push_mission_frame(0, 0, &program.span)?;
            if !r.mission_work()?.host.valid_environment {
                return Err(error(
                    CoreErrorKind::Environment,
                    &program.span,
                    "unbound game/world environment",
                ));
            }
            code.functions[0].root
        } else if let Working::Flag(v) = &r.work {
            v.first()
                .ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &program.span,
                        "field context unavailable",
                    )
                })?
                .root
        } else if let Working::Predicate(v) | Working::Stance(v) = &r.work {
            v.first()
                .ok_or_else(|| {
                    error(
                        CoreErrorKind::InvalidProgram,
                        &program.span,
                        "predicate context unavailable",
                    )
                })?
                .root
        } else {
            0
        };
        match (program.domain, r.eval(program, root, 1, 0, mission)?) {
            (Domain::Flag, Flow::Return(Value::Bool(v), span)) => {
                if !matches!(&r.work,Working::Flag(w) if w.first().is_some_and(|c|!c.set)) {
                    return Err(error(CoreErrorKind::Type, &span, "setter returned Bool"));
                }
                Ok((Value::Bool(v), span))
            }
            (Domain::Flag, Flow::Value(Value::Unit)) => {
                let Working::Flag(w) = &r.work else {
                    unreachable!()
                };
                let c = w.first().filter(|c| c.set).ok_or_else(|| {
                    error(CoreErrorKind::Type, &program.span, "getter returned Unit")
                })?;
                Ok((Value::Unit, c.closing - 1..c.closing))
            }
            (
                Domain::Map | Domain::Predicate | Domain::Stance,
                Flow::Return(Value::Bool(v), span),
            ) => Ok((Value::Bool(v), span)),
            (Domain::Mission, Flow::Value(Value::Unit)) => {
                Ok((Value::Unit, program.span.end - 1..program.span.end))
            }
            (Domain::Array, Flow::Value(Value::Unit)) => {
                Ok((Value::Unit, program.span.end - 1..program.span.end))
            }
            _ => Err(error(
                CoreErrorKind::InvalidProgram,
                &program.span,
                "execution completion differs from function type",
            )),
        }
    })();
    match result {
        Ok(v) => r.result = Some(v),
        Err(e) => r.error = Some(e),
    }
    r
}
pub fn execute_replace_key(
    program: &ReplaceKeyProgram<'_>,
    map: &mut ControlledIntMap,
    args: ReplaceKeyArgs,
    limits: ExecutionLimits,
) -> ExecutionReport {
    let r = run(
        &program.core,
        Input::Map(map),
        [Value::I32(args.old_key), Value::I32(args.new_key)],
        limits,
        None,
    );
    let completed = r.result.is_some();
    let (return_value, return_span) = match r.result {
        Some((Value::Bool(v), span)) => (Some(v), Some(span)),
        _ => (None, None),
    };
    if completed && let Working::Map(values) = r.work {
        map.pairs = values;
    }
    let Trace::Map(trace) = r.trace else {
        unreachable!("map wrapper projection")
    };
    ExecutionReport {
        status: if completed {
            ExecutionStatus::Completed
        } else {
            ExecutionStatus::Failed
        },
        return_value,
        return_span,
        steps: r.steps,
        max_depth: r.max_depth,
        host_calls: r.host_calls,
        trace,
        committed: completed,
        peak_map_entries: r.peak_entries,
        charged_bytes: r.charged_bytes,
        error: r.error.map(CoreError::legacy),
    }
}
pub fn execute_remove_item(
    program: &RemoveItemProgram<'_>,
    array: &mut ControlledIntArray,
    args: RemoveItemArgs,
    limits: ExecutionLimits,
) -> ArrayExecutionReport {
    let r = run(
        &program.core,
        Input::Array(array),
        [Value::I32(args.value), Value::Unit],
        limits,
        None,
    );
    let completed = r.result.is_some();
    let (return_value, completion_span) = match r.result {
        Some((v, span)) => (super::Value::try_from(v).ok(), Some(span)),
        _ => (None, None),
    };
    if completed && let Working::Array(values) = r.work {
        array.values = values;
    }
    let Trace::Array(trace) = r.trace else {
        unreachable!("array wrapper projection")
    };
    ArrayExecutionReport {
        status: if completed {
            ExecutionStatus::Completed
        } else {
            ExecutionStatus::Failed
        },
        return_value,
        completion_span,
        steps: r.steps,
        max_depth: r.max_depth,
        host_calls: r.host_calls,
        trace,
        committed: completed,
        peak_entries: r.peak_entries,
        charged_bytes: r.charged_bytes,
        error: r.error.map(CoreError::legacy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn program(domain: Domain, role: Role, locals: usize) -> Program {
        Program {
            nodes: vec![Node {
                role,
                span: 0..1,
                children: 0..0,
                ty: Type::I32,
            }],
            edges: vec![],
            depth: 1,
            charged: size_of::<Program>() + size_of::<Node>(),
            domain,
            locals,
            span: 0..1,
        }
    }
    #[test]
    fn private_host_domain_uninitialized_cell_and_invalid_index_guards() {
        // Private invariant probes, not public source admission or native evidence.
        let array = ControlledIntArray::try_from_values(vec![10, 20], 2).unwrap();
        let limits = ExecutionLimits::default();
        let mismatch = run(
            &program(Domain::Map, Role::Block, 0),
            Input::Array(&array),
            [Value::Unit; 2],
            limits,
            None,
        );
        assert_eq!(mismatch.error.unwrap().kind, CoreErrorKind::InvalidProgram);
        assert_eq!(mismatch.steps, 0);
        let uninitialized = run(
            &program(Domain::Array, Role::LocalRead(0), 1),
            Input::Array(&array),
            [Value::Unit; 2],
            limits,
            None,
        );
        assert_eq!(
            uninitialized.error.unwrap().kind,
            CoreErrorKind::InvalidProgram
        );
        assert_eq!(uninitialized.host_calls, 0);
        let mut r = run(
            &program(Domain::Array, Role::Block, 1),
            Input::Array(&array),
            [Value::Unit; 2],
            limits,
            None,
        );
        for index in [-1, 2, i32::MAX] {
            let e = r
                .dispatch(
                    Operation::Array(ArrayHostOperation::RemoveOrdered),
                    [Value::I32(index), Value::Unit],
                    1,
                    &(0..1),
                )
                .unwrap_err();
            assert_eq!(e.kind, CoreErrorKind::InvalidProgram);
        }
        let e = r
            .dispatch(
                Operation::Map(HostOperation::Get),
                [Value::I32(0), Value::Unit],
                1,
                &(0..1),
            )
            .unwrap_err();
        assert_eq!(e.kind, CoreErrorKind::InvalidProgram);
        let e = r.charge(usize::MAX, 0, 0, 0, 0, &(0..1)).unwrap_err();
        assert_eq!(e.kind, CoreErrorKind::Memory);
        assert_eq!(array.values(), &[10, 20]);
        if let Working::Array(v) = r.work {
            assert_eq!(v, vec![10, 20]);
        } else {
            panic!("host changed domain");
        }
    }
}

#[cfg(test)]
#[test]
fn c22_compact_core_preserves_legacy_layouts_and_charges() {
    assert_eq!(
        (
            size_of::<Value>(),
            size_of::<Role>(),
            size_of::<Node>(),
            size_of::<Program>(),
            size_of::<Working>(),
            size_of::<Trace>(),
            size_of::<LocalCell>(),
            size_of::<Run>(),
            FRAME_BYTES
        ),
        (8, 16, 56, 96, 32, 32, 12, 280, 32)
    );
    println!(
        "C22 layout Value={} Role={} Node={} Program={} Working={} Trace={} LocalCell={} Run={} Frame={}",
        size_of::<Value>(),
        size_of::<Role>(),
        size_of::<Node>(),
        size_of::<Program>(),
        size_of::<Working>(),
        size_of::<Trace>(),
        size_of::<LocalCell>(),
        size_of::<Run>(),
        FRAME_BYTES
    );
}

fn legacy_args(args: [Value; 2], span: &Range<usize>) -> Result<[super::Value; 2], CoreError> {
    Ok([
        super::Value::try_from(args[0]).map_err(|_| {
            error(
                CoreErrorKind::Type,
                span,
                "mission value in legacy argument",
            )
        })?,
        super::Value::try_from(args[1]).map_err(|_| {
            error(
                CoreErrorKind::Type,
                span,
                "mission value in legacy argument",
            )
        })?,
    ])
}
fn mission_role(role: Role) -> Option<MissionSourceRole> {
    Some(match role {
        Role::Block => MissionSourceRole::Block,
        Role::If => MissionSourceRole::If,
        Role::ExprStmt => MissionSourceRole::ExprStmt,
        Role::Return => MissionSourceRole::Return,
        Role::MissionDecl(_) => MissionSourceRole::LocalDeclaration,
        Role::LocalRead(s) => MissionSourceRole::LocalRead(s),
        Role::LocalPlace(s) => MissionSourceRole::OutPlace(s),
        Role::DecimalI32(n) => MissionSourceRole::DecimalI32(n),
        Role::Boolean(b) => MissionSourceRole::Boolean(b),
        Role::Binary(op) => MissionSourceRole::Binary(op),
        Role::ScriptCall(f) => MissionSourceRole::ScriptCall(f),
        Role::GlobalRead => MissionSourceRole::GlobalRead,
        Role::Call(Operation::Mission(op)) => MissionSourceRole::HostCall(op),
        _ => return None,
    })
}
impl Run {
    fn mission_work(&self) -> Result<&MissionWorking, CoreError> {
        if let Working::Mission(v) = &self.work
            && let Some(w) = v.first()
        {
            Ok(w)
        } else {
            Err(error(
                CoreErrorKind::InvalidProgram,
                &(0..0),
                "mission working state unavailable",
            ))
        }
    }
    fn mission_work_mut(&mut self) -> Result<&mut MissionWorking, CoreError> {
        if let Working::Mission(v) = &mut self.work
            && let Some(w) = v.first_mut()
        {
            Ok(w)
        } else {
            Err(error(
                CoreErrorKind::InvalidProgram,
                &(0..0),
                "mission working state unavailable",
            ))
        }
    }
    fn mission_frame_bytes(&self) -> Option<usize> {
        match &self.work {
            Working::Mission(v) => v.iter().try_fold(0usize, |n, w| {
                n.checked_add(w.frames.capacity().checked_mul(size_of::<MissionFrame>())?)
            }),
            _ => Some(0),
        }
    }
    fn charge_now(
        &mut self,
        depth: usize,
        pending: usize,
        span: &Range<usize>,
    ) -> Result<(), CoreError> {
        self.charge(
            self.work.capacity(),
            self.trace.capacity(),
            depth,
            pending,
            self.locals.capacity(),
            span,
        )
    }
    fn push_mission_frame(
        &mut self,
        function: usize,
        base: usize,
        span: &Range<usize>,
    ) -> Result<(), CoreError> {
        let w = self.mission_work()?;
        if w.frames.len() >= w.frame_limit || w.frames.iter().any(|f| f.function == function) {
            return Err(error(
                CoreErrorKind::Frames,
                span,
                "script frame or recursion limit",
            ));
        }
        let additional =
            usize::from(w.frames.len() == w.frames.capacity()) * size_of::<MissionFrame>();
        let pending = self
            .pending_bytes
            .checked_add(additional)
            .ok_or_else(|| error(CoreErrorKind::Memory, span, "frame arithmetic overflow"))?;
        self.charge_now(base, pending, span)?;
        self.mission_work_mut()?
            .frames
            .try_reserve_exact(1)
            .map_err(|_| error(CoreErrorKind::Allocation, span, "script frame allocation"))?;
        self.charge_now(base, self.pending_bytes, span)?;
        let w = self.mission_work_mut()?;
        w.frames.push(MissionFrame { function, base });
        w.max_frames = w.max_frames.max(w.frames.len());
        Ok(())
    }
    fn script_call(
        &mut self,
        program: &Program,
        code: &MissionCode,
        function: usize,
        depth: usize,
        calls: usize,
        span: &Range<usize>,
    ) -> Result<Flow, CoreError> {
        let f = code
            .functions
            .get(function)
            .filter(|_| function == 1)
            .ok_or_else(|| {
                error(
                    CoreErrorKind::InvalidProgram,
                    span,
                    "script function unavailable",
                )
            })?;
        self.push_mission_frame(function, depth, span)?;
        let w = self.mission_work_mut()?;
        w.script_calls = w
            .script_calls
            .checked_add(1)
            .ok_or_else(|| error(CoreErrorKind::Steps, span, "script counter overflow"))?;
        let result = self.eval(program, f.root, depth + 1, calls, Some(code));
        self.mission_work_mut()?.frames.pop();
        match result? {
            Flow::Return(v, _) if value_type(v) == f.result => Ok(Flow::Value(v)),
            _ => Err(error(
                CoreErrorKind::Type,
                span,
                "script return type differs",
            )),
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn binary(
        &mut self,
        program: &Program,
        op: MissionBinary,
        left: usize,
        right: usize,
        depth: usize,
        calls: usize,
        code: Option<&MissionCode>,
        span: &Range<usize>,
    ) -> Result<Flow, CoreError> {
        let l = self.value(program, left, depth + 1, calls, code)?;
        if (op == MissionBinary::And && l == Value::Bool(false))
            || (op == MissionBinary::Or && l == Value::Bool(true))
        {
            return Ok(Flow::Value(l));
        }
        let r = self.value(program, right, depth + 1, calls, code)?;
        let value = match (op, l, r) {
            (MissionBinary::And, Value::Bool(l), Value::Bool(r)) => Value::Bool(l && r),
            (MissionBinary::Or, Value::Bool(l), Value::Bool(r)) => Value::Bool(l || r),
            (MissionBinary::Equal, Value::I32(l), Value::I32(r)) => Value::Bool(l == r),
            (MissionBinary::Less, Value::I32(l), Value::I32(r)) => Value::Bool(l < r),
            (MissionBinary::Greater, Value::I32(l), Value::I32(r)) => Value::Bool(l > r),
            (MissionBinary::Add, Value::I32(l), Value::I32(r)) => {
                Value::I32(l.checked_add(r).ok_or_else(|| {
                    error(
                        CoreErrorKind::Type,
                        span,
                        "controlled I32 addition overflow",
                    )
                })?)
            }
            _ => {
                return Err(error(
                    CoreErrorKind::Type,
                    span,
                    "binary operand types differ",
                ));
            }
        };
        Ok(Flow::Value(value))
    }
    fn mission_write(
        &mut self,
        slot: usize,
        value: Value,
        kind: MissionWriteKind,
        span: &Range<usize>,
        depth: usize,
        batch: Option<usize>,
    ) -> Result<(), CoreError> {
        if slot >= self.locals.len() {
            return Err(error(
                CoreErrorKind::InvalidProgram,
                span,
                "local write slot unavailable",
            ));
        }
        if batch.is_none() {
            self.trace_storage(depth, span)?;
        }
        let Trace::Mission(trace) = &mut self.trace else {
            return Err(error(
                CoreErrorKind::InvalidProgram,
                span,
                "local write trace domain",
            ));
        };
        trace.push(MissionTraceEvent::LocalWrite {
            slot,
            value: value.into(),
            kind,
            span: MissionSpan::new(MissionOrigin::MissionFile, span.clone()),
            after_step: self.steps,
            batch,
        });
        self.locals[slot] = LocalCell {
            initialized: true,
            value,
        };
        Ok(())
    }
    fn mission_declare(
        &mut self,
        program: &Program,
        code: &MissionCode,
        group: usize,
        depth: usize,
        calls: usize,
        span: &Range<usize>,
    ) -> Result<Flow, CoreError> {
        let range = code.groups.get(group).ok_or_else(|| {
            error(
                CoreErrorKind::InvalidProgram,
                span,
                "declaration group unavailable",
            )
        })?;
        let declarations = code.declarations.get(range.clone()).ok_or_else(|| {
            error(
                CoreErrorKind::InvalidProgram,
                span,
                "declaration metadata unavailable",
            )
        })?;
        for d in declarations {
            if self.locals.get(d.slot).is_none_or(|c| c.initialized) {
                return Err(error(
                    CoreErrorKind::InvalidProgram,
                    span,
                    "local already initialized",
                ));
            }
            let default = match d.ty {
                Type::Hive => Value::NullHive,
                Type::I32 => Value::I32(0),
                _ => {
                    return Err(error(
                        CoreErrorKind::Type,
                        span,
                        "unsupported local default",
                    ));
                }
            };
            self.mission_write(
                d.slot,
                default,
                MissionWriteKind::Default,
                &d.span,
                depth,
                None,
            )?;
            if let Some(init) = d.initializer {
                let value = self.value(program, init, depth + 1, calls, Some(code))?;
                if value_type(value) != d.ty {
                    return Err(error(
                        CoreErrorKind::Type,
                        &d.span,
                        "initializer result type",
                    ));
                }
                self.mission_write(
                    d.slot,
                    value,
                    MissionWriteKind::Initializer,
                    &d.span,
                    depth,
                    None,
                )?;
            }
        }
        Ok(Flow::Value(Value::Unit))
    }
    #[allow(clippy::too_many_arguments)]
    fn mission_call(
        &mut self,
        program: &Program,
        code: &MissionCode,
        op: MissionHostOperation,
        children: &[usize],
        depth: usize,
        calls: usize,
        span: &Range<usize>,
    ) -> Result<Flow, CoreError> {
        let before = self.pending_bytes;
        // Charge actual bounded argument, receiver, place and out-tuple scratch, while
        // retaining legacy two-value pending charges for map/array calls.
        let extra = size_of::<[Value; 6]>()
            + size_of::<[Value; 5]>()
            + size_of::<[usize; 5]>()
            + size_of::<[i32; 5]>();
        self.pending_bytes = before.checked_add(extra).ok_or_else(|| {
            error(
                CoreErrorKind::Memory,
                span,
                "mission argument arithmetic overflow",
            )
        })?;
        let result = (|| {
            self.charge_now(depth, self.pending_bytes, span)?;
            if children.len() > 6 {
                return Err(error(
                    CoreErrorKind::InvalidProgram,
                    span,
                    "excess mission operands",
                ));
            }
            let mut values = [Value::Unit; 6];
            for (i, &child) in children.iter().enumerate() {
                values[i] = self.value(program, child, depth + 1, calls + 1, Some(code))?;
            }
            self.current_depth = depth;
            let base = usize::from(op != MissionHostOperation::CreateHive);
            let expected = base
                + if matches!(
                    op,
                    MissionHostOperation::GetDate | MissionHostOperation::SetDate
                ) {
                    5
                } else {
                    0
                };
            if children.len() != expected {
                return Err(error(
                    CoreErrorKind::Type,
                    span,
                    "mission host arity differs",
                ));
            }
            let receiver = if base == 1 { Some(values[0]) } else { None };
            let expected_receiver = match op {
                MissionHostOperation::CreateHive => None,
                MissionHostOperation::InitOffline => Some(Value::Hive(1)),
                MissionHostOperation::GetWorld => Some(Value::Game(1)),
                _ => Some(Value::World(1)),
            };
            if receiver != expected_receiver {
                return Err(error(
                    CoreErrorKind::Receiver,
                    span,
                    "controlled receiver identity differs",
                ));
            }
            let mut args = [Value::Unit; 5];
            args[..children.len() - base].copy_from_slice(&values[base..children.len()]);
            let mut places = [usize::MAX; 5];
            let mut date = [0; 5];
            if op == MissionHostOperation::GetDate {
                for (i, value) in args.iter().enumerate() {
                    let Value::Place(slot) = value else {
                        return Err(error(
                            CoreErrorKind::Type,
                            span,
                            "GetDate requires local places",
                        ));
                    };
                    let slot = *slot as usize;
                    if places[..i].contains(&slot)
                        || self
                            .locals
                            .get(slot)
                            .is_none_or(|c| !c.initialized || !matches!(c.value, Value::I32(_)))
                    {
                        return Err(error(
                            CoreErrorKind::Type,
                            span,
                            "invalid/aliased out place",
                        ));
                    }
                    places[i] = slot;
                }
            }
            if op == MissionHostOperation::SetDate {
                for (i, value) in args.iter().enumerate() {
                    let Value::I32(v) = value else {
                        return Err(error(
                            CoreErrorKind::Type,
                            span,
                            "SetDate requires I32 values",
                        ));
                    };
                    date[i] = *v;
                }
            }
            if self.host_calls >= self.limits.max_host_calls {
                return Err(error(CoreErrorKind::HostCalls, span, "host dispatch limit"));
            }
            // Admit the complete host/out batch before dispatch. No partial out writes
            // can appear on host failure, trace exhaustion or allocation failure.
            self.trace_batch(
                if op == MissionHostOperation::GetDate {
                    6
                } else {
                    1
                },
                depth,
                span,
            )?;
            let index = self.trace.len();
            let origin = self
                .mission_work()?
                .frames
                .last()
                .and_then(|f| code.functions.get(f.function))
                .map(|f| f.origin)
                .ok_or_else(|| error(CoreErrorKind::Frames, span, "host frame unavailable"))?;
            let Trace::Mission(trace) = &mut self.trace else {
                return Err(error(
                    CoreErrorKind::InvalidProgram,
                    span,
                    "mission trace unavailable",
                ));
            };
            trace.push(MissionTraceEvent::HostCall {
                operation: op,
                receiver: receiver.map(Into::into),
                args: args.map(Into::into),
                argc: children.len() - base,
                result: None,
                out_values: None,
                span: MissionSpan::new(origin, span.clone()),
                after_step: self.steps,
                call_depth: calls + 1,
            });
            self.host_calls += 1;
            if self.mission_work()?.host.fault == Some(op) {
                self.mission_work_mut()?.failed_operation = Some(op);
                return Err(error(
                    CoreErrorKind::HostFailure,
                    span,
                    "injected before-effect host failure",
                ));
            }
            let result = match op {
                MissionHostOperation::CreateHive => {
                    if self.mission_work()?.host.hive {
                        Value::Hive(1)
                    } else {
                        Value::NullHive
                    }
                }
                MissionHostOperation::InitOffline => {
                    let w = self.mission_work_mut()?;
                    w.host.state.init_offline_count = w
                        .host
                        .state
                        .init_offline_count
                        .checked_add(1)
                        .ok_or_else(|| {
                            error(CoreErrorKind::Type, span, "fixture init counter overflow")
                        })?;
                    Value::Unit
                }
                MissionHostOperation::GetWorld => Value::World(1),
                MissionHostOperation::GetDate => {
                    date = self.mission_work()?.host.state.date.values();
                    Value::Unit
                }
                MissionHostOperation::SetDate => {
                    self.mission_work_mut()?.host.state.date = MissionDate::from_values(date);
                    Value::Unit
                }
            };
            if let Trace::Mission(trace) = &mut self.trace
                && let Some(MissionTraceEvent::HostCall {
                    result: r,
                    out_values,
                    ..
                }) = trace.get_mut(index)
            {
                *r = Some(result.into());
                if op == MissionHostOperation::GetDate {
                    *out_values = Some(date);
                }
            }
            if op == MissionHostOperation::GetDate {
                for i in 0..5 {
                    self.mission_write(
                        places[i],
                        Value::I32(date[i]),
                        MissionWriteKind::Out,
                        span,
                        depth,
                        Some(self.host_calls),
                    )?;
                }
            }
            Ok(Flow::Value(result))
        })();
        self.pending_bytes = before;
        result
    }
}
fn value_type(v: Value) -> Type {
    match v {
        Value::Unit => Type::Unit,
        Value::Bool(_) => Type::Bool,
        Value::I32(_) => Type::I32,
        Value::NullHive | Value::Hive(_) => Type::Hive,
        Value::Game(_) => Type::Game,
        Value::World(_) => Type::World,
        Value::Place(_) => Type::Place,
    }
}
pub(crate) fn execute_mission(
    program: &MissionMainProgram<'_>,
    host: &mut ControlledMissionHost,
    limits: MissionLimits,
) -> MissionExecutionReport {
    let limits = limits.bounded();
    let legacy_limits = ExecutionLimits {
        max_steps: limits.max_steps,
        max_depth: limits.max_depth,
        max_host_calls: limits.max_host_calls,
        max_entries: 1,
        max_trace_events: limits.max_trace_events,
        max_memory_bytes: limits.max_memory_bytes,
    };
    let r = run(
        &program.core,
        Input::Mission(host, limits.max_frames),
        [Value::Unit; 2],
        legacy_limits,
        Some(&program.code),
    );
    let committed = r.result.is_some();
    let mut working = host.snapshot();
    let mut max_frames = 0;
    let mut script_calls = 0;
    let mut origin = MissionOrigin::MissionFile;
    let mut failed_operation = None;
    if let Working::Mission(w) = &r.work
        && let Some(w) = w.first()
    {
        working = w.host.snapshot();
        max_frames = w.max_frames;
        script_calls = w.script_calls;
        origin = w.error_origin.unwrap_or(MissionOrigin::MissionFile);
        failed_operation = w.failed_operation;
    }
    let mut final_cells = [MissionLocalCell::Unreached; 8];
    for (target, cell) in final_cells.iter_mut().zip(&r.locals) {
        if cell.initialized {
            *target = MissionLocalCell::Value(cell.value.into());
        }
    }
    if committed {
        host.state = working;
    }
    let (return_value, completion_span) = r.result.map_or((None, None), |(v, span)| {
        (
            Some(v.into()),
            Some(MissionSpan::new(MissionOrigin::MissionFile, span)),
        )
    });
    let error = r.error.map(|e| MissionExecutionError {
        kind: match e.kind {
            CoreErrorKind::Steps => MissionExecutionErrorKind::Steps,
            CoreErrorKind::Depth => MissionExecutionErrorKind::Depth,
            CoreErrorKind::Frames => MissionExecutionErrorKind::Frames,
            CoreErrorKind::HostCalls => MissionExecutionErrorKind::HostCalls,
            CoreErrorKind::TraceEvents => MissionExecutionErrorKind::TraceEvents,
            CoreErrorKind::Memory => MissionExecutionErrorKind::Memory,
            CoreErrorKind::Allocation => MissionExecutionErrorKind::Allocation,
            CoreErrorKind::Environment => MissionExecutionErrorKind::Environment,
            CoreErrorKind::Receiver => MissionExecutionErrorKind::Receiver,
            CoreErrorKind::HostFailure => MissionExecutionErrorKind::HostFailure,
            CoreErrorKind::Type => MissionExecutionErrorKind::Type,
            _ => MissionExecutionErrorKind::InvalidProgram,
        },
        span: Some(MissionSpan::new(origin, e.span)),
        operation: failed_operation,
        message: e.message,
    });
    let trace_capacity = r.trace.capacity();
    let trace = if let Trace::Mission(trace) = r.trace {
        trace
    } else {
        Vec::new()
    };
    MissionExecutionReport {
        source_identity: program.source.identity().clone(),
        status: if committed {
            MissionExecutionStatus::Completed
        } else {
            MissionExecutionStatus::Failed
        },
        return_value,
        completion_span,
        error,
        steps: r.steps,
        max_depth: r.max_depth,
        max_frames,
        script_calls,
        host_calls: r.host_calls,
        trace_capacity,
        trace,
        final_cells,
        working,
        caller: host.snapshot(),
        committed,
        charged_bytes: r.charged_bytes,
    }
}

#[cfg(test)]
mod c22_guards {
    use super::*;
    #[test]
    fn private_mission_receiver_environment_and_legacy_projection_guards() {
        for value in [
            Value::NullHive,
            Value::Hive(1),
            Value::Game(1),
            Value::World(1),
            Value::Place(0),
        ] {
            assert!(super::super::Value::try_from(value).is_err());
            let mut trace = Trace::Map(Vec::new());
            assert_eq!(
                trace.host_result(0, value, &(0..1)).unwrap_err().kind,
                CoreErrorKind::Type
            );
        }
        let p = Program {
            nodes: vec![
                Node {
                    role: Role::Call(Operation::Mission(MissionHostOperation::InitOffline)),
                    span: 0..4,
                    children: 0..1,
                    ty: Type::Unit,
                },
                Node {
                    role: Role::DecimalI32(0),
                    span: 1..2,
                    children: 1..1,
                    ty: Type::I32,
                },
            ],
            edges: vec![1],
            depth: 2,
            charged: 512,
            domain: Domain::Mission,
            locals: 8,
            span: 0..4,
        };
        let code = MissionCode {
            functions: [
                crate::mission_entry::MissionFunction {
                    root: 0,
                    nodes: 0..2,
                    origin: MissionOrigin::MissionFile,
                    result: Type::Unit,
                },
                crate::mission_entry::MissionFunction {
                    root: 0,
                    nodes: 2..2,
                    origin: MissionOrigin::PackageMember(243),
                    result: Type::Game,
                },
            ],
            groups: Vec::new(),
            declarations: Vec::new(),
        };
        let mut host = ControlledMissionHost::new(
            MissionDate {
                year: 2026,
                month: 9,
                day: 19,
                hour: 13,
                minute: 47,
            },
            true,
        );
        let before = host.snapshot();
        let r = run(
            &p,
            Input::Mission(&host, 2),
            [Value::Unit; 2],
            ExecutionLimits::default(),
            Some(&code),
        );
        assert_eq!(r.error.unwrap().kind, CoreErrorKind::Receiver);
        assert_eq!(r.host_calls, 0);
        assert_eq!(host.snapshot(), before);
        host.valid_environment = false;
        let r = run(
            &p,
            Input::Mission(&host, 2),
            [Value::Unit; 2],
            ExecutionLimits::default(),
            Some(&code),
        );
        assert_eq!(r.error.unwrap().kind, CoreErrorKind::Environment);
        assert_eq!(r.host_calls, 0);
        assert_eq!(r.steps, 0);
        assert!(matches!(r.trace,Trace::Mission(v) if v.is_empty()));
        assert_eq!(host.snapshot(), before);
    }
}

#[cfg(test)]
pub(crate) fn execute_c22_private_fixture(
    program: &Program,
    code: &MissionCode,
    host: &ControlledMissionHost,
) -> (bool, MissionHostSnapshot, Vec<MissionTraceEvent>) {
    let r = run(
        program,
        Input::Mission(host, 4),
        [Value::Unit; 2],
        ExecutionLimits {
            max_steps: 256,
            max_depth: 32,
            max_host_calls: 32,
            max_entries: 1,
            max_trace_events: 512,
            max_memory_bytes: 1048576,
        },
        Some(code),
    );
    let state = if let Working::Mission(v) = &r.work {
        v.first().map_or(host.snapshot(), |w| w.host.snapshot())
    } else {
        host.snapshot()
    };
    (
        r.result.is_some(),
        state,
        if let Trace::Mission(v) = r.trace {
            v
        } else {
            Vec::new()
        },
    )
}

pub(crate) fn execute_predicate(
    binding: &ResolvedMissionPredicate<'_, '_>,
    limits: PredicateLimits,
) -> MissionPredicateReport {
    let limits = limits.bounded();
    if let Err(error) = predicates::admit(binding, limits) {
        return predicates::failed_report(binding, PredicateStage::Admission, error);
    }
    let method = binding.method();
    let root = method.root;
    let Some(end) = root
        .checked_add(3)
        .filter(|&end| end <= binding.program.core.nodes.len())
    else {
        return predicates::failed_report(
            binding,
            PredicateStage::Admission,
            predicates::exec_error(
                MissionExecutionErrorKind::InvalidProgram,
                Some(method.body.clone()),
                "predicate sealed root unavailable",
            ),
        );
    };
    let context = PredicateContext {
        root,
        end,
        origin: method.body.origin,
    };
    let r = run(
        &binding.program.core,
        Input::Predicate(context),
        [Value::Unit; 2],
        ExecutionLimits {
            max_steps: limits.max_steps,
            max_depth: limits.max_depth,
            max_host_calls: 0,
            max_entries: 1,
            max_trace_events: limits.max_trace_events,
            max_memory_bytes: limits.max_memory_bytes,
        },
        None,
    );
    let error = r.error.map(|e| {
        let kind = match e.kind {
            CoreErrorKind::Steps => MissionExecutionErrorKind::Steps,
            CoreErrorKind::Depth => MissionExecutionErrorKind::Depth,
            CoreErrorKind::TraceEvents => MissionExecutionErrorKind::TraceEvents,
            CoreErrorKind::Memory => MissionExecutionErrorKind::Memory,
            CoreErrorKind::Allocation => MissionExecutionErrorKind::Allocation,
            CoreErrorKind::Type => MissionExecutionErrorKind::Type,
            _ => MissionExecutionErrorKind::InvalidProgram,
        };
        let span = if kind == MissionExecutionErrorKind::Depth || e.span == (0..0) {
            method.body.clone()
        } else {
            MissionSpan::new(context.origin, e.span)
        };
        predicates::exec_error(kind, Some(span), e.message)
    });
    let placeholder = predicates::exec_error(
        MissionExecutionErrorKind::InvalidProgram,
        Some(method.body.clone()),
        "predicate did not complete Bool",
    );
    let mut report = predicates::failed_report(
        binding,
        if r.steps == 0 {
            PredicateStage::Admission
        } else {
            PredicateStage::Execution
        },
        error.unwrap_or(placeholder),
    );
    if let Some((Value::Bool(value), span)) = r.result {
        report.value = Some(value);
        report.return_span = Some(MissionSpan::new(context.origin, span));
        report.status = MissionExecutionStatus::Completed;
        report.stage = PredicateStage::Completed;
        report.error = None;
    }
    report.steps = r.steps;
    report.max_depth = r.max_depth;
    report.frames = usize::from(r.steps > 0);
    report.charged_bytes = r.charged_bytes;
    report.trace_capacity = r.trace.capacity();
    if let Trace::Predicate(trace) = r.trace {
        report.trace = trace;
    }
    report
}

#[cfg(test)]
pub(crate) fn execute_c25_private_predicate(
    program: &Program,
    root: usize,
    origin: MissionOrigin,
) -> (Option<bool>, Vec<PredicateSourceVisit>) {
    let r = run(
        program,
        Input::Predicate(PredicateContext {
            root,
            end: root + 3,
            origin,
        }),
        [Value::Unit; 2],
        ExecutionLimits {
            max_steps: 32,
            max_depth: 16,
            max_host_calls: 0,
            max_entries: 1,
            max_trace_events: 32,
            max_memory_bytes: 65536,
        },
        None,
    );
    (
        r.result.and_then(|(v, _)| {
            if let Value::Bool(b) = v {
                Some(b)
            } else {
                None
            }
        }),
        if let Trace::Predicate(v) = r.trace {
            v
        } else {
            Vec::new()
        },
    )
}

#[cfg(test)]
#[test]
fn c25_host_free_projection_rejects_foreign_role_before_host_dispatch() {
    let p = Program {
        nodes: vec![Node {
            role: Role::Call(Operation::Mission(MissionHostOperation::CreateHive)),
            span: 10..12,
            children: 0..0,
            ty: Type::Hive,
        }],
        edges: Vec::new(),
        depth: 1,
        charged: 512,
        domain: Domain::Predicate,
        locals: 0,
        span: 10..12,
    };
    let r = run(
        &p,
        Input::Predicate(PredicateContext {
            root: 0,
            end: 1,
            origin: MissionOrigin::PackageMember(243),
        }),
        [Value::Unit; 2],
        ExecutionLimits {
            max_host_calls: 0,
            ..ExecutionLimits::default()
        },
        None,
    );
    assert_eq!(r.error.unwrap().kind, CoreErrorKind::InvalidProgram);
    assert_eq!(r.host_calls, 0);
    assert_eq!(r.steps, 0);
    assert!(matches!(r.trace,Trace::Predicate(v)if v.is_empty()));
}

pub(crate) fn execute_flag(
    binding: &ResolvedFlagMethod<'_, '_>,
    state: &mut RespawnFlagState<'_, '_>,
    args: FlagArguments,
    limits: FlagLimits,
) -> FlagReport {
    let before = state.value;
    let method = binding.method();
    let set = method.method == RespawnFlagMethod::Set;
    let fail = |kind, message| {
        respawn_flag::failed(
            binding,
            before,
            respawn_flag::exec_error(kind, Some(method.body.clone()), message),
        )
    };
    if !std::ptr::eq(binding.program, state.program) {
        return fail(
            MissionExecutionErrorKind::Receiver,
            "field image belongs to another program",
        );
    }
    let arg = match (set, args) {
        (true, FlagArguments::Bool(v)) => Value::Bool(v),
        (false, FlagArguments::None) => Value::Unit,
        _ => {
            return fail(
                MissionExecutionErrorKind::Type,
                "field method argument arity/type differs",
            );
        }
    };
    let Some(end) = method
        .root
        .checked_add(3)
        .filter(|&e| e <= binding.program.core.nodes.len())
    else {
        return fail(
            MissionExecutionErrorKind::InvalidProgram,
            "sealed field root unavailable",
        );
    };
    let context = FlagContext {
        root: method.root,
        end,
        origin: method.body.origin,
        value: before,
        destination: method
            .destination
            .as_ref()
            .map_or(0..0, |s| s.range.clone()),
        closing: method.body.range.end,
        writes: 0,
        set,
    };
    let limits = limits.bounded();
    let r = run(
        &binding.program.core,
        Input::Flag(context.clone()),
        [arg, Value::Unit],
        ExecutionLimits {
            max_steps: limits.max_steps,
            max_depth: limits.max_depth,
            max_host_calls: 0,
            max_entries: 1,
            max_trace_events: limits.max_trace_events,
            max_memory_bytes: limits.max_memory_bytes,
        },
        None,
    );
    let mut report = fail(
        MissionExecutionErrorKind::InvalidProgram,
        "field execution incomplete",
    );
    report.stage = if r.steps == 0 {
        FlagStage::Admission
    } else {
        FlagStage::Execution
    };
    if let Some(e) = r.error {
        let kind = match e.kind {
            CoreErrorKind::Steps => MissionExecutionErrorKind::Steps,
            CoreErrorKind::Depth => MissionExecutionErrorKind::Depth,
            CoreErrorKind::TraceEvents => MissionExecutionErrorKind::TraceEvents,
            CoreErrorKind::Memory => MissionExecutionErrorKind::Memory,
            CoreErrorKind::Allocation => MissionExecutionErrorKind::Allocation,
            CoreErrorKind::Type => MissionExecutionErrorKind::Type,
            _ => MissionExecutionErrorKind::InvalidProgram,
        };
        report.error = Some(respawn_flag::exec_error(
            kind,
            Some(MissionSpan::new(context.origin, e.span)),
            e.message,
        ));
    }
    if let Working::Flag(w) = &r.work
        && let Some(c) = w.first()
    {
        report.working = c.value;
        report.field_writes = c.writes;
    }
    if let Some((value, span)) = r.result {
        report.value = Some(match value {
            Value::Unit => FlagValue::Unit,
            Value::Bool(v) => FlagValue::Bool(v),
            _ => unreachable!("checked field completion"),
        });
        report.return_span = Some(MissionSpan::new(context.origin, span));
        report.status = MissionExecutionStatus::Completed;
        report.stage = FlagStage::Completed;
        report.error = None;
        if set {
            state.value = report.working;
            report.committed = true;
        }
    }
    report.after = state.value;
    report.steps = r.steps;
    report.max_depth = r.max_depth;
    report.frames = usize::from(r.steps > 0);
    report.host_calls = r.host_calls;
    report.charged_bytes = r.charged_bytes;
    report.trace_capacity = r.trace.capacity();
    if let Trace::Flag(t) = r.trace {
        report.trace = t;
    }
    report
}

#[cfg(test)]
mod c27_guards {
    use super::*;
    fn field_program(operand: Role) -> Program {
        Program {
            nodes: vec![
                Node {
                    role: Role::Block,
                    span: 0..10,
                    children: 0..1,
                    ty: Type::Unit,
                },
                Node {
                    role: Role::FieldStore(0),
                    span: 1..9,
                    children: 1..2,
                    ty: Type::Unit,
                },
                Node {
                    role: operand,
                    span: 5..6,
                    children: 2..2,
                    ty: Type::Bool,
                },
            ],
            edges: vec![1, 2],
            depth: 3,
            charged: size_of::<Program>() + 3 * size_of::<Node>() + 2 * size_of::<usize>(),
            domain: Domain::Flag,
            locals: 0,
            span: 0..10,
        }
    }
    fn context() -> FlagContext {
        FlagContext {
            root: 0,
            end: 3,
            origin: MissionOrigin::PackageMember(3044),
            value: false,
            destination: 1..2,
            closing: 10,
            writes: 0,
            set: true,
        }
    }
    fn limits() -> ExecutionLimits {
        ExecutionLimits {
            max_host_calls: 0,
            ..ExecutionLimits::default()
        }
    }
    #[test]
    fn c27_private_field_type_slot_provenance_and_host_rejection() {
        let r = run(
            &field_program(Role::Argument(0)),
            Input::Flag(context()),
            [Value::I32(1), Value::Unit],
            limits(),
            None,
        );
        assert_eq!(r.error.unwrap().kind, CoreErrorKind::Type);
        assert!(matches!(r.work,Working::Flag(v)if !v[0].value&&v[0].writes==0));
        assert_eq!(r.steps, 3);
        assert_eq!(r.host_calls, 0);
        for role in [
            Role::FieldRead(1),
            Role::Call(Operation::Map(HostOperation::Contains)),
        ] {
            let r = run(
                &field_program(role),
                Input::Flag(context()),
                [Value::Bool(true), Value::Unit],
                limits(),
                None,
            );
            assert_eq!(r.error.unwrap().kind, CoreErrorKind::InvalidProgram);
            assert_eq!(r.host_calls, 0);
            assert!(matches!(r.work,Working::Flag(v)if !v[0].value&&v[0].writes==0));
        }
        let mut c = context();
        c.end = 2;
        let r = run(
            &field_program(Role::Argument(0)),
            Input::Flag(c),
            [Value::Bool(true), Value::Unit],
            limits(),
            None,
        );
        assert_eq!(r.error.unwrap().kind, CoreErrorKind::InvalidProgram);
        assert_eq!(r.steps, 2);
        eprintln!(
            "C27 layout Value={} Role={} Node={} Program={} Working={} Trace={} Run={} FlagContext={} FlagTrace={} FlagReport={} FlagState={} Binding={}",
            size_of::<Value>(),
            size_of::<Role>(),
            size_of::<Node>(),
            size_of::<Program>(),
            size_of::<Working>(),
            size_of::<Trace>(),
            size_of::<Run>(),
            size_of::<FlagContext>(),
            size_of::<FlagTraceEvent>(),
            size_of::<FlagReport>(),
            size_of::<RespawnFlagState<'_, '_>>(),
            size_of::<ResolvedFlagMethod<'_, '_>>()
        );
    }
}

pub(crate) fn execute_stance(
    program: &PlayerStanceProgram<'_>,
    stance: i32,
    mask: i32,
    limits: StanceLimits,
) -> StanceReport {
    if !(0..=30).contains(&stance) || mask < 0 {
        return player_stance::failed(
            StanceErrorKind::InputOutOfDomain,
            None,
            "stance or mask outside controlled domain",
        );
    }
    let limits = limits.bounded();
    let context = PredicateContext {
        root: 0,
        end: program.core.nodes.len(),
        origin: program.body.origin,
    };
    let r = run(
        &program.core,
        Input::Stance(context),
        [Value::I32(stance), Value::I32(mask)],
        ExecutionLimits {
            max_steps: limits.max_steps,
            max_depth: limits.max_depth,
            max_host_calls: 0,
            max_entries: 1,
            max_trace_events: limits.max_trace_events,
            max_memory_bytes: limits.max_memory_bytes,
        },
        None,
    );
    let mut report = player_stance::failed(
        StanceErrorKind::InvalidProgram,
        Some(program.body.clone()),
        "stance execution incomplete",
    );
    report.stage = if r.steps == 0 {
        StanceStage::Admission
    } else {
        StanceStage::Execution
    };
    if let Some(e) = r.error {
        let kind = match e.kind {
            CoreErrorKind::Steps => StanceErrorKind::Steps,
            CoreErrorKind::Depth => StanceErrorKind::Depth,
            CoreErrorKind::TraceEvents => StanceErrorKind::TraceEvents,
            CoreErrorKind::Memory => StanceErrorKind::Memory,
            CoreErrorKind::Allocation => StanceErrorKind::Allocation,
            CoreErrorKind::Type => StanceErrorKind::Type,
            _ => StanceErrorKind::InvalidProgram,
        };
        report.error = Some(player_stance::error(
            kind,
            Some(MissionSpan::new(context.origin, e.span)),
            e.message,
        ));
    }
    if let Some((Value::Bool(v), span)) = r.result {
        report.value = Some(v);
        report.return_span = Some(MissionSpan::new(context.origin, span));
        report.stage = StanceStage::Completed;
        report.error = None;
    }
    report.steps = r.steps;
    report.max_depth = r.max_depth;
    report.frames = usize::from(r.steps > 0);
    report.host_calls = r.host_calls;
    report.charged_bytes = r.charged_bytes;
    report.trace_capacity = r.trace.capacity();
    if let Trace::Stance(trace) = r.trace {
        report.trace = trace;
    }
    report
}

#[cfg(test)]
mod c33_private_guards {
    use super::*;
    #[test]
    fn stance_operator_rejects_non_i32_without_host_calls() {
        let program = Program {
            nodes: vec![
                Node {
                    role: Role::StanceShift,
                    span: 0..4,
                    children: 0..2,
                    ty: Type::I32,
                },
                Node {
                    role: Role::Argument(0),
                    span: 0..1,
                    children: 2..2,
                    ty: Type::I32,
                },
                Node {
                    role: Role::Argument(1),
                    span: 3..4,
                    children: 2..2,
                    ty: Type::I32,
                },
            ],
            edges: vec![1, 2],
            depth: 2,
            charged: size_of::<Program>() + 3 * size_of::<Node>() + 2 * size_of::<usize>(),
            domain: Domain::Stance,
            locals: 0,
            span: 0..4,
        };
        let context = PredicateContext {
            root: 0,
            end: 3,
            origin: MissionOrigin::PackageMember(2607),
        };
        let r = run(
            &program,
            Input::Stance(context),
            [Value::Bool(true), Value::I32(1)],
            ExecutionLimits {
                max_host_calls: 0,
                ..ExecutionLimits::default()
            },
            None,
        );
        assert_eq!(r.error.unwrap().kind, CoreErrorKind::Type);
        assert_eq!(r.host_calls, 0);
        assert_eq!(r.steps, 3);
    }
}
