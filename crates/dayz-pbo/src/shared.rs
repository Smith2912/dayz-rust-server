//! One immutable package/directory/name index and computed digest shared by handles.
use crate::Package;
use sha2::{Digest, Sha256};
use std::{fmt, sync::Arc};
struct Inner {
    package: Package,
    actual_sha256: [u8; 32],
    input_capacity: usize,
}
#[derive(Clone)]
pub struct SharedPinnedPackage {
    inner: Arc<Inner>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedPackageErrorKind {
    Bytes,
    Policy,
    PackageDigest,
    PackageFormat,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedPackageError {
    pub kind: SharedPackageErrorKind,
    pub message: &'static str,
}
impl fmt::Display for SharedPackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}
impl std::error::Error for SharedPackageError {}
impl fmt::Debug for SharedPinnedPackage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedPinnedPackage")
            .field("bytes", &self.package().bytes_len())
            .field("input_capacity", &self.input_capacity())
            .field("entry_count", &self.package().archive().entries.len())
            .field("actual_sha256", &self.inner.actual_sha256)
            .finish()
    }
}
impl SharedPinnedPackage {
    /// Admission policy never substitutes for hashing the actual input. Source/Arc/
    /// parser allocation is separate from consumer query/execution logical budgets.
    /// Arc::new/Package allocations are not an OS-OOM recovery guarantee.
    pub fn from_bytes(bytes: Vec<u8>, allowed: &[[u8; 32]]) -> Result<Self, SharedPackageError> {
        if bytes.is_empty() || bytes.len() > 16 * 1024 * 1024 {
            return Err(SharedPackageError {
                kind: SharedPackageErrorKind::Bytes,
                message: "package input must be 1..=16MiB",
            });
        }
        if !(1..=2).contains(&allowed.len()) {
            return Err(SharedPackageError {
                kind: SharedPackageErrorKind::Policy,
                message: "package policy must contain 1..=2 digests",
            });
        }
        let input_capacity = bytes.capacity();
        let actual_sha256: [u8; 32] = Sha256::digest(&bytes).into();
        if !allowed.contains(&actual_sha256) {
            return Err(SharedPackageError {
                kind: SharedPackageErrorKind::PackageDigest,
                message: "actual package digest is not allowed",
            });
        }
        let package = Package::from_bytes(bytes).map_err(|_| SharedPackageError {
            kind: SharedPackageErrorKind::PackageFormat,
            message: "package format/checksum rejected",
        })?;
        Ok(Self {
            inner: Arc::new(Inner {
                package,
                actual_sha256,
                input_capacity,
            }),
        })
    }
    pub fn package(&self) -> &Package {
        &self.inner.package
    }
    pub fn actual_sha256(&self) -> [u8; 32] {
        self.inner.actual_sha256
    }
    pub fn input_capacity(&self) -> usize {
        self.inner.input_capacity
    }
    pub fn shares_storage_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn digest_cell_identity_and_auto_send_sync() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<SharedPinnedPackage>();
        let mut bytes = b"private.c\0".to_vec();
        for x in [0u32, 0, 0, 0, 3] {
            bytes.extend(x.to_le_bytes());
        }
        bytes.extend([0; 21]);
        bytes.extend(b"abc");
        let digest = Sha256::digest(&bytes).into();
        let one = SharedPinnedPackage::from_bytes(bytes.clone(), &[digest]).unwrap();
        let clone = one.clone();
        assert!(one.shares_storage_with(&clone));
        assert!(std::ptr::eq(
            &one.inner.actual_sha256,
            &clone.inner.actual_sha256
        ));
        assert!(std::ptr::eq(one.package(), clone.package()));
        let separate = SharedPinnedPackage::from_bytes(bytes, &[digest]).unwrap();
        assert!(!one.shares_storage_with(&separate));
        assert_eq!(one.actual_sha256(), separate.actual_sha256());
        drop(one);
        assert_eq!(clone.package().stored_member_at(0).unwrap(), b"abc");
        let debug = format!("{clone:?}");
        assert!(debug.len() < 400);
        assert!(!debug.contains("private.c") && !debug.contains("abc"));
    }
}
