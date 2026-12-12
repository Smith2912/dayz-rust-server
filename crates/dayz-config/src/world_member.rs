//! The exact current Chernarus config member, without loading its 235 MB PBO.
//!
//! Admission authenticates these owned member bytes only. The identity's package
//! hash, index and span are recorded comparison pins. A world owner must separately
//! verify and retain the actual container before using this as its definition.
use super::{
    CompiledConfig, SourceError, SourceErrorKind, SourceIdentity, SourceKind, source_error,
    verify_header,
};
use sha2::{Digest, Sha256};

pub const MEMBER_BYTES: usize = 38_258;
pub const MEMBER_SHA256: [u8; 32] = [
    0xe0, 0xe1, 0x31, 0x7c, 0x09, 0x7c, 0x50, 0xd3, 0x53, 0x78, 0xa2, 0xa5, 0xba, 0x1e, 0x77, 0xb8,
    0x82, 0xf8, 0x38, 0x09, 0x84, 0x66, 0x7b, 0x17, 0xb1, 0xd4, 0x53, 0x9b, 0xab, 0x2a, 0x27, 0xa7,
];

pub struct WorldConfigMember {
    bytes: Vec<u8>,
    identity: SourceIdentity,
}

impl WorldConfigMember {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, SourceError> {
        if bytes.len() != MEMBER_BYTES {
            return Err(source_error(
                SourceErrorKind::Bytes,
                None,
                "current world config member length differs",
            ));
        }
        let actual: [u8; 32] = Sha256::digest(&bytes).into();
        if actual != MEMBER_SHA256 {
            return Err(source_error(
                SourceErrorKind::MemberIdentity,
                None,
                "current world config member digest differs",
            ));
        }
        verify_header(&bytes, 38_111)?;
        Ok(Self {
            bytes,
            identity: SourceIdentity {
                kind: SourceKind::WorldMemberOnly,
                package_sha256: [
                    0x39, 0x12, 0x4a, 0x97, 0x0c, 0x1d, 0x86, 0x72, 0xb0, 0x55, 0x8d, 0xe1, 0x8d,
                    0x2e, 0x0c, 0xd7, 0x9a, 0x50, 0x6b, 0xfe, 0xd3, 0x71, 0xb3, 0xd8, 0x64, 0x4a,
                    0xd0, 0x76, 0x9d, 0x95, 0x75, 0x8a,
                ],
                member_sha256: actual,
                member_index: 1,
                member_name: "config.bin",
                member_span: 235_121_712..235_159_970,
                enum_region: 38_111..MEMBER_BYTES,
            },
        })
    }

    /// Queries validate reached local tables; no inheritance or effective mount.
    pub fn compiled_view(&self) -> CompiledConfig<'_> {
        CompiledConfig {
            identity: &self.identity,
            bytes: &self.bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c113_member_guards_reject_truncation_and_substitution() {
        for size in [0, MEMBER_BYTES - 1, MEMBER_BYTES + 1] {
            assert!(matches!(
                WorldConfigMember::from_bytes(vec![0; size]),
                Err(SourceError {
                    kind: SourceErrorKind::Bytes,
                    ..
                })
            ));
        }
        assert!(matches!(
            WorldConfigMember::from_bytes(vec![0; MEMBER_BYTES]),
            Err(SourceError {
                kind: SourceErrorKind::MemberIdentity,
                ..
            })
        ));
    }

    #[test]
    #[ignore = "requires explicit DAYZ_ALPHA_WORLD_PBO; authenticates member only"]
    fn c113_installed_world_declared_path() {
        use std::io::{Read, Seek, SeekFrom};
        let path =
            std::env::var_os("DAYZ_ALPHA_WORLD_PBO").expect("explicit world fixture required");
        let mut file = std::fs::File::open(path).expect("world fixture must exist");
        file.seek(SeekFrom::Start(235_121_712)).unwrap();
        let mut bytes = vec![0; MEMBER_BYTES];
        file.read_exact(&mut bytes).unwrap();
        let member = WorldConfigMember::from_bytes(bytes).unwrap();
        let result = member
            .compiled_view()
            .query_declared(
                &[b"CfgWorlds", b"ChernarusPlus", b"worldName"],
                super::super::QueryLimits::default(),
            )
            .unwrap();
        assert_eq!(
            result.value.value,
            super::super::DeclaredValue::StringBytes(
                br"DZ\worlds\chernarusplus\world\ChernarusPlus.wrp"
            )
        );
        assert_eq!(
            member.compiled_view().identity().kind,
            SourceKind::WorldMemberOnly
        );
    }
}
