//! Synthetic backend and SDK-memory tests only. No real socket constructor or
//! real socket backend is invoked by this module.

use super::*;
use std::mem::offset_of;
use windows_sys::Win32::Networking::WinSock::{AF_INET6, WSAECONNRESET, WSAEINVAL, WSAEMSGSIZE};

struct Fake<F> {
    action: F,
    calls: usize,
}

impl<F> Fake<F> {
    fn new(action: F) -> Self {
        Self { action, calls: 0 }
    }
}

impl<F: FnMut(&mut [u8]) -> BackendResult> ReceiveBackend for Fake<F> {
    fn receive(&mut self, buffer: &mut [u8]) -> BackendResult {
        self.calls += 1;
        (self.action)(buffer)
    }
}

/// Independent byte oracle: lay out known SDK memory bytes instead of encoding
/// an address with the production conversion or a Rust native socket function.
fn sdk_memory_source(ip: [u8; 4], port: [u8; 2], family: u16) -> SOCKADDR_INET {
    assert_eq!(size_of::<SOCKADDR_IN>(), 16);
    assert_eq!(offset_of!(SOCKADDR_IN, sin_family), 0);
    assert_eq!(offset_of!(SOCKADDR_IN, sin_port), 2);
    assert_eq!(offset_of!(SOCKADDR_IN, sin_addr), 4);
    let mut memory = [0_u8; 16];
    memory[..2].copy_from_slice(&family.to_ne_bytes());
    memory[2..4].copy_from_slice(&port);
    memory[4..8].copy_from_slice(&ip);
    let mut source = SOCKADDR_IN::default();
    // SAFETY: Both regions have exactly 16 live, distinct bytes. SOCKADDR_IN is
    // an SDK integer/union-only value, so every written bit pattern is valid.
    // This is a memory oracle; it calls no native socket function.
    unsafe {
        std::ptr::copy_nonoverlapping(
            memory.as_ptr(),
            (&raw mut source).cast::<u8>(),
            memory.len(),
        );
    }
    SOCKADDR_INET { Ipv4: source }
}

fn positive(count: i32) -> BackendResult {
    BackendResult::Count {
        count,
        source: sdk_memory_source([203, 0, 113, 42], [0xab, 0xcd], AF_INET),
        source_length: 16,
    }
}

#[test]
fn exact_prefix_one_call_borrowed_bytes_and_untouched_suffix() {
    let mut storage = [0x5a; 2047 + 19];
    let original_pointer = storage.as_ptr();
    let mut backend = Fake::new(|buffer: &mut [u8]| {
        assert_eq!(buffer.len(), 2047);
        buffer.fill(0x77);
        buffer[..3].copy_from_slice(&[10, 20, 30]);
        positive(3)
    });
    {
        let outcome = receive_with_backend(&mut backend, &mut storage).unwrap();
        let ReceiveOutcome::Received(datagram) = outcome else {
            panic!("expected positive receive")
        };
        assert_eq!(datagram.bytes(), [10, 20, 30]);
        assert_eq!(datagram.bytes().as_ptr(), original_pointer);
        assert_eq!(datagram.source().ip(), Ipv4Addr::new(203, 0, 113, 42));
        assert_eq!(datagram.source().port(), 0xabcd);
        assert_eq!(backend.calls, 1);
    }
    assert_eq!(&storage[2047..], &[0x5a; 19]);
}

#[test]
fn positive_count_boundaries_expose_only_the_actual_prefix() {
    for count in [1, 2047] {
        let mut storage = [0_u8; 2047];
        let mut backend = Fake::new(|buffer: &mut [u8]| {
            buffer.fill(0x42);
            positive(count)
        });
        let outcome = receive_with_backend(&mut backend, &mut storage).unwrap();
        let ReceiveOutcome::Received(datagram) = outcome else {
            panic!("expected positive receive")
        };
        assert_eq!(datagram.bytes().len(), count as usize);
        assert!(datagram.bytes().iter().all(|byte| *byte == 0x42));
        assert_eq!(backend.calls, 1);
    }
}

