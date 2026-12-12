//! Pinned, local declared-data profiles for the controlled Lifespan loader.
//! Neither profile represents engine config merging or native ConfigGetFullPath.
use dayz_config::profile::{DeclaredProfile, ProfileError, ProfileLimits};
use dayz_config::{
    ConfigPackage, DeclaredChildKind, DeclaredValue, QueryError, QueryErrorKind, QueryLimits,
    SourceKind,
};
use dayz_enforce::plugin_partial::lifespan::{ConfigHost, HostError as ReadError, ProfileScope};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Every encoded CfgVehicles record, including unresolved external classes.
    CompleteLocalDeclarations,
    /// Exactly the local male base and first encoded concrete male survivor.
    /// This deliberately selected data slice cannot qualify the whole root.
    SelectedMaleSourceSlice,
    /// All 36 character declarations with the explicit Dz AllVehicles/All rule.
    /// Child-local fields precede unshadowed ancestor fields; no native merge.
    CharacterRootWithDzBases,
}

#[derive(Debug, Clone, Copy)]
pub struct ResolvedLimits {
    pub host_calls: usize,
    pub returned_bytes: usize,
    pub cache_bytes: usize,
    pub profile_operations: usize,
    /// Fresh per-operation quotas. Total work is bounded by these quotas
    /// multiplied by profile_operations, not a measured session-wide byte sum.
    pub profile: ProfileLimits,
}
impl Default for ResolvedLimits {
    fn default() -> Self {
        Self {
            host_calls: 8192,
            returned_bytes: 1024 * 1024,
            cache_bytes: 1024 * 1024,
            profile_operations: 512,
            profile: ProfileLimits::default(),
        }
    }
}

#[derive(Debug)]
pub enum HostError {
    WrongPackage,
    InvalidLimits,
    InvalidPath,
    InvalidUtf8,
    WrongKind,
    ChildIndex,
    Budget,
    Allocation,
    SourceProfile,
    UnresolvedAncestry,
    Query(QueryError),
    Profile(ProfileError),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HostStats {
    pub calls: usize,
    pub returned_bytes: usize,
    pub profile_operations: usize,
    pub cached_metadata_bytes: usize,
}

pub struct DeclaredLifespanHost<'a> {
    config: &'a ConfigPackage,
    query_limits: QueryLimits,
    profile: Profile,
    names: Vec<String>,
    provenance: String,
    max_calls: usize,
    max_returned_bytes: usize,
    stats: HostStats,
    last_error: Option<HostError>,
    resolved: Option<DeclaredProfile<'a>>,
    ancestor_names: Vec<Vec<String>>,
    field_names: Vec<Vec<String>>,
    max_profile_operations: usize,
    max_cache_bytes: usize,
}

