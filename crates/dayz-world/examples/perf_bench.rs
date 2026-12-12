//! Offline release-mode performance benchmark for `dayz-world` hot paths:
//! - Wire codec throughput (`CreateDayZPlayer(52)`, `CreateVehicle(35)`,
//!   `UpdatePositionVehicle(37)`, `UpdateNetworkInputActions(9)`)
//! - `SpatialGrid` + `WorldReplicationRuntime::tick_replication` at
//!   60 players + 5,000 entities and 120 players + 10,000 entities (100 ticks)
//! - `TerrainHeightfield::height_at` / `sample_surface` on a 2048x2048 grid

use dayz_world::combat_spatial::{MeleeHit, RayHit, closest_ray_entity_hit, query_melee_cone_into};
use dayz_world::creature_ai::{AiPlayerTarget, CreatureAiWorld, CreatureKind, CreatureSpawnZone};
use dayz_world::replication_wire::{
    CreateDayZPlayerMsg, CreateVehicleMsg, DeleteObjectMsg, InputI16Sample, InputU8Sample,
    NetworkInputChunk, NetworkInputData, RELIABLE_COALESCE_MTU_BYTES, ReplicationMessage,
    UNRELIABLE_COALESCE_MTU_BYTES, UpdateDayZPlayerMsg, UpdateNetworkInputActionsMsg,
    UpdatePositionVehicleMsg, coalesce_framed_packets_into_mtu_batches,
};
use dayz_world::{
    DEFAULT_BUBBLE_RADIUS, EntityKind, EntityRegistry, MIN_SERVER_STATE_FOR_CREATE, NetId,
    NetworkObjectSpec, PlayerSpawnRequest, SpatialGrid, TerrainHeightfield,
    WorldReplicationRuntime,
};
use std::hint::black_box;
use std::time::Instant;

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_f32_01(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }
}

struct LatencyStats {
    mean_us: f64,
    p50_us: f64,
    p95_us: f64,
    p99_us: f64,
    min_us: f64,
    max_us: f64,
}

fn summarize_us(samples: &[f64]) -> LatencyStats {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let sum: f64 = sorted.iter().sum();
    let pct = |q: f64| -> f64 {
        let idx = ((n as f64 * q).ceil() as usize)
            .saturating_sub(1)
            .min(n.saturating_sub(1));
        sorted[idx]
    };
    LatencyStats {
        mean_us: sum / (n as f64),
        p50_us: pct(0.50),
        p95_us: pct(0.95),
        p99_us: pct(0.99),
        min_us: sorted[0],
        max_us: sorted[n - 1],
    }
}

struct WireBenchResult {
    name: &'static str,
    msg_type: u32,
    payload_bytes: usize,
    iterations: usize,
    encode_msgs_per_sec: f64,
    encode_mb_per_sec: f64,
    decode_msgs_per_sec: f64,
    decode_mb_per_sec: f64,
}

fn bench_wire_message(name: &'static str, msg: &ReplicationMessage, iterations: usize) -> WireBenchResult {
    let encoded_ref = msg.encode_framed().expect("encode reference message");
    let payload_bytes = encoded_ref.len();
    let msg_type = msg.msg_type();

    // Warmup
    for _ in 0..1_000 {
        let b = black_box(msg).encode_framed().unwrap();
        let d = ReplicationMessage::decode_framed(black_box(&b)).unwrap();
        black_box(d);
    }

    let t_enc = Instant::now();
    let mut total_enc_bytes = 0usize;
    for _ in 0..iterations {
        let buf = black_box(msg).encode_framed().unwrap();
        total_enc_bytes += buf.len();
        black_box(buf);
    }
    let enc_secs = t_enc.elapsed().as_secs_f64();

    let t_dec = Instant::now();
    for _ in 0..iterations {
        let decoded = ReplicationMessage::decode_framed(black_box(&encoded_ref)).unwrap();
        black_box(decoded);
    }
    let dec_secs = t_dec.elapsed().as_secs_f64();

    WireBenchResult {
        name,
        msg_type,
        payload_bytes,
        iterations,
        encode_msgs_per_sec: (iterations as f64) / enc_secs,
        encode_mb_per_sec: (total_enc_bytes as f64) / (1_000_000.0 * enc_secs),
        decode_msgs_per_sec: (iterations as f64) / dec_secs,
        decode_mb_per_sec: ((iterations * payload_bytes) as f64) / (1_000_000.0 * dec_secs),
    }
}

