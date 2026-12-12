//! Owned package bytes bound to their immutable parsed directory.
use crate::{Archive, Error, error};
use std::cmp::Ordering;

/// A parsed package and its original byte buffer, kept together for member reads.
///
/// Construction consumes an existing buffer without cloning its payload. Metadata
/// is exposed read-only; member slices borrow this package. This prevents callers
/// from accidentally reading through an index parsed from a different buffer.
/// Named lookup preserves the existing reader's ASCII-case/separator policy;
/// it does not implement filesystem mounting, prefix resolution or mod precedence.
/// Input-size budgets remain the caller's responsibility, as for Archive::parse.
#[derive(Debug)]
pub struct Package {
    bytes: Vec<u8>,
    archive: Archive,
    names: Vec<(String, usize)>,
}

impl Package {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        let archive = Archive::parse(&bytes)?;
        let mut names: Vec<_> = archive
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.name.replace('\\', "/").to_ascii_lowercase(), index))
            .collect();
        names.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Ok(Self {
            bytes,
            archive,
            names,
        })
    }

    pub fn archive(&self) -> &Archive {
        &self.archive
    }

    pub fn bytes_len(&self) -> usize {
        self.bytes.len()
    }

    /// Binary search without allocating a normalized query string or copying data.
    pub fn stored_member(&self, name: &str) -> Result<&[u8], Error> {
        let index = self
            .names
            .binary_search_by(|(key, _)| compare_name(key, name))
            .map_err(|_| error("member not found"))?;
        self.stored_member_at(self.names[index].1)
    }

    /// Constant-time directory-index access, useful when scanning known entries.
    /// The index is in the original directory order, not the name-search order.
    pub fn stored_member_at(&self, index: usize) -> Result<&[u8], Error> {
        let entry = self
            .archive
            .entries
            .get(index)
            .ok_or_else(|| error("member index out of range"))?;
        if entry.method != 0 {
            return Err(error("compressed or unknown member method unsupported"));
        }
        let end = entry
            .file_offset
            .checked_add(entry.stored_size as usize)
            .ok_or_else(|| error("member range overflow"))?;
        self.bytes
            .get(entry.file_offset..end)
            .ok_or_else(|| error("member range unavailable"))
    }
}

