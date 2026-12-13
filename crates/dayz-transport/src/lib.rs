//! Bounded transport operations reconstructed from scoped native evidence.
//!
//! The Windows adapter consumes an existing socket; it creates no listener or
//! protocol, and proves no native manager, authentication, or game compatibility.
//! The Windows socket adapter handles IPv4 and IPv6 on the bound address family.

pub mod client_control_payload;
pub mod context_binding;
pub mod controlled_server_state;
#[cfg(any(windows, target_os = "linux"))]
mod fast_crypto;
pub mod handshake_record;
pub mod handshake_reply;
#[cfg(test)]
mod hash_output;
pub mod local_receive;
pub mod local_reply;
pub mod matched_prefix;
pub mod packet_materialization;
pub mod peer_material;
pub mod peer_serialize;
pub mod plain_peer_output;
pub mod prepared_output_dispatch;
pub mod processed_envelope;
pub mod processed_hash;
pub mod receive_transform;
pub mod rsa_components;
pub mod rsa_public;
pub mod send_transform;
pub mod server_callback_prefix;
pub mod state_one;
pub mod state_session;
pub mod state_two;

#[cfg(any(windows, target_os = "linux"))]
pub mod state_one_windows;

#[cfg(any(windows, target_os = "linux"))]
pub mod state_two_windows;

#[cfg(any(windows, target_os = "linux"))]
pub mod receive_crypto_windows;

#[cfg(any(windows, target_os = "linux"))]
pub mod peer_keys_windows;

#[cfg(any(windows, target_os = "linux"))]
pub mod rsa_public_windows;

// N10's frozen internal kernel has no supported selector/manager attachment yet.
#[allow(dead_code)]
mod key_table;

#[cfg(any(windows, target_os = "linux"))]
pub mod receive;

#[cfg(any(windows, target_os = "linux"))]
pub mod send;

#[cfg(any(windows, target_os = "linux"))]
pub mod control_event_windows;

#[cfg(any(windows, target_os = "linux"))]
pub use send::{RawSendError, RawSendOutcome};

#[cfg(any(windows, target_os = "linux"))]
pub use receive::{
    OBSERVED_RECEIVE_CAPACITY, ReceiveError, ReceiveOutcome, ReceivedDatagram, WindowsReceiver,
};
