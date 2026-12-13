//! Source-bound local declared queries for four measured DayZ config members.
//!
//! Source/header admission is not whole-file validation. Queried local tables are
//! validated; enum regions, post-table bytes and unvisited bodies stay opaque.
use dayz_pbo::{Package, SharedPackageError, SharedPackageErrorKind, SharedPinnedPackage};
use sha2::{Digest, Sha256};
use std::{fmt, ops::Range};
pub mod admin_lists;
pub mod beta_config;
pub mod cli_compat;
pub mod economy_core;
pub mod events_xml;
mod fast_hash;
pub mod messages_xml;
pub mod mission_economy;
pub mod profile;
mod reader;
pub mod server_cfg;
pub mod spawn_points;
pub mod spawnable_types;
pub mod territories_xml;
pub mod types_xml;
pub mod weather_xml;
pub mod world_member;
pub mod xml;
const BIN_PACKAGE_SHA256: [u8; 32] = [
    10, 171, 129, 248, 117, 123, 125, 116, 23, 67, 135, 111, 245, 45, 235, 40, 229, 194, 244, 226,
    52, 166, 222, 163, 188, 183, 107, 125, 188, 162, 180, 211,
];
const BIN_MEMBER_SHA256: [u8; 32] = [
    43, 211, 92, 24, 194, 163, 187, 178, 132, 251, 95, 175, 48, 130, 73, 176, 164, 131, 107, 153,
    53, 63, 52, 152, 17, 100, 159, 89, 43, 166, 110, 241,
];
const SCRIPTS_PACKAGE_SHA256: [u8; 32] = [
    255, 10, 215, 238, 82, 151, 199, 93, 167, 67, 100, 86, 154, 131, 11, 192, 34, 51, 21, 192, 19,
    21, 121, 160, 193, 26, 120, 117, 214, 76, 178, 226,
];
const SCRIPTS_MEMBER_SHA256: [u8; 32] = [
    157, 91, 244, 224, 36, 45, 165, 246, 131, 41, 241, 148, 159, 78, 35, 199, 237, 29, 172, 156,
    77, 15, 188, 185, 75, 65, 75, 126, 44, 193, 219, 120,
];
const CULTIVATION_PACKAGE_SHA256: [u8; 32] = [
    227, 172, 82, 51, 8, 176, 143, 192, 187, 158, 115, 189, 55, 107, 132, 202, 55, 208, 176, 207,
    253, 11, 142, 35, 84, 25, 135, 214, 57, 53, 229, 17,
];
const CULTIVATION_MEMBER_SHA256: [u8; 32] = [
    246, 59, 114, 140, 72, 72, 174, 43, 144, 144, 254, 212, 173, 232, 50, 103, 100, 6, 237, 42,
    213, 238, 164, 57, 13, 232, 7, 207, 48, 242, 171, 81,
];
const CHARACTERS_PACKAGE_SHA256: [u8; 32] = [
    0x4c, 0x2d, 0x27, 0x1b, 0xfe, 0xcd, 0x16, 0x0b, 0x2f, 0xc7, 0x5b, 0xf1, 0x51, 0xdb, 0xb3, 0xfb,
    0x67, 0xb5, 0x8e, 0xc7, 0x23, 0x67, 0x4a, 0xfc, 0xbf, 0x8c, 0xcb, 0xea, 0xd0, 0xf6, 0x4a, 0xb0,
];
const CHARACTERS_MEMBER_SHA256: [u8; 32] = [
    0x0b, 0x06, 0xd0, 0x7e, 0xf8, 0x9f, 0xb0, 0xe1, 0x00, 0xd6, 0xfe, 0x9e, 0xb5, 0x25, 0x75, 0x59,
    0x0c, 0xbf, 0xee, 0xb0, 0x48, 0x3d, 0xf9, 0x8f, 0xb1, 0x98, 0x94, 0x5d, 0xdb, 0xdd, 0x58, 0x60,
];
const DZ_PACKAGE_SHA256: [u8; 32] = [
    0x4f, 0xa4, 0xef, 0x4a, 0xa9, 0x80, 0x81, 0x57, 0x77, 0xa9, 0x62, 0x34, 0x51, 0x21, 0x3c, 0x98,
    0x0f, 0xb0, 0x47, 0xe7, 0xc5, 0x1c, 0xb2, 0xee, 0x3f, 0xe4, 0x74, 0x57, 0x5c, 0x22, 0x2f, 0xa4,
];
const DZ_MEMBER_SHA256: [u8; 32] = [
    0x4e, 0x24, 0xdd, 0x83, 0x70, 0x31, 0xb7, 0x49, 0xff, 0x0e, 0x73, 0x11, 0xe5, 0x06, 0x74, 0x24,
    0x9f, 0xd2, 0x4f, 0xed, 0xea, 0x39, 0xd7, 0x04, 0x27, 0x41, 0x8a, 0x24, 0xab, 0xd2, 0xbb, 0xfc,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Bin,
    Scripts,
    Cultivation,
    Characters,
    Dz,
    /// Only this config member is authenticated; its container is a recorded pin.
    WorldMemberOnly,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceIdentity {
    pub kind: SourceKind,
    pub package_sha256: [u8; 32],
    pub member_sha256: [u8; 32],
    pub member_index: usize,
    pub member_name: &'static str,
    pub member_span: Range<usize>,
    pub enum_region: Range<usize>,
}
#[derive(Debug)]
pub struct ConfigPackage {
    shared: SharedPinnedPackage,
    identity: SourceIdentity,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceErrorKind {
    Bytes,
    PackageIdentity,
    PackageFormat,
    MemberIdentity,
    Header,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError {
    pub kind: SourceErrorKind,
    pub span: Option<Range<usize>>,
    pub message: &'static str,
}
impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at {:?}: {}", self.kind, self.span, self.message)
    }
}
impl std::error::Error for SourceError {}
fn source_error(
    kind: SourceErrorKind,
    span: Option<Range<usize>>,
    message: &'static str,
) -> SourceError {
    SourceError {
        kind,
        span,
        message,
    }
}
impl ConfigPackage {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, SourceError> {
        let is_cultivation = bytes.len() == 453022
            && <[u8; 32]>::from(Sha256::digest(&bytes)) == CULTIVATION_PACKAGE_SHA256;
        let is_characters = bytes.len() == 198584
            && <[u8; 32]>::from(Sha256::digest(&bytes)) == CHARACTERS_PACKAGE_SHA256;
        let is_dz =
            bytes.len() == 2270036 && <[u8; 32]>::from(Sha256::digest(&bytes)) == DZ_PACKAGE_SHA256;
        let policy: &[[u8; 32]] = if is_cultivation {
            &[CULTIVATION_PACKAGE_SHA256]
        } else if is_characters {
            &[CHARACTERS_PACKAGE_SHA256]
        } else if is_dz {
            &[DZ_PACKAGE_SHA256]
        } else {
            &[BIN_PACKAGE_SHA256, SCRIPTS_PACKAGE_SHA256]
        };
        let shared = SharedPinnedPackage::from_bytes(bytes, policy).map_err(legacy_shared_error)?;
        Self::from_shared(shared)
    }
    pub fn from_shared(shared: SharedPinnedPackage) -> Result<Self, SourceError> {
        let digest = shared.actual_sha256();
        let kind = if digest == BIN_PACKAGE_SHA256 {
            SourceKind::Bin
        } else if digest == SCRIPTS_PACKAGE_SHA256 {
            SourceKind::Scripts
        } else if digest == CULTIVATION_PACKAGE_SHA256 {
            SourceKind::Cultivation
        } else if digest == CHARACTERS_PACKAGE_SHA256 {
            SourceKind::Characters
        } else if digest == DZ_PACKAGE_SHA256 {
            SourceKind::Dz
        } else {
            return Err(source_error(
                SourceErrorKind::PackageIdentity,
                None,
                "actual package digest is not pinned",
            ));
        };
        let identity = verify_member(shared.package(), kind, digest)?;
        Ok(Self { shared, identity })
    }
    pub fn shared_package(&self) -> &SharedPinnedPackage {
        &self.shared
    }
    pub fn identity(&self) -> &SourceIdentity {
        &self.identity
    }
    pub fn compiled_view(&self) -> CompiledConfig<'_> {
        CompiledConfig {
            identity: &self.identity,
            bytes: self
                .shared
                .package()
                .stored_member_at(self.identity.member_index)
                .expect("immutable verified member"),
        }
    }
}
fn legacy_shared_error(error: SharedPackageError) -> SourceError {
    let (kind, message) = match error.kind {
        SharedPackageErrorKind::Bytes => {
            (SourceErrorKind::Bytes, "package input must be 1..=16MiB")
        }
        SharedPackageErrorKind::PackageFormat => (
            SourceErrorKind::PackageFormat,
            "package format/checksum rejected",
        ),
        SharedPackageErrorKind::PackageDigest | SharedPackageErrorKind::Policy => (
            SourceErrorKind::PackageIdentity,
            "actual package digest is not pinned",
        ),
    };
    source_error(kind, None, message)
}

