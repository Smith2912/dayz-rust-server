//! Pure-Rust dynamic loader for `steam_api64.dll` GameServer auth validation
//! using flat C wrappers and `SteamAPI_ManualDispatch_*` (no C++ vtable ABI).
//!
//! Verified against `.423` `steam_api64.dll` exports (`SPEC_STAGE3B.md` §2.2).

use super::steam_listing::{Change, Listing};
use core::ffi::{CStr, c_char, c_void};
use core::fmt;
use std::ffi::CString;
use std::net::SocketAddrV4;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

#[cfg(target_os = "linux")]
use libc::{dlclose as FreeLibrary, dlsym as GetProcAddress};

#[cfg(target_os = "linux")]
pub const STEAM_LIBRARY: &str = "libsteam_api.so";
#[cfg(windows)]
pub const STEAM_LIBRARY: &str = "steam_api64.dll";

#[cfg(windows)]
const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;
const E_SERVER_MODE_AUTHENTICATION: i32 = 2;
const QUERY_PORT_SHARED: u16 = 0xFFFF;
pub const CALLBACK_VALIDATE_AUTH_TICKET_RESPONSE: i32 = 143;

pub type ISteamGameServer = c_void;
pub type HSteamPipe = i32;

#[allow(non_snake_case)]
#[repr(C)]
pub struct CallbackMsgT {
    pub m_hSteamUser: i32,
    pub m_iCallback: i32,
    pub m_pubParam: *mut u8,
    pub m_cubParam: i32,
}

#[allow(non_snake_case)]
#[repr(C, packed(4))]
pub struct ValidateAuthTicketResponseT {
    pub m_SteamID: u64,
    pub m_eAuthSessionResponse: i32,
    pub m_OwnerSteamID: u64,
}

const _: () = assert!(core::mem::size_of::<CallbackMsgT>() == 24);
const _: () = assert!(core::mem::size_of::<ValidateAuthTicketResponseT>() == 20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SteamTicketValidation {
    pub steam_id: u64,
    pub response_code: i32,
    pub owner_steam_id: u64,
}

/// Trait abstracting Steam GameServer ticket verification so offline unit tests
/// can exercise `BeginAuthSession` / `ValidateAuthTicketResponse_t` / `EndAuthSession`
/// without loading `steam_api64.dll`.
pub trait SteamTicketVerifier {
    fn steam_id(&self) -> u64;
    fn is_logged_on(&self) -> bool;
    fn is_secure(&self) -> bool;
    fn begin_auth_session(&mut self, ticket: &[u8], steam_id: u64) -> Result<(), i32>;
    fn end_auth_session(&mut self, steam_id: u64);
    fn poll_validate_responses(&mut self) -> Vec<SteamTicketValidation>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteamAuthError {
    InvalidPath,
    InvalidVersionString,
    InvalidListing,
    LoadLibraryFailed { reason: String },
    MissingSymbol(&'static str),
    GameServerInitFailed,
    GameServerInterfaceUnavailable,
    SteamPipeUnavailable,
}

impl fmt::Display for SteamAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath => write!(f, "invalid Steam library path"),
            Self::InvalidListing => write!(
                f,
                "invalid Steam listing metadata or shared query configuration"
            ),
            Self::InvalidVersionString => write!(f, "invalid Steam GameServer version string"),
            Self::LoadLibraryFailed { reason } => {
                write!(f, "failed to load Steam library: {reason}")
            }
            Self::MissingSymbol(sym) => write!(f, "missing Steam API export: {sym}"),
            Self::GameServerInitFailed => write!(f, "SteamInternal_GameServer_Init returned false"),
            Self::GameServerInterfaceUnavailable => {
                write!(f, "SteamAPI_SteamGameServer_v015 returned null")
            }
            Self::SteamPipeUnavailable => write!(f, "SteamGameServer_GetHSteamPipe returned 0"),
        }
    }
}

