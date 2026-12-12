use super::*;
const MISSION_SHA: [u8; 32] = [
    115, 101, 143, 202, 69, 173, 225, 197, 77, 126, 231, 41, 179, 31, 120, 243, 194, 123, 70, 40,
    47, 253, 61, 80, 61, 16, 181, 36, 184, 162, 10, 251,
];
pub(super) const PACKAGE_SHA: [u8; 32] = [
    255, 10, 215, 238, 82, 151, 199, 93, 167, 67, 100, 86, 154, 131, 11, 192, 34, 51, 21, 192, 19,
    21, 121, 160, 193, 26, 120, 117, 214, 76, 178, 226,
];
pub(super) const BINDINGS:[(usize,usize,usize,&[u8]);11]=[
(116,22801,22829,b"class DayZGame extends CGame"),
(116,106464,106480,b"DayZGame g_Game;"),
(243,21278,21315,b"DayZGame GetGame() { return g_Game; }"),
(256,123,134,b"class CGame"),
(256,31258,31288,b"proto native World\tGetWorld();"),
(260,0,20,b"class World: Managed"),
(260,823,916,b"proto void\t\t\tGetDate(out int year, out int month, out int day, out int hour, out int minute);"),
(260,1298,1376,b"proto native void\tSetDate(int year, int month, int day, int hour, int minute);"),
(292,96,106,b"class Hive"),
(292,234,266,b"proto native void InitOffline();"),
(292,745,776,b"proto native Hive CreateHive();"),
 ];
const MEMBERS: [(usize, &str, usize, usize, [u8; 32]); 5] = [
    (
        116,
        "3_Game\\DayZGame.c",
        849147,
        106531,
        [
            196, 214, 54, 87, 11, 40, 206, 255, 180, 227, 35, 52, 170, 96, 162, 73, 245, 115, 251,
            195, 65, 96, 100, 64, 156, 205, 252, 32, 19, 95, 41, 19,
        ],
    ),
    (
        243,
        "3_Game\\gameplay.c",
        1503454,
        44446,
        [
            156, 64, 108, 48, 21, 161, 65, 197, 103, 233, 67, 144, 139, 31, 76, 198, 179, 195, 155,
            32, 133, 76, 55, 77, 62, 130, 38, 187, 206, 170, 63, 39,
        ],
    ),
    (
        256,
        "3_Game\\Global\\Game.c",
        1625951,
        56974,
        [
            129, 173, 173, 48, 78, 20, 98, 183, 208, 39, 165, 254, 175, 105, 173, 2, 85, 197, 182,
            24, 174, 53, 122, 89, 109, 138, 239, 82, 84, 147, 175, 152,
        ],
    ),
    (
        260,
        "3_Game\\Global\\World.c",
        1686362,
        10217,
        [
            1, 228, 110, 129, 34, 183, 104, 181, 86, 162, 252, 178, 139, 122, 119, 199, 195, 92,
            44, 167, 12, 210, 160, 48, 89, 135, 169, 87, 46, 24, 143, 21,
        ],
    ),
    (
        292,
        "3_Game\\Hive\\Hive.c",
        1779572,
        842,
        [
            153, 55, 81, 225, 85, 243, 34, 59, 8, 202, 74, 172, 70, 152, 94, 188, 176, 143, 27, 38,
            22, 166, 209, 237, 183, 30, 21, 8, 199, 120, 80, 15,
        ],
    ),
];
/// The prepared program cannot outlive the source or its shared package owner.
/// ```compile_fail
/// use dayz_enforce::mission_entry::*;
/// use dayz_pbo::SharedPinnedPackage;
/// fn dangling(shared:SharedPinnedPackage)->MissionMainProgram<'static> {
///     let source=MissionMainSource::from_shared(Vec::new(),shared).unwrap();
///     prepare_mission_main(&source,MissionPrepareLimits::default()).unwrap()
/// }
/// ```
pub struct MissionMainSource {
    pub(super) bytes: Vec<u8>,
    shared: SharedPinnedPackage,
    identity: MissionSourceIdentity,
}
impl MissionMainSource {
    pub fn from_shared(
        bytes: Vec<u8>,
        shared: SharedPinnedPackage,
    ) -> Result<Self, MissionSourceError> {
        if bytes.is_empty() || bytes.len() > 65536 {
            return Err(bad(
                MissionSourceErrorKind::Bytes,
                None,
                "mission must be 1..=64KiB",
            ));
        }
        let mission_sha256: [u8; 32] = Sha256::digest(&bytes).into();
        if mission_sha256 != MISSION_SHA {
            return Err(bad(
                MissionSourceErrorKind::MissionIdentity,
                None,
                "original mission digest differs",
            ));
        }
        if shared.actual_sha256() != PACKAGE_SHA
            || shared.package().bytes_len() != 14366572
            || !shared.package().archive().checksum_verified
        {
            return Err(bad(
                MissionSourceErrorKind::PackageIdentity,
                None,
                "Scripts package identity differs",
            ));
        }
        let members = MEMBERS.map(|(index, name, offset, len, hash)| MissionMemberIdentity {
            index,
            name,
            package_span: offset..offset + len,
            sha256: hash,
        });
        for m in &members {
            let e = shared
                .package()
                .archive()
                .entries
                .get(m.index)
                .ok_or_else(|| {
                    bad(
                        MissionSourceErrorKind::MemberIdentity,
                        None,
                        "missing Scripts member",
                    )
                })?;
            let data = shared.package().stored_member_at(m.index).map_err(|_| {
                bad(
                    MissionSourceErrorKind::MemberIdentity,
                    None,
                    "unavailable Scripts member",
                )
            })?;
            let digest: [u8; 32] = Sha256::digest(data).into();
            if e.name != m.name
                || e.file_offset != m.package_span.start
                || usize::try_from(e.stored_size).ok() != Some(data.len())
                || e.original_size != 0
                || e.method != 0
                || data.len() != m.package_span.len()
                || digest != m.sha256
            {
                return Err(bad(
                    MissionSourceErrorKind::MemberIdentity,
                    None,
                    "Scripts member pin differs",
                ));
            }
        }
        for &(index, start, end, text) in &BINDINGS {
            let data = shared.package().stored_member_at(index).map_err(|_| {
                bad(
                    MissionSourceErrorKind::MemberIdentity,
                    None,
                    "binding member unavailable",
                )
            })?;
            let span = MissionSpan::new(MissionOrigin::PackageMember(index), start..end);
            if data.get(start..end) != Some(text) {
                return Err(bad(
                    MissionSourceErrorKind::MemberIdentity,
                    Some(span),
                    "selected binding differs",
                ));
            }
        }
        let identity = MissionSourceIdentity {
            mission_sha256,
            mission_bytes: bytes.len(),
            package_sha256: shared.actual_sha256(),
            members,
            bindings: BINDINGS
                .map(|(i, a, z, _)| MissionSpan::new(MissionOrigin::PackageMember(i), a..z)),
            main_span: MissionSpan::new(MissionOrigin::MissionFile, 0..799),
            getter_span: MissionSpan::new(MissionOrigin::PackageMember(243), 21278..21315),
        };
        Ok(Self {
            bytes,
            shared,
            identity,
        })
    }
    pub fn shared_package(&self) -> &SharedPinnedPackage {
        &self.shared
    }
    pub fn identity(&self) -> &MissionSourceIdentity {
        &self.identity
    }
    /// Translate only a checked tagged member-relative window. Mission files have
    /// no package offset; these origins are never interchanged.
    pub fn package_span(&self, span: &MissionSpan) -> Option<Range<usize>> {
        let MissionOrigin::PackageMember(index) = span.origin else {
            return None;
        };
        let m = self.identity.members.iter().find(|m| m.index == index)?;
        if span.range.start > span.range.end || span.range.end > m.package_span.len() {
            return None;
        }
        Some(
            m.package_span.start.checked_add(span.range.start)?
                ..m.package_span.start.checked_add(span.range.end)?,
        )
    }
    pub(super) fn getter(&self) -> Result<&[u8], MissionPrepareError> {
        self.shared
            .package()
            .stored_member_at(243)
            .map_err(|_| MissionPrepareError {
                kind: MissionPrepareErrorKind::Identity,
                span: None,
                message: "verified getter member unavailable",
            })
    }
}
fn bad(
    kind: MissionSourceErrorKind,
    span: Option<MissionSpan>,
    message: &'static str,
) -> MissionSourceError {
    MissionSourceError {
        kind,
        span,
        message,
    }
}

