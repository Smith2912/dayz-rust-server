//! Pure-Rust Win32 `PUBLICKEYBLOB` (`RSA1`) parser and PKCS#1 v1.5 SHA-1 verifier.
//!
//! Zero external crypto crates beyond `sha1` (`Digest` / `Sha1`). Verifies
//! DayZ `.bikey` public keys and `.bisign` v1/v2/v3 signatures byte-for-byte
//! identically to Win32 CryptoAPI `CryptImportKey` + `CryptVerifySignature`.

use sha1::{Digest, Sha1};
use std::cmp::Ordering;

pub const RSA1_MAGIC: [u8; 4] = *b"RSA1";
pub const PUBLICKEYBLOB_TYPE: u8 = 0x06;
pub const PUBLICKEYBLOB_VERSION: u8 = 0x02;
pub const CALG_RSA_SIGN: u32 = 0x0000_2400;
pub const MIN_RSA_BITLEN: u32 = 512;
pub const MAX_RSA_BITLEN: u32 = 8192;
const MAX_LIMBS: usize = (MAX_RSA_BITLEN as usize) / 32;

/// DER DigestInfo prefix for SHA-1 under EMSA-PKCS1-v1_5 (`RFC 8017` §9.2).
const SHA1_DIGEST_INFO_PREFIX: [u8; 15] = [
    0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
];

/// Parsed Win32 `PUBLICKEYBLOB` (`RSA1`) public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rsa1PublicKey<'a> {
    pub bit_len: u32,
    pub pub_exp: u32,
    pub modulus_le: &'a [u8],
}

impl<'a> Rsa1PublicKey<'a> {
    /// Parses a Win32 `PUBLICKEYBLOB` (`bType=0x06, bVersion=0x02, aiKeyAlg=0x2400, magic="RSA1"`).
    pub fn parse(key_blob: &'a [u8]) -> Option<Self> {
        if key_blob.len() < 20 {
            return None;
        }
        if key_blob[0] != PUBLICKEYBLOB_TYPE || key_blob[1] != PUBLICKEYBLOB_VERSION {
            return None;
        }
        if key_blob[2..4] != [0, 0] {
            return None;
        }
        let alg = u32::from_le_bytes(key_blob[4..8].try_into().ok()?);
        if alg != CALG_RSA_SIGN || key_blob[8..12] != RSA1_MAGIC {
            return None;
        }
        let bit_len = u32::from_le_bytes(key_blob[12..16].try_into().ok()?);
        if !(MIN_RSA_BITLEN..=MAX_RSA_BITLEN).contains(&bit_len) || bit_len % 8 != 0 {
            return None;
        }
        let modulus_bytes = (bit_len as usize) / 8;
        if 20 + modulus_bytes != key_blob.len() {
            return None;
        }
        let pub_exp = u32::from_le_bytes(key_blob[16..20].try_into().ok()?);
        if pub_exp < 3 || pub_exp % 2 == 0 {
            return None;
        }
        let modulus_le = &key_blob[20..];
        if modulus_le.last().copied().unwrap_or(0) == 0 {
            return None;
        }
        Some(Self {
            bit_len,
            pub_exp,
            modulus_le,
        })
    }

    #[inline]
    pub fn modulus_bytes(&self) -> usize {
        self.modulus_le.len()
    }

    /// Verifies a CryptoAPI little-endian RSA PKCS#1 v1.5 SHA-1 signature over `sha1`.
    pub fn verify_pkcs1_sha1(&self, signature_le: &[u8], sha1: &[u8; 20]) -> bool {
        let k = self.modulus_bytes();
        if k < 46 || signature_le.len() != k {
            return false;
        }
        let modulus = BigLimbs::from_le_bytes(self.modulus_le);
        let sig = BigLimbs::from_le_bytes(signature_le);
        if sig.cmp(&modulus) != Ordering::Less {
            return false;
        }
        let em_limbs = mod_pow(&sig, self.pub_exp, &modulus);
        let mut em = [0u8; (MAX_RSA_BITLEN as usize) / 8];
        em_limbs.write_be_bytes(&mut em[..k]);
        verify_pkcs1_v15_sha1_padded(&em[..k], sha1)
    }
}

/// Parses `key_blob` as `RSA1` and verifies `signature_le` against `sha1`.
pub fn verify_rsa1_pkcs1_sha1(key_blob: &[u8], signature_le: &[u8], sha1: &[u8; 20]) -> bool {
    let Some(key) = Rsa1PublicKey::parse(key_blob) else {
        return false;
    };
    key.verify_pkcs1_sha1(signature_le, sha1)
}

