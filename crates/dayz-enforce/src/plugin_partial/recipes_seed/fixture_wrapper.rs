//! Finite source-pinned fixture model; no native calls or recipe continuation.
use super::{PendingConfigRequestView, source_matches};
use crate::{
    Kind, Token,
    mission_entry::{MissionOrigin, MissionSpan, factory::FactoryPlan},
    tokenize,
};
use std::rc::{Rc, Weak};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixturePolicy {
    AsciiFullPathReplacement,
}
#[derive(Debug, Clone, Copy)]
pub struct FixtureLimits {
    pub max_source_bytes: usize,
    pub max_tokens: usize,
    pub max_queries: usize,
    pub max_output_slots: usize,
    pub max_output_bytes: usize,
    pub max_string_bytes: usize,
    pub max_total_string_bytes: usize,
    pub max_scan_entries: usize,
    pub max_lower_calls: usize,
    pub max_trace_events: usize,
    pub max_steps: usize,
}
impl Default for FixtureLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 500_000,
            max_tokens: 10_000,
            max_queries: 5,
            max_output_slots: 1024,
            max_output_bytes: 100_000,
            max_string_bytes: 4096,
            max_total_string_bytes: 1_000_000,
            max_scan_entries: 1024,
            max_lower_calls: 1025,
            max_trace_events: 5,
            max_steps: 4096,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FixtureUsage {
    pub source_bytes: usize,
    pub tokens: usize,
    pub queries: usize,
    pub output_arrays: usize,
    pub output_slots: usize,
    pub output_bytes: usize,
    pub string_bytes: usize,
    pub scan_entries: usize,
    pub lower_calls: usize,
    pub trace_events: usize,
    pub steps: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureStatus {
    Pending,
    Known(bool),
    Unavailable,
    Error,
    LimitExceeded,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureError {
    InvalidLimits,
    SourceMismatch,
    Context,
    InvalidFixture,
    StaleToken,
    NonAscii,
    Capacity,
    Allocation,
}
#[derive(Debug, Clone, Copy)]
pub struct FixtureIdentity<'a> {
    pub name: &'a str,
    pub provenance: &'a str,
}
#[derive(Debug)]
pub enum FixtureReply<'a> {
    Normal {
        output: &'a [String],
        provenance: &'a str,
    },
    Unavailable {
        reason: &'a str,
        provenance: &'a str,
    },
    Error {
        reason: &'a str,
        provenance: &'a str,
    },
}
#[derive(Debug, Clone)]
pub struct RequestToken {
    identity: Weak<()>,
    generation: u64,
}
#[derive(Debug)]
pub struct FixtureRequestView<'a> {
    path: &'a str,
    span: &'a MissionSpan,
    ordinal: usize,
    identity: Weak<()>,
    generation: u64,
}
impl FixtureRequestView<'_> {
    pub fn path(&self) -> &str {
        self.path
    }
    pub fn source_span(&self) -> &MissionSpan {
        self.span
    }
    pub fn ordinal(&self) -> usize {
        self.ordinal
    }
    pub fn token(&self) -> RequestToken {
        RequestToken {
            identity: self.identity.clone(),
            generation: self.generation,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    Normal,
    Unavailable,
    Error,
}
#[derive(Debug)]
pub struct FixtureTrace {
    pub ordinal: usize,
    pub source_span: MissionSpan,
    pub kind: ReplyKind,
    pub output_count: usize,
    pub provenance: String,
}
#[derive(Debug)]
struct FixtureOutput {
    values: Vec<String>,
}
#[derive(Debug)]
pub struct FixtureWrapperModel {
    identity: Rc<()>,
    generation: u64,
    limits: FixtureLimits,
    usage: FixtureUsage,
    status: FixtureStatus,
    fixture_name: String,
    fixture_provenance: String,
    class: String,
    parent: String,
    namespaces: Vec<String>,
    spans: Vec<MissionSpan>,
    path: String,
    output: Box<FixtureOutput>,
    trace: Vec<FixtureTrace>,
    terminal_reason: Option<String>,
}
impl FixtureWrapperModel {
    pub fn status(&self) -> FixtureStatus {
        self.status
    }
    pub fn usage(&self) -> FixtureUsage {
        self.usage
    }
    pub fn fixture_name(&self) -> &str {
        &self.fixture_name
    }
    pub fn fixture_provenance(&self) -> &str {
        &self.fixture_provenance
    }
    pub fn output(&self) -> &[String] {
        &self.output.values
    }
    pub fn trace(&self) -> &[FixtureTrace] {
        &self.trace
    }
    pub fn terminal_reason(&self) -> Option<&str> {
        self.terminal_reason.as_deref()
    }
    pub fn next_request(&self) -> Option<FixtureRequestView<'_>> {
        if self.status != FixtureStatus::Pending {
            return None;
        }
        let ordinal = self.usage.queries;
        Some(FixtureRequestView {
            path: &self.path,
            span: &self.spans[ordinal],
            ordinal,
            identity: Rc::downgrade(&self.identity),
            generation: self.generation,
        })
    }
}
fn checked_add(a: usize, b: usize) -> Result<usize, FixtureError> {
    a.checked_add(b).ok_or(FixtureError::Capacity)
}
fn valid(s: &str, limits: &FixtureLimits) -> Result<(), FixtureError> {
    if s.len() > limits.max_string_bytes {
        Err(FixtureError::Capacity)
    } else if !s.is_ascii() {
        Err(FixtureError::NonAscii)
    } else {
        Ok(())
    }
}
fn nonempty(s: &str, limits: &FixtureLimits) -> Result<(), FixtureError> {
    valid(s, limits)?;
    if s.is_empty() {
        Err(FixtureError::InvalidFixture)
    } else {
        Ok(())
    }
}
fn limits_ok(l: &FixtureLimits) -> bool {
    l.max_source_bytes <= 16_000_000
        && l.max_tokens <= 1_000_000
        && l.max_queries <= 5
        && l.max_output_slots <= 100_000
        && l.max_output_bytes <= 16_000_000
        && l.max_string_bytes <= 1_000_000
        && l.max_total_string_bytes <= 32_000_000
        && l.max_scan_entries <= 100_000
        && l.max_lower_calls <= 100_001
        && l.max_trace_events <= 5
        && l.max_steps <= 1_000_000
}
struct Reader<'a> {
    bytes: &'a [u8],
    tokens: Vec<Token>,
    pos: usize,
}
impl<'a> Reader<'a> {
    fn next(&mut self) -> Option<(Kind, &'a [u8], std::ops::Range<usize>)> {
        while let Some(t) = self.tokens.get(self.pos) {
            self.pos += 1;
            if matches!(
                t.kind,
                Kind::Space | Kind::Newline | Kind::LineComment | Kind::BlockComment
            ) {
                continue;
            }
            return Some((t.kind, &self.bytes[t.span.clone()], t.span.clone()));
        }
        None
    }
    fn expect(&mut self, x: &[u8]) -> Result<(), FixtureError> {
        if self.next().is_some_and(|(_, v, _)| v == x) {
            Ok(())
        } else {
            Err(FixtureError::SourceMismatch)
        }
    }
    fn seq(&mut self, items: &[&[u8]]) -> Result<(), FixtureError> {
        for x in items {
            self.expect(x)?
        }
        Ok(())
    }
}
fn read_wrapper(
    bytes: &[u8],
    limits: &FixtureLimits,
) -> Result<(Vec<String>, Vec<MissionSpan>, usize), FixtureError> {
    let tokens = tokenize(bytes).map_err(|_| FixtureError::SourceMismatch)?;
    if tokens.len() > limits.max_tokens {
        return Err(FixtureError::Capacity);
    }
    let count = tokens.len();
    let mut end = 0;
    for t in &tokens {
        if t.span.start != end || t.span.end <= end {
            return Err(FixtureError::SourceMismatch);
        }
        end = t.span.end;
    }
    if end != bytes.len() {
        return Err(FixtureError::SourceMismatch);
    }
    let mut r = Reader {
        bytes,
        tokens,
        pos: 0,
    };
    r.seq(&[
        b"bool",
        b"IsKindOf",
        b"(",
        b"string",
        b"cfg_class_name",
        b",",
        b"string",
        b"cfg_parent_name",
        b")",
        b"{",
        b"TStringArray",
        b"full_path",
        b"=",
        b"new",
        b"TStringArray",
        b";",
    ])?;
    let mut names = Vec::new();
    let mut namespace_bytes = 0usize;
    let mut spans = Vec::new();
    for i in 0..5 {
        if i > 0 {
            r.seq(&[
                b"if",
                b"(",
                b"full_path",
                b".",
                b"Count",
                b"(",
                b")",
                b"=",
                b"=",
                b"0",
                b")",
                b"{",
            ])?
        }
        let (kind, name, start) = r.next().ok_or(FixtureError::SourceMismatch)?;
        if kind != Kind::Identifier || name != b"ConfigGetFullPath" {
            return Err(FixtureError::SourceMismatch);
        }
        r.expect(b"(")?;
        let (kind, raw, _) = r.next().ok_or(FixtureError::SourceMismatch)?;
        if kind != Kind::DoubleQuoted || raw.len() < 2 || raw[1..raw.len() - 1].contains(&b'\\') {
            return Err(FixtureError::SourceMismatch);
        }
        let namespace = std::str::from_utf8(&raw[1..raw.len() - 1])
            .map_err(|_| FixtureError::SourceMismatch)?;
        valid(namespace, limits)?;
        namespace_bytes = checked_add(namespace_bytes, namespace.len())?;
        if namespace_bytes > limits.max_total_string_bytes {
            return Err(FixtureError::Capacity);
        }
        r.seq(&[b"+", b"cfg_class_name", b",", b"full_path", b")"])?;
        let (_, semi, end) = r.next().ok_or(FixtureError::SourceMismatch)?;
        if semi != b";" {
            return Err(FixtureError::SourceMismatch);
        }
        names.push(namespace.to_owned());
        spans.push(MissionSpan::new(
            MissionOrigin::PackageMember(256),
            (51267 + start.start)..(51267 + end.end),
        ));
        if i > 0 {
            r.expect(b"}")?
        }
    }
    r.seq(&[
        b"cfg_parent_name",
        b".",
        b"ToLower",
        b"(",
        b")",
        b";",
        b"int",
        b"nFullPath",
        b"=",
        b"full_path",
        b".",
        b"Count",
        b"(",
        b")",
        b";",
        b"for",
        b"(",
        b"int",
        b"i",
        b"=",
        b"0",
        b";",
        b"i",
        b"<",
        b"nFullPath",
        b";",
        b"i",
        b"+",
        b"+",
        b")",
        b"{",
        b"string",
        b"tmp",
        b"=",
        b"full_path",
        b".",
        b"Get",
        b"(",
        b"i",
        b")",
        b";",
        b"tmp",
        b".",
        b"ToLower",
        b"(",
        b")",
        b";",
        b"if",
        b"(",
        b"tmp",
        b"=",
        b"=",
        b"cfg_parent_name",
        b")",
        b"{",
        b"return",
        b"true",
        b";",
        b"}",
        b"}",
        b"return",
        b"false",
        b";",
        b"}",
    ])?;
    if r.next().is_some() {
        return Err(FixtureError::SourceMismatch);
    }
    Ok((names, spans, count))
}
impl FixtureWrapperModel {
    pub fn from_pending(
        plan: &FactoryPlan<'_>,
        pending: &PendingConfigRequestView<'_>,
        _policy: FixturePolicy,
        limits: FixtureLimits,
        fixture: FixtureIdentity<'_>,
    ) -> Result<Self, FixtureError> {
        if !limits_ok(&limits) {
            return Err(FixtureError::InvalidLimits);
        }
        nonempty(fixture.name, &limits)?;
        nonempty(fixture.provenance, &limits)?;
        valid(pending.class_name(), &limits)?;
        valid(pending.parent_name(), &limits)?;
        valid(pending.path(), &limits)?;
        if pending.namespace_index() != 0
            || !pending.output().is_empty()
            || !pending.uses_same_output()
            || *pending.source_span()
                != MissionSpan::new(MissionOrigin::PackageMember(256), 51385..51447)
        {
            return Err(FixtureError::Context);
        }
        let package = plan.source().shared_package().package();
        let mut source_bytes = 0;
        for (i, hash) in [
            (
                989,
                "025a2e34d9eb14693c32fc20604a9b634614ceb84cebba8d7bb48463aaaa1e88",
            ),
            (
                758,
                "88211d21144f20828981ba3f9663057c010cdf13ac38babc6648e7d8382f1178",
            ),
            (
                117,
                "7ca7b34dba0c6230e07e48fa5e4776f3ba7a87728b9e200c60515537711caa10",
            ),
            (
                256,
                "81adad304e1462b7d027a5feaf69ad0255c5b618ae357a596d8aef525493af98",
            ),
            (
                116,
                "c4d636570b28ceffb4e32334aa60a249f573fbc3416064409ccdfc20135f2913",
            ),
            (
                34,
                "ec643bbf52113f3ab199affd12c10654a12eaeebfa56c13e2d49f4001433566f",
            ),
            (
                35,
                "af20692799c41aef141e594842aad4d565c69a2b4b35b3443d32e6220ca56190",
            ),
            (
                947,
                "55e2cd3d780d41ea988c604341c5caca651be812639714416fab7ea77497c979",
            ),
        ] {
            let raw = package
                .stored_member_at(i)
                .map_err(|_| FixtureError::SourceMismatch)?;
            source_bytes = checked_add(source_bytes, raw.len())?;
            if source_bytes > limits.max_source_bytes {
                return Err(FixtureError::Capacity);
            }
            if !source_matches(raw, hash) {
                return Err(FixtureError::SourceMismatch);
            }
        }
        let recipe = package
            .stored_member_at(989)
            .map_err(|_| FixtureError::SourceMismatch)?;
        let (sickle, kukri) = (
            recipe.get(1525..1613).ok_or(FixtureError::SourceMismatch)?,
            recipe.get(1663..1755).ok_or(FixtureError::SourceMismatch)?,
        );
        if !source_matches(
            sickle,
            "a749b37a836a690434bdc94be4174acce07577b87cdf8e9f60d40dd7e9cb985e",
        ) || !source_matches(
            kukri,
            "a37f435a18d42d8abf8c8aab295ff33f9685f4aabef1058e93189e0e127e084e",
        ) {
            return Err(FixtureError::SourceMismatch);
        }
        fn ingredient(bytes: &[u8]) -> Result<&str, FixtureError> {
            let text = std::str::from_utf8(bytes).map_err(|_| FixtureError::SourceMismatch)?;
            text.split('"').nth(1).ok_or(FixtureError::SourceMismatch)
        }
        if ingredient(sickle)? != pending.parent_name()
            || ingredient(kukri)? != pending.class_name()
        {
            return Err(FixtureError::Context);
        }
        let raw = package
            .stored_member_at(256)
            .map_err(|_| FixtureError::SourceMismatch)?;
        let body = raw.get(51267..52155).ok_or(FixtureError::SourceMismatch)?;
        if !source_matches(
            body,
            "424bf69eb5515417b77c677080346e29b59ccc145f166a02d7ace900e5d56f75",
        ) {
            return Err(FixtureError::SourceMismatch);
        }
        let (namespaces, spans, tokens) = read_wrapper(body, &limits)?;
        let path_len = checked_add(namespaces[0].len(), pending.class_name().len())?;
        if path_len > limits.max_string_bytes {
            return Err(FixtureError::Capacity);
        }
        if pending.path().strip_prefix(&namespaces[0]) != Some(pending.class_name())
            || *pending.source_span() != spans[0]
        {
            return Err(FixtureError::Context);
        }
        let mut string_bytes = 0;
        for n in &namespaces {
            string_bytes = checked_add(string_bytes, n.len())?
        }
        for n in [
            fixture.name,
            fixture.provenance,
            pending.class_name(),
            pending.parent_name(),
        ] {
            string_bytes = checked_add(string_bytes, n.len())?
        }
        string_bytes = checked_add(string_bytes, path_len)?;
        if string_bytes > limits.max_total_string_bytes {
            return Err(FixtureError::Capacity);
        }
        Ok(Self {
            identity: Rc::new(()),
            generation: 0,
            limits,
            usage: FixtureUsage {
                source_bytes,
                tokens,
                output_arrays: 1,
                string_bytes,
                ..FixtureUsage::default()
            },
            status: FixtureStatus::Pending,
            fixture_name: fixture.name.into(),
            fixture_provenance: fixture.provenance.into(),
            class: pending.class_name().into(),
            parent: pending.parent_name().into(),
            namespaces,
            spans,
            path: pending.path().into(),
            output: Box::new(FixtureOutput { values: Vec::new() }),
            trace: Vec::new(),
            terminal_reason: None,
        })
    }
    fn exhausted<T>(&mut self) -> Result<T, FixtureError> {
        self.status = FixtureStatus::LimitExceeded;
        Err(FixtureError::Capacity)
    }
    pub fn accept_reply(
        &mut self,
        token: &RequestToken,
        reply: FixtureReply<'_>,
    ) -> Result<FixtureStatus, FixtureError> {
        if self.status != FixtureStatus::Pending
            || !Weak::ptr_eq(&token.identity, &Rc::downgrade(&self.identity))
            || token.generation != self.generation
        {
            return Err(FixtureError::StaleToken);
        }
        let (kind, output, reason, provenance) = match reply {
            FixtureReply::Normal { output, provenance } => {
                (ReplyKind::Normal, Some(output), None, provenance)
            }
            FixtureReply::Unavailable { reason, provenance } => {
                (ReplyKind::Unavailable, None, Some(reason), provenance)
            }
            FixtureReply::Error { reason, provenance } => {
                (ReplyKind::Error, None, Some(reason), provenance)
            }
        };
        // Bound caller-owned slices before inspecting any of their entries.
        if output.is_some_and(|values| values.len() > self.limits.max_output_slots) {
            return self.exhausted();
        }
        let mut admitted_output_bytes = 0usize;
        if let Some(values) = output {
            for value in values {
                admitted_output_bytes = match checked_add(admitted_output_bytes, value.len()) {
                    Ok(n) => n,
                    Err(_) => return self.exhausted(),
                };
                if admitted_output_bytes > self.limits.max_output_bytes {
                    return self.exhausted();
                }
            }
        }
        let next_generation = match self.generation.checked_add(1) {
            Some(v) => v,
            None => return self.exhausted(),
        };
        for value in std::iter::once(provenance).chain(reason) {
            match nonempty(value, &self.limits) {
                Ok(()) => {}
                Err(FixtureError::Capacity) => return self.exhausted(),
                Err(e) => return Err(e),
            }
        }
        if let Some(output) = output {
            for x in output {
                match valid(x, &self.limits) {
                    Ok(()) => {}
                    Err(FixtureError::Capacity) => return self.exhausted(),
                    Err(e) => return Err(e),
                }
            }
        }
        let mut usage = self.usage;
        usage.queries = match checked_add(usage.queries, 1) {
            Ok(v) => v,
            Err(_) => return self.exhausted(),
        };
        usage.trace_events = match checked_add(usage.trace_events, 1) {
            Ok(v) => v,
            Err(_) => return self.exhausted(),
        };
        usage.steps = match checked_add(usage.steps, 1) {
            Ok(v) => v,
            Err(_) => return self.exhausted(),
        };
        if usage.queries > self.limits.max_queries
            || usage.trace_events > self.limits.max_trace_events
            || usage.steps > self.limits.max_steps
        {
            return self.exhausted();
        }
        let mut charge = provenance.len();
        if let Some(r) = reason {
            charge = match checked_add(charge, r.len()) {
                Ok(v) => v,
                Err(_) => return self.exhausted(),
            };
        }
        let mut next_status = match kind {
            ReplyKind::Unavailable => FixtureStatus::Unavailable,
            ReplyKind::Error => FixtureStatus::Error,
            ReplyKind::Normal => FixtureStatus::Pending,
        };
        let output_bytes = admitted_output_bytes;
        if let Some(values) = output {
            charge = match checked_add(charge, output_bytes) {
                Ok(v) => v,
                Err(_) => return self.exhausted(),
            };
            if !values.is_empty() || usage.queries == 5 {
                usage.lower_calls = match checked_add(usage.lower_calls, 1) {
                    Ok(v) => v,
                    Err(_) => return self.exhausted(),
                };
                usage.steps = match checked_add(usage.steps, 1) {
                    Ok(v) => v,
                    Err(_) => return self.exhausted(),
                };
                if usage.lower_calls > self.limits.max_lower_calls
                    || usage.steps > self.limits.max_steps
                {
                    return self.exhausted();
                }
                // ASCII comparison implements the two modeled lower operations
                // without retaining or allocating scratch strings.

                let mut found = false;
                for x in values {
                    usage.scan_entries = match checked_add(usage.scan_entries, 1) {
                        Ok(v) => v,
                        Err(_) => return self.exhausted(),
                    };
                    usage.lower_calls = match checked_add(usage.lower_calls, 1) {
                        Ok(v) => v,
                        Err(_) => return self.exhausted(),
                    };
                    usage.steps = match checked_add(usage.steps, 2) {
                        Ok(v) => v,
                        Err(_) => return self.exhausted(),
                    };
                    if usage.scan_entries > self.limits.max_scan_entries
                        || usage.lower_calls > self.limits.max_lower_calls
                        || usage.steps > self.limits.max_steps
                    {
                        return self.exhausted();
                    }
                    if x.eq_ignore_ascii_case(&self.parent) {
                        found = true;
                        break;
                    }
                }
                next_status = FixtureStatus::Known(found);
            }
        }
        let next_path = if next_status == FixtureStatus::Pending {
            let n = usage.queries;
            let len = match checked_add(self.namespaces[n].len(), self.class.len()) {
                Ok(v) => v,
                Err(_) => return self.exhausted(),
            };
            if len > self.limits.max_string_bytes {
                return self.exhausted();
            }
            charge = match checked_add(charge, len) {
                Ok(v) => v,
                Err(_) => return self.exhausted(),
            };
            if self
                .usage
                .string_bytes
                .checked_add(charge)
                .is_none_or(|v| v > self.limits.max_total_string_bytes)
            {
                return self.exhausted();
            }
            Some(format!("{}{}", self.namespaces[n], self.class))
        } else {
            None
        };
        usage.string_bytes = match checked_add(usage.string_bytes, charge) {
            Ok(v) => v,
            Err(_) => return self.exhausted(),
        };
        if usage.string_bytes > self.limits.max_total_string_bytes {
            return self.exhausted();
        }
        let mut staged = Vec::new();
        if let Some(values) = output {
            staged
                .try_reserve_exact(values.len())
                .map_err(|_| FixtureError::Allocation)?;
            staged.extend(values.iter().cloned());
        }
        self.trace
            .try_reserve(1)
            .map_err(|_| FixtureError::Allocation)?;
        let trace = FixtureTrace {
            ordinal: self.usage.queries,
            source_span: self.spans[self.usage.queries].clone(),
            kind,
            output_count: output.map_or(self.output.values.len(), <[String]>::len),
            provenance: provenance.into(),
        };
        let terminal_reason = reason.map(str::to_owned);
        if output.is_some() {
            self.output.values = staged;
            usage.output_slots = self.output.values.len();
            usage.output_bytes = output_bytes;
        }
        self.trace.push(trace);
        if let Some(p) = next_path {
            self.path = p
        }
        self.terminal_reason = terminal_reason;
        self.usage = usage;
        self.status = next_status;
        self.generation = next_generation;
        Ok(next_status)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_entry::{
        MissionMainSource,
        factory::{FactoryLimits, prepare_factory},
    };
    use crate::plugin_partial::recipes_seed::{
        AnimationInfo, HelperEvent, RecipeState, SplitFrame,
    };
    use dayz_pbo::SharedPinnedPackage;
    use sha2::{Digest, Sha256};
    fn fixture_frame() -> SplitFrame {
        let mut candidate = RecipeState::base("synthetic", 989, 48);
        candidate.animation_infos.push(AnimationInfo {
            ingredient: "Sickle".into(),
            animation_id: 123,
            item_visible: true,
        });
        let output = Rc::new(Vec::new());
        SplitFrame {
            candidate: Rc::new(candidate),
            local: Rc::new(AnimationInfo {
                ingredient: "KukriKnife".into(),
                animation_id: 123,
                item_visible: true,
            }),
            request_output: Rc::downgrade(&output),
            output,
            completed: Vec::new(),
            pending: HelperEvent::InsertIngredient {
                index: 1,
                name: "KukriKnife".into(),
                sound_category: String::new(),
                uid: 123,
                show_item: true,
            },
            path: "CfgVehicles KukriKnife".into(),
            frames: Vec::new(),
            active: MissionSpan::new(MissionOrigin::PackageMember(256), 51385..51447),
            outer: MissionSpan::new(MissionOrigin::PackageMember(947), 2420..2461),
        }
    }
    fn model(plan: &FactoryPlan<'_>, limits: FixtureLimits) -> FixtureWrapperModel {
        let frame = fixture_frame();
        let request = PendingConfigRequestView { frame: &frame };
        FixtureWrapperModel::from_pending(
            plan,
            &request,
            FixturePolicy::AsciiFullPathReplacement,
            limits,
            FixtureIdentity {
                name: "test-fixture",
                provenance: "synthetic",
            },
        )
        .unwrap()
    }
    fn normal(
        m: &mut FixtureWrapperModel,
        values: &[String],
    ) -> Result<FixtureStatus, FixtureError> {
        let token = m.next_request().unwrap().token();
        m.accept_reply(
            &token,
            FixtureReply::Normal {
                output: values,
                provenance: "test reply",
            },
        )
    }
    #[test]
    #[ignore = "requires pinned original inputs"]
    fn source_and_fixture_transitions() {
        let root = std::path::PathBuf::from(std::env::var_os("DAYZ_C58_REFERENCE").unwrap());
        let bytes = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let package = SharedPinnedPackage::from_bytes(bytes, &[hash]).unwrap();
        let mission =
            std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
        let source = MissionMainSource::from_shared(mission, package).unwrap();
        let plan = prepare_factory(&source, FactoryLimits::default()).unwrap();
        let expected = [
            "CfgVehicles KukriKnife",
            "CfgAmmo KukriKnife",
            "CfgMagazines KukriKnife",
            "cfgWeapons KukriKnife",
            "CfgNonAIVehicles KukriKnife",
        ];
        for hit in 0..5 {
            let mut m = model(&plan, FixtureLimits::default());
            let ptr = &*m.output as *const FixtureOutput;
            for (i, path) in expected.iter().enumerate().take(hit + 1) {
                assert_eq!(m.next_request().unwrap().path(), *path);
                let values = if i == hit {
                    vec![
                        "other".to_owned(),
                        "SiCkLe".to_owned(),
                        "not-scanned".to_owned(),
                    ]
                } else {
                    vec![]
                };
                let status = normal(&mut m, &values).unwrap();
                assert_eq!(
                    status,
                    if i == hit {
                        FixtureStatus::Known(true)
                    } else {
                        FixtureStatus::Pending
                    }
                );
                assert_eq!(&*m.output as *const FixtureOutput, ptr);
            }
            assert_eq!(m.usage.scan_entries, 2);
            assert_eq!(m.usage.lower_calls, 3);
            assert!(m.next_request().is_none());
        }
        let mut m = model(&plan, FixtureLimits::default());
        for (i, path) in expected.iter().enumerate() {
            assert_eq!(m.next_request().unwrap().path(), *path);
            let status = normal(&mut m, &[]).unwrap();
            assert_eq!(
                status,
                if i == 4 {
                    FixtureStatus::Known(false)
                } else {
                    FixtureStatus::Pending
                }
            );
        }
        assert_eq!(m.usage.queries, 5);
        assert_eq!(m.usage.lower_calls, 1);
        assert_eq!(m.usage.scan_entries, 0);
        let mut m = model(&plan, FixtureLimits::default());
        assert_eq!(
            normal(&mut m, &["not-sickle".into()]).unwrap(),
            FixtureStatus::Known(false)
        );
        assert_eq!(m.usage.queries, 1);
        let mut m = model(&plan, FixtureLimits::default());
        let old = m.next_request().unwrap().token();
        let foreign = model(&plan, FixtureLimits::default())
            .next_request()
            .unwrap()
            .token();
        let before = m.usage();
        assert_eq!(
            m.accept_reply(
                &foreign,
                FixtureReply::Normal {
                    output: &[],
                    provenance: "p"
                }
            ),
            Err(FixtureError::StaleToken)
        );
        assert_eq!(m.usage(), before);
        assert_eq!(
            m.accept_reply(
                &old,
                FixtureReply::Normal {
                    output: &["é".into()],
                    provenance: "p"
                }
            ),
            Err(FixtureError::NonAscii)
        );
        assert_eq!(m.usage(), before);
        assert_eq!(
            m.accept_reply(
                &old,
                FixtureReply::Normal {
                    output: &[],
                    provenance: "p"
                }
            )
            .unwrap(),
            FixtureStatus::Pending
        );
        assert_eq!(
            m.accept_reply(
                &old,
                FixtureReply::Normal {
                    output: &[],
                    provenance: "p"
                }
            ),
            Err(FixtureError::StaleToken)
        );
        let token = m.next_request().unwrap().token();
        assert_eq!(
            m.accept_reply(
                &token,
                FixtureReply::Unavailable {
                    reason: "fixture missing",
                    provenance: "p"
                }
            )
            .unwrap(),
            FixtureStatus::Unavailable
        );
        assert_eq!(
            m.accept_reply(
                &token,
                FixtureReply::Normal {
                    output: &[],
                    provenance: "p"
                }
            ),
            Err(FixtureError::StaleToken)
        );
        let mut m = model(&plan, FixtureLimits::default());
        let token = m.next_request().unwrap().token();
        assert_eq!(
            m.accept_reply(
                &token,
                FixtureReply::Error {
                    reason: "fixture failure",
                    provenance: "p"
                }
            )
            .unwrap(),
            FixtureStatus::Error
        );
        assert_eq!(m.terminal_reason(), Some("fixture failure"));
        let frame = fixture_frame();
        let pending = PendingConfigRequestView { frame: &frame };
        let mut isolated = FixtureWrapperModel::from_pending(
            &plan,
            &pending,
            FixturePolicy::AsciiFullPathReplacement,
            FixtureLimits::default(),
            FixtureIdentity {
                name: "test-fixture",
                provenance: "synthetic",
            },
        )
        .unwrap();
        assert_ne!(
            &*frame.output as *const Vec<String>,
            &isolated.output.values as *const Vec<String>
        );
        let token = isolated.next_request().unwrap().token();
        let before = isolated.usage();
        assert_eq!(
            isolated.accept_reply(
                &token,
                FixtureReply::Normal {
                    output: &[],
                    provenance: ""
                }
            ),
            Err(FixtureError::InvalidFixture)
        );
        assert_eq!(isolated.usage(), before);
        assert_eq!(isolated.status(), FixtureStatus::Pending);
        assert_eq!(
            isolated
                .accept_reply(
                    &token,
                    FixtureReply::Normal {
                        output: &[],
                        provenance: "p"
                    }
                )
                .unwrap(),
            FixtureStatus::Pending
        );
        assert!(frame.output.is_empty());
        let mut m = model(&plan, FixtureLimits::default());
        eprintln!("C99 constructor {:?}", m.usage());
        assert_eq!(
            normal(&mut m, &["Sickle".into()]).unwrap(),
            FixtureStatus::Known(true)
        );
        eprintln!("C99 match {:?}", m.usage());
        // Every caller-visible resource ceiling is checked at its boundary.
        for case in 0..9 {
            let mut limits = FixtureLimits::default();
            match case {
                0 => limits.max_queries = 0,
                1 => limits.max_output_slots = 0,
                2 => limits.max_output_bytes = 5,
                3 => limits.max_total_string_bytes = 135,
                4 => limits.max_scan_entries = 0,
                5 => limits.max_lower_calls = 1,
                6 => limits.max_trace_events = 0,
                7 => limits.max_steps = 3,
                _ => limits.max_string_bytes = 22,
            }
            let mut m = model(&plan, limits);
            let before = m.usage();
            let token = m.next_request().unwrap().token();
            let long = vec!["01234567890123456789012".to_owned()];
            let normal_value = vec!["Sickle".to_owned()];
            let values = if case == 8 { &long } else { &normal_value };
            assert_eq!(
                m.accept_reply(
                    &token,
                    FixtureReply::Normal {
                        output: values,
                        provenance: "test reply"
                    }
                ),
                Err(FixtureError::Capacity),
                "case {case}"
            );
            assert_eq!(m.status(), FixtureStatus::LimitExceeded);
            assert_eq!(m.usage(), before);
            assert!(m.output().is_empty() && m.trace().is_empty());
            assert!(m.next_request().is_none());
        }
        // Slot admission precedes entry validation, even for non-ASCII input.
        let l = FixtureLimits {
            max_output_slots: 0,
            ..FixtureLimits::default()
        };
        let mut m = model(&plan, l);
        let token = m.next_request().unwrap().token();
        assert_eq!(
            m.accept_reply(
                &token,
                FixtureReply::Normal {
                    output: &["é".into()],
                    provenance: "p"
                }
            ),
            Err(FixtureError::Capacity)
        );
        assert_eq!(m.status(), FixtureStatus::LimitExceeded);
        let mut m = model(&plan, FixtureLimits::default());
        m.generation = u64::MAX;
        let token = m.next_request().unwrap().token();
        let before = m.usage();
        assert_eq!(
            m.accept_reply(
                &token,
                FixtureReply::Normal {
                    output: &[],
                    provenance: "p"
                }
            ),
            Err(FixtureError::Capacity)
        );
        assert_eq!(m.status(), FixtureStatus::LimitExceeded);
        assert_eq!(m.generation, u64::MAX);
        assert_eq!(m.usage(), before);
        assert!(m.trace().is_empty());
        let exact = FixtureLimits {
            max_source_bytes: 291546,
            max_tokens: 341,
            max_total_string_bytes: 136,
            max_output_slots: 1,
            max_output_bytes: 6,
            max_scan_entries: 1,
            max_lower_calls: 2,
            max_queries: 1,
            max_trace_events: 1,
            max_steps: 4,
            ..FixtureLimits::default()
        };
        let mut exact_model = model(&plan, exact);
        assert_eq!(
            normal(&mut exact_model, &["Sickle".into()]).unwrap(),
            FixtureStatus::Known(true)
        );
        for case in 0..4 {
            let mut l = FixtureLimits::default();
            match case {
                0 => l.max_source_bytes = 291545,
                1 => l.max_tokens = 340,
                2 => l.max_total_string_bytes = 119,
                _ => l.max_string_bytes = 21,
            };
            let frame = fixture_frame();
            let pending = PendingConfigRequestView { frame: &frame };
            assert!(
                matches!(
                    FixtureWrapperModel::from_pending(
                        &plan,
                        &pending,
                        FixturePolicy::AsciiFullPathReplacement,
                        l,
                        FixtureIdentity {
                            name: "test-fixture",
                            provenance: "synthetic"
                        }
                    ),
                    Err(FixtureError::Capacity)
                ),
                "constructor case {case}"
            );
        }
        let mut bad_frame = fixture_frame();
        bad_frame.path = "wrong".into();
        let pending = PendingConfigRequestView { frame: &bad_frame };
        assert!(matches!(
            FixtureWrapperModel::from_pending(
                &plan,
                &pending,
                FixturePolicy::AsciiFullPathReplacement,
                FixtureLimits::default(),
                FixtureIdentity {
                    name: "test",
                    provenance: "synthetic"
                }
            ),
            Err(FixtureError::Context)
        ));
        let frame = fixture_frame();
        let pending = PendingConfigRequestView { frame: &frame };
        assert!(matches!(
            FixtureWrapperModel::from_pending(
                &plan,
                &pending,
                FixturePolicy::AsciiFullPathReplacement,
                FixtureLimits::default(),
                FixtureIdentity {
                    name: "",
                    provenance: "synthetic"
                }
            ),
            Err(FixtureError::InvalidFixture)
        ));
        let raw = source
            .shared_package()
            .package()
            .stored_member_at(256)
            .unwrap();
        let mut body = raw[51267..52155].to_vec();
        body[0] ^= 1;
        assert!(read_wrapper(&body, &FixtureLimits::default()).is_err());
    }
}
