//! Windows-owned RSA input for the R22 local producer and R26 binding operation.
//!
//! Public import and bounded key-pair generation use explicit Rust ownership.
//! Neither reproduces a native C++ pool/lifetime or implements a handshake.

#[cfg(target_os = "linux")]
#[path = "linux_rsa.rs"]
mod linux;
#[cfg(target_os = "linux")]
use linux::{AlgorithmHandle, BCRYPT_RSAPUBLIC_MAGIC, KeyHandle};

use crate::rsa_public::{
    EXPORT_SCRATCH_BYTES, RsaPublicReplyError, RsaPublicSafetyError, export_rsa_public,
    local_rsa_public_reply,
};
#[cfg(windows)]
use core::{ffi::c_void, ptr::NonNull};
use std::{cell::Cell, rc::Rc};
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_OAEP_PADDING_INFO, BCRYPT_PAD_OAEP, BCRYPT_RSA_ALGORITHM, BCRYPT_RSAPUBLIC_BLOB,
    BCRYPT_RSAPUBLIC_MAGIC, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptDecrypt,
    BCryptDestroyKey, BCryptEncrypt, BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair,
    BCryptImportKeyPair, BCryptOpenAlgorithmProvider,
};

// Wine 11 requires a valid label pointer even with cbLabel == 0. The
// caller keeps storage live across the synchronous CNG call. The OAEP
// label remains the empty byte string on both Windows and Wine.
#[cfg(windows)]
fn oaep_sha256(empty_label: &mut u8) -> BCRYPT_OAEP_PADDING_INFO {
    BCRYPT_OAEP_PADDING_INFO {
        pszAlgId: BCRYPT_SHA256_ALGORITHM,
        pbLabel: empty_label,
        cbLabel: 0,
    }
}

/// Errors admitting a Rust-owned public key; these are not DayZ return codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicKeyImportError {
    InvalidPublicBlob,
    Api {
        operation: &'static str,
        status: i32,
    },
    MissingHandle {
        operation: &'static str,
    },
}

/// Physical-buffer admission failures, not recovered native return values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RsaDecodeSafetyError {
    InvalidInputLength,
    InvalidCapacity,
}

#[cfg(windows)]
struct AlgorithmHandle(NonNull<c_void>);

#[cfg(windows)]
impl AlgorithmHandle {
    fn rsa() -> Result<Self, PublicKeyImportError> {
        let mut handle = core::ptr::null_mut();
        // SAFETY: SDK constants are terminated UTF-16; handle is writable local
        // storage. This requests an independent SDK provider, not a game object.
        let status = unsafe {
            BCryptOpenAlgorithmProvider(&mut handle, BCRYPT_RSA_ALGORITHM, core::ptr::null(), 0)
        };
        if status < 0 {
            return Err(PublicKeyImportError::Api {
                operation: "BCryptOpenAlgorithmProvider",
                status,
            });
        }
        NonNull::new(handle)
            .map(Self)
            .ok_or(PublicKeyImportError::MissingHandle {
                operation: "BCryptOpenAlgorithmProvider",
            })
    }
}

#[cfg(windows)]
impl Drop for AlgorithmHandle {
    fn drop(&mut self) {
        // SAFETY: this handle came from our successful SDK open and is never
        // exposed, cloned or adopted from a caller. KeyHandle drops its key first.
        unsafe { BCryptCloseAlgorithmProvider(self.0.as_ptr(), 0) };
    }
}

#[cfg(windows)]
struct KeyHandle {
    key: NonNull<c_void>,
    _algorithm: Rc<AlgorithmHandle>,
}

#[cfg(windows)]
impl KeyHandle {
    fn export(&self, scratch: &mut [u8; EXPORT_SCRATCH_BYTES], reported: &mut u32) -> i32 {
        // SAFETY: owned key and retained algorithm remain alive; exact SDK output
        // extents, public blob only, no wrapping key or validation-disabling flags.
        unsafe {
            BCryptExportKey(
                self.key.as_ptr(),
                core::ptr::null_mut(),
                BCRYPT_RSAPUBLIC_BLOB,
                scratch.as_mut_ptr(),
                EXPORT_SCRATCH_BYTES as u32,
                reported,
                0,
            )
        }
    }

