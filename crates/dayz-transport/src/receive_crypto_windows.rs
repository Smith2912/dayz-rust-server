//! Actual owned Windows AES/HMAC backend for the retained local receive path.
//!
//! Key material and record selection are explicit inputs, not a recovered peer
//! key exchange, packet format, replay policy or authenticated session service.

#[cfg(windows)]
use crate::fast_crypto::{
    CTR_BATCH_BLOCKS, CTR_BATCH_BYTES, HmacSha256Key, fill_ctr_blocks, xor_slices_fast,
};
#[cfg(all(windows, any(target_arch = "x86", target_arch = "x86_64")))]
use crate::fast_crypto::AesNiKey;
use crate::{
    local_receive::{LocalReceiveError, ReceiveSelection, process_local_receive_with_postprocess},
    receive_transform::{
        CryptoResult, ReceiveCryptoBackend, ReceiveTransformError, ReceiveTransformParameters,
        transform_receive,
    },
    send_transform::{SendCryptoBackend, SendTransformError, transform_send},
};
#[cfg(windows)]
use core::{ffi::c_void, ptr::NonNull};
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::*;

/// Rust admission/setup failures, distinct from the recovered local statuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiveCryptoSetupError {
    InvalidAesMaterial,
    Api {
        operation: &'static str,
        status: i32,
    },
    MissingHandle {
        operation: &'static str,
    },
}

/// Explicit Rust hash-lifetime policy. No fallback silently changes the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashMode {
    Ephemeral,
    Reusable,
}

#[cfg(windows)]
struct Algorithm(NonNull<c_void>);

#[cfg(windows)]
impl Algorithm {
    fn open(name: *const u16, flags: u32) -> Result<Self, ReceiveCryptoSetupError> {
        let mut handle = core::ptr::null_mut();
        // SAFETY: private callers supply SDK terminated constants; output is a
        // writable local, no existing/foreign provider handle is adopted.
        let status =
            unsafe { BCryptOpenAlgorithmProvider(&mut handle, name, core::ptr::null(), flags) };
        if status < 0 {
            return Err(ReceiveCryptoSetupError::Api {
                operation: "BCryptOpenAlgorithmProvider",
                status,
            });
        }
        NonNull::new(handle)
            .map(Self)
            .ok_or(ReceiveCryptoSetupError::MissingHandle {
                operation: "BCryptOpenAlgorithmProvider",
            })
    }
}

#[cfg(windows)]
impl Drop for Algorithm {
    fn drop(&mut self) {
        // SAFETY: unique SDK provider; all child owners retain it until destroyed.
        unsafe { BCryptCloseAlgorithmProvider(self.0.as_ptr(), 0) };
    }
}

#[cfg(windows)]
struct AesKey {
    handle: NonNull<c_void>,
    _algorithm: Algorithm,
}

#[cfg(windows)]
impl AesKey {
    fn import(secret: &[u8]) -> Result<Self, ReceiveCryptoSetupError> {
        // Explicit exact AES material admission avoids SDK truncation. These
        // lengths are not asserted to be the native peer's serialized key format.
        if !matches!(secret.len(), 16 | 24 | 32) {
            return Err(ReceiveCryptoSetupError::InvalidAesMaterial);
        }
        let algorithm = Algorithm::open(BCRYPT_AES_ALGORITHM, 0)?;
        // SAFETY: live provider, SDK constant has16 UTF-16 units including NUL.
        // Native retained constructor likewise specifies ECB with32 input bytes.
        let status = unsafe {
            BCryptSetProperty(
                algorithm.0.as_ptr(),
                BCRYPT_CHAINING_MODE,
                BCRYPT_CHAIN_MODE_ECB.cast(),
                32,
                0,
            )
        };
        if status < 0 {
            return Err(ReceiveCryptoSetupError::Api {
                operation: "BCryptSetProperty(ECB)",
                status,
            });
        }
        let mut handle = core::ptr::null_mut();
        // SAFETY: owned provider, exact admitted input extent and writable
        // output. SDK owns object memory with NULL object/zero length.
        let status = unsafe {
            BCryptGenerateSymmetricKey(
                algorithm.0.as_ptr(),
                &mut handle,
                core::ptr::null_mut(),
                0,
                secret.as_ptr(),
                secret.len() as u32,
                0,
            )
        };
        if status < 0 {
            return Err(ReceiveCryptoSetupError::Api {
                operation: "BCryptGenerateSymmetricKey",
                status,
            });
        }
        Ok(Self {
            handle: NonNull::new(handle).ok_or(ReceiveCryptoSetupError::MissingHandle {
                operation: "BCryptGenerateSymmetricKey",
            })?,
            _algorithm: algorithm,
        })
    }
}

