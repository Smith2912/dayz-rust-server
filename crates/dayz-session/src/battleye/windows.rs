//! Loader for the project ABI in docs/dayz_be_adapter.h. Never call private
//! vendor exports. The operator explicitly selects trusted native code.
use super::{Event, FRAME_LIMIT, Protection, Provider};
use std::{ffi::c_void, io, net::SocketAddrV4, path::Path};

#[cfg(target_os = "linux")]
use libc::{dlclose as FreeLibrary, dlsym as GetProcAddress};
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

struct Module(*mut c_void);
impl Drop for Module {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

type Open = unsafe extern "C" fn(u16, u16, *mut u32) -> i32;
type Tick = unsafe extern "C" fn() -> i32;
type Add = unsafe extern "C" fn(u64, u64, u32, u16, *const u8, u32) -> i32;
type Remove = unsafe extern "C" fn(u64);
type Receive = unsafe extern "C" fn(u64, *const u8, u32) -> i32;
type Poll = unsafe extern "C" fn(*mut u64, *mut u8, u32, *mut u32) -> i32;
type Close = unsafe extern "C" fn();

pub struct Adapter {
    _module: Module,
    tick: Tick,
    add: Add,
    remove: Remove,
    receive: Receive,
    poll: Poll,
    close: Close,
}

impl Adapter {
    /// # Safety
    /// The selected library must be trusted, implement the documented C ABI,
    /// and have exclusive ownership of its SDK instance on this thread.
    pub unsafe fn load(path: &Path, game: u16, query: u16) -> io::Result<Protection> {
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(std::env::consts::DLL_EXTENSION))
        {
            return Err(io::Error::other(
                "expected an absolute BattlEye adapter library path",
            ));
        }
        let path = path.canonicalize()?;
        #[cfg(target_os = "linux")]
        let raw = unsafe { crate::linux_library::open(&path) }?;
        #[cfg(windows)]
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // Restrict dependency search to the adapter directory and System32.
        #[cfg(windows)]
        let raw = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x100 | 0x800) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let module = Module(raw);
        macro_rules! export {
            ($name:literal, $ty:ty) => {{
                let ptr = unsafe { GetProcAddress(module.0, $name.as_ptr()) };
                if ptr.is_null() {
                    return Err(io::Error::other(format!(
                        "missing BattlEye adapter export {:?}",
                        $name
                    )));
                }
                // SAFETY: caller guarantees the named v1 export has this signature.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(ptr) }
            }};
        }
        let open = export!(c"DayZBE_v1_open", Open);
        let tick = export!(c"DayZBE_v1_tick", Tick);
        let add = export!(c"DayZBE_v1_add", Add);
        let remove = export!(c"DayZBE_v1_remove", Remove);
        let receive = export!(c"DayZBE_v1_receive", Receive);
        let poll = export!(c"DayZBE_v1_poll", Poll);
        let close = export!(c"DayZBE_v1_close", Close);
        let mut eid = 0;
        if unsafe { open(game, query, &mut eid) } != 1 {
            return Err(io::Error::other("BattlEye adapter initialization failed"));
        }
        Protection::start(
            Self {
                _module: module,
                tick,
                add,
                remove,
                receive,
                poll,
                close,
            },
            eid,
        )
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        unsafe {
            (self.close)();
        }
    }
}

// All borrowed buffers remain valid only during the synchronous call.
impl Provider for Adapter {
    fn tick(&mut self) -> io::Result<()> {
        match unsafe { (self.tick)() } {
            1 => Ok(()),
            _ => Err(io::Error::other("BattlEye provider unavailable")),
        }
    }
    fn add(&mut self, id: u64, steam_id: u64, peer: SocketAddrV4, name: &str) -> bool {
        let Ok(len) = u32::try_from(name.len()) else {
            return false;
        };
        unsafe {
            (self.add)(
                id,
                steam_id,
                u32::from(*peer.ip()),
                peer.port(),
                name.as_ptr(),
                len,
            ) == 1
        }
    }
    fn remove(&mut self, id: u64) {
        unsafe { (self.remove)(id) };
    }
    fn receive(&mut self, id: u64, frame: &[u8]) -> bool {
        unsafe { (self.receive)(id, frame.as_ptr(), frame.len() as u32) == 1 }
    }
    fn poll(&mut self) -> io::Result<Option<Event>> {
        let mut frame = [0u8; FRAME_LIMIT];
        let (mut id, mut len) = (0, 0);
        let result =
            unsafe { (self.poll)(&mut id, frame.as_mut_ptr(), FRAME_LIMIT as u32, &mut len) };
        match (result, len as usize) {
            (0, 0) => Ok(None),
            (1, 0) => Ok(Some(Event::Verified(id))),
            (2, 0) => Ok(Some(Event::Kick(id))),
            (3, n @ 1..=FRAME_LIMIT) => Ok(Some(Event::Send(id, frame[..n].to_vec()))),
            _ => Err(io::Error::other(
                "BattlEye adapter poll failed or produced an invalid event",
            )),
        }
    }
}
