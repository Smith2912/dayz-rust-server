//! Bounded iterative table navigation. No converter/expected-value input.
//!
//! Logical memory is BOOKKEEPING_BYTES plus actual capacities of visited tables,
//! entry rows, sorted indices, transient merge scratch and string-array metadata.
//! Table storage is released between path components; a selected array moves into
//! the result without cloning. Peak admitted live bytes are reported. Source,
//! allocator/reallocation overhead and actual compiled stack/RSS are separate.
//!
//! Scan/work bytes include decoder bytes, a metadata unit per name/overlap
//! comparison, both compared prefix-byte reads, index read/write bytes, index
//! initialization/swaps and the bounded selected-entry metadata move. No string
//! content comparison or merge work bypasses admission. String limits include NUL.
//! Noncanonical two-byte counts are rejected by this strict measured profile;
//! this policy is not native malformed-input compatibility evidence.
use super::*;
use std::{cmp::Ordering, mem::size_of};
type Result<T> = std::result::Result<T, QueryError>;
enum EntryValue<'s> {
    ClassOffset(usize),
    ExternalClass,
    String(&'s [u8]),
    Float(u32),
    Int(i32),
    Array(Vec<LocatedString<'s>>),
    ScalarArray(Vec<LocatedArrayElement<'s>>),
}
struct Entry<'s> {
    name: LocatedString<'s>,
    value: EntryValue<'s>,
    span: Range<usize>,
    payload: Range<usize>,
}
impl Entry<'_> {
    fn dynamic_bytes(&self) -> usize {
        match &self.value {
            EntryValue::Array(v) => v.capacity() * size_of::<LocatedString<'_>>(),
            EntryValue::ScalarArray(v) => v.capacity() * size_of::<LocatedArrayElement<'_>>(),
            _ => 0,
        }
    }
}
struct Table<'s> {
    class: DeclaredClass<'s>,
    entries: Vec<Entry<'s>>,
    sorted: Vec<usize>,
    owned_bytes: usize,
}
struct State<'s> {
    view: CompiledConfig<'s>,
    limits: QueryLimits,
    stats: QueryStats,
    live_bytes: usize,
    visited: Vec<DeclaredClass<'s>>,
}
// Logical upper bound for simultaneous query-owned metadata headers/temporaries.
// Actual Rust stack frames, input/Package storage and allocator overhead excluded.
const BOOKKEEPING_BYTES: usize = size_of::<State<'_>>()
    + size_of::<Table<'_>>()
    + size_of::<QueryResult<'_>>()
    + 2 * size_of::<Entry<'_>>()
    + size_of::<QueryError>();