fn bench_wire_codec() -> Vec<WireBenchResult> {
    let ident_rot = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    let mut create_player = CreateDayZPlayerMsg::minimal_spawn(
        1024,
        [6500.0, 12.5, 2400.0],
        ident_rot,
        "SurvivorM_Mirek",
    );
    create_player.full_name = Some("SurvivorBench01".to_owned());
    create_player.face = Some("SurvivorM_Mirek".to_owned());

    let create_vehicle = CreateVehicleMsg {
        object_id: 2048,
        is_static_creation: Some(false),
        is_destroyed: Some(false),
        is_custom_primary: Some(false),
        creation_position: Some([6510.25, 14.0, 2410.75]),
        creation_orientation: Some(ident_rot),
        creation_scale: Some(1.0),
        list: Some(0),
        entity_type: Some("OffroadHatchback".to_owned()),
        shape: Some("dz\\vehicles\\wheeled\\offroadhatchback\\offroadhatchback.p3d".to_owned()),
        ..Default::default()
    };

    let update_pos_vehicle = UpdatePositionVehicleMsg {
        object_id: 2048,
        delta_t: Some(0.05),
        position: Some([6511.5, 14.05, 2412.25]),
        orientation: Some(ident_rot),
        pos_flags: Some(1),
    };

    let update_input = UpdateNetworkInputActionsMsg {
        input_data: NetworkInputData {
            frame_or_timestamp: 12345,
            chunks: vec![NetworkInputChunk {
                chunk_id: 1,
                bit_001: Some(vec![
                    InputU8Sample::from_unit_f32(1, 0.85),
                    InputU8Sample::from_unit_f32(2, 0.0),
                ]),
                bit_008: Some(vec![
                    InputI16Sample::from_f32(10, 0.25),
                    InputI16Sample::from_f32(11, -0.10),
                ]),
                bit_400: Some([0.0, 0.0, 1.0]),
                ..Default::default()
            }],
        },
        latest_move: vec![0u8; 24],
    };

    vec![
        bench_wire_message(
            "CreateDayZPlayer(52)",
            &ReplicationMessage::CreateDayZPlayer(create_player),
            100_000,
        ),
        bench_wire_message(
            "CreateVehicle(35)",
            &ReplicationMessage::CreateVehicle(create_vehicle),
            100_000,
        ),
        bench_wire_message(
            "UpdatePositionVehicle(37)",
            &ReplicationMessage::UpdatePositionVehicle(update_pos_vehicle),
            200_000,
        ),
        bench_wire_message(
            "UpdateNetworkInputActions(9)",
            &ReplicationMessage::UpdateNetworkInputActions(update_input),
            200_000,
        ),
    ]
}

struct SpatialGridBenchResult {
    entity_count: usize,
    upsert_ops: usize,
    upsert_ops_per_sec: f64,
    query_ops: usize,
    query_candidates_ops_per_sec: f64,
    avg_candidates_per_query: f64,
}

fn bench_spatial_grid(entity_count: usize) -> SpatialGridBenchResult {
    let mut grid = SpatialGrid::new(DEFAULT_BUBBLE_RADIUS).unwrap();
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15 ^ (entity_count as u64));
    let mut positions = Vec::with_capacity(entity_count);
    for i in 0..entity_count {
        let x = 6250.0 + rng.next_f32_01() * 500.0;
        let z = 2150.0 + rng.next_f32_01() * 500.0;
        let pos = [x, 10.0, z];
        let id = NetId::new((i as u64) + 1);
        grid.upsert(id, pos).unwrap();
        positions.push((id, pos));
    }

    let upsert_ops = entity_count * 10;
    let t_upsert = Instant::now();
    for step in 0..10 {
        let dx = ((step as f32) * 3.7).sin() * 25.0;
        let dz = ((step as f32) * 2.9).cos() * 25.0;
        for (id, base) in &positions {
            grid.upsert(*id, [base[0] + dx, base[1], base[2] + dz])
                .unwrap();
        }
    }
    let upsert_secs = t_upsert.elapsed().as_secs_f64();

    let query_ops = 10_000usize;
    let mut total_candidates = 0usize;
    let t_query = Instant::now();
    for i in 0..query_ops {
        let (_, pos) = positions[i % entity_count];
        let cand = grid.query_candidates(pos, DEFAULT_BUBBLE_RADIUS).unwrap();
        total_candidates += cand.len();
        black_box(cand);
    }
    let query_secs = t_query.elapsed().as_secs_f64();

    SpatialGridBenchResult {
        entity_count,
        upsert_ops,
        upsert_ops_per_sec: (upsert_ops as f64) / upsert_secs,
        query_ops,
        query_candidates_ops_per_sec: (query_ops as f64) / query_secs,
        avg_candidates_per_query: (total_candidates as f64) / (query_ops as f64),
    }
}

struct WorldReplicationBenchResult {
    players: usize,
    entities: usize,
    ticks: usize,
    tick_replication_stats: LatencyStats,
    full_step_with_transforms_stats: LatencyStats,
    mean_active_packet_bytes_per_tick: f64,
    mean_active_packets_per_tick: f64,
    mean_refreshes_per_tick: f64,
}

fn bench_world_replication(
    num_players: usize,
    num_entities: usize,
    ticks: usize,
) -> WorldReplicationBenchResult {
    bench_world_replication_mode(num_players, num_entities, ticks, false)
}

