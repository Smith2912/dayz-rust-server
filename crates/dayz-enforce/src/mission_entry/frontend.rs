//! A scoped token frontend and typed lowering; no oracle/expected trace input.
use super::*;
use crate::{
    Kind, Token,
    script_slice::{Domain, Node, Operation, Role},
};
use std::mem::size_of;
#[derive(Clone, Copy)]
struct HostBinding {
    operation: MissionHostOperation,
    receiver: Option<Type>,
    result: Type,
    args: [Type; 5],
    outs: [bool; 5],
    argc: usize,
}
#[derive(Clone)]
struct Name {
    span: Range<usize>,
    slot: usize,
    ty: Type,
    scope: usize,
}
struct Build {
    limits: MissionPrepareLimits,
    nodes: Vec<Node>,
    edges: Vec<usize>,
    groups: Vec<Range<usize>>,
    declarations: Vec<MissionDeclaration>,
    names: [Option<Name>; 16],
    locals: usize,
    scratch: usize,
    peak: usize,
}
impl Build {
    fn memory(
        &mut self,
        extra: usize,
        origin: MissionOrigin,
        span: Range<usize>,
    ) -> Result<(), MissionPrepareError> {
        let n = size_of::<MissionMainProgram<'_>>()
            .checked_add(
                self.nodes
                    .capacity()
                    .checked_mul(size_of::<Node>())
                    .ok_or_else(|| {
                        err(
                            MissionPrepareErrorKind::Memory,
                            origin,
                            span.clone(),
                            "node memory overflow",
                        )
                    })?,
            )
            .and_then(|n| n.checked_add(self.edges.capacity().checked_mul(size_of::<usize>())?))
            .and_then(|n| {
                n.checked_add(
                    self.groups
                        .capacity()
                        .checked_mul(size_of::<Range<usize>>())?,
                )
            })
            .and_then(|n| {
                n.checked_add(
                    self.declarations
                        .capacity()
                        .checked_mul(size_of::<MissionDeclaration>())?,
                )
            })
            .and_then(|n| n.checked_add(self.scratch))
            .and_then(|n| n.checked_add(extra))
            .ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Memory,
                    origin,
                    span.clone(),
                    "preparation memory overflow",
                )
            })?;
        if n > self.limits.max_memory_bytes {
            return Err(err(
                MissionPrepareErrorKind::Memory,
                origin,
                span,
                "preparation capacity limit",
            ));
        }
        self.peak = self.peak.max(n);
        Ok(())
    }
    fn node(
        &mut self,
        role: Role,
        span: Range<usize>,
        ty: Type,
        children: &[usize],
        origin: MissionOrigin,
    ) -> Result<usize, MissionPrepareError> {
        if self.nodes.len() >= self.limits.max_nodes {
            return Err(err(
                MissionPrepareErrorKind::Nodes,
                origin,
                span,
                "node limit",
            ));
        }
        self.memory(
            size_of::<Node>() + std::mem::size_of_val(children),
            origin,
            span.clone(),
        )?;
        self.nodes.try_reserve_exact(1).map_err(|_| {
            err(
                MissionPrepareErrorKind::Allocation,
                origin,
                span.clone(),
                "node allocation",
            )
        })?;
        self.edges.try_reserve_exact(children.len()).map_err(|_| {
            err(
                MissionPrepareErrorKind::Allocation,
                origin,
                span.clone(),
                "edge allocation",
            )
        })?;
        self.memory(0, origin, span.clone())?;
        let start = self.edges.len();
        self.edges.extend_from_slice(children);
        let id = self.nodes.len();
        self.nodes.push(Node {
            role,
            span,
            children: start..self.edges.len(),
            ty,
        });
        Ok(id)
    }
    fn push(
        &mut self,
        v: &mut Vec<usize>,
        id: usize,
        origin: MissionOrigin,
        span: Range<usize>,
    ) -> Result<(), MissionPrepareError> {
        if v.len() >= self.limits.max_nodes {
            return Err(err(
                MissionPrepareErrorKind::Nodes,
                origin,
                span,
                "child count limit",
            ));
        }
        self.memory(size_of::<usize>(), origin, span.clone())?;
        let before = v.capacity();
        v.try_reserve_exact(1).map_err(|_| {
            err(
                MissionPrepareErrorKind::Allocation,
                origin,
                span.clone(),
                "child allocation",
            )
        })?;
        self.scratch = self
            .scratch
            .checked_add((v.capacity() - before) * size_of::<usize>())
            .ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Memory,
                    origin,
                    span.clone(),
                    "child capacity overflow",
                )
            })?;
        self.memory(0, origin, span)?;
        v.push(id);
        Ok(())
    }
    fn drop_children(&mut self, v: Vec<usize>) {
        self.scratch -= v.capacity() * size_of::<usize>();
    }
}
fn err(
    kind: MissionPrepareErrorKind,
    origin: MissionOrigin,
    range: Range<usize>,
    message: &'static str,
) -> MissionPrepareError {
    MissionPrepareError {
        kind,
        span: Some(MissionSpan::new(origin, range)),
        message,
    }
}
fn plain_type(word: &[u8]) -> Option<Type> {
    match word {
        b"void" => Some(Type::Unit),
        b"int" => Some(Type::I32),
        b"bool" => Some(Type::Bool),
        b"Hive" => Some(Type::Hive),
        b"DayZGame" | b"CGame" => Some(Type::Game),
        b"World" => Some(Type::World),
        _ => None,
    }
}
struct Tokens<'a> {
    bytes: &'a [u8],
    tokens: Vec<Token>,
    at: usize,
    origin: MissionOrigin,
    end: usize,
}
impl<'a> Tokens<'a> {
    fn new(
        bytes: &'a [u8],
        range: Range<usize>,
        origin: MissionOrigin,
    ) -> Result<Self, MissionPrepareError> {
        let slice = bytes.get(range.clone()).ok_or_else(|| {
            err(
                MissionPrepareErrorKind::Identity,
                origin,
                range.clone(),
                "source range missing",
            )
        })?;
        let mut tokens = crate::tokenize(slice).map_err(|_| {
            err(
                MissionPrepareErrorKind::SourceSurface,
                origin,
                range.clone(),
                "tokenization failed",
            )
        })?;
        tokens.retain(|t| {
            !matches!(
                t.kind,
                Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment | Kind::Bom
            )
        });
        for t in &mut tokens {
            t.span.start = t.span.start.checked_add(range.start).ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Identity,
                    origin,
                    range.clone(),
                    "token offset overflow",
                )
            })?;
            t.span.end = t.span.end.checked_add(range.start).ok_or_else(|| {
                err(
                    MissionPrepareErrorKind::Identity,
                    origin,
                    range.clone(),
                    "token offset overflow",
                )
            })?;
        }
        Ok(Self {
            bytes,
            tokens,
            at: 0,
            origin,
            end: range.end,
        })
    }
    fn span(&self) -> Range<usize> {
        self.tokens
            .get(self.at)
            .map_or(self.end..self.end, |t| t.span.clone())
    }
    fn word(&self) -> &[u8] {
        self.tokens
            .get(self.at)
            .and_then(|t| self.bytes.get(t.span.clone()))
            .unwrap_or_default()
    }
    fn eat(&mut self, s: &[u8]) -> bool {
        if self.word() == s {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, s: &[u8]) -> Result<Range<usize>, MissionPrepareError> {
        let r = self.span();
        if self.eat(s) {
            Ok(r)
        } else {
            Err(self.error(MissionPrepareErrorKind::Malformed, "expected token missing"))
        }
    }
    fn error(&self, k: MissionPrepareErrorKind, m: &'static str) -> MissionPrepareError {
        err(k, self.origin, self.span(), m)
    }
    fn ident(&mut self) -> Result<Range<usize>, MissionPrepareError> {
        if self
            .tokens
            .get(self.at)
            .is_some_and(|t| t.kind == Kind::Identifier)
        {
            let r = self.span();
            self.at += 1;
            Ok(r)
        } else {
            Err(self.error(MissionPrepareErrorKind::Malformed, "identifier required"))
        }
    }
    fn typ(&mut self) -> Result<Type, MissionPrepareError> {
        let t = plain_type(self.word()).ok_or_else(|| {
            self.error(MissionPrepareErrorKind::Type, "unsupported declared type")
        })?;
        self.at += 1;
        Ok(t)
    }
}
fn bindings(source: &MissionMainSource) -> Result<[HostBinding; 5], MissionPrepareError> {
    let spec = [
        (10, MissionHostOperation::CreateHive, None),
        (9, MissionHostOperation::InitOffline, Some(Type::Hive)),
        (4, MissionHostOperation::GetWorld, Some(Type::Game)),
        (6, MissionHostOperation::GetDate, Some(Type::World)),
        (7, MissionHostOperation::SetDate, Some(Type::World)),
    ];
    let mut out = [HostBinding {
        operation: MissionHostOperation::CreateHive,
        receiver: None,
        result: Type::Unit,
        args: [Type::Unit; 5],
        outs: [false; 5],
        argc: 0,
    }; 5];
    for (i, (binding, operation, receiver)) in spec.into_iter().enumerate() {
        let span = &source.identity().bindings[binding];
        let MissionOrigin::PackageMember(index) = span.origin else {
            return Err(err(
                MissionPrepareErrorKind::Identity,
                span.origin,
                span.range.clone(),
                "prototype origin",
            ));
        };
        let bytes = source
            .shared_package()
            .package()
            .stored_member_at(index)
            .map_err(|_| {
                err(
                    MissionPrepareErrorKind::Identity,
                    span.origin,
                    span.range.clone(),
                    "prototype unavailable",
                )
            })?;
        let mut t = Tokens::new(bytes, span.range.clone(), span.origin)?;
        t.expect(b"proto")?;
        t.eat(b"native");
        let result = t.typ()?;
        let name = t.ident()?;
        let expected = match operation {
            MissionHostOperation::CreateHive => b"CreateHive".as_slice(),
            MissionHostOperation::InitOffline => b"InitOffline",
            MissionHostOperation::GetWorld => b"GetWorld",
            MissionHostOperation::GetDate => b"GetDate",
            MissionHostOperation::SetDate => b"SetDate",
        };
        if &bytes[name] != expected {
            return Err(t.error(MissionPrepareErrorKind::Signature, "prototype name differs"));
        }
        t.expect(b"(")?;
        let mut args = [Type::Unit; 5];
        let mut outs = [false; 5];
        let mut argc = 0;
        if !t.eat(b")") {
            loop {
                if argc == 5 {
                    return Err(t.error(MissionPrepareErrorKind::Signature, "prototype arity"));
                }
                outs[argc] = t.eat(b"out");
                args[argc] = t.typ()?;
                t.ident()?;
                argc += 1;
                if t.eat(b")") {
                    break;
                }
                t.expect(b",")?;
            }
        }
        t.expect(b";")?;
        if t.at != t.tokens.len() {
            return Err(t.error(
                MissionPrepareErrorKind::Signature,
                "trailing prototype tokens",
            ));
        }
        out[i] = HostBinding {
            operation,
            receiver,
            result,
            args,
            outs,
            argc,
        };
    }
    // Global and selected class spellings are independently pinned at source admission.
    // Validate their scoped token grammar too; this is not whole-module preprocessing.
    for (binding, words) in [
        (
            0,
            &[b"class".as_slice(), b"DayZGame", b"extends", b"CGame"][..],
        ),
        (1, &[b"DayZGame".as_slice(), b"g_Game", b";"][..]),
        (3, &[b"class".as_slice(), b"CGame"][..]),
        (5, &[b"class".as_slice(), b"World", b":", b"Managed"][..]),
        (8, &[b"class".as_slice(), b"Hive"][..]),
    ] {
        let span = &source.identity().bindings[binding];
        let MissionOrigin::PackageMember(i) = span.origin else {
            unreachable!()
        };
        let bytes = source
            .shared_package()
            .package()
            .stored_member_at(i)
            .map_err(|_| {
                err(
                    MissionPrepareErrorKind::Identity,
                    span.origin,
                    span.range.clone(),
                    "class/global member",
                )
            })?;
        let mut t = Tokens::new(bytes, span.range.clone(), span.origin)?;
        for word in words {
            t.expect(word)?;
        }
        if t.at != t.tokens.len() {
            return Err(t.error(
                MissionPrepareErrorKind::Signature,
                "class/global trailing tokens",
            ));
        }
    }
    Ok(out)
}
struct Parser<'a, 'b> {
    t: Tokens<'a>,
    b: &'b mut Build,
    hosts: [HostBinding; 5],
    scope: usize,
    function: usize,
    nesting: usize,
}
impl Parser<'_, '_> {
    fn check_nesting(&self) -> Result<(), MissionPrepareError> {
        if self.nesting > 128 {
            Err(self
                .t
                .error(MissionPrepareErrorKind::Depth, "syntax nesting limit"))
        } else {
            Ok(())
        }
    }
    fn node(
        &mut self,
        role: Role,
        span: Range<usize>,
        ty: Type,
        children: &[usize],
    ) -> Result<usize, MissionPrepareError> {
        self.b.node(role, span, ty, children, self.t.origin)
    }
    fn require(&self, id: usize, ty: Type) -> Result<(), MissionPrepareError> {
        if self.b.nodes[id].ty != ty {
            Err(err(
                MissionPrepareErrorKind::Type,
                self.t.origin,
                self.b.nodes[id].span.clone(),
                "expression type differs",
            ))
        } else {
            Ok(())
        }
    }
    fn function(
        &mut self,
        name: &[u8],
        result: Type,
    ) -> Result<(usize, Range<usize>), MissionPrepareError> {
        let start = self.t.span().start;
        let ty = self.t.typ()?;
        let n = self.t.ident()?;
        if ty != result || &self.t.bytes[n] != name {
            return Err(self.t.error(
                MissionPrepareErrorKind::Signature,
                "function signature differs",
            ));
        }
        self.t.expect(b"(")?;
        self.t.expect(b")")?;
        let root = self.block()?;
        Ok((root, start..self.b.nodes[root].span.end))
    }
    fn block(&mut self) -> Result<usize, MissionPrepareError> {
        self.nesting += 1;
        self.check_nesting()?;
        let start = self.t.expect(b"{")?.start;
        self.scope += 1;
        let mut children = Vec::new();
        while self.t.word() != b"}" {
            if self.t.at == self.t.tokens.len() {
                return Err(self
                    .t
                    .error(MissionPrepareErrorKind::Malformed, "unterminated block"));
            }
            let id = self.statement()?;
            self.b
                .push(&mut children, id, self.t.origin, start..self.t.span().end)?;
        }
        let end = self.t.expect(b"}")?.end;
        let id = self.node(Role::Block, start..end, Type::Unit, &children)?;
        self.b.drop_children(children);
        for name in &mut self.b.names {
            if name.as_ref().is_some_and(|n| n.scope == self.scope) {
                *name = None
            }
        }
        self.scope -= 1;
        self.nesting -= 1;
        Ok(id)
    }
    fn statement(&mut self) -> Result<usize, MissionPrepareError> {
        self.nesting += 1;
        self.check_nesting()?;
        let result = if self.t.word() == b"{" {
            self.block()
        } else if self.t.eat(b"if") {
            let start = self.t.tokens[self.t.at - 1].span.start;
            self.t.expect(b"(")?;
            let cond = self.expression(0)?;
            self.t.expect(b")")?;
            if !matches!(self.b.nodes[cond].ty, Type::Bool | Type::Hive) {
                return Err(err(
                    MissionPrepareErrorKind::Type,
                    self.t.origin,
                    self.b.nodes[cond].span.clone(),
                    "if expects Bool or Hive presence",
                ));
            }
            let yes = self.statement()?;
            let mut children = [cond, yes, 0];
            let mut count = 2;
            let mut end = self.b.nodes[yes].span.end;
            if self.t.eat(b"else") {
                let no = self.statement()?;
                children[2] = no;
                count = 3;
                end = self.b.nodes[no].span.end;
            }
            self.node(Role::If, start..end, Type::Unit, &children[..count])
        } else if self.t.word() == b"int" || self.t.word() == b"Hive" {
            self.declaration()
        } else if self.t.eat(b"return") {
            let start = self.t.tokens[self.t.at - 1].span.start;
            let value = self.expression(0)?;
            let end = self.t.expect(b";")?.end;
            if self.function != 1 {
                return Err(self
                    .t
                    .error(MissionPrepareErrorKind::Type, "main must complete Unit"));
            }
            self.require(value, Type::Game)?;
            self.node(Role::Return, start..end, Type::Game, &[value])
        } else {
            if matches!(
                self.t.word(),
                b"while" | b"for" | b"new" | b"delete" | b"float" | b"string" | b"bool"
            ) {
                return Err(self.t.error(
                    MissionPrepareErrorKind::Unsupported,
                    "unsupported statement",
                ));
            }
            let expression = self.expression(0)?;
            self.require(expression, Type::Unit)?;
            let start = self.b.nodes[expression].span.start;
            let end = self.t.expect(b";")?.end;
            self.node(Role::ExprStmt, start..end, Type::Unit, &[expression])
        };
        self.nesting -= 1;
        result
    }
    fn declaration(&mut self) -> Result<usize, MissionPrepareError> {
        if self.function != 0 {
            return Err(self.t.error(
                MissionPrepareErrorKind::Unsupported,
                "getter locals unsupported",
            ));
        }
        let start = self.t.span().start;
        let ty = self.t.typ()?;
        let first = self.b.declarations.len();
        let mut children = Vec::new();
        loop {
            let name = self.t.ident()?;
            if self.b.locals >= self.b.limits.max_locals {
                return Err(err(
                    MissionPrepareErrorKind::Locals,
                    self.t.origin,
                    name,
                    "local limit",
                ));
            }
            if self
                .b
                .names
                .iter()
                .flatten()
                .any(|n| self.t.bytes[n.span.clone()] == self.t.bytes[name.clone()])
                || &self.t.bytes[name.clone()] == b"g_Game"
            {
                return Err(err(
                    MissionPrepareErrorKind::Name,
                    self.t.origin,
                    name,
                    "duplicate or shadowed local",
                ));
            }
            let initializer = if self.t.eat(b"=") {
                let id = self.expression(0)?;
                self.require(id, ty)?;
                self.b
                    .push(&mut children, id, self.t.origin, name.clone())?;
                Some(id)
            } else {
                None
            };
            let slot = self.b.locals;
            self.b.locals += 1;
            self.b.names[slot] = Some(Name {
                span: name.clone(),
                slot,
                ty,
                scope: self.scope,
            });
            self.b
                .memory(size_of::<MissionDeclaration>(), self.t.origin, name.clone())?;
            self.b.declarations.try_reserve_exact(1).map_err(|_| {
                err(
                    MissionPrepareErrorKind::Allocation,
                    self.t.origin,
                    name.clone(),
                    "declaration allocation",
                )
            })?;
            self.b.memory(0, self.t.origin, name.clone())?;
            self.b.declarations.push(MissionDeclaration {
                slot,
                ty,
                initializer,
                span: name,
            });
            if !self.t.eat(b",") {
                break;
            }
        }
        let end = self.t.expect(b";")?.end;
        let index = self.b.groups.len();
        self.b
            .memory(size_of::<Range<usize>>(), self.t.origin, start..end)?;
        self.b.groups.try_reserve_exact(1).map_err(|_| {
            err(
                MissionPrepareErrorKind::Allocation,
                self.t.origin,
                start..end,
                "group allocation",
            )
        })?;
        self.b.memory(0, self.t.origin, start..end)?;
        self.b.groups.push(first..self.b.declarations.len());
        let id = self.node(Role::MissionDecl(index), start..end, Type::Unit, &children)?;
        self.b.drop_children(children);
        Ok(id)
    }
    fn expression(&mut self, min: u8) -> Result<usize, MissionPrepareError> {
        self.nesting += 1;
        self.check_nesting()?;
        let mut left = self.atom()?;
        while let Some((op, precedence, width)) = self.operator()? {
            if precedence < min {
                break;
            }
            self.t.at += width;
            let right = self.expression(precedence + 1)?;
            let (input, result) = match op {
                MissionBinary::And | MissionBinary::Or => (Type::Bool, Type::Bool),
                MissionBinary::Add => (Type::I32, Type::I32),
                _ => (Type::I32, Type::Bool),
            };
            self.require(left, input)?;
            self.require(right, input)?;
            left = self.node(
                Role::Binary(op),
                self.b.nodes[left].span.start..self.b.nodes[right].span.end,
                result,
                &[left, right],
            )?;
        }
        self.nesting -= 1;
        Ok(left)
    }
    fn operator(&self) -> Result<Option<(MissionBinary, u8, usize)>, MissionPrepareError> {
        let symbol = self.t.word();
        let next = self.t.tokens.get(self.t.at + 1);
        let pair = next
            .and_then(|t| self.t.bytes.get(t.span.clone()))
            .unwrap_or_default();
        let two = match (symbol, pair) {
            (b"|", b"|") => Some((MissionBinary::Or, 1, 2)),
            (b"&", b"&") => Some((MissionBinary::And, 2, 2)),
            (b"=", b"=") => Some((MissionBinary::Equal, 3, 2)),
            _ => None,
        };
        if two.is_some() {
            if self.t.tokens[self.t.at].span.end != next.unwrap().span.start {
                return Err(self
                    .t
                    .error(MissionPrepareErrorKind::Malformed, "split operator"));
            }
            return Ok(two);
        }
        Ok(match symbol {
            b"<" => Some((MissionBinary::Less, 4, 1)),
            b">" => Some((MissionBinary::Greater, 4, 1)),
            b"+" => Some((MissionBinary::Add, 5, 1)),
            _ => None,
        })
    }
    fn atom(&mut self) -> Result<usize, MissionPrepareError> {
        let span = self.t.span();
        if self.t.tokens.get(self.t.at).is_some_and(|t| {
            matches!(
                t.kind,
                Kind::DoubleQuoted | Kind::SingleQuoted | Kind::Directive
            )
        }) {
            return Err(self.t.error(
                MissionPrepareErrorKind::Unsupported,
                "unsupported expression token",
            ));
        }
        let mut id = if self.t.eat(b"(") {
            let e = self.expression(0)?;
            self.t.expect(b")")?;
            e
        } else if self
            .t
            .tokens
            .get(self.t.at)
            .is_some_and(|t| t.kind == Kind::Number)
        {
            let raw = self.t.word();
            if !raw.iter().all(u8::is_ascii_digit) {
                return Err(self.t.error(
                    MissionPrepareErrorKind::Unsupported,
                    "plain decimal I32 required",
                ));
            }
            let value = std::str::from_utf8(raw)
                .ok()
                .and_then(|s| s.parse::<i32>().ok())
                .ok_or_else(|| {
                    self.t
                        .error(MissionPrepareErrorKind::Type, "decimal I32 overflow")
                })?;
            self.t.at += 1;
            self.node(Role::DecimalI32(value), span, Type::I32, &[])?
        } else if self.t.word() == b"true" || self.t.word() == b"false" {
            let value = self.t.word() == b"true";
            self.t.at += 1;
            self.node(Role::Boolean(value), span, Type::Bool, &[])?
        } else {
            let name = self.t.ident()?;
            let word = &self.t.bytes[name.clone()];
            if self.t.eat(b"(") {
                if word == b"GetGame" {
                    if self.function != 0 {
                        return Err(self.t.error(
                            MissionPrepareErrorKind::Unsupported,
                            "recursive script call",
                        ));
                    }
                    let end = self.t.expect(b")")?.end;
                    self.node(Role::ScriptCall(1), name.start..end, Type::Game, &[])?
                } else {
                    let binding = self
                        .hosts
                        .iter()
                        .copied()
                        .find(|b| b.receiver.is_none() && operation_name(b.operation) == word)
                        .ok_or_else(|| {
                            self.t
                                .error(MissionPrepareErrorKind::Name, "unknown global call")
                        })?;
                    self.call(binding, None, name.start)?
                }
            } else if let Some(n) = self
                .b
                .names
                .iter()
                .flatten()
                .find(|n| &self.t.bytes[n.span.clone()] == word)
            {
                let (slot, ty) = (n.slot, n.ty);
                self.node(Role::LocalRead(slot), name, ty, &[])?
            } else if word == b"g_Game" && self.function == 1 {
                self.node(Role::GlobalRead, name, Type::Game, &[])?
            } else {
                return Err(self
                    .t
                    .error(MissionPrepareErrorKind::Name, "unknown local/global"));
            }
        };
        while self.t.eat(b".") {
            let start = self.b.nodes[id].span.start;
            let name = self.t.ident()?;
            let word = &self.t.bytes[name];
            let binding = self
                .hosts
                .iter()
                .copied()
                .find(|b| {
                    operation_name(b.operation) == word && b.receiver == Some(self.b.nodes[id].ty)
                })
                .ok_or_else(|| {
                    self.t.error(
                        MissionPrepareErrorKind::Type,
                        "unknown method or receiver type",
                    )
                })?;
            self.t.expect(b"(")?;
            id = self.call(binding, Some(id), start)?;
        }
        Ok(id)
    }
    fn call(
        &mut self,
        binding: HostBinding,
        receiver: Option<usize>,
        start: usize,
    ) -> Result<usize, MissionPrepareError> {
        let mut children = [0; 6];
        let base = usize::from(receiver.is_some());
        if let Some(id) = receiver {
            children[0] = id
        }
        let mut argc = 0;
        let mut places = [usize::MAX; 5];
        if !self.t.eat(b")") {
            loop {
                if argc >= binding.argc {
                    return Err(self
                        .t
                        .error(MissionPrepareErrorKind::Type, "excess call arguments"));
                }
                let id = self.expression(0)?;
                self.require(id, binding.args[argc])?;
                if binding.outs[argc] {
                    let Role::LocalRead(slot) = self.b.nodes[id].role else {
                        return Err(err(
                            MissionPrepareErrorKind::OutPlace,
                            self.t.origin,
                            self.b.nodes[id].span.clone(),
                            "out requires mutable local place",
                        ));
                    };
                    if places[..argc].contains(&slot) {
                        return Err(err(
                            MissionPrepareErrorKind::OutPlace,
                            self.t.origin,
                            self.b.nodes[id].span.clone(),
                            "aliased out places",
                        ));
                    }
                    places[argc] = slot;
                    self.b.nodes[id].role = Role::LocalPlace(slot);
                    self.b.nodes[id].ty = Type::Place;
                }
                children[base + argc] = id;
                argc += 1;
                if self.t.eat(b")") {
                    break;
                }
                self.t.expect(b",")?;
            }
        }
        if argc != binding.argc {
            return Err(self
                .t
                .error(MissionPrepareErrorKind::Type, "call arity differs"));
        }
        let end = self.t.tokens[self.t.at - 1].span.end;
        self.node(
            Role::Call(Operation::Mission(binding.operation)),
            start..end,
            binding.result,
            &children[..base + argc],
        )
    }
}
fn operation_name(op: MissionHostOperation) -> &'static [u8] {
    match op {
        MissionHostOperation::CreateHive => b"CreateHive",
        MissionHostOperation::InitOffline => b"InitOffline",
        MissionHostOperation::GetWorld => b"GetWorld",
        MissionHostOperation::GetDate => b"GetDate",
        MissionHostOperation::SetDate => b"SetDate",
    }
}
fn lower(
    main: &[u8],
    getter: &[u8],
    getter_range: Range<usize>,
    hosts: [HostBinding; 5],
    limits: MissionPrepareLimits,
) -> Result<(Program, MissionCode), MissionPrepareError> {
    let limits = limits.bounded();
    let origin = MissionOrigin::MissionFile;
    for (n, k) in [
        (limits.max_nodes, MissionPrepareErrorKind::Nodes),
        (limits.max_depth, MissionPrepareErrorKind::Depth),
        (limits.max_functions, MissionPrepareErrorKind::Functions),
        (limits.max_locals, MissionPrepareErrorKind::Locals),
        (limits.max_memory_bytes, MissionPrepareErrorKind::Memory),
    ] {
        if n == 0 {
            return Err(err(k, origin, 0..0, "zero prepare limit"));
        }
    }
    if limits.max_functions < 2 {
        return Err(err(
            MissionPrepareErrorKind::Functions,
            origin,
            0..0,
            "two actual functions required",
        ));
    }
    let mut b = Build {
        limits,
        nodes: Vec::new(),
        edges: Vec::new(),
        groups: Vec::new(),
        declarations: Vec::new(),
        names: std::array::from_fn(|_| None),
        locals: 0,
        scratch: 0,
        peak: 0,
    };
    b.memory(0, origin, 0..0)?;
    let (main_root, main_full) = {
        let mut parser = Parser {
            t: Tokens::new(main, 0..main.len(), origin)?,
            b: &mut b,
            hosts,
            scope: 0,
            function: 0,
            nesting: 0,
        };
        parser.function(b"main", Type::Unit)?
    };
    let main_count = b.nodes.len();
    let (get_root, get_full) = {
        let mut parser = Parser {
            t: Tokens::new(
                getter,
                getter_range.clone(),
                MissionOrigin::PackageMember(243),
            )?,
            b: &mut b,
            hosts,
            scope: 0,
            function: 1,
            nesting: 0,
        };
        let f = parser.function(b"GetGame", Type::Game)?;
        if parser.t.at != parser.t.tokens.len() {
            return Err(parser
                .t
                .error(MissionPrepareErrorKind::Signature, "getter trailing tokens"));
        }
        f
    };
    let mut heights = Vec::new();
    b.memory(
        b.nodes.len() * size_of::<usize>(),
        origin,
        main_full.clone(),
    )?;
    heights.try_reserve_exact(b.nodes.len()).map_err(|_| {
        err(
            MissionPrepareErrorKind::Allocation,
            origin,
            main_full.clone(),
            "height allocation",
        )
    })?;
    b.scratch += heights.capacity() * size_of::<usize>();
    b.memory(0, origin, main_full.clone())?;
    for (id, n) in b.nodes.iter().enumerate() {
        let mut height = 1;
        for &child in &b.edges[n.children.clone()] {
            if child >= id {
                return Err(err(
                    MissionPrepareErrorKind::Identity,
                    origin,
                    n.span.clone(),
                    "non-tree lowering",
                ));
            }
            height = height.max(heights[child] + 1);
        }
        heights.push(height);
    }
    let depth = heights[main_root].max(heights[get_root]);
    if depth > limits.max_depth {
        return Err(err(
            MissionPrepareErrorKind::Depth,
            origin,
            main_full.clone(),
            "source node depth limit",
        ));
    }
    // Source grammar admitted a getter, but it must return through its actual body.
    let get = &b.nodes[get_root];
    let get_children = &b.edges[get.children.clone()];
    if get_children.len() != 1 || b.nodes[get_children[0]].role != Role::Return {
        return Err(err(
            MissionPrepareErrorKind::Signature,
            MissionOrigin::PackageMember(243),
            get_full,
            "getter must return its actual global",
        ));
    }
    let span = b.nodes[main_root].span.clone();
    let functions = [
        MissionFunction {
            root: main_root,
            nodes: 0..main_count,
            origin,
            result: Type::Unit,
        },
        MissionFunction {
            root: get_root,
            nodes: main_count..b.nodes.len(),
            origin: MissionOrigin::PackageMember(243),
            result: Type::Game,
        },
    ];
    Ok((
        Program {
            nodes: b.nodes,
            edges: b.edges,
            depth,
            charged: b.peak,
            domain: Domain::Mission,
            locals: b.locals,
            span,
        },
        MissionCode {
            functions,
            groups: b.groups,
            declarations: b.declarations,
        },
    ))
}
pub(super) fn prepare(
    source: &MissionMainSource,
    limits: MissionPrepareLimits,
) -> Result<MissionMainProgram<'_>, MissionPrepareError> {
    let hosts = bindings(source)?;
    let (core, code) = lower(
        &source.bytes,
        source.getter()?,
        source.identity().getter_span.range.clone(),
        hosts,
        limits,
    )?;
    // Compare only the pinned source boundary here. Source node IDs, counts and
    // the complete 81+3 annotation are independently compared by tests, never
    // inputs to selection or lowering.
    if core.span != (13..799) {
        return Err(err(
            MissionPrepareErrorKind::Identity,
            MissionOrigin::MissionFile,
            core.span,
            "parsed original main shape differs",
        ));
    }
    Ok(MissionMainProgram { source, core, code })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hosts() -> [HostBinding; 5] {
        [
            HostBinding {
                operation: MissionHostOperation::CreateHive,
                receiver: None,
                result: Type::Hive,
                args: [Type::Unit; 5],
                outs: [false; 5],
                argc: 0,
            },
            HostBinding {
                operation: MissionHostOperation::InitOffline,
                receiver: Some(Type::Hive),
                result: Type::Unit,
                args: [Type::Unit; 5],
                outs: [false; 5],
                argc: 0,
            },
            HostBinding {
                operation: MissionHostOperation::GetWorld,
                receiver: Some(Type::Game),
                result: Type::World,
                args: [Type::Unit; 5],
                outs: [false; 5],
                argc: 0,
            },
            HostBinding {
                operation: MissionHostOperation::GetDate,
                receiver: Some(Type::World),
                result: Type::Unit,
                args: [Type::I32; 5],
                outs: [true; 5],
                argc: 5,
            },
            HostBinding {
                operation: MissionHostOperation::SetDate,
                receiver: Some(Type::World),
                result: Type::Unit,
                args: [Type::I32; 5],
                outs: [false; 5],
                argc: 5,
            },
        ]
    }
    fn test_lower(main: &[u8]) -> Result<(Program, MissionCode), MissionPrepareError> {
        let getter = b"DayZGame GetGame() { return g_Game; }";
        lower(
            main,
            getter,
            0..getter.len(),
            hosts(),
            MissionPrepareLimits::default(),
        )
    }
    #[test]
    fn all_branch_malformed_unsupported_name_type_and_out_place_rejection() {
        let cases:&[(&[u8],MissionPrepareErrorKind)]=&[
   (b"void main(){if(false){GetGame().GetWorld().SetDate(1,2,3,4,5) }}",MissionPrepareErrorKind::Malformed),
   (b"void main(){if(false){while(true){}}}",MissionPrepareErrorKind::Unsupported),
   (b"void main(){if(false){int x=unknown;}}",MissionPrepareErrorKind::Name),
   (b"void main(){if(false){int x=true;}}",MissionPrepareErrorKind::Type),
   (b"void main(){int a,b,c,d,e;if(false){GetGame().GetWorld().GetDate(a,b,c,d,1);}}",MissionPrepareErrorKind::OutPlace),
   (b"void main(){int a,b,c,d;if(false){GetGame().GetWorld().GetDate(a,b,c,d,a);}}",MissionPrepareErrorKind::OutPlace),
   (b"void main(){if(false){GetGame().GetWorld().GetDate(g_Game,g_Game,g_Game,g_Game,g_Game);}}",MissionPrepareErrorKind::Name),
   (b"void main(){if(false){GetGame().InitOffline();}}",MissionPrepareErrorKind::Type),
   (b"void main(){if(false){int a=2147483648;}}",MissionPrepareErrorKind::Type),
   (b"void main(){int a;int a;}",MissionPrepareErrorKind::Name),
   (b"void main(){int a=a;}",MissionPrepareErrorKind::Name),
   (b"void main(){if(false){int a;}GetGame().GetWorld().SetDate(a,1,1,1,1);}",MissionPrepareErrorKind::Name),
   (b"void main(){if(false){Danger();}}",MissionPrepareErrorKind::Name),
   (b"void main(){if(false){string a;}}",MissionPrepareErrorKind::Unsupported),
   (b"void main(){if(false){GetGame().GetWorld().SetDate(1,2,3,4);}}",MissionPrepareErrorKind::Type),
   (b"void main(){if(false){return g_Game;}}",MissionPrepareErrorKind::Name),
   (b"void main(){if((1==1) & &(2==2)){}}",MissionPrepareErrorKind::Malformed),
  ];
        for (source, want) in cases {
            let e = test_lower(source).unwrap_err();
            assert_eq!(e.kind, *want, "{}: {e:?}", String::from_utf8_lossy(source));
            let span = e.span.unwrap();
            assert_eq!(span.origin, MissionOrigin::MissionFile);
            assert!(span.range.start <= span.range.end && span.range.end <= source.len());
        }
        assert!(test_lower(b"void main(){Hive ce=CreateHive();if(ce)ce.InitOffline();int a,b,c,d,e;GetGame().GetWorld().GetDate(a,b,c,d,e);if((a==b)&&(c<d)){GetGame().GetWorld().SetDate(a,b,c,d,e);}else{if((a>b)||(c==d)){}}}").is_ok());
    }
    #[test]
    fn actual_grammar_uses_source_operands_not_date_predicate_or_pinned_ast() {
        let (a,ac)=test_lower(b"void main(){int month=3;int reset=4;if(month<reset){GetGame().GetWorld().SetDate(1,2,3,4,5);}}").unwrap();
        let (b, bc) = test_lower(
            b"void main(){int x=31;int y=40;if(x>y){GetGame().GetWorld().SetDate(5,4,3,2,1);}}",
        )
        .unwrap();
        let host = ControlledMissionHost::new(
            MissionDate {
                year: 2026,
                month: 11,
                day: 2,
                hour: 12,
                minute: 33,
            },
            false,
        );
        let (completed, state, trace) =
            crate::script_slice::runtime::execute_c22_private_fixture(&a, &ac, &host);
        assert!(completed);
        assert_eq!(
            state.date,
            MissionDate {
                year: 1,
                month: 2,
                day: 3,
                hour: 4,
                minute: 5
            }
        );
        assert!(trace.iter().any(|e| matches!(
            e,
            MissionTraceEvent::HostCall {
                operation: MissionHostOperation::SetDate,
                ..
            }
        )));
        let (completed, state, trace) =
            crate::script_slice::runtime::execute_c22_private_fixture(&b, &bc, &host);
        assert!(completed);
        assert_eq!(state, host.snapshot());
        assert!(
            !trace
                .iter()
                .any(|e| matches!(e, MissionTraceEvent::HostCall { .. }))
        );
        assert!(
            a.nodes
                .iter()
                .any(|n| n.role == Role::Binary(MissionBinary::Less))
        );
        assert!(
            b.nodes
                .iter()
                .any(|n| n.role == Role::Binary(MissionBinary::Greater))
        );
        assert!(a.nodes.iter().any(|n| n.role == Role::DecimalI32(3)));
        assert!(b.nodes.iter().any(|n| n.role == Role::DecimalI32(40)));
    }

    #[test]
    fn chosen_short_circuit_policy_skips_an_actual_overflowing_operand() {
        let host = ControlledMissionHost::new(
            MissionDate {
                year: 2026,
                month: 11,
                day: 2,
                hour: 12,
                minute: 33,
            },
            false,
        );
        for source in [
            b"void main(){if(false&&((2147483647+1)>0)){}}".as_slice(),
            b"void main(){if(true||((2147483647+1)>0)){}}",
        ] {
            let (p, c) = test_lower(source).unwrap();
            let (completed, state, trace) =
                crate::script_slice::runtime::execute_c22_private_fixture(&p, &c, &host);
            assert!(completed);
            assert_eq!(state, host.snapshot());
            assert!(!trace.iter().any(|e| matches!(
                e,
                MissionTraceEvent::SourceVisit {
                    role: MissionSourceRole::Binary(MissionBinary::Add),
                    ..
                }
            )));
        }
        let (p, c) = test_lower(b"void main(){if(true&&((2147483647+1)>0)){}}").unwrap();
        let (completed, state, trace) =
            crate::script_slice::runtime::execute_c22_private_fixture(&p, &c, &host);
        assert!(!completed);
        assert_eq!(state, host.snapshot());
        assert!(trace.iter().any(|e| matches!(
            e,
            MissionTraceEvent::SourceVisit {
                role: MissionSourceRole::Binary(MissionBinary::Add),
                ..
            }
        )));
    }
}