fn compare_name(canonical: &str, query: &str) -> Ordering {
    canonical.bytes().cmp(query.bytes().map(|byte| {
        if byte == b'\\' {
            b'/'
        } else {
            byte.to_ascii_lowercase()
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};

    fn fixture(entries: &[(&str, u32, &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        for &(name, method, payload) in entries {
            data.extend_from_slice(name.as_bytes());
            data.push(0);
            for field in [method, 0, 0, 0, payload.len() as u32] {
                data.extend(field.to_le_bytes());
            }
        }
        data.extend([0; 21]);
        for &(_, _, payload) in entries {
            data.extend_from_slice(payload);
        }
        let checksum = Sha1::digest(&data);
        data.push(0);
        data.extend_from_slice(&checksum);
        data
    }

    #[test]
    fn consumes_one_buffer_and_returns_borrowed_member_slices() {
        let bytes = fixture(&[("main.c", 0, b"source")]);
        let pointer = bytes.as_ptr();
        let length = bytes.len();
        let package = Package::from_bytes(bytes).unwrap();
        assert_eq!(package.bytes_len(), length);
        assert!(package.archive().checksum_verified);
        let offset = package.archive().entries[0].file_offset;
        let member = package.stored_member("main.c").unwrap();
        assert_eq!(member, b"source");
        assert_eq!(member.as_ptr(), pointer.wrapping_add(offset));
        assert_eq!(
            member.as_ptr(),
            package.stored_member_at(0).unwrap().as_ptr()
        );
    }

    #[test]
    fn indexed_access_preserves_directory_order_and_named_lookup_policy() {
        let bytes = fixture(&[
            ("z/file.c", 0, b"last"),
            ("A\\File.c", 0, b"first"),
            ("mid.c", 0, b"middle"),
        ]);
        let package = Package::from_bytes(bytes).unwrap();
        assert_eq!(package.archive().entries[0].name, "z/file.c");
        assert_eq!(package.stored_member_at(0).unwrap(), b"last");
        assert_eq!(package.stored_member_at(1).unwrap(), b"first");
        assert_eq!(package.stored_member_at(2).unwrap(), b"middle");
        assert_eq!(package.stored_member("a/FILE.C").unwrap(), b"first");
        assert_eq!(package.stored_member("Z\\file.c").unwrap(), b"last");
        assert_eq!(package.stored_member("MID.C").unwrap(), b"middle");
    }

    #[test]
    fn separate_packages_keep_same_named_members_bound_to_their_own_bytes() {
        let first = Package::from_bytes(fixture(&[("same.c", 0, b"first")])).unwrap();
        let second = Package::from_bytes(fixture(&[("same.c", 0, b"other")])).unwrap();
        assert_eq!(first.stored_member_at(0).unwrap(), b"first");
        assert_eq!(second.stored_member_at(0).unwrap(), b"other");
        assert_eq!(first.stored_member("SAME.C").unwrap(), b"first");
        assert_ne!(
            first.stored_member_at(0).unwrap().as_ptr(),
            second.stored_member_at(0).unwrap().as_ptr()
        );
    }

    #[test]
    fn refuses_ambiguous_names_and_corrupt_or_truncated_bytes() {
        assert!(
            Package::from_bytes(fixture(&[("a\\x.c", 0, b"one"), ("A/x.c", 0, b"two")])).is_err()
        );
        let mut bytes = fixture(&[("main.c", 0, b"source")]);
        let member_offset = Archive::parse(&bytes).unwrap().entries[0].file_offset;
        bytes[member_offset] ^= 1;
        assert_eq!(
            Package::from_bytes(bytes).unwrap_err().0,
            "PBO checksum mismatch"
        );
        let bytes = fixture(&[("main.c", 0, b"source")]);
        assert!(Package::from_bytes(bytes[..member_offset + 1].to_vec()).is_err());
    }

    #[test]
    fn rejects_compression_and_missing_or_invalid_member_indices() {
        let package = Package::from_bytes(fixture(&[
            ("packed.c", 0x4370_7273, b"opaque"),
            ("empty.c", 0, b""),
        ]))
        .unwrap();
        assert!(package.stored_member("packed.c").is_err());
        assert!(package.stored_member_at(0).is_err());
        assert_eq!(package.stored_member_at(1).unwrap(), b"");
        assert!(package.stored_member_at(2).is_err());
        assert!(package.stored_member_at(usize::MAX).is_err());
        assert!(package.stored_member("missing.c").is_err());
    }

    #[test]
    fn unicode_names_retain_existing_ascii_only_case_folding() {
        let package = Package::from_bytes(fixture(&[
            ("é/FILE.c", 0, b"lower"),
            ("É/FILE.c", 0, b"upper"),
        ]))
        .unwrap();
        assert_eq!(package.stored_member("é\\file.C").unwrap(), b"lower");
        assert_eq!(package.stored_member("É/file.C").unwrap(), b"upper");
        assert!(package.stored_member("e/file.c").is_err());
    }

    #[test]
    fn empty_package_keeps_integrity_metadata_and_has_no_members() {
        let package = Package::from_bytes(fixture(&[])).unwrap();
        assert!(package.archive().checksum_verified);
        assert!(package.archive().entries.is_empty());
        assert!(package.stored_member_at(0).is_err());
        assert!(package.stored_member("").is_err());
    }
    #[test]
    fn shared_owner_retains_private_payload_directory_and_name_index() {
        use crate::SharedPinnedPackage;
        use sha2::Sha256;
        let mut bytes = fixture(&[
            ("z/private.c", 0, b"not-debug-payload"),
            ("a/private.c", 0, b"other"),
        ]);
        bytes.reserve(20000);
        let pointer = bytes.as_ptr();
        let capacity = bytes.capacity();
        let digest = Sha256::digest(&bytes).into();
        let one = SharedPinnedPackage::from_bytes(bytes, &[digest]).unwrap();
        let two = one.clone();
        let survivor = two.clone();
        let a = one.package();
        let b = two.package();
        assert_eq!(a.bytes.as_ptr(), pointer);
        assert_eq!(a.bytes.capacity(), capacity);
        assert_eq!(one.input_capacity(), capacity);
        assert!(std::ptr::eq(a, b));
        assert!(std::ptr::eq(&a.archive, &b.archive));
        assert_eq!(a.archive.entries.as_ptr(), b.archive.entries.as_ptr());
        assert!(std::ptr::eq(&a.names, &b.names));
        assert_eq!(a.names.as_ptr(), b.names.as_ptr());
        assert_eq!(a.names[0].0.as_ptr(), b.names[0].0.as_ptr());
        for (i, e) in a.archive.entries.iter().enumerate() {
            assert_eq!(
                a.stored_member_at(i).unwrap().as_ptr(),
                pointer.wrapping_add(e.file_offset)
            );
        }
        drop(one);
        drop(two);
        assert_eq!(
            survivor.package().stored_member("Z\\PRIVATE.C").unwrap(),
            b"not-debug-payload"
        );
    }
}