fn bench_world_replication_mode(
    num_players: usize,
    num_entities: usize,
    ticks: usize,
    parallel: bool,
) -> WorldReplicationBenchResult {
    let mut rt = WorldReplicationRuntime::new(MIN_SERVER_STATE_FOR_CREATE, DEFAULT_BUBBLE_RADIUS)
        .expect("create runtime");
    let mut rng = XorShift64(0xD1B5_4A32_D192_ED03 ^ ((num_players as u64) << 16) ^ (num_entities as u64));
    let ident_rot = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    let mut player_pos = Vec::with_capacity(num_players);
    for p in 0..num_players {
        let dpnid = (p as u32) + 1;
        rt.register_client(dpnid).unwrap();
        let px = 6300.0 + rng.next_f32_01() * 400.0;
        let pz = 2200.0 + rng.next_f32_01() * 400.0;
        let pos = [px, 10.0, pz];
        rt.spawn_player(
            dpnid,
            PlayerSpawnRequest {
                full_name: format!("Player_{dpnid}"),
                face: "SurvivorM_Mirek".to_owned(),
                position: pos,
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            1,
        )
        .unwrap();
        player_pos.push((dpnid, pos));
    }

    let mut movable_entities = Vec::with_capacity(num_entities / 10);
    for e in 0..num_entities {
        let ex = 6250.0 + rng.next_f32_01() * 500.0;
        let ez = 2150.0 + rng.next_f32_01() * 500.0;
        let kind = match e % 10 {
            0 => EntityKind::Vehicle,
            1..=3 => EntityKind::Item,
            _ => EntityKind::StaticObject,
        };
        let pos = [ex, 10.0, ez];
        let id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind,
                    shape: match kind {
                        EntityKind::Vehicle => "OffroadHatchback".to_owned(),
                        EntityKind::Item => "Apple".to_owned(),
                        _ => "Land_House_1W01".to_owned(),
                    },
                    position: pos,
                    orientation: ident_rot,
                    scale: 1.0,
                    parent_net_id: None,
                    local: true,
                    initial_flags: 0,
                },
                1,
            )
            .unwrap();
        if e % 10 == 0 {
            movable_entities.push((id, pos));
        }
    }

    let mut tick_rep_us = Vec::with_capacity(ticks);
    let mut full_step_us = Vec::with_capacity(ticks);
    let mut total_packet_bytes: u64 = 0;
    let mut total_packets: u64 = 0;
    let mut total_refreshes: u64 = 0;

    for tick in 0..ticks {
        let now_ms = ((tick as u64) + 2) * 50;
        let now_secs = (tick as f64) * 0.05;

        let t_full = Instant::now();
        // Move players ~1.5m/tick so bubbles refresh naturally every ~7 ticks, plus periodic 3s refresh.
        for (idx, (dpnid, pos)) in player_pos.iter_mut().enumerate() {
            let angle = (tick as f32) * 0.1 + (idx as f32) * 0.25;
            pos[0] += angle.cos() * 1.5;
            pos[2] += angle.sin() * 1.5;
            rt.update_player_state(*dpnid, *pos, angle, 0, now_ms).unwrap();
        }
        // Move a rotating slice of ~10% of movable entities (i.e. ~1% of all entities, or all vehicles).
        let stride = 4;
        let start = tick % stride;
        for (idx, (net_id, pos)) in movable_entities.iter_mut().enumerate() {
            if idx % stride == start {
                pos[0] += 0.4;
                pos[2] -= 0.25;
                rt.update_entity_transform(*net_id, *pos, None, now_ms).unwrap();
            }
        }

        let t_rep = Instant::now();
        let batches = if parallel {
            rt.tick_replication_parallel(now_secs, false).unwrap()
        } else {
            rt.tick_replication(now_secs, false).unwrap()
        };
        let rep_elapsed = t_rep.elapsed().as_secs_f64() * 1_000_000.0;
        let full_elapsed = t_full.elapsed().as_secs_f64() * 1_000_000.0;

        tick_rep_us.push(rep_elapsed);
        full_step_us.push(full_elapsed);

        for b in &batches {
            if b.refreshed {
                total_refreshes += 1;
            }
            for p in &b.reliable_packets {
                total_packet_bytes += p.len() as u64;
                total_packets += 1;
            }
            for p in &b.unreliable_packets {
                total_packet_bytes += p.len() as u64;
                total_packets += 1;
            }
        }
        black_box(batches);
    }

    WorldReplicationBenchResult {
        players: num_players,
        entities: num_entities,
        ticks,
        tick_replication_stats: summarize_us(&tick_rep_us),
        full_step_with_transforms_stats: summarize_us(&full_step_us),
        mean_active_packet_bytes_per_tick: (total_packet_bytes as f64) / (ticks as f64),
        mean_active_packets_per_tick: (total_packets as f64) / (ticks as f64),
        mean_refreshes_per_tick: (total_refreshes as f64) / (ticks as f64),
    }
}

