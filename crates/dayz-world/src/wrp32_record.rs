//! Bounded v32 raw record requests. Supplied bounds are not proof of a cell.

/// The final two words exist only on the nonnegative branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V32Branch {
    Nonnegative { trailing_words: [u32; 2] },
    Negative,
}

/// Raw bytes and words; no model, transform, or placement meaning is assigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawV32Record<'a> {
    pub first_word: u32,
    pub second_word: u32,
    pub matrix_bytes: &'a [u8; 48],
    pub branch: V32Branch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V32RecordError {
    InvalidBounds,
    Arithmetic,
    Truncated,
    CrossesEnd,
}

/// Decode one v32 request within caller-supplied `[*cursor, end)` bounds.
///
/// On every error `cursor` is unchanged. A negative first word consumes 56
/// bytes; it is not a signal that the caller's span has ended.
pub fn read_raw_v32<'a>(
    input: &'a [u8],
    cursor: &mut usize,
    end: usize,
) -> Result<RawV32Record<'a>, V32RecordError> {
    let start = *cursor;
    if start > end || end > input.len() {
        return Err(V32RecordError::InvalidBounds);
    }
    let require = |n: usize| -> Result<usize, V32RecordError> {
        let stop = start.checked_add(n).ok_or(V32RecordError::Arithmetic)?;
        if stop > input.len() {
            return Err(V32RecordError::Truncated);
        }
        if stop > end {
            return Err(V32RecordError::CrossesEnd);
        }
        Ok(stop)
    };
    require(4)?;
    let first_word = u32::from_le_bytes(input[start..start + 4].try_into().expect("checked"));
    let negative = (first_word as i32) < 0;
    let stop = require(if negative { 56 } else { 64 })?;
    let record = &input[start..stop];
    let second_word = u32::from_le_bytes(record[4..8].try_into().expect("checked"));
    let matrix_bytes = record[8..56].try_into().expect("checked");
    let branch = if negative {
        V32Branch::Negative
    } else {
        V32Branch::Nonnegative {
            trailing_words: [
                u32::from_le_bytes(record[56..60].try_into().expect("checked")),
                u32::from_le_bytes(record[60..64].try_into().expect("checked")),
            ],
        }
    };
    *cursor = stop;
    Ok(RawV32Record {
        first_word,
        second_word,
        matrix_bytes,
        branch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(first: u32, len: usize) -> Vec<u8> {
        let mut v: Vec<u8> = (0..len).map(|n| n as u8).collect();
        v[..4].copy_from_slice(&first.to_le_bytes());
        v
    }

    #[test]
    fn exact_layout_and_borrowed_matrix() {
        let b = bytes(42, 64);
        let mut cursor = 0;
        let r = read_raw_v32(&b, &mut cursor, b.len()).unwrap();
        assert_eq!(cursor, 64);
        assert_eq!(r.first_word, 42);
        assert_eq!(r.second_word, 0x0706_0504);
        assert_eq!(r.matrix_bytes.as_slice(), &b[8..56]);
        assert_eq!(r.matrix_bytes.as_ptr(), b[8..56].as_ptr());
        assert_eq!(
            r.branch,
            V32Branch::Nonnegative {
                trailing_words: [0x3b3a_3938, 0x3f3e_3d3c]
            }
        );
        let b = bytes(u32::MAX, 56);
        let mut cursor = 0;
        let r = read_raw_v32(&b, &mut cursor, b.len()).unwrap();
        assert_eq!(r.branch, V32Branch::Negative);
        assert_eq!(cursor, 56);
        assert_eq!(r.matrix_bytes, &b[8..56]);
    }

    #[test]
    fn every_truncation_preserves_cursor() {
        for (first, required) in [(1, 64), (u32::MAX, 56)] {
            let record = bytes(first, required);
            for n in 0..required {
                let mut cursor = 0;
                assert_eq!(
                    read_raw_v32(&record[..n], &mut cursor, n),
                    Err(V32RecordError::Truncated),
                    "length {n}"
                );
                assert_eq!(cursor, 0);
            }
        }
    }

    #[test]
    fn bounds_crossings_and_nonzero_offset() {
        let mut input = vec![0xaa; 7];
        input.extend(bytes(5, 64));
        for end in 7..71 {
            let mut cursor = 7;
            assert_eq!(
                read_raw_v32(&input, &mut cursor, end),
                Err(V32RecordError::CrossesEnd)
            );
            assert_eq!(cursor, 7);
        }
        let negative = bytes(u32::MAX, 56);
        for end in 0..56 {
            let mut cursor = 0;
            assert_eq!(
                read_raw_v32(&negative, &mut cursor, end),
                Err(V32RecordError::CrossesEnd)
            );
            assert_eq!(cursor, 0);
        }
        let mut cursor = 7;
        assert_eq!(read_raw_v32(&input, &mut cursor, 71).unwrap().first_word, 5);
        assert_eq!(cursor, 71);
        for (start, end) in [(72, 71), (0, 72), (usize::MAX, usize::MAX)] {
            let mut cursor = start;
            assert_eq!(
                read_raw_v32(&input, &mut cursor, end),
                Err(V32RecordError::InvalidBounds)
            );
            assert_eq!(cursor, start);
        }
    }

    #[test]
    fn negative_then_positive_and_signed_boundaries() {
        let mut b = bytes(0x8000_0000, 56);
        b.extend(bytes(0x7fff_ffff, 64));
        let mut cursor = 0;
        assert_eq!(
            read_raw_v32(&b, &mut cursor, b.len()).unwrap().branch,
            V32Branch::Negative
        );
        assert_eq!(cursor, 56);
        assert!(matches!(
            read_raw_v32(&b, &mut cursor, b.len()).unwrap().branch,
            V32Branch::Nonnegative { .. }
        ));
        assert_eq!(cursor, 120);
        for first in [0, 0x7fff_ffff, 0x8000_0000, u32::MAX] {
            let n = if (first as i32) < 0 { 56 } else { 64 };
            let b = bytes(first, n);
            let mut cursor = 0;
            let r = read_raw_v32(&b, &mut cursor, n).unwrap();
            assert_eq!(matches!(r.branch, V32Branch::Negative), (first as i32) < 0);
            assert_eq!(cursor, n);
        }
    }
}