impl<'a> DeclaredLifespanHost<'a> {
    pub fn new(
        config: &'a ConfigPackage,
        query_limits: QueryLimits,
        profile: Profile,
        max_calls: usize,
        max_returned_bytes: usize,
    ) -> Result<Self, HostError> {
        if profile == Profile::CharacterRootWithDzBases {
            return Err(HostError::SourceProfile);
        }
        if config.identity().kind != SourceKind::Characters {
            return Err(HostError::WrongPackage);
        }
        if max_calls > 1_000_000 || max_returned_bytes > 16 * 1024 * 1024 {
            return Err(HostError::InvalidLimits);
        }
        let root = config
            .compiled_view()
            .children_declared(&[b"CfgVehicles"], query_limits)
            .map_err(HostError::Query)?;
        if root.children.is_empty() || root.children.len() > 4096 {
            return Err(HostError::SourceProfile);
        }
        let mut names = Vec::new();
        for child in &root.children {
            if !matches!(
                child.kind,
                DeclaredChildKind::Class | DeclaredChildKind::ExternalClass
            ) {
                return Err(HostError::WrongKind);
            }
            let name = std::str::from_utf8(child.name.bytes).map_err(|_| HostError::InvalidUtf8)?;
            if name.is_empty() || name.len() > 256 || name.chars().any(char::is_whitespace) {
                return Err(HostError::InvalidPath);
            }
            names.push(name.to_owned());
        }
        if profile == Profile::SelectedMaleSourceSlice {
            let base = root
                .children
                .iter()
                .find(|c| {
                    c.name.bytes == b"SurvivorMale_Base" && c.kind == DeclaredChildKind::Class
                })
                .ok_or(HostError::SourceProfile)?;
            let leaf = root
                .children
                .iter()
                .find(|c| {
                    c.name.bytes.starts_with(b"SurvivorM_") && c.kind == DeclaredChildKind::Class
                })
                .ok_or(HostError::SourceProfile)?;
            names = vec![
                std::str::from_utf8(base.name.bytes)
                    .map_err(|_| HostError::InvalidUtf8)?
                    .to_owned(),
                std::str::from_utf8(leaf.name.bytes)
                    .map_err(|_| HostError::InvalidUtf8)?
                    .to_owned(),
            ];
        }
        let hex = |v: &[u8]| v.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let provenance = format!(
            "characters-local:{profile:?}:pbo={};member={};no-effective-merge-or-native-fullpath",
            hex(&config.identity().package_sha256),
            hex(&config.identity().member_sha256)
        );
        Ok(Self {
            config,
            query_limits,
            profile,
            names,
            provenance,
            max_calls,
            max_returned_bytes,
            stats: HostStats::default(),
            last_error: None,
            resolved: None,
            ancestor_names: Vec::new(),
            field_names: Vec::new(),
            max_profile_operations: 0,
            max_cache_bytes: 0,
        })
    }
    pub fn new_with_dz(
        characters: &'a ConfigPackage,
        dz: &'a ConfigPackage,
        limits: ResolvedLimits,
    ) -> Result<Self, HostError> {
        if limits.cache_bytes > 16 * 1024 * 1024
            || limits.profile_operations == 0
            || limits.profile_operations > 65536
            || limits.profile.max_depth > 64
            || limits.profile.max_queries > 4096
            || limits.profile.max_entries > 1_000_000
            || limits.profile.max_array_elements > 1_000_000
            || limits.profile.max_scan_bytes > 64 * 1024 * 1024
            || limits.profile.max_memory_bytes > 64 * 1024 * 1024
            || limits.profile.max_children > 4096
        {
            return Err(HostError::InvalidLimits);
        }
        let profile =
            DeclaredProfile::new(characters, dz, limits.profile).map_err(HostError::Profile)?;
        let mut host = Self::new(
            characters,
            limits.profile.query,
            Profile::CompleteLocalDeclarations,
            limits.host_calls,
            limits.returned_bytes,
        )?;
        host.profile = Profile::CharacterRootWithDzBases;
        host.resolved = Some(profile);
        host.max_profile_operations = limits.profile_operations;
        host.max_cache_bytes = limits.cache_bytes;
        let outer = host
            .names
            .len()
            .checked_mul(2 * std::mem::size_of::<Vec<String>>())
            .ok_or(HostError::Budget)?;
        if outer > host.max_cache_bytes {
            return Err(HostError::Budget);
        }
        host.ancestor_names
            .try_reserve_exact(host.names.len())
            .map_err(|_| HostError::Allocation)?;
        host.field_names
            .try_reserve_exact(host.names.len())
            .map_err(|_| HostError::Allocation)?;
        let actual_outer = outer_cache_bytes(
            &host.ancestor_names,
            &host.field_names,
            host.max_cache_bytes,
        )?;
        host.stats.cached_metadata_bytes = actual_outer;
        for index in 0..host.names.len() {
            let name = host.names[index].clone();
            let chain = host.profile_run(|p| p.ancestry(name.as_bytes()))?;
            let ancestors =
                host.cache_strings(chain.iter().map(|w| w.declaration.name.bytes).collect())?;
            let fields = host.profile_run(|p| p.children_inherited(name.as_bytes()))?;
            let names = host.cache_strings(fields.iter().map(|f| f.child.name.bytes).collect())?;
            host.ancestor_names.push(ancestors);
            host.field_names.push(names);
        }
        let hex = |v: &[u8]| v.iter().map(|b| format!("{b:02x}")).collect::<String>();
        host.provenance = format!(
            "characters36-with-dz-bases:child-local-first;whole-nested-override;characters={};member={};dz={};member={};not-native-merge-or-fullpath",
            hex(&characters.identity().package_sha256),
            hex(&characters.identity().member_sha256),
            hex(&dz.identity().package_sha256),
            hex(&dz.identity().member_sha256)
        );
        Ok(host)
    }
    fn profile_run<T>(
        &mut self,
        operation: impl FnOnce(&DeclaredProfile<'a>) -> Result<T, ProfileError>,
    ) -> Result<T, HostError> {
        if self.stats.profile_operations >= self.max_profile_operations {
            return Err(HostError::Budget);
        }
        self.stats.profile_operations += 1;
        operation(self.resolved.as_ref().ok_or(HostError::SourceProfile)?)
            .map_err(HostError::Profile)
    }
    fn cache_strings(&mut self, names: Vec<&[u8]>) -> Result<Vec<String>, HostError> {
        if names.len() > 4096 {
            return Err(HostError::Budget);
        }
        let mut bytes = names
            .len()
            .checked_mul(std::mem::size_of::<String>())
            .ok_or(HostError::Budget)?;
        for name in &names {
            let value = std::str::from_utf8(name).map_err(|_| HostError::InvalidUtf8)?;
            if value.is_empty() || value.len() > 256 || value.chars().any(char::is_whitespace) {
                return Err(HostError::InvalidPath);
            }
            bytes = bytes.checked_add(name.len()).ok_or(HostError::Budget)?;
        }
        let total = self
            .stats
            .cached_metadata_bytes
            .checked_add(bytes)
            .ok_or(HostError::Budget)?;
        if total > self.max_cache_bytes {
            return Err(HostError::Budget);
        }
        let output: Vec<String> = names
            .into_iter()
            .map(|name| std::str::from_utf8(name).expect("checked UTF-8").to_owned())
            .collect();
        let actual = output.capacity() * std::mem::size_of::<String>()
            + output.iter().map(String::capacity).sum::<usize>();
        let actual_total = self
            .stats
            .cached_metadata_bytes
            .checked_add(actual)
            .ok_or(HostError::Budget)?;
        if actual_total > self.max_cache_bytes {
            return Err(HostError::Budget);
        }
        self.stats.cached_metadata_bytes = actual_total;
        Ok(output)
    }
    pub fn root_names(&self) -> &[String] {
        &self.names
    }
    pub fn stats(&self) -> HostStats {
        self.stats
    }
    pub fn last_error(&self) -> Option<&HostError> {
        self.last_error.as_ref()
    }
    fn begin(&mut self) -> Result<(), HostError> {
        self.last_error = None;
        if self.stats.calls >= self.max_calls {
            return Err(HostError::Budget);
        }
        self.stats.calls += 1;
        Ok(())
    }
    fn parts<'p>(&self, path: &'p str) -> Result<Vec<&'p [u8]>, HostError> {
        if path.is_empty() || path.len() > 4096 {
            return Err(HostError::InvalidPath);
        }
        let parts: Vec<_> = path.as_bytes().split(|b| *b == b' ').take(17).collect();
        if parts.len() > 16
            || parts
                .iter()
                .any(|p| p.is_empty() || p.iter().any(u8::is_ascii_whitespace))
            || parts[0] != b"CfgVehicles"
        {
            return Err(HostError::InvalidPath);
        }
        if parts.len() > 1 && !self.names.iter().any(|n| n.as_bytes() == parts[1]) {
            return Err(HostError::SourceProfile);
        }
        Ok(parts)
    }
    fn text_owned(&mut self, bytes: &[u8]) -> Result<String, HostError> {
        let value = std::str::from_utf8(bytes).map_err(|_| HostError::InvalidUtf8)?;
        let total = self
            .stats
            .returned_bytes
            .checked_add(bytes.len())
            .ok_or(HostError::Budget)?;
        if total > self.max_returned_bytes {
            return Err(HostError::Budget);
        }
        self.stats.returned_bytes = total;
        Ok(value.to_owned())
    }
    fn finish<T>(&mut self, result: Result<T, HostError>) -> Result<T, ReadError> {
        result.map_err(|error| {
            let kind = match &error {
                HostError::Query(e) if e.kind == QueryErrorKind::NotFoundDeclared => {
                    ReadError::Missing
                }
                HostError::Profile(ProfileError::Missing) => ReadError::Missing,
                HostError::Profile(ProfileError::Query(e))
                    if e.kind == QueryErrorKind::NotFoundDeclared =>
                {
                    ReadError::Missing
                }
                HostError::Profile(ProfileError::Resource | ProfileError::Allocation) => {
                    ReadError::Failed
                }
                HostError::Profile(_) => ReadError::Unsupported,
                HostError::WrongKind
                | HostError::InvalidPath
                | HostError::InvalidUtf8
                | HostError::ChildIndex
                | HostError::SourceProfile
                | HostError::UnresolvedAncestry => ReadError::Unsupported,
                HostError::Query(e)
                    if matches!(
                        e.kind,
                        QueryErrorKind::KindMismatch | QueryErrorKind::Unsupported
                    ) =>
                {
                    ReadError::Unsupported
                }
                _ => ReadError::Failed,
            };
            self.last_error = Some(error);
            kind
        })
    }
}