struct TerrainBenchResult {
    grid_cols: usize,
    grid_rows: usize,
    cell_size: f32,
    queries: usize,
    height_at_queries_per_sec: f64,
    height_at_ns_per_query: f64,
    sample_surface_queries_per_sec: f64,
    sample_surface_ns_per_query: f64,
}

fn build_synthetic_terrain() -> TerrainHeightfield {
    let cols = 2048usize;
    let rows = 2048usize;
    let cell_size = 7.5f32;
    let mut heights = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        let rf = r as f32;
        for c in 0..cols {
            let cf = c as f32;
            heights.push((cf * 0.01).sin() * 40.0 + (rf * 0.013).cos() * 30.0 + 100.0);
        }
    }
    TerrainHeightfield::from_heights(cols, rows, cell_size, heights).unwrap()
}

fn bench_terrain(hf: &TerrainHeightfield) -> TerrainBenchResult {
    let cols = hf.columns();
    let rows = hf.rows();
    let cell_size = hf.cell_size();
    let max_coord = ((cols - 1) as f32) * cell_size - 1.0;

    let queries = 1_000_000usize;
    let mut rng = XorShift64(0xA5A5_5A5A_1234_5678);
    let mut coords = Vec::with_capacity(4096);
    for _ in 0..4096 {
        coords.push((
            1.0 + rng.next_f32_01() * max_coord,
            1.0 + rng.next_f32_01() * max_coord,
        ));
    }

    // Warmup
    for i in 0..10_000 {
        let (x, z) = coords[i & 4095];
        black_box(hf.height_at(x, z).unwrap());
        black_box(hf.sample_surface(x, z).unwrap());
    }

    let t_h = Instant::now();
    let mut acc_h = 0.0f64;
    for i in 0..queries {
        let (x, z) = coords[i & 4095];
        acc_h += hf.height_at(black_box(x), black_box(z)).unwrap() as f64;
    }
    let h_secs = t_h.elapsed().as_secs_f64();
    black_box(acc_h);

    let t_s = Instant::now();
    let mut acc_s = 0.0f64;
    for i in 0..queries {
        let (x, z) = coords[i & 4095];
        let s = hf.sample_surface(black_box(x), black_box(z)).unwrap();
        acc_s += s.height as f64 + s.slope_radians as f64;
    }
    let s_secs = t_s.elapsed().as_secs_f64();
    black_box(acc_s);

    TerrainBenchResult {
        grid_cols: cols,
        grid_rows: rows,
        cell_size,
        queries,
        height_at_queries_per_sec: (queries as f64) / h_secs,
        height_at_ns_per_query: (h_secs * 1_000_000_000.0) / (queries as f64),
        sample_surface_queries_per_sec: (queries as f64) / s_secs,
        sample_surface_ns_per_query: (s_secs * 1_000_000_000.0) / (queries as f64),
    }
}

struct ParallelComparisonResult {
    players: usize,
    entities: usize,
    ticks: usize,
    worker_threads: usize,
    seq: WorldReplicationBenchResult,
    par: WorldReplicationBenchResult,
}

fn bench_parallel_vs_sequential(
    num_players: usize,
    num_entities: usize,
    ticks: usize,
) -> ParallelComparisonResult {
    let worker_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let seq = bench_world_replication_mode(num_players, num_entities, ticks, false);
    let par = bench_world_replication_mode(num_players, num_entities, ticks, true);
    ParallelComparisonResult {
        players: num_players,
        entities: num_entities,
        ticks,
        worker_threads,
        seq,
        par,
    }
}

struct MtuCoalesceBenchResult {
    stream_kind: &'static str,
    mtu_bytes: usize,
    iterations: usize,
    input_packets_per_iter: usize,
    output_packets_per_iter: usize,
    input_bytes_per_iter: usize,
    output_bytes_per_iter: usize,
    packet_reduction_ratio: f64,
    frames_per_sec: f64,
    mb_per_sec: f64,
}

fn bench_mtu_coalesce_case(
    stream_kind: &'static str,
    mtu_bytes: usize,
    framed_packets: &[Vec<u8>],
    iterations: usize,
) -> MtuCoalesceBenchResult {
    let input_bytes: usize = framed_packets.iter().map(Vec::len).sum();
    let sample = coalesce_framed_packets_into_mtu_batches(framed_packets, mtu_bytes)
        .expect("coalesce warmup");
    let output_packets = sample.len();
    let output_bytes: usize = sample.iter().map(Vec::len).sum();
    black_box(sample);

    let t = Instant::now();
    for _ in 0..iterations {
        let batches = coalesce_framed_packets_into_mtu_batches(black_box(framed_packets), mtu_bytes)
            .unwrap();
        black_box(batches);
    }
    let secs = t.elapsed().as_secs_f64();

    MtuCoalesceBenchResult {
        stream_kind,
        mtu_bytes,
        iterations,
        input_packets_per_iter: framed_packets.len(),
        output_packets_per_iter: output_packets,
        input_bytes_per_iter: input_bytes,
        output_bytes_per_iter: output_bytes,
        packet_reduction_ratio: (framed_packets.len() as f64) / (output_packets.max(1) as f64),
        frames_per_sec: ((framed_packets.len() * iterations) as f64) / secs,
        mb_per_sec: ((input_bytes * iterations) as f64) / (1_000_000.0 * secs),
    }
}

