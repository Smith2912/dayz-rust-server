//! Clean-room synthetic PBO archive and Win32 `RSA1` `.bikey`/`.bisign` fixture builder.
//!
//! Strictly clean-room (`docs/CLEAN_ROOM_POLICY.md`): contains zero Bohemia Interactive assets
//! or production keys. Keypairs embedded here are deterministic test-only RSA-1024 keys used
//! solely to verify cryptographic `.bikey`/`.bisign` pipelines in automated tests.

use dayz_pbo::{Archive, compute_bisign_v2_hash2};
use std::cmp::Ordering;

const PBO_VERS_METHOD: u32 = 0x5665_7273;
const PBO_CPRS_METHOD: u32 = 0x4370_7273;
const HASH3_NOTHING_BYTES: &[u8] = b"gnihton";

/// DER DigestInfo prefix for SHA-1 under EMSA-PKCS1-v1_5 (RFC 8017 §9.2).
const SHA1_DIGEST_INFO: [u8; 15] = [
    0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
];

/// Deterministic clean-room test-only RSA-1024 keypair (`e = 65537`).
/// Never used for production signing.
#[derive(Debug, Clone, Copy)]
pub struct SyntheticRsaKeypair {
    modulus_le: [u8; 128],
    private_exp_le: [u8; 128],
}

/// Clean-room test keypair for synthetic vanilla server PBOs (`dayz.bikey`).
pub const TEST_KEYPAIR_DAYZ: SyntheticRsaKeypair = SyntheticRsaKeypair {
    modulus_le: [
        173, 32, 202, 83, 29, 132, 8, 141, 36, 175, 8, 242, 249, 214, 212, 153, 97, 105, 249, 239,
        135, 152, 254, 224, 156, 0, 94, 101, 230, 237, 172, 159, 88, 243, 54, 119, 35, 50, 117,
        184, 236, 142, 57, 8, 55, 61, 234, 69, 204, 1, 253, 41, 39, 231, 226, 199, 62, 162, 150,
        42, 115, 138, 144, 164, 40, 91, 216, 131, 250, 26, 179, 19, 169, 130, 131, 219, 220, 10,
        99, 21, 127, 182, 195, 227, 36, 34, 110, 25, 105, 147, 150, 13, 40, 21, 40, 193, 180, 245,
        142, 63, 57, 242, 62, 250, 76, 44, 22, 193, 43, 104, 18, 213, 100, 37, 159, 139, 121, 212,
        122, 241, 33, 154, 61, 9, 238, 102, 223, 154,
    ],
    private_exp_le: [
        225, 215, 74, 6, 179, 115, 249, 163, 245, 214, 189, 192, 212, 87, 149, 127, 85, 187, 43,
        40, 249, 128, 84, 181, 178, 79, 181, 200, 230, 30, 102, 184, 65, 70, 176, 182, 227, 121,
        60, 22, 183, 25, 110, 62, 155, 105, 155, 113, 65, 120, 8, 10, 234, 248, 175, 30, 52, 141,
        122, 86, 151, 2, 186, 12, 182, 1, 38, 102, 109, 136, 128, 15, 34, 55, 225, 71, 96, 218, 46,
        18, 2, 163, 50, 78, 206, 181, 189, 125, 184, 149, 228, 132, 44, 0, 66, 96, 129, 48, 203,
        142, 245, 116, 67, 18, 118, 42, 80, 200, 202, 99, 194, 80, 178, 73, 242, 105, 147, 137,
        246, 44, 6, 129, 90, 136, 117, 117, 181, 150,
    ],
};

