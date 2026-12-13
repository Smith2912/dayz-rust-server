//! RSA key ownership and OAEP for Linux. Public blobs use the same big-endian
//! components and little-endian length fields as the Windows provider.
use super::*;
use openssl::{
    bn::BigNum,
    encrypt::{Decrypter, Encrypter},
    error::ErrorStack,
    hash::MessageDigest,
    pkey::{PKey, Private, Public},
    rsa::{Padding, Rsa},
};

pub(super) const BCRYPT_RSAPUBLIC_MAGIC: u32 = u32::from_le_bytes(*b"RSA1");

pub(super) struct AlgorithmHandle;
impl AlgorithmHandle {
    pub(super) fn rsa() -> Result<Self, PublicKeyImportError> {
        openssl::init();
        Ok(Self)
    }
}

pub(super) struct KeyHandle {
    public: PKey<Public>,
    private: Option<PKey<Private>>,
}

impl KeyHandle {
    pub(super) fn generate(_: Rc<AlgorithmHandle>) -> Result<Self, ()> {
        let rsa = Rsa::generate(2048).map_err(|_| ())?;
        let public =
            PKey::public_key_from_der(&rsa.public_key_to_der().map_err(|_| ())?).map_err(|_| ())?;
        Ok(Self {
            public,
            private: Some(PKey::from_rsa(rsa).map_err(|_| ())?),
        })
    }

    pub(super) fn import(blob: &[u8]) -> Result<Self, PublicKeyImportError> {
        if !valid_public_input(blob) || word(blob, 4) != word(blob, 12) * 8 {
            return Err(PublicKeyImportError::InvalidPublicBlob);
        }
        let split = 24 + word(blob, 8) as usize;
        let invalid = |_| PublicKeyImportError::InvalidPublicBlob;
        let n = BigNum::from_slice(&blob[split..]).map_err(invalid)?;
        let e = BigNum::from_slice(&blob[24..split]).map_err(invalid)?;
        if !n.is_odd()
            || !e.is_odd()
            || e.num_bits() < 2
            || e >= n
            || n.num_bits() != word(blob, 4) as i32
        {
            return Err(PublicKeyImportError::InvalidPublicBlob);
        }
        let rsa = Rsa::from_public_components(n, e).map_err(invalid)?;
        Ok(Self {
            public: PKey::from_rsa(rsa).map_err(invalid)?,
            private: None,
        })
    }

    pub(super) fn export(
        &self,
        scratch: &mut [u8; EXPORT_SCRATCH_BYTES],
        reported: &mut u32,
    ) -> i32 {
        let Ok(rsa) = self.public.rsa() else {
            return -1;
        };
        let e = rsa.e().to_vec();
        let n = rsa.n().to_vec();
        let end = 24 + e.len() + n.len();
        if end > scratch.len() {
            return -1;
        }
        let header = [
            BCRYPT_RSAPUBLIC_MAGIC,
            rsa.size() * 8,
            e.len() as u32,
            n.len() as u32,
            0,
            0,
        ];
        for (chunk, word) in scratch[..24].chunks_exact_mut(4).zip(header) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        scratch[24..24 + e.len()].copy_from_slice(&e);
        scratch[24 + e.len()..end].copy_from_slice(&n);
        *reported = end as u32;
        0
    }

    fn oaep(&self, input: &[u8], output: &mut [u8], decrypt: bool) -> Result<usize, ErrorStack> {
        if decrypt {
            let mut op = Decrypter::new(self.private.as_ref().expect("generated pair"))?;
            op.set_rsa_padding(Padding::PKCS1_OAEP)?;
            op.set_rsa_oaep_md(MessageDigest::sha256())?;
            op.set_rsa_mgf1_md(MessageDigest::sha256())?;
            op.decrypt(input, output)
        } else {
            let mut op = Encrypter::new(&self.public)?;
            op.set_rsa_padding(Padding::PKCS1_OAEP)?;
            op.set_rsa_oaep_md(MessageDigest::sha256())?;
            op.set_rsa_mgf1_md(MessageDigest::sha256())?;
            op.encrypt(input, output)
        }
    }
    pub(super) fn apply(
        &self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
        decrypt: bool,
    ) -> Result<u32, RsaDecodeSafetyError> {
        if *count > buffer.len() as u64 {
            return Err(RsaDecodeSafetyError::InvalidInputLength);
        }
        if capacity > buffer.len() as u64 {
            return Err(RsaDecodeSafetyError::InvalidCapacity);
        }
        let mut scratch = [0; EXPORT_SCRATCH_BYTES];
        let status = match self.oaep(&buffer[..*count as usize], &mut scratch, decrypt) {
            Ok(n) if n as u64 > capacity => 3,
            Ok(n) => {
                buffer[..n].copy_from_slice(&scratch[..n]);
                *count = n as u64;
                0
            }
            Err(_) => 6,
        };
        for byte in &mut scratch {
            // SAFETY: clear temporary decrypted key material before returning.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        Ok(status)
    }
    pub(super) fn encrypt_local(
        &self,
        buffer: &mut [u8],
        count: &mut u64,
        capacity: u64,
    ) -> Result<u32, RsaDecodeSafetyError> {
        self.apply(buffer, count, capacity, false)
    }
}