    /// R30's local RSA public operation; key and provider are Rust-owned.
    fn encrypt_local(
        &self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, RsaDecodeSafetyError> {
        if *count > buffer.len() as u64 {
            return Err(RsaDecodeSafetyError::InvalidInputLength);
        }
        if capacity > buffer.len() as u64 {
            return Err(RsaDecodeSafetyError::InvalidCapacity);
        }
        let mut empty_label = 0;
        let padding = oaep_sha256(&mut empty_label);
        let mut bytes = 0;
        // SAFETY: owned key and provider remain alive, both input/output
        // extents fit this allocation, and CNG permits identical pointers.
        let status = unsafe {
            BCryptEncrypt(
                self.key.as_ptr(),
                buffer.as_ptr(),
                *count as u32,
                (&padding as *const BCRYPT_OAEP_PADDING_INFO).cast(),
                core::ptr::null_mut(),
                0,
                buffer.as_mut_ptr(),
                capacity as u32,
                &mut bytes,
                BCRYPT_PAD_OAEP,
            )
        };
        if status as u32 == 0xc000_0023 {
            return Ok(3);
        }
        if status < 0 {
            return Ok(6);
        }
        *count = u64::from(bytes);
        Ok(0)
    }

    fn generate(algorithm: Rc<AlgorithmHandle>) -> Result<Self, ()> {
        let mut handle = core::ptr::null_mut();
        // SAFETY: live owned provider and writable local output. R26 explicitly
        // supplies 0x800 bits and flags0; RSA provider identity is our API policy.
        let status = unsafe { BCryptGenerateKeyPair(algorithm.0.as_ptr(), &mut handle, 2048, 0) };
        if status < 0 {
            return Err(());
        }
        let owned = Self {
            key: NonNull::new(handle).ok_or(())?,
            _algorithm: algorithm,
        };
        // SAFETY: uniquely owned generated key; finalize before publication/use.
        let status = unsafe { BCryptFinalizeKeyPair(owned.key.as_ptr(), 0) };
        if status < 0 {
            // The live generated key is destroyed here before returning failure.
            return Err(());
        }
        Ok(owned)
    }
}

#[cfg(windows)]
impl Drop for KeyHandle {
    fn drop(&mut self) {
        // SAFETY: successful import/generation gave this unique key owner. The
        // algorithm field remains alive until after this destructor completes.
        unsafe { BCryptDestroyKey(self.key.as_ptr()) };
    }
}

/// An imported RSA public key with exclusive ownership of both SDK handles.
///
/// No raw-handle constructor, Clone, Send or Sync implementation is supplied.
/// Drop attempts key destruction before closing the algorithm; SDK cleanup
/// return codes cannot be reported by Drop. This proves no native game lifetime.
pub struct OwnedRsaPublicKey {
    owned: KeyHandle,
}

fn word(blob: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(blob[offset..offset + 4].try_into().expect("checked header"))
}

fn valid_public_input(blob: &[u8]) -> bool {
    if !(24..=EXPORT_SCRATCH_BYTES).contains(&blob.len())
        || word(blob, 0) != BCRYPT_RSAPUBLIC_MAGIC
        || word(blob, 16) != 0
        || word(blob, 20) != 0
    {
        return false;
    }
    let exponent = u64::from(word(blob, 8));
    let modulus = u64::from(word(blob, 12));
    exponent != 0 && modulus != 0 && 24 + exponent + modulus == blob.len() as u64
}

impl OwnedRsaPublicKey {
    #[cfg(target_os = "linux")]
    pub fn from_public_blob(blob: &[u8]) -> Result<Self, PublicKeyImportError> {
        Ok(Self {
            owned: KeyHandle::import(blob)?,
        })
    }
    /// Admit one complete bounded SDK RSA-public blob, with no private fields.
    ///
    /// Exact size, public magic, nonempty components and zero prime lengths are
    /// this Rust API's admission policy. The SDK validates the imported key.
    /// These checks are not attributed to the recovered native producer.
    #[cfg(windows)]
    pub fn from_public_blob(blob: &[u8]) -> Result<Self, PublicKeyImportError> {
        if !valid_public_input(blob) {
            return Err(PublicKeyImportError::InvalidPublicBlob);
        }
        let algorithm = AlgorithmHandle::rsa()?;
        let mut handle = core::ptr::null_mut();
        // SAFETY: valid bounded input and output storage; algorithm is owned and
        // alive. Flags stay zero: validation is not disabled. The imported type
        // is public, so this API never adopts caller private-key material.
        let status = unsafe {
            BCryptImportKeyPair(
                algorithm.0.as_ptr(),
                core::ptr::null_mut(),
                BCRYPT_RSAPUBLIC_BLOB,
                &mut handle,
                blob.as_ptr(),
                blob.len() as u32,
                0,
            )
        };
        if status < 0 {
            return Err(PublicKeyImportError::Api {
                operation: "BCryptImportKeyPair",
                status,
            });
        }
        let key = NonNull::new(handle).ok_or(PublicKeyImportError::MissingHandle {
            operation: "BCryptImportKeyPair",
        })?;
        Ok(Self {
            owned: KeyHandle {
                key,
                _algorithm: Rc::new(algorithm),
            },
        })
    }