impl<'s> State<'s> {
    fn error(&self, kind: QueryErrorKind, span: Range<usize>, message: &'static str) -> QueryError {
        QueryError {
            kind,
            span,
            message,
            stats: self.stats,
        }
    }
    fn resource(&self, span: Range<usize>, message: &'static str) -> QueryError {
        self.error(QueryErrorKind::Resource, span, message)
    }
    fn scan(&mut self, n: usize, span: Range<usize>) -> Result<()> {
        let total = self
            .stats
            .scan_bytes
            .checked_add(n)
            .ok_or_else(|| self.resource(span.clone(), "scan arithmetic overflow"))?;
        if total > self.limits.max_scan_bytes {
            return Err(self.resource(span, "query scan/work budget"));
        }
        self.stats.scan_bytes = total;
        Ok(())
    }
    fn admit_memory(&self, n: usize, span: Range<usize>) -> Result<usize> {
        let total = self
            .live_bytes
            .checked_add(n)
            .ok_or_else(|| self.resource(span.clone(), "memory arithmetic overflow"))?;
        if total > self.limits.max_memory_bytes {
            return Err(self.resource(span, "logical query memory budget"));
        }
        Ok(total)
    }
    fn add_memory(&mut self, n: usize, span: Range<usize>) -> Result<()> {
        let total = self.admit_memory(n, span)?;
        self.live_bytes = total;
        self.stats.charged_bytes = self.stats.charged_bytes.max(total);
        Ok(())
    }
    fn vector<T>(&mut self, count: usize, span: Range<usize>) -> Result<Vec<T>> {
        let requested = count
            .checked_mul(size_of::<T>())
            .ok_or_else(|| self.resource(span.clone(), "allocation size overflow"))?;
        self.admit_memory(requested, span.clone())?;
        let mut v = Vec::new();
        v.try_reserve_exact(count).map_err(|_| {
            self.error(
                QueryErrorKind::Allocation,
                span.clone(),
                "bounded metadata allocation failed",
            )
        })?;
        let actual = v
            .capacity()
            .checked_mul(size_of::<T>())
            .ok_or_else(|| self.resource(span.clone(), "actual capacity overflow"))?;
        self.add_memory(actual, span)?;
        Ok(v)
    }
    fn raw(&mut self, pos: &mut usize, n: usize) -> Result<&'s [u8]> {
        let start = *pos;
        let end = start
            .checked_add(n)
            .ok_or_else(|| self.resource(start..start, "read range overflow"))?;
        let fence = self.view.identity.enum_region.start;
        if end > fence || end > self.view.bytes.len() {
            return Err(self.error(
                QueryErrorKind::Truncated,
                start..end.min(fence),
                "required encoded bytes missing",
            ));
        }
        self.scan(n, start..end)?;
        *pos = end;
        Ok(&self.view.bytes[start..end])
    }
    fn byte(&mut self, pos: &mut usize) -> Result<u8> {
        Ok(self.raw(pos, 1)?[0])
    }
    fn string(&mut self, pos: &mut usize) -> Result<LocatedString<'s>> {
        let start = *pos;
        loop {
            if *pos >= self.view.identity.enum_region.start {
                return Err(self.error(
                    if *pos == start {
                        QueryErrorKind::Truncated
                    } else {
                        QueryErrorKind::Unterminated
                    },
                    start..*pos,
                    "NUL-terminated bytes missing",
                ));
            }
            if *pos - start >= self.limits.max_string_bytes {
                return Err(self.resource(start..*pos, "encoded string byte limit including NUL"));
            }
            if self.byte(pos)? == 0 {
                return Ok(LocatedString {
                    bytes: &self.view.bytes[start..*pos - 1],
                    encoded_span: start..*pos,
                });
            }
        }
    }
    fn count(&mut self, pos: &mut usize) -> Result<(usize, Range<usize>)> {
        let start = *pos;
        let first = self.byte(pos)?;
        if first & 128 == 0 {
            return Ok((first as usize, start..*pos));
        }
        let second = self.byte(pos)?;
        if second & 128 != 0 {
            self.byte(pos)?;
            return Err(self.error(
                QueryErrorKind::Unsupported,
                start..*pos,
                "count requires unsupported third byte",
            ));
        }
        if second == 0 {
            return Err(self.error(
                QueryErrorKind::MalformedCount,
                start..*pos,
                "noncanonical two-byte count",
            ));
        }
        Ok((
            ((first & 127) as usize) | ((second as usize) << 7),
            start..*pos,
        ))
    }
    fn compare(&mut self, left: &[u8], right: &[u8], span: Range<usize>) -> Result<Ordering> {
        // One bounded metadata comparison unit, plus both content-byte reads.
        self.scan(1, span.clone())?;
        for i in 0..left.len().min(right.len()) {
            self.scan(2, span.clone())?;
            let order = left[i].cmp(&right[i]);
            if order != Ordering::Equal {
                return Ok(order);
            }
        }
        Ok(left.len().cmp(&right.len()))
    }
    fn offset(&self, value: usize, span: Range<usize>) -> Result<()> {
        if value < 16 || value >= self.view.identity.enum_region.start {
            Err(self.error(
                QueryErrorKind::OffsetRange,
                span,
                "class offset outside measured data region",
            ))
        } else {
            Ok(())
        }
    }
    fn entry(&mut self, pos: &mut usize) -> Result<Entry<'s>> {
        let start = *pos;
        let tag = self.byte(pos)?;
        self.stats.entries = self
            .stats
            .entries
            .checked_add(1)
            .ok_or_else(|| self.resource(start..*pos, "entry counter overflow"))?;
        let subtype = if tag == 1 {
            let at = *pos;
            let sub = self.byte(pos)?;
            if sub > 2 {
                return Err(self.error(
                    QueryErrorKind::Unsupported,
                    at..*pos,
                    "unsupported scalar subtype",
                ));
            }
            Some(sub)
        } else {
            None
        };
        if tag > 3 {
            return Err(self.error(
                QueryErrorKind::Unsupported,
                start..start + 1,
                "unsupported entry tag",
            ));
        }
        let name = self.string(pos)?;
        let payload = *pos;
        let value = match (tag, subtype) {
            (0, _) => {
                let raw = self.raw(pos, 4)?;
                let target = u32::from_le_bytes(raw.try_into().expect("four-byte offset")) as usize;
                self.offset(target, payload..*pos)?;
                EntryValue::ClassOffset(target)
            }
            (3, _) => EntryValue::ExternalClass,
            (1, Some(0)) => EntryValue::String(self.string(pos)?.bytes),
            (1, Some(1)) => EntryValue::Float(u32::from_le_bytes(
                self.raw(pos, 4)?.try_into().expect("four-byte float bits"),
            )),
            (1, Some(2)) => EntryValue::Int(i32::from_le_bytes(
                self.raw(pos, 4)?.try_into().expect("four-byte integer"),
            )),
            (2, _) => {
                let (n, count_span) = self.count(pos)?;
                let total = self
                    .stats
                    .array_elements
                    .checked_add(n)
                    .ok_or_else(|| self.resource(count_span.clone(), "array count overflow"))?;
                if total > self.limits.max_array_elements {
                    return Err(self.resource(count_span, "total array element limit"));
                }
                let mut values: Vec<LocatedArrayElement<'s>> = self.vector(n, payload..*pos)?;
                for _ in 0..n {
                    let at = *pos;
                    let tag = self.byte(pos)?;
                    self.stats.array_elements = self
                        .stats
                        .array_elements
                        .checked_add(1)
                        .ok_or_else(|| self.resource(at..*pos, "array counter overflow"))?;
                    let value = match tag {
                        0 => ArrayElementValue::String(self.string(pos)?),
                        1 => ArrayElementValue::F32Bits(u32::from_le_bytes(
                            self.raw(pos, 4)?.try_into().expect("four-byte float bits"),
                        )),
                        2 => ArrayElementValue::I32(i32::from_le_bytes(
                            self.raw(pos, 4)?.try_into().expect("four-byte integer"),
                        )),
                        _ => {
                            return Err(self.error(
                                QueryErrorKind::Unsupported,
                                at..*pos,
                                "unsupported array element tag",
                            ));
                        }
                    };
                    values.push(LocatedArrayElement {
                        value,
                        encoded_span: at..*pos,
                    });
                }
                self.scan(
                    n.checked_mul(size_of::<LocatedArrayElement<'s>>())
                        .ok_or_else(|| {
                            self.resource(payload..*pos, "array inspection work overflow")
                        })?,
                    payload..*pos,
                )?;
                if values
                    .iter()
                    .all(|v| matches!(v.value, ArrayElementValue::String(_)))
                {
                    self.scan(
                        n.checked_mul(
                            size_of::<LocatedArrayElement<'s>>() + size_of::<LocatedString<'s>>(),
                        )
                        .ok_or_else(|| {
                            self.resource(payload..*pos, "array conversion work overflow")
                        })?,
                        payload..*pos,
                    )?;
                    let mut strings = self.vector::<LocatedString<'s>>(n, payload..*pos)?;
                    let allocated = values.capacity() * size_of::<LocatedArrayElement<'s>>();
                    for item in values {
                        if let ArrayElementValue::String(value) = item.value {
                            strings.push(value);
                        }
                    }
                    self.live_bytes = self.live_bytes.checked_sub(allocated).ok_or_else(|| {
                        self.resource(payload..*pos, "array storage accounting underflow")
                    })?;
                    EntryValue::Array(strings)
                } else {
                    EntryValue::ScalarArray(values)
                }
            }
            _ => unreachable!("admitted record tag/subtype"),
        };
        Ok(Entry {
            name,
            value,
            span: start..*pos,
            payload: payload..*pos,
        })
    }
    fn table(&mut self, offset: usize, reference: Range<usize>) -> Result<Table<'s>> {
        self.offset(offset, reference.clone())?;
        for i in 0..self.visited.len() {
            self.scan(1, reference.clone())?;
            let t = &self.visited[i];
            if offset >= t.offset && offset < t.post_table.span.end {
                return Err(self.error(
                    QueryErrorKind::CycleOverlap,
                    reference,
                    "followed class overlaps visited table/post bytes",
                ));
            }
        }
        let mut pos = offset;
        let inheritance = self.string(&mut pos)?;
        let (count, count_span) = self.count(&mut pos)?;
        if count > self.limits.max_table_entries {
            return Err(self.resource(count_span, "per-table entry limit"));
        }
        if self
            .stats
            .entries
            .checked_add(count)
            .is_none_or(|n| n > self.limits.max_total_entries)
        {
            return Err(self.resource(count_span, "total visited entry limit"));
        }
        let mut entries: Vec<Entry<'s>> = self.vector(count, offset..pos)?;
        let mut sorted: Vec<usize> = self.vector(count, offset..pos)?;
        let mut owned_bytes =
            entries.capacity() * size_of::<Entry<'s>>() + sorted.capacity() * size_of::<usize>();
        for _ in 0..count {
            let entry = self.entry(&mut pos)?;
            owned_bytes = owned_bytes
                .checked_add(entry.dynamic_bytes())
                .ok_or_else(|| {
                    self.resource(entry.span.clone(), "table allocation accounting overflow")
                })?;
            entries.push(entry);
        }
        // Fallible bottom-up merge sort: source comparisons and metadata moves are
        // budgeted, with O(n log n) work instead of uncharged quadratic comparisons.
        let scratch_bytes = count
            .checked_mul(size_of::<usize>())
            .ok_or_else(|| self.resource(offset..pos, "sort size overflow"))?;
        let mut scratch: Vec<usize> = self.vector(count, offset..pos)?;
        self.scan(
            scratch_bytes
                .checked_mul(2)
                .ok_or_else(|| self.resource(offset..pos, "index initialization overflow"))?,
            offset..pos,
        )?;
        sorted.extend(0..count);
        scratch.resize(count, 0);
        let mut width = 1usize;
        while width < count {
            let mut base = 0;
            while base < count {
                let middle = base.saturating_add(width).min(count);
                let end = middle.saturating_add(width).min(count);
                let (mut left, mut right, mut out) = (base, middle, base);
                while left < middle && right < end {
                    self.scan(2 * size_of::<usize>(), offset..pos)?;
                    let li = sorted[left];
                    let ri = sorted[right];
                    let l = &entries[li].name;
                    let r = &entries[ri].name;
                    let order = self.compare(l.bytes, r.bytes, r.encoded_span.clone())?;
                    if order == Ordering::Equal {
                        return Err(self.error(
                            QueryErrorKind::Duplicate,
                            entries[ri].span.clone(),
                            "duplicate local name",
                        ));
                    }
                    self.scan(size_of::<usize>(), offset..pos)?;
                    if order == Ordering::Less {
                        scratch[out] = li;
                        left += 1;
                    } else {
                        scratch[out] = ri;
                        right += 1;
                    }
                    out += 1;
                }
                while left < middle {
                    self.scan(2 * size_of::<usize>(), offset..pos)?;
                    scratch[out] = sorted[left];
                    out += 1;
                    left += 1;
                }
                while right < end {
                    self.scan(2 * size_of::<usize>(), offset..pos)?;
                    scratch[out] = sorted[right];
                    out += 1;
                    right += 1;
                }
                base = end;
            }
            self.scan(2 * size_of::<Vec<usize>>(), offset..pos)?;
            std::mem::swap(&mut sorted, &mut scratch);
            width = width
                .checked_mul(2)
                .ok_or_else(|| self.resource(offset..pos, "merge width overflow"))?;
        }
        self.live_bytes = self
            .live_bytes
            .checked_sub(scratch.capacity() * size_of::<usize>())
            .ok_or_else(|| self.resource(offset..pos, "sort storage accounting underflow"))?;
        drop(scratch);
        let end = pos;
        let bytes = self
            .raw(&mut pos, 4)?
            .try_into()
            .expect("four opaque bytes");
        for i in 0..self.visited.len() {
            self.scan(1, reference.clone())?;
            let t = &self.visited[i];
            if offset < t.post_table.span.end && t.offset < pos {
                return Err(self.error(
                    QueryErrorKind::CycleOverlap,
                    reference,
                    "followed table extent overlaps visited table/post bytes",
                ));
            }
        }
        let class = DeclaredClass {
            offset,
            entry_count: count,
            table_span: offset..end,
            inheritance,
            post_table: OpaquePostTableBytes4 {
                span: end..pos,
                bytes,
            },
        };
        self.stats.visited_tables = self
            .stats
            .visited_tables
            .checked_add(1)
            .ok_or_else(|| self.resource(offset..end, "table counter overflow"))?;
        self.visited.push(class.clone());
        Ok(Table {
            class,
            entries,
            sorted,
            owned_bytes,
        })
    }
    fn select(&mut self, table: &mut Table<'s>, name: &[u8]) -> Result<Entry<'s>> {
        let mut lo = 0;
        let mut hi = table.sorted.len();
        while lo < hi {
            self.scan(size_of::<usize>(), table.class.table_span.clone())?;
            let mid = lo + (hi - lo) / 2;
            let index = table.sorted[mid];
            let entry = &table.entries[index];
            match self.compare(entry.name.bytes, name, entry.name.encoded_span.clone())? {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => {
                    self.scan(2 * size_of::<Entry<'s>>(), entry.span.clone())?;
                    let selected = table.entries.swap_remove(index);
                    table.owned_bytes = table
                        .owned_bytes
                        .checked_sub(selected.dynamic_bytes())
                        .ok_or_else(|| {
                            self.resource(
                                selected.span.clone(),
                                "selected allocation accounting underflow",
                            )
                        })?;
                    return Ok(selected);
                }
            }
        }
        Err(self.error(
            QueryErrorKind::NotFoundDeclared,
            table.class.table_span.clone(),
            "name absent from validated local declarations",
        ))
    }
    fn release(&mut self, table: Table<'s>) -> Result<()> {
        self.live_bytes = self
            .live_bytes
            .checked_sub(table.owned_bytes)
            .ok_or_else(|| {
                self.resource(
                    table.class.table_span.clone(),
                    "query storage accounting underflow",
                )
            })?;
        drop(table);
        Ok(())
    }
    fn package_span(&self, span: &Range<usize>) -> Result<Range<usize>> {
        let base = self.view.identity.member_span.start;
        let start = base
            .checked_add(span.start)
            .ok_or_else(|| self.resource(span.clone(), "package range overflow"))?;
        let end = base
            .checked_add(span.end)
            .ok_or_else(|| self.resource(span.clone(), "package range overflow"))?;
        Ok(start..end)
    }
    fn result(self, entry: Entry<'s>, class: Option<DeclaredClass<'s>>) -> Result<QueryResult<'s>> {
        let package_record_span = self.package_span(&entry.span)?;
        let package_value_span = self.package_span(&entry.payload)?;
        let value = match entry.value {
            EntryValue::ClassOffset(offset) => {
                DeclaredValue::ClassRef(class.filter(|c| c.offset == offset).ok_or_else(|| {
                    self.error(
                        QueryErrorKind::KindMismatch,
                        entry.payload.clone(),
                        "class result lacks validated target",
                    )
                })?)
            }
            EntryValue::ExternalClass => DeclaredValue::ExternalClass,
            EntryValue::String(v) => DeclaredValue::StringBytes(v),
            EntryValue::Float(v) => DeclaredValue::F32Bits(v),
            EntryValue::Int(v) => DeclaredValue::I32(v),
            EntryValue::Array(v) => DeclaredValue::StringArray(v),
            EntryValue::ScalarArray(v) => DeclaredValue::ScalarArray(v),
        };
        Ok(QueryResult {
            value: LocatedValue {
                name: entry.name,
                value,
                record_span: entry.span,
                value_span: entry.payload,
                package_record_span,
                package_value_span,
            },
            visited_tables: self.visited,
            stats: self.stats,
        })
    }
}
pub(super) fn query<'s>(
    view: CompiledConfig<'s>,
    path: &[&[u8]],
    limits: QueryLimits,
) -> Result<QueryResult<'s>> {
    let limits = limits.bounded();
    let mut state = State {
        view,
        limits,
        stats: QueryStats::default(),
        live_bytes: 0,
        visited: Vec::new(),
    };
    for value in [
        limits.max_path_segments,
        limits.max_segment_bytes,
        limits.max_table_entries,
        limits.max_total_entries,
        limits.max_array_elements,
        limits.max_string_bytes,
        limits.max_scan_bytes,
        limits.max_memory_bytes,
    ] {
        if value == 0 {
            return Err(state.resource(0..0, "zero query ceiling"));
        }
    }
    if path.is_empty()
        || path.len() > limits.max_path_segments
        || path
            .iter()
            .any(|s| s.is_empty() || s.len() > limits.max_segment_bytes)
    {
        return Err(state.error(
            QueryErrorKind::Path,
            0..0,
            "path/segment size outside admitted limits",
        ));
    }
    state.add_memory(BOOKKEEPING_BYTES, 0..0)?;
    // Root plus one potential final ClassRef body, based on actual admitted path,
    // never the caller's maximum. This owns the result's visited-table storage.
    state.visited = state.vector(path.len() + 1, 0..0)?;
    let mut offset = 16;
    let mut reference = 16..16;
    let mut component = 0;
    let mut final_class: Option<Entry<'s>> = None;
    loop {
        let mut table = state.table(offset, reference.clone())?;
        if let Some(entry) = final_class.take() {
            let class = table.class.clone();
            state.release(table)?;
            return state.result(entry, Some(class));
        }
        let selected = state.select(&mut table, path[component])?;
        state.release(table)?;
        if let EntryValue::ClassOffset(target) = &selected.value {
            offset = *target;
            reference = selected.payload.clone();
            component += 1;
            if component == path.len() {
                final_class = Some(selected);
            }
            continue;
        }
        if component + 1 != path.len() {
            return Err(state.error(
                QueryErrorKind::KindMismatch,
                selected.span,
                "cannot descend through a non-class declaration",
            ));
        }
        return state.result(selected, None);
    }
}