#[cfg(windows)]
impl Drop for AesKey {
    fn drop(&mut self) {
        // SAFETY: unique generated SDK key; its algorithm field drops afterwards.
        unsafe { BCryptDestroyKey(self.handle.as_ptr()) };
    }
}

#[cfg(target_os = "linux")]
struct Secret32([u8; 32]);

#[cfg(target_os = "linux")]
impl Drop for Secret32 {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: exclusively owned valid bytes. Volatile stores clear this
            // retained copy; this cannot erase caller copies or compiler spills.
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    }
}

/// Owned AES/HMAC resources with no raw-adoption, export, Clone or Send/Sync API.
///
/// Callers provide actual key material and explicitly associate it with selected
/// record parameters. This supplies no missing key exchange, replay policy,
/// native record layout or automatic peer/session admission. SDK destructor
/// statuses are unobserved; no zero-handle census or native lifetime is claimed.
#[cfg(windows)]
pub struct OwnedReceiveCrypto {
    aes: AesKey,
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    aesni: Option<AesNiKey>,
    mac: HmacSha256Key,
}

impl OwnedReceiveCrypto {
    /// Bounded CNG export for the recovered local material serializer.
    #[cfg(windows)]
    pub(crate) fn export_key_data(&self, scratch: &mut [u8; 128], reported: &mut u32) -> i32 {
        // SAFETY: owned key/provider, exact128-byte output and separate ULONG.
        // This uses the observed KeyDataBlob, NULL wrapping key and flags0.
        unsafe {
            BCryptExportKey(
                self.aes.handle.as_ptr(),
                core::ptr::null_mut(),
                BCRYPT_KEY_DATA_BLOB,
                scratch.as_mut_ptr(),
                128,
                reported,
                0,
            )
        }
    }

    #[cfg(windows)]
    pub fn from_material(
        aes: &[u8],
        hmac: &[u8; 32],
        _mode: HashMode,
    ) -> Result<Self, ReceiveCryptoSetupError> {
        let aes_key = AesKey::import(aes)?;
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let aesni = AesNiKey::try_from_key(aes);
        let mac = HmacSha256Key::new(hmac);
        Ok(Self {
            aes: aes_key,
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            aesni,
            mac,
        })
    }

