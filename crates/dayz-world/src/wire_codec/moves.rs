//! MoveBuffer records in wire order. The enclosing message
//! supplies the byte boundary. There is no length prefix per move.
use super::{MsbBitReader, MsbBitWriter, WireError, quat_from_yaw, yaw_from_quat};

pub const MAX_MOVES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerMove {
    pub timestamp: u32,
    pub position: [f32; 3],
}

/// Keep the quantized fields intact so rotations with pitch/roll, and
/// submillimetre deltas at large map coordinates, survive a round trip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransportMove {
    pub flag: bool,
    pub timestamp: u32,
    pub base: Option<[f32; 3]>,
    pub delta: [u16; 3],
    pub rotation: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MoveRecords {
    Player(Vec<PlayerMove>),
    /// One latest transport snapshot. No schema for older transport history
    /// is established, even when the prefix advertises a larger count.
    Transport {
        count: u8,
        latest: TransportMove,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MoveBatch {
    pub network_id: u64,
    pub records: MoveRecords,
}

fn finite(pos: [f32; 3]) -> Result<[f32; 3], WireError> {
    if pos.iter().all(|v| v.is_finite()) {
        Ok(pos)
    } else {
        Err(WireError::NonFiniteFloat)
    }
}

pub(super) fn valid_position([x, y, z]: [f32; 3]) -> bool {
    // Map extents belong to the active server, not the wire format.
    x.is_finite()
        && x >= 0.0
        && (-50.0..=1_200.0).contains(&y)
        && z.is_finite()
        && z >= 0.0
        && (x.abs() >= 1e-3 || y.abs() >= 1e-3 || z.abs() >= 1e-3)
}

impl TransportMove {
    pub fn from_pose(
        timestamp: u32,
        base: [f32; 3],
        position: [f32; 3],
        yaw: Option<f32>,
    ) -> Result<Self, WireError> {
        finite(base)?;
        finite(position)?;
        if yaw.is_some_and(|v| !v.is_finite()) {
            return Err(WireError::NonFiniteFloat);
        }
        let mut delta = [0; 3];
        for axis in 0..3 {
            let offset = if axis == 1 { 10.0 } else { 50.0 };
            let max = if axis == 1 { 16383.0 } else { 65535.0 };
            let raw = ((position[axis] - base[axis] + offset) * 650.0).round();
            if !(0.0..=max).contains(&raw) {
                return Err(WireError::InvalidMove);
            }
            delta[axis] = raw as u16;
        }
        Ok(Self {
            flag: false,
            timestamp,
            base: Some(base),
            delta,
            rotation: yaw.map(pack_yaw),
        })
    }

    pub fn position(&self) -> Option<[f32; 3]> {
        let base = self.base?;
        Some(std::array::from_fn(|i| {
            base[i] + f32::from(self.delta[i]) / 650.0 - if i == 1 { 10.0 } else { 50.0 }
        }))
    }

    pub fn encode(&self) -> Result<Vec<u8>, WireError> {
        let mut w = MsbBitWriter::with_capacity_bytes(26);
        self.write(&mut w)?;
        Ok(w.finish())
    }

    pub fn decode(body: &[u8]) -> Result<Self, WireError> {
        if !matches!(body.len(), 5 | 22 | 26) {
            return Err(WireError::InvalidMove);
        }
        let mut r = MsbBitReader::new(body);
        let record = Self::read(&mut r, body.len() == 26)?;
        let pad = body.len() * 8 - r.bit_pos;
        if pad >= 8 || r.read_bits_msb(pad)? != 0 {
            return Err(WireError::InvalidMove);
        }
        Ok(record)
    }

    pub fn yaw(&self) -> Option<f32> {
        self.quaternion().map(yaw_from_quat)
    }

    pub fn quaternion(&self) -> Option<[f32; 4]> {
        self.rotation.map(unpack_rotation)
    }

    fn write(&self, w: &mut MsbBitWriter) -> Result<(), WireError> {
        if self.delta[1] >= 1 << 14 || self.rotation.is_some_and(|q| q >= 1 << 29) {
            return Err(WireError::InvalidMove);
        }
        w.write_bits_msb(u32::from(self.flag), 1);
        w.write_i32_le_bytes_msb(self.timestamp as i32);
        w.write_bits_msb(u32::from(self.base.is_some()), 1);
        if let Some(pos) = self.base {
            for v in finite(pos)? {
                w.write_f32_le_bytes_msb(v);
            }
        } else if self.delta != [0; 3] || self.rotation.is_some() {
            return Err(WireError::InvalidMove);
        } else {
            return Ok(());
        }
        for (v, n) in self.delta.into_iter().zip([16, 14, 16]) {
            w.write_bits_msb(u32::from(v), n);
        }
        if let Some(q) = self.rotation {
            w.write_bits_msb(q, 29);
        }
        Ok(())
    }

    fn read(r: &mut MsbBitReader<'_>, rotated: bool) -> Result<Self, WireError> {
        let flag = r.read_bits_msb(1)? != 0;
        let timestamp = r.read_bits_msb(32)?.swap_bytes();
        let base = if r.read_bits_msb(1)? != 0 {
            Some(finite([
                r.read_f32_le_bytes_msb()?,
                r.read_f32_le_bytes_msb()?,
                r.read_f32_le_bytes_msb()?,
            ])?)
        } else {
            None
        };
        if base.is_none() {
            return Ok(Self {
                flag,
                timestamp,
                base,
                delta: [0; 3],
                rotation: None,
            });
        }
        let delta = [
            r.read_bits_msb(16)? as u16,
            r.read_bits_msb(14)? as u16,
            r.read_bits_msb(16)? as u16,
        ];
        let rotation = if rotated {
            Some(r.read_bits_msb(29)?)
        } else {
            None
        };
        Ok(Self {
            flag,
            timestamp,
            base,
            delta,
            rotation,
        })
    }
}

pub(super) fn pack_yaw(yaw: f32) -> u32 {
    let q = quat_from_yaw(yaw);
    let largest = if q[1].abs() >= q[3].abs() { 1 } else { 3 };
    let sign = q[largest].signum();
    let mut bits = largest as u32;
    for (i, v) in q.into_iter().enumerate() {
        if i != largest {
            bits = (bits << 9) | ((sign * v + 1.0) * 255.5).round() as u32;
        }
    }
    bits
}

pub(super) fn unpack_rotation(bits: u32) -> [f32; 4] {
    let largest = ((bits >> 27) & 3) as usize;
    let mut q = [0.0; 4];
    let mut shift = 27;
    let mut sum = 0.0;
    for (i, v) in q.iter_mut().enumerate() {
        if i == largest {
            continue;
        }
        shift -= 9;
        *v = ((bits >> shift) & 511) as f32 * (2.0 / 511.0) - 1.0;
        sum += *v * *v;
    }
    q[largest] = (1.0 - sum).max(0.0).sqrt();
    if sum > 1.0 {
        for v in &mut q {
            *v /= sum.sqrt();
        }
    }
    q
}

fn count(n: usize) -> Result<u8, WireError> {
    if (1..=MAX_MOVES).contains(&n) {
        Ok(n as u8)
    } else {
        Err(WireError::InvalidCount(n))
    }
}

impl MoveBatch {
    pub fn encode(&self) -> Result<Vec<u8>, WireError> {
        let mut bytes = self.network_id.to_le_bytes().to_vec();
        match &self.records {
            MoveRecords::Player(moves) => {
                bytes.push(count(moves.len())?);
                for m in moves {
                    bytes.extend(m.timestamp.to_le_bytes());
                    for c in finite(m.position)? {
                        bytes.extend(c.to_le_bytes());
                    }
                }
            }
            MoveRecords::Transport { count: n, latest } => {
                bytes.push(count(usize::from(*n))?);
                bytes.extend(latest.encode()?);
            }
        }
        Ok(bytes)
    }

    pub fn decode_player(bytes: &[u8]) -> Result<Self, WireError> {
        let (network_id, n, body) = Self::header(bytes)?;
        if body.len() != 16 * n {
            return Err(WireError::InvalidMove);
        }
        let mut player = Vec::with_capacity(n);
        for record in body.chunks_exact(16) {
            let mut r = super::WireReader::new(record);
            player.push(PlayerMove {
                timestamp: r.read_u32_le()?,
                position: finite(r.read_vec3(0)?)?,
            });
        }
        Ok(Self {
            network_id,
            records: MoveRecords::Player(player),
        })
    }

    fn header(bytes: &[u8]) -> Result<(u64, usize, &[u8]), WireError> {
        let mut rd = super::WireReader::new(bytes);
        let id = rd.read_u64_le()?;
        let n = usize::from(rd.read_u8()?);
        count(n)?;
        Ok((id, n, &bytes[9..]))
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let (network_id, n, body) = Self::header(bytes)?;
        if body.len() == 16 * n {
            return Self::decode_player(bytes);
        }
        Ok(Self {
            network_id,
            records: MoveRecords::Transport {
                count: n as u8,
                latest: TransportMove::decode(body)?,
            },
        })
    }

    pub fn poses(&self) -> Vec<(u32, [f32; 3], Option<f32>)> {
        match &self.records {
            MoveRecords::Player(moves) => moves
                .iter()
                .map(|m| (m.timestamp, m.position, None))
                .collect(),
            MoveRecords::Transport { latest, .. } => latest
                .position()
                .map(|p| (latest.timestamp, p, latest.yaw()))
                .into_iter()
                .collect(),
        }
    }
}
