//! Bounded, serialized owner selection for processed services.
//!
//! This is a Rust custody policy, not native table, tag, or locking parity.
use std::{net::SocketAddr, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ServiceKey {
    V4(u64),
    V6(std::net::SocketAddrV6),
}

impl From<SocketAddr> for ServiceKey {
    fn from(source: SocketAddr) -> Self {
        match source {
            SocketAddr::V4(addr) => Self::V4(
                u64::from(u32::from(*addr.ip())) | (u64::from(addr.port()) << 32),
            ),
            SocketAddr::V6(addr) => Self::V6(addr),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceCreateError {
    InvalidCapacity,
    AllocationFailed,
}

#[derive(Debug)]
pub enum ServiceInsertError<O> {
    Duplicate { value: Arc<O> },
    Full { value: Arc<O> },
}

/// A fixed-budget sorted table; external synchronization is the caller's policy.
pub struct ServiceOwners<O> {
    owners: Vec<(ServiceKey, Arc<O>)>,
    capacity: usize,
}

impl<O> ServiceOwners<O> {
    pub fn new(capacity: usize) -> Result<Self, ServiceCreateError> {
        if capacity > u32::MAX as usize {
            return Err(ServiceCreateError::InvalidCapacity);
        }
        let mut owners = Vec::new();
        owners
            .try_reserve_exact(capacity)
            .map_err(|_| ServiceCreateError::AllocationFailed)?;
        Ok(Self { owners, capacity })
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn len(&self) -> usize {
        self.owners.len()
    }
    pub fn is_empty(&self) -> bool {
        self.owners.is_empty()
    }

    /// Duplicate takes precedence over full; failures return the original Arc.
    pub fn insert(&mut self, key: ServiceKey, value: Arc<O>) -> Result<(), ServiceInsertError<O>> {
        match self.owners.binary_search_by_key(&key, |(entry, _)| *entry) {
            Ok(_) => Err(ServiceInsertError::Duplicate { value }),
            Err(_) if self.owners.len() == self.capacity => Err(ServiceInsertError::Full { value }),
            Err(index) => {
                self.owners.insert(index, (key, value));
                Ok(())
            }
        }
    }

    pub fn remove(&mut self, key: ServiceKey) -> Option<Arc<O>> {
        self.owners
            .binary_search_by_key(&key, |(entry, _)| *entry)
            .ok()
            .map(|index| self.owners.remove(index).1)
    }

    /// Acquire the new lease, release old output, then publish on hit and miss.
    ///
    /// If the old destructor panics, output is None and the new lease unwinds.
    /// Callers must avoid holding external locks that old destructors reacquire.
    pub fn lookup_replace(&self, key: ServiceKey, output: &mut Option<Arc<O>>) -> bool {
        let selected = self
            .owners
            .binary_search_by_key(&key, |(entry, _)| *entry)
            .ok()
            .map(|index| Arc::clone(&self.owners[index].1));
        let found = selected.is_some();
        drop(output.take());
        *output = selected;
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{
            Weak,
            atomic::{AtomicUsize, Ordering},
        },
    };

    #[derive(Debug)]
    struct Owner {
        drops: Arc<AtomicUsize>,
        observed: Option<(Weak<Owner>, Arc<AtomicUsize>)>,
        panic_on_drop: bool,
    }
    impl Drop for Owner {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            if let Some((selected, count)) = &self.observed {
                // Upgrade contributes one temporary strong reference.
                count.store(
                    selected
                        .upgrade()
                        .map_or(0, |lease| Arc::strong_count(&lease) - 1),
                    Ordering::SeqCst,
                );
            }
            assert!(!self.panic_on_drop, "synthetic destructor panic");
        }
    }
    fn owner(drops: &Arc<AtomicUsize>) -> Arc<Owner> {
        Arc::new(Owner {
            drops: Arc::clone(drops),
            observed: None,
            panic_on_drop: false,
        })
    }

    #[test]
    fn scalar_and_full_width_key_order() {
        let source = SocketAddr::new([1, 35, 69, 103].into(), 0x89ab);
        assert_eq!(
            ServiceKey::from(source),
            ServiceKey::V4(0x0000_89ab_0123_4567)
        );
        let drops = Arc::new(AtomicUsize::new(0));
        let mut table = ServiceOwners::new(2).unwrap();
        let low = owner(&drops);
        let high = owner(&drops);
        table.insert(ServiceKey::V4(7), Arc::clone(&low)).unwrap();
        table
            .insert(ServiceKey::V4(0x1_0000_0007), Arc::clone(&high))
            .unwrap();
        let mut out = None;
        assert!(table.lookup_replace(ServiceKey::V4(0x1_0000_0007), &mut out));
        assert!(Arc::ptr_eq(out.as_ref().unwrap(), &high));
        assert!(table.lookup_replace(ServiceKey::V4(7), &mut out));
        assert!(Arc::ptr_eq(out.as_ref().unwrap(), &low));
    }

    #[test]
    fn rejection_returns_exact_custody_duplicate_before_full() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut table = ServiceOwners::new(1).unwrap();
        table.insert(ServiceKey::V4(1), owner(&drops)).unwrap();
        let rejected = owner(&drops);
        let rejected_ptr = Arc::as_ptr(&rejected);
        match table.insert(ServiceKey::V4(1), rejected) {
            Err(ServiceInsertError::Duplicate { value }) => {
                assert_eq!(Arc::as_ptr(&value), rejected_ptr);
                assert_eq!(Arc::strong_count(&value), 1);
                match table.insert(ServiceKey::V4(2), value) {
                    Err(ServiceInsertError::Full { value }) => {
                        assert_eq!(Arc::as_ptr(&value), rejected_ptr);
                        assert_eq!(Arc::strong_count(&value), 1);
                        drop(value);
                    }
                    _ => panic!("expected full"),
                }
            }
            _ => panic!("expected duplicate"),
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        let zero = ServiceOwners::<Owner>::new(0).unwrap();
        assert_eq!(zero.capacity(), 0);
        assert!(zero.is_empty());
        if usize::BITS > 32 {
            assert!(matches!(
                ServiceOwners::<Owner>::new((u32::MAX as usize).saturating_add(1)),
                Err(ServiceCreateError::InvalidCapacity)
            ));
        }
    }

    #[test]
    fn same_owner_replacement_miss_and_removed_lease_lifetime() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut table = ServiceOwners::new(1).unwrap();
        table.insert(ServiceKey::V4(1), owner(&drops)).unwrap();
        let mut out = None;
        assert!(table.lookup_replace(ServiceKey::V4(1), &mut out));
        assert_eq!(Arc::strong_count(out.as_ref().unwrap()), 2);
        assert!(table.lookup_replace(ServiceKey::V4(1), &mut out));
        assert_eq!(Arc::strong_count(out.as_ref().unwrap()), 2);
        drop(table.remove(ServiceKey::V4(1)));
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(!table.lookup_replace(ServiceKey::V4(1), &mut out));
        assert!(out.is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn acquires_new_before_old_drop_and_unwind_clears_output_on_hit_and_miss() {
        let drops = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(AtomicUsize::new(0));
        let selected = owner(&drops);
        let mut table = ServiceOwners::new(1).unwrap();
        table.insert(ServiceKey::V4(1), Arc::clone(&selected)).unwrap();
        let mut out = Some(Arc::new(Owner {
            drops: Arc::clone(&drops),
            observed: Some((Arc::downgrade(&selected), Arc::clone(&seen))),
            panic_on_drop: true,
        }));
        assert!(
            catch_unwind(AssertUnwindSafe(
                || table.lookup_replace(ServiceKey::V4(1), &mut out)
            ))
            .is_err()
        );
        assert!(out.is_none());
        assert_eq!(seen.load(Ordering::SeqCst), 3);
        assert_eq!(Arc::strong_count(&selected), 2);
        out = Some(Arc::new(Owner {
            drops: Arc::clone(&drops),
            observed: None,
            panic_on_drop: true,
        }));
        assert!(
            catch_unwind(AssertUnwindSafe(
                || table.lookup_replace(ServiceKey::V4(2), &mut out)
            ))
            .is_err()
        );
        assert!(out.is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn churn_never_reallocates_reserved_storage() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut table = ServiceOwners::new(4).unwrap();
        let allocation = (table.owners.as_ptr(), table.owners.capacity());
        for round in 0..8 {
            for key in (0..4).rev() {
                table.insert(ServiceKey::V4(key), owner(&drops)).unwrap();
            }
            assert_eq!(table.len(), 4);
            for key in 0..4 {
                let mut lease = None;
                assert!(table.lookup_replace(ServiceKey::V4(key), &mut lease));
                drop(table.remove(ServiceKey::V4(key)));
                drop(lease);
            }
            assert!(table.is_empty());
            assert_eq!(allocation, (table.owners.as_ptr(), table.owners.capacity()));
            assert_eq!(drops.load(Ordering::SeqCst), (round + 1) * 4);
        }
    }
}
