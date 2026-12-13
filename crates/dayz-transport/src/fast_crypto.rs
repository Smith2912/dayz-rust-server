//! Cross-platform zero-allocation HMAC-SHA256 (precomputed ipad/opad mid-states,
//! runtime SHA-NI + unrolled scalar) and AES-NI pipelined CTR + fast slice XOR.
//!
//! Used by both Linux (`linux_crypto.rs`) and Windows (`receive_crypto_windows.rs`).

use core::sync::atomic::{Ordering, compiler_fence};

/// FIPS 180-4 SHA-256 initial hash values.
const SHA256_IV: [u32; 8] = [
    0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab,
    0x5be0_cd19,
];

/// FIPS 180-4 SHA-256 round constants.
const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

#[inline]
fn volatile_zero_bytes(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: exclusively owned valid memory.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

#[inline]
fn volatile_zero_u32s(words: &mut [u32]) {
    for w in words {
        // SAFETY: exclusively owned valid memory.
        unsafe { core::ptr::write_volatile(w, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Unrolled scalar SHA-256 compression over one 64-byte block.
#[inline]
fn sha256_compress_block_scalar(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 16];
    let mut i = 0;
    while i < 16 {
        let base = i * 4;
        w[i] = u32::from_be_bytes([
            block[base],
            block[base + 1],
            block[base + 2],
            block[base + 3],
        ]);
        i += 1;
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;

    macro_rules! round {
        ($a:ident, $b:ident, $c:ident, $d:ident, $e:ident, $f:ident, $g:ident, $h:ident, $k:expr, $w:expr) => {{
            let s1 = $e.rotate_right(6) ^ $e.rotate_right(11) ^ $e.rotate_right(25);
            let ch = ($e & $f) ^ ((!$e) & $g);
            let temp1 = $h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add($k)
                .wrapping_add($w);
            let s0 = $a.rotate_right(2) ^ $a.rotate_right(13) ^ $a.rotate_right(22);
            let maj = ($a & $b) ^ ($a & $c) ^ ($b & $c);
            let temp2 = s0.wrapping_add(maj);
            $d = $d.wrapping_add(temp1);
            $h = temp1.wrapping_add(temp2);
        }};
    }

    macro_rules! schedule {
        ($idx:expr) => {{
            let w15 = w[($idx + 1) & 15];
            let w2 = w[($idx + 14) & 15];
            let s0 = w15.rotate_right(7) ^ w15.rotate_right(18) ^ (w15 >> 3);
            let s1 = w2.rotate_right(17) ^ w2.rotate_right(19) ^ (w2 >> 10);
            let next = w[$idx & 15]
                .wrapping_add(s0)
                .wrapping_add(w[($idx + 9) & 15])
                .wrapping_add(s1);
            w[$idx & 15] = next;
            next
        }};
    }

    // Rounds 0..16
    round!(a, b, c, d, e, f, g, h, SHA256_K[0], w[0]);
    round!(h, a, b, c, d, e, f, g, SHA256_K[1], w[1]);
    round!(g, h, a, b, c, d, e, f, SHA256_K[2], w[2]);
    round!(f, g, h, a, b, c, d, e, SHA256_K[3], w[3]);
    round!(e, f, g, h, a, b, c, d, SHA256_K[4], w[4]);
    round!(d, e, f, g, h, a, b, c, SHA256_K[5], w[5]);
    round!(c, d, e, f, g, h, a, b, SHA256_K[6], w[6]);
    round!(b, c, d, e, f, g, h, a, SHA256_K[7], w[7]);
    round!(a, b, c, d, e, f, g, h, SHA256_K[8], w[8]);
    round!(h, a, b, c, d, e, f, g, SHA256_K[9], w[9]);
    round!(g, h, a, b, c, d, e, f, SHA256_K[10], w[10]);
    round!(f, g, h, a, b, c, d, e, SHA256_K[11], w[11]);
    round!(e, f, g, h, a, b, c, d, SHA256_K[12], w[12]);
    round!(d, e, f, g, h, a, b, c, SHA256_K[13], w[13]);
    round!(c, d, e, f, g, h, a, b, SHA256_K[14], w[14]);
    round!(b, c, d, e, f, g, h, a, SHA256_K[15], w[15]);

    // Rounds 16..64 (3 groups of 16)
    let mut base = 16;
    while base < 64 {
        let w0 = schedule!(0);
        round!(a, b, c, d, e, f, g, h, SHA256_K[base], w0);
        let w1 = schedule!(1);
        round!(h, a, b, c, d, e, f, g, SHA256_K[base + 1], w1);
        let w2 = schedule!(2);
        round!(g, h, a, b, c, d, e, f, SHA256_K[base + 2], w2);
        let w3 = schedule!(3);
        round!(f, g, h, a, b, c, d, e, SHA256_K[base + 3], w3);
        let w4 = schedule!(4);
        round!(e, f, g, h, a, b, c, d, SHA256_K[base + 4], w4);
        let w5 = schedule!(5);
        round!(d, e, f, g, h, a, b, c, SHA256_K[base + 5], w5);
        let w6 = schedule!(6);
        round!(c, d, e, f, g, h, a, b, SHA256_K[base + 6], w6);
        let w7 = schedule!(7);
        round!(b, c, d, e, f, g, h, a, SHA256_K[base + 7], w7);
        let w8 = schedule!(8);
        round!(a, b, c, d, e, f, g, h, SHA256_K[base + 8], w8);
        let w9 = schedule!(9);
        round!(h, a, b, c, d, e, f, g, SHA256_K[base + 9], w9);
        let w10 = schedule!(10);
        round!(g, h, a, b, c, d, e, f, SHA256_K[base + 10], w10);
        let w11 = schedule!(11);
        round!(f, g, h, a, b, c, d, e, SHA256_K[base + 11], w11);
        let w12 = schedule!(12);
        round!(e, f, g, h, a, b, c, d, SHA256_K[base + 12], w12);
        let w13 = schedule!(13);
        round!(d, e, f, g, h, a, b, c, SHA256_K[base + 13], w13);
        let w14 = schedule!(14);
        round!(c, d, e, f, g, h, a, b, SHA256_K[base + 14], w14);
        let w15 = schedule!(15);
        round!(b, c, d, e, f, g, h, a, SHA256_K[base + 15], w15);
        base += 16;
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sha,sse4.1,ssse3,sse2")]
unsafe fn sha256_compress_blocks_shani(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    let shuf_mask = _mm_set_epi8(12, 13, 14, 15, 8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3);
    let mut abef = _mm_set_epi32(
        state[0] as i32,
        state[1] as i32,
        state[4] as i32,
        state[5] as i32,
    );
    let mut cdgh = _mm_set_epi32(
        state[2] as i32,
        state[3] as i32,
        state[6] as i32,
        state[7] as i32,
    );

    macro_rules! rounds4 {
        ($m:expr, $i:expr) => {{
            let kvec = _mm_set_epi32(
                SHA256_K[$i + 3] as i32,
                SHA256_K[$i + 2] as i32,
                SHA256_K[$i + 1] as i32,
                SHA256_K[$i] as i32,
            );
            let msg = _mm_add_epi32($m, kvec);
            cdgh = _mm_sha256rnds2_epu32(cdgh, abef, msg);
            let msg = _mm_shuffle_epi32(msg, 0x0E);
            abef = _mm_sha256rnds2_epu32(abef, cdgh, msg);
        }};
    }

    macro_rules! next_msg {
        ($m0:ident, $m1:ident, $m2:ident, $m3:ident) => {{
            $m0 = _mm_sha256msg1_epu32($m0, $m1);
            let tmp = _mm_alignr_epi8($m3, $m2, 4);
            $m0 = _mm_add_epi32($m0, tmp);
            $m0 = _mm_sha256msg2_epu32($m0, $m3);
        }};
    }

    for block in blocks {
        let abef_save = abef;
        let cdgh_save = cdgh;
        let ptr = block.as_ptr();
        // SAFETY: block is 64 bytes; all 4 unaligned 16-byte loads are in bounds.
        let mut msg0 = unsafe { _mm_shuffle_epi8(_mm_loadu_si128(ptr.cast()), shuf_mask) };
        let mut msg1 = unsafe { _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(16).cast()), shuf_mask) };
        let mut msg2 = unsafe { _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(32).cast()), shuf_mask) };
        let mut msg3 = unsafe { _mm_shuffle_epi8(_mm_loadu_si128(ptr.add(48).cast()), shuf_mask) };

        rounds4!(msg0, 0);
        next_msg!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, 4);
        next_msg!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, 8);
        next_msg!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, 12);
        next_msg!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, 16);
        next_msg!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, 20);
        next_msg!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, 24);
        next_msg!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, 28);
        next_msg!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, 32);
        next_msg!(msg0, msg1, msg2, msg3);
        rounds4!(msg1, 36);
        next_msg!(msg1, msg2, msg3, msg0);
        rounds4!(msg2, 40);
        next_msg!(msg2, msg3, msg0, msg1);
        rounds4!(msg3, 44);
        next_msg!(msg3, msg0, msg1, msg2);

        rounds4!(msg0, 48);
        rounds4!(msg1, 52);
        rounds4!(msg2, 56);
        rounds4!(msg3, 60);

        abef = _mm_add_epi32(abef, abef_save);
        cdgh = _mm_add_epi32(cdgh, cdgh_save);
    }

    let mut s0 = [0u32; 4];
    let mut s1 = [0u32; 4];
    // SAFETY: s0 and s1 are 16-byte stack arrays.
    unsafe {
        _mm_storeu_si128(s0.as_mut_ptr().cast(), abef);
        _mm_storeu_si128(s1.as_mut_ptr().cast(), cdgh);
    }
    state[0] = s0[3];
    state[1] = s0[2];
    state[2] = s1[3];
    state[3] = s1[2];
    state[4] = s0[1];
    state[5] = s0[0];
    state[6] = s1[1];
    state[7] = s1[0];
}