fn bench_mtu_coalescing() -> Vec<MtuCoalesceBenchResult> {
    let ident_rot = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let mut reliable_packets = Vec::with_capacity(1_000);
    for i in 0..1_000usize {
        let pkt = match i % 5 {
            0 => ReplicationMessage::CreateDayZPlayer(CreateDayZPlayerMsg::minimal_spawn(
                1000 + i as u64,
                [6500.0 + (i as f32), 12.0, 2400.0],
                ident_rot,
                "SurvivorM_Mirek",
            ))
            .encode_framed()
            .unwrap(),
            1 | 2 => ReplicationMessage::CreateVehicle(CreateVehicleMsg {
                object_id: 2000 + i as u64,
                is_static_creation: Some(false),
                is_destroyed: Some(false),
                creation_position: Some([6510.0, 14.0, 2410.0]),
                creation_orientation: Some(ident_rot),
                creation_scale: Some(1.0),
                list: Some(0),
                entity_type: Some("Apple".to_owned()),
                shape: Some(String::new()),
                ..Default::default()
            })
            .encode_framed()
            .unwrap(),
            _ => ReplicationMessage::DeleteObject(DeleteObjectMsg {
                id: 3000 + i as u64,
            })
            .encode_framed()
            .unwrap(),
        };
        reliable_packets.push(pkt);
    }

    let mut unreliable_packets = Vec::with_capacity(2_000);
    for i in 0..2_000usize {
        let pkt = if i % 2 == 0 {
            ReplicationMessage::UpdatePositionVehicle(UpdatePositionVehicleMsg {
                object_id: 2000 + i as u64,
                delta_t: Some(0.05),
                position: Some([6511.5, 14.05, 2412.25]),
                orientation: Some(ident_rot),
                pos_flags: Some(1),
            })
            .encode_framed()
            .unwrap()
        } else {
            ReplicationMessage::UpdateDayZPlayer(UpdateDayZPlayerMsg {
                object_id: 1000 + i as u64,
                update_state: Some(vec![0u8; 49]),
                input_for_remotes: None,
            })
            .encode_framed()
            .unwrap()
        };
        unreliable_packets.push(pkt);
    }

    vec![
        bench_mtu_coalesce_case(
            "reliable",
            RELIABLE_COALESCE_MTU_BYTES,
            &reliable_packets,
            500,
        ),
        bench_mtu_coalesce_case(
            "unreliable",
            UNRELIABLE_COALESCE_MTU_BYTES,
            &unreliable_packets,
            500,
        ),
    ]
}

struct CreatureAiBenchResult {
    agents: usize,
    players: usize,
    ticks: usize,
    worker_threads: usize,
    seq: LatencyStats,
    par: LatencyStats,
    mean_speedup: f64,
    p95_speedup: f64,
    p99_speedup: f64,
}

fn build_ai_world(num_agents: usize, terrain: &TerrainHeightfield) -> CreatureAiWorld {
    let mut world = CreatureAiWorld::new(num_agents);
    let zones = [
        CreatureSpawnZone {
            name: "ChernoInfected".to_owned(),
            kind: CreatureKind::Infected,
            class_name: "ZmbM_CitizenASkinny".to_owned(),
            center: [6500.0, 0.0, 2400.0],
            radius: 250.0,
            count: (num_agents * 7) / 10,
        },
        CreatureSpawnZone {
            name: "ChernoWolf".to_owned(),
            kind: CreatureKind::Wolf,
            class_name: "Animal_CanisLupus_Grey".to_owned(),
            center: [6800.0, 0.0, 2600.0],
            radius: 250.0,
            count: (num_agents * 2) / 10,
        },
        CreatureSpawnZone {
            name: "ChernoDeer".to_owned(),
            kind: CreatureKind::Deer,
            class_name: "Animal_CervusElaphus".to_owned(),
            center: [6200.0, 0.0, 2200.0],
            radius: 250.0,
            count: num_agents - ((num_agents * 7) / 10 + (num_agents * 2) / 10),
        },
    ];
    let spawned = world.spawn_from_zones(&zones, Some(terrain));
    assert_eq!(spawned, num_agents);
    world
}

