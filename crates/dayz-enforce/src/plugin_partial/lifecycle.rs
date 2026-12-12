//! A single, session-owned callback under a deliberately controlled host policy.
//! There is no scheduler, listener, concurrency or native invoker here.
use super::*;
use std::rc::Weak;

#[derive(Debug, Clone, Copy)]
pub enum LifecyclePolicy {
    /// Insert one callback; explicit dispatch observes only an empty plugin map.
    IsolatedEmptyManager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleError {
    AlreadyAttempted,
    SequenceIncomplete,
    SourceMismatch,
    NoCallback,
    WrongCallback,
    ManagerGone,
    NonEmptyManagerUnsupported,
}

/// Identity does not own the callback or manager. A stale handle cannot revive either.
#[derive(Debug, Clone)]
pub struct CallbackHandle(Weak<()>);
impl CallbackHandle {
    pub fn is_live(&self) -> bool {
        self.0.strong_count() != 0
    }
}

#[derive(Debug)]
pub(super) struct Callback {
    identity: Rc<()>,
    manager: Weak<()>,
}

impl Callback {
    fn invoke(&self, manager: &PartialManager) -> Result<(), LifecycleError> {
        let owner = self.manager.upgrade().ok_or(LifecycleError::ManagerGone)?;
        if !Rc::ptr_eq(&owner, &manager.identity) {
            return Err(LifecycleError::ManagerGone);
        }
        // The only admitted MainOnUpdate behavior is its zero-element loop.
        // Do not substitute synthetic OnUpdate calls for real plugin effects.
        if !manager.plugins.is_empty() {
            return Err(LifecycleError::NonEmptyManagerUnsupported);
        }
        Ok(())
    }
}

impl PartialSession<'_, '_> {
    /// One insertion attempt per session, including failed attempts. The
    /// callback is owned by this session and can only target its manager.
    pub fn insert_lifecycle_once(
        &mut self,
        _policy: LifecyclePolicy,
    ) -> Result<CallbackHandle, LifecycleError> {
        if self.lifecycle_attempted {
            return Err(LifecycleError::AlreadyAttempted);
        }
        self.lifecycle_attempted = true;
        if !self.sequence_completed {
            return Err(LifecycleError::SequenceIncomplete);
        }
        let manager = self
            .global
            .as_ref()
            .ok_or(LifecycleError::SequenceIncomplete)?;
        let raw = self
            .plan
            .source()
            .shared_package()
            .package()
            .stored_member_at(2778)
            .map_err(|_| LifecycleError::SourceMismatch)?;
        // The whole member is already SHA-256 pinned by prepare; these local
        // checks make the modeled callbacks and following boundary explicit.
        if !raw[5406..5663]
            .windows(b"void MainOnUpdate".len())
            .any(|w| w == b"void MainOnUpdate")
            || !raw[516..844]
                .windows(b"Remove(this.MainOnUpdate)".len())
                .any(|w| w == b"Remove(this.MainOnUpdate)")
            || !raw[4686..5306]
                .windows(b".Spawn()".len())
                .any(|w| w == b".Spawn()")
        {
            return Err(LifecycleError::SourceMismatch);
        }
        let identity = Rc::new(());
        let handle = CallbackHandle(Rc::downgrade(&identity));
        self.lifecycle = Some(Callback {
            identity,
            manager: Rc::downgrade(&manager.identity),
        });
        // No operation in PluginsInit is modeled, so stop at its entry.
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(2778),
            4686..5306,
        ));
        Ok(handle)
    }

    /// Explicit caller-driven invocation; no scheduling or reentrancy is modeled.
    pub fn dispatch_lifecycle(&self, handle: &CallbackHandle) -> Result<(), LifecycleError> {
        let callback = self.lifecycle.as_ref().ok_or(LifecycleError::NoCallback)?;
        let id = handle.0.upgrade().ok_or(LifecycleError::WrongCallback)?;
        if !Rc::ptr_eq(&id, &callback.identity) {
            return Err(LifecycleError::WrongCallback);
        }
        callback.invoke(self.global.as_ref().ok_or(LifecycleError::ManagerGone)?)
    }

    /// Remove only this session's matching callback; dropping the session
    /// also drops it. This is controlled Rust cleanup, not native destruction.
    pub fn remove_lifecycle(&mut self, handle: &CallbackHandle) -> Result<(), LifecycleError> {
        let callback = self.lifecycle.as_ref().ok_or(LifecycleError::NoCallback)?;
        let id = handle.0.upgrade().ok_or(LifecycleError::WrongCallback)?;
        if !Rc::ptr_eq(&id, &callback.identity) {
            return Err(LifecycleError::WrongCallback);
        }
        self.lifecycle = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_is_bound_to_actual_manager_and_rejects_objects() {
        let mut manager = PartialManager {
            registry: Vec::new(),
            plugins: BTreeMap::new(),
            identity: Rc::new(()),
        };
        let other = PartialManager {
            registry: Vec::new(),
            plugins: BTreeMap::new(),
            identity: Rc::new(()),
        };
        let callback = Callback {
            identity: Rc::new(()),
            manager: Rc::downgrade(&manager.identity),
        };
        assert_eq!(callback.invoke(&manager), Ok(()));
        assert_eq!(callback.invoke(&other), Err(LifecycleError::ManagerGone));
        manager.plugins.insert("test".into(), PluginObject::Fixture);
        assert_eq!(
            callback.invoke(&manager),
            Err(LifecycleError::NonEmptyManagerUnsupported)
        );
        drop(manager);
        assert_eq!(callback.invoke(&other), Err(LifecycleError::ManagerGone));
    }
}