impl std::error::Error for SteamAuthError {}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(
        lpLibFileName: *const u16,
        hFile: *mut c_void,
        dwFlags: u32,
    ) -> *mut c_void;
    fn GetProcAddress(hModule: *mut c_void, lpProcName: *const c_char) -> *mut c_void;
    fn FreeLibrary(hLibModule: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

type FnGameServerInit =
    unsafe extern "C" fn(u32, u16, u16, u16, i32, *const c_char) -> u8;
type FnSteamGameServerV015 = unsafe extern "C" fn() -> *mut ISteamGameServer;
type FnGetHSteamPipe = unsafe extern "C" fn() -> HSteamPipe;
type FnShutdown = unsafe extern "C" fn();
type FnSetStr = unsafe extern "C" fn(*mut ISteamGameServer, *const c_char);
type FnSetDedicated = unsafe extern "C" fn(*mut ISteamGameServer, u8);
type FnSetInt = unsafe extern "C" fn(*mut ISteamGameServer, i32);
type FnIncoming = unsafe extern "C" fn(*mut ISteamGameServer, *const c_void, i32, u32, u16) -> u8;
type FnOutgoing =
    unsafe extern "C" fn(*mut ISteamGameServer, *mut c_void, i32, *mut u32, *mut u16) -> i32;
type FnLogOnAnonymous = unsafe extern "C" fn(*mut ISteamGameServer);
type FnBoolQuery = unsafe extern "C" fn(*mut ISteamGameServer) -> u8;
type FnGetSteamId = unsafe extern "C" fn(*mut ISteamGameServer) -> u64;
type FnBeginAuthSession =
    unsafe extern "C" fn(*mut ISteamGameServer, *const c_void, i32, u64) -> i32;
type FnEndAuthSession = unsafe extern "C" fn(*mut ISteamGameServer, u64);
type FnManualDispatchInit = unsafe extern "C" fn();
type FnManualDispatchRunFrame = unsafe extern "C" fn(HSteamPipe);
type FnManualDispatchGetNextCallback =
    unsafe extern "C" fn(HSteamPipe, *mut CallbackMsgT) -> u8;
type FnManualDispatchFreeLastCallback = unsafe extern "C" fn(HSteamPipe);

struct LoadedModule(*mut c_void);

impl Drop for LoadedModule {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}

unsafe fn resolve_symbol<T: Copy>(
    module: *mut c_void,
    name: &'static CStr,
    label: &'static str,
) -> Result<T, SteamAuthError> {
    let ptr = unsafe { GetProcAddress(module, name.as_ptr()) };
    if ptr.is_null() {
        return Err(SteamAuthError::MissingSymbol(label));
    }
    Ok(unsafe { core::mem::transmute_copy::<*mut c_void, T>(&ptr) })
}

unsafe fn resolve_optional_symbol<T: Copy>(module: *mut c_void, name: &'static CStr) -> Option<T> {
    let ptr = unsafe { GetProcAddress(module, name.as_ptr()) };
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { core::mem::transmute_copy::<*mut c_void, T>(&ptr) })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SteamServerInitOptions<'a> {
    pub game_port: u16,
    pub query_port: u16,
    pub map_name: &'a str,
    pub server_name: &'a str,
    pub max_players: i32,
    pub advertise: bool,
    pub password_protected: bool,
    pub tags: &'a str,
    pub version: &'a str,
}

struct SteamApiFns {
    game_server_init: FnGameServerInit,
    steam_game_server_v015: FnSteamGameServerV015,
    get_hsteam_pipe: FnGetHSteamPipe,
    shutdown: FnShutdown,
    set_product: FnSetStr,
    set_mod_dir: FnSetStr,
    set_dedicated_server: FnSetDedicated,
    set_game_description: FnSetStr,
    set_map_name: Option<FnSetStr>,
    set_server_name: Option<FnSetStr>,
    set_max_player_count: Option<FnSetInt>,
    set_advertise_server_active: Option<FnSetDedicated>,
    enable_heartbeats: Option<FnSetDedicated>,
    log_on_anonymous: FnLogOnAnonymous,
    log_off: Option<FnLogOnAnonymous>,
    set_tags: Option<FnSetStr>,
    set_password: Option<FnSetDedicated>,
    incoming: Option<FnIncoming>,
    outgoing: Option<FnOutgoing>,
    b_logged_on: FnBoolQuery,
    get_steam_id: FnGetSteamId,
    b_secure: FnBoolQuery,
    begin_auth_session: FnBeginAuthSession,
    end_auth_session: FnEndAuthSession,
    manual_dispatch_init: FnManualDispatchInit,
    manual_dispatch_run_frame: FnManualDispatchRunFrame,
    manual_dispatch_get_next_callback: FnManualDispatchGetNextCallback,
    manual_dispatch_free_last_callback: FnManualDispatchFreeLastCallback,
}

