//! Bounded host for the exact cultivation addon's local declared configuration.
//! This is not engine merge, inheritance or native missing-value behavior.
use dayz_config::{
    ConfigPackage, DeclaredValue, QueryError, QueryErrorKind, QueryLimits, SourceKind,
};
use dayz_enforce::plugin_partial::horticulture::{ConfigError, ConfigHost};

#[derive(Debug)]
pub enum HostError {
    WrongPackage,
    InvalidLimits,
    InvalidPath,
    InvalidUtf8,
    WrongKind,
    ChildIndex,
    Budget,
    Query(QueryError),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HostStats {
    pub calls: usize,
    pub returned_bytes: usize,
}

/// Borrows the actual hash-admitted addon and reports its measured identity.
pub struct DeclaredHorticultureHost<'a> {
    config: &'a ConfigPackage,
    query_limits: QueryLimits,
    max_calls: usize,
    max_returned_bytes: usize,
    stats: HostStats,
    provenance: String,
    last_error: Option<HostError>,
}

impl<'a> DeclaredHorticultureHost<'a> {
    pub fn new(
        config: &'a ConfigPackage,
        query_limits: QueryLimits,
        max_calls: usize,
        max_returned_bytes: usize,
    ) -> Result<Self, HostError> {
        if config.identity().kind != SourceKind::Cultivation {
            return Err(HostError::WrongPackage);
        }
        if max_calls > 1_000_000 || max_returned_bytes > 16 * 1024 * 1024 {
            return Err(HostError::InvalidLimits);
        }
        let hex = |v: &[u8]| v.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let provenance = format!(
            "local-declared-cultivation:pbo={};member={};engine-merge-unproved",
            hex(&config.identity().package_sha256),
            hex(&config.identity().member_sha256)
        );
        Ok(Self {
            config,
            query_limits,
            max_calls,
            max_returned_bytes,
            stats: HostStats::default(),
            provenance,
            last_error: None,
        })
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
    fn path(path: &str) -> Result<Vec<&[u8]>, HostError> {
        if path.is_empty() || path.len() > 4096 {
            return Err(HostError::InvalidPath);
        }
        let parts: Vec<_> = path.as_bytes().split(|b| *b == b' ').take(17).collect();
        if parts.len() > 16
            || parts
                .iter()
                .any(|p| p.is_empty() || p.iter().any(u8::is_ascii_whitespace))
        {
            return Err(HostError::InvalidPath);
        }
        Ok(parts)
    }
    fn owned_text(&mut self, bytes: &[u8]) -> Result<String, HostError> {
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
    fn finish<T>(&mut self, result: Result<T, HostError>) -> Result<T, ConfigError> {
        result.map_err(|error| {
            let kind = match &error {
                HostError::Query(e) if e.kind == QueryErrorKind::NotFoundDeclared => {
                    ConfigError::Missing
                }
                HostError::WrongKind
                | HostError::InvalidPath
                | HostError::InvalidUtf8
                | HostError::ChildIndex => ConfigError::Unsupported,
                _ => ConfigError::Failed,
            };
            self.last_error = Some(error);
            kind
        })
    }
}

impl ConfigHost for DeclaredHorticultureHost<'_> {
    fn provenance(&self) -> &str {
        &self.provenance
    }
    fn children_count(&mut self, path: &str) -> Result<usize, ConfigError> {
        let result = (|| {
            self.begin()?;
            let parts = Self::path(path)?;
            let children = self
                .config
                .compiled_view()
                .children_declared(&parts, self.query_limits)
                .map_err(HostError::Query)?;
            Ok(children.children.len())
        })();
        self.finish(result)
    }
    fn child_name(&mut self, path: &str, index: usize) -> Result<String, ConfigError> {
        let result = (|| {
            self.begin()?;
            let parts = Self::path(path)?;
            let children = self
                .config
                .compiled_view()
                .children_declared(&parts, self.query_limits)
                .map_err(HostError::Query)?;
            let child = children.children.get(index).ok_or(HostError::ChildIndex)?;
            self.owned_text(child.name.bytes)
        })();
        self.finish(result)
    }
    fn text(&mut self, path: &str) -> Result<String, ConfigError> {
        let result = (|| {
            self.begin()?;
            let parts = Self::path(path)?;
            let value = self
                .config
                .compiled_view()
                .query_declared(&parts, self.query_limits)
                .map_err(HostError::Query)?;
            let DeclaredValue::StringBytes(bytes) = value.value.value else {
                return Err(HostError::WrongKind);
            };
            self.owned_text(bytes)
        })();
        self.finish(result)
    }
}
