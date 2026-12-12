use dayz_pbo::*;
use sha2::{Digest, Sha256};
fn fixture() -> Vec<u8> {
    let payload = b"PRIVATE-PAYLOAD-MARKER";
    let mut b = b"hidden-source.c\0".to_vec();
    for f in [0u32, 0, 0, 0, payload.len() as u32] {
        b.extend(f.to_le_bytes());
    }
    b.extend([0; 21]);
    b.extend(payload);
    b
}
#[test]
fn admission_precedence_exact_errors_and_duplicate_policy() {
    for bytes in [vec![], vec![0; 16 * 1024 * 1024 + 1]] {
        let e = SharedPinnedPackage::from_bytes(bytes, &[]).unwrap_err();
        assert_eq!(
            (e.kind, e.message),
            (
                SharedPackageErrorKind::Bytes,
                "package input must be 1..=16MiB"
            )
        );
    }
    for allowed in [vec![], vec![[0; 32]; 3]] {
        let e = SharedPinnedPackage::from_bytes(b"bad".to_vec(), &allowed).unwrap_err();
        assert_eq!(
            (e.kind, e.message),
            (
                SharedPackageErrorKind::Policy,
                "package policy must contain 1..=2 digests"
            )
        );
    }
    let e = SharedPinnedPackage::from_bytes(b"bad".to_vec(), &[[0; 32]]).unwrap_err();
    assert_eq!(
        e.to_string(),
        "PackageDigest: actual package digest is not allowed"
    );
    let bad = b"malformed but allowed digest".to_vec();
    let h = Sha256::digest(&bad).into();
    let e = SharedPinnedPackage::from_bytes(bad, &[h]).unwrap_err();
    assert_eq!(
        (e.kind, e.message),
        (
            SharedPackageErrorKind::PackageFormat,
            "package format/checksum rejected"
        )
    );
    let bytes = fixture();
    let h = Sha256::digest(&bytes).into();
    let source = SharedPinnedPackage::from_bytes(bytes, &[h, h]).unwrap();
    assert_eq!(source.actual_sha256(), h);
}
#[test]
fn retained_pointer_capacity_distinct_equal_storage_drops_and_bounded_debug() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<SharedPinnedPackage>();
    let mut bytes = fixture();
    bytes.reserve(30000);
    let pointer = bytes.as_ptr();
    let capacity = bytes.capacity();
    let digest = Sha256::digest(&bytes).into();
    let equal = bytes.clone();
    let a = SharedPinnedPackage::from_bytes(bytes, &[digest]).unwrap();
    let b = a.clone();
    let c = SharedPinnedPackage::from_bytes(equal, &[digest]).unwrap();
    assert!(a.shares_storage_with(&b));
    assert!(!a.shares_storage_with(&c));
    assert_eq!(a.actual_sha256(), c.actual_sha256());
    assert_eq!(a.input_capacity(), capacity);
    let offset = a.package().archive().entries[0].file_offset;
    assert_eq!(
        a.package().stored_member_at(0).unwrap().as_ptr(),
        pointer.wrapping_add(offset)
    );
    assert!(std::ptr::eq(a.package(), b.package()));
    assert!(std::ptr::eq(a.package().archive(), b.package().archive()));
    let debug = format!("{a:?}");
    assert!(
        debug.len() < 400
            && !debug.contains("PRIVATE-PAYLOAD")
            && !debug.contains("hidden-source.c")
    );
    assert!(format!("{a:#?}").len() < 1024);
    drop(a);
    assert_eq!(
        b.package().stored_member_at(0).unwrap(),
        b"PRIVATE-PAYLOAD-MARKER"
    );
    assert!(!b.shares_storage_with(&c));
}