/// Clean-room test keypair for synthetic `@CF` mod PBOs (`cf_test.bikey`).
pub const TEST_KEYPAIR_CF: SyntheticRsaKeypair = SyntheticRsaKeypair {
    modulus_le: [
        125, 70, 140, 145, 123, 138, 171, 88, 38, 88, 227, 99, 147, 206, 244, 68, 119, 232, 58,
        133, 215, 6, 109, 119, 204, 181, 227, 74, 84, 255, 218, 181, 153, 86, 71, 223, 208, 67,
        213, 14, 43, 174, 26, 51, 185, 182, 29, 119, 253, 11, 180, 222, 191, 253, 108, 135, 120,
        59, 151, 166, 80, 123, 29, 110, 95, 213, 92, 239, 178, 41, 245, 166, 35, 92, 170, 203, 247,
        204, 214, 67, 56, 19, 24, 194, 214, 34, 42, 24, 28, 241, 138, 96, 220, 80, 165, 4, 23, 31,
        235, 49, 85, 119, 110, 152, 205, 121, 247, 156, 159, 42, 254, 205, 229, 232, 62, 146, 126,
        28, 202, 19, 89, 118, 216, 164, 30, 114, 188, 208,
    ],
    private_exp_le: [
        25, 244, 208, 174, 66, 21, 28, 212, 106, 201, 42, 95, 1, 30, 166, 116, 106, 206, 170, 189,
        118, 153, 39, 66, 234, 191, 167, 208, 177, 51, 94, 160, 213, 247, 170, 57, 243, 152, 165,
        27, 53, 235, 32, 146, 95, 20, 51, 159, 115, 163, 127, 196, 186, 69, 104, 111, 191, 67, 56,
        169, 55, 247, 145, 175, 242, 107, 150, 190, 213, 190, 68, 187, 201, 224, 91, 191, 69, 135,
        119, 6, 51, 219, 101, 149, 84, 22, 154, 100, 11, 72, 154, 212, 221, 166, 246, 139, 75, 15,
        250, 162, 238, 182, 39, 27, 119, 38, 219, 3, 111, 215, 195, 186, 192, 34, 32, 10, 106, 13,
        24, 71, 6, 85, 26, 204, 99, 91, 199, 153,
    ],
};

/// Clean-room test keypair for synthetic `@VPPAdminTools` mod PBOs (`vpp_test.bikey`).
pub const TEST_KEYPAIR_VPP: SyntheticRsaKeypair = SyntheticRsaKeypair {
    modulus_le: [
        83, 194, 170, 40, 211, 63, 188, 220, 189, 193, 9, 161, 234, 148, 182, 122, 183, 249, 138,
        126, 161, 57, 82, 223, 137, 14, 195, 30, 255, 89, 79, 216, 172, 94, 23, 82, 109, 3, 252,
        239, 122, 148, 84, 163, 246, 150, 39, 150, 45, 96, 172, 191, 204, 110, 155, 205, 99, 248,
        18, 116, 86, 70, 111, 162, 83, 115, 251, 202, 250, 86, 63, 72, 51, 91, 176, 96, 219, 253,
        187, 156, 45, 89, 232, 205, 98, 173, 86, 16, 112, 172, 209, 89, 234, 30, 224, 156, 105,
        197, 238, 192, 190, 30, 163, 166, 77, 168, 54, 104, 93, 252, 193, 170, 16, 8, 131, 202,
        254, 41, 250, 140, 178, 75, 242, 244, 136, 124, 176, 169,
    ],
    private_exp_le: [
        193, 53, 50, 25, 24, 37, 3, 223, 128, 200, 86, 58, 135, 111, 189, 0, 32, 222, 135, 249, 51,
        203, 174, 33, 92, 95, 177, 92, 4, 145, 68, 109, 165, 190, 148, 110, 0, 1, 167, 10, 85, 99,
        254, 250, 128, 112, 170, 105, 151, 181, 65, 111, 205, 242, 187, 210, 139, 145, 206, 17, 16,
        205, 77, 209, 247, 74, 80, 20, 201, 71, 244, 79, 11, 44, 153, 108, 15, 15, 2, 45, 150, 81,
        115, 100, 219, 153, 174, 6, 110, 78, 36, 226, 79, 250, 181, 95, 54, 133, 48, 176, 115, 52,
        17, 234, 39, 207, 77, 75, 142, 169, 95, 169, 213, 156, 153, 9, 34, 11, 159, 134, 9, 182,
        46, 214, 26, 21, 86, 19,
    ],
};