impl SteamApiFns {
    unsafe fn load(module: *mut c_void) -> Result<Self, SteamAuthError> {
        unsafe {
            Ok(Self {
                game_server_init: resolve_symbol(
                    module,
                    c"SteamInternal_GameServer_Init",
                    "SteamInternal_GameServer_Init",
                )?,
                steam_game_server_v015: resolve_symbol(
                    module,
                    c"SteamAPI_SteamGameServer_v015",
                    "SteamAPI_SteamGameServer_v015",
                )?,
                get_hsteam_pipe: resolve_symbol(
                    module,
                    c"SteamGameServer_GetHSteamPipe",
                    "SteamGameServer_GetHSteamPipe",
                )?,
                shutdown: resolve_symbol(
                    module,
                    c"SteamGameServer_Shutdown",
                    "SteamGameServer_Shutdown",
                )?,
                set_product: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetProduct",
                    "SteamAPI_ISteamGameServer_SetProduct",
                )?,
                set_mod_dir: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetModDir",
                    "SteamAPI_ISteamGameServer_SetModDir",
                )?,
                set_dedicated_server: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetDedicatedServer",
                    "SteamAPI_ISteamGameServer_SetDedicatedServer",
                )?,
                set_game_description: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetGameDescription",
                    "SteamAPI_ISteamGameServer_SetGameDescription",
                )?,
                set_map_name: resolve_optional_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetMapName",
                ),
                set_server_name: resolve_optional_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetServerName",
                ),
                set_max_player_count: resolve_optional_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetMaxPlayerCount",
                ),
                set_advertise_server_active: resolve_optional_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetAdvertiseServerActive",
                ),
                enable_heartbeats: resolve_optional_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_EnableHeartbeats",
                ),
                log_off: resolve_optional_symbol(module, c"SteamAPI_ISteamGameServer_LogOff"),
                set_tags: resolve_optional_symbol(module, c"SteamAPI_ISteamGameServer_SetGameTags"),
                set_password: resolve_optional_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_SetPasswordProtected",
                ),
                incoming: resolve_optional_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_HandleIncomingPacket",
                ),
                outgoing: resolve_optional_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_GetNextOutgoingPacket",
                ),
                log_on_anonymous: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_LogOnAnonymous",
                    "SteamAPI_ISteamGameServer_LogOnAnonymous",
                )?,
                b_logged_on: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_BLoggedOn",
                    "SteamAPI_ISteamGameServer_BLoggedOn",
                )?,
                get_steam_id: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_GetSteamID",
                    "SteamAPI_ISteamGameServer_GetSteamID",
                )?,
                b_secure: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_BSecure",
                    "SteamAPI_ISteamGameServer_BSecure",
                )?,
                begin_auth_session: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_BeginAuthSession",
                    "SteamAPI_ISteamGameServer_BeginAuthSession",
                )?,
                end_auth_session: resolve_symbol(
                    module,
                    c"SteamAPI_ISteamGameServer_EndAuthSession",
                    "SteamAPI_ISteamGameServer_EndAuthSession",
                )?,
                manual_dispatch_init: resolve_symbol(
                    module,
                    c"SteamAPI_ManualDispatch_Init",
                    "SteamAPI_ManualDispatch_Init",
                )?,
                manual_dispatch_run_frame: resolve_symbol(
                    module,
                    c"SteamAPI_ManualDispatch_RunFrame",
                    "SteamAPI_ManualDispatch_RunFrame",
                )?,
                manual_dispatch_get_next_callback: resolve_symbol(
                    module,
                    c"SteamAPI_ManualDispatch_GetNextCallback",
                    "SteamAPI_ManualDispatch_GetNextCallback",
                )?,
                manual_dispatch_free_last_callback: resolve_symbol(
                    module,
                    c"SteamAPI_ManualDispatch_FreeLastCallback",
                    "SteamAPI_ManualDispatch_FreeLastCallback",
                )?,
            })
        }
    }
}

pub struct SteamGameServerAuth {
    _module: LoadedModule,
    fns: SteamApiFns,
    gs: *mut ISteamGameServer,
    pipe: HSteamPipe,
    initialized: bool,
    listing: Listing,
    public: bool,
    logged_in: bool,
}

