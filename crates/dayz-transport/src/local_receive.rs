//! Bounded local receive-branch model from the retained R24 body.
//!
//! Selection, transform and postprocess are explicit caller-supplied seams;
//! this module implements no hash lookup, native ABI, cipher or admission.

/// A stably borrowed record selected by a separate owner.
#[derive(Debug, PartialEq, Eq)]
pub struct ReceiveRecord<K> {
    pub state: u32,
    pub key: K,
}

/// Explicit result of a separate lookup; unavailability is not a miss.
#[derive(Debug, PartialEq, Eq)]
pub enum ReceiveSelection<'a, K> {
    Missing,
    Known(&'a ReceiveRecord<K>),
    Unavailable,
}

/// Rust safety and unresolved dependency failures, distinct from local status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalReceiveError {
    InvalidCapacity,
    /// Provider-reported transformed length is not within the supplied slice.
    InvalidTransformedLength,
    LookupUnavailable,
    TransformUnavailable,
    PostprocessUnavailable,
}

/// The local branch actually taken, without an admission or authentication claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalReceivePath {
    MissingUnmatched,
    MissingFallback,
    MissingCapacity,
    KnownCapacity,
    KnownTransformRejected,
    KnownOriginalFallback,
    KnownStateRejected,
    KnownSuffixRejected,
    KnownTransformed,
}

/// Local status together with its actual branch provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalReceiveOutcome {
    pub status: u32,
    pub path: LocalReceivePath,
}

/// Return the original prefix only when the bounded local 0x60 suffix matches.
/// This says nothing about a complete datagram format or authentication.
pub fn local_fallback_payload(input: &[u8]) -> Option<&[u8]> {
    let payload_len = input.len().checked_sub(2)?;
    let high = input[payload_len];
    if high & 0xf0 != 0x60 {
        return None;
    }
    let encoded_len = (usize::from(high & 0x0f) << 8) | usize::from(input[payload_len + 1]);
    (encoded_len == payload_len).then(|| &input[..payload_len])
}

/// Apply the recovered local post-transform suffix check to bounded bytes.
///
/// Only the helper's low return byte is modeled. The full selector byte is
/// compared to the suffix high nibble. No bytes are written, and `count` is
/// published only on a matching suffix. This is not a framing or auth claim.
pub fn local_receive_postprocess(
    selector: u8,
    bytes: &[u8],
    local_count: u64,
    count: &mut u64,
) -> Result<u8, LocalReceiveError> {
    let length =
        usize::try_from(local_count).map_err(|_| LocalReceiveError::InvalidTransformedLength)?;
    if length > bytes.len() {
        return Err(LocalReceiveError::InvalidTransformedLength);
    }
    if length < 2 {
        return Ok(0);
    }
    let high = bytes[length - 2];
    if high >> 4 != selector {
        return Ok(0);
    }
    let payload_len = (usize::from(high & 0x0f) << 8) | usize::from(bytes[length - 1]);
    if payload_len != length - 2 {
        return Ok(0);
    }
    *count = payload_len as u64;
    Ok(1)
}

/// Process the recovered local branch using explicit owned Rust callback seams.
///
/// This compatibility API delegates to the tracked branch and returns its
/// numeric status. Callback effects and typed errors retain their prior behavior.
pub fn process_local_receive<K, T, P>(
    selection: ReceiveSelection<'_, K>,
    input: &[u8],
    output: &mut [u8],
    count: &mut u64,
    transform: T,
    postprocess: P,
) -> Result<u32, LocalReceiveError>
where
    T: FnOnce(&K, &mut [u8], &mut u64, u64) -> Result<u32, LocalReceiveError>,
    P: FnOnce(u8, &mut [u8], u64, &mut u64) -> Result<u8, LocalReceiveError>,
{
    process_local_receive_tracked(selection, input, output, count, transform, postprocess)
        .map(|outcome| outcome.status)
}