/// Clean-room untrusted keypair (never added to server allowlist) for negative fail-closed tests.
pub const TEST_KEYPAIR_ROGUE: SyntheticRsaKeypair = SyntheticRsaKeypair {
    modulus_le: [
        141, 43, 33, 47, 11, 51, 142, 71, 156, 127, 66, 88, 132, 123, 155, 41, 93, 24, 239, 237,
        136, 129, 55, 169, 58, 174, 147, 157, 106, 186, 170, 205, 189, 229, 30, 193, 185, 143, 184,
        45, 206, 90, 78, 37, 132, 12, 178, 37, 125, 156, 215, 69, 170, 165, 138, 61, 134, 48, 184,
        45, 245, 210, 10, 83, 37, 58, 135, 172, 226, 171, 145, 164, 208, 69, 8, 182, 180, 83, 145,
        149, 142, 180, 124, 143, 62, 12, 136, 184, 248, 191, 61, 78, 86, 30, 236, 71, 252, 157, 48,
        36, 217, 126, 214, 88, 164, 63, 229, 166, 112, 159, 2, 215, 229, 66, 17, 91, 135, 20, 162,
        49, 76, 222, 70, 224, 156, 143, 156, 220,
    ],
    private_exp_le: [
        65, 224, 78, 185, 139, 157, 47, 59, 47, 64, 101, 221, 137, 175, 176, 176, 82, 89, 22, 179,
        226, 199, 52, 110, 10, 143, 235, 45, 171, 58, 125, 9, 79, 193, 103, 175, 118, 91, 51, 102,
        194, 149, 207, 13, 228, 212, 195, 200, 193, 146, 52, 168, 32, 61, 91, 75, 184, 162, 244,
        129, 42, 13, 205, 85, 138, 221, 95, 229, 93, 39, 201, 75, 94, 68, 42, 23, 230, 251, 138,
        158, 63, 12, 50, 97, 191, 171, 49, 189, 51, 57, 135, 56, 177, 96, 219, 183, 242, 22, 67,
        92, 151, 122, 103, 117, 47, 125, 175, 31, 19, 180, 237, 179, 130, 44, 38, 33, 29, 100, 28,
        142, 160, 29, 173, 199, 225, 193, 83, 69,
    ],
};

impl SyntheticRsaKeypair {
    /// Encodes the Win32 `PUBLICKEYBLOB` (`RSA1`, 148 bytes) for this test keypair.
    pub fn rsa1_public_key_blob(&self) -> Vec<u8> {
        let mut blob = Vec::with_capacity(148);
        blob.extend_from_slice(&0x0000_0206u32.to_le_bytes()); // bType=6, bVersion=2, reserved=0
        blob.extend_from_slice(&0x0000_2400u32.to_le_bytes()); // CALG_RSA_SIGN
        blob.extend_from_slice(b"RSA1");
        blob.extend_from_slice(&1024u32.to_le_bytes());
        blob.extend_from_slice(&65537u32.to_le_bytes());
        blob.extend_from_slice(&self.modulus_le);
        blob
    }

    /// Encodes a Bohemia `.bikey` file (`key_name\0 || len || PUBLICKEYBLOB`).
    pub fn bikey_bytes(&self, key_name: &str) -> Vec<u8> {
        let blob = self.rsa1_public_key_blob();
        let mut out = Vec::with_capacity(key_name.len() + 5 + blob.len());
        out.extend_from_slice(key_name.as_bytes());
        out.push(0);
        out.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        out.extend_from_slice(&blob);
        out
    }

