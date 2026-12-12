//! Client-only attachment messages and the three shifted helicopter records.
use super::*;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AttachObjectMsg {
    pub obj: u64,
    pub attach_to: u64,
    pub mem_index: i32,
    pub pos: [f32; 3],
    pub flags: i32,
}

impl AttachObjectMsg {
    pub(super) fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_network_id(buf, self.obj, 0)?;
        write_network_id(buf, self.attach_to, 0)?;
        write_int(buf, self.mem_index, 0)?;
        write_vec3(buf, self.pos, 0)?;
        write_int(buf, self.flags, 0)
    }

    pub(super) fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            obj: rd.read_network_id(0)?,
            attach_to: rd.read_network_id(0)?,
            mem_index: rd.read_int(0)?,
            pos: rd.read_vec3(0)?,
            flags: rd.read_int(0)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DetachObjectMsg {
    pub obj: u64,
}

impl DetachObjectMsg {
    pub(super) fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_network_id(buf, self.obj, 0)
    }

    pub(super) fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            obj: rd.read_network_id(0)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateHelicopterMsg {
    pub transport: CreateTransportMsg,
    pub rotor_speed: Option<f32>,
}

impl CreateHelicopterMsg {
    pub(super) fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.transport.opt_mask() | (u64::from(self.rotor_speed.is_some()) << 18);
        write_presence_mask_u64(buf, mask, 19);
        self.transport.encode_fields_after_mask(buf)?;
        if let Some(v) = self.rotor_speed {
            write_float(buf, v, 4)?;
        }
        Ok(())
    }

    pub(super) fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 19)?;
        Ok(Self {
            transport: CreateTransportMsg::decode_fields_with_mask(mask, rd)?,
            rotor_speed: if mask & (1 << 18) != 0 {
                Some(rd.read_float(4)?)
            } else {
                None
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateHelicopterMsg {
    pub transport: UpdateTransportMsg,
    pub rotor_speed_wanted: Option<f32>,
    pub state: Option<i32>,
    pub pilot_height: Option<f32>,
    pub pilot_speed: Option<[f32; 3]>,
    pub stop_mode: Option<i32>,
    pub stop_position: Option<[f32; 3]>,
    pub pilot_speed_helper: Option<bool>,
    pub pilot_height_helper: Option<bool>,
    pub pilot_dir_helper: Option<bool>,
    pub pilot_gear: Option<bool>,
    pub hovering_autopilot: Option<bool>,
}

impl UpdateHelicopterMsg {
    pub(super) fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.transport.opt_mask()
            | (u64::from(self.rotor_speed_wanted.is_some()) << 18)
            | (u64::from(self.state.is_some()) << 19)
            | (u64::from(self.pilot_height.is_some()) << 20)
            | (u64::from(self.pilot_speed.is_some()) << 21)
            | (u64::from(self.stop_mode.is_some()) << 22)
            | (u64::from(self.stop_position.is_some()) << 23)
            | (u64::from(self.pilot_speed_helper.is_some()) << 24)
            | (u64::from(self.pilot_height_helper.is_some()) << 25)
            | (u64::from(self.pilot_dir_helper.is_some()) << 26)
            | (u64::from(self.pilot_gear.is_some()) << 27)
            | (u64::from(self.hovering_autopilot.is_some()) << 28);
        write_presence_mask_u64(buf, mask, 29);
        self.transport.encode_fields_after_mask(buf)?;
        if let Some(v) = self.rotor_speed_wanted {
            write_float(buf, v, 4)?;
        }
        if let Some(v) = self.state {
            write_int(buf, v, 1)?;
        }
        if let Some(v) = self.pilot_height {
            write_float(buf, v, 0)?;
        }
        if let Some(v) = self.pilot_speed {
            write_vec3(buf, v, 0)?;
        }
        if let Some(v) = self.stop_mode {
            write_int(buf, v, 1)?;
        }
        if let Some(v) = self.stop_position {
            write_vec3(buf, v, 0)?;
        }
        if let Some(v) = self.pilot_speed_helper {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.pilot_height_helper {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.pilot_dir_helper {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.pilot_gear {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.hovering_autopilot {
            buf.push(u8::from(v));
        }
        Ok(())
    }

    pub(super) fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 29)?;
        Ok(Self {
            transport: UpdateTransportMsg::decode_fields_with_mask(mask, rd)?,
            rotor_speed_wanted: if mask & (1 << 18) != 0 {
                Some(rd.read_float(4)?)
            } else {
                None
            },
            state: if mask & (1 << 19) != 0 {
                Some(rd.read_int(1)?)
            } else {
                None
            },
            pilot_height: if mask & (1 << 20) != 0 {
                Some(rd.read_float(0)?)
            } else {
                None
            },
            pilot_speed: if mask & (1 << 21) != 0 {
                Some(rd.read_vec3(0)?)
            } else {
                None
            },
            stop_mode: if mask & (1 << 22) != 0 {
                Some(rd.read_int(1)?)
            } else {
                None
            },
            stop_position: if mask & (1 << 23) != 0 {
                Some(rd.read_vec3(0)?)
            } else {
                None
            },
            pilot_speed_helper: if mask & (1 << 24) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
            pilot_height_helper: if mask & (1 << 25) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
            pilot_dir_helper: if mask & (1 << 26) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
            pilot_gear: if mask & (1 << 27) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
            hovering_autopilot: if mask & (1 << 28) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdatePositionHelicopterMsg {
    pub vehicle: UpdatePositionVehicleMsg,
    pub back_rotor_wanted: Option<f32>,
    pub main_rotor_wanted: Option<f32>,
    pub cyclic_forward_wanted: Option<f32>,
    pub cyclic_aside_wanted: Option<f32>,
    pub rotor_dive_wanted: Option<f32>,
    pub bank_wanted: Option<f32>,
    pub dive_wanted: Option<f32>,
    pub pilot_heading: Option<f32>,
    pub pilot_dive: Option<f32>,
}

impl UpdatePositionHelicopterMsg {
    pub(super) fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.vehicle.opt_mask()
            | (u64::from(self.back_rotor_wanted.is_some()) << 4)
            | (u64::from(self.main_rotor_wanted.is_some()) << 5)
            | (u64::from(self.cyclic_forward_wanted.is_some()) << 6)
            | (u64::from(self.cyclic_aside_wanted.is_some()) << 7)
            | (u64::from(self.rotor_dive_wanted.is_some()) << 8)
            | (u64::from(self.bank_wanted.is_some()) << 9)
            | (u64::from(self.dive_wanted.is_some()) << 10)
            | (u64::from(self.pilot_heading.is_some()) << 11)
            | (u64::from(self.pilot_dive.is_some()) << 12);
        write_presence_mask_u64(buf, mask, 13);
        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(v) = self.back_rotor_wanted {
            write_float(buf, v, 6)?;
        }
        if let Some(v) = self.main_rotor_wanted {
            write_float(buf, v, 6)?;
        }
        if let Some(v) = self.cyclic_forward_wanted {
            write_float(buf, v, 6)?;
        }
        if let Some(v) = self.cyclic_aside_wanted {
            write_float(buf, v, 6)?;
        }
        if let Some(v) = self.rotor_dive_wanted {
            write_float(buf, v, 6)?;
        }
        if let Some(v) = self.bank_wanted {
            write_float(buf, v, 6)?;
        }
        if let Some(v) = self.dive_wanted {
            write_float(buf, v, 6)?;
        }
        if let Some(v) = self.pilot_heading {
            write_float(buf, v, 9)?;
        }
        if let Some(v) = self.pilot_dive {
            write_float(buf, v, 6)?;
        }
        Ok(())
    }

    pub(super) fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 13)?;
        Ok(Self {
            vehicle: UpdatePositionVehicleMsg::decode_fields_with_mask(mask, rd)?,
            back_rotor_wanted: if mask & (1 << 4) != 0 {
                Some(rd.read_float(6)?)
            } else {
                None
            },
            main_rotor_wanted: if mask & (1 << 5) != 0 {
                Some(rd.read_float(6)?)
            } else {
                None
            },
            cyclic_forward_wanted: if mask & (1 << 6) != 0 {
                Some(rd.read_float(6)?)
            } else {
                None
            },
            cyclic_aside_wanted: if mask & (1 << 7) != 0 {
                Some(rd.read_float(6)?)
            } else {
                None
            },
            rotor_dive_wanted: if mask & (1 << 8) != 0 {
                Some(rd.read_float(6)?)
            } else {
                None
            },
            bank_wanted: if mask & (1 << 9) != 0 {
                Some(rd.read_float(6)?)
            } else {
                None
            },
            dive_wanted: if mask & (1 << 10) != 0 {
                Some(rd.read_float(6)?)
            } else {
                None
            },
            pilot_heading: if mask & (1 << 11) != 0 {
                Some(rd.read_float(9)?)
            } else {
                None
            },
            pilot_dive: if mask & (1 << 12) != 0 {
                Some(rd.read_float(6)?)
            } else {
                None
            },
        })
    }
}
