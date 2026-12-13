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
const MAX_LIMBS64: usize = (MAX_RSA_BITLEN as usize) / 64;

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
        if cmp_limbs(&sig.limbs[..modulus.len], &modulus.limbs[..modulus.len]) != Ordering::Less {
            return false;
        }
        let mut em_limbs = BigLimbs::zero(modulus.len);
        mod_pow_into(&sig, self.pub_exp, &modulus, &mut em_limbs);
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
    limbs: [u64; MAX_LIMBS64],
    len: usize,
}

impl BigLimbs {
    #[inline]
    fn zero(len: usize) -> Self {
        Self {
            limbs: [0u64; MAX_LIMBS64],
            len,
        }
    }

    fn from_le_bytes(bytes: &[u8]) -> Self {
        let len = bytes.len().div_ceil(8);
        let mut out = Self::zero(len);
        for (idx, chunk) in bytes.chunks(8).enumerate() {
            let mut buf = [0u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            out.limbs[idx] = u64::from_le_bytes(buf);
        }
        out
    }

    fn write_be_bytes(&self, out: &mut [u8]) {
        let n = out.len();
        for (i, dst) in out.iter_mut().enumerate() {
            let le_idx = n - 1 - i;
            let limb = self.limbs[le_idx / 8];
            *dst = ((limb >> ((le_idx % 8) * 8)) & 0xFF) as u8;
        }
    }

    fn bit_len(&self) -> usize {
        for idx in (0..self.len).rev() {
            let v = self.limbs[idx];
            if v != 0 {
                return idx * 64 + (64 - v.leading_zeros() as usize);
            }
        }
        0
    }
}

#[inline]
fn cmp_limbs(a: &[u64], b: &[u64]) -> Ordering {
    for idx in (0..a.len()).rev() {
        match a[idx].cmp(&b[idx]) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    Ordering::Equal
}

#[inline]
fn sub_assign_limbs(a: &mut [u64], b: &[u64]) {
    let mut borrow = 0u64;
    for i in 0..a.len() {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        a[i] = d2;
        borrow = u64::from(b1) + u64::from(b2);
    }
}

#[inline]
fn dbl_mod_limbs(a: &mut [u64], modulus: &[u64]) {
    let mut carry = 0u64;
    for limb in a.iter_mut() {
        let next = (*limb << 1) | carry;
        carry = *limb >> 63;
        *limb = next;
    }
    if carry != 0 || cmp_limbs(a, modulus) != Ordering::Less {
        sub_assign_limbs(a, modulus);
    }
}

#[inline]
fn add_mod_limbs(a: &mut [u64], b: &[u64], modulus: &[u64]) {
    let mut carry = 0u64;
    for i in 0..a.len() {
        let (s1, c1) = a[i].overflowing_add(b[i]);
        let (s2, c2) = s1.overflowing_add(carry);
        a[i] = s2;
        carry = u64::from(c1) + u64::from(c2);
    }
    if carry != 0 || cmp_limbs(a, modulus) != Ordering::Less {
        sub_assign_limbs(a, modulus);
    }
}

/// Computes `-n0^{-1} mod 2^64` for odd `n0` using 6 Newton-Raphson iterations.
#[inline]
fn mont_inv_neg(n0: u64) -> u64 {
    let mut inv = 1u64;
    for _ in 0..6 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(n0.wrapping_mul(inv)));
    }
    inv.wrapping_neg()
}

/// 64-bit limb Coarsely Integrated Operand Scanning (CIOS) Montgomery multiplication:
/// computes `out = a * b * R^{-1} mod n` where `R = 2^{64 * s}`, `0 <= a, b < n`, and `n` is odd.
#[inline]
fn mont_mul(a: &[u64], b: &[u64], n: &[u64], n0_prime: u64, out: &mut [u64]) {
    let s = n.len();
    let mut t = [0u64; MAX_LIMBS64 + 2];

    for i in 0..s {
        let ai = u128::from(a[i]);
        let mut carry = 0u128;
        for j in 0..s {
            let prod = u128::from(t[j]) + ai * u128::from(b[j]) + carry;
            t[j] = prod as u64;
            carry = prod >> 64;
        }
        let sum = u128::from(t[s]) + carry;
        t[s] = sum as u64;
        t[s + 1] = (sum >> 64) as u64;

        let m = u128::from(t[0].wrapping_mul(n0_prime));
        let mut rcarry = (u128::from(t[0]) + m * u128::from(n[0])) >> 64;
        for j in 1..s {
            let prod = u128::from(t[j]) + m * u128::from(n[j]) + rcarry;
            t[j - 1] = prod as u64;
            rcarry = prod >> 64;
        }
        let rsum = u128::from(t[s]) + rcarry;
        t[s - 1] = rsum as u64;
        t[s] = t[s + 1] + (rsum >> 64) as u64;
    }

    if t[s] != 0 || cmp_limbs(&t[..s], n) != Ordering::Less {
        sub_assign_limbs(&mut t[..s], n);
    }
    out[..s].copy_from_slice(&t[..s]);
}

