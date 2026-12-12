use dayz_enforce::{mission_entry::MissionOrigin, player_stance::*};
use dayz_pbo::SharedPinnedPackage;
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
const ORACLE_SHA: &str = "5d5131d03dbfb0a69566a54295974e717c71881a18aad23b000cc015d984bb3f";
fn oracle() -> Json {
    let bytes =
        std::fs::read(std::env::var_os("DAYZ_C33_WORLD_ORACLE").expect("sealed W27 oracle path"))
            .unwrap();
    assert_eq!(format!("{:x}", Sha256::digest(&bytes)), ORACLE_SHA);
    serde_json::from_slice(&bytes).unwrap()
}
fn source() -> SharedPinnedPackage {
    let b = std::fs::read(
        std::env::var_os("DAYZ_C33_SCRIPTS_PBO").expect("pinned original Scripts PBO"),
    )
    .unwrap();
    let digest = Sha256::digest(&b).into();
    SharedPinnedPackage::from_bytes(b, &[digest]).unwrap()
}
fn range(v: &Json) -> std::ops::Range<usize> {
    v[0].as_u64().unwrap() as usize..v[1].as_u64().unwrap() as usize
}
#[test]
fn wrong_package_rejected_before_source_work() {
    let mut b = b"other.c\0".to_vec();
    for f in [0u32, 0, 0, 0, 3] {
        b.extend(f.to_le_bytes());
    }
    b.extend([0; 21]);
    b.extend(b"abc");
    let h = Sha256::digest(&b).into();
    let s = SharedPinnedPackage::from_bytes(b, &[h]).unwrap();
    assert_eq!(
        prepare_player_stance(&s, StancePrepareLimits::default())
            .unwrap_err()
            .kind,
        StancePrepareErrorKind::Identity
    );
}
#[test]
#[ignore = "requires sealed W27 oracle and explicitly pinned Scripts PBO"]
fn world_sealed_original_source_cases_and_trace() {
    let o = oracle();
    let s = source();
    let p = prepare_player_stance(&s, StancePrepareLimits::default()).unwrap();
    let w = &o["source"]["windows"];
    assert_eq!(
        p.class_header().range,
        range(&w["classHeader"]["memberSpan"])
    );
    assert_eq!(p.class_scope().range, range(&w["classScope"]["memberSpan"]));
    assert_eq!(p.callable().range, range(&w["callable"]["memberSpan"]));
    assert_eq!(p.signature().range, range(&w["signature"]["memberSpan"]));
    for (actual, key) in p
        .parameters()
        .iter()
        .zip(["parameterStance", "parameterMask"])
    {
        assert_eq!(actual.range, range(&w[key]["memberSpan"]));
    }
    for (actual, key) in
        p.operators()
            .iter()
            .zip(["shiftOperator", "bitAndOperator", "notEqualOperator"])
    {
        assert_eq!(actual.range, range(&w[key]["memberSpan"]));
    }
    assert_eq!(p.body().range, range(&w["body"]["memberSpan"]));
    assert_eq!(p.member().index, 2607);
    assert_eq!(p.member().name, o["member"]["name"].as_str().unwrap());
    assert_eq!(p.member().package_span, range(&o["member"]["packageSpan"]));
    let member_hash = p
        .member()
        .sha256
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    assert_eq!(member_hash, o["member"]["sha256"].as_str().unwrap());

    assert_eq!((p.node_count(), p.edge_count(), p.max_depth()), (9, 8, 6));
    assert_eq!(p.scan_bytes(), 287070);
    let cases = o["validCases"].as_array().unwrap();
    assert_eq!(cases.len(), 12);
    for (i, c) in cases.iter().enumerate() {
        let stance = c["stance"].as_i64().unwrap() as i32;
        let mask = c["stanceMask"].as_i64().unwrap() as i32;
        let r = execute_player_stance(&p, stance, mask, StanceLimits::default());
        assert_eq!(r.stage, StanceStage::Completed, "case={c}: {r:?}");
        assert_eq!(r.error, None);
        assert_eq!(r.value, c["result"].as_bool());
        assert_eq!(
            r.return_span.as_ref().unwrap().range,
            range(&w["returnStatement"]["memberSpan"])
        );
        assert_eq!(
            (
                r.steps,
                r.max_depth,
                r.frames,
                r.host_calls,
                r.field_writes,
                r.trace.len()
            ),
            (9, 6, 1, 0, 0, 9)
        );
        for (index, (event, node)) in r
            .trace
            .iter()
            .zip(o["traceProfile"]["nodes"].as_array().unwrap())
            .enumerate()
        {
            assert_eq!(event.node_id, index);
            assert_eq!(format!("{:?}", event.role), node["role"].as_str().unwrap());
            assert_eq!(event.span.origin, MissionOrigin::PackageMember(2607));
            assert_eq!(event.span.range, range(&node["sourceCore"]["memberSpan"]));
            assert_eq!(event.step, index + 1);
            assert_eq!(event.depth, node["depth"].as_u64().unwrap() as usize);
        }
        eprintln!(
            "C33 case={i} stance={stance} mask={mask} value={:?} steps={} depth={} events={} prepare={} scan_bytes={} scan_tokens={} scan_scratch={} exec={}",
            r.value,
            r.steps,
            r.max_depth,
            r.trace.len(),
            p.charged_bytes(),
            p.scan_bytes(),
            p.scan_tokens(),
            p.scan_memory_bytes(),
            r.charged_bytes
        );
        if let Some(dir) = std::env::var_os("DAYZ_C33_OUTPUT_DIR") {
            std::fs::write(
                std::path::Path::new(&dir).join(format!("case-{i:02}.json")),
                serde_json::to_vec_pretty(&r).unwrap(),
            )
            .unwrap();
        }
    }
    for c in o["rejectedCases"].as_array().unwrap() {
        let r = execute_player_stance(
            &p,
            c["stance"].as_i64().unwrap() as i32,
            c["stanceMask"].as_i64().unwrap() as i32,
            StanceLimits::default(),
        );
        assert_eq!(r.error.unwrap().kind, StanceErrorKind::InputOutOfDomain);
        assert_eq!((r.steps, r.frames, r.trace.len()), (0, 0, 0));
        assert_eq!(r.value, None);
    }
}