fn outer_cache_bytes(
    left: &Vec<Vec<String>>,
    right: &Vec<Vec<String>>,
    limit: usize,
) -> Result<usize, HostError> {
    left.capacity()
        .checked_add(right.capacity())
        .and_then(|n| n.checked_mul(std::mem::size_of::<Vec<String>>()))
        .filter(|bytes| *bytes <= limit)
        .ok_or(HostError::Budget)
}

impl ConfigHost for DeclaredLifespanHost<'_> {
    fn provenance(&self) -> &str {
        &self.provenance
    }
    fn scope(&self) -> ProfileScope {
        match self.profile {
            Profile::CompleteLocalDeclarations | Profile::CharacterRootWithDzBases => {
                ProfileScope::CompleteDeclaredRoot
            }
            Profile::SelectedMaleSourceSlice => ProfileScope::SelectedSourceSlice,
        }
    }
    fn children_count(&mut self, path: &str) -> Result<usize, ReadError> {
        let result = (|| {
            self.begin()?;
            let parts = self.parts(path)?;
            if parts.len() == 1 {
                return Ok(self.names.len());
            }
            if self.resolved.is_some() {
                let name = std::str::from_utf8(parts[1]).map_err(|_| HostError::InvalidUtf8)?;
                if parts.len() == 2 {
                    let index = self
                        .names
                        .iter()
                        .position(|n| n == name)
                        .ok_or(HostError::SourceProfile)?;
                    return Ok(self.field_names[index].len());
                }
                return Ok(self
                    .profile_run(|p| p.children_nested(parts[1], &parts[2..]))?
                    .children
                    .children
                    .len());
            }
            Ok(self
                .config
                .compiled_view()
                .children_declared(&parts, self.query_limits)
                .map_err(HostError::Query)?
                .children
                .len())
        })();
        self.finish(result)
    }
    fn child_name(&mut self, path: &str, index: usize) -> Result<String, ReadError> {
        let result = (|| {
            self.begin()?;
            let parts = self.parts(path)?;
            if parts.len() == 1 {
                let name = self.names.get(index).ok_or(HostError::ChildIndex)?.clone();
                return self.text_owned(name.as_bytes());
            }
            if self.resolved.is_some() {
                if parts.len() == 2 {
                    let index_class = self
                        .names
                        .iter()
                        .position(|n| n.as_bytes() == parts[1])
                        .ok_or(HostError::SourceProfile)?;
                    let name = self.field_names[index_class]
                        .get(index)
                        .ok_or(HostError::ChildIndex)?
                        .clone();
                    return self.text_owned(name.as_bytes());
                }
                let children = self.profile_run(|p| p.children_nested(parts[1], &parts[2..]))?;
                return self.text_owned(
                    children
                        .children
                        .children
                        .get(index)
                        .ok_or(HostError::ChildIndex)?
                        .name
                        .bytes,
                );
            }
            let children = self
                .config
                .compiled_view()
                .children_declared(&parts, self.query_limits)
                .map_err(HostError::Query)?;
            let child = children.children.get(index).ok_or(HostError::ChildIndex)?;
            self.text_owned(child.name.bytes)
        })();
        self.finish(result)
    }
    fn is_kind_of(&mut self, name: &str, parent: &str) -> Result<bool, ReadError> {
        let result = (|| {
            self.begin()?;
            if !self.names.iter().any(|n| n == name)
                || !matches!(parent, "SurvivorMale_Base" | "SurvivorFemale_Base")
            {
                return Err(HostError::SourceProfile);
            }
            if self.resolved.is_some() {
                let index = self
                    .names
                    .iter()
                    .position(|n| n == name)
                    .ok_or(HostError::SourceProfile)?;
                return Ok(self.ancestor_names[index]
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(parent)));
            }
            let mut current = name.to_owned();
            let mut seen = Vec::new();
            for _ in 0..32 {
                if current.len() > 256 || seen.contains(&current) {
                    return Err(HostError::UnresolvedAncestry);
                }
                seen.push(current.clone());
                let value = self
                    .config
                    .compiled_view()
                    .query_declared(&[b"CfgVehicles", current.as_bytes()], self.query_limits)
                    .map_err(HostError::Query)?;
                match value.value.value {
                    DeclaredValue::ClassRef(class) => {
                        if current.eq_ignore_ascii_case(parent) {
                            return Ok(true);
                        }
                        if class.inheritance.bytes.is_empty() {
                            return Ok(false);
                        }
                        current = std::str::from_utf8(class.inheritance.bytes)
                            .map_err(|_| HostError::InvalidUtf8)?
                            .to_owned();
                    }
                    DeclaredValue::ExternalClass => return Err(HostError::UnresolvedAncestry),
                    _ => return Err(HostError::WrongKind),
                }
            }
            Err(HostError::UnresolvedAncestry)
        })();
        self.finish(result)
    }
    fn text_array(&mut self, path: &str) -> Result<Vec<String>, ReadError> {
        let result = (|| {
            self.begin()?;
            let parts = self.parts(path)?;
            let value = if self.resolved.is_some() {
                if parts.len() < 3 {
                    return Err(HostError::WrongKind);
                }
                self.profile_run(|p| p.query_nested(parts[1], &parts[2..]))?
                    .value
                    .value
            } else {
                self.config
                    .compiled_view()
                    .query_declared(&parts, self.query_limits)
                    .map_err(HostError::Query)?
                    .value
                    .value
            };
            let DeclaredValue::StringArray(values) = value else {
                return Err(HostError::WrongKind);
            };
            let mut output = Vec::new();
            for value in values {
                output.push(self.text_owned(value.bytes)?);
            }
            Ok(output)
        })();
        self.finish(result)
    }
    fn text(&mut self, path: &str) -> Result<String, ReadError> {
        let result = (|| {
            self.begin()?;
            let parts = self.parts(path)?;
            let value = if self.resolved.is_some() {
                if parts.len() < 3 {
                    return Err(HostError::WrongKind);
                }
                self.profile_run(|p| p.query_nested(parts[1], &parts[2..]))?
                    .value
                    .value
            } else {
                self.config
                    .compiled_view()
                    .query_declared(&parts, self.query_limits)
                    .map_err(HostError::Query)?
                    .value
                    .value
            };
            let DeclaredValue::StringBytes(bytes) = value else {
                return Err(HostError::WrongKind);
            };
            self.text_owned(bytes)
        })();
        self.finish(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_charge_uses_actual_outer_capacity_instead_of_length() {
        let mut ancestors = Vec::with_capacity(8);
        ancestors.push(Vec::new());
        let mut fields = Vec::with_capacity(13);
        fields.push(Vec::new());
        let measured = outer_cache_bytes(&ancestors, &fields, usize::MAX).unwrap();
        let requested_for_two_single_entries = 2 * std::mem::size_of::<Vec<String>>();
        assert!(measured > requested_for_two_single_entries);
        assert_eq!(
            measured,
            (ancestors.capacity() + fields.capacity()) * std::mem::size_of::<Vec<String>>()
        );
        assert_eq!(
            outer_cache_bytes(&ancestors, &fields, measured).unwrap(),
            measured
        );
        assert!(matches!(
            outer_cache_bytes(&ancestors, &fields, measured - 1),
            Err(HostError::Budget)
        ));
    }
}