/// Computes `out = base^exp mod modulus` using 64-bit CIOS Montgomery exponentiation
/// for odd moduli (all valid RSA keys), with a bit-level fallback for even moduli.
fn mod_pow_into(base: &BigLimbs, exp: u32, modulus: &BigLimbs, out: &mut BigLimbs) {
    let s = modulus.len;
    let n = &modulus.limbs[..s];
    if s == 0 || (n[0] & 1) == 0 {
        mod_pow_even_fallback(base, exp, modulus, out);
        return;
    }

    let n0_prime = mont_inv_neg(n[0]);

    // Step 1: Compute r1 = R mod n = 2^{64*s} mod n from 2^{bit_len - 1} (< n) in <= 64 doublings.
    let n_bits = modulus.bit_len();
    let mut r1 = [0u64; MAX_LIMBS64];
    let top_bit = n_bits - 1;
    r1[top_bit / 64] = 1u64 << (top_bit % 64);
    let shift_to_r = (64 * s) - top_bit;
    for _ in 0..shift_to_r {
        dbl_mod_limbs(&mut r1[..s], n);
    }

    // Step 2: Compute step_r = 2^64 * R mod n (64 doublings from r1), then exponentiate
    // by `s` via Montgomery squaring/multiplication to obtain r2 = R^2 mod n in <= 7 muls.
    let mut step_r = r1;
    for _ in 0..64 {
        dbl_mod_limbs(&mut step_r[..s], n);
    }
    let mut r2 = r1;
    let mut tmp = [0u64; MAX_LIMBS64];
    let mut e = s;
    while e > 0 {
        if (e & 1) != 0 {
            mont_mul(&r2[..s], &step_r[..s], n, n0_prime, &mut tmp[..s]);
            r2[..s].copy_from_slice(&tmp[..s]);
        }
        e >>= 1;
        if e > 0 {
            mont_mul(&step_r[..s], &step_r[..s], n, n0_prime, &mut tmp[..s]);
            step_r[..s].copy_from_slice(&tmp[..s]);
        }
    }

    // Step 3: Convert base to Montgomery form: base_m = base * R mod n.
    let mut base_m = [0u64; MAX_LIMBS64];
    mont_mul(&base.limbs[..s], &r2[..s], n, n0_prime, &mut base_m[..s]);

    // Step 4: Left-to-right binary exponentiation starting from MSB of exp (always 1 for exp >= 3).
    let mut acc_m = base_m;
    let exp_bits = 32 - exp.leading_zeros();
    if exp_bits > 1 {
        for bit in (0..exp_bits - 1).rev() {
            mont_mul(&acc_m[..s], &acc_m[..s], n, n0_prime, &mut tmp[..s]);
            acc_m[..s].copy_from_slice(&tmp[..s]);
            if (exp >> bit) & 1 != 0 {
                mont_mul(&acc_m[..s], &base_m[..s], n, n0_prime, &mut tmp[..s]);
                acc_m[..s].copy_from_slice(&tmp[..s]);
            }
        }
    }

    // Step 5: Convert out of Montgomery form: out = acc_m * 1 * R^{-1} mod n.
    let mut one = [0u64; MAX_LIMBS64];
    one[0] = 1;
    mont_mul(&acc_m[..s], &one[..s], n, n0_prime, &mut out.limbs[..s]);
    out.len = s;
}

fn mul_mod_even_fallback(a: &[u64], b: &BigLimbs, modulus: &[u64], out: &mut [u64]) {
    out.fill(0);
    let top_bit = b.bit_len();
    for bit_idx in (0..top_bit).rev() {
        dbl_mod_limbs(out, modulus);
        if ((b.limbs[bit_idx / 64] >> (bit_idx % 64)) & 1) != 0 {
            add_mod_limbs(out, a, modulus);
        }
    }
}

fn mod_pow_even_fallback(base: &BigLimbs, exp: u32, modulus: &BigLimbs, out: &mut BigLimbs) {
    let s = modulus.len;
    let n = &modulus.limbs[..s];
    let mut res = BigLimbs::zero(s);
    res.limbs[0] = 1;
    let mut tmp = BigLimbs::zero(s);
    let exp_bits = 32 - exp.leading_zeros();
    for bit in (0..exp_bits).rev() {
        mul_mod_even_fallback(&res.limbs[..s], &res, n, &mut tmp.limbs[..s]);
        res.limbs[..s].copy_from_slice(&tmp.limbs[..s]);
        if (exp >> bit) & 1 != 0 {
            mul_mod_even_fallback(&res.limbs[..s], base, n, &mut tmp.limbs[..s]);
            res.limbs[..s].copy_from_slice(&tmp.limbs[..s]);
        }
    }
    out.limbs[..s].copy_from_slice(&res.limbs[..s]);
    out.len = s;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn montgomery_mod_pow_matches_bit_reference_across_key_sizes_and_exponents() {
        let mut seed = 0x1234_5678_9ABC_DEF1u64;
        let mut next_u8 = || -> u8 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 56) as u8
        };

        // Test 512-bit, non-8-byte-aligned 520-bit (65B), 1024-bit, and 2048-bit moduli.
        for byte_len in [64usize, 65, 128, 256] {
            let mut mod_bytes = vec![0u8; byte_len];
            let mut base_bytes = vec![0u8; byte_len];
            for b in &mut mod_bytes {
                *b = next_u8();
            }
            mod_bytes[0] |= 1; // odd RSA modulus
            mod_bytes[byte_len - 1] |= 0x80; // MSB set
            for b in &mut base_bytes {
                *b = next_u8();
            }
            base_bytes[byte_len - 1] &= 0x7F; // guarantee base < modulus

            let modulus = BigLimbs::from_le_bytes(&mod_bytes);
            let base = BigLimbs::from_le_bytes(&base_bytes);

            for exp in [3u32, 17, 65537] {
                let mut got = BigLimbs::zero(modulus.len);
                let mut expected = BigLimbs::zero(modulus.len);
                mod_pow_into(&base, exp, &modulus, &mut got);
                mod_pow_even_fallback(&base, exp, &modulus, &mut expected);
                assert_eq!(
                    &got.limbs[..modulus.len],
                    &expected.limbs[..modulus.len],
                    "mismatch for {byte_len}B modulus, exp={exp}"
                );
            }
        }
    }
}
