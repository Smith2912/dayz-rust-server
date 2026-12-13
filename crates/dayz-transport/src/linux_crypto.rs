//! OpenSSL primitives. The packet transform and counter progression are shared.
use super::*;
use openssl::{
    hash::MessageDigest,
    pkey::{PKey, Private},
    sign::Signer,
    symm::{Cipher, Crypter, Mode},
};

pub struct OwnedReceiveCrypto {
    aes: Crypter,
    key: Secret32,
    len: usize,
    mac: PKey<Private>,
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
        let setup = |_| ReceiveCryptoSetupError::Api {
            operation: "OpenSSL AES/HMAC",
            status: -1,
        };
        let mut ctx = Crypter::new(cipher, Mode::Encrypt, aes, None).map_err(setup)?;
        ctx.pad(false);
        let mac = PKey::hmac(hmac).map_err(setup)?;
        let mut key = Secret32([0; 32]);
        key.0[..aes.len()].copy_from_slice(aes);
        Ok(Self {
            aes: ctx,
            key,
            len: aes.len(),
            mac,
        })
    }

    pub(crate) fn export_key_data(&self, scratch: &mut [u8; 128], reported: &mut u32) -> i32 {
        scratch[8..12].copy_from_slice(&(self.len as u32).to_le_bytes());
        scratch[12..12 + self.len].copy_from_slice(&self.key.0[..self.len]);
        *reported = 12 + self.len as u32;
        0
    }
}

const FAILED: CryptoResult = CryptoResult {
    status: -1,
    bytes: 0,
};
impl ReceiveCryptoBackend for OwnedReceiveCrypto {
    fn digest(&mut self, input: &[u8], output: &mut [u8; 32]) -> CryptoResult {
        let result = Signer::new(MessageDigest::sha256(), &self.mac)
            .and_then(|mut signer| signer.sign_oneshot(output, input));
        match result {
            Ok(32) => CryptoResult {
                status: 0,
                bytes: 32,
            },
            _ => FAILED,
        }
    }

    fn encrypt_block(&mut self, block: &mut [u8; 16]) -> CryptoResult {
        let mut output = [0; 32];
        if !matches!(self.aes.update(block, &mut output), Ok(16)) {
            return FAILED;
        }
        block.copy_from_slice(&output[..16]);
        CryptoResult {
            status: 0,
            bytes: 16,
        }
    }
}

impl SendCryptoBackend for OwnedReceiveCrypto {
    fn output_mac(&mut self, input: &[u8], output: &mut [u8; 32], count: &mut u64) -> u8 {
        if *count < 32 {
            return 0;
        }
        *count = 32;
        u8::from(self.digest(input, output).status == 0)
    }
}