/// Process the same local branch and retain the branch actually taken.
///
/// Callbacks receive only the logical output prefix. Their effects are retained
/// on errors; provider local count is metadata, never an unchecked slice bound.
/// A path/status is not an authentication, readiness or admission claim.
pub fn process_local_receive_tracked<K, T, P>(
    selection: ReceiveSelection<'_, K>,
    input: &[u8],
    output: &mut [u8],
    count: &mut u64,
    transform: T,
    postprocess: P,
) -> Result<LocalReceiveOutcome, LocalReceiveError>
where
    T: FnOnce(&K, &mut [u8], &mut u64, u64) -> Result<u32, LocalReceiveError>,
    P: FnOnce(u8, &mut [u8], u64, &mut u64) -> Result<u8, LocalReceiveError>,
{
    let capacity = usize::try_from(*count).map_err(|_| LocalReceiveError::InvalidCapacity)?;
    if capacity > output.len() {
        return Err(LocalReceiveError::InvalidCapacity);
    }
    let outcome = |status, path| LocalReceiveOutcome { status, path };
    match selection {
        ReceiveSelection::Unavailable => Err(LocalReceiveError::LookupUnavailable),
        ReceiveSelection::Missing => {
            let Some(payload) = local_fallback_payload(input) else {
                return Ok(outcome(1, LocalReceivePath::MissingUnmatched));
            };
            if payload.len() > capacity {
                return Ok(outcome(3, LocalReceivePath::MissingCapacity));
            }
            output[..payload.len()].copy_from_slice(payload);
            *count = payload.len() as u64;
            Ok(outcome(0, LocalReceivePath::MissingFallback))
        }
        ReceiveSelection::Known(record) => {
            if input.len() > capacity {
                return Ok(outcome(3, LocalReceivePath::KnownCapacity));
            }
            output[..input.len()].copy_from_slice(input);
            let mut local_count = input.len() as u64;
            let status = transform(
                &record.key,
                &mut output[..capacity],
                &mut local_count,
                *count,
            )?;
            if status == 0 {
                let tag = match record.state {
                    5 => 5,
                    6 => 4,
                    _ => return Ok(outcome(4, LocalReceivePath::KnownStateRejected)),
                };
                let result = postprocess(tag, &mut output[..capacity], local_count, count)?;
                return Ok(if result != 0 {
                    outcome(0, LocalReceivePath::KnownTransformed)
                } else {
                    outcome(4, LocalReceivePath::KnownSuffixRejected)
                });
            }
            let Some(payload) = local_fallback_payload(input) else {
                return Ok(outcome(status, LocalReceivePath::KnownTransformRejected));
            };
            if payload.len() > capacity {
                return Ok(outcome(3, LocalReceivePath::KnownCapacity));
            }
            output[..payload.len()].copy_from_slice(payload);
            *count = payload.len() as u64;
            Ok(outcome(5, LocalReceivePath::KnownOriginalFallback))
        }
    }
}