#[inline]
fn sha256_compress_blocks(state: &mut [u32; 8], blocks: &[[u8; 64]], use_shani: bool) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if use_shani {
        // SAFETY: `use_shani` is only set when runtime feature detection verified sha+sse4.1+ssse3.
        unsafe { sha256_compress_blocks_shani(state, blocks) };
        return;
    }
    let _ = use_shani;
    for block in blocks {
        sha256_compress_block_scalar(state, block);
    }
}

#[inline]
fn detect_shani() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::arch::is_x86_feature_detected!("sha")
            && std::arch::is_x86_feature_detected!("sse4.1")
            && std::arch::is_x86_feature_detected!("ssse3")
            && std::arch::is_x86_feature_detected!("sse2")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

/// Precomputed HMAC-SHA256 mid-states `(H_ipad, H_opad)` for a fixed 32-byte key.
/// Zero heap allocations and zero FFI calls per packet; key-derived states are
/// volatile-zeroed on `Drop`.
pub(crate) struct HmacSha256Key {
    ipad_state: [u32; 8],
    opad_state: [u32; 8],
    use_shani: bool,
}

impl Drop for HmacSha256Key {
    fn drop(&mut self) {
        volatile_zero_u32s(&mut self.ipad_state);
        volatile_zero_u32s(&mut self.opad_state);
    }
}

