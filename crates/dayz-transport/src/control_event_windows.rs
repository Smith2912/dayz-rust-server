//! Anonymous, actually owned Windows control event for an independent Rust host.
//! Reset mode and initial state are explicit policy, not recovered native setup.
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{GetLastError, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForSingleObject},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventOperation {
    Create,
    Signal,
    Reset,
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlEventError {
    Os {
        operation: EventOperation,
        code: u32,
    },
    InvalidTimeout,
    UnexpectedWait {
        value: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventWait {
    Signaled,
    Timeout,
}

#[cfg(windows)]
#[derive(Debug)]
pub struct OwnedControlEvent {
    handle: OwnedHandle,
}

#[cfg(windows)]
fn last_error(operation: EventOperation) -> ControlEventError {
    // SAFETY: GetLastError is called immediately on this thread's failed API.
    ControlEventError::Os {
        operation,
        code: unsafe { GetLastError() },
    }
}

#[cfg(windows)]
impl OwnedControlEvent {
    /// No name, inheritable security attributes or raw-handle adoption is exposed.
    pub fn new(manual_reset: bool, initially_signaled: bool) -> Result<Self, ControlEventError> {
        // SAFETY: both optional pointers are null; flags are explicit BOOLs.
        let raw = unsafe {
            CreateEventW(
                std::ptr::null(),
                i32::from(manual_reset),
                i32::from(initially_signaled),
                std::ptr::null(),
            )
        };
        if raw.is_null() {
            return Err(last_error(EventOperation::Create));
        }
        // SAFETY: a successful unnamed CreateEventW returned one owned handle;
        // OwnedHandle supplies lifetime/Drop and its standard Send/Sync contract.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        Ok(Self { handle })
    }

    pub fn signal(&self) -> Result<(), ControlEventError> {
        // SAFETY: this borrow keeps the actual owned event handle open.
        if unsafe { SetEvent(self.handle.as_raw_handle()) } == 0 {
            return Err(last_error(EventOperation::Signal));
        }
        Ok(())
    }

    pub fn reset(&self) -> Result<(), ControlEventError> {
        // SAFETY: this borrow keeps the actual owned event handle open.
        if unsafe { ResetEvent(self.handle.as_raw_handle()) } == 0 {
            return Err(last_error(EventOperation::Reset));
        }
        Ok(())
    }

    /// Finite milliseconds only. A zero timeout is a nonblocking state check.
    pub fn wait_millis(&self, timeout: u32) -> Result<EventWait, ControlEventError> {
        if timeout == u32::MAX {
            return Err(ControlEventError::InvalidTimeout);
        }
        // SAFETY: a shared borrow of OwnedHandle prevents close while waiting.
        let value = unsafe { WaitForSingleObject(self.handle.as_raw_handle(), timeout) };
        match value {
            WAIT_OBJECT_0 => Ok(EventWait::Signaled),
            WAIT_TIMEOUT => Ok(EventWait::Timeout),
            WAIT_FAILED => Err(last_error(EventOperation::Wait)),
            value => Err(ControlEventError::UnexpectedWait { value }),
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct OwnedControlEvent {
    manual: bool,
    signaled: std::sync::Mutex<bool>,
    wake: std::sync::Condvar,
}

#[cfg(target_os = "linux")]
impl OwnedControlEvent {
    pub fn new(manual: bool, initial: bool) -> Result<Self, ControlEventError> {
        Ok(Self {
            manual,
            signaled: std::sync::Mutex::new(initial),
            wake: std::sync::Condvar::new(),
        })
    }
    pub fn signal(&self) -> Result<(), ControlEventError> {
        *self.signaled.lock().unwrap() = true;
        if self.manual {
            self.wake.notify_all()
        } else {
            self.wake.notify_one()
        }
        Ok(())
    }
    pub fn reset(&self) -> Result<(), ControlEventError> {
        *self.signaled.lock().unwrap() = false;
        Ok(())
    }
    pub fn wait_millis(&self, timeout: u32) -> Result<EventWait, ControlEventError> {
        if timeout == u32::MAX {
            return Err(ControlEventError::InvalidTimeout);
        }
        let (mut ready, _) = self
            .wake
            .wait_timeout_while(
                self.signaled.lock().unwrap(),
                std::time::Duration::from_millis(timeout.into()),
                |ready| !*ready,
            )
            .unwrap();
        if !*ready {
            return Ok(EventWait::Timeout);
        }
        if !self.manual {
            *ready = false
        }
        Ok(EventWait::Signaled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actual_anonymous_event_respects_explicit_reset_modes_and_finite_waits() {
        let manual = OwnedControlEvent::new(true, false).unwrap();
        assert_eq!(manual.wait_millis(0), Ok(EventWait::Timeout));
        manual.signal().unwrap();
        assert_eq!(manual.wait_millis(0), Ok(EventWait::Signaled));
        assert_eq!(manual.wait_millis(0), Ok(EventWait::Signaled));
        manual.reset().unwrap();
        assert_eq!(manual.wait_millis(0), Ok(EventWait::Timeout));
        assert_eq!(
            manual.wait_millis(u32::MAX),
            Err(ControlEventError::InvalidTimeout)
        );
        let auto = OwnedControlEvent::new(false, true).unwrap();
        assert_eq!(auto.wait_millis(0), Ok(EventWait::Signaled));
        assert_eq!(auto.wait_millis(0), Ok(EventWait::Timeout));
    }
    #[test]
    fn actual_event_releases_one_bounded_scoped_waiter() {
        let event = OwnedControlEvent::new(false, false).unwrap();
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| event.wait_millis(1000));
            event.signal().unwrap();
            assert_eq!(waiter.join().unwrap(), Ok(EventWait::Signaled));
        });
        assert_eq!(event.wait_millis(0), Ok(EventWait::Timeout));
    }
}