impl fmt::Debug for SteamGameServerAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteamGameServerAuth")
            .field("pipe", &self.pipe)
            .field("initialized", &self.initialized)
            .finish()
    }
}

impl Drop for SteamGameServerAuth {
    fn drop(&mut self) {
        if self.initialized {
            self.stop_advertising();
            if self.logged_in
                && let Some(log_off) = self.fns.log_off
            {
                unsafe { log_off(self.gs) };
            }
            unsafe {
                (self.fns.shutdown)();
            }
            self.initialized = false;
        }
        // `_module` drops immediately after and calls `FreeLibrary`.
    }
}

fn listing_tags(tags: &str) -> Result<CString, SteamAuthError> {
    // k_cbMaxGameServerTags includes the trailing NUL.
    if tags.len() >= 128 {
        return Err(SteamAuthError::InvalidListing);
    }
    CString::new(tags).map_err(|_| SteamAuthError::InvalidListing)
}

impl SteamGameServerAuth {
    pub fn init(dll_path: &Path, game_port: u16, version: &str) -> Result<Self, SteamAuthError> {
        Self::init_with_options(
            dll_path,
            &SteamServerInitOptions {
                game_port,
                query_port: QUERY_PORT_SHARED,
                map_name: "chernarusplus",
                server_name: "DayZ Server",
                max_players: 60,
                advertise: false,
                password_protected: false,
                tags: "",
                version,
            },
        )
    }

    pub fn init_with_options(
        dll_path: &Path,
        opts: &SteamServerInitOptions<'_>,
    ) -> Result<Self, SteamAuthError> {
        let abs_path = if dll_path.is_absolute() {
            dll_path.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|_| SteamAuthError::InvalidPath)?
                .join(dll_path)
        };
        let version_c =
            CString::new(opts.version).map_err(|_| SteamAuthError::InvalidVersionString)?;
        let map_c = CString::new(opts.map_name).map_err(|_| SteamAuthError::InvalidListing)?;
        let name_c = CString::new(opts.server_name).map_err(|_| SteamAuthError::InvalidListing)?;
        let tags = listing_tags(opts.tags)?;

        #[cfg(target_os = "linux")]
        let handle = unsafe { crate::linux_library::open(&abs_path) }.map_err(|e| {
            SteamAuthError::LoadLibraryFailed {
                reason: e.to_string(),
            }
        })?;
        #[cfg(windows)]
        let handle = {
            let wide: Vec<u16> = abs_path.as_os_str().encode_wide().chain(Some(0)).collect();
            if wide.len() <= 1 || wide[..wide.len() - 1].contains(&0) {
                return Err(SteamAuthError::InvalidPath);
            }
            let handle = unsafe {
                LoadLibraryExW(
                    wide.as_ptr(),
                    core::ptr::null_mut(),
                    LOAD_WITH_ALTERED_SEARCH_PATH,
                )
            };
            if handle.is_null() {
                return Err(SteamAuthError::LoadLibraryFailed {
                    reason: format!("Win32 error {}", unsafe { GetLastError() }),
                });
            }
            handle
        };
        let module = LoadedModule(handle);
        let fns = unsafe { SteamApiFns::load(module.0)? };
        let eff_query_port = if opts.query_port != 0 {
            opts.query_port
        } else {
            QUERY_PORT_SHARED
        };

        if opts.advertise {
            if eff_query_port != QUERY_PORT_SHARED {
                return Err(SteamAuthError::InvalidListing);
            }
            for (present, name) in [
                (
                    fns.set_advertise_server_active
                        .or(fns.enable_heartbeats)
                        .is_some(),
                    "SetAdvertiseServerActive or EnableHeartbeats",
                ),
                (fns.set_server_name.is_some(), "SetServerName"),
                (fns.set_map_name.is_some(), "SetMapName"),
                (fns.set_max_player_count.is_some(), "SetMaxPlayerCount"),
                (fns.set_password.is_some(), "SetPasswordProtected"),
                (fns.set_tags.is_some(), "SetGameTags"),
                (fns.incoming.is_some(), "HandleIncomingPacket"),
                (fns.outgoing.is_some(), "GetNextOutgoingPacket"),
                (fns.log_off.is_some(), "LogOff"),
            ] {
                if !present {
                    return Err(SteamAuthError::MissingSymbol(name));
                }
            }
        }