    /// Signs a 20-byte SHA-1 digest with RSA-1024 PKCS#1 v1.5, returning little-endian 128-byte signature.
    pub fn sign_pkcs1_sha1(&self, sha1: &[u8; 20]) -> [u8; 128] {
        let mut em_be = [0xFFu8; 128];
        em_be[0] = 0x00;
        em_be[1] = 0x01;
        em_be[128 - 36] = 0x00;
        em_be[128 - 35..128 - 20].copy_from_slice(&SHA1_DIGEST_INFO);
        em_be[128 - 20..].copy_from_slice(sha1);

        let mut em_le = em_be;
        em_le.reverse();
        let n = to_limbs(&self.modulus_le);
        let d = to_limbs(&self.private_exp_le);
        let m = to_limbs(&em_le);
        let sig = mod_pow_mont(&m, &d, &n);
        let mut sig_le = [0u8; 128];
        for (i, limb) in sig.iter().enumerate() {
            sig_le[i * 4..i * 4 + 4].copy_from_slice(&limb.to_le_bytes());
        }
        sig_le
    }
}

/// Pure-Rust RFC 3174 SHA-1 digest (zero external crates).
pub fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Encodes `plain` as a Bohemia PBO `'Cprs'` literal-only LZSS stream + 4-byte LE checksum.
pub fn encode_pbo_cprs_literals(plain: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(plain.len() + plain.len().div_ceil(8) + 4);
    for chunk in plain.chunks(8) {
        out.push(0xFFu8); // all 8 bits set => literal bytes
        out.extend_from_slice(chunk);
    }
    let checksum = plain
        .iter()
        .fold(0u32, |acc, &b| acc.wrapping_add(u32::from(b)));
    out.extend_from_slice(&checksum.to_le_bytes());
    out
}

struct SyntheticPboMember {
    name: String,
    method: u32,
    original_size: u32,
    stored_bytes: Vec<u8>,
    plain_bytes: Vec<u8>,
}

/// Builder for clean-room synthetic PBO archives with optional `'Vers'` properties,
/// stored or `'Cprs'` compressed entries, valid 21-byte SHA-1 trailer, and `.bisign` v2/v3 signing.
#[derive(Default)]
pub struct SyntheticPboBuilder {
    properties: Vec<(String, String)>,
    members: Vec<SyntheticPboMember>,
}

/// Built synthetic PBO archive and its computed cryptographic digests (`footer_sha1`, `hash2`, `hash3`).
#[derive(Debug, Clone)]
pub struct BuiltSyntheticPbo {
    pub pbo_bytes: Vec<u8>,
    pub footer_sha1: [u8; 20],
    pub hash2: [u8; 20],
    pub hash3: [u8; 20],
}

/// Built synthetic `.bikey` and `.bisign` pair signed by a [`SyntheticRsaKeypair`].
#[derive(Debug, Clone)]
pub struct BuiltSyntheticBisign {
    pub key_name: String,
    pub version: u32,
    pub bikey_bytes: Vec<u8>,
    pub bisign_bytes: Vec<u8>,
    pub sig1: [u8; 128],
    pub sig2: [u8; 128],
    pub sig3: [u8; 128],
}

