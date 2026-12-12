//! R24's local binding guard and publication order with explicit Rust owners.
//!
//! Slots correspond to the two observed output arguments, not recovered C++
//! record layouts. The caller supplies a real provider; there is no default key
//! creation, native ABI, readiness or authentication assertion here.

/// Two owned resource slots and an opaque copyable owner token/reference.
///
/// Slot replacement and destruction follow Rust ownership, not an inferred
/// native cleanup policy. Mutation requires exclusive access; callbacks cannot
/// reenter or alias the other fields through safe references to this value.
pub struct BindingContext<L, R, O: Copy> {
    flag: u8,
    left: Option<L>,
    right: Option<R>,
    owner: Option<O>,
}

impl<L, R, O: Copy> BindingContext<L, R, O> {
    /// Initial values are explicit inputs, not claimed native defaults.
    pub fn from_parts(flag: u8, left: Option<L>, right: Option<R>, owner: Option<O>) -> Self {
        Self {
            flag,
            left,
            right,
            owner,
        }
    }

    pub fn flag_byte(&self) -> u8 {
        self.flag
    }
    pub fn left(&self) -> Option<&L> {
        self.left.as_ref()
    }
    pub fn right(&self) -> Option<&R> {
        self.right.as_ref()
    }
    pub fn owner(&self) -> Option<O> {
        self.owner
    }

    /// Call the supplied binding provider once unless the existing byte is set.
    ///
    /// A nonzero low32-bit result preserves flag/owner; provider slot mutations
    /// remain. Low32-bit success publishes byte1 before the owner, while still
    /// returning the provider's complete64-bit result unchanged. No output-slot
    /// presence check was observed: the published byte alone proves no key or
    /// authenticated state. Provider panic/external effects are not rolled back.
    pub fn bind_with<F>(&mut self, owner: O, provider: F) -> u64
    where
        F: FnOnce(&mut Option<L>, &mut Option<R>) -> u64,
    {
        if self.flag != 0 {
            return 6;
        }
        let result = provider(&mut self.left, &mut self.right);
        if result as u32 == 0 {
            self.flag = 1;
            self.owner = Some(owner);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn every_nonzero_guard_byte_skips_provider_and_preserves_parts() {
        for flag in [1, 2, 0x80, 0xff] {
            let mut binding = BindingContext::from_parts(flag, Some(11), Some(22), Some(33));
            let result = binding.bind_with(44, |_, _| panic!("guard must skip provider"));
            assert_eq!(result, 6);
            assert_eq!(binding.flag_byte(), flag);
            assert_eq!(binding.left(), Some(&11));
            assert_eq!(binding.right(), Some(&22));
            assert_eq!(binding.owner(), Some(33));
        }
    }

    #[test]
    fn eax_success_publishes_owner_and_preserves_full_rax() {
        let mut binding = BindingContext::from_parts(0, Some(11), None, Some(33));
        let calls = Cell::new(0);
        let result = binding.bind_with(44, |left, right| {
            calls.set(calls.get() + 1);
            *left = Some(12);
            *right = Some(22);
            0xabcd_1234_0000_0000
        });
        assert_eq!(result, 0xabcd_1234_0000_0000);
        assert_eq!(calls.get(), 1);
        assert_eq!(binding.flag_byte(), 1);
        assert_eq!(binding.owner(), Some(44));
        assert_eq!(binding.left(), Some(&12));
        assert_eq!(binding.right(), Some(&22));
        assert_eq!(
            binding.bind_with(55, |_, _| panic!("second call must skip")),
            6
        );
        assert_eq!(binding.owner(), Some(44));
    }

    struct Resource(Rc<Cell<u32>>);
    impl Drop for Resource {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn provider_failure_retains_partial_owned_outputs_and_prior_owner() {
        let drops = Rc::new(Cell::new(0));
        {
            let mut binding =
                BindingContext::<Resource, Resource, u64>::from_parts(0, None, None, Some(7));
            let result = binding.bind_with(8, |left, _| {
                *left = Some(Resource(drops.clone()));
                0x1234_0000_0000_0006
            });
            assert_eq!(result, 0x1234_0000_0000_0006);
            assert_eq!(binding.flag_byte(), 0);
            assert_eq!(binding.owner(), Some(7));
            assert!(binding.left().is_some());
            assert!(binding.right().is_none());
            assert_eq!(drops.get(), 0);
        }
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn zero_status_does_not_imply_present_resources() {
        let mut binding = BindingContext::<(), (), u64>::from_parts(0, None, None, None);
        assert_eq!(binding.bind_with(7, |_, _| 0), 0);
        assert_eq!(binding.flag_byte(), 1);
        assert_eq!(binding.owner(), Some(7));
        assert!(binding.left().is_none() && binding.right().is_none());
    }
}