#[test]
fn short_buffers_fail_without_call_or_mutation() {
    for length in [0, 1, 2046] {
        let mut storage = vec![0x3c; length];
        let mut backend = Fake::new(|_: &mut [u8]| panic!("backend must not be entered"));
        let error = receive_with_backend(&mut backend, &mut storage).unwrap_err();
        assert!(matches!(
            error,
            ReceiveError::BufferTooSmall { provided, required }
                if provided == length && required == 2047
        ));
        assert_eq!(backend.calls, 0);
        assert!(storage.iter().all(|byte| *byte == 0x3c));
    }
}

#[test]
fn would_block_after_positive_read_has_no_stale_datagram_or_retry() {
    let mut step = 0;
    let mut backend = Fake::new(|buffer: &mut [u8]| {
        step += 1;
        if step == 1 {
            buffer[0] = 93;
            positive(1)
        } else {
            BackendResult::OsError(WSAEWOULDBLOCK)
        }
    });
    let mut storage = [0_u8; 2047];
    {
        let ReceiveOutcome::Received(datagram) =
            receive_with_backend(&mut backend, &mut storage).unwrap()
        else {
            panic!("expected first positive receive")
        };
        assert_eq!(datagram.bytes(), [93]);
    }
    assert!(matches!(
        receive_with_backend(&mut backend, &mut storage).unwrap(),
        ReceiveOutcome::WouldBlock
    ));
    assert_eq!(backend.calls, 2);
    // Old storage can remain, but WouldBlock carries neither bytes nor source.
    assert_eq!(storage[0], 93);
}

#[test]
fn zero_after_positive_is_distinct_and_exposes_no_stale_or_invalid_source() {
    let mut step = 0;
    let mut backend = Fake::new(|_: &mut [u8]| {
        step += 1;
        if step == 1 {
            positive(1)
        } else {
            BackendResult::Count {
                count: 0,
                source: sdk_memory_source([1, 2, 3, 4], [0xff, 0xff], AF_INET6),
                source_length: -1,
            }
        }
    });
    let mut storage = [0_u8; 2047];
    assert!(matches!(
        receive_with_backend(&mut backend, &mut storage).unwrap(),
        ReceiveOutcome::Received(_)
    ));
    assert!(matches!(
        receive_with_backend(&mut backend, &mut storage).unwrap(),
        ReceiveOutcome::ZeroLengthDatagram
    ));
    assert_eq!(backend.calls, 2);
}

#[test]
fn os_errors_including_oversize_preserve_code_without_partial_view_or_retry() {
    for code in [WSAEMSGSIZE, WSAECONNRESET, WSAEINVAL, 0] {
        let mut storage = [0_u8; 2047 + 1];
        let mut backend = Fake::new(|buffer: &mut [u8]| {
            assert_eq!(buffer.len(), 2047);
            buffer[0] = 0xcc; // Model permitted OS mutation on failure.
            BackendResult::OsError(code)
        });
        let error = receive_with_backend(&mut backend, &mut storage).unwrap_err();
        let ReceiveError::Os(os_error) = error else {
            panic!("OS failure must not expose a datagram")
        };
        assert_eq!(os_error.raw_os_error(), Some(code));
        assert_eq!(backend.calls, 1);
        assert_eq!(storage[0], 0xcc);
        assert_eq!(storage[2047], 0);
    }
}

#[test]
fn invalid_counts_never_construct_a_datagram() {
    for count in [-2, -1, 2048, i32::MAX] {
        let mut storage = [0_u8; 2047];
        let mut backend = Fake::new(|_: &mut [u8]| positive(count));
        let error = receive_with_backend(&mut backend, &mut storage).unwrap_err();
        assert!(matches!(
            error,
            ReceiveError::InvalidCount { count: actual, capacity: 2047 } if actual == count
        ));
        assert_eq!(backend.calls, 1);
    }
}

