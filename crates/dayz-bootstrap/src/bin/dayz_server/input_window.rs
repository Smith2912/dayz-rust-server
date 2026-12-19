//! Reconstruct a sliding HumanInputController window once for simulation,
//! user-data dispatch and juncture acknowledgements.
use dayz_world::replication_wire::{NetworkInputChunk, UpdateNetworkInputActionsMsg};
use dayz_world::{MoveBatch, TransportMove};

pub(super) struct InputWindow<'a> {
    pub chunks: Vec<(u32, &'a NetworkInputChunk)>,
    poses: Vec<(u32, [f32; 3], Option<f32>)>,
}

impl<'a> InputWindow<'a> {
    pub fn new(
        msg: &'a UpdateNetworkInputActionsMsg,
        previous: Option<u32>,
        controlled_object_id: Option<u64>,
    ) -> Self {
        let base = msg.input_data.frame_or_timestamp;
        let mut chunks: Vec<_> = msg
            .input_data
            .chunks
            .iter()
            .filter(|c| c.chunk_id <= i32::MAX as u32)
            .map(|c| (base.wrapping_sub(c.chunk_id), c))
            .filter(|(ts, _)| previous.is_none_or(|prev| ts.wrapping_sub(prev) as i32 > 0))
            .collect();
        // Sort by age relative to a common epoch. Pairwise signed subtraction
        // isn't transitive for arbitrary u32 inputs.
        chunks.sort_by_key(|(_, c)| std::cmp::Reverse(c.chunk_id));
        chunks.dedup_by_key(|(ts, _)| *ts);
        let mut window = Self {
            chunks,
            poses: Vec::new(),
        };
        let Some(&(latest, _)) = window.chunks.last() else {
            return window;
        };
        let bytes = &msg.latest_move;
        if matches!(bytes.len(), 5 | 22 | 26) {
            let Ok(record) = TransportMove::decode(bytes) else {
                return window;
            };
            if let Some(p) = record.position() {
                window.poses.push((record.timestamp, p, record.yaw()));
            }
        } else {
            let Ok(batch) = MoveBatch::decode(bytes) else {
                return window;
            };
            if controlled_object_id.is_some_and(|expected| expected != batch.network_id) {
                window.chunks.clear();
                return window;
            }
            window.poses = batch.poses();
        }
        if let [single] = &mut window.poses[..]
            && !window.chunks.iter().any(|(ts, _)| *ts == single.0)
        {
            // Retail DayZ 1.30 `latest_move` carries a single `NetworkMove` snapshot whose
            // movement timestamp is on the client's `NetworkMovement` clock rather than
            // `input_data.frame_or_timestamp`. Preserve exact chunk matches when present;
            // otherwise bind the single latest snapshot to the newest chunk in this window.
            single.0 = latest;
        }
        window
    }

