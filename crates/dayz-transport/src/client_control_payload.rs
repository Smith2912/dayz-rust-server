//! Bounded views of four structural payloads, not admission or full packet decoding.
use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadError {
    ShortId,
    UnknownId,
    WrongCanonicalLength,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClientControlPayload<'a> {
    Id111044ec(Word4<'a>),
    Ideee191ae(Word4<'a>),
    Idbbba1564(Words4And8<'a>),
    Idccca5e62(Ccca<'a>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Word4<'a> {
    bytes: &'a [u8],
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Words4And8<'a> {
    bytes: &'a [u8],
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ccca<'a> {
    bytes: &'a [u8],
}

// Payload bytes and fields may be sensitive; Debug must not print them.
impl fmt::Debug for ClientControlPayload<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Id111044ec(_) => "Id111044ec(..)",
            Self::Ideee191ae(_) => "Ideee191ae(..)",
            Self::Idbbba1564(_) => "Idbbba1564(..)",
            Self::Idccca5e62(_) => "Idccca5e62(..)",
        })
    }
}
macro_rules! redacted_debug { ($($t:ident),*) => {$(impl fmt::Debug for $t<'_> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(concat!(stringify!($t), "(..)")) } })*}; }
redacted_debug!(Word4, Words4And8, Ccca);
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("validated payload length"),
    )
}
impl<'a> Word4<'a> {
    pub fn raw(&self) -> &'a [u8] {
        self.bytes
    }
    pub fn word_at_4(&self) -> u32 {
        word(self.bytes, 4)
    }
}
impl<'a> Words4And8<'a> {
    pub fn raw(&self) -> &'a [u8] {
        self.bytes
    }
    pub fn word_at_4(&self) -> u32 {
        word(self.bytes, 4)
    }
    pub fn word_at_8(&self) -> u32 {
        word(self.bytes, 8)
    }
}
impl<'a> Ccca<'a> {
    pub fn raw(&self) -> &'a [u8] {
        self.bytes
    }
    pub fn word_at_4(&self) -> u32 {
        word(self.bytes, 4)
    }
    pub fn word_at_fb(&self) -> u32 {
        word(self.bytes, 0xfb)
    }
    pub fn word_at_101(&self) -> u32 {
        word(self.bytes, 0x101)
    }
    pub fn password_bytes(&self) -> &[u8] {
        &self.bytes[0x6d..0x95]
    }
}
impl<'a> ClientControlPayload<'a> {
    pub fn decode(bytes: &'a [u8]) -> Result<Self, PayloadError> {
        let id = bytes.get(..4).ok_or(PayloadError::ShortId)?;
        let id = u32::from_le_bytes(id.try_into().expect("four bytes"));
        let required = match id {
            0x1110_44ec | 0xeee1_91ae => 8,
            0xbbba_1564 => 12,
            0xccca_5e62 => 0x105,
            _ => return Err(PayloadError::UnknownId),
        };
        if bytes.len() != required {
            return Err(PayloadError::WrongCanonicalLength);
        }
        Ok(match id {
            0x1110_44ec => Self::Id111044ec(Word4 { bytes }),
            0xeee1_91ae => Self::Ideee191ae(Word4 { bytes }),
            0xbbba_1564 => Self::Idbbba1564(Words4And8 { bytes }),
            0xccca_5e62 => Self::Idccca5e62(Ccca { bytes }),
            _ => unreachable!(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shapes_little_endian_and_borrowed_unknown_bytes() {
        for id in [0x1110_44ecu32, 0xeee1_91ae] {
            let mut b = [0u8; 8];
            b[..4].copy_from_slice(&id.to_le_bytes());
            b[4..].copy_from_slice(&0x78563412u32.to_le_bytes());
            let v = ClientControlPayload::decode(&b).unwrap();
            match v {
                ClientControlPayload::Id111044ec(x) | ClientControlPayload::Ideee191ae(x) => {
                    assert_eq!(x.word_at_4(), 0x78563412);
                    assert_eq!(x.raw().as_ptr(), b.as_ptr());
                }
                _ => panic!(),
            }
        }
        let mut b = [0u8; 12];
        b[..4].copy_from_slice(&0xbbba1564u32.to_le_bytes());
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        b[8..].copy_from_slice(&0x12345678u32.to_le_bytes());
        let ClientControlPayload::Idbbba1564(v) = ClientControlPayload::decode(&b).unwrap() else {
            panic!()
        };
        assert_eq!((v.word_at_4(), v.word_at_8()), (1, 0x12345678));
        assert_eq!(v.raw().as_ptr(), b.as_ptr());
        let mut c = [0xa5u8; 0x105];
        c[..4].copy_from_slice(&0xccca5e62u32.to_le_bytes());
        c[4..8].copy_from_slice(&0x12345678u32.to_le_bytes());
        c[0xfb..0xff].copy_from_slice(&0x87654321u32.to_le_bytes());
        c[0x101..].copy_from_slice(&0xabcdef01u32.to_le_bytes());
        let ClientControlPayload::Idccca5e62(v) = ClientControlPayload::decode(&c).unwrap() else {
            panic!()
        };
        assert_eq!(
            (v.word_at_4(), v.word_at_fb(), v.word_at_101()),
            (0x12345678, 0x87654321, 0xabcdef01)
        );
        assert_eq!(v.raw(), &c);
        assert_eq!(v.raw().as_ptr(), c.as_ptr());
        assert!(!format!("{v:?}").contains("305419896"));
    }
    #[test]
    fn rejects_bad_id_and_noncanonical_lengths() {
        for n in 0..4 {
            assert_eq!(
                ClientControlPayload::decode(&[0; 3][..n]),
                Err(PayloadError::ShortId)
            );
        }
        assert_eq!(
            ClientControlPayload::decode(&[0; 4]),
            Err(PayloadError::UnknownId)
        );
        for (id, n) in [
            (0x111044ecu32, 8),
            (0xeee191ae, 8),
            (0xbbba1564, 12),
            (0xccca5e62, 0x105),
        ] {
            for size in [4, n - 1, n + 1] {
                let mut b = vec![0; size];
                b[..4].copy_from_slice(&id.to_le_bytes());
                assert_eq!(
                    ClientControlPayload::decode(&b),
                    Err(PayloadError::WrongCanonicalLength)
                );
            }
        }
    }
}