impl SyntheticPboBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a `'Vers'` extension property (e.g., `("prefix", "JM\\CF\\Scripts")`).
    pub fn with_property(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.properties.push((key.into(), value.into()));
        self
    }

    /// Convenience helper setting `'Vers'` `"prefix"` property.
    pub fn with_prefix(self, prefix: impl Into<String>) -> Self {
        self.with_property("prefix", prefix)
    }

    /// Adds an uncompressed (`method = 0`) member to the PBO.
    pub fn add_file(mut self, name: impl Into<String>, bytes: impl AsRef<[u8]>) -> Self {
        let plain = bytes.as_ref().to_vec();
        let len = u32::try_from(plain.len()).expect("synthetic PBO member fits in u32");
        self.members.push(SyntheticPboMember {
            name: name.into(),
            method: 0,
            original_size: len,
            stored_bytes: plain.clone(),
            plain_bytes: plain,
        });
        self
    }

    /// Adds a `'Cprs'` LZSS-compressed member to the PBO.
    pub fn add_cprs_file(mut self, name: impl Into<String>, bytes: impl AsRef<[u8]>) -> Self {
        let plain = bytes.as_ref().to_vec();
        let orig = u32::try_from(plain.len()).expect("synthetic PBO member fits in u32");
        let stored = encode_pbo_cprs_literals(&plain);
        self.members.push(SyntheticPboMember {
            name: name.into(),
            method: PBO_CPRS_METHOD,
            original_size: orig,
            stored_bytes: stored,
            plain_bytes: plain,
        });
        self
    }

    /// Builds the PBO byte buffer with valid 21-byte SHA-1 trailer and computes `footer_sha1`,
    /// `hash2`, and `hash3` matching `dayz-pbo`'s exact verification definitions.
    pub fn build(self) -> BuiltSyntheticPbo {
        let mut data = Vec::new();
        if !self.properties.is_empty() {
            data.push(0);
            data.extend_from_slice(&PBO_VERS_METHOD.to_le_bytes());
            data.extend_from_slice(&[0u8; 16]);
            for (k, v) in &self.properties {
                data.extend_from_slice(k.as_bytes());
                data.push(0);
                data.extend_from_slice(v.as_bytes());
                data.push(0);
            }
            data.push(0);
        }

        for m in &self.members {
            data.extend_from_slice(m.name.as_bytes());
            data.push(0);
            let stored_len =
                u32::try_from(m.stored_bytes.len()).expect("synthetic stored size fits in u32");
            let orig_field = if m.method == PBO_CPRS_METHOD {
                m.original_size
            } else {
                0
            };
            for field in [m.method, orig_field, 0u32, 0u32, stored_len] {
                data.extend_from_slice(&field.to_le_bytes());
            }
        }
        // Directory terminator entry (empty name + five zero u32 fields = 21 zero bytes).
        data.extend_from_slice(&[0u8; 21]);

        for m in &self.members {
            data.extend_from_slice(&m.stored_bytes);
        }

        let footer_sha1 = sha1_digest(&data);
        data.push(0x00);
        data.extend_from_slice(&footer_sha1);

        let archive = Archive::parse(&data).expect("synthetic PBO archive parses cleanly");
        let hash2 = compute_bisign_v2_hash2(&archive, &footer_sha1);

        // Compute `hash3` matching `dayz_pbo::catalog::compute_pbo_prefix_and_hash3`:
        // SHA-1 of decompressed bytes of entries with hash3 extensions in archive order,
        // or SHA-1("gnihton") when no entries have a hash3 extension.
        let mut hash3_input = Vec::new();
        let mut any_hash3 = false;
        for m in &self.members {
            if has_hash3_extension(&m.name) {
                any_hash3 = true;
                hash3_input.extend_from_slice(&m.plain_bytes);
            }
        }
        let hash3 = if any_hash3 {
            sha1_digest(&hash3_input)
        } else {
            sha1_digest(HASH3_NOTHING_BYTES)
        };

        BuiltSyntheticPbo {
            pbo_bytes: data,
            footer_sha1,
            hash2,
            hash3,
        }
    }
}

impl BuiltSyntheticPbo {
    /// Signs this synthetic PBO with `keypair`, emitting a real cryptographic `.bikey` + `.bisign`
    /// (`version` = `2` or `3`) whose `sig1`, `sig2`, and `sig3` verify under `dayz-pbo`.
    pub fn sign_bisign(
        &self,
        keypair: &SyntheticRsaKeypair,
        key_name: &str,
        version: u32,
    ) -> BuiltSyntheticBisign {
        assert!(
            matches!(version, 2 | 3),
            "bisign version must be 2 or 3, got {version}"
        );
        let bikey_bytes = keypair.bikey_bytes(key_name);
        let sig1 = keypair.sign_pkcs1_sha1(&self.footer_sha1);
        let sig2 = keypair.sign_pkcs1_sha1(&self.hash2);
        let sig3 = keypair.sign_pkcs1_sha1(&self.hash3);

        let mut bisign_bytes = bikey_bytes.clone();
        bisign_bytes.extend_from_slice(&(sig1.len() as u32).to_le_bytes());
        bisign_bytes.extend_from_slice(&sig1);
        bisign_bytes.extend_from_slice(&version.to_le_bytes());
        bisign_bytes.extend_from_slice(&(sig2.len() as u32).to_le_bytes());
        bisign_bytes.extend_from_slice(&sig2);
        bisign_bytes.extend_from_slice(&(sig3.len() as u32).to_le_bytes());
        bisign_bytes.extend_from_slice(&sig3);

        BuiltSyntheticBisign {
            key_name: key_name.to_owned(),
            version,
            bikey_bytes,
            bisign_bytes,
            sig1,
            sig2,
            sig3,
        }
    }
}