/// Computes the `.bisign` v2/v3 level-2 (`sig2`) SHA-1 digest from parsed archive metadata:
/// `SHA-1(footer_sha1 || SHA-1(sorted_lowercase_entry_names) || prefix_with_backslash)`.
pub fn compute_bisign_v2_hash2(archive: &crate::Archive, footer_sha1: &[u8; 20]) -> [u8; 20] {
    let mut lower_names: Vec<String> = archive
        .entries
        .iter()
        .map(|entry| entry.name.to_ascii_lowercase())
        .collect();
    lower_names.sort_unstable();

    let mut names_hasher = Sha1::new();
    for name in &lower_names {
        names_hasher.update(name.as_bytes());
    }
    let names_sha1: [u8; 20] = names_hasher.finalize().into();

    let prefix = archive
        .properties
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("prefix"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("");

    let mut out = Sha1::new();
    out.update(footer_sha1);
    out.update(names_sha1);
    if !prefix.is_empty() {
        out.update(prefix.as_bytes());
        if !prefix.ends_with('\\') {
            out.update(b"\\");
        }
    }
    out.finalize().into()
}

fn verify_pkcs1_v15_sha1_padded(em: &[u8], sha1: &[u8; 20]) -> bool {
    let k = em.len();
    // 0x00 || 0x01 || PS (>= 8 * 0xFF) || 0x00 || 15-byte DigestInfo || 20-byte SHA-1
    if k < 46 {
        return false;
    }
    let ps_end = k - 36;
    let mut diff = em[0] | (em[1] ^ 0x01) | em[ps_end];
    for &b in &em[2..ps_end] {
        diff |= b ^ 0xFF;
    }
    for (&a, &b) in em[ps_end + 1..k - 20]
        .iter()
        .zip(SHA1_DIGEST_INFO_PREFIX.iter())
    {
        diff |= a ^ b;
    }
    for (&a, &b) in em[k - 20..].iter().zip(sha1.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[derive(Clone)]
struct BigLimbs {
    limbs: [u32; MAX_LIMBS],
    len: usize,
}

impl BigLimbs {
    fn zero(len: usize) -> Self {
        Self {
            limbs: [0u32; MAX_LIMBS],
            len,
        }
    }

    fn one(len: usize) -> Self {
        let mut out = Self::zero(len);
        out.limbs[0] = 1;
        out
    }

    fn from_le_bytes(bytes: &[u8]) -> Self {
        let len = bytes.len().div_ceil(4);
        let mut out = Self::zero(len);
        for (idx, chunk) in bytes.chunks(4).enumerate() {
            let mut buf = [0u8; 4];
            buf[..chunk.len()].copy_from_slice(chunk);
            out.limbs[idx] = u32::from_le_bytes(buf);
        }
        out
    }

    fn write_be_bytes(&self, out: &mut [u8]) {
        let n = out.len();
        for (i, dst) in out.iter_mut().enumerate() {
            let le_idx = n - 1 - i;
            let limb = self.limbs[le_idx / 4];
            *dst = ((limb >> ((le_idx % 4) * 8)) & 0xFF) as u8;
        }
    }

    fn cmp(&self, other: &Self) -> Ordering {
        for idx in (0..self.len).rev() {
            match self.limbs[idx].cmp(&other.limbs[idx]) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
        Ordering::Equal
    }

    fn bit_len(&self) -> usize {
        for idx in (0..self.len).rev() {
            let v = self.limbs[idx];
            if v != 0 {
                return idx * 32 + (32 - v.leading_zeros() as usize);
            }
        }
        0
    }

    #[inline]
    fn bit(&self, idx: usize) -> bool {
        ((self.limbs[idx / 32] >> (idx % 32)) & 1) != 0
    }

    fn sub_assign(&mut self, rhs: &Self) {
        let mut borrow = 0u64;
        for i in 0..self.len {
            let a = u64::from(self.limbs[i]);
            let b = u64::from(rhs.limbs[i]) + borrow;
            if a >= b {
                self.limbs[i] = (a - b) as u32;
                borrow = 0;
            } else {
                self.limbs[i] = ((1u64 << 32) + a - b) as u32;
                borrow = 1;
            }
        }
    }

    fn dbl_mod(&mut self, modulus: &Self) {
        let mut carry = 0u32;
        for limb in &mut self.limbs[..self.len] {
            let next = (*limb << 1) | carry;
            carry = *limb >> 31;
            *limb = next;
        }
        if carry != 0 || self.cmp(modulus) != Ordering::Less {
            self.sub_assign(modulus);
        }
    }

    fn add_mod(&mut self, rhs: &Self, modulus: &Self) {
        let mut carry = 0u64;
        for i in 0..self.len {
            let sum = u64::from(self.limbs[i]) + u64::from(rhs.limbs[i]) + carry;
            self.limbs[i] = sum as u32;
            carry = sum >> 32;
        }
        if carry != 0 || self.cmp(modulus) != Ordering::Less {
            self.sub_assign(modulus);
        }
    }
}

fn mul_mod(a: &BigLimbs, b: &BigLimbs, modulus: &BigLimbs) -> BigLimbs {
    let mut res = BigLimbs::zero(modulus.len);
    let top_bit = b.bit_len();
    for bit_idx in (0..top_bit).rev() {
        res.dbl_mod(modulus);
        if b.bit(bit_idx) {
            res.add_mod(a, modulus);
        }
    }
    res
}

fn mod_pow(base: &BigLimbs, exp: u32, modulus: &BigLimbs) -> BigLimbs {
    let mut res = BigLimbs::one(modulus.len);
    let exp_bits = 32 - exp.leading_zeros();
    for bit in (0..exp_bits).rev() {
        res = mul_mod(&res, &res, modulus);
        if (exp >> bit) & 1 != 0 {
            res = mul_mod(&res, base, modulus);
        }
    }
    res
}
