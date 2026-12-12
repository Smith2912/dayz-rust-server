//! Explicit two-package local declaration policy, not a native config merge.
use crate::{
    ConfigPackage, DeclaredChild, DeclaredChildKind, DeclaredChildren, DeclaredValue, LocatedValue,
    QueryError, QueryErrorKind, QueryLimits, QueryStats, SourceKind,
};
use std::mem::size_of;

/// Limits for one public profile operation. Each operation starts a fresh
/// budget; callers must independently bound total operations and retained data.
#[derive(Debug, Clone, Copy)]
pub struct ProfileLimits {
    pub max_depth: usize,
    pub max_queries: usize,
    pub max_entries: usize,
    pub max_array_elements: usize,
    pub max_scan_bytes: usize,
    /// Conservative cumulative logical query and result metadata charge.
    pub max_memory_bytes: usize,
    pub max_children: usize,
    pub query: QueryLimits,
}
impl Default for ProfileLimits {
    fn default() -> Self {
        Self {
            max_depth: 32,
            max_queries: 128,
            max_entries: 65536,
            max_array_elements: 65536,
            max_scan_bytes: 8 * 1024 * 1024,
            max_memory_bytes: 8 * 1024 * 1024,
            max_children: 4096,
            query: QueryLimits::default(),
        }
    }
}
#[derive(Debug)]
pub enum ProfileError {
    WrongSource,
    Missing,
    WrongKind,
    InvalidPath,
    Cycle,
    Resource,
    Allocation,
    Query(QueryError),
}
#[derive(Debug, Clone)]
pub struct ClassWitness<'a> {
    pub source: SourceKind,
    pub declaration: LocatedValue<'a>,
    /// Characters-package external record resolved by the explicit Dz rule.
    pub external_binding: Option<DeclaredChild<'a>>,
}
#[derive(Debug)]
pub struct ProfileChild<'a> {
    pub source: SourceKind,
    pub defining_class: &'a [u8],
    pub child: DeclaredChild<'a>,
}
#[derive(Debug)]
pub struct InheritedValue<'a> {
    pub source: SourceKind,
    pub defining_class: &'a [u8],
    pub value: LocatedValue<'a>,
}
#[derive(Debug)]
pub struct NestedChildren<'a> {
    pub source: SourceKind,
    pub defining_class: &'a [u8],
    pub children: DeclaredChildren<'a>,
}
/// Borrowed package owners must outlive the profile and its returned witnesses.
pub struct DeclaredProfile<'a> {
    characters: &'a ConfigPackage,
    dz: &'a ConfigPackage,
    limits: ProfileLimits,
}
struct Budget {
    limits: ProfileLimits,
    queries: usize,
    entries: usize,
    array_elements: usize,
    scan: usize,
    memory: usize,
}
impl Budget {
    fn new(limits: ProfileLimits) -> Result<Self, ProfileError> {
        if [
            limits.max_depth,
            limits.max_queries,
            limits.max_entries,
            limits.max_array_elements,
            limits.max_scan_bytes,
            limits.max_memory_bytes,
            limits.max_children,
        ]
        .contains(&0)
        {
            return Err(ProfileError::Resource);
        }
        Ok(Self {
            limits,
            queries: 0,
            entries: 0,
            array_elements: 0,
            scan: 0,
            memory: 0,
        })
    }
    fn add(value: &mut usize, n: usize, limit: usize) -> Result<(), ProfileError> {
        *value = value.checked_add(n).ok_or(ProfileError::Resource)?;
        if *value > limit {
            return Err(ProfileError::Resource);
        }
        Ok(())
    }
    fn call(&mut self) -> Result<(), ProfileError> {
        Self::add(&mut self.queries, 1, self.limits.max_queries)
    }
    fn record(&mut self, stats: QueryStats) -> Result<(), ProfileError> {
        Self::add(&mut self.entries, stats.entries, self.limits.max_entries)?;
        Self::add(
            &mut self.array_elements,
            stats.array_elements,
            self.limits.max_array_elements,
        )?;
        Self::add(&mut self.scan, stats.scan_bytes, self.limits.max_scan_bytes)?;
        Self::add(
            &mut self.memory,
            stats.charged_bytes,
            self.limits.max_memory_bytes,
        )
    }
    fn result<T>(
        &mut self,
        result: Result<T, QueryError>,
        stats: impl FnOnce(&T) -> QueryStats,
    ) -> Result<T, ProfileError> {
        match result {
            Ok(v) => {
                self.record(stats(&v))?;
                Ok(v)
            }
            Err(e) => {
                self.record(e.stats)?;
                if e.kind == QueryErrorKind::Resource {
                    Err(ProfileError::Resource)
                } else {
                    Err(ProfileError::Query(e))
                }
            }
        }
    }
    fn query_limits(&self) -> Result<QueryLimits, ProfileError> {
        let mut q = self.limits.query;
        q.max_total_entries = q.max_total_entries.min(
            self.limits
                .max_entries
                .checked_sub(self.entries)
                .ok_or(ProfileError::Resource)?,
        );
        q.max_array_elements = q.max_array_elements.min(
            self.limits
                .max_array_elements
                .checked_sub(self.array_elements)
                .ok_or(ProfileError::Resource)?,
        );
        q.max_scan_bytes = q.max_scan_bytes.min(
            self.limits
                .max_scan_bytes
                .checked_sub(self.scan)
                .ok_or(ProfileError::Resource)?,
        );
        q.max_memory_bytes = q.max_memory_bytes.min(
            self.limits
                .max_memory_bytes
                .checked_sub(self.memory)
                .ok_or(ProfileError::Resource)?,
        );
        if [
            q.max_total_entries,
            q.max_array_elements,
            q.max_scan_bytes,
            q.max_memory_bytes,
        ]
        .contains(&0)
        {
            return Err(ProfileError::Resource);
        }
        Ok(q)
    }
    fn reserve<T>(&mut self, vec: &mut Vec<T>, n: usize) -> Result<(), ProfileError> {
        let bytes = n
            .checked_mul(size_of::<T>())
            .ok_or(ProfileError::Resource)?;
        let previous = vec
            .capacity()
            .checked_mul(size_of::<T>())
            .ok_or(ProfileError::Resource)?;
        let desired = vec.len().checked_add(n).ok_or(ProfileError::Resource)?;
        if desired > vec.capacity() {
            if self
                .memory
                .checked_add(bytes)
                .ok_or(ProfileError::Resource)?
                > self.limits.max_memory_bytes
            {
                return Err(ProfileError::Resource);
            }
            vec.try_reserve_exact(n)
                .map_err(|_| ProfileError::Allocation)?;
            let actual = vec
                .capacity()
                .checked_mul(size_of::<T>())
                .ok_or(ProfileError::Resource)?;
            Self::add(
                &mut self.memory,
                actual.checked_sub(previous).ok_or(ProfileError::Resource)?,
                self.limits.max_memory_bytes,
            )?;
        }
        Ok(())
    }
    fn compare(&mut self, a: &[u8], b: &[u8]) -> Result<bool, ProfileError> {
        let work = a
            .len()
            .min(b.len())
            .checked_mul(2)
            .and_then(|v| v.checked_add(1))
            .ok_or(ProfileError::Resource)?;
        Self::add(&mut self.scan, work, self.limits.max_scan_bytes)?;
        Ok(a == b)
    }
}
fn reject_seen<'a>(
    names: impl IntoIterator<Item = &'a [u8]>,
    current: &[u8],
    budget: &mut Budget,
) -> Result<(), ProfileError> {
    for previous in names {
        if budget.compare(previous, current)? {
            return Err(ProfileError::Cycle);
        }
    }
    Ok(())
}
fn select_base(name: &[u8], budget: &mut Budget) -> Result<(bool, bool), ProfileError> {
    let vehicles = budget.compare(name, b"AllVehicles")?;
    let base = vehicles || budget.compare(name, b"All")?;
    Ok((vehicles, base))
}
impl<'a> DeclaredProfile<'a> {
    pub fn new(
        characters: &'a ConfigPackage,
        dz: &'a ConfigPackage,
        limits: ProfileLimits,
    ) -> Result<Self, ProfileError> {
        if characters.identity().kind != SourceKind::Characters
            || dz.identity().kind != SourceKind::Dz
        {
            return Err(ProfileError::WrongSource);
        }
        Budget::new(limits)?;
        Ok(Self {
            characters,
            dz,
            limits,
        })
    }
    /// Recover the original admitted package owner for a witness source.
    pub fn package(&self, source: SourceKind) -> Option<&'a ConfigPackage> {
        match source {
            SourceKind::Characters => Some(self.characters),
            SourceKind::Dz => Some(self.dz),
            _ => None,
        }
    }
    fn children(
        &self,
        source: SourceKind,
        path: &[&[u8]],
        budget: &mut Budget,
    ) -> Result<DeclaredChildren<'a>, ProfileError> {
        budget.call()?;
        let pkg = self.package(source).ok_or(ProfileError::WrongSource)?;
        let query_limits = budget.query_limits()?;
        budget.result(
            pkg.compiled_view().children_declared(path, query_limits),
            |v| v.stats,
        )
    }
    fn query(
        &self,
        source: SourceKind,
        path: &[&[u8]],
        budget: &mut Budget,
    ) -> Result<crate::QueryResult<'a>, ProfileError> {
        budget.call()?;
        let pkg = self.package(source).ok_or(ProfileError::WrongSource)?;
        let query_limits = budget.query_limits()?;
        budget.result(
            pkg.compiled_view().query_declared(path, query_limits),
            |v| v.stats,
        )
    }
    /// The original characters root; its forward entry remains external.
    pub fn root(&self) -> Result<DeclaredChildren<'a>, ProfileError> {
        let mut b = Budget::new(self.limits)?;
        let root = self.children(SourceKind::Characters, &[b"CfgVehicles"], &mut b)?;
        if root.children.len() > self.limits.max_children {
            return Err(ProfileError::Resource);
        }
        Ok(root)
    }
    fn chain(&self, name: &[u8], b: &mut Budget) -> Result<Vec<ClassWitness<'a>>, ProfileError> {
        let root = self.children(SourceKind::Characters, &[b"CfgVehicles"], b)?;
        let mut current = name;
        let mut chain: Vec<ClassWitness<'a>> = Vec::new();
        loop {
            if chain.len() >= b.limits.max_depth {
                return Err(ProfileError::Resource);
            }
            reject_seen(chain.iter().map(|v| v.declaration.name.bytes), current, b)?;
            let (is_vehicles, is_base) = select_base(current, b)?;
            let source = if is_base {
                SourceKind::Dz
            } else {
                let mut found = None;
                for child in &root.children {
                    if b.compare(child.name.bytes, current)? {
                        found = Some(child.kind);
                        break;
                    }
                }
                match found {
                    Some(DeclaredChildKind::Class) => SourceKind::Characters,
                    Some(_) => return Err(ProfileError::WrongKind),
                    None => return Err(ProfileError::Missing),
                }
            };
            let mut external_binding = None;
            if is_vehicles {
                for child in &root.children {
                    if b.compare(child.name.bytes, current)? {
                        external_binding = Some(child.clone());
                        break;
                    }
                }
                if external_binding.as_ref().map(|c| c.kind)
                    != Some(DeclaredChildKind::ExternalClass)
                {
                    return Err(ProfileError::WrongKind);
                }
            }
            let result = self.query(source, &[b"CfgVehicles", current], b)?;
            let parent = match &result.value.value {
                DeclaredValue::ClassRef(class) => class.inheritance.bytes,
                _ => return Err(ProfileError::WrongKind),
            };
            b.reserve(&mut chain, 1)?;
            chain.push(ClassWitness {
                source,
                declaration: result.value,
                external_binding,
            });
            if parent.is_empty() {
                break;
            }
            current = parent;
        }
        Ok(chain)
    }
    pub fn ancestry(&self, name: &[u8]) -> Result<Vec<ClassWitness<'a>>, ProfileError> {
        let mut b = Budget::new(self.limits)?;
        self.chain(name, &mut b)
    }
    /// Child-local order, then unshadowed direct declarations from each ancestor.
    pub fn children_inherited(&self, name: &[u8]) -> Result<Vec<ProfileChild<'a>>, ProfileError> {
        let mut b = Budget::new(self.limits)?;
        let chain = self.chain(name, &mut b)?;
        let mut output: Vec<ProfileChild<'a>> = Vec::new();
        for witness in &chain {
            let class = witness.declaration.name.bytes;
            let children = self.children(witness.source, &[b"CfgVehicles", class], &mut b)?;
            for child in children.children {
                let mut shadowed = false;
                for old in &output {
                    if b.compare(old.child.name.bytes, child.name.bytes)? {
                        shadowed = true;
                        break;
                    }
                }
                if !shadowed {
                    if output.len() >= b.limits.max_children {
                        return Err(ProfileError::Resource);
                    }
                    b.reserve(&mut output, 1)?;
                    output.push(ProfileChild {
                        source: witness.source,
                        defining_class: class,
                        child,
                    });
                }
            }
        }
        Ok(output)
    }
    /// First local declaration along the witnessed child-to-parent chain.
    pub fn lookup_inherited(
        &self,
        name: &[u8],
        field: &[u8],
    ) -> Result<InheritedValue<'a>, ProfileError> {
        let mut b = Budget::new(self.limits)?;
        self.lookup_with_budget(name, field, &mut b)
    }
    fn lookup_with_budget(
        &self,
        name: &[u8],
        field: &[u8],
        b: &mut Budget,
    ) -> Result<InheritedValue<'a>, ProfileError> {
        let chain = self.chain(name, b)?;
        for witness in &chain {
            let class = witness.declaration.name.bytes;
            match self.query(witness.source, &[b"CfgVehicles", class, field], b) {
                Ok(found) => {
                    return Ok(InheritedValue {
                        source: witness.source,
                        defining_class: class,
                        value: found.value,
                    });
                }
                Err(ProfileError::Query(e)) if e.kind == QueryErrorKind::NotFoundDeclared => {}
                Err(e) => return Err(e),
            }
        }
        Err(ProfileError::Missing)
    }
    /// Resolve the first suffix component through ancestry, then query the
    /// entire remaining nested path in its defining package (no deep merge).
    pub fn query_nested(
        &self,
        name: &[u8],
        suffix: &[&[u8]],
    ) -> Result<InheritedValue<'a>, ProfileError> {
        let mut budget = Budget::new(self.limits)?;
        let first = suffix.first().ok_or(ProfileError::InvalidPath)?;
        let found = self.lookup_with_budget(name, first, &mut budget)?;
        if suffix.len() == 1 {
            return Ok(found);
        }
        if !matches!(found.value.value, DeclaredValue::ClassRef(_)) {
            return Err(ProfileError::WrongKind);
        }
        let mut path: Vec<&[u8]> = Vec::new();
        budget.reserve(
            &mut path,
            suffix.len().checked_add(2).ok_or(ProfileError::Resource)?,
        )?;
        path.push(b"CfgVehicles");
        path.push(found.defining_class);
        path.extend_from_slice(suffix);
        let result = self.query(found.source, &path, &mut budget)?;
        Ok(InheritedValue {
            source: found.source,
            defining_class: found.defining_class,
            value: result.value,
        })
    }
    /// Enumerate a nonempty nested suffix in the package defining its first
    /// component. Use children_inherited for the class itself.
    pub fn children_nested(
        &self,
        name: &[u8],
        suffix: &[&[u8]],
    ) -> Result<NestedChildren<'a>, ProfileError> {
        let mut budget = Budget::new(self.limits)?;
        let first = suffix.first().ok_or(ProfileError::InvalidPath)?;
        let found = self.lookup_with_budget(name, first, &mut budget)?;
        if !matches!(found.value.value, DeclaredValue::ClassRef(_)) {
            return Err(ProfileError::WrongKind);
        }
        let mut path: Vec<&[u8]> = Vec::new();
        budget.reserve(
            &mut path,
            suffix.len().checked_add(2).ok_or(ProfileError::Resource)?,
        )?;
        path.push(b"CfgVehicles");
        path.push(found.defining_class);
        path.extend_from_slice(suffix);
        let children = self.children(found.source, &path, &mut budget)?;
        if children.children.len() > self.limits.max_children {
            return Err(ProfileError::Resource);
        }
        Ok(NestedChildren {
            source: found.source,
            defining_class: found.defining_class,
            children,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cycle_detection_is_exact_and_budgeted() {
        let mut budget = Budget::new(ProfileLimits::default()).unwrap();
        assert!(matches!(
            reject_seen([b"A".as_slice(), b"B".as_slice()], b"A", &mut budget),
            Err(ProfileError::Cycle)
        ));
        assert!(reject_seen([b"A".as_slice()], b"a", &mut budget).is_ok());
        let mut budget = Budget::new(ProfileLimits {
            max_scan_bytes: 1,
            ..ProfileLimits::default()
        })
        .unwrap();
        assert!(matches!(
            reject_seen([b"A".as_slice()], b"A", &mut budget),
            Err(ProfileError::Resource)
        ));
    }
    #[test]
    fn fixed_base_name_requires_its_exact_scan_charge() {
        let mut too_tight = Budget::new(ProfileLimits {
            max_scan_bytes: 22,
            ..ProfileLimits::default()
        })
        .unwrap();
        assert!(matches!(
            select_base(b"AllVehicles", &mut too_tight),
            Err(ProfileError::Resource)
        ));
        let mut exact = Budget::new(ProfileLimits {
            max_scan_bytes: 23,
            ..ProfileLimits::default()
        })
        .unwrap();
        assert_eq!(
            select_base(b"AllVehicles", &mut exact).unwrap(),
            (true, true)
        );
        assert_eq!(exact.scan, 23);
        let mut all = Budget::new(ProfileLimits {
            max_scan_bytes: 14,
            ..ProfileLimits::default()
        })
        .unwrap();
        assert_eq!(select_base(b"All", &mut all).unwrap(), (false, true));
        assert_eq!(all.scan, 14);
    }
}
