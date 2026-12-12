//! Explicit profile-zero state before callback selection, under Rust custody.
//! No matched callback, source qword, EVENT5, authentication or wire is supplied.
use super::{manager_windows::ServiceContext, service_windows::ServiceOwner};
use dayz_transport::{
    matched_prefix::{MatchedPrefix, PrefixError, PrefixOutcome},
    packet_materialization::{MaterializeError, PacketBuffer, PacketClock, PacketCreateError},
};
use std::{
    net::SocketAddrV4,
    sync::{Mutex, MutexGuard, TryLockError},
};

/// Required independent Rust custody choice, not native pool membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketReturnPolicy {
    ResetOwnedBuffer,
    Unavailable,
}

pub struct MatchedOwnerConfig {
    pub provider_context: u64,
    pub requested_count: usize,
    pub max_capacity: usize,
    /// Explicit caller observation; the writable image's byte is not a default.
    pub marker_observation: Option<u8>,
    pub return_policy: PacketReturnPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessError {
    Busy,
    Poisoned,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchedPhase {
    Initialized,
    ClockFailed,
    PrefixFailed,
    PacketReturnUnavailable,
    EarlyReturned,
    CallbackSelection,
}
#[derive(Debug, PartialEq, Eq)]
pub enum MatchedOwnerError<E> {
    Access(AccessError),
    InvalidInput,
    Clock(E),
    Prefix(PrefixError),
    PacketReturnUnavailable,
    CallbackSelection,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchedInspectionError {
    Access(AccessError),
    OutputTooSmall { required: usize },
    InvalidSlot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchedInspection {
    pub used: usize,
    pub timestamps: [u64; 2],
    pub phase: MatchedPhase,
    pub bound_context: Option<u64>,
    pub prefix_outcome: Option<PrefixOutcome>,
    pub ring_positions: (i32, i32),
    pub ring: [Option<u32>; 8],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefixSlotObservation {
    pub timestamp: u32,
    pub marker: Option<u8>,
}

struct State<C> {
    packet: PacketBuffer,
    clock: C,
    prefix: MatchedPrefix,
    bound_context: Option<u64>,
    phase: MatchedPhase,
    prefix_outcome: Option<PrefixOutcome>,
}

/// One preallocated packet and owned profile-zero prefix. Mutable operations
/// are serialized; reentrant or concurrent attempts fail Busy rather than wait.
/// The required clock runs under this guard. No application/return callback is
/// invoked, and caller data/context is never treated as authentication.
pub struct MatchedOwner<C: PacketClock> {
    config: MatchedOwnerConfig,
    state: Mutex<State<C>>,
}
impl<C: PacketClock> MatchedOwner<C> {
    pub fn new(
        config: MatchedOwnerConfig,
        prefix: MatchedPrefix,
        clock: C,
    ) -> Result<Self, PacketCreateError> {
        let packet = PacketBuffer::try_new(config.requested_count, config.max_capacity)?;
        Ok(Self {
            config,
            state: Mutex::new(State {
                packet,
                clock,
                prefix,
                bound_context: None,
                phase: MatchedPhase::Initialized,
                prefix_outcome: None,
            }),
        })
    }
    fn guarded(&self) -> Result<MutexGuard<'_, State<C>>, AccessError> {
        self.state.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => AccessError::Busy,
            TryLockError::Poisoned(_) => AccessError::Poisoned,
        })
    }
    /// Inspection writes only a complete used prefix and does not allocate.
    pub fn inspect(&self, output: &mut [u8]) -> Result<MatchedInspection, MatchedInspectionError> {
        let state = self.guarded().map_err(MatchedInspectionError::Access)?;
        let used = state.packet.used();
        if output.len() < used {
            return Err(MatchedInspectionError::OutputTooSmall { required: used });
        }
        output[..used].copy_from_slice(state.packet.bytes());
        Ok(MatchedInspection {
            used,
            timestamps: state.packet.timestamps(),
            phase: state.phase,
            bound_context: state.bound_context,
            prefix_outcome: state.prefix_outcome,
            ring_positions: state.prefix.ring_positions(),
            ring: *state.prefix.ring(),
        })
    }
    pub fn inspect_slot(
        &self,
        index: usize,
    ) -> Result<PrefixSlotObservation, MatchedInspectionError> {
        let state = self.guarded().map_err(MatchedInspectionError::Access)?;
        let timestamp = *state
            .prefix
            .timestamps()
            .get(index)
            .ok_or(MatchedInspectionError::InvalidSlot)?;
        let marker = *state
            .prefix
            .markers()
            .get(index)
            .ok_or(MatchedInspectionError::InvalidSlot)?;
        Ok(PrefixSlotObservation { timestamp, marker })
    }
}
impl<C: PacketClock> ServiceOwner for MatchedOwner<C> {
    type Error = MatchedOwnerError<C::Error>;
    fn consume(
        &self,
        _source: &mut SocketAddrV4,
        bytes: &mut [u8],
        _context: ServiceContext,
    ) -> Result<(), Self::Error> {
        let mut state = self.guarded().map_err(MatchedOwnerError::Access)?;
        if bytes.len() < 24 {
            return Err(MatchedOwnerError::InvalidInput);
        }
        let count = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
        if count < 24 || count > bytes.len() || count > state.packet.capacity() {
            return Err(MatchedOwnerError::InvalidInput);
        }
        state.bound_context = Some(self.config.provider_context);
        state.prefix_outcome = None;
        let State { packet, clock, .. } = &mut *state;
        match packet.materialize(bytes, clock) {
            Ok(()) => {}
            Err(MaterializeError::Clock(error)) => {
                state.phase = MatchedPhase::ClockFailed;
                return Err(MatchedOwnerError::Clock(error));
            }
            Err(MaterializeError::ShortSource | MaterializeError::InvalidDeclaredCount) => {
                return Err(MatchedOwnerError::InvalidInput);
            }
        }
        let input_field = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let copied = state.packet.bytes();
        let packet_field = u32::from_le_bytes(copied[8..12].try_into().unwrap());
        let flags = u16::from_le_bytes([copied[2], copied[3]]);
        let timestamp = state.packet.timestamps()[0] as u32;
        let outcome = match state.prefix.apply(
            input_field,
            packet_field,
            timestamp,
            flags,
            self.config.marker_observation,
        ) {
            Ok(outcome) => outcome,
            Err(error) => {
                state.phase = MatchedPhase::PrefixFailed;
                return Err(MatchedOwnerError::Prefix(error));
            }
        };
        state.prefix_outcome = Some(outcome);
        match outcome {
            PrefixOutcome::ContinueToSelection => {
                state.phase = MatchedPhase::CallbackSelection;
                Err(MatchedOwnerError::CallbackSelection)
            }
            PrefixOutcome::ReturnRequired(_) => match self.config.return_policy {
                PacketReturnPolicy::Unavailable => {
                    state.phase = MatchedPhase::PacketReturnUnavailable;
                    Err(MatchedOwnerError::PacketReturnUnavailable)
                }
                PacketReturnPolicy::ResetOwnedBuffer => {
                    // Real Rust buffer return/reset before unlocking. No native
                    // active-list, destructor or last-reference rule is assumed.
                    state.packet.reset();
                    state.bound_context = None;
                    state.phase = MatchedPhase::EarlyReturned;
                    drop(state);
                    Ok(())
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
