//! Reconstruct a sliding HumanInputController window once for simulation,
//! user-data dispatch and juncture acknowledgements.
use dayz_world::replication_wire::{NetworkInputChunk, UpdateNetworkInputActionsMsg};
use dayz_world::{MoveBatch, MoveRecords, TransportMove};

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
        let transport = if matches!(bytes.len(), 5 | 22 | 26) {
            let Ok(record) = TransportMove::decode(bytes) else {
                return window;
            };
            if let Some(p) = record.position() {
                window.poses.push((record.timestamp, p, record.yaw()));
            }
            true
        } else {
            let Ok(batch) = MoveBatch::decode(bytes) else {
                return window;
            };
            if controlled_object_id.is_some_and(|expected| expected != batch.network_id) {
                return window;
            }
            window.poses = batch.poses();
            matches!(batch.records, MoveRecords::Transport { .. })
        };
        // A single snapshot can use the packet clock instead of a chunk
        // timestamp. Only legacy transport snapshots omit the clock (zero).
        if let [single] = &mut window.poses[..]
            && (single.0 == base
                || (transport && single.0 == 0 && !window.chunks.iter().any(|c| c.0 == 0)))
        {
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
    fn a_zero_player_tick_is_not_a_fallback_and_transport_keeps_its_clock() {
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
                    timestamp: 0,
                    position: pos,
                }]),
            }
            .encode()
            .unwrap(),
        };
        assert_eq!(InputWindow::new(&msg, Some(99), Some(42)).pose(101), None);
        msg.latest_move = TransportMove::from_pose(100, pos, pos, None)
            .unwrap()
            .encode()
            .unwrap();
        let window = InputWindow::new(&msg, Some(99), Some(42));
        assert_eq!(window.pose(100), Some((pos, None)));
        assert_eq!(window.pose(101), None);
    }
}
