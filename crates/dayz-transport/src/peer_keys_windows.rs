//! Concrete owned peer-key construction from the R28 material operations.
//!
//! This is the actual72-byte material consumer, not a completed handshake,
//! native pool ABI/refcount or automatic authenticated-session admission.

use crate::{
    local_receive::{LocalReceiveError, ReceiveRecord, ReceiveSelection},
    peer_material::{
        PeerMaterialBuildError, PeerMaterialFactory, generate_peer_material, import_peer_material,
    },
    receive_crypto_windows::{HashMode, OwnedReceiveCrypto, ReceiveCryptoSetupError},
    receive_transform::{ReceiveTransformError, ReceiveTransformParameters},
    send_transform::SendTransformError,
};
#[cfg(windows)]
use core::{ffi::c_void, ptr::NonNull};
use std::{cell::Cell, rc::Rc};
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_RNG_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptGenRandom,
    BCryptOpenAlgorithmProvider, MS_PRIMITIVE_PROVIDER,
};

#[cfg(windows)]
struct Rng(NonNull<c_void>);

#[cfg(windows)]
impl Rng {
    fn open() -> Result<Self, ReceiveCryptoSetupError> {
        let mut handle = core::ptr::null_mut();
        // SAFETY: terminated SDK constants and local output. This owns a new
        // explicit RNG/Microsoft Primitive Provider, as on the saved ctor path.
        let status = unsafe {
            BCryptOpenAlgorithmProvider(&mut handle, BCRYPT_RNG_ALGORITHM, MS_PRIMITIVE_PROVIDER, 0)
        };
        if status < 0 {
            return Err(ReceiveCryptoSetupError::Api {
                operation: "BCryptOpenAlgorithmProvider(RNG)",
                status,
            });
        }
        NonNull::new(handle)
            .map(Self)
            .ok_or(ReceiveCryptoSetupError::MissingHandle {
                operation: "BCryptOpenAlgorithmProvider(RNG)",
            })
    }
}

#[cfg(windows)]
impl Drop for Rng {
    fn drop(&mut self) {
        // SAFETY: uniquely owned successful provider open, never exposed/adopted.
        unsafe { BCryptCloseAlgorithmProvider(self.0.as_ptr(), 0) };
    }
}

struct Budget {
    capacity: usize,
    live: Cell<usize>,
}
struct Reservation(Rc<Budget>);

struct RetainedMac([u8; 32]);
impl Drop for RetainedMac {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: exclusively owned valid bytes. Only this retained copy
            // is addressed; no caller/spill/SDK storage erasure is claimed.
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
}

impl Reservation {
    fn acquire(budget: &Rc<Budget>) -> Option<Self> {
        let live = budget.live.get();
        if live >= budget.capacity {
            return None;
        }
        budget.live.set(live + 1);
        Some(Self(budget.clone()))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.live.set(self.0.live.get() - 1);
    }
}

/// One real AES256/HMAC owner, associated with its recovered prefix/counter.
///
/// Native record layout/release is not copied. The actual crypto drops before
/// its reservation is returned; SDK cleanup status remains unobserved. No
/// Clone, raw-handle adoption or unsafe Send/Sync is supplied. Local material
/// serialization explicitly exposes its recovered secret bytes to the caller.
pub struct OwnedPeerKey {
    crypto: OwnedReceiveCrypto,
    parameters: ReceiveTransformParameters,
    outbound_state: u64,
    // R28 retains this field even in reusable mode. R29 serializes it unchanged.
    _mac: RetainedMac,
    _reservation: Reservation,
}

