//! Linux AES-CTR and HMAC-SHA256 primitives.
//!
//! Uses shared precomputed-midstate HMAC-SHA256 (zero heap alloc / zero FFI per
//! packet) and runtime-detected pipelined AES-NI CTR with a 64-block batched
//! OpenSSL AES-ECB fallback for non-AES-NI CPUs.
use super::*;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use crate::fast_crypto::AesNiKey;
use crate::fast_crypto::{
    CTR_BATCH_BLOCKS, CTR_BATCH_BYTES, HmacSha256Key, fill_ctr_blocks, xor_slices_fast,
};
use openssl::symm::{Cipher, Crypter, Mode};

pub struct OwnedReceiveCrypto {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    aesni: Option<AesNiKey>,
    aes: Option<Crypter>,
    key: Secret32,
    len: usize,
    mac: HmacSha256Key,
}

impl OwnedReceiveCrypto {
    pub fn from_material(
        aes: &[u8],
        hmac: &[u8; 32],
        _mode: HashMode,
    ) -> Result<Self, ReceiveCryptoSetupError> {
        let cipher = match aes.len() {
            16 => Cipher::aes_128_ecb(),
            24 => Cipher::aes_192_ecb(),
            32 => Cipher::aes_256_ecb(),
            _ => return Err(ReceiveCryptoSetupError::InvalidAesMaterial),
        };
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let aesni = AesNiKey::try_from_key(aes);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let need_openssl = aesni.is_none();
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        let need_openssl = true;

        let ctx = if need_openssl {
            let setup = |_| ReceiveCryptoSetupError::Api {
                operation: "OpenSSL AES/HMAC",
                status: -1,
            };
            let mut ctx = Crypter::new(cipher, Mode::Encrypt, aes, None).map_err(setup)?;
            ctx.pad(false);
            Some(ctx)
        } else {
            None
        };
        let mut key = Secret32([0; 32]);
        key.0[..aes.len()].copy_from_slice(aes);
        Ok(Self {
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            aesni,
            aes: ctx,
            key,
            len: aes.len(),
            mac: HmacSha256Key::new(hmac),
        })
    }

    pub(crate) fn export_key_data(&self, scratch: &mut [u8; 128], reported: &mut u32) -> i32 {
        scratch[8..12].copy_from_slice(&(self.len as u32).to_le_bytes());
        scratch[12..12 + self.len].copy_from_slice(&self.key.0[..self.len]);
        *reported = 12 + self.len as u32;
        0
    }

    fn xor_ctr_stream_openssl(
        aes: &mut Crypter,
        prefix: [u8; 4],
        state_bytes: [u8; 8],
        start_counter: u32,
        payload: &mut [u8],
    ) -> bool {
        let mut counter = start_counter;
        let mut in_buf = [0u8; CTR_BATCH_BYTES];
        // OpenSSL Crypter::update requires output.len() >= input.len() + block_size.
        let mut out_buf = [0u8; CTR_BATCH_BYTES + 16];
        let mut offset = 0;
        while offset < payload.len() {
            let chunk_len = (payload.len() - offset).min(CTR_BATCH_BYTES);
            let blocks = chunk_len.div_ceil(16).min(CTR_BATCH_BLOCKS);
            let batch_bytes = blocks * 16;
            fill_ctr_blocks(&mut in_buf[..batch_bytes], prefix, state_bytes, &mut counter);
            match aes.update(&in_buf[..batch_bytes], &mut out_buf[..batch_bytes + 16]) {
                Ok(written) if written == batch_bytes => {}
                _ => return false,
            }
            xor_slices_fast(
                &mut payload[offset..offset + chunk_len],
                &out_buf[..chunk_len],
            );
            offset += chunk_len;
        }
        true
    }
}

const FAILED: CryptoResult = CryptoResult {
    status: -1,
    bytes: 0,
};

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
        let Some(ref mut aes) = self.aes else {
            return FAILED;
        };
        let mut output = [0; 32];
        if !matches!(aes.update(block, &mut output), Ok(16)) {
            return FAILED;
        }
        block.copy_from_slice(&output[..16]);
        CryptoResult {
            status: 0,
            bytes: 16,
        }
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
        let Some(ref mut aes) = self.aes else {
            return false;
        };
        Self::xor_ctr_stream_openssl(aes, prefix, state_bytes, start_counter, payload)
    }
}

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

#[cfg(test)]
mod fallback_tests {
    use super::*;

    #[test]
    fn batched_openssl_ctr_fallback_matches_single_block_and_aesni() {
        for (key_len, cipher) in [
            (16usize, Cipher::aes_128_ecb()),
            (24usize, Cipher::aes_192_ecb()),
            (32usize, Cipher::aes_256_ecb()),
        ] {
            let key: Vec<u8> = (0..key_len).map(|i| (i as u8).wrapping_mul(41)).collect();
            let mut ctx = Crypter::new(cipher, Mode::Encrypt, &key, None).unwrap();
            ctx.pad(false);
            let mut fast = OwnedReceiveCrypto::from_material(&key, &[0x55; 32], HashMode::Reusable)
                .unwrap();

            let prefix = [1, 2, 3, 4];
            let state_bytes = [9, 8, 7, 6, 5, 4, 3, 2];
            let start = u32::MAX - 3;
            for &len in &[0, 1, 15, 16, 17, 64, 1023, 1024, 1025, 1400, 1536, 2048] {
                let mut via_openssl: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(13)).collect();
                let mut via_fast = via_openssl.clone();
                assert!(OwnedReceiveCrypto::xor_ctr_stream_openssl(
                    &mut ctx,
                    prefix,
                    state_bytes,
                    start,
                    &mut via_openssl,
                ));
                assert!(fast.xor_ctr_stream(prefix, state_bytes, start, &mut via_fast));
                assert_eq!(via_openssl, via_fast, "fallback mismatch key_len={key_len} len={len}");
            }
        }
    }
}
