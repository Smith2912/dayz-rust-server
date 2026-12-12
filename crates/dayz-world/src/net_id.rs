//! Monotonic `u64` `NetId` allocator matching `.423` `NetworkManager` (`0x1408710E0`).

use std::fmt;

/// Unassigned / null `NetworkId` sentinel (`0`).
pub const NULL_NET_ID: NetId = NetId(0);

/// Maximum valid client-replicated `objectId` (`bit 63 == 0` required by `DayZ_x64.exe!0x140A638CF`).
pub const MAX_VALID_OBJECT_ID: u64 = 0x7FFF_FFFF_FFFF_FFFF;

/// Unique 64-bit network object identifier (`wire_type = 21` / `3`, `ULEB128(u64)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct NetId(pub u64);

impl NetId {
    pub const NULL: Self = Self(0);

    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    pub const fn is_valid_client_object_id(self) -> bool {
        self.0 != 0 && self.0 <= MAX_VALID_OBJECT_ID
    }
}

impl fmt::Display for NetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NetId({})", self.0)
    }
}

/// Errors returned by [`NetIdAllocator`] or [`ObjectIdAllocator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetIdError {
    Exhausted,
    InvalidSeed,
}

impl fmt::Display for NetIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exhausted => f.write_str("network ID space exhausted"),
            Self::InvalidSeed => f.write_str("network ID allocator seed must be >= 1"),
        }
    }
}

impl std::error::Error for NetIdError {}

/// Monotonic `u64` `NetId` allocator (`[NetworkManager + 0x160]` at `0x1408710E0`).
/// Never issues `0` (`NetId::NULL`) and never wraps around.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetIdAllocator {
    next_id: Option<u64>,
    enabled: bool,
}

impl Default for NetIdAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl NetIdAllocator {
    pub const fn new() -> Self {
        Self {
            next_id: Some(1),
            enabled: true,
        }
    }

    pub fn with_start(start: u64) -> Result<Self, NetIdError> {
        if start == 0 {
            return Err(NetIdError::InvalidSeed);
        }
        Ok(Self {
            next_id: Some(start),
            enabled: true,
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn peek_next(&self) -> Option<u64> {
        self.next_id
    }

    /// Allocate the next monotonic non-zero `NetId`, or return `None` if allocation is disabled.
    pub fn try_allocate(&mut self) -> Result<Option<NetId>, NetIdError> {
        if !self.enabled {
            return Ok(None);
        }
        let id = self.next_id.ok_or(NetIdError::Exhausted)?;
        self.next_id = id.checked_add(1);
        Ok(Some(NetId(id)))
    }

    /// Allocate the next monotonic non-zero `NetId`, returning `Err(NetIdError::Exhausted)` if
    /// disabled or exhausted.
    pub fn allocate(&mut self) -> Result<NetId, NetIdError> {
        self.try_allocate()?.ok_or(NetIdError::Exhausted)
    }

    /// Assign an ID to an object if its current `NetId` is `0` (`0x1408710E0`).
    pub fn ensure_assigned(&mut self, current: NetId) -> Result<NetId, NetIdError> {
        if !current.is_null() {
            return Ok(current);
        }
        self.allocate()
    }
}

/// Monotonic 32-bit `objectId` allocator used by `NetworkMessageObject` (`(2, 1)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectIdAllocator {
    next_id: Option<u32>,
}

impl Default for ObjectIdAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl ObjectIdAllocator {
    pub const fn new() -> Self {
        Self { next_id: Some(1) }
    }

    pub fn with_start(start: u32) -> Result<Self, NetIdError> {
        if start == 0 {
            return Err(NetIdError::InvalidSeed);
        }
        Ok(Self {
            next_id: Some(start),
        })
    }

    pub fn peek_next(&self) -> Option<u32> {
        self.next_id
    }

    pub fn allocate(&mut self) -> Result<u32, NetIdError> {
        let id = self.next_id.ok_or(NetIdError::Exhausted)?;
        self.next_id = id.checked_add(1);
        Ok(id)
    }
}