    pub fn pose(&self, timestamp: u32) -> Option<([f32; 3], Option<f32>)> {
        self.poses
            .iter()
            .find(|(t, _, _)| *t == timestamp)
            .map(|&(_, p, y)| (p, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_world::{
        replication_wire::NetworkInputData,
        wire_codec::moves::{MoveRecords, PlayerMove},
    };

    #[test]
    fn prefixed_moves_use_the_object_id_sent_in_select_player() {
        use dayz_world::{
            PlayerSpawnRequest, ReplicationMessage, WorldReplicationRuntime,
            wire_codec::{encode_retail_dayz_player_latest_move, encode_retail_latest_move_pose},
        };

        let mut world = WorldReplicationRuntime::new(7, 200.0).unwrap();
        world.register_client(1).unwrap();
        let player = world
            .spawn_player(1, PlayerSpawnRequest::default(), 0)
            .unwrap();
        let ReplicationMessage::SelectPlayer(selected) =
            ReplicationMessage::decode_framed(&player.select_player_packet).unwrap()
        else {
            panic!("expected SelectPlayer");
        };
        assert_ne!(selected.id, player.net_id.raw());

        let pos = [6500.0, 12.0, 2400.0];
        for latest_move in [
            encode_retail_dayz_player_latest_move(selected.id, 1, 100, pos),
            encode_retail_latest_move_pose(selected.id, 1, pos, pos, None),
        ] {
            let mut msg = UpdateNetworkInputActionsMsg {
                input_data: NetworkInputData {
                    frame_or_timestamp: 100,
                    chunks: vec![NetworkInputChunk::default()],
                },
                latest_move,
            };
            let window = InputWindow::new(&msg, None, Some(player.object_id));
            assert_eq!(window.pose(100), Some((pos, None)));

            msg.latest_move[..8].copy_from_slice(&player.net_id.raw().to_le_bytes());
            let window = InputWindow::new(&msg, None, Some(player.object_id));
            assert_eq!(window.pose(100), None);
        }
    }

    #[test]
    fn sliding_window_matches_by_tick_across_wrap_and_dispatches_once() {
        let poses = MoveBatch {
            network_id: 42,
            records: MoveRecords::Player(vec![
                PlayerMove {
                    timestamp: u32::MAX,
                    position: [15., 10., 20.],
                },
                PlayerMove {
                    timestamp: 0,
                    position: [16., 10., 20.],
                },
                PlayerMove {
                    timestamp: 1,
                    position: [17., 10., 20.],
                },
            ]),
        };
        let msg = UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 1,
                chunks: [0, 2, 1, 1, 3, u32::MAX]
                    .map(|chunk_id| NetworkInputChunk {
                        chunk_id,
                        bit_010: Some(vec![vec![1]]),
                        ..Default::default()
                    })
                    .to_vec(),
            },
            latest_move: poses.encode().unwrap(),
        };
        let window = InputWindow::new(&msg, Some(u32::MAX - 1), Some(42));
        assert_eq!(
            window.chunks.iter().map(|v| v.0).collect::<Vec<_>>(),
            [u32::MAX, 0, 1]
        );
        for (index, (timestamp, _)) in window.chunks.iter().enumerate() {
            assert_eq!(window.pose(*timestamp).unwrap().0[0], 15. + index as f32);
        }
        assert!(InputWindow::new(&msg, Some(1), Some(42)).chunks.is_empty());
        assert!(InputWindow::new(&msg, None, Some(43)).pose(0).is_none());
    }

    #[test]
    fn independent_move_clock_binds_single_snapshot_to_latest_and_exact_tick_is_preserved() {
        let pos = [6500., 10., 2000.];
        let mut msg = UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 101,
                chunks: [0, 1]
                    .map(|chunk_id| NetworkInputChunk {
                        chunk_id,
                        ..Default::default()
                    })
                    .to_vec(),
            },
            latest_move: MoveBatch {
                network_id: 42,
                records: MoveRecords::Player(vec![PlayerMove {
                    timestamp: 5000,
                    position: pos,
                }]),
            }
            .encode()
            .unwrap(),
        };
        // Unmatched NetworkMovement clock binds single snapshot to newest chunk (`101`), not `100`.
        let window = InputWindow::new(&msg, Some(99), Some(42));
        assert_eq!(window.pose(101), Some((pos, None)));
        assert_eq!(window.pose(100), None);

        // Exact chunk timestamp match (`100` in `[100, 101]`) is preserved for PlayerMove and TransportMove.
        msg.latest_move = MoveBatch {
            network_id: 42,
            records: MoveRecords::Player(vec![PlayerMove {
                timestamp: 100,
                position: pos,
            }]),
        }
        .encode()
        .unwrap();
        let window = InputWindow::new(&msg, Some(99), Some(42));
        assert_eq!(window.pose(100), Some((pos, None)));
        assert_eq!(window.pose(101), None);

        msg.latest_move = TransportMove::from_pose(100, pos, pos, None)
            .unwrap()
            .encode()
            .unwrap();
        let window = InputWindow::new(&msg, Some(99), Some(42));
        assert_eq!(window.pose(100), Some((pos, None)));
        assert_eq!(window.pose(101), None);
    }

    #[test]
    fn stale_dead_body_object_id_clears_chunks_after_respawn() {
        let old_oid = 0x54a5u64;
        let new_oid = 0x54ecu64;
        let old_pos = [8705.192, 6.919, 2410.737];
        let msg = UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: 6151,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_010: Some(vec![vec![8, 1]]),
                    ..Default::default()
                }],
            },
            latest_move: MoveBatch {
                network_id: old_oid,
                records: MoveRecords::Player(vec![PlayerMove {
                    timestamp: 6151,
                    position: old_pos,
                }]),
            }
            .encode()
            .unwrap(),
        };
        let window = InputWindow::new(&msg, None, Some(new_oid));
        assert!(window.chunks.is_empty());
        assert_eq!(window.pose(6151), None);
    }
}