fn verify_member(
    package: &Package,
    kind: SourceKind,
    package_sha256: [u8; 32],
) -> Result<SourceIdentity, SourceError> {
    let (index, start, len, package_len, digest, fence) = match kind {
        SourceKind::Bin => (0, 399, 130006, 294513, BIN_MEMBER_SHA256, 129620),
        SourceKind::Scripts => (
            3048,
            14129778,
            71169,
            14366572,
            SCRIPTS_MEMBER_SHA256,
            71165,
        ),
        SourceKind::Cultivation => (6, 43004, 27026, 453022, CULTIVATION_MEMBER_SHA256, 26879),
        SourceKind::Characters => (3, 1939, 186398, 198584, CHARACTERS_MEMBER_SHA256, 186251),
        SourceKind::Dz => (9, 80797, 75331, 2270036, DZ_MEMBER_SHA256, 75184),
        SourceKind::WorldMemberOnly => {
            return Err(source_error(
                SourceErrorKind::PackageIdentity,
                None,
                "world member requires separate container custody",
            ));
        }
    };
    let bad = || {
        source_error(
            SourceErrorKind::MemberIdentity,
            None,
            "config member metadata/digest differs",
        )
    };
    let e = package.archive().entries.get(index).ok_or_else(bad)?;
    if package.bytes_len() != package_len
        || !package.archive().checksum_verified
        || e.name != "config.bin"
        || e.file_offset != start
        || e.stored_size as usize != len
        || e.original_size != 0
        || e.method != 0
    {
        return Err(bad());
    }
    let bytes = package.stored_member_at(index).map_err(|_| bad())?;
    let actual: [u8; 32] = Sha256::digest(bytes).into();
    if actual != digest {
        return Err(bad());
    }
    verify_header(bytes, fence)?;
    Ok(SourceIdentity {
        kind,
        package_sha256,
        member_sha256: actual,
        member_index: index,
        member_name: "config.bin",
        member_span: start..start + len,
        enum_region: fence..len,
    })
}
fn verify_header(bytes: &[u8], fence: usize) -> Result<(), SourceError> {
    if bytes.len() < 16 {
        return Err(source_error(
            SourceErrorKind::Header,
            Some(0..bytes.len()),
            "missing measured header",
        ));
    }
    if &bytes[..12] != b"\0raP\0\0\0\0\x08\0\0\0" {
        return Err(source_error(
            SourceErrorKind::Header,
            Some(0..12),
            "unmeasured header variant",
        ));
    }
    let actual =
        u32::from_le_bytes(bytes[12..16].try_into().expect("four-byte header field")) as usize;
    if actual != fence || actual < 16 || bytes.len().checked_sub(4).is_none_or(|end| actual > end) {
        return Err(source_error(
            SourceErrorKind::Header,
            Some(12..16),
            "enum fence differs or is out of range",
        ));
    }
    Ok(())
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledConfig<'s> {
    identity: &'s SourceIdentity,
    bytes: &'s [u8],
}
impl<'s> CompiledConfig<'s> {
    pub fn identity(&self) -> &SourceIdentity {
        self.identity
    }
    pub fn query_declared(
        &self,
        path: &[&[u8]],
        limits: QueryLimits,
    ) -> Result<QueryResult<'s>, QueryError> {
        reader::query(*self, path, limits)
    }
    /// Enumerate only this package's declared table entries in encoded order.
    /// This does not resolve inheritance, merged addons, or native config order.
    pub fn children_declared(
        &self,
        path: &[&[u8]],
        limits: QueryLimits,
    ) -> Result<DeclaredChildren<'s>, QueryError> {
        reader::children(*self, path, limits)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryErrorKind {
    Path,
    Truncated,
    Unterminated,
    MalformedCount,
    Unsupported,
    OffsetRange,
    CycleOverlap,
    Duplicate,
    KindMismatch,
    NotFoundDeclared,
    Resource,
    Allocation,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    pub kind: QueryErrorKind,
    pub span: Range<usize>,
    pub message: &'static str,
    pub stats: QueryStats,
}
impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at {:?}: {}", self.kind, self.span, self.message)
    }
}
impl std::error::Error for QueryError {}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryLimits {
    pub max_path_segments: usize,
    pub max_segment_bytes: usize,
    pub max_table_entries: usize,
    pub max_total_entries: usize,
    pub max_array_elements: usize,
    pub max_string_bytes: usize,
    pub max_scan_bytes: usize,
    pub max_memory_bytes: usize,
}
impl Default for QueryLimits {
    fn default() -> Self {
        Self {
            max_path_segments: 16,
            max_segment_bytes: 256,
            max_table_entries: 4096,
            max_total_entries: 8192,
            max_array_elements: 4096,
            max_string_bytes: 4096,
            max_scan_bytes: 1048576,
            max_memory_bytes: 1048576,
        }
    }
}
impl QueryLimits {
    fn bounded(self) -> Self {
        Self {
            max_path_segments: self.max_path_segments.min(64),
            max_segment_bytes: self.max_segment_bytes.min(256),
            max_table_entries: self.max_table_entries.min(4096),
            max_total_entries: self.max_total_entries.min(65536),
            max_array_elements: self.max_array_elements.min(16383),
            max_string_bytes: self.max_string_bytes.min(65536),
            max_scan_bytes: self.max_scan_bytes.min(8388608),
            max_memory_bytes: self.max_memory_bytes.min(8388608),
        }
    }
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct QueryStats {
    pub visited_tables: usize,
    pub entries: usize,
    pub array_elements: usize,
    pub scan_bytes: usize,
    pub charged_bytes: usize,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedString<'s> {
    pub bytes: &'s [u8],
    pub encoded_span: Range<usize>,
}
/// One typed scalar array element, including its tag and payload span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedArrayElement<'s> {
    pub value: ArrayElementValue<'s>,
    pub encoded_span: Range<usize>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArrayElementValue<'s> {
    String(LocatedString<'s>),
    F32Bits(u32),
    I32(i32),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpaquePostTableBytes4 {
    pub span: Range<usize>,
    pub bytes: [u8; 4],
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredClass<'s> {
    pub offset: usize,
    pub entry_count: usize,
    pub table_span: Range<usize>,
    pub inheritance: LocatedString<'s>,
    pub post_table: OpaquePostTableBytes4,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredValue<'s> {
    ClassRef(DeclaredClass<'s>),
    /// A locally declared external class name, with no admitted body or parent.
    ExternalClass,
    StringBytes(&'s [u8]),
    F32Bits(u32),
    I32(i32),
    StringArray(Vec<LocatedString<'s>>),
    ScalarArray(Vec<LocatedArrayElement<'s>>),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedValue<'s> {
    pub name: LocatedString<'s>,
    pub value: DeclaredValue<'s>,
    pub record_span: Range<usize>,
    pub value_span: Range<usize>,
    pub package_record_span: Range<usize>,
    pub package_value_span: Range<usize>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryResult<'s> {
    pub value: LocatedValue<'s>,
    pub visited_tables: Vec<DeclaredClass<'s>>,
    pub stats: QueryStats,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclaredChildKind {
    Class,
    ExternalClass,
    String,
    Float,
    Integer,
    StringArray,
    ScalarArray,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredChild<'s> {
    pub name: LocatedString<'s>,
    pub kind: DeclaredChildKind,
    pub record_span: Range<usize>,
    pub package_record_span: Range<usize>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredChildren<'s> {
    pub class: DeclaredClass<'s>,
    pub children: Vec<DeclaredChild<'s>>,
    pub visited_tables: Vec<DeclaredClass<'s>>,
    pub stats: QueryStats,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_header_admission_preserves_opaque_enum_scope() {
        let mut b = b"\0raP\0\0\0\0\x08\0\0\0".to_vec();
        b.extend(20u32.to_le_bytes());
        b.extend([0; 4]);
        b.extend(23u32.to_le_bytes());
        verify_header(&b, 20).unwrap();
        assert_eq!(
            verify_header(&b, 21).unwrap_err().kind,
            SourceErrorKind::Header
        );
        let mut wrong = b.clone();
        wrong[8] = 9;
        assert_eq!(verify_header(&wrong, 20).unwrap_err().span, Some(0..12));
        assert_eq!(verify_header(&b[..8], 20).unwrap_err().span, Some(0..8));
    }
    #[test]
    fn limits_clamp_without_reserving_caller_maxima() {
        let max = QueryLimits {
            max_path_segments: usize::MAX,
            max_segment_bytes: usize::MAX,
            max_table_entries: usize::MAX,
            max_total_entries: usize::MAX,
            max_array_elements: usize::MAX,
            max_string_bytes: usize::MAX,
            max_scan_bytes: usize::MAX,
            max_memory_bytes: usize::MAX,
        }
        .bounded();
        assert_eq!(
            max,
            QueryLimits {
                max_path_segments: 64,
                max_segment_bytes: 256,
                max_table_entries: 4096,
                max_total_entries: 65536,
                max_array_elements: 16383,
                max_string_bytes: 65536,
                max_scan_bytes: 8388608,
                max_memory_bytes: 8388608
            }
        );
    }
}

#[cfg(test)]
mod c20_owner_tests {
    use super::*;
    #[test]
    fn legacy_shared_error_mapping_is_exact_and_total() {
        for (kind, want, message) in [
            (
                SharedPackageErrorKind::Bytes,
                SourceErrorKind::Bytes,
                "package input must be 1..=16MiB",
            ),
            (
                SharedPackageErrorKind::PackageDigest,
                SourceErrorKind::PackageIdentity,
                "actual package digest is not pinned",
            ),
            (
                SharedPackageErrorKind::Policy,
                SourceErrorKind::PackageIdentity,
                "actual package digest is not pinned",
            ),
            (
                SharedPackageErrorKind::PackageFormat,
                SourceErrorKind::PackageFormat,
                "package format/checksum rejected",
            ),
        ] {
            assert_eq!(
                legacy_shared_error(SharedPackageError {
                    kind,
                    message: "shared message"
                }),
                SourceError {
                    kind: want,
                    span: None,
                    message
                }
            );
        }
    }
    #[test]
    #[ignore = "requires explicit DAYZ_C20_SCRIPTS_PBO"]
    fn actual_member_reader_borrows_shared_window() {
        let bytes = std::fs::read(std::env::var_os("DAYZ_C20_SCRIPTS_PBO").unwrap()).unwrap();
        let pointer = bytes.as_ptr();
        let shared = SharedPinnedPackage::from_bytes(bytes, &[SCRIPTS_PACKAGE_SHA256]).unwrap();
        let source = ConfigPackage::from_shared(shared.clone()).unwrap();
        assert!(source.shared_package().shares_storage_with(&shared));
        let view = source.compiled_view();
        assert_eq!(view.bytes.as_ptr(), pointer.wrapping_add(14129778));
        assert_eq!(
            view.bytes.as_ptr(),
            shared.package().stored_member_at(3048).unwrap().as_ptr()
        );
        drop(shared);
        assert_eq!(view.bytes.len(), 71169);
    }
}