impl HmacSha256Key {
    pub(crate) fn new(key: &[u8; 32]) -> Self {
        let use_shani = detect_shani();
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for i in 0..32 {
            ipad[i] ^= key[i];
            opad[i] ^= key[i];
        }
        let mut ipad_state = SHA256_IV;
        let mut opad_state = SHA256_IV;
        sha256_compress_blocks(&mut ipad_state, core::slice::from_ref(&ipad), use_shani);
        sha256_compress_blocks(&mut opad_state, core::slice::from_ref(&opad), use_shani);
        volatile_zero_bytes(&mut ipad);
        volatile_zero_bytes(&mut opad);
        Self {
            ipad_state,
            opad_state,
            use_shani,
        }
    }

    #[inline]
    pub(crate) fn mac(&self, input: &[u8], output: &mut [u8; 32]) {
        let mut inner = self.ipad_state;
        let (chunks, rem) = input.as_chunks::<64>();
        if !chunks.is_empty() {
            sha256_compress_blocks(&mut inner, chunks, self.use_shani);
        }

        // Inner total bit length = (64-byte ipad + input.len()) * 8.
        let inner_bits = (input.len() as u64).wrapping_add(64).wrapping_shl(3);
        if rem.len() < 56 {
            let mut block = [0u8; 64];
            block[..rem.len()].copy_from_slice(rem);
            block[rem.len()] = 0x80;
            block[56..64].copy_from_slice(&inner_bits.to_be_bytes());
            sha256_compress_blocks(&mut inner, core::slice::from_ref(&block), self.use_shani);
        } else {
            let mut tail = [[0u8; 64]; 2];
            tail[0][..rem.len()].copy_from_slice(rem);
            tail[0][rem.len()] = 0x80;
            tail[1][56..64].copy_from_slice(&inner_bits.to_be_bytes());
            sha256_compress_blocks(&mut inner, &tail, self.use_shani);
        }

        // Outer message is always 32 bytes (inner digest); total outer bits = (64 + 32) * 8 = 768.
        let mut outer_block = [0u8; 64];
        let mut i = 0;
        while i < 8 {
            let base = i * 4;
            outer_block[base..base + 4].copy_from_slice(&inner[i].to_be_bytes());
            i += 1;
        }
        outer_block[32] = 0x80;
        outer_block[56..64].copy_from_slice(&768u64.to_be_bytes());

        let mut outer = self.opad_state;
        sha256_compress_blocks(&mut outer, core::slice::from_ref(&outer_block), self.use_shani);

        let mut j = 0;
        while j < 8 {
            let base = j * 4;
            output[base..base + 4].copy_from_slice(&outer[j].to_be_bytes());
            j += 1;
        }
    }
}

/// Fast chunked XOR (`dst[i] ^= src[i]`) using 16-byte / 8-byte words.
#[inline]
pub(crate) fn xor_slices_fast(dst: &mut [u8], src: &[u8]) {
    debug_assert_eq!(dst.len(), src.len());
    let len = dst.len();
    let mut offset = 0;
    while offset + 16 <= len {
        let a = u128::from_ne_bytes(dst[offset..offset + 16].try_into().unwrap());
        let b = u128::from_ne_bytes(src[offset..offset + 16].try_into().unwrap());
        dst[offset..offset + 16].copy_from_slice(&(a ^ b).to_ne_bytes());
        offset += 16;
    }
    if offset + 8 <= len {
        let a = u64::from_ne_bytes(dst[offset..offset + 8].try_into().unwrap());
        let b = u64::from_ne_bytes(src[offset..offset + 8].try_into().unwrap());
        dst[offset..offset + 8].copy_from_slice(&(a ^ b).to_ne_bytes());
        offset += 8;
    }
    while offset < len {
        dst[offset] ^= src[offset];
        offset += 1;
    }
}