#[test]
fn positive_receive_rejects_invalid_sdk_address_length_or_family() {
    for (length, family) in [
        (-1, AF_INET),
        (0, AF_INET),
        (15, AF_INET),
        (17, AF_INET),
        (i32::MAX, AF_INET),
        (16, 0),
        (16, AF_INET6),
        (16, u16::MAX),
    ] {
        let mut storage = [0_u8; 2047];
        let mut backend = Fake::new(|_: &mut [u8]| BackendResult::Count {
            count: 1,
            source: sdk_memory_source([192, 0, 2, 1], [0x12, 0x34], family),
            source_length: length,
        });
        let error = receive_with_backend(&mut backend, &mut storage).unwrap_err();
        assert!(matches!(
            error,
            ReceiveError::InvalidSourceAddress { length: actual_length, family: actual_family }
                if actual_length == length && actual_family == family
        ));
        assert_eq!(backend.calls, 1);
    }
}

#[test]
fn sdk_memory_oracle_decodes_network_ipv4_octets_and_port() {
    for (ip_bytes, port_bytes, expected_port) in [
        ([203, 0, 113, 42], [0xab, 0xcd], 0xabcd),
        ([1, 128, 254, 255], [0, 1], 1),
        ([0, 0, 0, 0], [0, 0], 0),
        ([255, 255, 255, 255], [255, 255], 65535),
    ] {
        let source = sdk_memory_source(ip_bytes, port_bytes, AF_INET);
        let converted = source_address(&source, 16).unwrap();
        assert_eq!(converted.ip(), Ipv4Addr::from(ip_bytes));
        assert_eq!(converted.port(), expected_port);
    }
}

#[test]
fn sdk_memory_oracle_rejects_invalid_family_and_extent() {
    let ipv4 = sdk_memory_source([203, 0, 113, 1], [0x12, 0x34], AF_INET);
    for length in [-1, 0, 15, 17] {
        assert!(matches!(
            source_address(&ipv4, length),
            Err(ReceiveError::InvalidSourceAddress { .. })
        ));
    }
    let ipv6_family = sdk_memory_source([203, 0, 113, 1], [0x12, 0x34], AF_INET6);
    assert!(matches!(
        source_address(&ipv6_family, 16),
        Err(ReceiveError::InvalidSourceAddress { .. })
    ));
}

#[test]
fn error_metadata_is_readable_and_os_error_is_preserved_as_source() {
    let validation = ReceiveError::InvalidCount {
        count: 2048,
        capacity: 2047,
    };
    assert!(validation.to_string().contains("2048"));
    assert!(validation.to_string().contains("2047"));
    assert!(validation.source().is_none());
    let error = ReceiveError::Os(io::Error::from_raw_os_error(WSAEMSGSIZE));
    assert!(error.source().is_some());
    let too_small = ReceiveError::BufferTooSmall {
        provided: 42,
        required: 2047,
    };
    assert!(too_small.to_string().contains("42"));
    assert!(too_small.to_string().contains("2047"));
}

#[test]
fn ipv6_network_bytes_preserve_scope_and_port() {
    let mut source = SOCKADDR_IN6 {
        sin6_family: AF_INET6,
        sin6_port: 0x1234_u16.to_be(),
        sin6_flowinfo: 0x12345_u32.to_be(),
        ..Default::default()
    };
    source.sin6_addr.u.Byte = "fe80::1234:5678"
        .parse::<std::net::Ipv6Addr>()
        .unwrap()
        .octets();
    source.Anonymous.sin6_scope_id = 17;
    let raw = SOCKADDR_INET { Ipv6: source };
    let expected = SocketAddrV6::new("fe80::1234:5678".parse().unwrap(), 0x1234, 0x12345, 17);
    assert_eq!(source_address(&raw, 28).unwrap(), SocketAddr::V6(expected));
    for length in [16, 27, 29] {
        assert!(source_address(&raw, length).is_err());
    }
}