impl fmt::Debug for MissionMainSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MissionMainSource")
            .field("mission_bytes", &self.bytes.len())
            .field("mission_capacity", &self.bytes.capacity())
            .field("identity", &self.identity)
            .field("shared", &self.shared)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires explicit DAYZ_C22_MISSION_INIT and DAYZ_C22_SCRIPTS_PBO"]
    fn same_mission_vec_and_shared_windows_survive_original_handle_drop() {
        let mut bytes = Vec::with_capacity(100000);
        bytes.extend(std::fs::read(std::env::var_os("DAYZ_C22_MISSION_INIT").unwrap()).unwrap());
        let pointer = bytes.as_ptr();
        let capacity = bytes.capacity();
        let package_bytes =
            std::fs::read(std::env::var_os("DAYZ_C22_SCRIPTS_PBO").unwrap()).unwrap();
        let package_pointer = package_bytes.as_ptr();
        let shared = SharedPinnedPackage::from_bytes(package_bytes, &[PACKAGE_SHA]).unwrap();
        let source = MissionMainSource::from_shared(bytes, shared.clone()).unwrap();
        assert_eq!(source.bytes.as_ptr(), pointer);
        assert_eq!(source.bytes.capacity(), capacity);
        assert!(source.shared_package().shares_storage_with(&shared));
        for m in &source.identity().members {
            assert_eq!(
                source
                    .shared_package()
                    .package()
                    .stored_member_at(m.index)
                    .unwrap()
                    .as_ptr(),
                package_pointer.wrapping_add(m.package_span.start)
            );
        }
        drop(shared);
        let p = prepare_mission_main(&source, MissionPrepareLimits::default()).unwrap();
        assert_eq!(p.node_count(), 84);
        assert_eq!(source.bytes.as_ptr(), pointer);
        fn send_sync<T: Send + Sync>() {}
        send_sync::<MissionMainSource>();
        send_sync::<MissionMainProgram<'static>>();
    }
}