/// Pure-Rust runtime-detected x86/x86_64 AES-NI key schedule and 8-way pipelined CTR.
/// Supports AES-128, AES-192, and AES-256 with zero FFI overhead on both Linux and Windows.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[repr(align(16))]
pub(crate) struct AesNiKey {
    round_keys: [[u8; 16]; 15],
    rounds: u8,
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
impl Drop for AesNiKey {
    fn drop(&mut self) {
        for rk in &mut self.round_keys {
            volatile_zero_bytes(rk);
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
impl AesNiKey {
    pub(crate) fn try_from_key(key: &[u8]) -> Option<Self> {
        if !(std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("sse4.1")
            && std::arch::is_x86_feature_detected!("sse2"))
        {
            return None;
        }
        if !matches!(key.len(), 16 | 24 | 32) {
            return None;
        }
        // SAFETY: runtime detection verified aes + sse4.1; key length validated above.
        Some(unsafe { Self::expand_aesni(key) })
    }

    #[target_feature(enable = "aes,sse4.1,sse2")]
    unsafe fn expand_aesni(key: &[u8]) -> Self {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        macro_rules! store_rk {
            ($dst:expr, $v:expr) => {
                // SAFETY: $dst is a valid 16-byte array.
                unsafe { _mm_storeu_si128($dst.as_mut_ptr().cast(), $v) };
            };
        }

        let mut round_keys = [[0u8; 16]; 15];
        match key.len() {
            16 => {
                macro_rules! step128 {
                    ($k:ident, $rcon:expr, $idx:expr) => {{
                        let kg = _mm_aeskeygenassist_si128($k, $rcon);
                        let mut t = _mm_slli_si128($k, 4);
                        $k = _mm_xor_si128($k, t);
                        t = _mm_slli_si128(t, 4);
                        $k = _mm_xor_si128($k, t);
                        t = _mm_slli_si128(t, 4);
                        $k = _mm_xor_si128($k, t);
                        $k = _mm_xor_si128($k, _mm_shuffle_epi32(kg, 0xFF));
                        store_rk!(round_keys[$idx], $k);
                    }};
                }
                // SAFETY: key.len() == 16.
                let mut k = unsafe { _mm_loadu_si128(key.as_ptr().cast()) };
                store_rk!(round_keys[0], k);
                step128!(k, 0x01, 1);
                step128!(k, 0x02, 2);
                step128!(k, 0x04, 3);
                step128!(k, 0x08, 4);
                step128!(k, 0x10, 5);
                step128!(k, 0x20, 6);
                step128!(k, 0x40, 7);
                step128!(k, 0x80, 8);
                step128!(k, 0x1B, 9);
                step128!(k, 0x36, 10);
                Self {
                    round_keys,
                    rounds: 10,
                }
            }
            24 => {
                // Intel AES-NI whitepaper AES-192 key expansion.
                macro_rules! step192 {
                    ($t1:ident, $t3:ident, $rcon:expr) => {{
                        let t2 = _mm_shuffle_epi32(_mm_aeskeygenassist_si128($t3, $rcon), 0x55);
                        let mut t4 = _mm_slli_si128($t1, 4);
                        $t1 = _mm_xor_si128($t1, t4);
                        t4 = _mm_slli_si128(t4, 4);
                        $t1 = _mm_xor_si128($t1, t4);
                        t4 = _mm_slli_si128(t4, 4);
                        $t1 = _mm_xor_si128($t1, t4);
                        $t1 = _mm_xor_si128($t1, t2);
                        let t2 = _mm_shuffle_epi32($t1, 0xFF);
                        t4 = _mm_slli_si128($t3, 4);
                        $t3 = _mm_xor_si128($t3, t4);
                        $t3 = _mm_xor_si128($t3, t2);
                    }};
                }
                macro_rules! combine_lo_hi {
                    ($lo:expr, $hi:expr) => {
                        _mm_castpd_si128(_mm_shuffle_pd(
                            _mm_castsi128_pd($lo),
                            _mm_castsi128_pd($hi),
                            0,
                        ))
                    };
                }
                macro_rules! combine_hi_lo {
                    ($a:expr, $b:expr) => {
                        _mm_castpd_si128(_mm_shuffle_pd(
                            _mm_castsi128_pd($a),
                            _mm_castsi128_pd($b),
                            1,
                        ))
                    };
                }
                let mut hi_pad = [0u8; 16];
                hi_pad[..8].copy_from_slice(&key[16..24]);
                // SAFETY: key.len() == 24 and hi_pad is 16 bytes.
                let mut t1 = unsafe { _mm_loadu_si128(key.as_ptr().cast()) };
                let mut t3 = unsafe { _mm_loadu_si128(hi_pad.as_ptr().cast()) };
                volatile_zero_bytes(&mut hi_pad);

                store_rk!(round_keys[0], t1);
                let mut rk1 = t3;
                step192!(t1, t3, 0x01);
                store_rk!(round_keys[1], combine_lo_hi!(rk1, t1));
                store_rk!(round_keys[2], combine_hi_lo!(t1, t3));

                step192!(t1, t3, 0x02);
                store_rk!(round_keys[3], t1);
                rk1 = t3;
                step192!(t1, t3, 0x04);
                store_rk!(round_keys[4], combine_lo_hi!(rk1, t1));
                store_rk!(round_keys[5], combine_hi_lo!(t1, t3));

                step192!(t1, t3, 0x08);
                store_rk!(round_keys[6], t1);
                rk1 = t3;
                step192!(t1, t3, 0x10);
                store_rk!(round_keys[7], combine_lo_hi!(rk1, t1));
                store_rk!(round_keys[8], combine_hi_lo!(t1, t3));

                step192!(t1, t3, 0x20);
                store_rk!(round_keys[9], t1);
                rk1 = t3;
                step192!(t1, t3, 0x40);
                store_rk!(round_keys[10], combine_lo_hi!(rk1, t1));
                store_rk!(round_keys[11], combine_hi_lo!(t1, t3));

                step192!(t1, t3, 0x80);
                store_rk!(round_keys[12], t1);
                let _ = t3;
                Self {
                    round_keys,
                    rounds: 12,
                }
            }
            32 => {
                // Intel AES-NI whitepaper AES-256 key expansion.
                macro_rules! step256_a {
                    ($t1:ident, $t3:ident, $rcon:expr, $idx:expr) => {{
                        let t2 = _mm_shuffle_epi32(_mm_aeskeygenassist_si128($t3, $rcon), 0xFF);
                        let mut t4 = _mm_slli_si128($t1, 4);
                        $t1 = _mm_xor_si128($t1, t4);
                        t4 = _mm_slli_si128(t4, 4);
                        $t1 = _mm_xor_si128($t1, t4);
                        t4 = _mm_slli_si128(t4, 4);
                        $t1 = _mm_xor_si128($t1, t4);
                        $t1 = _mm_xor_si128($t1, t2);
                        store_rk!(round_keys[$idx], $t1);
                    }};
                }
                macro_rules! step256_b {
                    ($t1:ident, $t3:ident, $idx:expr) => {{
                        let t4 = _mm_aeskeygenassist_si128($t1, 0x00);
                        let t2 = _mm_shuffle_epi32(t4, 0xAA);
                        let mut tmp = _mm_slli_si128($t3, 4);
                        $t3 = _mm_xor_si128($t3, tmp);
                        tmp = _mm_slli_si128(tmp, 4);
                        $t3 = _mm_xor_si128($t3, tmp);
                        tmp = _mm_slli_si128(tmp, 4);
                        $t3 = _mm_xor_si128($t3, tmp);
                        $t3 = _mm_xor_si128($t3, t2);
                        store_rk!(round_keys[$idx], $t3);
                    }};
                }
                // SAFETY: key.len() == 32.
                let mut t1 = unsafe { _mm_loadu_si128(key.as_ptr().cast()) };
                let mut t3 = unsafe { _mm_loadu_si128(key.as_ptr().add(16).cast()) };
                store_rk!(round_keys[0], t1);
                store_rk!(round_keys[1], t3);

                step256_a!(t1, t3, 0x01, 2);
                step256_b!(t1, t3, 3);
                step256_a!(t1, t3, 0x02, 4);
                step256_b!(t1, t3, 5);
                step256_a!(t1, t3, 0x04, 6);
                step256_b!(t1, t3, 7);
                step256_a!(t1, t3, 0x08, 8);
                step256_b!(t1, t3, 9);
                step256_a!(t1, t3, 0x10, 10);
                step256_b!(t1, t3, 11);
                step256_a!(t1, t3, 0x20, 12);
                step256_b!(t1, t3, 13);
                step256_a!(t1, t3, 0x40, 14);
                Self {
                    round_keys,
                    rounds: 14,
                }
            }
            _ => unreachable!("key length validated before expand_aesni"),
        }
    }

    #[inline]
    pub(crate) fn encrypt_block(&self, block: &mut [u8; 16]) {
        // SAFETY: `AesNiKey` can only be constructed when aes + sse4.1 were detected.
        unsafe { self.encrypt_block_aesni(block) }
    }

    #[target_feature(enable = "aes,sse4.1,sse2")]
    unsafe fn encrypt_block_aesni(&self, block: &mut [u8; 16]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let rounds = usize::from(self.rounds);
        // SAFETY: block and round_keys[..=rounds] are valid 16-byte arrays.
        unsafe {
            let mut b = _mm_loadu_si128(block.as_ptr().cast());
            b = _mm_xor_si128(b, _mm_loadu_si128(self.round_keys[0].as_ptr().cast()));
            let mut r = 1;
            while r < rounds {
                b = _mm_aesenc_si128(b, _mm_loadu_si128(self.round_keys[r].as_ptr().cast()));
                r += 1;
            }
            b = _mm_aesenclast_si128(b, _mm_loadu_si128(self.round_keys[rounds].as_ptr().cast()));
            _mm_storeu_si128(block.as_mut_ptr().cast(), b);
        }
    }

    #[inline]
    pub(crate) fn xor_ctr_stream(
        &self,
        prefix: [u8; 4],
        state_bytes: [u8; 8],
        start_counter: u32,
        payload: &mut [u8],
    ) {
        // SAFETY: `AesNiKey` can only be constructed when aes + sse4.1 were detected.
        unsafe { self.xor_ctr_stream_aesni(prefix, state_bytes, start_counter, payload) }
    }

    #[target_feature(enable = "aes,sse4.1,sse2")]
    unsafe fn xor_ctr_stream_aesni(
        &self,
        prefix: [u8; 4],
        state_bytes: [u8; 8],
        start_counter: u32,
        payload: &mut [u8],
    ) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let rounds = usize::from(self.rounds);
        let mut base_bytes = [0u8; 16];
        base_bytes[..4].copy_from_slice(&prefix);
        base_bytes[4..12].copy_from_slice(&state_bytes);
        // SAFETY: base_bytes is 16 bytes; round_keys has 15 entries (>= rounds + 1).
        let base = unsafe { _mm_loadu_si128(base_bytes.as_ptr().cast()) };
        let rk0 = unsafe { _mm_loadu_si128(self.round_keys[0].as_ptr().cast()) };
        let rk_last = unsafe { _mm_loadu_si128(self.round_keys[rounds].as_ptr().cast()) };

        let mut counter = start_counter;
        let mut offset = 0usize;
        let len = payload.len();

        // 8-way pipelined AES-NI CTR (128 bytes per iteration).
        while offset + 128 <= len {
            let mut b0 = _mm_xor_si128(_mm_insert_epi32(base, counter.to_be() as i32, 3), rk0);
            let mut b1 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(1).to_be() as i32, 3),
                rk0,
            );
            let mut b2 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(2).to_be() as i32, 3),
                rk0,
            );
            let mut b3 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(3).to_be() as i32, 3),
                rk0,
            );
            let mut b4 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(4).to_be() as i32, 3),
                rk0,
            );
            let mut b5 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(5).to_be() as i32, 3),
                rk0,
            );
            let mut b6 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(6).to_be() as i32, 3),
                rk0,
            );
            let mut b7 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(7).to_be() as i32, 3),
                rk0,
            );
            counter = counter.wrapping_add(8);

            let mut r = 1;
            while r < rounds {
                // SAFETY: r < rounds <= 14 < 15.
                let rk = unsafe { _mm_loadu_si128(self.round_keys[r].as_ptr().cast()) };
                b0 = _mm_aesenc_si128(b0, rk);
                b1 = _mm_aesenc_si128(b1, rk);
                b2 = _mm_aesenc_si128(b2, rk);
                b3 = _mm_aesenc_si128(b3, rk);
                b4 = _mm_aesenc_si128(b4, rk);
                b5 = _mm_aesenc_si128(b5, rk);
                b6 = _mm_aesenc_si128(b6, rk);
                b7 = _mm_aesenc_si128(b7, rk);
                r += 1;
            }
            b0 = _mm_aesenclast_si128(b0, rk_last);
            b1 = _mm_aesenclast_si128(b1, rk_last);
            b2 = _mm_aesenclast_si128(b2, rk_last);
            b3 = _mm_aesenclast_si128(b3, rk_last);
            b4 = _mm_aesenclast_si128(b4, rk_last);
            b5 = _mm_aesenclast_si128(b5, rk_last);
            b6 = _mm_aesenclast_si128(b6, rk_last);
            b7 = _mm_aesenclast_si128(b7, rk_last);

            // SAFETY: offset + 128 <= payload.len().
            unsafe {
                let p = payload.as_mut_ptr().add(offset);
                _mm_storeu_si128(p.cast(), _mm_xor_si128(_mm_loadu_si128(p.cast()), b0));
                let p1 = p.add(16);
                _mm_storeu_si128(p1.cast(), _mm_xor_si128(_mm_loadu_si128(p1.cast()), b1));
                let p2 = p.add(32);
                _mm_storeu_si128(p2.cast(), _mm_xor_si128(_mm_loadu_si128(p2.cast()), b2));
                let p3 = p.add(48);
                _mm_storeu_si128(p3.cast(), _mm_xor_si128(_mm_loadu_si128(p3.cast()), b3));
                let p4 = p.add(64);
                _mm_storeu_si128(p4.cast(), _mm_xor_si128(_mm_loadu_si128(p4.cast()), b4));
                let p5 = p.add(80);
                _mm_storeu_si128(p5.cast(), _mm_xor_si128(_mm_loadu_si128(p5.cast()), b5));
                let p6 = p.add(96);
                _mm_storeu_si128(p6.cast(), _mm_xor_si128(_mm_loadu_si128(p6.cast()), b6));
                let p7 = p.add(112);
                _mm_storeu_si128(p7.cast(), _mm_xor_si128(_mm_loadu_si128(p7.cast()), b7));
            }
            offset += 128;
        }

        // 4-way pipelined AES-NI CTR (64 bytes).
        if offset + 64 <= len {
            let mut b0 = _mm_xor_si128(_mm_insert_epi32(base, counter.to_be() as i32, 3), rk0);
            let mut b1 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(1).to_be() as i32, 3),
                rk0,
            );
            let mut b2 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(2).to_be() as i32, 3),
                rk0,
            );
            let mut b3 = _mm_xor_si128(
                _mm_insert_epi32(base, counter.wrapping_add(3).to_be() as i32, 3),
                rk0,
            );
            counter = counter.wrapping_add(4);

            let mut r = 1;
            while r < rounds {
                // SAFETY: r < rounds <= 14 < 15.
                let rk = unsafe { _mm_loadu_si128(self.round_keys[r].as_ptr().cast()) };
                b0 = _mm_aesenc_si128(b0, rk);
                b1 = _mm_aesenc_si128(b1, rk);
                b2 = _mm_aesenc_si128(b2, rk);
                b3 = _mm_aesenc_si128(b3, rk);
                r += 1;
            }
            b0 = _mm_aesenclast_si128(b0, rk_last);
            b1 = _mm_aesenclast_si128(b1, rk_last);
            b2 = _mm_aesenclast_si128(b2, rk_last);
            b3 = _mm_aesenclast_si128(b3, rk_last);

            // SAFETY: offset + 64 <= payload.len().
            unsafe {
                let p = payload.as_mut_ptr().add(offset);
                _mm_storeu_si128(p.cast(), _mm_xor_si128(_mm_loadu_si128(p.cast()), b0));
                let p1 = p.add(16);
                _mm_storeu_si128(p1.cast(), _mm_xor_si128(_mm_loadu_si128(p1.cast()), b1));
                let p2 = p.add(32);
                _mm_storeu_si128(p2.cast(), _mm_xor_si128(_mm_loadu_si128(p2.cast()), b2));
                let p3 = p.add(48);
                _mm_storeu_si128(p3.cast(), _mm_xor_si128(_mm_loadu_si128(p3.cast()), b3));
            }
            offset += 64;
        }

        // Remaining full 16-byte blocks.
        while offset + 16 <= len {
            let mut b = _mm_xor_si128(_mm_insert_epi32(base, counter.to_be() as i32, 3), rk0);
            counter = counter.wrapping_add(1);
            let mut r = 1;
            while r < rounds {
                // SAFETY: r < rounds <= 14 < 15.
                let rk = unsafe { _mm_loadu_si128(self.round_keys[r].as_ptr().cast()) };
                b = _mm_aesenc_si128(b, rk);
                r += 1;
            }
            b = _mm_aesenclast_si128(b, rk_last);
            // SAFETY: offset + 16 <= payload.len().
            unsafe {
                let p = payload.as_mut_ptr().add(offset);
                _mm_storeu_si128(p.cast(), _mm_xor_si128(_mm_loadu_si128(p.cast()), b));
            }
            offset += 16;
        }

        // Partial tail (< 16 bytes).
        if offset < len {
            let mut b = _mm_xor_si128(_mm_insert_epi32(base, counter.to_be() as i32, 3), rk0);
            let mut r = 1;
            while r < rounds {
                // SAFETY: r < rounds <= 14 < 15.
                let rk = unsafe { _mm_loadu_si128(self.round_keys[r].as_ptr().cast()) };
                b = _mm_aesenc_si128(b, rk);
                r += 1;
            }
            b = _mm_aesenclast_si128(b, rk_last);
            let mut ks = [0u8; 16];
            // SAFETY: ks is a 16-byte stack array.
            unsafe { _mm_storeu_si128(ks.as_mut_ptr().cast(), b) };
            let rem = len - offset;
            for i in 0..rem {
                payload[offset + i] ^= ks[i];
            }
        }
    }
}

