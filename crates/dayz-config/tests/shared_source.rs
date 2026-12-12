use dayz_config::*;
use dayz_pbo::SharedPinnedPackage;
use sha2::{Digest, Sha256};
fn fixture() -> Vec<u8> {
    let mut b = b"other.c\0".to_vec();
    for f in [0u32, 0, 0, 0, 3] {
        b.extend(f.to_le_bytes());
    }
    b.extend([0; 21]);
    b.extend(b"abc");
    b
}

#[test]
fn legacy_errors_and_generic_policy_cannot_widen_config_pins() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<ConfigPackage>();
    for (bytes, kind, message) in [
        (
            vec![],
            SourceErrorKind::Bytes,
            "package input must be 1..=16MiB",
        ),
        (
            vec![0; 16 * 1024 * 1024 + 1],
            SourceErrorKind::Bytes,
            "package input must be 1..=16MiB",
        ),
        (
            b"wrong".to_vec(),
            SourceErrorKind::PackageIdentity,
            "actual package digest is not pinned",
        ),
    ] {
        assert_eq!(
            ConfigPackage::from_bytes(bytes).unwrap_err(),
            SourceError {
                kind,
                span: None,
                message
            }
        );
    }
    let bytes = fixture();
    let h = Sha256::digest(&bytes).into();
    let shared = SharedPinnedPackage::from_bytes(bytes.clone(), &[h]).unwrap();
    assert_eq!(
        ConfigPackage::from_shared(shared).unwrap_err(),
        ConfigPackage::from_bytes(bytes).unwrap_err()
    );
}
#[test]
#[ignore = "requires explicit DAYZ_C20_SCRIPTS_PBO and DAYZ_C20_BIN_PBO"]
fn actual_config_wrappers_share_and_query_after_root_drop() {
    for (env, kind) in [
        ("DAYZ_C20_BIN_PBO", SourceKind::Bin),
        ("DAYZ_C20_SCRIPTS_PBO", SourceKind::Scripts),
    ] {
        let path = std::env::var_os(env).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let pointer = bytes.as_ptr();
        let capacity = bytes.capacity();
        let h = Sha256::digest(&bytes).into();
        let root = SharedPinnedPackage::from_bytes(bytes, &[h]).unwrap();
        let clone = root.clone();
        let source = ConfigPackage::from_shared(root.clone()).unwrap();
        let second = ConfigPackage::from_shared(root.clone()).unwrap();
        assert_eq!(source.identity().kind, kind);
        assert!(
            source
                .shared_package()
                .shares_storage_with(second.shared_package())
        );
        assert!(source.shared_package().shares_storage_with(&root));
        assert!(std::ptr::eq(
            source.shared_package().package(),
            root.package()
        ));
        assert!(std::ptr::eq(
            source.shared_package().package().archive(),
            root.package().archive()
        ));
        assert_eq!(source.shared_package().input_capacity(), capacity);
        assert_eq!(
            source
                .shared_package()
                .package()
                .stored_member_at(source.identity().member_index)
                .unwrap()
                .as_ptr(),
            pointer.wrapping_add(source.identity().member_span.start)
        );
        let independent = ConfigPackage::from_bytes(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(source.identity(), independent.identity());
        assert!(
            !source
                .shared_package()
                .shares_storage_with(independent.shared_package())
        );
        drop(root);
        drop(clone);
        let path: &[&[u8]] = if kind == SourceKind::Bin {
            &[b"CfgAddons", b"PreloadAddons", b"DayZ", b"list"]
        } else {
            &[b"CfgSlots", b"Slot_Head", b"show"]
        };
        let result = source
            .compiled_view()
            .query_declared(path, QueryLimits::default())
            .unwrap();
        match result.value.value {
            DeclaredValue::StringBytes(v) => {
                assert_eq!(v, b"false");
                assert_eq!(
                    v.as_ptr(),
                    pointer.wrapping_add(
                        source.identity().member_span.start + result.value.value_span.start
                    )
                );
            }
            DeclaredValue::StringArray(v) => {
                assert_eq!(
                    v.iter().map(|s| s.bytes).collect::<Vec<_>>(),
                    vec![b"DZ_Data".as_slice(), b"DZ_Scripts".as_slice()]
                );
                for s in v {
                    assert_eq!(
                        s.bytes.as_ptr(),
                        pointer.wrapping_add(
                            source.identity().member_span.start + s.encoded_span.start
                        )
                    );
                }
            }
            _ => panic!("unexpected query type"),
        }
    }
    println!(
        "C20 config: Bin/Scripts wrappers retain identical owner/member allocation, independent loads differ, actual borrowed values survive root/clone drop."
    );
}