/// Use the concrete recovered postprocess with a caller-supplied transform.
///
/// Transform availability and key selection remain explicit dependencies.
pub fn process_local_receive_with_postprocess<K, T>(
    selection: ReceiveSelection<'_, K>,
    input: &[u8],
    output: &mut [u8],
    count: &mut u64,
    transform: T,
) -> Result<u32, LocalReceiveError>
where
    T: FnOnce(&K, &mut [u8], &mut u64, u64) -> Result<u32, LocalReceiveError>,
{
    process_local_receive(
        selection,
        input,
        output,
        count,
        transform,
        |selector, bytes, local_count, outer_count| {
            local_receive_postprocess(selector, bytes, local_count, outer_count)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn no_transform(_: &u32, _: &mut [u8], _: &mut u64, _: u64) -> Result<u32, LocalReceiveError> {
        panic!("transform must not be called")
    }
    fn no_post(_: u8, _: &mut [u8], _: u64, _: &mut u64) -> Result<u8, LocalReceiveError> {
        panic!("postprocess must not be called")
    }
    fn suffix(payload: &[u8]) -> Vec<u8> {
        let mut result = payload.to_vec();
        result.push(0x60 | ((payload.len() >> 8) as u8 & 0x0f));
        result.push(payload.len() as u8);
        result
    }

    #[test]
    fn suffix_zero_max_and_malformed() {
        assert_eq!(local_fallback_payload(&[0x60, 0]), Some(&[][..]));
        let payload = vec![0x91; 4095];
        let framed = suffix(&payload);
        assert_eq!(local_fallback_payload(&framed), Some(payload.as_slice()));
        assert_eq!(local_fallback_payload(&[]), None);
        assert_eq!(local_fallback_payload(&[0x70, 0]), None);
        assert_eq!(local_fallback_payload(&[0xaa, 0x60, 0]), None);
        let oversized = suffix(&vec![0x91; 4096]);
        assert_eq!(local_fallback_payload(&oversized), None);
    }

    #[test]
    fn missing_branch_handles_zero_invalid_and_stripped_capacity() {
        let mut output = [0xaa; 3];
        let mut count = 0;
        assert_eq!(
            process_local_receive(
                ReceiveSelection::<u32>::Missing,
                &[0x60, 0],
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(0)
        );
        assert_eq!(count, 0);
        assert_eq!(output, [0xaa; 3]);
        count = 2;
        assert_eq!(
            process_local_receive(
                ReceiveSelection::<u32>::Missing,
                &[0x70, 0],
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(1)
        );
        assert_eq!(count, 2);
        assert_eq!(output, [0xaa; 3]);
        assert_eq!(
            process_local_receive(
                ReceiveSelection::<u32>::Missing,
                &suffix(&[1, 2, 3]),
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(3)
        );
        assert_eq!(count, 2);
        assert_eq!(output, [0xaa; 3]);
        count = 3;
        assert_eq!(
            process_local_receive(
                ReceiveSelection::<u32>::Missing,
                &suffix(&[1, 2, 3]),
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(0)
        );
        assert_eq!(count, 3);
        assert_eq!(output, [1, 2, 3]);
    }

    #[test]
    fn capacity_and_lookup_rejections_precede_callbacks() {
        let record = ReceiveRecord {
            state: 5,
            key: 8_u32,
        };
        let mut output = [0xaa; 4];
        let mut count = 5;
        assert_eq!(
            process_local_receive(
                ReceiveSelection::Known(&record),
                &[1],
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Err(LocalReceiveError::InvalidCapacity)
        );
        assert_eq!(count, 5);
        assert_eq!(output, [0xaa; 4]);
        count = u64::MAX;
        assert_eq!(
            process_local_receive(
                ReceiveSelection::Known(&record),
                &[1],
                &mut output,
                &mut count,
                no_transform,
                no_post,
            ),
            Err(LocalReceiveError::InvalidCapacity)
        );
        assert_eq!(count, u64::MAX);
        assert_eq!(output, [0xaa; 4]);
        count = 4;
        assert_eq!(
            process_local_receive(
                ReceiveSelection::<u32>::Unavailable,
                &[1],
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Err(LocalReceiveError::LookupUnavailable)
        );
        assert_eq!(count, 4);
        assert_eq!(output, [0xaa; 4]);
        count = 3;
        assert_eq!(
            process_local_receive(
                ReceiveSelection::Known(&record),
                &suffix(&[1, 2]),
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(3)
        );
        assert_eq!(count, 3);
        assert_eq!(output, [0xaa; 4]);
    }

    #[test]
    fn failed_transform_falls_back_to_original_and_keeps_tail_effects() {
        let record = ReceiveRecord {
            state: 5,
            key: 9_u32,
        };
        let input = suffix(&[0x12, 0x34]);
        let mut output = [0xaa; 6];
        let mut count = 5;
        let calls = Cell::new(0);
        let result = process_local_receive(
            ReceiveSelection::Known(&record),
            &input,
            &mut output,
            &mut count,
            |key, prefix, local, cap| {
                calls.set(calls.get() + 1);
                assert_eq!(*key, 9);
                assert_eq!(prefix.len(), 5);
                assert_eq!(*local, 4);
                assert_eq!(cap, 5);
                prefix.fill(0xee);
                *local = u64::MAX;
                Ok(0x8123_4567)
            },
            no_post,
        );
        assert_eq!(result, Ok(5));
        assert_eq!(calls.get(), 1);
        assert_eq!(count, 2);
        assert_eq!(output, [0x12, 0x34, 0xee, 0xee, 0xee, 0xaa]);
    }

    #[test]
    fn invalid_suffix_propagates_full_transform_status_and_effects() {
        let record = ReceiveRecord {
            state: 6,
            key: 3_u32,
        };
        let mut output = [0xaa; 5];
        let mut count = 4;
        let result = process_local_receive(
            ReceiveSelection::Known(&record),
            &[1, 2],
            &mut output,
            &mut count,
            |_, prefix, local, _| {
                prefix[0] = 0x99;
                *local = 99;
                Ok(0xffff_1234)
            },
            no_post,
        );
        assert_eq!(result, Ok(0xffff_1234));
        assert_eq!(count, 4);
        assert_eq!(output, [0x99, 2, 0xaa, 0xaa, 0xaa]);
    }

    #[test]
    fn successful_transform_uses_state_tag_and_postprocess_al() {
        for (state, expected_tag, post_result, expected_status) in [(5, 5, 1, 0), (6, 4, 0, 4)] {
            let record = ReceiveRecord { state, key: 7_u32 };
            let mut output = [0xaa; 5];
            let mut count = 4;
            let calls = Cell::new(0);
            let result = process_local_receive(
                ReceiveSelection::Known(&record),
                &[1, 2],
                &mut output,
                &mut count,
                |_, prefix, local, cap| {
                    assert_eq!(prefix.len(), 4);
                    assert_eq!(cap, 4);
                    *local = u64::MAX;
                    prefix[0] = 9;
                    Ok(0)
                },
                |tag, prefix, local, outer| {
                    calls.set(calls.get() + 1);
                    assert_eq!(tag, expected_tag);
                    assert_eq!(prefix.len(), 4);
                    assert_eq!(local, u64::MAX);
                    prefix[1] = 8;
                    *outer = 1;
                    Ok(post_result)
                },
            );
            assert_eq!(result, Ok(expected_status));
            assert_eq!(calls.get(), 1);
            assert_eq!(count, 1);
            assert_eq!(output, [9, 8, 0xaa, 0xaa, 0xaa]);
        }
    }

    #[test]
    fn unsupported_state_and_dependency_errors_keep_prior_effects() {
        let record = ReceiveRecord {
            state: 7,
            key: 0_u32,
        };
        let mut output = [0xaa; 4];
        let mut count = 4;
        assert_eq!(
            process_local_receive(
                ReceiveSelection::Known(&record),
                &[1],
                &mut output,
                &mut count,
                |_, prefix, local, _| {
                    prefix[0] = 2;
                    *local = 99;
                    Ok(0)
                },
                no_post
            ),
            Ok(4)
        );
        assert_eq!(output, [2, 0xaa, 0xaa, 0xaa]);
        assert_eq!(count, 4);
        assert_eq!(
            process_local_receive(
                ReceiveSelection::Known(&record),
                &[3],
                &mut output,
                &mut count,
                |_, prefix, _, _| {
                    prefix[0] = 4;
                    Err(LocalReceiveError::TransformUnavailable)
                },
                no_post
            ),
            Err(LocalReceiveError::TransformUnavailable)
        );
        assert_eq!(output, [4, 0xaa, 0xaa, 0xaa]);
        assert_eq!(count, 4);
        let record = ReceiveRecord {
            state: 5,
            key: 0_u32,
        };
        assert_eq!(
            process_local_receive(
                ReceiveSelection::Known(&record),
                &[5],
                &mut output,
                &mut count,
                |_, _, _, _| Ok(0),
                |_, prefix, _, outer| {
                    prefix[0] = 6;
                    *outer = 2;
                    Err(LocalReceiveError::PostprocessUnavailable)
                }
            ),
            Err(LocalReceiveError::PostprocessUnavailable)
        );
        assert_eq!(output, [6, 0xaa, 0xaa, 0xaa]);
        assert_eq!(count, 2);
    }
    #[test]
    fn concrete_postprocess_checks_zero_max_and_exact_selector() {
        let mut count = 77;
        let empty = [0x50, 0x00];
        assert_eq!(local_receive_postprocess(5, &empty, 2, &mut count), Ok(1));
        assert_eq!(count, 0);
        assert_eq!(empty, [0x50, 0]);
        let mut max = vec![0x91; 4097];
        max[4095] = 0x5f;
        max[4096] = 0xff;
        count = 77;
        assert_eq!(local_receive_postprocess(5, &max, 4097, &mut count), Ok(1));
        assert_eq!(count, 4095);
        assert_eq!(&max[4095..], &[0x5f, 0xff]);
        count = 77;
        assert_eq!(
            local_receive_postprocess(0x15, &empty, 2, &mut count),
            Ok(0)
        );
        assert_eq!(count, 77);
    }

    #[test]
    fn concrete_postprocess_failures_preserve_count_and_bytes() {
        let bytes = [0xaa, 0x50, 0x00];
        let mut count = 77;
        assert_eq!(local_receive_postprocess(5, &bytes, 0, &mut count), Ok(0));
        assert_eq!(local_receive_postprocess(5, &bytes, 1, &mut count), Ok(0));
        assert_eq!(local_receive_postprocess(5, &bytes, 3, &mut count), Ok(0));
        assert_eq!(local_receive_postprocess(4, &bytes, 3, &mut count), Ok(0));
        assert_eq!(
            local_receive_postprocess(5, &bytes, 4, &mut count),
            Err(LocalReceiveError::InvalidTransformedLength)
        );
        assert_eq!(
            local_receive_postprocess(5, &bytes, u64::MAX, &mut count),
            Err(LocalReceiveError::InvalidTransformedLength)
        );
        assert_eq!(count, 77);
        assert_eq!(bytes, [0xaa, 0x50, 0]);
    }

    #[test]
    fn concrete_composition_uses_mutated_output_and_selected_tags() {
        for (state, bytes, expected_count) in [(5, [0xab, 0x50, 1], 1), (6, [0xab, 0x40, 1], 1)] {
            let record = ReceiveRecord { state, key: 9_u32 };
            let mut output = [0xee; 6];
            let mut count = 5;
            let calls = Cell::new(0);
            let result = process_local_receive_with_postprocess(
                ReceiveSelection::Known(&record),
                &[1, 2],
                &mut output,
                &mut count,
                |key, prefix, local, cap| {
                    calls.set(calls.get() + 1);
                    assert_eq!(*key, 9);
                    assert_eq!(prefix.len(), 5);
                    assert_eq!(*local, 2);
                    assert_eq!(cap, 5);
                    prefix[..3].copy_from_slice(&bytes);
                    *local = 3;
                    Ok(0)
                },
            );
            assert_eq!(result, Ok(0));
            assert_eq!(calls.get(), 1);
            assert_eq!(count, expected_count);
            assert_eq!(&output[..3], &bytes);
            assert_eq!(output[5], 0xee);
        }
    }

    #[test]
    fn concrete_composition_retains_provider_effects_on_reject_or_invalid_length() {
        let record = ReceiveRecord {
            state: 5,
            key: 0_u32,
        };
        let mut output = [0xee; 6];
        let mut count = 5;
        let result = process_local_receive_with_postprocess(
            ReceiveSelection::Known(&record),
            &[1, 2],
            &mut output,
            &mut count,
            |_, prefix, local, _| {
                prefix[..3].copy_from_slice(&[0xab, 0x40, 1]);
                *local = 3;
                Ok(0)
            },
        );
        assert_eq!(result, Ok(4));
        assert_eq!(count, 5);
        assert_eq!(&output[..3], &[0xab, 0x40, 1]);
        let result = process_local_receive_with_postprocess(
            ReceiveSelection::Known(&record),
            &[1],
            &mut output,
            &mut count,
            |_, prefix, local, _| {
                prefix[0] = 0xcc;
                *local = u64::MAX;
                Ok(0)
            },
        );
        assert_eq!(result, Err(LocalReceiveError::InvalidTransformedLength));
        assert_eq!(count, 5);
        assert_eq!(output[0], 0xcc);
    }
    #[test]
    fn tracked_missing_paths_keep_original_provenance() {
        let mut output = [0xee; 3];
        let mut count = 3;
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::<u32>::Missing,
                &[0x70, 0],
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(LocalReceiveOutcome {
                status: 1,
                path: LocalReceivePath::MissingUnmatched
            })
        );
        count = 1;
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::<u32>::Missing,
                &suffix(&[1, 2]),
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(LocalReceiveOutcome {
                status: 3,
                path: LocalReceivePath::MissingCapacity
            })
        );
        assert_eq!(output, [0xee; 3]);
        count = 2;
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::<u32>::Missing,
                &suffix(&[1, 2]),
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(LocalReceiveOutcome {
                status: 0,
                path: LocalReceivePath::MissingFallback
            })
        );
        assert_eq!(count, 2);
        assert_eq!(output, [1, 2, 0xee]);
    }

    #[test]
    fn tracked_known_capacity_and_transform_failure_are_distinct() {
        let record = ReceiveRecord {
            state: 5,
            key: 1_u32,
        };
        let mut output = [0xee; 5];
        let mut count = 2;
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::Known(&record),
                &[1, 2, 3],
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Ok(LocalReceiveOutcome {
                status: 3,
                path: LocalReceivePath::KnownCapacity
            })
        );
        assert_eq!(output, [0xee; 5]);
        count = 4;
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::Known(&record),
                &[1, 2],
                &mut output,
                &mut count,
                |_, bytes, _, _| {
                    bytes[0] = 9;
                    Ok(7)
                },
                no_post
            ),
            Ok(LocalReceiveOutcome {
                status: 7,
                path: LocalReceivePath::KnownTransformRejected
            })
        );
        assert_eq!(count, 4);
        assert_eq!(output, [9, 2, 0xee, 0xee, 0xee]);
    }

    #[test]
    fn tracked_fallback_uses_original_even_after_transform_mutation() {
        let record = ReceiveRecord {
            state: 5,
            key: 1_u32,
        };
        let input = suffix(&[1, 2]);
        let mut output = [0xee; 6];
        let mut count = 5;
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::Known(&record),
                &input,
                &mut output,
                &mut count,
                |_, bytes, _, _| {
                    bytes.fill(0xcc);
                    Ok(6)
                },
                no_post
            ),
            Ok(LocalReceiveOutcome {
                status: 5,
                path: LocalReceivePath::KnownOriginalFallback
            })
        );
        assert_eq!(count, 2);
        assert_eq!(output, [1, 2, 0xcc, 0xcc, 0xcc, 0xee]);
    }

    #[test]
    fn tracked_state_and_suffix_rejections_remain_distinct() {
        let mut output = [0xee; 4];
        let mut count = 4;
        let record = ReceiveRecord {
            state: 7,
            key: 1_u32,
        };
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::Known(&record),
                &[1],
                &mut output,
                &mut count,
                |_, bytes, _, _| {
                    bytes[0] = 8;
                    Ok(0)
                },
                no_post
            ),
            Ok(LocalReceiveOutcome {
                status: 4,
                path: LocalReceivePath::KnownStateRejected
            })
        );
        assert_eq!(output[0], 8);
        let record = ReceiveRecord {
            state: 5,
            key: 1_u32,
        };
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::Known(&record),
                &[1],
                &mut output,
                &mut count,
                |_, _, _, _| Ok(0),
                |tag, bytes, _, outer| {
                    assert_eq!(tag, 5);
                    bytes[0] = 9;
                    *outer = 1;
                    Ok(0)
                }
            ),
            Ok(LocalReceiveOutcome {
                status: 4,
                path: LocalReceivePath::KnownSuffixRejected
            })
        );
        assert_eq!(count, 1);
        assert_eq!(output[0], 9);
    }

    #[test]
    fn tracked_transformed_path_routes_both_state_tags() {
        for (state, expected_tag) in [(5, 5), (6, 4)] {
            let record = ReceiveRecord { state, key: 1_u32 };
            let mut output = [0xee; 4];
            let mut count = 4;
            assert_eq!(
                process_local_receive_tracked(
                    ReceiveSelection::Known(&record),
                    &[1],
                    &mut output,
                    &mut count,
                    |_, bytes, local, _| {
                        bytes[0] = 0x44;
                        *local = 1;
                        Ok(0)
                    },
                    |tag, bytes, local, outer| {
                        assert_eq!(tag, expected_tag);
                        assert_eq!(local, 1);
                        assert_eq!(bytes[0], 0x44);
                        *outer = 1;
                        Ok(2)
                    }
                ),
                Ok(LocalReceiveOutcome {
                    status: 0,
                    path: LocalReceivePath::KnownTransformed
                })
            );
            assert_eq!(count, 1);
            assert_eq!(output[0], 0x44);
        }
    }

    #[test]
    fn tracked_errors_preserve_partial_transform_effects() {
        let record = ReceiveRecord {
            state: 5,
            key: 1_u32,
        };
        let mut output = [0xee; 4];
        let mut count = 4;
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::Known(&record),
                &[1],
                &mut output,
                &mut count,
                |_, bytes, _, _| {
                    bytes[0] = 0x44;
                    Err(LocalReceiveError::TransformUnavailable)
                },
                no_post
            ),
            Err(LocalReceiveError::TransformUnavailable)
        );
        assert_eq!(output[0], 0x44);
        assert_eq!(count, 4);
        assert_eq!(
            process_local_receive_tracked(
                ReceiveSelection::<u32>::Unavailable,
                &[1],
                &mut output,
                &mut count,
                no_transform,
                no_post
            ),
            Err(LocalReceiveError::LookupUnavailable)
        );
    }
}