fn bench_creature_ai(num_agents: usize, ticks: usize, terrain: &TerrainHeightfield) -> CreatureAiBenchResult {
    let num_players = 120usize;
    let worker_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let mut players = Vec::with_capacity(num_players);
    for p in 0..num_players {
        let angle = (p as f32) * 0.37;
        let x = 6500.0 + angle.cos() * 180.0;
        let z = 2400.0 + angle.sin() * 180.0;
        let y = terrain.height_at(x, z).unwrap_or(100.0);
        players.push(AiPlayerTarget {
            player_id: (p as u64) + 1,
            position: [x, y, z],
            noise_radius: 18.0,
        });
    }

    let mut seq_world = build_ai_world(num_agents, terrain);
    let mut par_world = seq_world.clone();

    let mut seq_us = Vec::with_capacity(ticks);
    let mut players_seq = players.clone();
    for tick in 0..ticks {
        for (i, pt) in players_seq.iter_mut().enumerate() {
            let a = (tick as f32) * 0.05 + (i as f32) * 0.1;
            pt.position[0] += a.cos() * 0.25;
            pt.position[2] += a.sin() * 0.25;
        }
        let t = Instant::now();
        let out = seq_world.step_ai(0.05, &players_seq, Some(terrain), None);
        seq_us.push(t.elapsed().as_secs_f64() * 1_000_000.0);
        black_box(out);
    }

    let mut par_us = Vec::with_capacity(ticks);
    let mut players_par = players;
    for tick in 0..ticks {
        for (i, pt) in players_par.iter_mut().enumerate() {
            let a = (tick as f32) * 0.05 + (i as f32) * 0.1;
            pt.position[0] += a.cos() * 0.25;
            pt.position[2] += a.sin() * 0.25;
        }
        let t = Instant::now();
        let out = par_world.tick_ai_parallel(0.05, &players_par, Some(terrain), None);
        par_us.push(t.elapsed().as_secs_f64() * 1_000_000.0);
        black_box(out);
    }

    let seq = summarize_us(&seq_us);
    let par = summarize_us(&par_us);
    CreatureAiBenchResult {
        agents: num_agents,
        players: num_players,
        ticks,
        worker_threads,
        mean_speedup: seq.mean_us / par.mean_us.max(0.001),
        p95_speedup: seq.p95_us / par.p95_us.max(0.001),
        p99_speedup: seq.p99_us / par.p99_us.max(0.001),
        seq,
        par,
    }
}

struct CombatSpatialBenchResult {
    entities: usize,
    ray_queries: usize,
    rays_per_sec: f64,
    ray_ns_per_query: f64,
    ray_hit_rate: f64,
    melee_queries: usize,
    melee_queries_per_sec: f64,
    melee_ns_per_query: f64,
}

fn bench_combat_spatial(entity_count: usize) -> CombatSpatialBenchResult {
    let mut registry = EntityRegistry::new();
    let mut grid = SpatialGrid::new(DEFAULT_BUBBLE_RADIUS).unwrap();
    let mut rng = XorShift64(0xCAFE_BABE_1234_5678 ^ (entity_count as u64));
    let ident_rot = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    let mut origins = Vec::with_capacity(1024);
    for e in 0..entity_count {
        let ex = 6250.0 + rng.next_f32_01() * 500.0;
        let ez = 2150.0 + rng.next_f32_01() * 500.0;
        let kind = match e % 5 {
            0 => EntityKind::DayZPlayer,
            1 | 2 => EntityKind::DayZCreature,
            3 => EntityKind::Vehicle,
            _ => EntityKind::StaticObject,
        };
        let pos = [ex, 10.0, ez];
        let obj = registry
            .create_object(
                MIN_SERVER_STATE_FOR_CREATE,
                NetworkObjectSpec {
                    kind,
                    shape: "Target".to_owned(),
                    position: pos,
                    orientation: ident_rot,
                    scale: 1.0,
                    parent_net_id: None,
                    local: true,
                    initial_flags: 0,
                },
                1,
            )
            .unwrap();
        grid.upsert(obj.net_id, pos).unwrap();
        if origins.len() < 1024 {
            let yaw = rng.next_f32_01() * std::f32::consts::TAU;
            origins.push(([ex, 11.2, ez], [yaw.cos(), -0.02, yaw.sin()], obj.net_id));
        }
    }

    let ray_queries = 50_000usize;
    let mut ray_scratch: Vec<RayHit> = Vec::with_capacity(16);
    let mut ray_hits = 0usize;
    let t_ray = Instant::now();
    for i in 0..ray_queries {
        let (orig, dir, ignore) = origins[i & 1023];
        if let Some(hit) = closest_ray_entity_hit(
            &grid,
            &registry,
            black_box(orig),
            black_box(dir),
            300.0,
            Some(ignore),
            &mut ray_scratch,
        ) {
            ray_hits += 1;
            black_box(hit);
        }
    }
    let ray_secs = t_ray.elapsed().as_secs_f64();

    let melee_queries = 50_000usize;
    let mut cand_scratch: Vec<NetId> = Vec::with_capacity(128);
    let mut melee_scratch: Vec<MeleeHit> = Vec::with_capacity(16);
    let mut melee_hits = 0usize;
    let t_melee = Instant::now();
    for i in 0..melee_queries {
        let (orig, dir, ignore) = origins[i & 1023];
        query_melee_cone_into(
            &grid,
            &registry,
            black_box(orig),
            black_box(dir),
            3.0,
            0.5,
            Some(ignore),
            &mut cand_scratch,
            &mut melee_scratch,
        );
        melee_hits += melee_scratch.len();
        black_box(&melee_scratch);
    }
    let melee_secs = t_melee.elapsed().as_secs_f64();
    black_box(melee_hits);

    CombatSpatialBenchResult {
        entities: entity_count,
        ray_queries,
        rays_per_sec: (ray_queries as f64) / ray_secs,
        ray_ns_per_query: (ray_secs * 1_000_000_000.0) / (ray_queries as f64),
        ray_hit_rate: (ray_hits as f64) / (ray_queries as f64),
        melee_queries,
        melee_queries_per_sec: (melee_queries as f64) / melee_secs,
        melee_ns_per_query: (melee_secs * 1_000_000_000.0) / (melee_queries as f64),
    }
}