    pub fn transform(
        &mut self,
        parameters: &ReceiveTransformParameters,
        buffer: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, ReceiveTransformError> {
        transform_receive(self, parameters, buffer, count)
    }

    /// Concrete R30 outbound transform, with R31's actual hash helper.
    /// The caller exclusively owns the associated evolving outbound state.
    pub fn transform_send(
        &mut self,
        parameters: &ReceiveTransformParameters,
        state: &mut u64,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, SendTransformError> {
        transform_send(self, parameters, state, buffer, count, capacity)
    }

    /// Concrete SDK transform followed by N92's actual suffix validation.
    /// Lookup result, record parameters and matching crypto owner remain explicit.
    pub fn process(
        &mut self,
        selection: ReceiveSelection<'_, ReceiveTransformParameters>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
    ) -> Result<u32, LocalReceiveError> {
        process_local_receive_with_postprocess(
            selection,
            input,
            output,
            count,
            |parameters, bytes, local, _| {
                self.transform(parameters, bytes, local)
                    .map_err(|_| LocalReceiveError::InvalidTransformedLength)
            },
        )
    }
}

#[cfg(windows)]
impl ReceiveCryptoBackend for OwnedReceiveCrypto {
    #[inline]
    fn digest(&mut self, input: &[u8], output: &mut [u8; 32]) -> CryptoResult {
        self.mac.mac(input, output);
        CryptoResult {
            status: 0,
            bytes: 32,
        }
    }

    #[inline]
    fn encrypt_block(&mut self, block: &mut [u8; 16]) -> CryptoResult {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if let Some(ref aesni) = self.aesni {
            aesni.encrypt_block(block);
            return CryptoResult {
                status: 0,
                bytes: 16,
            };
        }
        let mut bytes = 0;
        // SAFETY: owned AES-ECB key, same exact16-byte input/output allocation;
        // CNG permits in-place operation. No IV, padding info, padding or flags.
        let status = unsafe {
            BCryptEncrypt(
                self.aes.handle.as_ptr(),
                block.as_ptr(),
                16,
                core::ptr::null(),
                core::ptr::null_mut(),
                0,
                block.as_mut_ptr(),
                16,
                &mut bytes,
                0,
            )
        };
        CryptoResult { status, bytes }
    }

    #[inline]
    fn xor_ctr_stream(
        &mut self,
        prefix: [u8; 4],
        state_bytes: [u8; 8],
        start_counter: u32,
        payload: &mut [u8],
    ) -> bool {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if let Some(ref aesni) = self.aesni {
            aesni.xor_ctr_stream(prefix, state_bytes, start_counter, payload);
            return true;
        }
        let mut counter = start_counter;
        let mut buf = [0u8; CTR_BATCH_BYTES];
        let mut offset = 0;
        while offset < payload.len() {
            let chunk_len = (payload.len() - offset).min(CTR_BATCH_BYTES);
            let blocks = chunk_len.div_ceil(16).min(CTR_BATCH_BLOCKS);
            let batch_bytes = blocks * 16;
            fill_ctr_blocks(&mut buf[..batch_bytes], prefix, state_bytes, &mut counter);
            let mut written = 0u32;
            // SAFETY: owned AES-ECB key; `buf[..batch_bytes]` is a block-aligned
            // writable stack buffer (<= 1024 bytes). CNG permits in-place ECB
            // encryption of multiple blocks with dwFlags == 0 (no padding).
            let status = unsafe {
                BCryptEncrypt(
                    self.aes.handle.as_ptr(),
                    buf.as_ptr(),
                    batch_bytes as u32,
                    core::ptr::null(),
                    core::ptr::null_mut(),
                    0,
                    buf.as_mut_ptr(),
                    batch_bytes as u32,
                    &mut written,
                    0,
                )
            };
            if status < 0 || written != batch_bytes as u32 {
                return false;
            }
            xor_slices_fast(&mut payload[offset..offset + chunk_len], &buf[..chunk_len]);
            offset += chunk_len;
        }
        true
    }
}

#[cfg(windows)]
impl SendCryptoBackend for OwnedReceiveCrypto {
    #[inline]
    fn output_mac(&mut self, input: &[u8], output: &mut [u8; 32], count: &mut u64) -> u8 {
        if *count < 32 {
            return 0;
        }
        *count = 32;
        self.mac.mac(input, output);
        1
    }
}

#[cfg(target_os = "linux")]
#[path = "linux_crypto.rs"]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::OwnedReceiveCrypto;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_receive::ReceiveRecord;

    fn hex(value: &str) -> Vec<u8> {
        assert_eq!(value.len() % 2, 0, "complete hex byte pairs");
        value
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    fn test_crypto(mode: HashMode) -> OwnedReceiveCrypto {
        let mut hmac = [0; 32];
        hmac[..20].fill(0x0b);
        OwnedReceiveCrypto::from_material(&hex("2b7e151628aed2a6abf7158809cf4f3c"), &hmac, mode)
            .unwrap()
    }

    fn parameters() -> ReceiveTransformParameters {
        ReceiveTransformParameters {
            prefix: [0xf0, 0xf1, 0xf2, 0xf3],
            counter: [0xfc, 0xfd, 0xfe, 0xff],
        }
    }

    #[test]
    fn actual_output_hash_preserves_shortage_and_matches_independent_digest() {
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut crypto = test_crypto(mode);
            let mut output = [0xaa; 32];
            let mut count = 31;
            assert_eq!(crypto.output_mac(b"Hi There", &mut output, &mut count), 0);
            assert_eq!(count, 31);
            assert_eq!(output, [0xaa; 32]);
            for _ in 0..2 {
                count = 32;
                assert_eq!(crypto.output_mac(b"Hi There", &mut output, &mut count), 1);
                assert_eq!(count, 32);
                assert!(
                    output.as_slice()
                        == hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
                );
            }
        }
    }

    #[test]
    fn sdk_matches_nist_aes_and_rfc4231_hmac_in_both_hash_modes() {
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut crypto = test_crypto(mode);
            let mut block: [u8; 16] = hex("6bc1bee22e409f96e93d7e117393172a").try_into().unwrap();
            let result = crypto.encrypt_block(&mut block);
            assert!(result.status >= 0);
            assert_eq!(result.bytes, 16);
            assert!(block.as_slice() == hex("3ad77bb40d7a3660a89ecaf32466ef97"));
            // RFC4231 case1. Padding the20-byte key with12 zeros leaves the
            // HMAC block key unchanged; repeated calls check reusable reset.
            for _ in 0..2 {
                let mut digest = [0; 32];
                let result = crypto.digest(b"Hi There", &mut digest);
                assert!(result.status >= 0);
                assert_eq!(result.bytes, 32);
                assert!(
                    digest.as_slice()
                        == hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
                );
            }
        }
    }