        let ok = unsafe {
            (fns.game_server_init)(
                0,
                0,
                opts.game_port,
                eff_query_port,
                E_SERVER_MODE_AUTHENTICATION,
                version_c.as_ptr(),
            )
        };
        if ok == 0 {
            return Err(SteamAuthError::GameServerInitFailed);
        }

        // Guard shutdown from here onward even if interface/pipe lookup fails.
        let mut auth = Self {
            _module: module,
            fns,
            gs: core::ptr::null_mut(),
            pipe: 0,
            initialized: true,
            listing: Listing::default(),
            public: opts.advertise,
            logged_in: false,
        };

        unsafe {
            (auth.fns.manual_dispatch_init)();
            let gs = (auth.fns.steam_game_server_v015)();
            if gs.is_null() {
                return Err(SteamAuthError::GameServerInterfaceUnavailable);
            }
            let pipe = (auth.fns.get_hsteam_pipe)();
            if pipe == 0 {
                return Err(SteamAuthError::SteamPipeUnavailable);
            }
            auth.gs = gs;
            auth.pipe = pipe;
            (auth.fns.set_product)(gs, c"dayz".as_ptr());
            (auth.fns.set_mod_dir)(gs, c"dayz".as_ptr());
            (auth.fns.set_dedicated_server)(gs, 1);
            (auth.fns.set_game_description)(gs, c"DayZ".as_ptr());
            if let Some(f) = auth.fns.set_map_name {
                f(gs, map_c.as_ptr());
            }
            if let Some(f) = auth.fns.set_server_name {
                f(gs, name_c.as_ptr());
            }
            if let Some(f) = auth.fns.set_max_player_count {
                f(gs, opts.max_players.max(1));
            }
            if let Some(f) = auth.fns.set_password {
                f(gs, u8::from(opts.password_protected));
            }
            if let Some(f) = auth.fns.set_tags {
                f(gs, tags.as_ptr());
            }
            // Some SDK versions enable advertising by default.
            auth.advertise(false);
            (auth.fns.log_on_anonymous)(gs);
            auth.logged_in = true;
        }
        Ok(auth)
    }

    fn advertise(&self, active: bool) {
        if let Some(f) = self
            .fns
            .set_advertise_server_active
            .or(self.fns.enable_heartbeats)
        {
            unsafe { f(self.gs, u8::from(active)) };
        }
    }

    /// Called only from the running server loop, after binding the query socket.
    pub fn sync_listing(&mut self) -> Option<bool> {
        if !self.public {
            return None;
        }
        match self.listing.update(self.is_logged_on(), self.steam_id()) {
            Change::Unchanged => return None,
            Change::Replace => self.advertise(false),
            Change::Disable => {
                self.advertise(false);
                return Some(false);
            }
            Change::Enable => {}
        }
        self.advertise(true);
        Some(true)
    }

    pub fn stop_advertising(&mut self) {
        if self.listing.update(false, 0) == Change::Disable {
            self.advertise(false);
        }
    }

    pub fn set_listing_tags(&mut self, tags: &str) -> Result<(), SteamAuthError> {
        if self.public
            && let Some(set) = self.fns.set_tags
        {
            let tags = listing_tags(tags)?;
            unsafe { set(self.gs, tags.as_ptr()) };
        }
        Ok(())
    }

    /// Steamworks uses IPv4 and port in host byte order. A2S requests handled
    /// by Rust must not also be answered by the SDK.
    pub fn handle_shared_packet(&mut self, source: SocketAddrV4, packet: &[u8]) {
        if self.public
            && !packet.is_empty()
            && let Some(receive) = self.fns.incoming
            && let Ok(len) = i32::try_from(packet.len())
        {
            unsafe {
                receive(
                    self.gs,
                    packet.as_ptr().cast(),
                    len,
                    u32::from(*source.ip()),
                    source.port(),
                )
            };
        }
    }

    pub fn next_shared_packet(&mut self, buf: &mut [u8; 2048]) -> Option<(SocketAddrV4, usize)> {
        if !self.public {
            return None;
        }
        let next = self.fns.outgoing?;
        let (mut ip, mut port) = (0, 0);
        let len = unsafe {
            next(
                self.gs,
                buf.as_mut_ptr().cast(),
                buf.len() as i32,
                &mut ip,
                &mut port,
            )
        };
        if len <= 0 || len as usize > buf.len() || ip == 0 || port == 0 {
            return None;
        }
        Some((SocketAddrV4::new(ip.into(), port), len as usize))
    }

    pub fn steam_id(&self) -> u64 {
        unsafe { (self.fns.get_steam_id)(self.gs) }
    }

    pub fn is_logged_on(&self) -> bool {
        unsafe { (self.fns.b_logged_on)(self.gs) != 0 }
    }

    pub fn is_secure(&self) -> bool {
        unsafe { (self.fns.b_secure)(self.gs) != 0 }
    }

    pub fn begin_auth_session(&mut self, ticket: &[u8], steam_id: u64) -> Result<(), i32> {
        let Ok(cb_ticket) = i32::try_from(ticket.len()) else {
            return Err(-1);
        };
        if cb_ticket <= 0 || steam_id == 0 {
            return Err(-1);
        }
        let result = unsafe {
            (self.fns.begin_auth_session)(self.gs, ticket.as_ptr().cast(), cb_ticket, steam_id)
        };
        if result == 0 {
            Ok(())
        } else {
            Err(result)
        }
    }

    pub fn end_auth_session(&mut self, steam_id: u64) {
        if steam_id != 0 {
            unsafe {
                (self.fns.end_auth_session)(self.gs, steam_id);
            }
        }
    }

    pub fn poll_validate_responses(&mut self) -> Vec<SteamTicketValidation> {
        let mut out = Vec::new();
        unsafe {
            (self.fns.manual_dispatch_run_frame)(self.pipe);
            let mut msg = CallbackMsgT {
                m_hSteamUser: 0,
                m_iCallback: 0,
                m_pubParam: core::ptr::null_mut(),
                m_cubParam: 0,
            };
            while (self.fns.manual_dispatch_get_next_callback)(self.pipe, &mut msg) != 0 {
                if msg.m_iCallback == CALLBACK_VALIDATE_AUTH_TICKET_RESPONSE
                    && !msg.m_pubParam.is_null()
                    && msg.m_cubParam >= core::mem::size_of::<ValidateAuthTicketResponseT>() as i32
                {
                    let resp = core::ptr::read_unaligned(
                        msg.m_pubParam as *const ValidateAuthTicketResponseT,
                    );
                    out.push(SteamTicketValidation {
                        steam_id: resp.m_SteamID,
                        response_code: resp.m_eAuthSessionResponse,
                        owner_steam_id: resp.m_OwnerSteamID,
                    });
                }
                (self.fns.manual_dispatch_free_last_callback)(self.pipe);
            }
        }
        out
    }
}

