//! Explicit Rust-owned, disposable date state; not a native world.
use std::{fmt, sync::Arc};

/// Opaque, process-local identity. It is not a capability or a persistent ID.
///
/// Retaining an ID keeps its allocation alive, preventing a later world from
/// comparing equal through allocator address reuse while that ID exists.
#[derive(Clone)]
pub struct WorldId(Arc<()>);

impl PartialEq for WorldId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for WorldId {}

impl fmt::Debug for WorldId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WorldId(<opaque>)")
    }
}

/// Owner-scoped date observation and opaque revision; not a state capability.
#[derive(Debug, Clone)]
pub struct WorldSnapshot {
    owner: WorldId,
    revision: Arc<()>,
    date: [i32; 5],
}

impl WorldSnapshot {
    /// Copy the observed date.
    pub fn date(&self) -> [i32; 5] {
        self.date
    }

    /// Copy the identity of the owner observed at snapshot time.
    pub fn owner_id(&self) -> WorldId {
        self.owner.clone()
    }
}

/// Rejected commits leave both date and revision unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldCommitError {
    WrongOwner,
    StaleSnapshot,
}

/// One independently owned five-integer date, with no global world registry.
///
/// This type is intentionally not `Clone`. Dropping the owner drops its state;
/// a retained [`WorldId`] can only be compared, never used to access state.
/// Values are stored verbatim: no calendar validation or time advancement is
/// implied. No terrain, physics, CE, save, readiness or native state is created.
#[derive(Debug)]
pub struct DisposableWorld {
    owner: WorldId,
    revision: Arc<()>,
    date: [i32; 5],
}

impl DisposableWorld {
    /// Create a fresh process-local owner with the explicitly supplied date.
    pub fn new(initial_date: [i32; 5]) -> Self {
        Self {
            owner: WorldId(Arc::new(())),
            revision: Arc::new(()),
            date: initial_date,
        }
    }

    /// Copy the five stored integers without interpreting or normalizing them.
    pub fn date(&self) -> [i32; 5] {
        self.date
    }

    /// Replace the five stored integers; exclusive ownership is required.
    pub fn set_date(&mut self, date: [i32; 5]) {
        self.revision = Arc::new(());
        self.date = date;
    }

    /// Copy an opaque identity for equality checks while retaining its lifetime.
    pub fn owner_id(&self) -> WorldId {
        self.owner.clone()
    }

    /// Capture the date and a non-forgeable, owner-scoped revision token.
    pub fn snapshot(&self) -> WorldSnapshot {
        WorldSnapshot {
            owner: self.owner.clone(),
            revision: Arc::clone(&self.revision),
            date: self.date,
        }
    }

    /// Replace the date only if the same owner remains at the observed revision.
    /// Every successful write, including a same-value write, invalidates old
    /// snapshots. The exclusive borrow makes check and replacement one operation.
    pub fn compare_and_apply(
        &mut self,
        snapshot: &WorldSnapshot,
        date: [i32; 5],
    ) -> Result<(), WorldCommitError> {
        if self.owner != snapshot.owner {
            return Err(WorldCommitError::WrongOwner);
        }
        if !Arc::ptr_eq(&self.revision, &snapshot.revision) {
            return Err(WorldCommitError::StaleSnapshot);
        }
        self.set_date(date);
        Ok(())
    }
}