fn main() {
    let wire = bench_wire_codec();
    let grid_5k = bench_spatial_grid(5_000);
    let grid_10k = bench_spatial_grid(10_000);
    let rep_60_5k = bench_world_replication(60, 5_000, 100);
    let rep_120_10k = bench_world_replication(120, 10_000, 100);
    let par_120_10k = bench_parallel_vs_sequential(120, 10_000, 100);
    let par_240_20k = bench_parallel_vs_sequential(240, 20_000, 100);
    let mtu_coalescing = bench_mtu_coalescing();
    let hf = build_synthetic_terrain();
    let terrain = bench_terrain(&hf);
    let ai_500 = bench_creature_ai(500, 100, &hf);
    let ai_2000 = bench_creature_ai(2_000, 100, &hf);
    let combat_5k = bench_combat_spatial(5_000);
    let combat_10k = bench_combat_spatial(10_000);

    println!("{{");
    println!("  \"suite\": \"dayz-world/perf_bench\",");
    println!("  \"wire_codec\": [");
    for (i, w) in wire.iter().enumerate() {
        let comma = if i + 1 < wire.len() { "," } else { "" };
        println!(
            "    {{\"message\": \"{}\", \"msg_type\": {}, \"payload_bytes\": {}, \"iterations\": {}, \"encode_msgs_per_sec\": {:.2}, \"encode_mb_per_sec\": {:.3}, \"decode_msgs_per_sec\": {:.2}, \"decode_mb_per_sec\": {:.3}}}{}",
            w.name,
            w.msg_type,
            w.payload_bytes,
            w.iterations,
            w.encode_msgs_per_sec,
            w.encode_mb_per_sec,
            w.decode_msgs_per_sec,
            w.decode_mb_per_sec,
            comma
        );
    }
    println!("  ],");
    println!("  \"spatial_grid\": [");
    for (i, g) in [&grid_5k, &grid_10k].iter().enumerate() {
        let comma = if i == 0 { "," } else { "" };
        println!(
            "    {{\"entity_count\": {}, \"upsert_ops\": {}, \"upsert_ops_per_sec\": {:.2}, \"query_ops\": {}, \"query_candidates_ops_per_sec\": {:.2}, \"avg_candidates_per_query\": {:.2}}}{}",
            g.entity_count,
            g.upsert_ops,
            g.upsert_ops_per_sec,
            g.query_ops,
            g.query_candidates_ops_per_sec,
            g.avg_candidates_per_query,
            comma
        );
    }
    println!("  ],");
    println!("  \"world_replication_runtime\": [");
    for (i, r) in [&rep_60_5k, &rep_120_10k].iter().enumerate() {
        let comma = if i == 0 { "," } else { "" };
        let tr = &r.tick_replication_stats;
        let fs = &r.full_step_with_transforms_stats;
        println!(
            "    {{\"players\": {}, \"entities\": {}, \"ticks\": {}, \"tick_replication_mean_us\": {:.2}, \"tick_replication_p50_us\": {:.2}, \"tick_replication_p95_us\": {:.2}, \"tick_replication_p99_us\": {:.2}, \"tick_replication_min_us\": {:.2}, \"tick_replication_max_us\": {:.2}, \"full_step_with_transforms_mean_us\": {:.2}, \"full_step_with_transforms_p95_us\": {:.2}, \"active_packet_bytes_per_tick\": {:.2}, \"active_packets_per_tick\": {:.2}, \"mean_refreshes_per_tick\": {:.2}}}{}",
            r.players,
            r.entities,
            r.ticks,
            tr.mean_us,
            tr.p50_us,
            tr.p95_us,
            tr.p99_us,
            tr.min_us,
            tr.max_us,
            fs.mean_us,
            fs.p95_us,
            r.mean_active_packet_bytes_per_tick,
            r.mean_active_packets_per_tick,
            r.mean_refreshes_per_tick,
            comma
        );
    }
    println!("  ],");
    println!("  \"world_replication_parallel_vs_sequential\": [");
    for (i, c) in [&par_120_10k, &par_240_20k].iter().enumerate() {
        let comma = if i == 0 { "," } else { "" };
        let s = &c.seq.tick_replication_stats;
        let p = &c.par.tick_replication_stats;
        println!(
            "    {{\"players\": {}, \"entities\": {}, \"ticks\": {}, \"worker_threads\": {}, \"seq_mean_us\": {:.2}, \"seq_p50_us\": {:.2}, \"seq_p95_us\": {:.2}, \"seq_p99_us\": {:.2}, \"par_mean_us\": {:.2}, \"par_p50_us\": {:.2}, \"par_p95_us\": {:.2}, \"par_p99_us\": {:.2}, \"mean_speedup\": {:.2}, \"p95_speedup\": {:.2}, \"p99_speedup\": {:.2}, \"active_packet_bytes_per_tick\": {:.2}}}{}",
            c.players,
            c.entities,
            c.ticks,
            c.worker_threads,
            s.mean_us,
            s.p50_us,
            s.p95_us,
            s.p99_us,
            p.mean_us,
            p.p50_us,
            p.p95_us,
            p.p99_us,
            s.mean_us / p.mean_us.max(0.001),
            s.p95_us / p.p95_us.max(0.001),
            s.p99_us / p.p99_us.max(0.001),
            c.par.mean_active_packet_bytes_per_tick,
            comma
        );
    }
    println!("  ],");
    println!("  \"mtu_coalescing\": [");
    for (i, m) in mtu_coalescing.iter().enumerate() {
        let comma = if i + 1 < mtu_coalescing.len() { "," } else { "" };
        println!(
            "    {{\"stream_kind\": \"{}\", \"mtu_bytes\": {}, \"iterations\": {}, \"input_packets_per_iter\": {}, \"output_packets_per_iter\": {}, \"input_bytes_per_iter\": {}, \"output_bytes_per_iter\": {}, \"packet_reduction_ratio\": {:.2}, \"frames_per_sec\": {:.2}, \"mb_per_sec\": {:.3}}}{}",
            m.stream_kind,
            m.mtu_bytes,
            m.iterations,
            m.input_packets_per_iter,
            m.output_packets_per_iter,
            m.input_bytes_per_iter,
            m.output_bytes_per_iter,
            m.packet_reduction_ratio,
            m.frames_per_sec,
            m.mb_per_sec,
            comma
        );
    }
    println!("  ],");
    println!("  \"creature_ai\": [");
    for (i, a) in [&ai_500, &ai_2000].iter().enumerate() {
        let comma = if i == 0 { "," } else { "" };
        println!(
            "    {{\"agents\": {}, \"players\": {}, \"ticks\": {}, \"worker_threads\": {}, \"seq_mean_us\": {:.2}, \"seq_p50_us\": {:.2}, \"seq_p95_us\": {:.2}, \"seq_p99_us\": {:.2}, \"par_mean_us\": {:.2}, \"par_p50_us\": {:.2}, \"par_p95_us\": {:.2}, \"par_p99_us\": {:.2}, \"mean_speedup\": {:.2}, \"p95_speedup\": {:.2}, \"p99_speedup\": {:.2}}}{}",
            a.agents,
            a.players,
            a.ticks,
            a.worker_threads,
            a.seq.mean_us,
            a.seq.p50_us,
            a.seq.p95_us,
            a.seq.p99_us,
            a.par.mean_us,
            a.par.p50_us,
            a.par.p95_us,
            a.par.p99_us,
            a.mean_speedup,
            a.p95_speedup,
            a.p99_speedup,
            comma
        );
    }
    println!("  ],");
    println!("  \"combat_spatial\": [");
    for (i, c) in [&combat_5k, &combat_10k].iter().enumerate() {
        let comma = if i == 0 { "," } else { "" };
        println!(
            "    {{\"entities\": {}, \"ray_queries\": {}, \"rays_per_sec\": {:.2}, \"ray_ns_per_query\": {:.2}, \"ray_hit_rate\": {:.4}, \"melee_queries\": {}, \"melee_queries_per_sec\": {:.2}, \"melee_ns_per_query\": {:.2}}}{}",
            c.entities,
            c.ray_queries,
            c.rays_per_sec,
            c.ray_ns_per_query,
            c.ray_hit_rate,
            c.melee_queries,
            c.melee_queries_per_sec,
            c.melee_ns_per_query,
            comma
        );
    }
    println!("  ],");
    println!(
        "  \"terrain_heightfield\": {{\"grid_cols\": {}, \"grid_rows\": {}, \"cell_size\": {:.2}, \"queries\": {}, \"height_at_queries_per_sec\": {:.2}, \"height_at_ns_per_query\": {:.2}, \"sample_surface_queries_per_sec\": {:.2}, \"sample_surface_ns_per_query\": {:.2}}}",
        terrain.grid_cols,
        terrain.grid_rows,
        terrain.cell_size,
        terrain.queries,
        terrain.height_at_queries_per_sec,
        terrain.height_at_ns_per_query,
        terrain.sample_surface_queries_per_sec,
        terrain.sample_surface_ns_per_query
    );
    println!("}}");
}