impl SteamTicketVerifier for SteamGameServerAuth {
    fn steam_id(&self) -> u64 {
        Self::steam_id(self)
    }

    fn is_logged_on(&self) -> bool {
        Self::is_logged_on(self)
    }

    fn is_secure(&self) -> bool {
        Self::is_secure(self)
    }

    fn begin_auth_session(&mut self, ticket: &[u8], steam_id: u64) -> Result<(), i32> {
        Self::begin_auth_session(self, ticket, steam_id)
    }

    fn end_auth_session(&mut self, steam_id: u64) {
        Self::end_auth_session(self, steam_id)
    }

    fn poll_validate_responses(&mut self) -> Vec<SteamTicketValidation> {
        Self::poll_validate_responses(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_struct_sizes_and_offsets_match_steamworks_sdk() {
        assert_eq!(core::mem::size_of::<CallbackMsgT>(), 24);
        assert_eq!(core::mem::size_of::<ValidateAuthTicketResponseT>(), 20);
        assert_eq!(core::mem::offset_of!(ValidateAuthTicketResponseT, m_SteamID), 0);
        assert_eq!(
            core::mem::offset_of!(ValidateAuthTicketResponseT, m_eAuthSessionResponse),
            8
        );
        assert_eq!(
            core::mem::offset_of!(ValidateAuthTicketResponseT, m_OwnerSteamID),
            12
        );
        assert_eq!(CALLBACK_VALIDATE_AUTH_TICKET_RESPONSE, 143);
    }

    #[test]
    fn missing_dll_fails_cleanly_without_panicking() {
        let err = SteamGameServerAuth::init(
            Path::new("nonexistent_steam_api64_stage3b.dll"),
            29402,
            "1.30.164446",
        )
        .unwrap_err();
        assert!(matches!(err, SteamAuthError::LoadLibraryFailed { .. }));
    }
}
