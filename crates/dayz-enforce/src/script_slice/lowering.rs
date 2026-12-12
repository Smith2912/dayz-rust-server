//! Private typed lowering. Expected execution traces are never inputs.
use super::*;
fn spelling<'a>(bytes: &'a [u8], span: &Range<usize>) -> &'a [u8] {
    bytes.get(span.clone()).unwrap_or_default()
}
fn simple_type(bytes: &[u8], t: &sig::TypeSyntax, name: &[u8]) -> bool {
    spelling(bytes, &t.name) == name && t.arguments.is_empty()
}
fn callable(
    bytes: &[u8],
    f: &sig::CallableSurface,
    result: &[u8],
    parameters: &[(&[u8], &[u8])],
    prototype: bool,
) -> bool {
    simple_type(bytes, &f.result, result)
        && f.tilde.is_none()
        && f.parameters.len() == parameters.len()
        && f.parameters.iter().zip(parameters).all(|(p, (t, n))| {
            simple_type(bytes, &p.type_syntax, t)
                && spelling(bytes, &p.name) == *n
                && p.prefix_word.is_none()
                && p.empty_array_suffix.is_none()
                && p.default_atom.is_none()
        })
        && if prototype {
            f.prefix_words.len() == 1
                && spelling(bytes, &f.prefix_words[0]) == b"proto"
                && matches!(f.ending, sig::Ending::Prototype { .. })
        } else {
            f.prefix_words.is_empty() && matches!(f.ending, sig::Ending::Definition { .. })
        }
}
pub(super) fn verify_identity(report: &sig::SignatureReport<'_>) -> Result<(), PrepareError> {
    let bytes = report.source().bytes();
    let mut index = 0;
    for declaration in report.declarations() {
        match declaration {
            sig::DeclarationSurface::Function(f) => {
                if matches!(f.ending, sig::Ending::Definition { .. }) {
                    if index == 27 {
                        return Err(prep(
                            PrepareErrorKind::Identity,
                            f.full.clone(),
                            "selected function is not map method",
                        ));
                    }
                    index += 1;
                }
            }
            sig::DeclarationSurface::Class(c) => {
                for member in &c.members {
                    if let sig::MemberSurface::Callable(f) = member
                        && let sig::Ending::Definition { body } = &f.ending
                    {
                        if index == 27 {
                            if spelling(bytes, &c.name) != b"map"
                                || c.base.is_some()
                                || c.generic_parameters.len() != 2
                                || spelling(bytes, &c.generic_parameters[0]) != b"TKey"
                                || spelling(bytes, &c.generic_parameters[1]) != b"TValue"
                                || spelling(bytes, &f.name) != b"ReplaceKey"
                                || *body != BODY
                                || !callable(
                                    bytes,
                                    f,
                                    b"bool",
                                    &[(b"TKey", b"old_key"), (b"TKey", b"new_key")],
                                    false,
                                )
                            {
                                return Err(prep(
                                    PrepareErrorKind::Identity,
                                    f.full.clone(),
                                    "class/function/parameter identity differs",
                                ));
                            }
                            let names: [&[u8]; 4] = [b"Contains", b"Get", b"Set", b"Remove"];
                            let results: [&[u8]; 4] = [b"bool", b"TValue", b"void", b"void"];
                            for i in 0..4 {
                                let mut candidates = c.members.iter().filter_map(|m| match m {
                                    sig::MemberSurface::Callable(p)
                                        if spelling(bytes, &p.name) == names[i] =>
                                    {
                                        Some(p)
                                    }
                                    _ => None,
                                });
                                let candidate = candidates.next();
                                let params: &[(&[u8], &[u8])] = if i == 2 {
                                    &[(b"TKey", b"key"), (b"TValue", b"value")]
                                } else {
                                    &[(b"TKey", b"key")]
                                };
                                if candidates.next().is_some()
                                    || candidate.is_none_or(|p| {
                                        p.full != PROTOTYPES[i]
                                            || !callable(bytes, p, results[i], params, true)
                                    })
                                {
                                    return Err(prep(
                                        PrepareErrorKind::Identity,
                                        PROTOTYPES[i].clone(),
                                        "prototype identity/shape differs",
                                    ));
                                }
                            }
                            return Ok(());
                        }
                        index += 1;
                    }
                }
            }
            _ => {}
        }
    }
    Err(prep(
        PrepareErrorKind::Selection,
        BODY,
        "definition27 absent",
    ))
}
struct Lower<'b> {
    bytes: &'b [u8],
    limits: PrepareLimits,
    nodes: Vec<Node>,
    edges: Vec<usize>,
    depth: usize,
    domain: Domain,
    binding: Option<Range<usize>>,
    slots: usize,
}
impl<'b> Lower<'b> {
    fn new(bytes: &'b [u8], limits: PrepareLimits, count: usize) -> Result<Self, PrepareError> {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        if count > limits.max_nodes {
            return Err(prep(
                PrepareErrorKind::LimitNodes,
                BODY,
                "actual AST exceeds node limit",
            ));
        }
        nodes.try_reserve_exact(count).map_err(|_| {
            prep(
                PrepareErrorKind::Allocation,
                BODY,
                "IR node allocation failed",
            )
        })?;
        edges
            .try_reserve_exact(count.saturating_sub(1))
            .map_err(|_| {
                prep(
                    PrepareErrorKind::Allocation,
                    BODY,
                    "IR edge allocation failed",
                )
            })?;
        Ok(Self {
            bytes,
            limits,
            nodes,
            edges,
            depth: 0,
            domain: Domain::Map,
            binding: None,
            slots: 0,
        })
    }
    fn node(
        &mut self,
        role: Role,
        span: &Range<usize>,
        children: usize,
        ty: Type,
        depth: usize,
    ) -> Result<usize, PrepareError> {
        if depth > self.limits.max_depth {
            return Err(prep(
                PrepareErrorKind::LimitDepth,
                span.clone(),
                "actual source depth exceeds limit",
            ));
        }
        if self.nodes.len() >= self.limits.max_nodes
            || self.nodes.len() == self.nodes.capacity()
            || self
                .edges
                .len()
                .checked_add(children)
                .is_none_or(|n| n > self.edges.capacity())
        {
            return Err(prep(
                PrepareErrorKind::LimitNodes,
                span.clone(),
                "IR/source count exceeds admitted allocation",
            ));
        }
        if span.start > span.end || span.end > self.bytes.len() {
            return Err(prep(
                PrepareErrorKind::Identity,
                span.clone(),
                "AST source range unavailable",
            ));
        }
        self.depth = self.depth.max(depth);
        let id = self.nodes.len();
        let start = self.edges.len();
        self.edges.resize(start + children, 0);
        self.nodes.push(Node {
            role,
            span: span.clone(),
            children: start..start + children,
            ty,
        });
        Ok(id)
    }
    fn child(&mut self, parent: usize, ordinal: usize, child: usize) {
        let edge = self.nodes[parent].children.start + ordinal;
        self.edges[edge] = child;
    }
    fn require(&self, id: usize, ty: Type) -> Result<(), PrepareError> {
        if self.nodes[id].ty != ty {
            Err(prep(
                PrepareErrorKind::Type,
                self.nodes[id].span.clone(),
                "source expression has wrong type",
            ))
        } else {
            Ok(())
        }
    }
    fn block(&mut self, b: &ast::Block, depth: usize) -> Result<(usize, bool), PrepareError> {
        let saved_binding = self.binding.clone();
        let id = self.node(Role::Block, &b.span, b.statements.len(), Type::Unit, depth)?;
        let mut returns = false;
        for (i, s) in b.statements.iter().enumerate() {
            let (child, r) = self.statement(s, depth + 1)?;
            self.child(id, i, child);
            returns |= r;
        }
        self.binding = saved_binding;
        Ok((id, returns))
    }
    fn statement(
        &mut self,
        s: &ast::Statement,
        depth: usize,
    ) -> Result<(usize, bool), PrepareError> {
        match s {
            ast::Statement::Return { span, value, .. } => {
                if self.domain == Domain::Array {
                    return Err(prep(
                        PrepareErrorKind::ReturnFlow,
                        span.clone(),
                        "array slice requires void fallthrough",
                    ));
                }
                let id = self.node(Role::Return, span, 1, Type::Unit, depth)?;
                let child = self.expression(value, depth + 1)?;
                self.require(child, Type::Bool)?;
                self.child(id, 0, child);
                Ok((id, true))
            }
            ast::Statement::ExprStmt { span, call, .. } => {
                let id = self.node(Role::ExprStmt, span, 1, Type::Unit, depth)?;
                let child = self.call(call, depth + 1)?;
                self.require(child, Type::Unit)?;
                self.child(id, 0, child);
                Ok((id, false))
            }
            ast::Statement::If {
                span,
                condition,
                then_block,
                ..
            } => {
                let id = self.node(Role::If, span, 2, Type::Unit, depth)?;
                let cond = self.expression(condition, depth + 1)?;
                self.require(cond, Type::Bool)?;
                self.child(id, 0, cond);
                let (block, _) = self.block(then_block, depth + 1)?;
                self.child(id, 1, block);
                Ok((id, false))
            }
            ast::Statement::Local {
                span,
                type_name,
                name,
                value,
                ..
            } if self.domain == Domain::Array => {
                let local_name = spelling(self.bytes, name);
                if local_name == b"value"
                    || self
                        .binding
                        .as_ref()
                        .is_some_and(|bound| local_name == &self.bytes[bound.clone()])
                {
                    return Err(prep(
                        PrepareErrorKind::Name,
                        name.clone(),
                        "local duplicates or shadows binding",
                    ));
                }
                if self.slots != 0 {
                    return Err(prep(
                        PrepareErrorKind::UnsupportedNode,
                        span.clone(),
                        "only one local cell is admitted",
                    ));
                }
                if spelling(self.bytes, type_name) != b"int" {
                    return Err(prep(
                        PrepareErrorKind::Type,
                        type_name.clone(),
                        "local must specialize to I32",
                    ));
                }
                let id = self.node(Role::LocalInit(0), span, 1, Type::Unit, depth)?;
                // Initializer is validated BEFORE binding the new local.
                let child = self.expression(value, depth + 1)?;
                self.require(child, Type::I32)?;
                self.child(id, 0, child);
                self.binding = Some(name.clone());
                self.slots = 1;
                Ok((id, false))
            }
            ast::Statement::Assign { span, .. } | ast::Statement::Local { span, .. } => Err(prep(
                PrepareErrorKind::UnsupportedNode,
                span.clone(),
                "assignment/local outside selected execution domain",
            )),
        }
    }
    fn expression(&mut self, e: &ast::Expression, depth: usize) -> Result<usize, PrepareError> {
        match e {
            ast::Expression::Name { span } => {
                let word = spelling(self.bytes, span);
                let role = match (self.domain, word) {
                    (Domain::Map, b"old_key") => Role::Argument(0),
                    (Domain::Map, b"new_key") => Role::Argument(1),
                    (Domain::Array, b"value") => Role::Argument(0),
                    (Domain::Array, _)
                        if self
                            .binding
                            .as_ref()
                            .is_some_and(|b| word == &self.bytes[b.clone()]) =>
                    {
                        Role::LocalRead(0)
                    }
                    _ => {
                        return Err(prep(
                            PrepareErrorKind::Name,
                            span.clone(),
                            "name is not an initialized in-scope binding",
                        ));
                    }
                };
                self.node(role, span, 0, Type::I32, depth)
            }
            ast::Expression::Boolean { span } => {
                if self.domain == Domain::Array {
                    return Err(prep(
                        PrepareErrorKind::UnsupportedNode,
                        span.clone(),
                        "Boolean literal not needed by array slice",
                    ));
                }
                let value = match spelling(self.bytes, span) {
                    b"true" => true,
                    b"false" => false,
                    _ => {
                        return Err(prep(
                            PrepareErrorKind::Type,
                            span.clone(),
                            "invalid Boolean spelling",
                        ));
                    }
                };
                self.node(Role::Boolean(value), span, 0, Type::Bool, depth)
            }
            ast::Expression::Call(c) => self.call(c, depth),
            ast::Expression::Decimal { span } if self.domain == Domain::Array => {
                let word = spelling(self.bytes, span);
                let mut value = 0i32;
                if word.is_empty() {
                    return Err(prep(PrepareErrorKind::Type, span.clone(), "empty decimal"));
                }
                for &byte in word {
                    if !byte.is_ascii_digit() {
                        return Err(prep(
                            PrepareErrorKind::Type,
                            span.clone(),
                            "decimal must be unsigned ASCII I32",
                        ));
                    }
                    value = value
                        .checked_mul(10)
                        .and_then(|n| n.checked_add((byte - b'0') as i32))
                        .ok_or_else(|| {
                            prep(
                                PrepareErrorKind::Type,
                                span.clone(),
                                "decimal does not fit controlled I32",
                            )
                        })?;
                }
                self.node(Role::DecimalI32(value), span, 0, Type::I32, depth)
            }
            ast::Expression::CompareGe {
                span, left, right, ..
            } if self.domain == Domain::Array => {
                let id = self.node(Role::CompareGe, span, 2, Type::Bool, depth)?;
                let l = self.expression(left, depth + 1)?;
                self.require(l, Type::I32)?;
                self.child(id, 0, l);
                let r = self.expression(right, depth + 1)?;
                self.require(r, Type::I32)?;
                self.child(id, 1, r);
                Ok(id)
            }
            ast::Expression::Decimal { span } | ast::Expression::CompareGe { span, .. } => {
                Err(prep(
                    PrepareErrorKind::UnsupportedNode,
                    span.clone(),
                    "numeric execution outside map slice",
                ))
            }
        }
    }
    fn call(&mut self, c: &ast::Call, depth: usize) -> Result<usize, PrepareError> {
        let (operation, argc, ty) = match (self.domain, spelling(self.bytes, &c.callee)) {
            (Domain::Map, b"Contains") => (Operation::Map(HostOperation::Contains), 1, Type::Bool),
            (Domain::Map, b"Get") => (Operation::Map(HostOperation::Get), 1, Type::I32),
            (Domain::Map, b"Set") => (Operation::Map(HostOperation::Set), 2, Type::Unit),
            (Domain::Map, b"Remove") => (Operation::Map(HostOperation::Remove), 1, Type::Unit),
            (Domain::Array, b"Find") => (Operation::Array(ArrayHostOperation::Find), 1, Type::I32),
            (Domain::Array, b"RemoveOrdered") => (
                Operation::Array(ArrayHostOperation::RemoveOrdered),
                1,
                Type::Unit,
            ),
            _ => {
                return Err(prep(
                    PrepareErrorKind::Call,
                    c.callee.clone(),
                    "unbound call or wrong host domain",
                ));
            }
        };
        if c.args.len() != argc {
            return Err(prep(
                PrepareErrorKind::Call,
                c.span.clone(),
                "wrong host argument count",
            ));
        }
        let id = self.node(Role::Call(operation), &c.span, argc, ty, depth)?;
        for (i, e) in c.args.iter().enumerate() {
            let child = self.expression(e, depth + 1)?;
            self.require(child, Type::I32)?;
            self.child(id, i, child);
        }
        Ok(id)
    }
}
fn lower_core(
    source: &[u8],
    body: &ast::Block,
    limits: PrepareLimits,
    count: usize,
    domain: Domain,
    header_bytes: usize,
) -> Result<Program, PrepareError> {
    let mut l = Lower::new(source, limits, count)?;
    l.domain = domain;
    let (root, returns) = l.block(body, 1)?;
    if root != 0
        || (domain == Domain::Map && !returns)
        || (domain == Domain::Array && (returns || l.slots != 1))
    {
        return Err(prep(
            PrepareErrorKind::ReturnFlow,
            body.span.clone(),
            "incompatible return flow/local frame",
        ));
    }
    if l.nodes.len() != count || l.edges.len() != count.saturating_sub(1) {
        return Err(prep(
            PrepareErrorKind::Identity,
            body.span.clone(),
            "lowered/source counts differ",
        ));
    }
    let charged = header_bytes
        .checked_add(
            l.nodes
                .capacity()
                .checked_mul(size_of::<Node>())
                .ok_or_else(|| {
                    prep(
                        PrepareErrorKind::Allocation,
                        body.span.clone(),
                        "IR size overflow",
                    )
                })?,
        )
        .and_then(|n| n.checked_add(l.edges.capacity().checked_mul(size_of::<usize>())?))
        .ok_or_else(|| {
            prep(
                PrepareErrorKind::Allocation,
                body.span.clone(),
                "IR size overflow",
            )
        })?;
    Ok(Program {
        nodes: l.nodes,
        edges: l.edges,
        depth: l.depth,
        charged,
        domain,
        locals: l.slots,
        span: body.span.clone(),
    })
}
pub(super) fn lower<'s>(
    source: &'s ReplaceKeySource,
    body: &ast::Block,
    limits: PrepareLimits,
    count: usize,
) -> Result<ReplaceKeyProgram<'s>, PrepareError> {
    let core = lower_core(
        source.bytes(),
        body,
        limits,
        count,
        Domain::Map,
        size_of::<ReplaceKeyProgram<'_>>(),
    )?;
    Ok(ReplaceKeyProgram { source, core })
}
pub(super) fn lower_array(
    source: &[u8],
    body: &ast::Block,
    limits: PrepareLimits,
    count: usize,
) -> Result<Program, PrepareError> {
    lower_core(
        source,
        body,
        limits,
        count,
        Domain::Array,
        size_of::<RemoveItemProgram<'_>>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    // Synthetic AST/type-validation coverage only. These sources bypass the public
    // pinned-source admission exclusively inside private unit tests.
    fn validate(source: &[u8]) -> Result<(), PrepareError> {
        let mut bytes = b"synthetic.c\0".to_vec();
        for field in [0u32, 0, 0, 0, source.len() as u32] {
            bytes.extend(field.to_le_bytes());
        }
        bytes.extend([0; 21]);
        bytes.extend(source);
        let package = Package::from_bytes(bytes).unwrap();
        let member = declarations::MemberSource::from_package(&package, 0, [0; 32]).unwrap();
        let report = sig::parse_signature_declarations(member, declarations::Limits::default());
        assert!(report.is_success(), "{:?}", report.diagnostics());
        let parsed = ast::parse_conditional_definition_body(&report, 0, BodyLimits::default());
        assert!(parsed.is_success(), "{:?}", parsed.diagnostics());
        let body = parsed.body().unwrap();
        let mut l = Lower::new(source, PrepareLimits::default(), parsed.node_count())?;
        let (_, returns) = l.block(body, 1)?;
        if !returns {
            return Err(prep(
                PrepareErrorKind::ReturnFlow,
                body.span.clone(),
                "missing total Bool return",
            ));
        }
        Ok(())
    }
    #[test]
    fn private_validation_checks_unexecuted_branches_names_calls_and_types() {
        let cases: &[(&[u8], PrepareErrorKind)] = &[
            (
                b"bool F(TKey old_key,TKey new_key){if(false){Set(new_key,unknown);}return true;}",
                PrepareErrorKind::Name,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){if(false){Danger(old_key);}return true;}",
                PrepareErrorKind::Call,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){if(false){Set(new_key);}return true;}",
                PrepareErrorKind::Call,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){Set(new_key,true);return true;}",
                PrepareErrorKind::Type,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){Contains(old_key);return true;}",
                PrepareErrorKind::Type,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){if(Get(old_key)){return true;}return false;}",
                PrepareErrorKind::Type,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){return old_key;}",
                PrepareErrorKind::Type,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){old_key=new_key;return true;}",
                PrepareErrorKind::UnsupportedNode,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){int key=old_key;return true;}",
                PrepareErrorKind::UnsupportedNode,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){return 0;}",
                PrepareErrorKind::UnsupportedNode,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){return old_key>=new_key;}",
                PrepareErrorKind::UnsupportedNode,
            ),
            (
                b"bool F(TKey old_key,TKey new_key){if(true){return true;}}",
                PrepareErrorKind::ReturnFlow,
            ),
        ];
        for &(source, kind) in cases {
            let e = validate(source).unwrap_err();
            assert_eq!(e.kind, kind, "{}: {e:?}", String::from_utf8_lossy(source));
            assert!(e.span.start <= e.span.end && e.span.end <= source.len());
        }
        assert!(validate(b"bool F(TKey old_key,TKey new_key){if(Contains(old_key)){Set(new_key,Get(old_key));Remove(old_key);return true;}return false;}").is_ok());
    }
    fn validate_array(source: &[u8]) -> Result<Program, PrepareError> {
        let mut bytes = b"synthetic.c\0".to_vec();
        for field in [0u32, 0, 0, 0, source.len() as u32] {
            bytes.extend(field.to_le_bytes());
        }
        bytes.extend([0; 21]);
        bytes.extend(source);
        let package = Package::from_bytes(bytes).unwrap();
        let member = declarations::MemberSource::from_package(&package, 0, [0; 32]).unwrap();
        let report = sig::parse_signature_declarations(member, declarations::Limits::default());
        assert!(report.is_success(), "{:?}", report.diagnostics());
        let parsed = ast::parse_conditional_definition_body(&report, 0, BodyLimits::default());
        assert!(parsed.is_success(), "{:?}", parsed.diagnostics());
        lower_array(
            source,
            parsed.body().unwrap(),
            PrepareLimits::default(),
            parsed.node_count(),
        )
    }
    #[test]
    fn private_array_local_scope_initialization_domain_type_and_flow_rejections() {
        // Private synthetic validation only: these inputs cannot pass the public
        // cryptographically pinned whole-PBO source constructor.
        let cases:&[(&[u8],PrepareErrorKind)]=&[
          (b"void F(T value){int remove_index=Find(remove_index);}",PrepareErrorKind::Name),
          (b"void F(T value){if(remove_index>=0){RemoveOrdered(value);}int remove_index=Find(value);}",PrepareErrorKind::Name),
          (b"void F(T value){int value=Find(value);}",PrepareErrorKind::Name),
          (b"void F(T value){int i=Find(value);int i=Find(value);}",PrepareErrorKind::Name),
          (b"void F(T value){int i=Find(value);int j=Find(value);}",PrepareErrorKind::UnsupportedNode),
          (b"void F(T value){if(Find(value)>=0){int i=Find(value);}RemoveOrdered(i);}",PrepareErrorKind::Name),
          (b"void F(T value){bool i=Find(value);}",PrepareErrorKind::Type),
          (b"void F(T value){int i=Find(Find(value)>=0);}",PrepareErrorKind::Type),
          (b"void F(T value){int i=Find(value);RemoveOrdered(value,value);}",PrepareErrorKind::Call),
          (b"void F(T value){int i=Find(value);Set(value,i);}",PrepareErrorKind::Call),
          (b"void F(T value){int i=Find(value);return true;}",PrepareErrorKind::ReturnFlow),
          (b"void F(T value){int i=Find(value);i=value;}",PrepareErrorKind::UnsupportedNode),
          (b"void F(T value){int i=2147483648;}",PrepareErrorKind::Type),
          (b"void F(T value){RemoveOrdered(value);}",PrepareErrorKind::ReturnFlow),
        ];
        for &(source, kind) in cases {
            let e = validate_array(source).unwrap_err();
            assert_eq!(e.kind, kind, "{}: {e:?}", String::from_utf8_lossy(source));
            assert!(e.span.start <= e.span.end && e.span.end <= source.len());
        }
        let p=validate_array(b"void F(T value){int remove_index=Find(value);if(remove_index>=0){RemoveOrdered(remove_index);}}").unwrap();
        assert_eq!((p.nodes.len(), p.depth, p.locals), (12, 6, 1));
        let p = validate_array(b"void F(T value){int i=2147483647;}").unwrap();
        assert!(p.nodes.iter().any(|n| n.role == Role::DecimalI32(i32::MAX)));
    }
}
