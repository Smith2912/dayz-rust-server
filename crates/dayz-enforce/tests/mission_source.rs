use dayz_enforce::mission_entry::*;
use dayz_pbo::SharedPinnedPackage;
use sha2::{Digest, Sha256};
fn package() -> SharedPinnedPackage {
    let text = b"abc";
    let mut bytes = b"synthetic.c\0".to_vec();
    for v in [0u32, 0, 0, 0, 3] {
        bytes.extend(v.to_le_bytes())
    }
    bytes.extend([0; 21]);
    bytes.extend(text);
    let digest = Sha256::digest(&bytes).into();
    SharedPinnedPackage::from_bytes(bytes, &[digest]).unwrap()
}
#[test]
fn source_admission_rejects_empty_large_probe_and_made_up_identity() {
    let shared = package();
    for bytes in [Vec::new(), vec![0; 65537]] {
        assert_eq!(
            MissionMainSource::from_shared(bytes, shared.clone())
                .unwrap_err()
                .kind,
            MissionSourceErrorKind::Bytes
        );
    }
    for bytes in [
        b"void main() {}".to_vec(),
        b"void main(){rustProbe();}".to_vec(),
        vec![0; 65536],
    ] {
        let e = MissionMainSource::from_shared(bytes, shared.clone()).unwrap_err();
        assert_eq!(e.kind, MissionSourceErrorKind::MissionIdentity);
        assert!(!e.to_string().is_empty());
    }
}
#[test]
#[ignore = "requires explicit DAYZ_C22_MISSION_INIT and DAYZ_C22_SCRIPTS_PBO"]
fn original_identity_cross_origin_translation_and_wrong_package_policy() {
    let mission = std::fs::read(std::env::var_os("DAYZ_C22_MISSION_INIT").unwrap()).unwrap();
    assert_eq!(
        MissionMainSource::from_shared(mission.clone(), package())
            .unwrap_err()
            .kind,
        MissionSourceErrorKind::PackageIdentity
    );
    let bytes = std::fs::read(std::env::var_os("DAYZ_C22_SCRIPTS_PBO").unwrap()).unwrap();
    let digest = Sha256::digest(&bytes).into();
    let shared = SharedPinnedPackage::from_bytes(bytes, &[digest]).unwrap();
    let package_ptr = shared.package() as *const _;
    let s = MissionMainSource::from_shared(mission, shared.clone()).unwrap();
    assert_eq!(s.shared_package().package() as *const _, package_ptr);
    assert!(s.shared_package().shares_storage_with(&shared));
    drop(shared);
    assert_eq!(
        format!(
            "{:x}",
            Sha256::digest(
                std::fs::read(std::env::var_os("DAYZ_C22_MISSION_INIT").unwrap()).unwrap()
            )
        ),
        "73658fca45ade1c54d7ee729b31f78f3c27b46282ffd3d503d10b524b8a20afb"
    );
    for m in &s.identity().members {
        let span = MissionSpan {
            origin: MissionOrigin::PackageMember(m.index),
            range: 0..m.package_span.len(),
        };
        assert_eq!(s.package_span(&span), Some(m.package_span.clone()));
        let bad = MissionSpan {
            range: 0..m.package_span.len() + 1,
            ..span
        };
        assert_eq!(s.package_span(&bad), None);
    }
    for span in [
        MissionSpan {
            origin: MissionOrigin::MissionFile,
            range: 0..799,
        },
        MissionSpan {
            origin: MissionOrigin::PackageMember(9999),
            range: 0..0,
        },
        MissionSpan {
            origin: MissionOrigin::PackageMember(243),
            range: std::ops::Range { start: 2, end: 1 },
        },
        MissionSpan {
            origin: MissionOrigin::PackageMember(243),
            range: 0..usize::MAX,
        },
    ] {
        assert_eq!(s.package_span(&span), None)
    }
    assert_eq!(
        serde_json::to_value(s.identity()).unwrap()["members"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert_eq!(
        prepare_mission_main(&s, MissionPrepareLimits::default())
            .unwrap()
            .source()
            .identity(),
        s.identity()
    );
}
