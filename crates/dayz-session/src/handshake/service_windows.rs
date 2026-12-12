//! Actual owned selection and callback lifetime from R35/R45/R46.
//! Explicit registration/fallback policies do not recover native game handlers.
use super::manager_windows::{
    OwnerSelection, ProcessedServices, ServiceContext, ServiceDisposition, ServiceKind, ServiceSkip,
};
use crate::service_owners::{ServiceInsertError, ServiceKey, ServiceOwners};
use std::{net::SocketAddrV4, sync::Arc};

pub trait ServiceOwner {
    type Error;
    fn consume(
        &self,
        source: &mut SocketAddrV4,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<(), Self::Error>;
}

/// An explicitly constructed Rust endpoint and its required actual service.
/// The endpoint is not a recovered native getter or authenticated identity.
pub struct EndpointService<T> {
    source: SocketAddrV4,
    service: T,
}
impl<T> EndpointService<T> {
    pub fn new(source: SocketAddrV4, service: T) -> Self {
        Self { source, service }
    }
    pub fn source(&self) -> SocketAddrV4 {
        self.source
    }
    pub fn service(&self) -> &T {
        &self.service
    }
}
impl<T: ServiceOwner> ServiceOwner for EndpointService<T> {
    type Error = T::Error;
    fn consume(
        &self,
        source: &mut SocketAddrV4,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<(), Self::Error> {
        self.service.consume(source, bytes, context)
    }
}

pub trait AlternateService {
    type Error;
    fn consume(
        &mut self,
        source: &mut SocketAddrV4,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<(), Self::Error>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingServiceImplementation;

/// A real selected owner can stop at an unsupported game implementation.
pub struct UnavailableServiceOwner;
impl ServiceOwner for UnavailableServiceOwner {
    type Error = MissingServiceImplementation;
    fn consume(
        &self,
        _: &mut SocketAddrV4,
        _: &mut [u8],
        _: ServiceContext,
    ) -> Result<(), Self::Error> {
        Err(MissingServiceImplementation)
    }
}

pub struct UnavailableAlternateService;
impl AlternateService for UnavailableAlternateService {
    type Error = MissingServiceImplementation;
    fn consume(
        &mut self,
        _: &mut SocketAddrV4,
        _: &mut [u8],
        _: ServiceContext,
    ) -> Result<(), Self::Error> {
        Err(MissingServiceImplementation)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum OwnedServiceError<O, A> {
    InvalidDispatchLength,
    Owner { selection: OwnerSelection, error: O },
    Alternate(A),
}

/// Serialized Rust policy: no internal mutex, pointer tags, native key getter or
/// native fallback producer. Callbacks borrow bytes/source only for this call.
/// The selected Arc lives through return/unwind; callbacks execute without a
/// registry guard. External synchronization must respect callback reentrancy.
pub struct OwnedProcessedServices<O, A> {
    owners: ServiceOwners<O>,
    fallback: Option<Arc<O>>,
    alternate: Option<A>,
}

impl<O, A> OwnedProcessedServices<O, A> {
    /// Use the qualified initial F-table hook's no-mutation behavior only.
    /// R45's RET neither mutates bytes/source nor defines a return status.
    /// This does not assert all effective native instances use that hook.
    pub fn for_initial_hook(
        owners: ServiceOwners<O>,
        fallback: Option<Arc<O>>,
        alternate: Option<A>,
    ) -> Self {
        Self {
            owners,
            fallback,
            alternate,
        }
    }

    pub fn owners(&self) -> &ServiceOwners<O> {
        &self.owners
    }
    pub fn owners_mut(&mut self) -> &mut ServiceOwners<O> {
        &mut self.owners
    }
    pub fn replace_fallback(&mut self, value: Option<Arc<O>>) -> Option<Arc<O>> {
        std::mem::replace(&mut self.fallback, value)
    }
    pub fn alternate_mut(&mut self) -> Option<&mut A> {
        self.alternate.as_mut()
    }
}

impl<T, A> OwnedProcessedServices<EndpointService<T>, A> {
    /// Registration is explicit Rust policy; rejected custody is returned intact.
    pub fn register_endpoint(
        &mut self,
        owner: Arc<EndpointService<T>>,
    ) -> Result<(), ServiceInsertError<EndpointService<T>>> {
        self.owners
            .insert(ServiceKey::from_ipv4(owner.source()), owner)
    }

    /// Remove by endpoint key while holding a temporary input lease.
    /// This models the null-output branch, not native locking or destruction timing.
    pub fn unregister_endpoint(&mut self, owner: &Arc<EndpointService<T>>) -> bool {
        let held = Arc::clone(owner);
        let removed = self.owners.remove(ServiceKey::from_ipv4(held.source()));
        let found = removed.is_some();
        drop(removed);
        drop(held);
        found
    }
}

impl<O: ServiceOwner, A: AlternateService> ProcessedServices for OwnedProcessedServices<O, A> {
    type Error = OwnedServiceError<O::Error, A::Error>;
    fn consume(
        &mut self,
        kind: ServiceKind,
        source: &mut SocketAddrV4,
        bytes: &mut [u8],
        context: ServiceContext,
    ) -> Result<ServiceDisposition, Self::Error> {
        if kind == ServiceKind::Alternate {
            return match &mut self.alternate {
                Some(callback) => {
                    callback
                        .consume(source, bytes, context)
                        .map_err(OwnedServiceError::Alternate)?;
                    Ok(ServiceDisposition::AlternateInvoked)
                }
                None => Ok(ServiceDisposition::Skipped(ServiceSkip::NoAlternate)),
            };
        }
        // Manager validation precedes this adapter; retain a physical guard for
        // direct callers. No hash/authentication property is inferred here.
        if bytes.len() < 24 {
            return Err(OwnedServiceError::InvalidDispatchLength);
        }
        let mut selected = None;
        let found = self
            .owners
            .lookup_replace(ServiceKey::from_ipv4(*source), &mut selected);
        let forced = u16::from_le_bytes([bytes[2], bytes[3]]) & 0x800 != 0;
        let selection = if forced || !found {
            // Acquire fallback before dropping the lookup reference, even when
            // both refer to the same owner. Absent forced fallback stays absent.
            let replacement = self.fallback.clone();
            drop(selected.take());
            selected = replacement;
            OwnerSelection::Fallback
        } else {
            OwnerSelection::Matched
        };
        match selected {
            Some(owner) => {
                owner
                    .consume(source, bytes, context)
                    .map_err(|error| OwnedServiceError::Owner { selection, error })?;
                Ok(ServiceDisposition::Dispatched(selection))
            }
            None => Ok(ServiceDisposition::Skipped(ServiceSkip::NoOwner)),
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod lifecycle_tests;