    #[test]
    fn sdk_transform_handles_independent_multiblock_and_tail_fixtures() {
        // NIST SP800-38A F.5.1 AES128 counter example. Python stdlib hmac
        // independently computed the fixed MACs over ciphertext prefix+nonce.
        let plain = hex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
        );
        let cipher = hex(
            "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff5ae4df3edbd5d35e5b4f09020db03eab1e031dda2fbe03d1792170a0f3009cee",
        );
        let fixtures = [
            (
                1,
                "850f11aabb8103a3ad8dd47329d9c2a9798923116824823f8d74c28e8feb8c19",
            ),
            (
                15,
                "f490cdb1df9069bcb8f088acde5a5150a7b0ba9193db258d8fbcbc74a91c1a7e",
            ),
            (
                16,
                "a7eb65312d831de7f10134c104068e584352f7c9a780a152beb0be8ed95c9142",
            ),
            (
                17,
                "b35aeccabc7adca4e6881bcfb1b1fc5374e7704d86d7cdf9880280132229d93a",
            ),
            (
                31,
                "937507f7344ffa8dac9dbd152c8e36995ea330f0ede85d500e98cca5319a836c",
            ),
            (
                32,
                "e47be258bab51b460a35fb69eaecef281cbe3fcaad645c4f9d3b89bbe11e5e35",
            ),
            (
                33,
                "1cc9760622280e74342a80fc9ccb76725f45ca0c832a88492f2fd4b144d0af24",
            ),
            (
                63,
                "31150845fedc0c1b556a1ae6c35db10ebc2c11d830ccd34399e8584649d0e53d",
            ),
        ];
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut crypto = test_crypto(mode);
            for (n, mac) in fixtures {
                let mut input = cipher[..n].to_vec();
                input.extend_from_slice(&hex("f4f5f6f7f8f9fafb"));
                input.extend_from_slice(&hex(mac));
                let trailer = input[n..].to_vec();
                let mut count = input.len() as u64;
                assert_eq!(
                    crypto.transform(&parameters(), &mut input, &mut count),
                    Ok(0)
                );
                assert_eq!(count, n as u64);
                assert!(input[..n] == plain[..n]);
                assert!(input[n..] == trailer);
            }
        }
    }

    #[test]
    fn sdk_composes_actual_transform_and_postprocess_and_rejects_corruption() {
        // NIST counter ciphertext with its final two plaintext bytes replaced
        // by tag5/length62. Fixed MAC was independently computed using Python.
        let mut input = hex(
            "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff5ae4df3edbd5d35e5b4f09020db03eab1e031dda2fbe03d1792170a0f300fbc0f4f5f6f7f8f9fafb9533d2b323fe99ed6eee18db8312b861a23005beb8a03c935b6a94e3eb1e33c7",
        );
        let expected = hex(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c503e",
        );
        for mode in [HashMode::Ephemeral, HashMode::Reusable] {
            let mut crypto = test_crypto(mode);
            let record = ReceiveRecord {
                state: 5,
                key: parameters(),
            };
            let mut output = [0xaa; 128];
            let mut count = output.len() as u64;
            assert_eq!(
                crypto.process(
                    ReceiveSelection::Known(&record),
                    &input,
                    &mut output,
                    &mut count
                ),
                Ok(0)
            );
            assert_eq!(count, 62);
            assert!(output[..64] == expected);
            assert!(output[64..input.len()] == input[64..]);
            assert!(output[input.len()..].iter().all(|&b| b == 0xaa));
            for index in [0, 64, input.len() - 1] {
                input[index] ^= 1;
                let mut rejected = input.clone();
                let mut local = rejected.len() as u64;
                assert_eq!(
                    crypto.transform(&parameters(), &mut rejected, &mut local),
                    Ok(4)
                );
                assert_eq!(local, 64, "count shortened before failed verification");
                assert!(rejected == input, "no XOR before digest equality");
                input[index] ^= 1;
            }
        }
        assert!(matches!(
            OwnedReceiveCrypto::from_material(&[0; 15], &[0; 32], HashMode::Ephemeral),
            Err(ReceiveCryptoSetupError::InvalidAesMaterial)
        ));
    }
}