pub(super) fn children<'s>(
    view: CompiledConfig<'s>,
    path: &[&[u8]],
    limits: QueryLimits,
) -> Result<DeclaredChildren<'s>> {
    let limits = limits.bounded();
    let mut state = State {
        view,
        limits,
        stats: QueryStats::default(),
        live_bytes: 0,
        visited: Vec::new(),
    };
    for value in [
        limits.max_path_segments,
        limits.max_segment_bytes,
        limits.max_table_entries,
        limits.max_total_entries,
        limits.max_array_elements,
        limits.max_string_bytes,
        limits.max_scan_bytes,
        limits.max_memory_bytes,
    ] {
        if value == 0 {
            return Err(state.resource(0..0, "zero query ceiling"));
        }
    }
    if path.is_empty()
        || path.len() > limits.max_path_segments
        || path
            .iter()
            .any(|s| s.is_empty() || s.len() > limits.max_segment_bytes)
    {
        return Err(state.error(
            QueryErrorKind::Path,
            0..0,
            "path/segment size outside admitted limits",
        ));
    }
    state.add_memory(BOOKKEEPING_BYTES + size_of::<DeclaredChildren<'_>>(), 0..0)?;
    state.visited = state.vector(path.len() + 1, 0..0)?;
    let mut offset = 16;
    let mut reference = 16..16;
    for name in path {
        let mut table = state.table(offset, reference)?;
        let selected = state.select(&mut table, name)?;
        state.release(table)?;
        match selected.value {
            EntryValue::ClassOffset(target) => {
                offset = target;
                reference = selected.payload;
            }
            _ => {
                return Err(state.error(
                    QueryErrorKind::KindMismatch,
                    selected.span,
                    "children require a class declaration",
                ));
            }
        }
    }
    let table = state.table(offset, reference)?;
    let mut children =
        state.vector::<DeclaredChild<'s>>(table.entries.len(), table.class.table_span.clone())?;
    for entry in &table.entries {
        state.scan(size_of::<DeclaredChild<'s>>(), entry.span.clone())?;
        let kind = match entry.value {
            EntryValue::ClassOffset(_) => DeclaredChildKind::Class,
            EntryValue::ExternalClass => DeclaredChildKind::ExternalClass,
            EntryValue::String(_) => DeclaredChildKind::String,
            EntryValue::Float(_) => DeclaredChildKind::Float,
            EntryValue::Int(_) => DeclaredChildKind::Integer,
            EntryValue::Array(_) => DeclaredChildKind::StringArray,
            EntryValue::ScalarArray(_) => DeclaredChildKind::ScalarArray,
        };
        children.push(DeclaredChild {
            name: entry.name.clone(),
            kind,
            record_span: entry.span.clone(),
            package_record_span: state.package_span(&entry.span)?,
        });
    }
    let class = table.class.clone();
    state.release(table)?;
    Ok(DeclaredChildren {
        class,
        children,
        visited_tables: state.visited,
        stats: state.stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Private format/limit tests deliberately bypass public pinned-package admission.
    fn with_body(body: Vec<u8>, f: impl FnOnce(CompiledConfig<'_>)) {
        let fence = 16 + body.len();
        let mut bytes = b"\0raP\0\0\0\0\x08\0\0\0".to_vec();
        bytes.extend((fence as u32).to_le_bytes());
        bytes.extend(body);
        bytes.extend(0u32.to_le_bytes());
        let identity = SourceIdentity {
            kind: SourceKind::Bin,
            package_sha256: [0; 32],
            member_sha256: [0; 32],
            member_index: 0,
            member_name: "synthetic",
            member_span: 1000..1000 + bytes.len(),
            enum_region: fence..bytes.len(),
        };
        f(CompiledConfig {
            bytes: &bytes,
            identity: &identity,
        });
    }
    fn string(name: &[u8], value: &[u8]) -> Vec<u8> {
        let mut b = vec![1, 0];
        b.extend(name);
        b.push(0);
        b.extend(value);
        b.push(0);
        b
    }
    fn class(name: &[u8], offset: u32) -> Vec<u8> {
        let mut b = vec![0];
        b.extend(name);
        b.push(0);
        b.extend(offset.to_le_bytes());
        b
    }
    fn table(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut b = vec![0];
        let n = entries.len();
        if n < 128 {
            b.push(n as u8);
        } else {
            b.extend([(n as u8 & 127) | 128, (n >> 7) as u8]);
        }
        for e in entries {
            b.extend(e);
        }
        b.extend([0xa1, 0xb2, 0xc3, 0xd4]);
        b
    }
    fn error_case(body: Vec<u8>, path: &[&[u8]], kind: QueryErrorKind) {
        with_body(body, |v| {
            let e = v.query_declared(path, QueryLimits::default()).unwrap_err();
            assert_eq!(e.kind, kind, "{e:?}");
            assert!(e.span.start <= e.span.end && e.span.end <= v.identity.enum_region.start);
        });
    }
    #[test]
    fn external_declaration_is_not_an_empty_class() {
        let mut forward = vec![3];
        forward.extend(b"Forward\0");
        with_body(
            table(&[forward.clone(), string(b"after", b"yes")]),
            |view| {
                let forward = view
                    .query_declared(&[b"Forward"], QueryLimits::default())
                    .unwrap();
                assert_eq!(forward.value.value, DeclaredValue::ExternalClass);
                assert_eq!(forward.value.value_span.start, forward.value.value_span.end);
                assert_eq!(
                    view.query_declared(&[b"after"], QueryLimits::default())
                        .unwrap()
                        .value
                        .value,
                    DeclaredValue::StringBytes(b"yes")
                );
                assert_eq!(
                    view.query_declared(&[b"Forward", b"child"], QueryLimits::default())
                        .unwrap_err()
                        .kind,
                    QueryErrorKind::KindMismatch
                );
                assert_eq!(
                    view.children_declared(&[b"Forward"], QueryLimits::default())
                        .unwrap_err()
                        .kind,
                    QueryErrorKind::KindMismatch
                );
            },
        );
        error_case(
            table(&[forward.clone(), forward]),
            &[b"Forward"],
            QueryErrorKind::Duplicate,
        );
        error_case(vec![0, 1, 3, b'x'], &[b"x"], QueryErrorKind::Unterminated);
    }
    #[test]
    fn mixed_scalar_arrays_retain_types_spans_and_reject_nested() {
        let mut array = vec![2, b'a', 0, 3, 0, b'x', 0, 1];
        array.extend(1.25f32.to_bits().to_le_bytes());
        array.push(2);
        array.extend(17i32.to_le_bytes());
        with_body(table(&[array]), |view| {
            let result = view
                .query_declared(&[b"a"], QueryLimits::default())
                .unwrap();
            let DeclaredValue::ScalarArray(values) = result.value.value else {
                panic!("mixed array")
            };
            assert_eq!(
                values[0].value,
                ArrayElementValue::String(LocatedString {
                    bytes: b"x",
                    encoded_span: 23..25
                })
            );
            assert_eq!(
                values[1].value,
                ArrayElementValue::F32Bits(1.25f32.to_bits())
            );
            assert_eq!(values[2].value, ArrayElementValue::I32(17));
            assert_eq!(
                values
                    .iter()
                    .map(|v| v.encoded_span.clone())
                    .collect::<Vec<_>>(),
                vec![22..25, 25..30, 30..35]
            );
            let limit = QueryLimits {
                max_memory_bytes: result.stats.charged_bytes - 1,
                ..QueryLimits::default()
            };
            assert_eq!(
                view.query_declared(&[b"a"], limit).unwrap_err().kind,
                QueryErrorKind::Resource
            );
        });
        error_case(
            table(&[vec![2, b'a', 0, 1, 3]]),
            &[b"a"],
            QueryErrorKind::Unsupported,
        );
        error_case(
            vec![0, 1, 2, b'a', 0, 1, 1, 0],
            &[b"a"],
            QueryErrorKind::Truncated,
        );
    }
    #[test]
    fn declared_children_preserve_order_and_reject_bad_tables_and_limits() {
        let root = table(&[class(b"C", 0)]);
        let target = 16 + root.len();
        let mut body = table(&[class(b"C", target as u32)]);
        body.extend(table(&[string(b"z", b"first"), string(b"a", b"second")]));
        with_body(body, |v| {
            let result = v
                .children_declared(&[b"C"], QueryLimits::default())
                .unwrap();
            assert_eq!(
                result
                    .children
                    .iter()
                    .map(|c| c.name.bytes)
                    .collect::<Vec<_>>(),
                vec![b"z".as_slice(), b"a".as_slice()]
            );
            assert!(
                result
                    .children
                    .iter()
                    .all(|c| c.kind == DeclaredChildKind::String
                        && c.package_record_span.start == 1000 + c.record_span.start)
            );
            let limits = QueryLimits {
                max_memory_bytes: result.stats.charged_bytes - 1,
                ..QueryLimits::default()
            };
            assert_eq!(
                v.children_declared(&[b"C"], limits).unwrap_err().kind,
                QueryErrorKind::Resource
            );
            assert_eq!(
                v.children_declared(&[b"missing"], QueryLimits::default())
                    .unwrap_err()
                    .kind,
                QueryErrorKind::NotFoundDeclared
            );
            assert_eq!(
                v.children_declared(&[b"C", b"z"], QueryLimits::default())
                    .unwrap_err()
                    .kind,
                QueryErrorKind::KindMismatch
            );
        });
        let root = table(&[class(b"C", 0)]);
        let mut body = table(&[class(b"C", (16 + root.len()) as u32)]);
        body.extend(table(&[string(b"x", b"1"), string(b"x", b"2")]));
        with_body(body, |v| {
            assert_eq!(
                v.children_declared(&[b"C"], QueryLimits::default())
                    .unwrap_err()
                    .kind,
                QueryErrorKind::Duplicate
            )
        });
    }
    #[test]
    fn private_truncation_unsupported_and_count_boundaries() {
        for (body, kind) in [
            (vec![0, 0x80], QueryErrorKind::Truncated),
            (vec![0, 0x80, 0], QueryErrorKind::MalformedCount),
            (vec![0, 0x80, 0x80], QueryErrorKind::Truncated),
            (vec![0, 0x80, 0x80, 1], QueryErrorKind::Unsupported),
            (vec![0, 1, 1, 0, b'x', b'y'], QueryErrorKind::Unterminated),
            (
                vec![0, 1, 1, 0, b'x', 0, b'v'],
                QueryErrorKind::Unterminated,
            ),
            (vec![0, 1, 1, 1, b'x', 0, 1, 2], QueryErrorKind::Truncated),
            (vec![0, 1, 1, 2, b'x', 0, 1, 2], QueryErrorKind::Truncated),
            (vec![0, 1, 1, 3], QueryErrorKind::Unsupported),
            (vec![0, 1, 2, b'a', 0, 1], QueryErrorKind::Truncated),
        ] {
            error_case(body, &[b"x"], kind);
        }
        for tag in [3u8, 4] {
            let mut a = vec![2, b'a', 0, 1, tag];
            a.extend([0; 4]);
            error_case(table(&[a]), &[b"a"], QueryErrorKind::Unsupported);
        }
        for tag in [4u8, 5, 255] {
            error_case(table(&[vec![tag]]), &[b"x"], QueryErrorKind::Unsupported);
        }
        with_body(vec![0, 0x80, 0x80, 1], |v| {
            let e = v
                .query_declared(&[b"x"], QueryLimits::default())
                .unwrap_err();
            assert_eq!(e.span, 17..20);
            assert_eq!(e.stats.scan_bytes, 4);
        });
    }
    #[test]
    fn private_complete_table_duplicate_and_followed_offset_validation() {
        error_case(
            table(&[string(b"wanted", b"ok"), vec![99]]),
            &[b"wanted"],
            QueryErrorKind::Unsupported,
        );
        error_case(
            table(&[string(b"a", b"x"), string(b"a", b"y")]),
            &[b"a"],
            QueryErrorKind::Duplicate,
        );
        error_case(
            table(&[
                string(b"wanted", b"ok"),
                string(b"a", b"x"),
                string(b"a", b"y"),
            ]),
            &[b"wanted"],
            QueryErrorKind::Duplicate,
        );
        for target in [0, 15, u32::MAX] {
            error_case(
                table(&[class(b"child", target)]),
                &[b"child"],
                QueryErrorKind::OffsetRange,
            );
        }
        error_case(
            table(&[class(b"child", 16)]),
            &[b"child"],
            QueryErrorKind::CycleOverlap,
        );
        error_case(
            table(&[class(b"child", 17)]),
            &[b"child"],
            QueryErrorKind::CycleOverlap,
        );
        // Unselected offsets are range-checked, not recursively validated. A cycle in
        // an unvisited body is outside the expressly local-query proof boundary.
        with_body(
            table(&[class(b"cycle", 16), string(b"wanted", b"ok")]),
            |v| {
                let r = v
                    .query_declared(&[b"wanted"], QueryLimits::default())
                    .unwrap();
                assert_eq!(r.value.value, DeclaredValue::StringBytes(b"ok"));
                assert_eq!(r.stats.visited_tables, 1);
            },
        );
        let root = table(&[class(b"child", 0)]);
        let target = 16 + root.len();
        let mut body = table(&[class(b"child", target as u32)]);
        body.extend(table(&[]));
        with_body(body, |v| {
            let r = v
                .query_declared(&[b"child"], QueryLimits::default())
                .unwrap();
            assert_eq!(r.stats.visited_tables, 2);
            assert_eq!(r.stats.entries, 1);
            assert_eq!(r.value.value_span.len(), 4);
            let DeclaredValue::ClassRef(c) = r.value.value else {
                panic!("class result")
            };
            assert_eq!(c.offset, target);
            assert_eq!(c.entry_count, 0);
            assert_eq!(c.post_table.bytes, [0xa1, 0xb2, 0xc3, 0xd4]);
        });
    }
    #[test]
    fn private_resource_accounting_unselected_arrays_and_declared_only_semantics() {
        let array = vec![2, b'a', 0, 2, 0, b'x', 0, 0, b'y', 0];
        let body = table(&[array, string(b"wanted", b"ok")]);
        with_body(body, |v| {
            let p: &[&[u8]] = &[b"wanted"];
            let r = v.query_declared(p, QueryLimits::default()).unwrap();
            assert_eq!(r.stats.array_elements, 2);
            let e = v
                .query_declared(
                    p,
                    QueryLimits {
                        max_array_elements: 1,
                        ..QueryLimits::default()
                    },
                )
                .unwrap_err();
            assert_eq!(e.kind, QueryErrorKind::Resource);
            let exact = QueryLimits {
                max_total_entries: 2,
                max_array_elements: 2,
                max_scan_bytes: r.stats.scan_bytes,
                max_memory_bytes: r.stats.charged_bytes,
                ..QueryLimits::default()
            };
            assert_eq!(v.query_declared(p, exact).unwrap(), r);
            for l in [
                QueryLimits {
                    max_scan_bytes: r.stats.scan_bytes - 1,
                    ..exact
                },
                QueryLimits {
                    max_memory_bytes: r.stats.charged_bytes - 1,
                    ..exact
                },
            ] {
                assert_eq!(
                    v.query_declared(p, l).unwrap_err().kind,
                    QueryErrorKind::Resource
                );
            }
            assert_eq!(
                v.query_declared(&[b"WANTED"], QueryLimits::default())
                    .unwrap_err()
                    .kind,
                QueryErrorKind::NotFoundDeclared
            );
            assert_eq!(
                v.query_declared(&[b"wanted", b"child"], QueryLimits::default())
                    .unwrap_err()
                    .kind,
                QueryErrorKind::KindMismatch
            );
        });
        with_body(table(&[string(b"long_name", b"value")]), |v| {
            let e = v
                .query_declared(
                    &[b"long_name"],
                    QueryLimits {
                        max_string_bytes: 3,
                        ..QueryLimits::default()
                    },
                )
                .unwrap_err();
            assert_eq!(e.kind, QueryErrorKind::Resource);
            assert_eq!(e.span, 20..23);
        });
        let mut inherited = b"UnknownParent\0".to_vec();
        let ordinary = table(&[string(b"local", b"false")]);
        inherited.extend(&ordinary[1..]);
        with_body(inherited, |v| {
            let r = v
                .query_declared(&[b"local"], QueryLimits::default())
                .unwrap();
            assert_eq!(r.visited_tables[0].inheritance.bytes, b"UnknownParent");
            assert_eq!(r.value.value, DeclaredValue::StringBytes(b"false"));
            assert_eq!(
                v.query_declared(&[b"inherited"], QueryLimits::default())
                    .unwrap_err()
                    .kind,
                QueryErrorKind::NotFoundDeclared
            );
        });
    }
}