impl OwnedPeerKey {
    /// Serialize secret AES32/HMAC32/prefix4/counter4 local material.
    /// This does not encrypt, send, log or persist the caller's resulting bytes.
    pub fn write_material(
        &self,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, crate::peer_serialize::PeerSerializeSafetyError> {
        crate::peer_serialize::serialize_peer_material(
            output,
            count,
            &self._mac.0,
            self.parameters.prefix,
            self.parameters.counter,
            |scratch, reported| self.crypto.export_key_data(scratch, reported),
        )
    }

    /// Initial odd value at native record+0x18, now known to evolve on send.
    /// Kept for existing callers; later values need not be odd.
    pub fn local_odd_value(&self) -> u64 {
        self.outbound_state
    }

    /// Current R30 trailer recurrence state, not an authentication assertion.
    pub fn outbound_state(&self) -> u64 {
        self.outbound_state
    }

    pub fn transform_send(
        &mut self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, SendTransformError> {
        self.crypto.transform_send(
            &self.parameters,
            &mut self.outbound_state,
            buffer,
            count,
            capacity,
        )
    }

    /// R29's local30,00 reply with R30's actual encryption provider.
    /// It produces local bytes only. No socket, framing or connection is added.
    pub fn write_handshake_reply(
        &mut self,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u64, SendTransformError> {
        let capacity = *count;
        if capacity > output.len() as u64 {
            return Err(SendTransformError::InvalidCapacity);
        }
        if capacity < 2 {
            return Ok(3);
        }
        output[..2].copy_from_slice(&[0x30, 0]);
        let mut local_count = 2;
        let status = self.transform_send(output, &mut local_count, capacity)?;
        if status != 0 {
            return Ok(u64::from(status));
        }
        *count = local_count;
        Ok(0)
    }

    pub fn parameters(&self) -> ReceiveTransformParameters {
        self.parameters
    }

    pub fn transform(
        &mut self,
        bytes: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, ReceiveTransformError> {
        self.crypto.transform(&self.parameters, bytes, count)
    }

    /// Process using this key's associated actual material and parameters.
    /// The caller explicitly supplies record state; this does not perform lookup,
    /// advance a handshake, change state or mark an authenticated connection.
    pub fn process_local_receive(
        &mut self,
        state: u32,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, LocalReceiveError> {
        let record = ReceiveRecord {
            state,
            key: self.parameters,
        };
        self.crypto
            .process(ReceiveSelection::Known(&record), input, output, count)
    }
}

/// Single-owner RNG and explicit live-key budget for real R28 operations.
///
/// Native RNG ordering is retained, including calls before exhausted capacity.
/// Per-key provider initialization, Option replacement and last-owner Drop are
/// Rust policies, not native pool/refcount/lifetime proof. Provider destruction
/// does not invalidate previously returned keys; they retain their own resources.
pub struct PeerKeyProvider {
    #[cfg(windows)]
    rng: Rng,
    budget: Rc<Budget>,
    mode: HashMode,
}

impl PeerKeyProvider {
    pub fn new(capacity: usize, mode: HashMode) -> Result<Self, ReceiveCryptoSetupError> {
        Ok(Self {
            #[cfg(windows)]
            rng: Rng::open()?,
            budget: Rc::new(Budget {
                capacity,
                live: Cell::new(0),
            }),
            mode,
        })
    }

    pub fn live_records(&self) -> usize {
        self.budget.live.get()
    }
    pub fn capacity(&self) -> usize {
        self.budget.capacity
    }

    pub fn import(&mut self, material: &[u8], output: &mut Option<OwnedPeerKey>) -> u32 {
        import_peer_material(self, material, output)
    }

    pub fn generate(&mut self, output: &mut Option<OwnedPeerKey>) -> u32 {
        generate_peer_material(self, output)
    }
}

impl PeerMaterialFactory for PeerKeyProvider {
    type Key = OwnedPeerKey;

    #[cfg(windows)]
    fn random(&mut self, output: &mut [u8]) -> i32 {
        let Ok(count) = u32::try_from(output.len()) else {
            return i32::MIN;
        };
        // SAFETY: live owned RNG, exact writable byte extent, flags0. Core calls
        // request only8 or72 bytes; no system-preferred or guessed provider flag.
        unsafe { BCryptGenRandom(self.rng.0.as_ptr(), output.as_mut_ptr(), count, 0) }
    }

    #[cfg(target_os = "linux")]
    fn random(&mut self, output: &mut [u8]) -> i32 {
        openssl::rand::rand_bytes(output).map_or(-1, |_| 0)
    }

    fn create(
        &mut self,
        material: &[u8; 72],
        odd_value: u64,
    ) -> Result<Self::Key, PeerMaterialBuildError> {
        // R28 reserves only after the core's required random calls.
        let reservation =
            Reservation::acquire(&self.budget).ok_or(PeerMaterialBuildError::Exhausted)?;
        let hmac = material[32..64]
            .try_into()
            .expect("fixed32-byte HMAC field");
        let crypto = OwnedReceiveCrypto::from_material(&material[..32], hmac, self.mode)
            .map_err(|_| PeerMaterialBuildError::Failed)?;
        Ok(OwnedPeerKey {
            crypto,
            parameters: ReceiveTransformParameters {
                prefix: material[64..68].try_into().expect("fixed prefix"),
                counter: material[68..72].try_into().expect("fixed counter"),
            },
            outbound_state: odd_value | 1,
            _mac: RetainedMac(*hmac),
            _reservation: reservation,
        })
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    pub(crate) fn hex(value: &str) -> Vec<u8> {
        assert_eq!(value.len() % 2, 0);
        value
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    pub(crate) fn material() -> [u8; 72] {
        // Published NIST AES256 key, RFC4231 MAC test key padded to32 bytes,
        // and the independently selected NIST counter prefix/counter fields.
        let mut value = [0; 72];
        value[..32].copy_from_slice(&hex(
            "603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4",
        ));
        value[32..52].fill(0x0b);
        value[64..68].copy_from_slice(&[0xf0, 0xf1, 0xf2, 0xf3]);
        value[68..72].copy_from_slice(&[0xfc, 0xfd, 0xfe, 0xff]);
        value
    }

    pub(crate) fn ciphertext() -> Vec<u8> {
        // NIST SP800-38A F.5.5-derived64-byte payload with type5/length62,
        // raw nonce8 and independent Python stdlib HMAC-SHA256 fixture.
        hex(
            "601ec313775789a5b7a7f504bbf3d228f443e3ca4d62b59aca84e990cacaf5c52b0930daa23de94ce87017ba2d84988ddfc9c58db67aada613c2dd0845792688f4f5f6f7f8f9fafba0b7db10866b91e83b01c8321b2df3f42c0596a706a1276fc31adc0035e40516",
        )
    }

    pub(crate) fn plaintext() -> Vec<u8> {
        hex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c503e",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receive_transform::ReceiveCryptoBackend;

    #[test]
    fn real_public_import_oaep_and_material_consumer_reach_actual_receive_gate() {
        use crate::rsa_public_windows::{RsaBindingContext, RsaBindingProvider};
        let rsa = RsaBindingProvider::new(1).unwrap();
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(rsa.bind(&mut binding, 1_u32), 0);
        let private = binding.right().unwrap();
        let mut components = [0; 1024];
        let mut count = 1024;
        assert_eq!(private.write_components(&mut components, &mut count), Ok(0));
        let importer = RsaBindingProvider::new(1).unwrap();
        let mut public = None;
        assert_eq!(
            importer.import_components(&components[..count as usize], &mut public),
            Ok(0)
        );
        drop(importer); // Public owner retains its provider and reservation.
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut sender_provider = PeerKeyProvider::new(1, mode).unwrap();
            let mut sender = None;
            assert_eq!(
                sender_provider.import(&fixtures::material(), &mut sender),
                0
            );
            let mut exchange = [0; 512];
            count = 512;
            assert_eq!(
                sender
                    .as_ref()
                    .unwrap()
                    .write_material(&mut exchange, &mut count),
                Ok(0)
            );
            assert_eq!(count, 72);
            exchange[72..74].copy_from_slice(&[0x20, 72]);
            count = 74;
            assert_eq!(
                public
                    .as_ref()
                    .unwrap()
                    .encrypt_local(&mut exchange, &mut count, 512),
                Ok(0)
            );
            assert_eq!(count, 256);
            assert_eq!(private.decode_local(&mut exchange, &mut count, 512), Ok(0));
            let mut payload = 0;
            assert_eq!(
                crate::local_receive::local_receive_postprocess(2, &exchange, count, &mut payload),
                Ok(1)
            );
            assert_eq!(payload, 72);
            let mut receiver_provider = PeerKeyProvider::new(1, mode).unwrap();
            let mut receiver = None;
            assert_eq!(
                receiver_provider.import(&exchange[..payload as usize], &mut receiver),
                0
            );
            let mut encrypted = [0xaa; 64];
            encrypted[..5].copy_from_slice(&[b'a', b'b', b'c', 0x40, 3]);
            count = 5;
            assert_eq!(
                sender
                    .as_mut()
                    .unwrap()
                    .transform_send(&mut encrypted, &mut count, 64),
                Ok(0)
            );
            assert_eq!(count, 45);
            let mut decoded = [0xaa; 64];
            let mut decoded_count = 64;
            assert_eq!(
                receiver.as_mut().unwrap().process_local_receive(
                    6,
                    &encrypted[..45],
                    &mut decoded,
                    &mut decoded_count
                ),
                Ok(0)
            );
            assert_eq!(decoded_count, 3);
            assert_eq!(&decoded[..3], b"abc");
            // All keys, selection and suffixes here are explicit local inputs.
            // This does not perform dispatcher association or send a packet.
        }
    }

    #[test]
    fn actual_send_matches_independent_ciphertext_and_receiver() {
        let nonce = u64::from_le_bytes([0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xfb]);
        // Inverse chosen only to align this test with the pre-existing independent
        // NIST/Python receive fixture. This is not a peer initialization policy.
        let before = ((nonce ^ 0xd800_0000_0000_0000) << 1) | 1;
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut provider = PeerKeyProvider::new(2, mode).unwrap();
            let mut slot = None;
            let mut other = None;
            assert_eq!(provider.import(&fixtures::material(), &mut slot), 0);
            assert_eq!(provider.import(&fixtures::material(), &mut other), 0);
            let key = slot.as_mut().unwrap();
            key.outbound_state = before;
            let mut output = [0xaa; 128];
            output[..64].copy_from_slice(&fixtures::plaintext());
            let mut count = 64;
            assert_eq!(key.transform_send(&mut output, &mut count, 128), Ok(0));
            assert_eq!(count, 104);
            assert_eq!(key.outbound_state(), nonce);
            assert!(output[..104] == fixtures::ciphertext());
            assert_eq!(output[104..], [0xaa; 24]);
            let mut decoded = [0xaa; 128];
            let mut decoded_count = 128;
            assert_eq!(
                other.as_mut().unwrap().process_local_receive(
                    5,
                    &output[..104],
                    &mut decoded,
                    &mut decoded_count
                ),
                Ok(0)
            );
            assert_eq!(decoded_count, 62);
            assert!(decoded[..64] == fixtures::plaintext());
            output[64] ^= 1;
            let mut corrupted = output;
            let mut count = 104;
            assert_eq!(
                other
                    .as_mut()
                    .unwrap()
                    .transform(&mut corrupted, &mut count),
                Ok(4)
            );
            assert_eq!(count, 64);
            assert!(corrupted == output, "verification rejects before XOR");
        }
    }

    #[test]
    fn actual_local_reply_preserves_guard_state_and_matches_known_record_gate() {
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut provider = PeerKeyProvider::new(2, mode).unwrap();
            let mut slot = None;
            let mut other = None;
            assert_eq!(provider.import(&fixtures::material(), &mut slot), 0);
            assert_eq!(provider.import(&fixtures::material(), &mut other), 0);
            let key = slot.as_mut().unwrap();
            let state = key.outbound_state();
            let mut output = [0xaa; 64];
            let mut count = 1;
            assert_eq!(key.write_handshake_reply(&mut output, &mut count), Ok(3));
            assert_eq!(key.outbound_state(), state);
            assert_eq!(output, [0xaa; 64]);
            count = 41;
            assert_eq!(key.write_handshake_reply(&mut output, &mut count), Ok(3));
            let advanced = (state >> 1) ^ 0xd800_0000_0000_0000;
            assert_eq!(key.outbound_state(), advanced);
            assert_eq!(count, 41, "outer capacity not published on provider error");
            assert_eq!(output[..2], [0x30, 0]);
            assert_eq!(output[2..], [0xaa; 62]);
            count = 64;
            assert_eq!(key.write_handshake_reply(&mut output, &mut count), Ok(0));
            assert_eq!(count, 42);
            let receiver = other.as_mut().unwrap();
            let mut decoded = [0xaa; 64];
            let mut decoded_count = 64;
            // Decrypted type3 is not state5's expected type5: the local gate
            // rejects it. Successful encryption must not promote a connection.
            assert_eq!(
                receiver.process_local_receive(5, &output[..42], &mut decoded, &mut decoded_count),
                Ok(4)
            );
            assert_eq!(decoded_count, 64);
            let mut direct = output;
            let mut direct_count = 42;
            assert_eq!(receiver.transform(&mut direct, &mut direct_count), Ok(0));
            assert_eq!(direct_count, 2);
            assert_eq!(direct[..2], [0x30, 0]);
        }
    }

    #[test]
    fn material_serializer_exports_real_key_and_reimports_known_crypto() {
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut provider = PeerKeyProvider::new(1, mode).unwrap();
            let mut slot = None;
            let material = fixtures::material();
            assert_eq!(provider.import(&material, &mut slot), 0);
            let key = slot.as_ref().unwrap();
            let mut output = [0xaa; 80];
            let mut count = 71;
            assert_eq!(key.write_material(&mut output, &mut count), Ok(3));
            assert_eq!(count, 71);
            assert!(output.iter().all(|&b| b == 0xaa));
            count = 80;
            assert_eq!(key.write_material(&mut output, &mut count), Ok(0));
            assert_eq!(count, 72);
            assert!(output[..72] == material);
            assert!(output[72..].iter().all(|&b| b == 0xaa));
            let other_mode = if mode == HashMode::Ephemeral {
                HashMode::Reusable
            } else {
                HashMode::Ephemeral
            };
            let mut importer = PeerKeyProvider::new(1, other_mode).unwrap();
            let mut imported = None;
            assert_eq!(importer.import(&output[..72], &mut imported), 0);
            let mut decoded = [0xaa; 128];
            let mut decoded_count = decoded.len() as u64;
            assert_eq!(
                imported.as_mut().unwrap().process_local_receive(
                    5,
                    &fixtures::ciphertext(),
                    &mut decoded,
                    &mut decoded_count
                ),
                Ok(0)
            );
            assert_eq!(decoded_count, 62);
            assert!(decoded[..64] == fixtures::plaintext());
        }
    }

    #[test]
    fn generated_material_serializes_without_changing_crypto_or_parameters() {
        let mut provider = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
        let mut slot = None;
        assert_eq!(provider.generate(&mut slot), 0);
        let original = slot.as_mut().unwrap();
        let mut material = [0; 72];
        let mut count = 72;
        assert_eq!(original.write_material(&mut material, &mut count), Ok(0));
        assert_eq!(count, 72);
        let mut importer = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut slot = None;
        assert_eq!(importer.import(&material, &mut slot), 0);
        let imported = slot.as_mut().unwrap();
        assert_eq!(original.parameters(), imported.parameters());
        let mut block = [0x73; 16];
        let mut other = block;
        let a = original.crypto.encrypt_block(&mut block);
        let b = imported.crypto.encrypt_block(&mut other);
        assert!(a.status >= 0 && a.bytes == 16 && b.status >= 0 && b.bytes == 16);
        assert!(block == other);
        let mut digest = [0; 32];
        let mut other = [0; 32];
        let a = original
            .crypto
            .digest(b"synthetic SDK interchange", &mut digest);
        let b = imported
            .crypto
            .digest(b"synthetic SDK interchange", &mut other);
        assert!(a.status >= 0 && a.bytes == 32 && b.status >= 0 && b.bytes == 32);
        assert!(digest == other);
        // No fresh material is printed. This is local SDK interchange, not an
        // original-client or unknown reply-provider observation.
    }

    #[test]
    fn actual_material_import_matches_independent_aes256_and_mac_fixture() {
        let material = fixtures::material();
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut provider = PeerKeyProvider::new(1, mode).unwrap();
            let mut slot = None;
            assert_eq!(provider.import(&material, &mut slot), 0);
            assert_eq!(provider.live_records(), 1);
            let key = slot.as_mut().unwrap();
            assert_eq!(key.local_odd_value() & 1, 1);
            assert_eq!(key.parameters().prefix, [0xf0, 0xf1, 0xf2, 0xf3]);
            assert_eq!(key.parameters().counter, [0xfc, 0xfd, 0xfe, 0xff]);
            let ciphertext = fixtures::ciphertext();
            let mut output = [0xaa; 128];
            let mut count = output.len() as u64;
            assert_eq!(
                key.process_local_receive(5, &ciphertext, &mut output, &mut count),
                Ok(0)
            );
            assert_eq!(count, 62);
            assert!(output[..64] == fixtures::plaintext());
            assert!(output[ciphertext.len()..].iter().all(|&b| b == 0xaa));
            let odd_value = key.local_odd_value();
            assert_eq!(provider.import(&material[..71], &mut slot), 4);
            assert_eq!(provider.import(&material, &mut slot), 2);
            assert_eq!(slot.as_ref().unwrap().local_odd_value(), odd_value);
            drop(slot);
            assert_eq!(provider.live_records(), 0);
        }
    }

    #[test]
    fn actual_generation_respects_budget_and_key_outlives_rng_provider() {
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut provider = PeerKeyProvider::new(1, mode).unwrap();
            assert_eq!(provider.capacity(), 1);
            let mut slot = None;
            assert_eq!(provider.generate(&mut slot), 0);
            assert_eq!(provider.live_records(), 1);
            assert_eq!(slot.as_ref().unwrap().local_odd_value() & 1, 1);
            let mut other = None;
            assert_eq!(provider.generate(&mut other), 2);
            assert!(other.is_none());
            drop(slot);
            assert_eq!(provider.live_records(), 0);
            assert_eq!(provider.generate(&mut other), 0);
            let budget = provider.budget.clone();
            drop(provider);
            let key = other.as_mut().unwrap();
            let mut first = [0; 32];
            let mut again = [0; 32];
            let result = key.crypto.digest(b"owned generated test input", &mut first);
            assert!(result.status >= 0 && result.bytes == 32);
            let result = key.crypto.digest(b"owned generated test input", &mut again);
            assert!(result.status >= 0 && result.bytes == 32);
            assert!(first == again);
            drop(other);
            assert_eq!(budget.live.get(), 0);
        }
    }
}