/// Number of 16-byte AES-CTR blocks batched per backend ECB call on fallback paths.
pub(crate) const CTR_BATCH_BLOCKS: usize = 64;
pub(crate) const CTR_BATCH_BYTES: usize = CTR_BATCH_BLOCKS * 16;

/// Fill `out` (length = `blocks * 16`) with sequential CTR blocks
/// `prefix || state_bytes || (counter + i).to_be_bytes()`.
#[inline]
pub(crate) fn fill_ctr_blocks(
    out: &mut [u8],
    prefix: [u8; 4],
    state_bytes: [u8; 8],
    counter: &mut u32,
) {
    debug_assert_eq!(out.len() % 16, 0);
    let mut c = *counter;
    for chunk in out.chunks_exact_mut(16) {
        chunk[..4].copy_from_slice(&prefix);
        chunk[4..12].copy_from_slice(&state_bytes);
        chunk[12..16].copy_from_slice(&c.to_be_bytes());
        c = c.wrapping_add(1);
    }
    *counter = c;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc4231_and_boundary_lengths() {
        // RFC 4231 Test Case 1 (20-byte key zero-padded to 32 bytes).
        let mut key = [0u8; 32];
        key[..20].fill(0x0b);
        let hmac = HmacSha256Key::new(&key);
        let mut out = [0u8; 32];
        hmac.mac(b"Hi There", &mut out);
        assert_eq!(
            out,
            [
                0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf, 0x0b,
                0xf1, 0x2b, 0x88, 0x1d, 0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9, 0x37, 0x6c,
                0x2e, 0x32, 0xcf, 0xf7,
            ]
        );

        // RFC 4231 Test Case 3 (20-byte key 0xaa, 50-byte data 0xdd).
        let mut key3 = [0u8; 32];
        key3[..20].fill(0xaa);
        let hmac3 = HmacSha256Key::new(&key3);
        hmac3.mac(&[0xdd; 50], &mut out);
        assert_eq!(
            out,
            [
                0x77, 0x3e, 0xa9, 0x1e, 0x36, 0x80, 0x0e, 0x46, 0x85, 0x4d, 0xb8, 0xeb, 0xd0, 0x91,
                0x81, 0xa7, 0x29, 0x59, 0x09, 0x8b, 0x3e, 0xf8, 0xc1, 0x22, 0xd9, 0x63, 0x55, 0x14,
                0xce, 0xd5, 0x65, 0xfe,
            ]
        );

        // Cross-verify against OpenSSL on Linux across all block-padding boundaries.
        #[cfg(target_os = "linux")]
        {
            use openssl::{hash::MessageDigest, pkey::PKey, sign::Signer};
            let mut key_full = [0u8; 32];
            for (i, b) in key_full.iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(37).wrapping_add(11);
            }
            let fast = HmacSha256Key::new(&key_full);
            let pkey = PKey::hmac(&key_full).unwrap();
            let msg: Vec<u8> = (0..2048).map(|i| ((i * 131 + 7) & 0xFF) as u8).collect();
            for &len in &[
                0, 1, 15, 16, 31, 32, 54, 55, 56, 57, 63, 64, 65, 118, 119, 120, 121, 127, 128,
                129, 255, 256, 512, 1024, 1400, 1536, 2048,
            ] {
                let mut got = [0u8; 32];
                fast.mac(&msg[..len], &mut got);
                let mut expected = [0u8; 32];
                let mut signer = Signer::new(MessageDigest::sha256(), &pkey).unwrap();
                assert_eq!(signer.sign_oneshot(&mut expected, &msg[..len]).unwrap(), 32);
                assert_eq!(got, expected, "HMAC-SHA256 mismatch at len={len}");
            }
        }
    }

    #[cfg(all(target_os = "linux", any(target_arch = "x86", target_arch = "x86_64")))]
    #[test]
    fn aesni_key_matches_openssl_for_128_192_256_and_ctr_wraparound() {
        use openssl::symm::{Cipher, Crypter, Mode};

        for (key_len, cipher) in [
            (16usize, Cipher::aes_128_ecb()),
            (24usize, Cipher::aes_192_ecb()),
            (32usize, Cipher::aes_256_ecb()),
        ] {
            let key: Vec<u8> = (0..key_len)
                .map(|i| (i as u8).wrapping_mul(73).wrapping_add(19))
                .collect();
            let Some(aesni) = AesNiKey::try_from_key(&key) else {
                return;
            };
            let mut ossl = Crypter::new(cipher, Mode::Encrypt, &key, None).unwrap();
            ossl.pad(false);

            // Single-block parity.
            for b in 0..8u8 {
                let mut block = [b.wrapping_mul(29); 16];
                let mut expected = [0u8; 32];
                assert_eq!(ossl.update(&block, &mut expected).unwrap(), 16);
                aesni.encrypt_block(&mut block);
                assert_eq!(&block[..], &expected[..16], "AES-{key_len} block mismatch");
            }

            // Multi-length CTR parity with 32-bit counter wraparound.
            let prefix = [0xf0, 0xf1, 0xf2, 0xf3];
            let state_bytes = [0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87];
            let start_counter = u32::MAX - 5;
            for &len in &[
                0, 1, 15, 16, 17, 31, 32, 63, 64, 65, 127, 128, 129, 191, 192, 193, 255, 256, 511,
                1023, 1024, 1025, 1400, 1536,
            ] {
                let mut got: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(17)).collect();
                let mut expected = got.clone();
                aesni.xor_ctr_stream(prefix, state_bytes, start_counter, &mut got);

                let mut ctr = start_counter;
                let mut off = 0;
                while off < len {
                    let mut blk = [0u8; 16];
                    blk[..4].copy_from_slice(&prefix);
                    blk[4..12].copy_from_slice(&state_bytes);
                    blk[12..16].copy_from_slice(&ctr.to_be_bytes());
                    ctr = ctr.wrapping_add(1);
                    let mut ks = [0u8; 32];
                    assert_eq!(ossl.update(&blk, &mut ks).unwrap(), 16);
                    let n = (len - off).min(16);
                    for i in 0..n {
                        expected[off + i] ^= ks[i];
                    }
                    off += n;
                }
                assert_eq!(
                    got, expected,
                    "AES-NI CTR mismatch for key_len={key_len}, len={len}"
                );
            }
        }
    }
}
