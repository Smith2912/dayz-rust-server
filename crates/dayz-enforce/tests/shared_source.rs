use dayz_enforce::script_slice::*;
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
fn legacy_errors_and_generic_policy_cannot_widen_vm_pin() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<ReplaceKeySource>();
    for (bytes, kind, message) in [
        (
            vec![],
            SourceErrorKind::Bytes,
            "source input must be 1..=16MiB",
        ),
        (
            vec![0; 16 * 1024 * 1024 + 1],
            SourceErrorKind::Bytes,
            "source input must be 1..=16MiB",
        ),
        (
            b"wrong".to_vec(),
            SourceErrorKind::PackageDigest,
            "actual package digest differs from pinned source",
        ),
    ] {
        assert_eq!(
            ReplaceKeySource::from_bytes(bytes).unwrap_err(),
            SourceError { kind, message }
        );
    }
    let bytes = fixture();
    let h = Sha256::digest(&bytes).into();
    let shared = SharedPinnedPackage::from_bytes(bytes.clone(), &[h]).unwrap();
    assert_eq!(
        ReplaceKeySource::from_shared(shared).unwrap_err(),
        ReplaceKeySource::from_bytes(bytes).unwrap_err()
    );
}
#[test]
#[ignore = "requires explicit DAYZ_C20_SCRIPTS_PBO and DAYZ_C20_BIN_PBO"]
fn actual_vm_wrappers_share_and_execute_after_root_drop() {
    let path = std::env::var_os("DAYZ_C20_SCRIPTS_PBO").unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let pointer = bytes.as_ptr();
    let capacity = bytes.capacity();
    let h = Sha256::digest(&bytes).into();
    let root = SharedPinnedPackage::from_bytes(bytes, &[h]).unwrap();
    let other = root.clone();
    let source = ReplaceKeySource::from_shared(root.clone()).unwrap();
    let second = ReplaceKeySource::from_shared(root.clone()).unwrap();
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
            .stored_member_at(34)
            .unwrap()
            .as_ptr(),
        pointer.wrapping_add(421315)
    );
    let independent = ReplaceKeySource::from_bytes(std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(source.identity(), independent.identity());
    assert!(
        !source
            .shared_package()
            .shares_storage_with(independent.shared_package())
    );
    drop(root);
    drop(other);
    let program = prepare_replace_key(&source, PrepareLimits::default()).unwrap();
    let mut map = ControlledIntMap::try_from_sorted_pairs(vec![(1, 10)], 4).unwrap();
    let result = execute_replace_key(
        &program,
        &mut map,
        ReplaceKeyArgs {
            old_key: 1,
            new_key: 2,
        },
        ExecutionLimits::default(),
    );
    assert_eq!(result.return_value, Some(true));
    assert_eq!(map.pairs(), &[(2, 10)]);
    let program = prepare_remove_item(&second, PrepareLimits::default()).unwrap();
    let mut array = ControlledIntArray::try_from_values(vec![10, 20, 30], 4).unwrap();
    let result = execute_remove_item(
        &program,
        &mut array,
        RemoveItemArgs { value: 20 },
        ExecutionLimits::default(),
    );
    assert_eq!(result.return_value, Some(Value::Unit));
    assert_eq!(array.values(), &[10, 30]);
    let bytes = std::fs::read(std::env::var_os("DAYZ_C20_BIN_PBO").unwrap()).unwrap();
    let legacy = ReplaceKeySource::from_bytes(bytes.clone()).unwrap_err();
    let h = Sha256::digest(&bytes).into();
    let admitted = SharedPinnedPackage::from_bytes(bytes, &[h]).unwrap();
    assert_eq!(ReplaceKeySource::from_shared(admitted).unwrap_err(), legacy);
    println!(
        "C20 VM: real wrappers retain identical owner/member allocation, independent legacy loads differ, map+array execute after root/clone drop; generic Bin admission still rejected by VM."
    );
}