fn has_hash3_extension(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let Some((_, ext)) = base.rsplit_once('.') else {
        return false;
    };
    ext.eq_ignore_ascii_case("inc")
        || ext.eq_ignore_ascii_case("bikb")
        || ext.eq_ignore_ascii_case("ext")
        || ext.eq_ignore_ascii_case("hpp")
        || ext.eq_ignore_ascii_case("cfg")
        || ext.eq_ignore_ascii_case("h")
        || ext.eq_ignore_ascii_case("c")
}

fn to_limbs(le: &[u8; 128]) -> [u32; 32] {
    let mut out = [0u32; 32];
    for (i, c) in le.as_chunks::<4>().0.iter().enumerate() {
        out[i] = u32::from_le_bytes(*c);
    }
    out
}

fn cmp_limbs(a: &[u32; 32], b: &[u32; 32]) -> Ordering {
    for i in (0..32).rev() {
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    Ordering::Equal
}

fn sub_limbs(a: &mut [u32; 32], b: &[u32; 32]) {
    let mut borrow = 0u64;
    for i in 0..32 {
        let av = u64::from(a[i]);
        let bv = u64::from(b[i]) + borrow;
        if av >= bv {
            a[i] = (av - bv) as u32;
            borrow = 0;
        } else {
            a[i] = ((1u64 << 32) + av - bv) as u32;
            borrow = 1;
        }
    }
}

/// Computes `-n0^{-1} mod 2^32` for odd `n0` using 5 Newton-Raphson iterations.
fn mont_n_prime(n0: u32) -> u32 {
    let mut inv = 1u32;
    for _ in 0..5 {
        inv = inv.wrapping_mul(2u32.wrapping_sub(n0.wrapping_mul(inv)));
    }
    inv.wrapping_neg()
}

/// CIOS Montgomery multiplication: returns `a * b * R^{-1} mod n` where `R = 2^1024`.
fn mont_mul(a: &[u32; 32], b: &[u32; 32], n: &[u32; 32], n_prime: u32) -> [u32; 32] {
    let mut t = [0u32; 34];
    for &ai in a {
        let mut carry = 0u64;
        for j in 0..32 {
            let prod = u64::from(ai) * u64::from(b[j]) + u64::from(t[j]) + carry;
            t[j] = prod as u32;
            carry = prod >> 32;
        }
        let sum = u64::from(t[32]) + carry;
        t[32] = sum as u32;
        t[33] = (sum >> 32) as u32;

        let m = t[0].wrapping_mul(n_prime);
        let mut c = (u64::from(m) * u64::from(n[0]) + u64::from(t[0])) >> 32;
        for j in 1..32 {
            let prod = u64::from(m) * u64::from(n[j]) + u64::from(t[j]) + c;
            t[j - 1] = prod as u32;
            c = prod >> 32;
        }
        let s1 = u64::from(t[32]) + c;
        t[31] = s1 as u32;
        t[32] = t[33].wrapping_add((s1 >> 32) as u32);
        t[33] = 0;
    }
    let mut out = [0u32; 32];
    out.copy_from_slice(&t[..32]);
    if t[32] != 0 || cmp_limbs(&out, n) != Ordering::Less {
        sub_limbs(&mut out, n);
    }
    out
}

fn mod_pow_mont(base: &[u32; 32], exp: &[u32; 32], n: &[u32; 32]) -> [u32; 32] {
    let n_prime = mont_n_prime(n[0]);
    // Compute R mod n = 2^1024 - n, and R^2 mod n via 1024 doublings.
    let mut r_mod_n = [0u32; 32];
    let mut borrow = 0u64;
    for i in 0..32 {
        let bv = u64::from(n[i]) + borrow;
        if bv == 0 {
            r_mod_n[i] = 0;
            borrow = 0;
        } else {
            r_mod_n[i] = ((1u64 << 32) - bv) as u32;
            borrow = 1;
        }
    }
    let mut r2_mod_n = r_mod_n;
    for _ in 0..1024 {
        let mut carry = 0u32;
        for limb in &mut r2_mod_n {
            let next = (*limb << 1) | carry;
            carry = *limb >> 31;
            *limb = next;
        }
        if carry != 0 || cmp_limbs(&r2_mod_n, n) != Ordering::Less {
            sub_limbs(&mut r2_mod_n, n);
        }
    }

    let base_mont = mont_mul(base, &r2_mod_n, n, n_prime);
    let mut acc = r_mod_n; // 1 in Montgomery domain
    for bit in (0..1024).rev() {
        acc = mont_mul(&acc, &acc, n, n_prime);
        if (exp[bit / 32] >> (bit % 32)) & 1 != 0 {
            acc = mont_mul(&acc, &base_mont, n, n_prime);
        }
    }
    let mut one = [0u32; 32];
    one[0] = 1;
    mont_mul(&acc, &one, n, n_prime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_pbo::{BikeyMetadata, BisignError, BisignMetadata, encode_sha1_hex};
    use std::io::Cursor;

    #[test]
    fn pure_rust_sha1_matches_fips_180_4_vectors() {
        assert_eq!(
            encode_sha1_hex(&sha1_digest(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            encode_sha1_hex(&sha1_digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            encode_sha1_hex(&sha1_digest(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn synthetic_pbo_and_bisign_verify_cryptographically_and_reject_tampering() {
        let built = SyntheticPboBuilder::new()
            .with_prefix("JM\\CF\\Scripts")
            .add_file("config.cpp", b"class CfgPatches { class JM_CF_Scripts {}; };")
            .add_file(
                "3_Game\\cf_core.c",
                b"void CF_Ping() { Print(\"pong\"); }\n",
            )
            .add_cprs_file(
                "5_Mission\\cf_mission.c",
                b"modded class MissionServer { override void OnInit() { super.OnInit(); } }\n",
            )
            .build();

        let signed = built.sign_bisign(&TEST_KEYPAIR_CF, "cf_test", 3);
        let bikey = BikeyMetadata::parse(&signed.bikey_bytes).unwrap();
        let bisign = BisignMetadata::parse(&signed.bisign_bytes).unwrap();
        assert_eq!(bikey.key_name, "cf_test");
        assert_eq!(bikey.key_bit_length, Some(1024));
        assert!(bisign.matches_bikey(&bikey));

        // Full streaming PBO verification (footer SHA-1 + RSA sig1 + RSA sig2).
        bisign
            .verify_pbo_reader(&bikey, &mut Cursor::new(&built.pbo_bytes))
            .unwrap();
        // Level-2 sig3 matches computed hash3.
        assert!(bisign.verify_sha1_with_bikey(&bikey, &built.hash3, 2));

        // Wrong bikey fails closed.
        let rogue_bikey = BikeyMetadata::parse(&TEST_KEYPAIR_ROGUE.bikey_bytes("cf_test")).unwrap();
        assert_eq!(
            bisign.verify_pbo_reader(&rogue_bikey, &mut Cursor::new(&built.pbo_bytes)),
            Err(BisignError::SignatureVerificationFailed)
        );

        // 1-bit tamper in PBO payload fails closed.
        let mut tampered = built.pbo_bytes.clone();
        let idx = tampered.len() - 30;
        tampered[idx] ^= 0x01;
        assert_eq!(
            bisign.verify_pbo_reader(&bikey, &mut Cursor::new(&tampered)),
            Err(BisignError::SignatureVerificationFailed)
        );
    }
}