    /// Encrypt in place using the R30 SHA256 OAEP operation. Failure-side
    /// buffer effects are not rolled back; only success publishes the count.
    pub fn encrypt_local(
        &self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, RsaDecodeSafetyError> {
        self.owned.encrypt_local(buffer, count, capacity)
    }

    fn export(&self, scratch: &mut [u8; EXPORT_SCRATCH_BYTES], reported: &mut u32) -> i32 {
        self.owned.export(scratch, reported)
    }

    pub fn write_components(
        &self,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, RsaPublicSafetyError> {
        export_rsa_public(output, count, |scratch, reported| {
            self.export(scratch, reported)
        })
    }

    /// Write recovered public components and N89's local footer, not a packet.
    pub fn write_local_reply(
        &self,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u64, RsaPublicReplyError> {
        local_rsa_public_reply(output, count, |scratch, reported| {
            self.export(scratch, reported)
        })
    }
}

struct SlotBudget {
    capacity: usize,
    live: Cell<usize>,
}

struct Reservation(Rc<SlotBudget>);

impl Reservation {
    fn acquire(budget: &Rc<SlotBudget>) -> Option<Self> {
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

/// One independently imported public key and its owned bounded reservation.
///
/// SDK key destruction precedes release of the Rust reservation; neither is a
/// claim about the original native pool or its cleanup behavior.
pub struct OwnedBoundRsaPublicKey {
    owned: KeyHandle,
    _reservation: Reservation,
}

impl OwnedBoundRsaPublicKey {
    /// Encrypt in place with the R30 SHA256 OAEP operation and status map.
    pub fn encrypt_local(
        &self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, RsaDecodeSafetyError> {
        self.owned.encrypt_local(buffer, count, capacity)
    }
}

/// One finalized generated key, shared by binding slots without duplicating it.
///
/// Private material stays in the SDK. Only public serialization is exposed.
/// Fields drop in order: the SDK key, then its live-record reservation. Rc is a
/// Rust ownership policy, not a claim about native record+8 or its release code.
pub struct OwnedRsaKeyPair {
    owned: KeyHandle,
    _reservation: Reservation,
}

impl OwnedRsaKeyPair {
    #[cfg(target_os = "linux")]
    pub fn decode_local(
        &self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, RsaDecodeSafetyError> {
        self.owned.apply(buffer, count, capacity, true)
    }
    /// One in-place local RSA-OAEP/SHA256 decode with the retained status map.
    ///
    /// Input count and output capacity are separate bounded physical extents.
    /// The native ULONG narrowing is retained after Rust's physical admission.
    /// Only success publishes count. Failed SDK calls may have buffer effects;
    /// they are not rolled back. This is no packet or peer-key parser.
    #[cfg(windows)]
    pub fn decode_local(
        &self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, RsaDecodeSafetyError> {
        if *count > buffer.len() as u64 {
            return Err(RsaDecodeSafetyError::InvalidInputLength);
        }
        if capacity > buffer.len() as u64 {
            return Err(RsaDecodeSafetyError::InvalidCapacity);
        }
        let mut empty_label = 0;
        let padding = oaep_sha256(&mut empty_label);
        let mut bytes = 0;
        // SAFETY: owned finalized key and retained algorithm; initialized exact
        // SDK padding structure and ULONG. Both input and output extents fit
        // this single exclusive allocation, and CNG permits equal pointers.
        let status = unsafe {
            BCryptDecrypt(
                self.owned.key.as_ptr(),
                buffer.as_ptr(),
                *count as u32,
                (&padding as *const BCRYPT_OAEP_PADDING_INFO).cast(),
                core::ptr::null_mut(),
                0,
                buffer.as_mut_ptr(),
                capacity as u32,
                &mut bytes,
                BCRYPT_PAD_OAEP,
            )
        };
        if status as u32 == 0xc000_0023 {
            return Ok(3);
        }
        if status < 0 {
            return Ok(6);
        }
        *count = u64::from(bytes);
        Ok(0)
    }

    pub fn write_components(
        &self,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, RsaPublicSafetyError> {
        export_rsa_public(output, count, |scratch, reported| {
            self.owned.export(scratch, reported)
        })
    }

    pub fn write_local_reply(
        &self,
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u64, RsaPublicReplyError> {
        local_rsa_public_reply(output, count, |scratch, reported| {
            self.owned.export(scratch, reported)
        })
    }
}

/// Explicitly caller-bounded, single-thread-owned RSA generation provider.
///
/// Algorithm initialization and reservation lifetime are independent Rust
/// policies. Native R26 establishes 2048-bit generation, status/cleanup ordering
/// and same-record publication, not the algorithm at P+0x48, pool capacity or
/// successful native release. No ready/authentication assertion is made.
pub struct RsaBindingProvider {
    algorithm: Rc<AlgorithmHandle>,
    budget: Rc<SlotBudget>,
}

pub type RsaBindingContext<O> =
    crate::context_binding::BindingContext<Rc<OwnedRsaKeyPair>, Rc<OwnedRsaKeyPair>, O>;

impl RsaBindingProvider {
    pub fn new(capacity: usize) -> Result<Self, PublicKeyImportError> {
        Ok(Self {
            algorithm: Rc::new(AlgorithmHandle::rsa()?),
            budget: Rc::new(SlotBudget {
                capacity,
                live: Cell::new(0),
            }),
        })
    }

    pub fn capacity(&self) -> usize {
        self.budget.capacity
    }

    pub fn live_records(&self) -> usize {
        self.budget.live.get()
    }

    /// Reserve first, parse recovered local components, then import a public
    /// blob with SDK validation enabled. The output changes only on success.
    /// R30 evidence: ev_2ea16bec98db3b92bd6df009d0934a4a710d55f7b9d9ace364a784ba810fbac2.
    pub fn import_components(
        &self,
        input: &[u8],
        output: &mut Option<OwnedBoundRsaPublicKey>,
    ) -> Result<u32, crate::rsa_components::RsaComponentsSafetyError> {
        let Some(reservation) = Reservation::acquire(&self.budget) else {
            return Ok(2);
        };
        let mut blob = [0_u8; 1024];
        let Some(length) = crate::rsa_components::public_blob_from_components(input, &mut blob)?
        else {
            return Ok(4);
        };
        #[cfg(target_os = "linux")]
        {
            let Ok(owned) = KeyHandle::import(&blob[..length]) else {
                return Ok(6);
            };
            *output = Some(OwnedBoundRsaPublicKey {
                owned,
                _reservation: reservation,
            });
        }
        #[cfg(windows)]
        {
        let mut handle = core::ptr::null_mut();
        // SAFETY: caller-bounded public blob and a live owned RSA provider;
        // wrapping key is null and flags remain zero, retaining SDK validation.
        let status = unsafe {
            BCryptImportKeyPair(
                self.algorithm.0.as_ptr(),
                core::ptr::null_mut(),
                BCRYPT_RSAPUBLIC_BLOB,
                &mut handle,
                blob.as_ptr(),
                length as u32,
                0,
            )
        };
        if status < 0 {
            return Ok(6);
        }
        let Some(key) = NonNull::new(handle) else {
            return Ok(6);
        };
        *output = Some(OwnedBoundRsaPublicKey {
            owned: KeyHandle {
                key,
                _algorithm: self.algorithm.clone(),
            },
            _reservation: reservation,
        });
        }
        Ok(0)
    }

    fn provision_with<F>(
        &self,
        left: &mut Option<Rc<OwnedRsaKeyPair>>,
        right: &mut Option<Rc<OwnedRsaKeyPair>>,
        generate: F,
    ) -> u64
    where
        F: FnOnce(Rc<AlgorithmHandle>) -> Result<KeyHandle, ()>,
    {
        let Some(reservation) = Reservation::acquire(&self.budget) else {
            return 2;
        };
        let Ok(owned) = generate(self.algorithm.clone()) else {
            return 6;
        };
        let key = Rc::new(OwnedRsaKeyPair {
            owned,
            _reservation: reservation,
        });
        *left = Some(key.clone());
        *right = Some(key);
        0
    }

    /// Generate/finalize once, publishing the same owner to left then right.
    ///
    /// Exhaustion returns2 before generation. Generation/finalization failures
    /// return6, preserve both output slots and release the reservation. Defensive
    /// successful-API/null-handle rejection also returns6; native R26 has no such
    /// check. Drop cleanup results are unobserved, not proof of SDK handle census.
    pub fn provision(
        &self,
        left: &mut Option<Rc<OwnedRsaKeyPair>>,
        right: &mut Option<Rc<OwnedRsaKeyPair>>,
    ) -> u64 {
        self.provision_with(left, right, KeyHandle::generate)
    }

    /// Compose genuine provisioning with the recovered R24 binding guard.
    pub fn bind<O: Copy>(&self, binding: &mut RsaBindingContext<O>, owner: O) -> u64 {
        binding.bind_with(owner, |left, right| self.provision(left, right))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use windows_sys::Win32::Security::Cryptography::{
        BCryptEncrypt, BCryptFinalizeKeyPair, BCryptGenerateKeyPair,
    };

    #[test]
    fn recovered_public_components_import_and_encrypt_with_owned_keys() {
        let source_provider = RsaBindingProvider::new(1).expect("source RSA provider");
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(source_provider.bind(&mut binding, 9_u32), 0);
        let private = binding.right().expect("generated key");
        let mut components = [0_u8; EXPORT_SCRATCH_BYTES];
        let mut component_count = components.len() as u64;
        assert_eq!(
            private.write_components(&mut components, &mut component_count),
            Ok(0)
        );

        let peer_provider = RsaBindingProvider::new(2).expect("peer RSA provider");
        let mut imported = None;
        assert_eq!(
            peer_provider.import_components(&components[..component_count as usize], &mut imported),
            Ok(0)
        );
        assert_eq!(peer_provider.live_records(), 1);
        let bound = imported.as_ref().expect("owned imported public key");
        let plain = b"bounded owned OAEP sample";
        let mut buffer = [0_u8; EXPORT_SCRATCH_BYTES];
        buffer[..plain.len()].copy_from_slice(plain);
        let mut count = plain.len() as u64;
        assert_eq!(
            bound.encrypt_local(&mut buffer, &mut count, EXPORT_SCRATCH_BYTES as u64),
            Ok(0)
        );
        assert_eq!(count, 256);
        assert_eq!(
            private.decode_local(&mut buffer, &mut count, EXPORT_SCRATCH_BYTES as u64),
            Ok(0)
        );
        assert_eq!(count, plain.len() as u64);
        assert_eq!(&buffer[..plain.len()], plain);

        // Independently test the existing directly imported public owner.
        let mut blob = [0_u8; EXPORT_SCRATCH_BYTES];
        let mut blob_len = 0;
        assert!(private.owned.export(&mut blob, &mut blob_len) >= 0);
        let direct = OwnedRsaPublicKey::from_public_blob(&blob[..blob_len as usize])
            .expect("direct public owner");
        buffer.fill(0);
        buffer[..plain.len()].copy_from_slice(plain);
        count = plain.len() as u64;
        assert_eq!(
            direct.encrypt_local(&mut buffer, &mut count, EXPORT_SCRATCH_BYTES as u64),
            Ok(0)
        );
        assert_eq!(
            private.decode_local(&mut buffer, &mut count, EXPORT_SCRATCH_BYTES as u64),
            Ok(0)
        );
        assert_eq!(count, plain.len() as u64);
        assert_eq!(&buffer[..plain.len()], plain);

        buffer.fill(0);
        buffer[..plain.len()].copy_from_slice(plain);
        count = plain.len() as u64;
        assert_eq!(bound.encrypt_local(&mut buffer, &mut count, 1), Ok(3));
        assert_eq!(count, plain.len() as u64);
        count = EXPORT_SCRATCH_BYTES as u64 + 1;
        assert_eq!(
            bound.encrypt_local(&mut buffer, &mut count, 1),
            Err(RsaDecodeSafetyError::InvalidInputLength)
        );
        count = plain.len() as u64;
        assert_eq!(
            direct.encrypt_local(&mut buffer, &mut count, EXPORT_SCRATCH_BYTES as u64 + 1),
            Err(RsaDecodeSafetyError::InvalidCapacity)
        );
        assert_eq!(count, plain.len() as u64);
        // SDK failure buffer contents are deliberately not asserted.
    }

    #[test]
    fn component_import_reserves_before_validation_and_releases_failures() {
        let source = RsaBindingProvider::new(1).unwrap();
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(source.bind(&mut binding, 1_u32), 0);
        let mut components = [0_u8; EXPORT_SCRATCH_BYTES];
        let mut len = components.len() as u64;
        assert_eq!(
            binding
                .right()
                .unwrap()
                .write_components(&mut components, &mut len),
            Ok(0)
        );

        let provider = RsaBindingProvider::new(2).unwrap();
        let mut output = None;
        assert_eq!(
            provider.import_components(&components[..len as usize], &mut output),
            Ok(0)
        );
        let exported = |key: &OwnedBoundRsaPublicKey| {
            let mut blob = [0; EXPORT_SCRATCH_BYTES];
            assert_eq!(key.owned.export(&mut blob, &mut 0), 0);
            blob
        };
        let original = exported(output.as_ref().unwrap());
        assert_eq!(provider.import_components(&[], &mut output), Ok(4));
        assert_eq!(provider.live_records(), 1);
        assert_eq!(exported(output.as_ref().unwrap()), original);
        // Parser admits this layout; CNG flags=0 rejects the invalid key.
        let sdk_invalid = [0, 0, 0, 0, 0, 0, 0, 1, 1];
        assert_eq!(provider.import_components(&sdk_invalid, &mut output), Ok(6));
        assert_eq!(provider.live_records(), 1);
        assert_eq!(exported(output.as_ref().unwrap()), original);
        let mut other = None;
        assert_eq!(
            provider.import_components(&components[..len as usize], &mut other),
            Ok(0)
        );
        assert_eq!(provider.live_records(), 2);
        assert_eq!(provider.import_components(&[], &mut output), Ok(2));
        assert_eq!(exported(output.as_ref().unwrap()), original);
        drop(other);
        assert_eq!(provider.live_records(), 1);
        drop(output);
        assert_eq!(provider.live_records(), 0);
    }

    #[test]
    #[cfg(windows)]
    fn rsa_decoded_material_installs_actual_receive_key() {
        use crate::peer_keys_windows::{PeerKeyProvider, fixtures};
        use crate::receive_crypto_windows::HashMode;
        let rsa = RsaBindingProvider::new(1).unwrap();
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(rsa.bind(&mut binding, 1_u32), 0);
        let key = binding.right().unwrap();
        let mut plain = fixtures::material().to_vec();
        plain.extend_from_slice(&[0x20, 72]);
        let mut empty_label = 0;
        let padding = oaep_sha256(&mut empty_label);
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut local = [0; 512];
            let mut size = 0;
            // SAFETY: generated owned RSA handle, exact known synthetic material
            // and physical output, SDK OAEP structure with no label or IV.
            let status = unsafe {
                BCryptEncrypt(
                    key.owned.key.as_ptr(),
                    plain.as_ptr(),
                    plain.len() as u32,
                    (&padding as *const BCRYPT_OAEP_PADDING_INFO).cast(),
                    core::ptr::null_mut(),
                    0,
                    local.as_mut_ptr(),
                    local.len() as u32,
                    &mut size,
                    BCRYPT_PAD_OAEP,
                )
            };
            assert!(status >= 0);
            let mut count = u64::from(size);
            assert_eq!(key.decode_local(&mut local, &mut count, 512), Ok(0));
            assert_eq!(count, 74);
            let mut payload = 999;
            assert_eq!(
                crate::local_receive::local_receive_postprocess(2, &local, count, &mut payload),
                Ok(1)
            );
            assert_eq!(payload, 72);
            let mut provider = PeerKeyProvider::new(1, mode).unwrap();
            let mut installed = None;
            assert_eq!(
                provider.import(&local[..payload as usize], &mut installed),
                0
            );
            let mut output = [0xaa; 128];
            let mut count = output.len() as u64;
            assert_eq!(
                installed.as_mut().unwrap().process_local_receive(
                    5,
                    &fixtures::ciphertext(),
                    &mut output,
                    &mut count
                ),
                Ok(0)
            );
            assert_eq!(count, 62);
            assert!(output[..64] == fixtures::plaintext());
            // This proves actual local API composition, not state4 publication,
            // a handshake reply, network admission or original-client traffic.
        }
    }

    #[test]
    #[cfg(windows)]
    fn generated_key_decodes_oaep_and_validates_local_type_two() {
        let provider = RsaBindingProvider::new(1).unwrap();
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(provider.bind(&mut binding, 1_u32), 0);
        let key = binding.right().unwrap();
        // Synthetic local content, not a proposed peer key record format.
        let plain = b"owned local OAEP input\x20\x16";
        assert_eq!(plain.len() - 2, 0x16);
        let mut empty_label = 0;
        let padding = oaep_sha256(&mut empty_label);
        let mut cipher = [0_u8; EXPORT_SCRATCH_BYTES];
        let mut cipher_len = 0;
        // SAFETY: actual owned RSA key, exact known plaintext/cipher extents and
        // SDK OAEP structure; this encrypts with its public component only.
        let status = unsafe {
            BCryptEncrypt(
                key.owned.key.as_ptr(),
                plain.as_ptr(),
                plain.len() as u32,
                (&padding as *const BCRYPT_OAEP_PADDING_INFO).cast(),
                core::ptr::null_mut(),
                0,
                cipher.as_mut_ptr(),
                cipher.len() as u32,
                &mut cipher_len,
                BCRYPT_PAD_OAEP,
            )
        };
        assert!(status >= 0);
        assert_eq!(cipher_len, 256);
        let mut decoded = cipher;
        let mut count = u64::from(cipher_len);
        assert_eq!(key.decode_local(&mut decoded, &mut count, 128), Ok(0));
        assert_eq!(count, plain.len() as u64);
        assert!(decoded[..plain.len()] == *plain);
        let mut payload = 777;
        assert_eq!(
            crate::local_receive::local_receive_postprocess(2, &decoded, count, &mut payload),
            Ok(1)
        );
        assert_eq!(payload, 0x16);

        let mut short = cipher;
        count = u64::from(cipher_len);
        assert_eq!(key.decode_local(&mut short, &mut count, 1), Ok(3));
        assert_eq!(count, u64::from(cipher_len));
        let mut invalid = [0; EXPORT_SCRATCH_BYTES];
        count = u64::from(cipher_len);
        assert_eq!(key.decode_local(&mut invalid, &mut count, 128), Ok(6));
        assert_eq!(count, u64::from(cipher_len));
        // Failure buffer effects remain deliberately unasserted.
        count = EXPORT_SCRATCH_BYTES as u64 + 1;
        assert_eq!(
            key.decode_local(&mut invalid, &mut count, 1),
            Err(RsaDecodeSafetyError::InvalidInputLength)
        );
        count = 256;
        assert_eq!(
            key.decode_local(&mut invalid, &mut count, EXPORT_SCRATCH_BYTES as u64 + 1),
            Err(RsaDecodeSafetyError::InvalidCapacity)
        );
        assert_eq!(count, 256);
    }

    #[test]
    fn generated_shared_binding_exports_and_reserves_until_last_owner() {
        let provider = RsaBindingProvider::new(1).expect("open bounded RSA provider");
        assert_eq!(provider.capacity(), 1);
        let mut binding = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(provider.bind(&mut binding, 7_u32), 0);
        assert_eq!(binding.flag_byte(), 1);
        assert_eq!(binding.owner(), Some(7));
        let left = binding.left().unwrap();
        let right = binding.right().unwrap();
        assert!(
            Rc::ptr_eq(left, right),
            "slots must share one generated key"
        );
        assert_eq!(provider.live_records(), 1);

        // Independent SDK public-key consumer after real generation, binding,
        // serialization and local footer; never export private material.
        let mut blob = [0; EXPORT_SCRATCH_BYTES];
        let mut bytes = 0;
        assert!(right.owned.export(&mut blob, &mut bytes) >= 0);
        assert_eq!(word(&blob, 4), 2048);
        assert_eq!(word(&blob, 12), 256);
        let payload = 8 + word(&blob, 8) as usize + word(&blob, 12) as usize;
        let mut reply = [0xaa; EXPORT_SCRATCH_BYTES];
        let mut count = reply.len() as u64;
        assert_eq!(right.write_local_reply(&mut reply, &mut count), Ok(0));
        assert_eq!(count, (payload + 2) as u64);
        assert_eq!(reply[payload], 0x10 | ((payload >> 8) as u8 & 15));
        assert_eq!(reply[payload + 1], payload as u8);
        let mut reconstructed = blob;
        reconstructed[24..bytes as usize].copy_from_slice(&reply[8..payload]);
        let public = OwnedRsaPublicKey::from_public_blob(&reconstructed[..bytes as usize])
            .expect("SDK accepts formatted generated public key");
        let mut components = [0; EXPORT_SCRATCH_BYTES];
        let mut component_count = components.len() as u64;
        assert_eq!(
            public.write_components(&mut components, &mut component_count),
            Ok(0)
        );
        assert_eq!(component_count, payload as u64);
        assert!(components[..payload] == reply[..payload]);

        let retained = left.clone();
        assert_eq!(provider.bind(&mut binding, 8), 6);
        let mut next = RsaBindingContext::from_parts(0, None, None, None);
        assert_eq!(provider.bind(&mut next, 9), 2);
        assert_eq!(next.flag_byte(), 0);
        assert!(next.owner().is_none() && next.left().is_none() && next.right().is_none());
        drop(binding);
        assert_eq!(provider.live_records(), 1, "external owner still holds key");
        assert_eq!(provider.bind(&mut next, 9), 2);
        drop(retained);
        assert_eq!(provider.live_records(), 0);
        assert_eq!(provider.bind(&mut next, 9), 0);
        let budget = provider.budget.clone();
        drop(provider);
        // Algorithm and reservation outlive the provider through their key owner.
        count = reply.len() as u64;
        assert_eq!(
            next.right()
                .unwrap()
                .write_local_reply(&mut reply, &mut count),
            Ok(0)
        );
        drop(next);
        assert_eq!(budget.live.get(), 0);
    }

    #[test]
    fn creation_failure_restores_budget_and_preserves_existing_slot_owners() {
        let provider = RsaBindingProvider::new(2).unwrap();
        let mut left = None;
        let mut right = None;
        assert_eq!(provider.provision(&mut left, &mut right), 0);
        let original = left.as_ref().unwrap().clone();
        let called = Cell::new(0);
        assert_eq!(
            provider.provision_with(&mut left, &mut right, |_| {
                called.set(called.get() + 1);
                assert_eq!(provider.live_records(), 2, "reserve before creation");
                Err(())
            }),
            6
        );
        assert_eq!(called.get(), 1);
        assert_eq!(provider.live_records(), 1);
        assert!(Rc::ptr_eq(left.as_ref().unwrap(), &original));
        assert!(Rc::ptr_eq(right.as_ref().unwrap(), &original));
        drop((left, right, original));
        assert_eq!(provider.live_records(), 0);

        let zero = RsaBindingProvider::new(0).unwrap();
        let mut left = None;
        let mut right = None;
        assert_eq!(
            zero.provision_with(&mut left, &mut right, |_| {
                panic!("exhaustion must not call SDK creator")
            }),
            2
        );
        assert_eq!(zero.live_records(), 0);
        assert!(left.is_none() && right.is_none());
    }

    #[cfg(target_os = "linux")]
    fn test_public_blob() -> ([u8; EXPORT_SCRATCH_BYTES], usize) {
        let key = KeyHandle::generate(Rc::new(AlgorithmHandle)).unwrap();
        let mut blob = [0; EXPORT_SCRATCH_BYTES];
        let mut size = 0;
        assert_eq!(key.export(&mut blob, &mut size), 0);
        (blob, size as usize)
    }

    // SDK-only disposable input. 2048 bits is a test choice, not a DayZ setting.
    #[cfg(windows)]
    fn test_public_blob() -> ([u8; EXPORT_SCRATCH_BYTES], usize) {
        let algorithm = AlgorithmHandle::rsa().expect("open test RSA provider");
        let mut handle = core::ptr::null_mut();
        // SAFETY: owned live provider and writable output, with explicit test bits.
        let status = unsafe { BCryptGenerateKeyPair(algorithm.0.as_ptr(), &mut handle, 2048, 0) };
        assert!(status >= 0, "generate disposable SDK key: {status}");
        let key = KeyHandle {
            key: NonNull::new(handle).expect("SDK generated handle"),
            _algorithm: Rc::new(algorithm),
        };
        // SAFETY: uniquely owned generated key; finalize before export.
        let status = unsafe { BCryptFinalizeKeyPair(key.key.as_ptr(), 0) };
        assert!(status >= 0, "finalize disposable SDK key: {status}");
        let mut blob = [0; EXPORT_SCRATCH_BYTES];
        let mut bytes = 0;
        // SAFETY: owned finalized key and exact fixed public-output storage.
        let status = unsafe {
            BCryptExportKey(
                key.key.as_ptr(),
                core::ptr::null_mut(),
                BCRYPT_RSAPUBLIC_BLOB,
                blob.as_mut_ptr(),
                EXPORT_SCRATCH_BYTES as u32,
                &mut bytes,
                0,
            )
        };
        assert!(status >= 0, "export disposable SDK public key: {status}");
        assert!((24..=EXPORT_SCRATCH_BYTES).contains(&(bytes as usize)));
        // Private material stayed in the temporary SDK handle, destroyed here.
        (blob, bytes as usize)
    }

    #[test]
    fn sdk_public_key_survives_components_footer_and_reimport() {
        let (blob, size) = test_public_blob();
        let key = OwnedRsaPublicKey::from_public_blob(&blob[..size])
            .unwrap_or_else(|e| panic!("import disposable public key: {e:?}"));
        let exponent = word(&blob, 8) as usize;
        let modulus = word(&blob, 12) as usize;
        let payload = 8 + exponent + modulus;
        let mut output = [0xaa; EXPORT_SCRATCH_BYTES];
        let mut count = output.len() as u64;
        assert_eq!(key.write_components(&mut output, &mut count), Ok(0));
        assert_eq!(count, payload as u64);
        assert!(output[..4] == (exponent as u32).to_be_bytes());
        assert!(output[4..8] == (modulus as u32).to_be_bytes());
        assert!(
            output[8..payload] == blob[24..size],
            "public components changed"
        );
        assert!(output[payload..].iter().all(|&b| b == 0xaa));
        let components = output;

        output.fill(0xaa);
        count = output.len() as u64;
        assert_eq!(key.write_local_reply(&mut output, &mut count), Ok(0));
        assert_eq!(count, (payload + 2) as u64);
        assert!(output[..payload] == components[..payload]);
        assert_eq!(output[payload], 0x10 | ((payload >> 8) as u8 & 15));
        assert_eq!(output[payload + 1], payload as u8);
        assert!(output[payload + 2..].iter().all(|&b| b == 0xaa));

        // Independent SDK consumer accepts the public components after they
        // traveled through the recovered formatter/footer. No key bytes logged.
        let mut reconstructed = [0; EXPORT_SCRATCH_BYTES];
        reconstructed[..24].copy_from_slice(&blob[..24]);
        reconstructed[24..size].copy_from_slice(&output[8..payload]);
        let imported = OwnedRsaPublicKey::from_public_blob(&reconstructed[..size])
            .unwrap_or_else(|e| panic!("SDK reimport of formatted components: {e:?}"));
        let mut again = [0xaa; EXPORT_SCRATCH_BYTES];
        let mut again_count = again.len() as u64;
        assert_eq!(
            imported.write_components(&mut again, &mut again_count),
            Ok(0)
        );
        assert_eq!(again_count, payload as u64);
        assert!(again[..payload] == components[..payload]);

        // Producer succeeds before the outer helper discovers suffix shortage.
        output.fill(0xaa);
        count = payload as u64;
        assert_eq!(key.write_local_reply(&mut output, &mut count), Ok(3));
        assert_eq!(count, payload as u64);
        assert!(output[..payload] == components[..payload]);
        assert!(output[payload..].iter().all(|&b| b == 0xaa));
        output.fill(0xaa);
        count = (payload - 1) as u64;
        assert_eq!(key.write_components(&mut output, &mut count), Ok(3));
        assert_eq!(count, (payload - 1) as u64);
        assert!(output.iter().all(|&b| b == 0xaa));

        // Real Rust-owned SDK material can live in the recovered binding seam.
        // This callback provisions our already-imported key; it is not the
        // unrecovered native provider slot+0x38 or a session-key-generation policy.
        let mut binding =
            crate::context_binding::BindingContext::<(), OwnedRsaPublicKey, u64>::from_parts(
                0, None, None, None,
            );
        assert_eq!(
            binding.bind_with(7, |_, right| {
                *right = Some(key);
                0
            }),
            0
        );
        assert_eq!(binding.flag_byte(), 1);
        assert_eq!(binding.owner(), Some(7));
        output.fill(0xaa);
        count = output.len() as u64;
        assert_eq!(
            binding
                .right()
                .unwrap()
                .write_local_reply(&mut output, &mut count),
            Ok(0)
        );
        assert_eq!(count, (payload + 2) as u64);
        assert!(output[..payload] == components[..payload]);
        assert_eq!(binding.bind_with(8, |_, _| panic!("already bound")), 6);
        assert_eq!(binding.owner(), Some(7));
    }

    #[test]
    fn import_admission_excludes_private_truncated_and_oversized_input() {
        let mut blob = [0; 27];
        blob[..4].copy_from_slice(&BCRYPT_RSAPUBLIC_MAGIC.to_le_bytes());
        blob[8..12].copy_from_slice(&1_u32.to_le_bytes());
        blob[12..16].copy_from_slice(&2_u32.to_le_bytes());
        assert!(valid_public_input(&blob));
        assert!(!valid_public_input(&blob[..26]));
        assert!(!valid_public_input(&[0; EXPORT_SCRATCH_BYTES + 1]));
        blob[16] = 1;
        assert!(!valid_public_input(&blob));
        assert!(matches!(
            OwnedRsaPublicKey::from_public_blob(&blob),
            Err(PublicKeyImportError::InvalidPublicBlob)
        ));
        blob[16] = 0;
        blob[0] ^= 1;
        assert!(matches!(
            OwnedRsaPublicKey::from_public_blob(&blob),
            Err(PublicKeyImportError::InvalidPublicBlob)
        ));
    }
}