#[test]
#[ignore = "requires sealed W27 oracle and explicitly pinned Scripts PBO"]
fn exact_limits_lifetimes_and_shared_window() {
    let s = source();
    let p = prepare_player_stance(&s, StancePrepareLimits::default()).unwrap();
    let raw = s.package().stored_member_at(2607).unwrap();
    assert_eq!(
        raw.as_ptr(),
        p.source()
            .package()
            .stored_member_at(2607)
            .unwrap()
            .as_ptr()
    );
    let clone = s.clone();
    assert!(clone.shares_storage_with(p.source()));
    drop(clone);
    let exact = StancePrepareLimits {
        max_nodes: 9,
        max_depth: 6,
        max_memory_bytes: p.charged_bytes(),
        max_scan_bytes: p.scan_bytes(),
        max_scan_tokens: p.scan_tokens(),
        max_scan_memory_bytes: p.scan_memory_bytes(),
    };
    let p2 = prepare_player_stance(&s, exact).unwrap();
    assert_eq!(
        (
            p2.charged_bytes(),
            p2.scan_bytes(),
            p2.scan_tokens(),
            p2.scan_memory_bytes()
        ),
        (
            p.charged_bytes(),
            p.scan_bytes(),
            p.scan_tokens(),
            p.scan_memory_bytes()
        )
    );
    for (l, k) in [
        (
            StancePrepareLimits {
                max_nodes: 8,
                ..exact
            },
            StancePrepareErrorKind::Nodes,
        ),
        (
            StancePrepareLimits {
                max_depth: 5,
                ..exact
            },
            StancePrepareErrorKind::Depth,
        ),
        (
            StancePrepareLimits {
                max_memory_bytes: exact.max_memory_bytes - 1,
                ..exact
            },
            StancePrepareErrorKind::Memory,
        ),
        (
            StancePrepareLimits {
                max_scan_bytes: exact.max_scan_bytes - 1,
                ..exact
            },
            StancePrepareErrorKind::ScanBytes,
        ),
        (
            StancePrepareLimits {
                max_scan_tokens: exact.max_scan_tokens - 1,
                ..exact
            },
            StancePrepareErrorKind::ScanTokens,
        ),
        (
            StancePrepareLimits {
                max_scan_memory_bytes: exact.max_scan_memory_bytes - 1,
                ..exact
            },
            StancePrepareErrorKind::ScanMemory,
        ),
        (
            StancePrepareLimits {
                max_nodes: 0,
                ..exact
            },
            StancePrepareErrorKind::Nodes,
        ),
        (
            StancePrepareLimits {
                max_depth: 0,
                ..exact
            },
            StancePrepareErrorKind::Depth,
        ),
        (
            StancePrepareLimits {
                max_memory_bytes: 0,
                ..exact
            },
            StancePrepareErrorKind::Memory,
        ),
        (
            StancePrepareLimits {
                max_scan_bytes: 0,
                ..exact
            },
            StancePrepareErrorKind::ScanBytes,
        ),
        (
            StancePrepareLimits {
                max_scan_tokens: 0,
                ..exact
            },
            StancePrepareErrorKind::ScanTokens,
        ),
        (
            StancePrepareLimits {
                max_scan_memory_bytes: 0,
                ..exact
            },
            StancePrepareErrorKind::ScanMemory,
        ),
    ] {
        assert_eq!(prepare_player_stance(&s, l).unwrap_err().kind, k);
    }
    let maximum = StancePrepareLimits {
        max_nodes: usize::MAX,
        max_depth: usize::MAX,
        max_memory_bytes: usize::MAX,
        max_scan_bytes: usize::MAX,
        max_scan_tokens: usize::MAX,
        max_scan_memory_bytes: usize::MAX,
    };
    assert_eq!(
        prepare_player_stance(&s, maximum).unwrap().scan_tokens(),
        p.scan_tokens()
    );
    let base = execute_player_stance(&p, 30, i32::MAX, StanceLimits::default());
    assert_eq!(base.stage, StanceStage::Completed);
    let e = StanceLimits {
        max_steps: 9,
        max_depth: 6,
        max_trace_events: 9,
        max_memory_bytes: base.charged_bytes,
    };
    assert_eq!(
        execute_player_stance(&p, 30, i32::MAX, e).stage,
        StanceStage::Completed
    );
    for (l, k) in [
        (StanceLimits { max_steps: 8, ..e }, StanceErrorKind::Steps),
        (StanceLimits { max_depth: 5, ..e }, StanceErrorKind::Depth),
        (
            StanceLimits {
                max_trace_events: 8,
                ..e
            },
            StanceErrorKind::TraceEvents,
        ),
        (
            StanceLimits {
                max_memory_bytes: e.max_memory_bytes - 1,
                ..e
            },
            StanceErrorKind::Memory,
        ),
        (StanceLimits { max_steps: 0, ..e }, StanceErrorKind::Steps),
        (StanceLimits { max_depth: 0, ..e }, StanceErrorKind::Depth),
        (
            StanceLimits {
                max_trace_events: 0,
                ..e
            },
            StanceErrorKind::TraceEvents,
        ),
        (
            StanceLimits {
                max_memory_bytes: 0,
                ..e
            },
            StanceErrorKind::Memory,
        ),
    ] {
        let r = execute_player_stance(&p, 30, i32::MAX, l);
        assert_eq!(r.error.as_ref().unwrap().kind, k, "{r:?}");
        assert_eq!(r.value, None);
        assert_eq!(r.host_calls, 0);
        assert_eq!(r.field_writes, 0);
    }
    let maximum = StanceLimits {
        max_steps: usize::MAX,
        max_depth: usize::MAX,
        max_trace_events: usize::MAX,
        max_memory_bytes: usize::MAX,
    };
    assert_eq!(
        execute_player_stance(&p, 30, i32::MAX, maximum).stage,
        StanceStage::Completed
    );
    eprintln!(
        "C33 exact preparation={} scan_bytes={} scan_tokens={} scan_scratch={} execution={}",
        p.charged_bytes(),
        p.scan_bytes(),
        p.scan_tokens(),
        p.scan_memory_bytes(),
        base.charged_bytes
    );
}
