//! Stage 5 `.423` network replication message codecs and stream routing (`0x1417ACDF0`),
//! byte-for-byte aligned with `ENTITY_SPAWN_EXACT_SPEC.md`.

pub use crate::wire_codec::{
    decode_infected_update_state_with_transform, decode_latest_move_pos,
    decode_var_quantity_script_sync, encode_creature_initial_state,
    encode_dayz_player_initial_state, encode_infected_update_state_with_transform,
    encode_var_quantity_script_sync,
};
use crate::wire_codec::{
    ANIMAL_INITIAL_STATE_BYTES, CreatureAgrKind, INFECTED_INITIAL_STATE_BYTES, ParamsReader,
    ParamsWriter, QStreamWriter, WireError, WireReader, encode_ground_create_location,
    pack_float_fmt4, pack_matrix3_fmt12, quat_from_matrix3, read_float, read_presence_mask_u64,
    read_rstring, read_sized_rstring, read_vec3, uleb128_len, write_byte_array, write_f32_array,
    write_float, write_i32_i32_pairs, write_int, write_int_array, write_matrix3, write_network_id,
    write_network_id_array, write_presence_mask_u64, write_rstring, write_rstring_array,
    write_sized_rstring, write_uleb128_u32, write_uleb128_u64, write_uleb128_u64_slice, write_vec3,
    write_zigzag_i32,
};
use std::collections::HashSet;

// Keep numeric constants and diagnostic names in the same table. A known
// ID does not confer authority to send that message to the server.
macro_rules! wire_ids {
    ($lookup:ident, $ty:ty, $($name:ident = $value:literal,)+) => {
        $(pub const $name: $ty = $value;)+
        pub const fn $lookup(id: $ty) -> Option<&'static str> {
            match id {
                $($name => Some(stringify!($name)),)+
                _ => None,
            }
        }
    };
}

mod catalog;
pub use catalog::*;
mod aircraft;
pub use aircraft::*;

pub const MSG_VON_MUTE: u32 = MSG_MUTE_ALL_REQUEST;
/// Compatibility name only. ID 145 cannot assign a VoN peer ID.
pub const MSG_VON_DPID: u32 = MSG_ASK_FOR_CRASH_SERVER;

// ERPC_END is a sentinel, not a callable RPC.
wire_ids!(erpc_name, i32,
    ERPC_PB_START = -1,
    ERPC_PB_END = -2,
    ERPC_PB_SINGLEUSE_START = -3,
    ERPC_PB_SINGLEUSE_END = -4,
    ERPC_SYNC_ITEM_VAR = 0,
    ERPC_SYNC_STAT = 1,
    ERPC_WRITE_NOTE = 2,
    ERPC_WRITE_NOTE_CLIENT = 3,
    ERPC_SYNC_DISPLAY_STATUS = 4,
    ERPC_ON_SET_CAPTIVE = 5,
    ERPC_SYNC_SCENE_OBJECT = 6,
    ERPC_USER_ACTION_PROMPT_SYNCH = 7,
    ERPC_USER_ACTION_MESSAGE = 8,
    ERPC_ITEM_DIAG = 9,
    ERPC_ITEM_REPAIR = 10,
    ERPC_ITEM_DIAG_CLOSE = 11,
    ERPC_SET_OBJECT_POSITION = 12,
    ERPC_PLAYER_SYMPTOM_ON = 13,
    ERPC_PLAYER_SYMPTOM_OFF = 14,
    ERPC_SYMPTOM_PARAM_SYNC = 15,
    ERPC_STAMINA = 16,
    ERPC_DAMAGE_VALUE_SYNC = 17,
    ERPC_DEBUG_MONITOR_FLT = 18,
    ERPC_DEBUG_MONITOR_STR = 19,
    ERPC_USER_ACTION_PROMPT_PROGRESS = 20,
    ERPC_USER_ACTION_PROMPT_CLEAN = 21,
    ERPC_BS_SKINNED_STATE = 22,
    ERPC_TRAP_VICTIM = 23,
    ERPC_TRAP_DISARM = 24,
    ERPC_EXPLODE_EVENT = 25,
    ERPC_TOGGLE_PERSONAL_LIGHT = 26,
    ERPC_CHECK_PULSE = 27,
    ERPC_DEV_RPC_SPAWN_ITEM_ON_GROUND = 28,
    ERPC_DEV_RPC_SPAWN_ITEM_ON_GROUND_PATTERN_GRID = 29,
    ERPC_DEV_RPC_SPAWN_ITEM_ON_CURSOR = 30,
    ERPC_DEV_RPC_SPAWN_ITEM_IN_INVENTORY = 31,
    ERPC_DEV_RPC_SPAWN_ITEM_AS_ATTACHMENT = 32,
    ERPC_DEV_RPC_CLEAR_INV = 33,
    ERPC_DEV_RPC_TELEPORT = 34,
    ERPC_DEV_RPC_SET_PLAYER_DIRECTION = 35,
    ERPC_DEV_RPC_SEND_SERVER_LOG = 36,
    ERPC_DEV_RPC_STATS_DATA = 37,
    ERPC_DEV_RPC_LEVELS_DATA = 38,
    ERPC_DEV_RPC_MODS_DATA = 39,
    ERPC_DEV_RPC_MODS_DATA_DETAILED = 40,
    ERPC_DEV_RPC_MODS_ACTIVATE = 41,
    ERPC_DEV_RPC_MODS_DETAILED = 42,
    ERPC_DEV_RPC_MODS_DEACTIVATE = 43,
    ERPC_DEV_RPC_MODS_LOCK = 44,
    ERPC_DEV_RPC_AGENTS_DATA = 45,
    ERPC_DEV_RPC_STOMACH_DATA = 46,
    ERPC_DEV_RPC_CREATE_SCENE_OBJECT = 47,
    ERPC_DEV_RPC_SCENE_LOAD = 48,
    ERPC_DEV_RPC_HEALTH_DATA = 49,
    ERPC_DEV_STATS_UPDATE = 50,
    ERPC_DEV_LEVELS_UPDATE = 51,
    ERPC_DEV_STOMACH_UPDATE = 52,
    ERPC_DEV_MODS_UPDATE = 53,
    ERPC_DEV_AGENTS_UPDATE = 54,
    ERPC_DEV_HEALTH_UPDATE = 55,
    ERPC_DEV_RPC_PLUGIN_DZCREATURE_DEBUG = 56,
    ERPC_SOFT_SKILLS_SPECIALTY_SYNC = 57,
    ERPC_SOFT_SKILLS_STATS_SYNC = 58,
    ERPC_SOFT_SKILLS_PRINT_DEBUG = 59,
    ERPC_CRAFTING_INVENTORY_INSTANT = 60,
    ERPC_INIT_SET_QUICKBAR = 61,
    ERPC_READ_NOTE = 62,
    ERPC_SYNC_EVENT = 63,
    ERPC_DEV_AGENT_GROW = 64,
    ERPC_SYNC_THERMOMETER = 65,
    ERPC_SEND_NOTIFICATION = 66,
    ERPC_SEND_NOTIFICATION_EXTENDED = 67,
    ERPC_SEND_MAP_MARKERS = 68,
    ERPC_SEND_LIGHTING_SETUP = 69,
    ERPC_USER_SYNC_PERMISSIONS = 70,
    ERPC_WARNING_ITEMDROP = 71,
    ERPC_WARNING_TELEPORT = 72,
    ERPC_DEBUG_INSTABUILD = 73,
    ERPC_SHOCK = 74,
    ERPC_SERVER_RESPAWN_MODE = 75,
    ERPC_SOUND_LOCK_ATTACH = 76,
    ERPC_SOUND_HELICRASH = 77,
    ERPC_SOUND_ARTILLERY = 78,
    ERPC_DEV_RPC_MODS_RESET = 79,
    ERPC_DEV_RPC_STATS_RESET = 80,
    ERPC_DEV_RPC_AGENT_RESET = 81,
    ERPC_DEV_RPC_STAT_SET = 82,
    ERPC_DEV_RPC_HEALTH_SET = 83,
    ERPC_DEV_RPC_HORTICULTURE_UPDATE = 84,
    ERPC_DEV_RPC_HORTICULTURE_SPEED = 85,
    ERPC_DEV_RPC_SERVER_SCRIPT = 86,
    ERPC_DEV_RPC_SERVER_SCRIPT_RESULT = 87,
    ERPC_SOUND_CONTAMINATION = 88,
    ERPC_SOUND_ARTILLERY_SINGLE = 89,
    ERPC_CFG_GAMEPLAY_SYNC = 90,
    ERPC_UNDERGROUND_SYNC = 91,
    ERPC_PLAYERRESTRICTEDAREAS_SYNC = 92,
    ERPC_DEV_RPC_SPAWN_PRESET = 93,
    ERPC_DEV_RPC_SET_TIME = 94,
    ERPC_DEV_TEMP_UPDATE = 95,
    ERPC_DEV_SET_DEV_ITEM = 96,
    ERPC_DEV_REQUEST_UTS_DEBUG = 97,
    ERPC_DEV_UTS_DEBUG_DATA = 98,
    ERPC_DEV_SET_WEATHER = 99,
    ERPC_DEV_SET_SANDSTORM = 100,
    ERPC_DEV_STOP_SANDSTORM = 101,
    ERPC_DEV_SET_SANDSTORM_WEATHER = 102,
    ERPC_DEV_STOP_SANDSTORM_WEATHER = 103,
    ERPC_SET_BILLBOARDS = 104,
    ERPC_PLAYER_STAT = 105,
    ERPC_ITEM_SOUND_PLAY = 106,
    ERPC_ITEM_SOUND_STOP = 107,
    ERPC_CODE_LOCK_REQUEST = 108,
    ERPC_CODE_LOCK_RESPONSE = 109,
    ERPC_CODE_LOCK_UI_ACTION = 110,
    ERPC_BUNKERBROADCAST_CONFIG_SYNC = 111,
    ERPC_END = 112,
);
pub const DAMAGE_VALUE_TYPE_HEALTH: i32 = 1;
pub const DAMAGE_VALUE_TYPE_BLOOD: i32 = 2;
pub const SYNC_EVENT_ENTITY_KILL: i32 = 1;

/// `InteractBuilding(100)` / `Building::doorStates` (`SRV!0x1406BDBF0`) door open/close bytes.
pub const DOOR_STATE_OPEN: u8 = 1;
pub const DOOR_STATE_CLOSED: u8 = 2;
// `SyncJuncture(30)` juncture IDs (`DayZPlayerSyncJunctures` in `scripts.pbo`).
wire_ids!(sync_juncture_name, u32,
    SJ_DAMAGE_HIT = 0,
    SJ_INJURY = 1,
    SJ_ACTION_INTERRUPT = 2,
    SJ_PLAYER_STATES = 3,
    SJ_QUICKBAR_SET_SHORTCUT = 4,
    SJ_INVENTORY = 5,
    SJ_ACTION_ACK_ACCEPT = 6,
    SJ_ACTION_ACK_REJECT = 7,
    SJ_WEAPON_ACTION_ACK_ACCEPT = 8,
    SJ_WEAPON_ACTION_ACK_REJECT = 9,
    SJ_WEAPON_SET_JAMMING_CHANCE = 10,
    SJ_UNCONSCIOUSNESS = 11,
    SJ_DEATH = 12,
    SJ_PLAYER_FB_MODIFIER = 13,
    SJ_PLAYER_ADD_MODIFIER = 14,
    SJ_KURU_REQUEST = 15,
    SJ_GESTURE_REQUEST = 16,
    SJ_INVENTORY_REPAIR = 17,
    SJ_WEAPON_LIFT = 18,
    SJ_WEAPON_RAISE_COMPLETED = 19,
    SJ_DELETE_ITEM = 20,
    SJ_BROKEN_LEGS = 21,
    SJ_SHOCK = 22,
    SJ_STAMINA = 23,
    SJ_STAMINA_MISC = 24,
    SJ_ADS_RESET = 25,
    SJ_INVENTORY_FAILURE = 26,
);

// `ScriptInputUserData` leading `INPUT_UDT_*` tags (`3_Game/tools/Component/_constants.c`).
wire_ids!(input_udt_name, i32,
    INPUT_UDT_STANDARD_ACTION_START = 1,
    INPUT_UDT_STANDARD_ACTION_END_REQUEST = 2,
    INPUT_UDT_STANDARD_ACTION_INPUT_END = 3,
    INPUT_UDT_QUICKABARSHORTCUT = 4,
    INPUT_UDT_MELEE_TARGET = 5,
    INPUT_UDT_WEAPON_ACTION = 6,
    INPUT_UDT_ITEM_MANIPULATION = 7,
    INPUT_UDT_INVENTORY = 8,
    INPUT_UDT_ADVANCED_PLACEMENT = 9,
    INPUT_UDT_WEAPON_REMOTE_EVENT = 10,
    INPUT_UDT_USER_MUTE_XBOX = 11,
    INPUT_UDT_HAND_REMOTE_EVENT = 12,
    INPUT_UDT_WEAPON_LIFT_EVENT = 13,
    INPUT_UDT_RESET_ADS = 14,
    INPUT_UDT_GESTURE = 15,
    INPUT_UDT_INVENTORY_CHECK = 16,
    INPUT_UDT_UNDERGROUND_SYNC = 17,
);
#[deprecated(note = "Renamed in retail 1.30 to INPUT_UDT_USER_MUTE_XBOX")]
pub const INPUT_UDT_WEAPON_REMOTE_SYNC: i32 = INPUT_UDT_USER_MUTE_XBOX;
/// `WeaponManager` action IDs (`4_World/Classes/UserActionsComponent/_constants.c`).
pub const AT_WPN_ATTACH_MAGAZINE: i32 = 1501;
pub const AT_WPN_SWAP_MAGAZINE: i32 = 1502;
pub const AT_WPN_DETACH_MAGAZINE: i32 = 1503;
pub const AT_WPN_LOAD_BULLET: i32 = 1504;
pub const AT_WPN_UNJAM: i32 = 1505;
pub const AT_WPN_EJECT_BULLET: i32 = 1506;
pub const AT_WPN_LOAD_MULTI_BULLETS_START: i32 = 1507;
pub const AT_WPN_LOAD_MULTI_BULLETS_END: i32 = 1508;
pub const AT_WPN_SET_NEXT_MUZZLE_MODE: i32 = 1509;

/// Reliable batch MTU flush cap (`SRV [0x141655430]`, `CLI 0x1417468C0`).
pub const RELIABLE_COALESCE_MTU_BYTES: usize = 1300;
/// Unreliable batch MTU flush cap (`SRV [0x141655434]`).
pub const UNRELIABLE_COALESCE_MTU_BYTES: usize = 256;
/// Single-message size threshold above which `0x140868FE0` promotes to reliable (`1400 - 52`).
pub const OVERSIZE_RELIABLE_PROMOTE_BYTES: usize = 1348;

/// Default `Human::initialState` (`Man(-1)`, optional bit 17) bitstream size in bytes (`1352` bits for `player_main.agr`).
pub const DEFAULT_DAYZ_PLAYER_INITIAL_STATE_BYTES: usize = 169;
/// Default `DayZPlayer::inputForRemotes` (`UpdateDayZPlayer(53)`, bit 1) block size in bytes (`48`B).
pub const DEFAULT_PLAYER_INPUT_FOR_REMOTES_BYTES: usize = 48;
/// Default `DayZCreature::initialState` (`DayZCreature(-1)`, bit 17) size for `infected.agr` (`68` bytes).
pub const DEFAULT_INFECTED_INITIAL_STATE_BYTES: usize = INFECTED_INITIAL_STATE_BYTES;
/// Default `DayZCreature::initialState` (`DayZCreature(-1)`, bit 17) size for Stage 8 animal graphs (`74` bytes).
pub const DEFAULT_ANIMAL_INITIAL_STATE_BYTES: usize = ANIMAL_INITIAL_STATE_BYTES;
/// Verified retail `VoNRanges` voice levels (`0` whisper, `1` normal, `2` yell; ranges `3/5/8` m).
pub const VOICE_LEVEL_WHISPER: u32 = 0;
pub const VOICE_LEVEL_NORMAL: u32 = 1;
pub const VOICE_LEVEL_YELL: u32 = 2;
pub const VON_INPUT_RANGE_DEFAULTS: [f32; 3] = [3.0, 5.0, 8.0];

/// Stream routing flags matching `int32 stream_flag[153]` at `0x1417ACDF0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum StreamRoute {
    ControlGuaranteed = -2,
    ObjectGuaranteed = -1,
    Update0 = 0,
    UpdatePosition1 = 1,
    SecondaryUpdate2 = 2,
    Volatile3 = 3,
    Backtracking5 = 5,
}

impl StreamRoute {
    pub const fn is_guaranteed(self) -> bool {
        matches!(self, Self::ControlGuaranteed | Self::ObjectGuaranteed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskForHiveUpdateMsg {
    pub update_type: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskForHiveUpdateResponseMsg {
    pub bin_data: Vec<u8>,
}

/// `SelectPlayer(21)` (`id` is `(wire=3, comp=1)` `ULEB128(u64)`, 0 mask bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectPlayerMsg {
    pub id: u64,
}

/// `DeleteObject(32)` (`id` is `(wire=3, comp=1)` `ULEB128(u64)`, 0 mask bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteObjectMsg {
    pub id: u64,
}

/// `NetworkMovementMessage(31)`: single byte array (`(wire=7, comp=0)`, 0 mask bytes).
///
/// DayZ `1.30.164423` carries an MSB-first bitstream inside `data`:
/// - `APPROVAL (kind = 0)`: 2-bit kind `0`, 32-bit `ack_input_ts`, 64-bit `object_id`, 32-bit `move_ts` (`130` bits -> `17` bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkMovementMsg {
    pub data: Vec<u8>,
}

impl NetworkMovementMsg {
    /// Encode a `NetworkMovementMessage(31)` `APPROVAL` (`kind = 0`, 17 bytes).
    pub fn approval(object_id: u64, ack_input_ts: u32, move_ts: u32) -> Self {
        let mut out = vec![0u8; 17];
        // kind = 0 (APPROVAL) occupies bits 7..6 of out[0]; remaining 16 bytes start at bit offset 2.
        let mut raw = [0u8; 16];
        raw[0..4].copy_from_slice(&ack_input_ts.to_le_bytes());
        raw[4..12].copy_from_slice(&object_id.to_le_bytes());
        raw[12..16].copy_from_slice(&move_ts.to_le_bytes());
        for (i, &b) in raw.iter().enumerate() {
            out[i] |= b >> 2;
            out[i + 1] = b << 6;
        }
        Self { data: out }
    }

    /// Decode `(kind, ack_input_ts, object_id, move_ts)` from a `>= 17`-byte payload.
    pub fn decode_approval(&self) -> Option<(u8, u32, u64, u32)> {
        if self.data.len() < 17 {
            return None;
        }
        let kind = self.data[0] >> 6;
        let mut raw = [0u8; 16];
        for i in 0..16 {
            raw[i] = (self.data[i] << 2) | (self.data[i + 1] >> 6);
        }
        let ack_input_ts = u32::from_le_bytes(raw[0..4].try_into().ok()?);
        let object_id = u64::from_le_bytes(raw[4..12].try_into().ok()?);
        let move_ts = u32::from_le_bytes(raw[12..16].try_into().ok()?);
        Some((kind, ack_input_ts, object_id, move_ts))
    }
}

/// `CreateVehicle(35)` (`Vehicle`, `op = -1`): 1 mandatory (`objectId`) + 16 optional (`bit 0..15`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateVehicleMsg {
    pub object_id: u64,
    /// bit 0: `(0, 0)`
    pub is_static_creation: Option<bool>,
    /// bit 1: `(0, 0)`
    pub is_destroyed: Option<bool>,
    /// bit 2: `(0, 0)`
    pub is_custom_primary: Option<bool>,
    /// bit 3: `(5, 0)`
    pub creation_shape: Option<String>,
    /// bit 4: `(9, 0)`
    pub creation_position: Option<[f32; 3]>,
    /// bit 5: `(10, 12)`
    pub creation_orientation: Option<[f32; 9]>,
    /// bit 6: `(4, 0)`
    pub creation_scale: Option<f32>,
    /// bit 7: `(2, 1)` (`0..=7`)
    pub list: Option<u32>,
    /// bit 8: `(2, 1)`
    pub last_list: Option<u32>,
    /// bit 9: `(0, 0)`
    pub simulation_is_disabled: Option<bool>,
    /// bit 10: `(2, 1)`
    pub move_out_state: Option<u32>,
    /// bit 11: `(5, 2)`
    pub entity_type: Option<String>,
    /// bit 12: `(5, 0)`
    pub shape: Option<String>,
    /// bit 13: `(7, 0)`
    pub create_location: Option<Vec<u8>>,
    /// bit 14: `(14, 0)`
    pub animations: Option<Vec<f32>>,
    /// bit 15: `(4, 0)`
    pub scale: Option<f32>,
}

impl CreateVehicleMsg {
    #[inline]
    fn opt_mask(&self) -> u64 {
        u64::from(self.is_static_creation.is_some())
            | (u64::from(self.is_destroyed.is_some()) << 1)
            | (u64::from(self.is_custom_primary.is_some()) << 2)
            | (u64::from(self.creation_shape.is_some()) << 3)
            | (u64::from(self.creation_position.is_some()) << 4)
            | (u64::from(self.creation_orientation.is_some()) << 5)
            | (u64::from(self.creation_scale.is_some()) << 6)
            | (u64::from(self.list.is_some()) << 7)
            | (u64::from(self.last_list.is_some()) << 8)
            | (u64::from(self.simulation_is_disabled.is_some()) << 9)
            | (u64::from(self.move_out_state.is_some()) << 10)
            | (u64::from(self.entity_type.is_some()) << 11)
            | (u64::from(self.shape.is_some()) << 12)
            | (u64::from(self.create_location.is_some()) << 13)
            | (u64::from(self.animations.is_some()) << 14)
            | (u64::from(self.scale.is_some()) << 15)
    }

    fn encode_fields_after_mask(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_uleb128_u64(buf, self.object_id);
        if let Some(v) = self.is_static_creation {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.is_destroyed {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.is_custom_primary {
            buf.push(u8::from(v));
        }
        if let Some(ref v) = self.creation_shape {
            write_rstring(buf, v, 0)?;
        }
        if let Some(v) = self.creation_position {
            write_vec3(buf, v, 0)?;
        }
        if let Some(v) = self.creation_orientation {
            write_matrix3(buf, v, 12)?;
        }
        if let Some(v) = self.creation_scale {
            write_float(buf, v, 0)?;
        }
        if let Some(v) = self.list {
            write_uleb128_u32(buf, v);
        }
        if let Some(v) = self.last_list {
            write_uleb128_u32(buf, v);
        }
        if let Some(v) = self.simulation_is_disabled {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.move_out_state {
            write_uleb128_u32(buf, v);
        }
        if let Some(ref v) = self.entity_type {
            write_rstring(buf, v, 2)?;
        }
        if let Some(ref v) = self.shape {
            write_rstring(buf, v, 0)?;
        }
        if let Some(ref v) = self.create_location {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.animations {
            write_f32_array(buf, v, 0)?;
        }
        if let Some(v) = self.scale {
            write_float(buf, v, 0)?;
        }
        Ok(())
    }

    fn decode_fields_with_mask(mask: u64, rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let object_id = rd.read_uleb128_u64()?;
        Ok(Self {
            object_id,
            is_static_creation: if (mask & (1 << 0)) != 0 { Some(rd.read_bool()?) } else { None },
            is_destroyed: if (mask & (1 << 1)) != 0 { Some(rd.read_bool()?) } else { None },
            is_custom_primary: if (mask & (1 << 2)) != 0 { Some(rd.read_bool()?) } else { None },
            creation_shape: if (mask & (1 << 3)) != 0 { Some(read_rstring(rd, 0)?) } else { None },
            creation_position: if (mask & (1 << 4)) != 0 { Some(read_vec3(rd, 0)?) } else { None },
            creation_orientation: if (mask & (1 << 5)) != 0 { Some(rd.read_matrix3(12)?) } else { None },
            creation_scale: if (mask & (1 << 6)) != 0 { Some(read_float(rd, 0)?) } else { None },
            list: if (mask & (1 << 7)) != 0 { Some(rd.read_uleb128_u32()?) } else { None },
            last_list: if (mask & (1 << 8)) != 0 { Some(rd.read_uleb128_u32()?) } else { None },
            simulation_is_disabled: if (mask & (1 << 9)) != 0 { Some(rd.read_bool()?) } else { None },
            move_out_state: if (mask & (1 << 10)) != 0 { Some(rd.read_uleb128_u32()?) } else { None },
            entity_type: if (mask & (1 << 11)) != 0 { Some(read_rstring(rd, 2)?) } else { None },
            shape: if (mask & (1 << 12)) != 0 { Some(read_rstring(rd, 0)?) } else { None },
            create_location: if (mask & (1 << 13)) != 0 { Some(rd.read_byte_array()?) } else { None },
            animations: if (mask & (1 << 14)) != 0 { Some(rd.read_f32_array(0)?) } else { None },
            scale: if (mask & (1 << 15)) != 0 { Some(read_float(rd, 0)?) } else { None },
        })
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 16);
        self.encode_fields_after_mask(buf)
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 16)?;
        Self::decode_fields_with_mask(mask, rd)
    }
}

/// `CreateDayZPlayer(52)` (`DayZPlayer`, `op = -1`): 1 mandatory (`objectId`) + 21 optional (`bit 0..20`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateDayZPlayerMsg {
    /// Fields `0..16` (objectId + optional bits `0..15`).
    pub vehicle: CreateVehicleMsg,
    /// bit 16 (`EntityAI(-1)`): `(7, 0)`
    pub script_synchronization: Option<Vec<u8>>,
    /// bit 17 (`Man(-1)`): `(7, 0)`
    pub initial_state: Option<Vec<u8>>,
    /// bit 18 (`Person(-1)`): `(5, 0)`
    pub full_name: Option<String>,
    /// bit 19 (`Person(-1)`): `(5, 0)`
    pub face: Option<String>,
    /// bit 20 (`Person(-1)`): `(2, 2)` ZigZag32 `ULEB128`
    pub fsm_state_id: Option<i32>,
}

impl CreateDayZPlayerMsg {
    /// Build the `.423`-verified minimal valid `CreateDayZPlayer(52)` payload (`[0xB0, 0xF1, 0x08]`
    /// optional bitmask for `{bit 4, bit 5, bit 7, bit 11, bit 12, bit 13, bit 17}` including
    /// `GROUND` `createLocation` and 512-byte zeroed `initialState`).
    pub fn minimal_spawn(
        object_id: u64,
        position: [f32; 3],
        orientation: [f32; 9],
        entity_type: impl Into<String>,
    ) -> Self {
        let quat = quat_from_matrix3(&orientation);
        Self {
            vehicle: CreateVehicleMsg {
                object_id,
                creation_position: Some(position),
                creation_orientation: Some(orientation),
                list: Some(0),
                entity_type: Some(entity_type.into()),
                shape: Some(String::new()),
                create_location: Some(encode_ground_create_location(position, quat)),
                ..Default::default()
            },
            initial_state: Some(encode_dayz_player_initial_state(position, quat)),
            ..Default::default()
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | (u64::from(self.script_synchronization.is_some()) << 16)
            | (u64::from(self.initial_state.is_some()) << 17)
            | (u64::from(self.full_name.is_some()) << 18)
            | (u64::from(self.face.is_some()) << 19)
            | (u64::from(self.fsm_state_id.is_some()) << 20)
    }

    /// Compute the 21-bit optional presence bitmask bytes (`[0xB0, 0xF1, 0x08]` for minimal spawn).
    pub fn presence_mask_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(3);
        write_presence_mask_u64(&mut out, self.opt_mask(), 21);
        out
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 21);

        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(ref v) = self.script_synchronization {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.initial_state {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.full_name {
            write_rstring(buf, v, 0)?;
        }
        if let Some(ref v) = self.face {
            write_rstring(buf, v, 0)?;
        }
        if let Some(v) = self.fsm_state_id {
            write_zigzag_i32(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 21)?;
        let vehicle = CreateVehicleMsg::decode_fields_with_mask(mask & 0xFFFF, rd)?;
        Ok(Self {
            vehicle,
            script_synchronization: if (mask & (1 << 16)) != 0 { Some(rd.read_byte_array()?) } else { None },
            initial_state: if (mask & (1 << 17)) != 0 { Some(rd.read_byte_array()?) } else { None },
            full_name: if (mask & (1 << 18)) != 0 { Some(read_rstring(rd, 0)?) } else { None },
            face: if (mask & (1 << 19)) != 0 { Some(read_rstring(rd, 0)?) } else { None },
            fsm_state_id: if (mask & (1 << 20)) != 0 { Some(rd.read_zigzag_i32()?) } else { None },
        })
    }
}

/// `UpdateVehicle(36)` (`Vehicle`, `op = 0`): 1 mandatory (`objectId`) + 9 optional (`bit 0..8`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateVehicleMsg {
    pub object_id: u64,
    /// bit 0: `(0, 0)`
    pub is_destroyed: Option<bool>,
    /// bit 1: `(2, 0)`
    pub global_health_level: Option<i32>,
    /// bit 2: `(34, 0)`
    pub zone_health_levels: Option<Vec<(i32, i32)>>,
    /// bit 3: `(21, 0)`
    pub entity_hier_parent: Option<u64>,
    /// bit 4: `(2, 0)`
    pub entity_hier_pivot: Option<i32>,
    /// bit 5: `(0, 0)`
    pub entity_hier_position_only: Option<bool>,
    /// bit 6: `(0, 0)`
    pub simulation_is_disabled: Option<bool>,
    /// bit 7: `(0, 0)`
    pub simulation_can_be_disabled: Option<bool>,
    /// bit 8: `(14, 0)`
    pub animations: Option<Vec<f32>>,
}

impl UpdateVehicleMsg {
    /// Construct an `UpdateVehicle(36)` payload replicating entity destruction, global health
    /// level (`0..=4`), and optional zone health levels (`AutoArray<Pair<i32, i32>>`).
    pub fn health_update(
        object_id: u64,
        is_destroyed: bool,
        global_health_level: i32,
        zone_health_levels: Option<Vec<(i32, i32)>>,
    ) -> Self {
        Self {
            object_id,
            is_destroyed: Some(is_destroyed),
            global_health_level: Some(global_health_level),
            zone_health_levels,
            ..Default::default()
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        u64::from(self.is_destroyed.is_some())
            | (u64::from(self.global_health_level.is_some()) << 1)
            | (u64::from(self.zone_health_levels.is_some()) << 2)
            | (u64::from(self.entity_hier_parent.is_some()) << 3)
            | (u64::from(self.entity_hier_pivot.is_some()) << 4)
            | (u64::from(self.entity_hier_position_only.is_some()) << 5)
            | (u64::from(self.simulation_is_disabled.is_some()) << 6)
            | (u64::from(self.simulation_can_be_disabled.is_some()) << 7)
            | (u64::from(self.animations.is_some()) << 8)
    }

    #[inline]
    fn encode_fields_with_mask(&self, mask: u64, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let vmask = mask & 0x1FF;
        if vmask == 0 {
            write_uleb128_u64(buf, self.object_id);
            return Ok(());
        }
        if vmask == 0x03
            && let (Some(destroyed), Some(hl)) = (self.is_destroyed, self.global_health_level)
        {
            let mut pkt = [0u8; 16];
            let oid_len = write_uleb128_u64_slice(&mut pkt, self.object_id);
            pkt[oid_len] = u8::from(destroyed);
            pkt[oid_len + 1..oid_len + 5].copy_from_slice(&hl.to_le_bytes());
            buf.extend_from_slice(&pkt[..oid_len + 5]);
            return Ok(());
        }
        write_uleb128_u64(buf, self.object_id);
        if let Some(v) = self.is_destroyed {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.global_health_level {
            write_int(buf, v, 0)?;
        }
        if let Some(ref v) = self.zone_health_levels {
            write_i32_i32_pairs(buf, v);
        }
        if let Some(v) = self.entity_hier_parent {
            write_network_id(buf, v, 0)?;
        }
        if let Some(v) = self.entity_hier_pivot {
            write_int(buf, v, 0)?;
        }
        if let Some(v) = self.entity_hier_position_only {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.simulation_is_disabled {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.simulation_can_be_disabled {
            buf.push(u8::from(v));
        }
        if let Some(ref v) = self.animations {
            write_f32_array(buf, v, 0)?;
        }
        Ok(())
    }

    #[inline]
    fn encode_fields_after_mask(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        self.encode_fields_with_mask(self.opt_mask(), buf)
    }

    fn decode_fields_with_mask(mask: u64, rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let object_id = rd.read_uleb128_u64()?;
        Ok(Self {
            object_id,
            is_destroyed: if (mask & (1 << 0)) != 0 { Some(rd.read_bool()?) } else { None },
            global_health_level: if (mask & (1 << 1)) != 0 { Some(rd.read_int(0)?) } else { None },
            zone_health_levels: if (mask & (1 << 2)) != 0 { Some(rd.read_i32_i32_pairs()?) } else { None },
            entity_hier_parent: if (mask & (1 << 3)) != 0 { Some(rd.read_network_id(0)?) } else { None },
            entity_hier_pivot: if (mask & (1 << 4)) != 0 { Some(rd.read_int(0)?) } else { None },
            entity_hier_position_only: if (mask & (1 << 5)) != 0 { Some(rd.read_bool()?) } else { None },
            simulation_is_disabled: if (mask & (1 << 6)) != 0 { Some(rd.read_bool()?) } else { None },
            simulation_can_be_disabled: if (mask & (1 << 7)) != 0 { Some(rd.read_bool()?) } else { None },
            animations: if (mask & (1 << 8)) != 0 { Some(rd.read_f32_array(0)?) } else { None },
        })
    }

    #[inline]
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.opt_mask();
        if mask == 0x03
            && let (Some(destroyed), Some(hl)) = (self.is_destroyed, self.global_health_level)
        {
            let mut pkt = [0u8; 18];
            pkt[0] = 0x03;
            let oid_len = write_uleb128_u64_slice(&mut pkt[1..], self.object_id);
            let p = 1 + oid_len;
            pkt[p] = u8::from(destroyed);
            pkt[p + 1..p + 5].copy_from_slice(&hl.to_le_bytes());
            buf.extend_from_slice(&pkt[..p + 5]);
            return Ok(());
        }
        write_presence_mask_u64(buf, mask, 9);
        self.encode_fields_with_mask(mask, buf)
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 9)?;
        Self::decode_fields_with_mask(mask, rd)
    }
}

/// `CreateDayZCreature(55)` (`DayZCreature`, `op = -1`, `StreamRoute = -1`):
/// 1 mandatory (`objectId`) + 17 optional (`bit 0..16`, 3-byte presence mask) + mandatory `initialState` (`comp = 0`).
///
/// Shares bits `0..15` with [`CreateVehicleMsg`], followed by `scriptSynchronization` (`bit 16`)
/// and unconditional `initialState` (no presence bit in retail `DayZ_x64.exe!0x140B6E688`), which
/// MUST be non-empty `.agr`-aligned bytes for `.423` safety.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateDayZCreatureMsg {
    /// Fields `0..16` (`objectId` + optional bits `0..15`).
    pub vehicle: CreateVehicleMsg,
    /// bit 16 (`EntityAI(-1)`): `(7, 0)`
    pub script_synchronization: Option<Vec<u8>>,
    /// Mandatory (`DayZCreature(-1)`, `comp = 0`): `(7, 0)` (no presence bit)
    pub initial_state: Option<Vec<u8>>,
}

impl CreateDayZCreatureMsg {
    /// Build a `.423`-safe minimal `CreateDayZCreature(55)` spawn payload with valid
    /// `creationPosition`, `creationOrientation`, `entity_type`, `GROUND` `createLocation`,
    /// `simulationIsDisabled = false`, `scale = 1.0`, and matching species `.agr` `initialState`.
    pub fn minimal_spawn(
        object_id: u64,
        agr_kind: CreatureAgrKind,
        position: [f32; 3],
        orientation: [f32; 9],
        entity_type: impl Into<String>,
    ) -> Self {
        let quat = quat_from_matrix3(&orientation);
        Self {
            vehicle: CreateVehicleMsg {
                object_id,
                creation_position: Some(position),
                creation_orientation: Some(orientation),
                list: Some(0),
                simulation_is_disabled: Some(false),
                entity_type: Some(entity_type.into()),
                create_location: Some(encode_ground_create_location(position, quat)),
                scale: Some(1.0),
                ..Default::default()
            },
            initial_state: Some(encode_creature_initial_state(agr_kind, position, quat)),
            ..Default::default()
        }
    }

    /// Returns `true` iff `initial_state` is present and non-empty (guarding against the `0x140B715F4` NULL deref).
    #[inline]
    pub fn has_safe_initial_state(&self) -> bool {
        self.initial_state.as_ref().is_some_and(|b| !b.is_empty())
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | (u64::from(self.script_synchronization.is_some()) << 16)
    }

    /// Compute the 3-byte (`17`-bit) optional presence bitmask bytes.
    pub fn presence_mask_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(3);
        write_presence_mask_u64(&mut out, self.opt_mask(), 17);
        out
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 17);
        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(ref v) = self.script_synchronization {
            write_byte_array(buf, v);
        }
        write_byte_array(buf, self.initial_state.as_deref().unwrap_or(&[]));
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 17)?;
        let vehicle = CreateVehicleMsg::decode_fields_with_mask(mask & 0xFFFF, rd)?;
        Ok(Self {
            vehicle,
            script_synchronization: if (mask & (1 << 16)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
            initial_state: Some(rd.read_byte_array()?),
        })
    }
}

/// `CreatePawn(48)`: `1` mandatory (`objectId`) + `18` optional bits (bits `0..15` Vehicle,
/// bit `16` `scriptSynchronization`, bit `17` `initialState`).
pub type CreatePawnMsg = CreateTransportMsg;

/// `UpdatePositionPawnIncremental(49)`: `1` mandatory (`objectId`) + `1` optional bit (`0`: `updateState`).
pub type UpdatePositionPawnIncrementalMsg = UpdatePositionTransportIncrementalMsg;

/// `CreateShot(39)` (`op = -1`, `StreamRoute = -1`): `1` mandatory (`objectId`) + `6` optional bits (`1`B mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateShotMsg {
    pub object_id: u64,
    /// bit 0 (`(5, 2)`): `type`
    pub ammo_type: Option<String>,
    /// bit 1 (`(21, 0)`): `parent`
    pub parent: Option<u64>,
    /// bit 2 (`(4, 0)`): `timeToLive`
    pub time_to_live: Option<f32>,
    /// bit 3 (`(9, 0)`): `createPos`
    pub create_pos: Option<[f32; 3]>,
    /// bit 4 (`(9, 0)`): `createSpeed`
    pub create_speed: Option<[f32; 3]>,
    /// bit 5 (`(10, 12)`): `createOrient`
    pub create_orient: Option<[f32; 9]>,
}

impl CreateShotMsg {
    #[inline]
    fn opt_mask(&self) -> u64 {
        u64::from(self.ammo_type.is_some())
            | (u64::from(self.parent.is_some()) << 1)
            | (u64::from(self.time_to_live.is_some()) << 2)
            | (u64::from(self.create_pos.is_some()) << 3)
            | (u64::from(self.create_speed.is_some()) << 4)
            | (u64::from(self.create_orient.is_some()) << 5)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 6);
        write_uleb128_u64(buf, self.object_id);
        if let Some(ref v) = self.ammo_type {
            write_rstring(buf, v, 2)?;
        }
        if let Some(v) = self.parent {
            write_network_id(buf, v, 0)?;
        }
        if let Some(v) = self.time_to_live {
            write_float(buf, v, 0)?;
        }
        if let Some(v) = self.create_pos {
            write_vec3(buf, v, 0)?;
        }
        if let Some(v) = self.create_speed {
            write_vec3(buf, v, 0)?;
        }
        if let Some(v) = self.create_orient {
            write_matrix3(buf, v, 12)?;
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 6)?;
        let object_id = rd.read_uleb128_u64()?;
        Ok(Self {
            object_id,
            ammo_type: if (mask & (1 << 0)) != 0 {
                Some(read_rstring(rd, 2)?)
            } else {
                None
            },
            parent: if (mask & (1 << 1)) != 0 {
                Some(rd.read_network_id(0)?)
            } else {
                None
            },
            time_to_live: if (mask & (1 << 2)) != 0 {
                Some(read_float(rd, 0)?)
            } else {
                None
            },
            create_pos: if (mask & (1 << 3)) != 0 {
                Some(read_vec3(rd, 0)?)
            } else {
                None
            },
            create_speed: if (mask & (1 << 4)) != 0 {
                Some(read_vec3(rd, 0)?)
            } else {
                None
            },
            create_orient: if (mask & (1 << 5)) != 0 {
                Some(rd.read_matrix3(12)?)
            } else {
                None
            },
        })
    }
}

/// `UpdateShot(40)` (`op = 0`, `StreamRoute = 0`): `1` mandatory (`objectId`) + `9` optional (`2`B mask).
pub type UpdateShotMsg = UpdateVehicleMsg;

struct EntityAiUpdateFieldsRef<'a> {
    pilot_light: Option<bool>,
    collision_light: Option<bool>,
    is_pending_deletion: Option<bool>,
    inventory_lock_data: Option<i32>,
    inventory_script_lock_count: Option<i32>,
    attachment_locks: Option<&'a [i32]>,
    textures: Option<&'a [String]>,
    materials: Option<&'a [String]>,
}

struct EntityAiUpdateFieldsDecoded {
    pilot_light: Option<bool>,
    collision_light: Option<bool>,
    is_pending_deletion: Option<bool>,
    inventory_lock_data: Option<i32>,
    inventory_script_lock_count: Option<i32>,
    attachment_locks: Option<Vec<i32>>,
    textures: Option<Vec<String>>,
    materials: Option<Vec<String>>,
}

#[inline]
fn entity_ai_update_mask(fields: &EntityAiUpdateFieldsRef<'_>) -> u64 {
    (u64::from(fields.pilot_light.is_some()) << 9)
        | (u64::from(fields.collision_light.is_some()) << 10)
        | (u64::from(fields.is_pending_deletion.is_some()) << 11)
        | (u64::from(fields.inventory_lock_data.is_some()) << 12)
        | (u64::from(fields.inventory_script_lock_count.is_some()) << 13)
        | (u64::from(fields.attachment_locks.is_some()) << 14)
        | (u64::from(fields.textures.is_some()) << 15)
        | (u64::from(fields.materials.is_some()) << 16)
}

fn encode_entity_ai_update_fields(
    fields: &EntityAiUpdateFieldsRef<'_>,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    if let Some(v) = fields.pilot_light {
        buf.push(u8::from(v));
    }
    if let Some(v) = fields.collision_light {
        buf.push(u8::from(v));
    }
    if let Some(v) = fields.is_pending_deletion {
        buf.push(u8::from(v));
    }
    if let Some(v) = fields.inventory_lock_data {
        write_int(buf, v, 0)?;
    }
    if let Some(v) = fields.inventory_script_lock_count {
        write_int(buf, v, 0)?;
    }
    if let Some(v) = fields.attachment_locks {
        write_int_array(buf, v, 0)?;
    }
    if let Some(v) = fields.textures {
        write_rstring_array(buf, v, 0)?;
    }
    if let Some(v) = fields.materials {
        write_rstring_array(buf, v, 0)?;
    }
    Ok(())
}

fn decode_entity_ai_update_fields(
    mask: u64,
    rd: &mut WireReader<'_>,
) -> Result<EntityAiUpdateFieldsDecoded, WireError> {
    Ok(EntityAiUpdateFieldsDecoded {
        pilot_light: if (mask & (1 << 9)) != 0 { Some(rd.read_bool()?) } else { None },
        collision_light: if (mask & (1 << 10)) != 0 { Some(rd.read_bool()?) } else { None },
        is_pending_deletion: if (mask & (1 << 11)) != 0 { Some(rd.read_bool()?) } else { None },
        inventory_lock_data: if (mask & (1 << 12)) != 0 { Some(rd.read_int(0)?) } else { None },
        inventory_script_lock_count: if (mask & (1 << 13)) != 0 {
            Some(rd.read_int(0)?)
        } else {
            None
        },
        attachment_locks: if (mask & (1 << 14)) != 0 {
            Some(rd.read_int_array(0)?)
        } else {
            None
        },
        textures: if (mask & (1 << 15)) != 0 {
            Some(rd.read_rstring_array(0)?)
        } else {
            None
        },
        materials: if (mask & (1 << 16)) != 0 {
            Some(rd.read_rstring_array(0)?)
        } else {
            None
        },
    })
}

/// `CreateTransport(59)`, `CreateCar(62)`, and `CreateBoat(64)` (`CreatePawn_v5` wire layout):
/// 1 mandatory (`objectId`) + 18 optional bits (`Vehicle(0..15)`, `EntityAI::scriptSynchronization` bit 16,
/// `Pawn::initialState` bit 17).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateTransportMsg {
    /// `objectId` + optional `Object(-1)` / `Vehicle(-1)` bits `0..15`.
    pub vehicle: CreateVehicleMsg,
    /// bit 16 (`EntityAI(-1)`): `scriptSynchronization` (`AutoArray<u8>`)
    pub script_synchronization: Option<Vec<u8>>,
    /// bit 17 (`Pawn(-1)`): `initialState` (`AutoArray<u8>`)
    pub initial_state: Option<Vec<u8>>,
}

impl CreateTransportMsg {
    /// Construct from a populated [`CreateVehicleMsg`].
    pub fn from_vehicle(vehicle: CreateVehicleMsg) -> Self {
        Self {
            vehicle,
            script_synchronization: None,
            initial_state: None,
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | (u64::from(self.script_synchronization.is_some()) << 16)
            | (u64::from(self.initial_state.is_some()) << 17)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 18);
        self.encode_fields_after_mask(buf)
    }

    fn encode_fields_after_mask(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(ref v) = self.script_synchronization {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.initial_state {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        Self::decode_fields_with_mask(mask, rd)
    }

    fn decode_fields_with_mask(mask: u64, rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let vehicle = CreateVehicleMsg::decode_fields_with_mask(mask & 0xFFFF, rd)?;
        Ok(Self {
            vehicle,
            script_synchronization: if (mask & (1 << 16)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
            initial_state: if (mask & (1 << 17)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
        })
    }
}

/// `UpdateTransport(60)` and `UpdateCar(63)` (`UpdateTransport_v5` wire layout):
/// 1 mandatory (`objectId`) + 18 optional bits (`Vehicle(0..8)`, `EntityAI(9..16)`, `crew` bit 17 `RefArray`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateTransportMsg {
    /// `objectId` + optional `Object(0)` / `Vehicle(0)` bits `0..8`.
    pub vehicle: UpdateVehicleMsg,
    /// bit 9 (`EntityAI(0)`): `(0, 0)`
    pub pilot_light: Option<bool>,
    /// bit 10 (`EntityAI(0)`): `(0, 0)`
    pub collision_light: Option<bool>,
    /// bit 11 (`EntityAI(0)`): `(0, 0)`
    pub is_pending_deletion: Option<bool>,
    /// bit 12 (`EntityAI(0)`): `(2, 0)`
    pub inventory_lock_data: Option<i32>,
    /// bit 13 (`EntityAI(0)`): `(2, 0)`
    pub inventory_script_lock_count: Option<i32>,
    /// bit 14 (`EntityAI(0)`): `(13, 0)` `AutoArray<i32>`
    pub attachment_locks: Option<Vec<i32>>,
    /// bit 15 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub textures: Option<Vec<String>>,
    /// bit 16 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub materials: Option<Vec<String>>,
    /// bit 17 (`Transport(0)`): `(22, 0)` `crew` (`RefArray<NetworkId>`, seat order; `0` = empty seat).
    pub crew: Option<Vec<u64>>,
}

impl UpdateTransportMsg {
    /// Build an `UpdateCar(63)` / `UpdateTransport(60)` updating seat occupant network IDs.
    pub fn crew_update(object_id: u64, crew: Vec<u64>) -> Self {
        Self {
            vehicle: UpdateVehicleMsg {
                object_id,
                ..Default::default()
            },
            crew: Some(crew),
            ..Default::default()
        }
    }

    /// Build an `UpdateCar(63)` / `UpdateTransport(60)` toggling vehicle headlights (`pilotLight`, bit 9).
    pub fn lights_update(object_id: u64, headlights_on: bool) -> Self {
        Self {
            vehicle: UpdateVehicleMsg {
                object_id,
                ..Default::default()
            },
            pilot_light: Some(headlights_on),
            ..Default::default()
        }
    }

    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | entity_ai_update_mask(&self.ai_fields())
            | (u64::from(self.crew.is_some()) << 17)
    }

    #[inline]
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let v_mask = self.vehicle.opt_mask();
        let ai_fields = self.ai_fields();
        let ai_mask = entity_ai_update_mask(&ai_fields);
        let crew_bit = u64::from(self.crew.is_some()) << 17;
        let mask = v_mask | ai_mask | crew_bit;
        if mask == (1 << 9)
            && let Some(pilot_light) = self.pilot_light
        {
            // Fast path for `UpdateCar(63)` / `UpdateTransport(60)` headlights toggle (`lights_update`).
            // Presence mask for bit 9 = [0x80, 0x04].
            let mut pkt = [0u8; 14];
            pkt[0] = 0x80;
            pkt[1] = 0x04;
            let oid_len = write_uleb128_u64_slice(&mut pkt[2..], self.vehicle.object_id);
            pkt[2 + oid_len] = u8::from(pilot_light);
            buf.extend_from_slice(&pkt[..3 + oid_len]);
            return Ok(());
        }
        if mask == (1 << 17)
            && let Some(ref crew) = self.crew
        {
            // Fast path for `UpdateCar(63)` / `UpdateTransport(60)` seat occupant sync (`crew_update`).
            // Presence mask for bit 17 = [0x80, 0x80, 0x08].
            buf.reserve(16 + crew.len() * 4);
            let mut hdr = [0u8; 14];
            hdr[0] = 0x80;
            hdr[1] = 0x80;
            hdr[2] = 0x08;
            let oid_len = write_uleb128_u64_slice(&mut hdr[3..], self.vehicle.object_id);
            buf.extend_from_slice(&hdr[..3 + oid_len]);
            write_network_id_array(buf, crew, 0)?;
            return Ok(());
        }
        write_presence_mask_u64(buf, mask, 18);
        self.vehicle.encode_fields_with_mask(v_mask, buf)?;
        if ai_mask != 0 {
            encode_entity_ai_update_fields(&ai_fields, buf)?;
        }
        if let Some(ref crew) = self.crew {
            write_network_id_array(buf, crew, 0)?;
        }
        Ok(())
    }

    fn encode_fields_after_mask(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let v_mask = self.vehicle.opt_mask();
        let ai_fields = self.ai_fields();
        let ai_mask = entity_ai_update_mask(&ai_fields);
        self.vehicle.encode_fields_with_mask(v_mask, buf)?;
        if ai_mask != 0 {
            encode_entity_ai_update_fields(&ai_fields, buf)?;
        }
        if let Some(ref crew) = self.crew {
            write_network_id_array(buf, crew, 0)?;
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        Self::decode_fields_with_mask(mask, rd)
    }

    fn decode_fields_with_mask(mask: u64, rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
            crew: if (mask & (1 << 17)) != 0 {
                Some(rd.read_network_id_array(0)?)
            } else {
                None
            },
        })
    }
}

/// `UpdatePositionTransportIncremental(61)` / `UpdatePositionPawnIncremental(49)`:
/// 1 mandatory (`objectId`) + 1 optional bit (`0`: `updateState` `AutoArray<u8>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdatePositionTransportIncrementalMsg {
    pub object_id: u64,
    pub update_state: Option<Vec<u8>>,
}

impl UpdatePositionTransportIncrementalMsg {
    #[inline]
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mut hdr = [0u8; 22];
        if let Some(ref state) = self.update_state {
            hdr[0] = 1;
            let oid_len = write_uleb128_u64_slice(&mut hdr[1..], self.object_id);
            let len_len = write_uleb128_u64_slice(&mut hdr[1 + oid_len..], state.len() as u64);
            let hdr_len = 1 + oid_len + len_len;
            buf.reserve(hdr_len + state.len());
            buf.extend_from_slice(&hdr[..hdr_len]);
            buf.extend_from_slice(state);
        } else {
            hdr[0] = 0;
            let oid_len = write_uleb128_u64_slice(&mut hdr[1..], self.object_id);
            buf.extend_from_slice(&hdr[..1 + oid_len]);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 1)?;
        let object_id = rd.read_uleb128_u64()?;
        let update_state = if (mask & 1) != 0 {
            Some(rd.read_byte_array()?)
        } else {
            None
        };
        Ok(Self {
            object_id,
            update_state,
        })
    }
}

/// `UpdateDayZCreature(56)` (`DayZCreature`, `op = 0`, `StreamRoute = 0`):
/// 1 mandatory (`objectId`) + 18 optional (`bit 0..17`, 3-byte presence mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateDayZCreatureMsg {
    /// `objectId` + optional `UpdateVehicle(36)` bits `0..8`.
    pub vehicle: UpdateVehicleMsg,
    /// bit 9 (`EntityAI(0)`): `(0, 0)`
    pub pilot_light: Option<bool>,
    /// bit 10 (`EntityAI(0)`): `(0, 0)`
    pub collision_light: Option<bool>,
    /// bit 11 (`EntityAI(0)`): `(0, 0)`
    pub is_pending_deletion: Option<bool>,
    /// bit 12 (`EntityAI(0)`): `(2, 0)`
    pub inventory_lock_data: Option<i32>,
    /// bit 13 (`EntityAI(0)`): `(2, 0)`
    pub inventory_script_lock_count: Option<i32>,
    /// bit 14 (`EntityAI(0)`): `(13, 0)` `AutoArray<i32>`
    pub attachment_locks: Option<Vec<i32>>,
    /// bit 15 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub textures: Option<Vec<String>>,
    /// bit 16 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub materials: Option<Vec<String>>,
    /// bit 17 (`DayZCreature(0)`): `(2, 1)` `simLOD` (`-1` or `0..=4`)
    pub sim_lod: Option<i32>,
}

impl UpdateDayZCreatureMsg {
    /// Construct an `UpdateDayZCreature(56)` damage/destruction & optional `simLOD` update.
    pub fn health_and_lod_update(
        object_id: u64,
        is_destroyed: bool,
        global_health_level: i32,
        zone_health_levels: Option<Vec<(i32, i32)>>,
        sim_lod: Option<i32>,
    ) -> Self {
        Self {
            vehicle: UpdateVehicleMsg::health_update(
                object_id,
                is_destroyed,
                global_health_level,
                zone_health_levels,
            ),
            sim_lod,
            ..Default::default()
        }
    }

    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | entity_ai_update_mask(&self.ai_fields())
            | (u64::from(self.sim_lod.is_some()) << 17)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 18);
        self.vehicle.encode_fields_after_mask(buf)?;
        encode_entity_ai_update_fields(&self.ai_fields(), buf)?;
        if let Some(v) = self.sim_lod {
            write_int(buf, v, 1)?;
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
            sim_lod: if (mask & (1 << 17)) != 0 { Some(rd.read_int(1)?) } else { None },
        })
    }
}

/// Typed representation of a single door entry in `Building::doorStates` (`SRV!0x1406BDBF0`):
/// 2 bytes per door (`[state (1=open, 2=closed), locked (0|1)]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BuildingDoorState {
    pub state: u8,
    pub locked: bool,
}

impl BuildingDoorState {
    pub const fn open(locked: bool) -> Self {
        Self {
            state: DOOR_STATE_OPEN,
            locked,
        }
    }

    pub const fn closed(locked: bool) -> Self {
        Self {
            state: DOOR_STATE_CLOSED,
            locked,
        }
    }
}

/// Encode `Building::doorStates` (`RawData` `type=7, comp=2` raw uncompressed pairs `[state, locked]`).
pub fn encode_door_states(doors: &[BuildingDoorState]) -> Vec<u8> {
    let mut out = Vec::with_capacity(doors.len() * 2);
    for door in doors {
        out.push(door.state);
        out.push(u8::from(door.locked));
    }
    out
}

/// Encode `Building::doorStates` (`bit 17`) in `.423` wire format (`DayZ_x64.exe!0x1406f3140..0x1406f3335`):
/// 2 bits per door (4 doors per byte), low bit = locked (`0` = unlocked, `1` = locked).
pub fn encode_door_states_2bit(locked_flags: &[bool]) -> Vec<u8> {
    let mut out = vec![0u8; locked_flags.len().div_ceil(4)];
    for (i, &locked) in locked_flags.iter().enumerate() {
        if locked {
            out[i >> 2] |= 1u8 << ((i & 3) * 2);
        }
    }
    out
}

/// Decode `.423` 2-bit packed `Building::doorStates` bytes into per-door locked flags.
pub fn decode_door_states_2bit(bytes: &[u8], door_count: usize) -> Result<Vec<bool>, WireError> {
    let needed = door_count.div_ceil(4);
    if bytes.len() < needed {
        return Err(WireError::Truncated);
    }
    let mut out = Vec::with_capacity(door_count);
    for i in 0..door_count {
        let state = (bytes[i >> 2] >> ((i & 3) * 2)) & 0x03;
        out.push((state & 1) != 0);
    }
    Ok(out)
}

/// Decode `Building::doorStates` raw bytes into typed [`BuildingDoorState`] entries.
pub fn decode_door_states(bytes: &[u8]) -> Result<Vec<BuildingDoorState>, WireError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(WireError::Truncated);
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        out.push(BuildingDoorState {
            state: pair[0],
            locked: pair[1] != 0,
        });
    }
    Ok(out)
}

/// `UpdatePerson(51)` (`Person(0)`, `op = 0`, `StreamRoute = 0`, `SRV 0x1405C9560`):
/// 1 mandatory (`objectId`) + 18 optional (`bits 0..17`, 3-byte presence mask, `byte[2] & 0x08` = `bit 17`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdatePersonMsg {
    /// `objectId` + optional `Object(0)` / `Vehicle(0)` bits `0..8`.
    pub vehicle: UpdateVehicleMsg,
    /// bit 9 (`EntityAI(0)`): `(0, 0)`
    pub pilot_light: Option<bool>,
    /// bit 10 (`EntityAI(0)`): `(0, 0)`
    pub collision_light: Option<bool>,
    /// bit 11 (`EntityAI(0)`): `(0, 0)`
    pub is_pending_deletion: Option<bool>,
    /// bit 12 (`EntityAI(0)`): `(2, 0)`
    pub inventory_lock_data: Option<i32>,
    /// bit 13 (`EntityAI(0)`): `(2, 0)`
    pub inventory_script_lock_count: Option<i32>,
    /// bit 14 (`EntityAI(0)`): `(13, 0)` `AutoArray<i32>`
    pub attachment_locks: Option<Vec<i32>>,
    /// bit 15 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub textures: Option<Vec<String>>,
    /// bit 16 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub materials: Option<Vec<String>>,
    /// bit 17 (`Person(0)`): `(2, 0)` fixed 4-byte `i32` LE (`1` = remote player, `0` = local owner).
    pub remote_player: Option<i32>,
}

impl UpdatePersonMsg {
    /// Build a minimal `UpdatePerson(51)` toggling `remotePlayer` (`bit 17`, `[0x80, 0x80, 0x08]`).
    pub fn remote_player(object_id: u64, is_remote: bool) -> Self {
        Self {
            vehicle: UpdateVehicleMsg {
                object_id,
                ..Default::default()
            },
            remote_player: Some(i32::from(is_remote)),
            ..Default::default()
        }
    }

    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | entity_ai_update_mask(&self.ai_fields())
            | (u64::from(self.remote_player.is_some()) << 17)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 18);
        self.vehicle.encode_fields_after_mask(buf)?;
        encode_entity_ai_update_fields(&self.ai_fields(), buf)?;
        if let Some(v) = self.remote_player {
            write_int(buf, v, 0)?;
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
            remote_player: if (mask & (1 << 17)) != 0 {
                Some(rd.read_int(0)?)
            } else {
                None
            },
        })
    }
}

/// `VoiceOn(70)` (`ControlGuaranteed`, `0` mask bytes): `dpnid (2, 0)` `i32` LE + `voiceOn (0, 0)` `bool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceOnMsg {
    pub dpnid: u32,
    pub voice_on: bool,
}

/// `VoiceLevel(139)` (`ControlGuaranteed`, `0` mask bytes): `level (2, 0)` `i32` LE (`0..=2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceLevelMsg {
    pub level: u32,
}

/// `Mute(144)` (`ControlGuaranteed`, `0` mask bytes): `mute (0, 0)` `bool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VonMuteMsg {
    pub mute: bool,
}

/// `Dpid(145)` (`ControlGuaranteed`, `0` mask bytes): `dpid (2, 0)` `i32` LE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VonDpidMsg {
    pub dpid: u32,
}

/// `EID 146..149` (`BlockPlayersRequest`, `ResetBlockListRequest`, `MutePlayersPlatformRequest`,
/// `ResetMuteListPlatformRequest`): `0` mask bytes + `playerIds` `(16/0x10, 0)` `AutoArray<RString>`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlayerIdsListMsg {
    pub player_ids: Vec<String>,
}

/// `PASBroadcaster(105)` (`StreamRoute = Update0`, `EntityAI(0)` bits `0..16` + bits `17..18`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PasBroadcasterStateMsg {
    pub vehicle: UpdateVehicleMsg,
    pub pilot_light: Option<bool>,
    pub collision_light: Option<bool>,
    pub is_pending_deletion: Option<bool>,
    pub inventory_lock_data: Option<i32>,
    pub inventory_script_lock_count: Option<i32>,
    pub attachment_locks: Option<Vec<i32>>,
    pub textures: Option<Vec<String>>,
    pub materials: Option<Vec<String>>,
    /// bit 17 (`(2, 1)`): `broadcasterId` `ULEB128(u32)`
    pub broadcaster_id: Option<i32>,
    /// bit 18 (`(0, 0)`): `isOn` `bool`
    pub is_on: Option<bool>,
}

impl PasBroadcasterStateMsg {
    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.vehicle.opt_mask()
            | entity_ai_update_mask(&self.ai_fields())
            | (u64::from(self.broadcaster_id.is_some()) << 17)
            | (u64::from(self.is_on.is_some()) << 18);
        write_presence_mask_u64(buf, mask, 19);
        self.vehicle.encode_fields_after_mask(buf)?;
        encode_entity_ai_update_fields(&self.ai_fields(), buf)?;
        if let Some(v) = self.broadcaster_id {
            write_int(buf, v, 1)?;
        }
        if let Some(v) = self.is_on {
            buf.push(u8::from(v));
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 19)?;
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
            broadcaster_id: if (mask & (1 << 17)) != 0 {
                Some(rd.read_int(1)?)
            } else {
                None
            },
            is_on: if (mask & (1 << 18)) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
        })
    }
}

/// `PASReceiver(106)` (`StreamRoute = Update0`, `EntityAI(0)` bits `0..16` + bit `17`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PasReceiverStateMsg {
    pub vehicle: UpdateVehicleMsg,
    pub pilot_light: Option<bool>,
    pub collision_light: Option<bool>,
    pub is_pending_deletion: Option<bool>,
    pub inventory_lock_data: Option<i32>,
    pub inventory_script_lock_count: Option<i32>,
    pub attachment_locks: Option<Vec<i32>>,
    pub textures: Option<Vec<String>>,
    pub materials: Option<Vec<String>>,
    /// bit 17 (`(2, 1)`): `broadcasterId` `ULEB128(u32)`
    pub broadcaster_id: Option<i32>,
}

impl PasReceiverStateMsg {
    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.vehicle.opt_mask()
            | entity_ai_update_mask(&self.ai_fields())
            | (u64::from(self.broadcaster_id.is_some()) << 17);
        write_presence_mask_u64(buf, mask, 18);
        self.vehicle.encode_fields_after_mask(buf)?;
        encode_entity_ai_update_fields(&self.ai_fields(), buf)?;
        if let Some(v) = self.broadcaster_id {
            write_int(buf, v, 1)?;
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
            broadcaster_id: if (mask & (1 << 17)) != 0 {
                Some(rd.read_int(1)?)
            } else {
                None
            },
        })
    }
}

/// `Transmitter(107)` (`StreamRoute = Update0`, `EntityAI(0)` bits `0..16` + bits `17..20`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransmitterStateMsg {
    pub vehicle: UpdateVehicleMsg,
    pub pilot_light: Option<bool>,
    pub collision_light: Option<bool>,
    pub is_pending_deletion: Option<bool>,
    pub inventory_lock_data: Option<i32>,
    pub inventory_script_lock_count: Option<i32>,
    pub attachment_locks: Option<Vec<i32>>,
    pub textures: Option<Vec<String>>,
    pub materials: Option<Vec<String>>,
    /// bit 17 (`(0, 0)`): `isOn`
    pub is_on: Option<bool>,
    /// bit 18 (`(2, 1)`): `chanIx` (`ULEB128(u32)`)
    pub chan_ix: Option<u32>,
    /// bit 19 (`(0, 0)`): `broadcastEnabled`
    pub broadcast_enabled: Option<bool>,
    /// bit 20 (`(0, 0)`): `receiveEnabled`
    pub receive_enabled: Option<bool>,
}

impl TransmitterStateMsg {
    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.vehicle.opt_mask()
            | entity_ai_update_mask(&self.ai_fields())
            | (u64::from(self.is_on.is_some()) << 17)
            | (u64::from(self.chan_ix.is_some()) << 18)
            | (u64::from(self.broadcast_enabled.is_some()) << 19)
            | (u64::from(self.receive_enabled.is_some()) << 20);
        write_presence_mask_u64(buf, mask, 21);
        self.vehicle.encode_fields_after_mask(buf)?;
        encode_entity_ai_update_fields(&self.ai_fields(), buf)?;
        if let Some(v) = self.is_on {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.chan_ix {
            write_uleb128_u32(buf, v);
        }
        if let Some(v) = self.broadcast_enabled {
            buf.push(u8::from(v));
        }
        if let Some(v) = self.receive_enabled {
            buf.push(u8::from(v));
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 21)?;
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
            is_on: if (mask & (1 << 17)) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
            chan_ix: if (mask & (1 << 18)) != 0 {
                Some(rd.read_uleb128_u32()?)
            } else {
                None
            },
            broadcast_enabled: if (mask & (1 << 19)) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
            receive_enabled: if (mask & (1 << 20)) != 0 {
                Some(rd.read_bool()?)
            } else {
                None
            },
        })
    }
}

/// `CreateEntityAI(44)` (`EntityAI`, `op = -1`, `StreamRoute = -1`):
/// 1 mandatory (`objectId`) + 17 optional (`bit 0..16`, 3-byte presence mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateEntityAiMsg {
    /// Fields `0..16` (`objectId` + optional bits `0..15`).
    pub vehicle: CreateVehicleMsg,
    /// bit 16 (`EntityAI(-1)`): `(7, 0)`
    pub script_synchronization: Option<Vec<u8>>,
}

impl CreateEntityAiMsg {
    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask() | (u64::from(self.script_synchronization.is_some()) << 16)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 17);
        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(ref v) = self.script_synchronization {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 17)?;
        let vehicle = CreateVehicleMsg::decode_fields_with_mask(mask & 0xFFFF, rd)?;
        Ok(Self {
            vehicle,
            script_synchronization: if (mask & (1 << 16)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
        })
    }
}

/// `CreateWeapon(43)` (`Weapon`, `op = -1`, `StreamRoute = -1`):
/// 1 mandatory (`objectId`) + 20 optional (`bit 0..19`, 3-byte presence mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateWeaponMsg {
    /// Fields `0..16` (`objectId` + optional bits `0..15`).
    pub vehicle: CreateVehicleMsg,
    /// bit 16 (`EntityAI(-1)`): `(7, 0)`
    pub script_synchronization: Option<Vec<u8>>,
    /// bit 17 (`Weapon(-1)`): `(2, 2)` ZigZag32 `ULEB128`
    pub current_muzzle: Option<i32>,
    /// bit 18 (`Weapon(-1)`): `(19, 0)` `AutoArray<WeaponMuzzleCreate*>`, each entry serialized
    /// as `u8(1)` + raw muzzle payload when present (`None` omits via bit 18 = 0).
    pub muzzles: Option<Vec<Vec<u8>>>,
    /// bit 19 (`Weapon(-1)`): `(7, 0)`
    pub fsm_state: Option<Vec<u8>>,
}

impl CreateWeaponMsg {
    /// Empty single-muzzle payload (`currentMode = 0` `(2, 2)` ZigZag32 + `ammoCount = 0` `(32, 0)`)
    /// for `CreateWeapon(43)` bit 18 (`DayZ_x64.exe!0x1409EF1CF..0x1409EF2AD`).
    pub fn default_empty_muzzle() -> Vec<u8> {
        vec![0x00, 0x00]
    }

    /// Valid initial leaf `WeaponStableState` ID (`0`) encoded with `ParamsWriter` (`0x00`) for
    /// `WeaponFSM::LoadCurrentFSMState` (`weaponfsm.c:347`).
    pub fn default_fsm_state() -> Vec<u8> {
        vec![0x00]
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | (u64::from(self.script_synchronization.is_some()) << 16)
            | (u64::from(self.current_muzzle.is_some()) << 17)
            | (u64::from(self.muzzles.is_some()) << 18)
            | (u64::from(self.fsm_state.is_some()) << 19)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 20);
        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(ref v) = self.script_synchronization {
            write_byte_array(buf, v);
        }
        if let Some(v) = self.current_muzzle {
            write_int(buf, v, 2)?;
        }
        if let Some(ref entries) = self.muzzles {
            encode_weapon_muzzles(entries, buf);
        }
        if let Some(ref v) = self.fsm_state {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 20)?;
        let vehicle = CreateVehicleMsg::decode_fields_with_mask(mask & 0xFFFF, rd)?;
        let script_synchronization = if (mask & (1 << 16)) != 0 {
            Some(rd.read_byte_array()?)
        } else {
            None
        };
        let current_muzzle = if (mask & (1 << 17)) != 0 {
            Some(rd.read_int(2)?)
        } else {
            None
        };
        let muzzles = if (mask & (1 << 18)) != 0 {
            Some(decode_weapon_muzzles(rd)?)
        } else {
            None
        };
        let fsm_state = if (mask & (1 << 19)) != 0 {
            Some(rd.read_byte_array()?)
        } else {
            None
        };
        Ok(Self {
            vehicle,
            script_synchronization,
            current_muzzle,
            muzzles,
            fsm_state,
        })
    }
}

fn encode_weapon_muzzles(entries: &[Vec<u8>], buf: &mut Vec<u8>) {
    write_uleb128_u64(buf, entries.len() as u64);
    for raw in entries {
        if raw.is_empty() {
            buf.push(0);
        } else {
            buf.push(1);
            buf.extend_from_slice(raw);
        }
    }
}

fn decode_weapon_muzzles(rd: &mut WireReader<'_>) -> Result<Vec<Vec<u8>>, WireError> {
    let count = rd.read_uleb128_usize()?;
    rd.checked_array_len(count, 1)?;
    let mut list = Vec::with_capacity(count);
    for _ in 0..count {
        let present = rd.read_u8()?;
        if present == 0 {
            list.push(Vec::new());
        } else {
            // WeaponMuzzleCreate(-1): mandatory currentMode (2,2) ZigZag32 + ammo AutoArray<(i32, f32)> (32,0)
            // where each ammo entry is serialized via ParamsWriter (int ammo_type_id, float damage)
            // (`DayZ_x64.exe!0x1409C6420..0x1409C6444`).
            let mode = rd.read_int(2)?;
            let ammo_count = rd.read_uleb128_usize()?;
            rd.checked_array_len(ammo_count, 2)?;
            let mut raw = Vec::with_capacity(2 + ammo_count.min(128) * 6);
            write_int(&mut raw, mode, 2)?;
            write_uleb128_u64(&mut raw, ammo_count as u64);
            if ammo_count > 0 {
                let mut pr = ParamsReader::new(rd.remaining_slice());
                for _ in 0..ammo_count {
                    let _ammo_type_id = pr.read_int()?;
                    let _damage = pr.read_float()?;
                }
                let consumed = pr.position();
                let ammo_bytes = rd.read_bytes(consumed)?;
                raw.extend_from_slice(ammo_bytes);
            }
            list.push(raw);
        }
    }
    Ok(list)
}

/// `UpdateWeapon(91)` (`Weapon`, `op = 0`, `StreamRoute = 0`):
/// 1 mandatory (`objectId`) + 21 optional (`bit 0..20`, up to 3-byte presence mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateWeaponMsg {
    /// Fields `0..17` (`InventoryItem` `op = 0`).
    pub item: UpdateInventoryItemMsg,
    /// bit 18 (`Weapon(0)`): `(2, 2)` ZigZag32 `ULEB128`
    pub current_muzzle: Option<i32>,
    /// bit 19 (`Weapon(0)`): `(19, 0)` `AutoArray<WeaponMuzzle*>`
    pub muzzles: Option<Vec<Vec<u8>>>,
    /// bit 20 (`Weapon(0)`): `(7, 0)`
    pub fsm_state: Option<Vec<u8>>,
}

impl UpdateWeaponMsg {
    #[inline]
    fn opt_mask(&self) -> u64 {
        self.item.opt_mask()
            | (u64::from(self.current_muzzle.is_some()) << 18)
            | (u64::from(self.muzzles.is_some()) << 19)
            | (u64::from(self.fsm_state.is_some()) << 20)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 21);
        self.item.encode_fields_after_mask(buf)?;
        if let Some(v) = self.current_muzzle {
            write_int(buf, v, 2)?;
        }
        if let Some(ref entries) = self.muzzles {
            encode_weapon_muzzles(entries, buf);
        }
        if let Some(ref v) = self.fsm_state {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 21)?;
        let item = UpdateInventoryItemMsg::decode_fields_with_mask(mask & 0x3_FFFF, rd)?;
        let current_muzzle = if (mask & (1 << 18)) != 0 {
            Some(rd.read_int(2)?)
        } else {
            None
        };
        let muzzles = if (mask & (1 << 19)) != 0 {
            Some(decode_weapon_muzzles(rd)?)
        } else {
            None
        };
        let fsm_state = if (mask & (1 << 20)) != 0 {
            Some(rd.read_byte_array()?)
        } else {
            None
        };
        Ok(Self {
            item,
            current_muzzle,
            muzzles,
            fsm_state,
        })
    }
}

/// `UpdateEntityAI(45)` (`EntityAI`, `op = 0`, `StreamRoute = 0`):
/// 1 mandatory (`objectId`) + 17 optional (`bit 0..16`, 3-byte presence mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateEntityAiMsg {
    /// `objectId` + optional `Object(0)` / `Vehicle(0)` bits `0..8`.
    pub vehicle: UpdateVehicleMsg,
    /// bit 9 (`EntityAI(0)`): `(0, 0)`
    pub pilot_light: Option<bool>,
    /// bit 10 (`EntityAI(0)`): `(0, 0)`
    pub collision_light: Option<bool>,
    /// bit 11 (`EntityAI(0)`): `(0, 0)`
    pub is_pending_deletion: Option<bool>,
    /// bit 12 (`EntityAI(0)`): `(2, 0)`
    pub inventory_lock_data: Option<i32>,
    /// bit 13 (`EntityAI(0)`): `(2, 0)`
    pub inventory_script_lock_count: Option<i32>,
    /// bit 14 (`EntityAI(0)`): `(13, 0)` `AutoArray<i32>`
    pub attachment_locks: Option<Vec<i32>>,
    /// bit 15 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub textures: Option<Vec<String>>,
    /// bit 16 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub materials: Option<Vec<String>>,
}

impl UpdateEntityAiMsg {
    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.vehicle.opt_mask() | entity_ai_update_mask(&self.ai_fields());
        write_presence_mask_u64(buf, mask, 17);
        self.vehicle.encode_fields_after_mask(buf)?;
        encode_entity_ai_update_fields(&self.ai_fields(), buf)
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 17)?;
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
        })
    }
}

/// `UpdateEntityAIIncremental(46)` (`EntityAI`, `op = 2`, `StreamRoute = 2`,
/// `DayZ_x64.exe!0x140A526EC`): 1 mandatory (`objectId`) + 1 optional (`bit 0` `scriptSynchronization`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateEntityAiIncrementalMsg {
    pub object_id: u64,
    /// bit 0 (`EntityAI(2)`): `(7, 0)` `AutoArray<u8>`
    pub script_synchronization: Option<Vec<u8>>,
}

impl UpdateEntityAiIncrementalMsg {
    pub fn script_sync(object_id: u64, script_synchronization: Vec<u8>) -> Self {
        Self {
            object_id,
            script_synchronization: Some(script_synchronization),
        }
    }

    #[inline]
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mut hdr = [0u8; 48];
        if let Some(ref v) = self.script_synchronization {
            hdr[0] = 1;
            let oid_len = write_uleb128_u64_slice(&mut hdr[1..], self.object_id);
            let len_len = write_uleb128_u64_slice(&mut hdr[1 + oid_len..], v.len() as u64);
            let hdr_len = 1 + oid_len + len_len;
            if v.len() <= 48 - hdr_len {
                hdr[hdr_len..hdr_len + v.len()].copy_from_slice(v);
                buf.extend_from_slice(&hdr[..hdr_len + v.len()]);
            } else {
                buf.reserve(hdr_len + v.len());
                buf.extend_from_slice(&hdr[..hdr_len]);
                buf.extend_from_slice(v);
            }
        } else {
            hdr[0] = 0;
            let oid_len = write_uleb128_u64_slice(&mut hdr[1..], self.object_id);
            buf.extend_from_slice(&hdr[..1 + oid_len]);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 1)?;
        let object_id = rd.read_uleb128_u64()?;
        Ok(Self {
            object_id,
            script_synchronization: if (mask & 1) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
        })
    }
}

/// Single cartridge entry in `UpdateMagazine(96)` bit `18` (`(32, 0)` `AutoArray<(i32, f32)>`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MagazineCartridge {
    pub ammo_type_id: i32,
    pub damage: f32,
}

/// Exact DayZ `1.30` `AmmoTypes::HashName` (`DayZServer_x64.exe!0x14091A3E2..0x14091A423`).
#[inline]
pub fn ammo_type_net_id(bullet_classname: &str) -> i32 {
    let mut h: i32 = 0;
    for b in bullet_classname.bytes() {
        h = h
            .wrapping_mul(37)
            .wrapping_add(i32::from(b.to_ascii_lowercase() as i8));
    }
    h
}

/// Map a DayZ `Ammo_*`, `Mag_*`, or `Clip_*` classname to its `addons\dz.pbo` `cfgAmmoTypes` `Bullet_*` name.
pub fn bullet_classname_for_magazine_or_ammo(classname: &str) -> Option<&'static str> {
    let low = classname.trim().to_ascii_lowercase();
    if low.contains("556x45tracer") {
        Some("Bullet_556x45Tracer")
    } else if low.contains("545x39tracer") {
        Some("Bullet_545x39Tracer")
    } else if low.contains("762x39tracer") {
        Some("Bullet_762x39Tracer")
    } else if low.contains("762x54tracer") {
        Some("Bullet_762x54Tracer")
    } else if low.contains("308wintracer") {
        Some("Bullet_308WinTracer")
    } else if low.contains("9x39ap") {
        Some("Bullet_9x39AP")
    } else if low.contains("380")
        || low.contains("ij70")
        || low.contains("makarov")
        || low.contains("cz61")
        || low.contains("pm73")
    {
        Some("Bullet_380")
    } else if low.contains("9x19")
        || low.contains("glock")
        || low.contains("cz75")
        || low.contains("cr75")
        || low.contains("mp5")
        || low.contains("pp19")
        || low.contains("bizon")
        || low.contains("mag_p1_")
        || low.contains("luger")
    {
        Some("Bullet_9x19")
    } else if low.contains("45acp")
        || low.contains("fnx45")
        || low.contains("1911")
        || low.contains("ump")
    {
        Some("Bullet_45ACP")
    } else if low.contains("ammo_22")
        || low.contains("mkii")
        || low.contains("ruger1022")
        || low.contains("sporter")
    {
        Some("Bullet_22")
    } else if low.contains("357") || low.contains("deagle") {
        Some("Bullet_357")
    } else if low.contains("556x45")
        || low.contains("stanag")
        || low.contains("cmag")
        || low.contains("ak101")
        || low.contains("famas")
        || low.contains("aug")
        || low.contains("scout")
        || low.contains("pioneer")
        || low.contains("scarl")
        || low.contains("m249")
    {
        Some("Bullet_556x45")
    } else if low.contains("545x39") || low.contains("ak74") || low.contains("ssg82") {
        Some("Bullet_545x39")
    } else if low.contains("762x39")
        || low.contains("akm")
        || low.contains("cz527")
        || low.contains("cr527")
    {
        Some("Bullet_762x39")
    } else if low.contains("762x54")
        || low.contains("svd")
        || low.contains("sv98")
        || low.contains("snaploader") && low.contains("762")
    {
        Some("Bullet_762x54")
    } else if low.contains("308win")
        || low.contains("fal")
        || low.contains("cz550")
        || low.contains("savannah")
        || low.contains("m14")
        || low.contains("scarh")
        || low.contains("snaploader") && low.contains("308")
    {
        Some("Bullet_308Win")
    } else if low.contains("9x39")
        || low.contains("vss")
        || low.contains("val")
        || low.contains("vikhr")
    {
        Some("Bullet_9x39")
    } else if low.contains("12garubberslug") {
        Some("Bullet_12GaugeRubberSlug")
    } else if low.contains("12gabeanbag") {
        Some("Bullet_12GaugeBeanbag")
    } else if low.contains("12gaslug") {
        Some("Bullet_12GaugeSlug")
    } else if low.contains("12ga") || low.contains("saiga") {
        Some("Bullet_12GaugePellets")
    } else if low.contains("huntingbolt") {
        Some("Bullet_HuntingBolt")
    } else if low.contains("improvisedbolt") {
        Some("Bullet_ImprovisedBolt_1")
    } else if low.contains("flarered") {
        Some("Bullet_FlareRed")
    } else if low.contains("flaregreen") {
        Some("Bullet_FlareGreen")
    } else if low.contains("flareblue") {
        Some("Bullet_FlareBlue")
    } else if low.contains("flare") {
        Some("Bullet_Flare")
    } else if low.contains("40mm_explosive") {
        Some("Bullet_40mm_Explosive")
    } else if low.contains("40mm_chemgas") {
        Some("Bullet_40mm_ChemGas")
    } else if low.contains("40mm_smoke_red") {
        Some("Bullet_40mm_Smoke_Red")
    } else if low.contains("40mm_smoke_green") {
        Some("Bullet_40mm_Smoke_Green")
    } else if low.contains("40mm_smoke_white") {
        Some("Bullet_40mm_Smoke_White")
    } else if low.contains("40mm_smoke_black") {
        Some("Bullet_40mm_Smoke_Black")
    } else {
        None
    }
}

/// `UpdateInventoryItem(97)` (`InventoryItem`, `op = 0`, `StreamRoute = 0`):
/// 1 mandatory (`objectId`) + 18 optional (`bit 0..17`, 3-byte presence mask).
/// `UpdateMagazine(96)` adds optional bit `18` (`ammo` cartridge array, 19-bit mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateInventoryItemMsg {
    /// `objectId` + optional `Object(0)` / `Vehicle(0)` bits `0..8`.
    pub vehicle: UpdateVehicleMsg,
    /// bit 9 (`EntityAI(0)`): `(0, 0)`
    pub pilot_light: Option<bool>,
    /// bit 10 (`EntityAI(0)`): `(0, 0)`
    pub collision_light: Option<bool>,
    /// bit 11 (`EntityAI(0)`): `(0, 0)`
    pub is_pending_deletion: Option<bool>,
    /// bit 12 (`EntityAI(0)`): `(2, 0)`
    pub inventory_lock_data: Option<i32>,
    /// bit 13 (`EntityAI(0)`): `(2, 0)`
    pub inventory_script_lock_count: Option<i32>,
    /// bit 14 (`EntityAI(0)`): `(13, 0)` `AutoArray<i32>`
    pub attachment_locks: Option<Vec<i32>>,
    /// bit 15 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub textures: Option<Vec<String>>,
    /// bit 16 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub materials: Option<Vec<String>>,
    /// bit 17 (`InventoryItem(0)`): `(0, 0)`
    pub is_on: Option<bool>,
    /// bit 18 (`UpdateMagazine(96)` only): `(32, 0)` `AutoArray<(ammo_type_id: i32, damage: f32)>`
    pub ammo: Option<Vec<MagazineCartridge>>,
}

impl UpdateInventoryItemMsg {
    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.opt_mask_with_ammo(false)
    }

    #[inline]
    fn opt_mask_with_ammo(&self, include_ammo: bool) -> u64 {
        self.vehicle.opt_mask()
            | entity_ai_update_mask(&self.ai_fields())
            | (u64::from(self.is_on.is_some()) << 17)
            | (u64::from(include_ammo && self.ammo.is_some()) << 18)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask_with_ammo(false), 18);
        self.encode_fields_after_mask_ex(buf, false)
    }

    fn encode_magazine(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask_with_ammo(true), 19);
        self.encode_fields_after_mask_ex(buf, true)
    }

    fn encode_fields_after_mask(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        self.encode_fields_after_mask_ex(buf, false)
    }

    fn encode_fields_after_mask_ex(
        &self,
        buf: &mut Vec<u8>,
        include_ammo: bool,
    ) -> Result<(), WireError> {
        self.vehicle.encode_fields_after_mask(buf)?;
        encode_entity_ai_update_fields(&self.ai_fields(), buf)?;
        if let Some(v) = self.is_on {
            buf.push(u8::from(v));
        }
        if include_ammo && let Some(ref cartridges) = self.ammo {
            write_uleb128_u64(buf, cartridges.len() as u64);
            if !cartridges.is_empty() {
                let mut pw = ParamsWriter::with_capacity(cartridges.len() * 10);
                for c in cartridges {
                    pw.write_int(c.ammo_type_id);
                    pw.write_float(c.damage)?;
                }
                buf.extend_from_slice(pw.as_bytes());
            }
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        Self::decode_fields_with_mask(mask, rd)
    }

    fn decode_with_bit_count(
        rd: &mut WireReader<'_>,
        bit_count: usize,
        msg_id: u32,
    ) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, bit_count)?;
        let allowed_bits = if msg_id == MSG_UPDATE_MAGAZINE && bit_count >= 19 {
            19
        } else {
            18
        };
        if (mask >> allowed_bits) != 0 {
            return Err(WireError::UnsupportedFormat(msg_id as u8));
        }
        Self::decode_fields_with_mask(mask, rd)
    }

    fn decode_fields_with_mask(mask: u64, rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        let is_on = if (mask & (1 << 17)) != 0 {
            Some(rd.read_bool()?)
        } else {
            None
        };
        let ammo = if (mask & (1 << 18)) != 0 {
            let count = rd.read_uleb128_usize()?;
            rd.checked_array_len(count, 2)?;
            let mut list = Vec::with_capacity(count.min(256));
            if count > 0 {
                let mut pr = ParamsReader::new(rd.remaining_slice());
                for _ in 0..count {
                    let ammo_type_id = pr.read_int()?;
                    let damage = pr.read_float()?;
                    list.push(MagazineCartridge {
                        ammo_type_id,
                        damage,
                    });
                }
                let consumed = pr.position();
                let _ = rd.read_bytes(consumed)?;
            }
            Some(list)
        } else {
            None
        };
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
            is_on,
            ammo,
        })
    }
}

/// Returns `true` when `classname` represents a `Weapon_Base` firearm in `.423` (which must
/// replicate via `CreateWeapon(43)` rather than `CreateEntityAI(44)`), excluding optics, stocks,
/// handguards, bayonets, suppressors, magazines, ammo, cases, and melee/apparel items.
fn is_firearm_weapon_class_lower(lower: &str) -> bool {
    if lower.is_empty()
        || lower.starts_with("mag_")
        || lower.starts_with("ammo_")
        || lower.starts_with("ammobox_")
        || lower.starts_with("guncase")
        || lower.contains("optic")
        || lower.contains("bttstck")
        || lower.contains("hndgrd")
        || lower.contains("bayonet")
        || lower.contains("suppressor")
        || lower.contains("compensator")
        || lower.ends_with("light")
        || matches!(
            lower,
            "nvgoggles"
                | "iceaxe"
                | "policebaton"
                | "akinaka"
                | "jambiya"
                | "booniehat_desert"
                | "tortillabag_desert"
        )
    {
        return false;
    }
    if lower.starts_with("sawedoff") {
        return true;
    }
    // Strictly sorted alphabetically for O(log N) binary_search; none contain '_'.
    const FIREARM_PREFIXES: &[&str] = &[
        "ak101",
        "ak74",
        "akm",
        "aks74u",
        "asval",
        "aug",
        "augshort",
        "b95",
        "bizon",
        "colt1911",
        "cr527",
        "crossbow",
        "cz527",
        "cz550",
        "cz61",
        "cz75",
        "deagle",
        "derringer",
        "engraved1911",
        "fal",
        "famas",
        "flaregun",
        "fnx45",
        "glock19",
        "izh18",
        "izh18shotgun",
        "izh43shotgun",
        "leeenfield",
        "longhorn",
        "luger",
        "m14",
        "m16a2",
        "m249",
        "m249para",
        "m4a1",
        "m79",
        "magnum",
        "makarovij70",
        "mkii",
        "mosin9130",
        "mp133shotgun",
        "mp18",
        "mp5k",
        "p1",
        "pioneer",
        "pm73rak",
        "pp19",
        "r12",
        "repeater",
        "rpg7",
        "ruger1022",
        "saiga",
        "savannah",
        "scarh",
        "scarl",
        "scout",
        "sks",
        "ssg82",
        "sv98",
        "svd",
        "ump45",
        "vikhr",
        "vss",
        "winchester70",
    ];
    let stem = match lower.as_bytes().iter().position(|&b| b == b'_') {
        Some(idx) => &lower[..idx],
        None => lower,
    };
    FIREARM_PREFIXES.binary_search(&stem).is_ok()
}

pub fn is_firearm_weapon_class(classname: &str) -> bool {
    let trimmed = classname.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if bytes.len() <= 96 {
        let mut stack = [0u8; 96];
        for (dst, &b) in stack[..bytes.len()].iter_mut().zip(bytes) {
            *dst = b.to_ascii_lowercase();
        }
        // SAFETY: ASCII case folding preserves UTF-8 validity of `trimmed`.
        let lower = unsafe { std::str::from_utf8_unchecked(&stack[..bytes.len()]) };
        is_firearm_weapon_class_lower(lower)
    } else {
        let lower = trimmed.to_ascii_lowercase();
        is_firearm_weapon_class_lower(&lower)
    }
}

/// Returns `true` when `classname` represents a `Magazine` / `Clip` / loose ammo pile (`UpdateMagazine(96)`).
#[inline]
pub fn is_magazine_item_class(classname: &str) -> bool {
    let trimmed = classname.trim();
    let bytes = trimmed.as_bytes();
    (bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"mag_"))
        || (bytes.len() >= 5 && bytes[..5].eq_ignore_ascii_case(b"clip_"))
        || (bytes.len() >= 5 && bytes[..5].eq_ignore_ascii_case(b"ammo_"))
}

/// Returns `true` when `classname` represents an `ItemTransmitter` (`UpdateItemTransmitter(104)`).
#[inline]
pub fn is_transmitter_item_class(classname: &str) -> bool {
    let trimmed = classname.trim();
    trimmed.eq_ignore_ascii_case("PersonalRadio")
        || trimmed.eq_ignore_ascii_case("BaseRadio")
        || trimmed.eq_ignore_ascii_case("Megaphone")
}

/// Returns `true` when `classname` represents a legacy `ItemRadio` (`UpdateItemRadio(103)`).
#[inline]
pub fn is_radio_item_class(classname: &str) -> bool {
    let trimmed = classname.trim();
    trimmed.eq_ignore_ascii_case("Radio")
        || (trimmed.len() >= 6 && trimmed.as_bytes()[..6].eq_ignore_ascii_case(b"radio_"))
}

/// Returns the `.423` `op = 0` (`UpdateGeneric`) message ID required by `DayZ_x64.exe` for `classname`.
#[inline]
pub fn item_update_msg_id(classname: &str) -> u32 {
    if is_firearm_weapon_class(classname) {
        MSG_UPDATE_WEAPON
    } else if is_magazine_item_class(classname) {
        MSG_UPDATE_MAGAZINE
    } else if is_transmitter_item_class(classname) {
        MSG_UPDATE_ITEM_TRANSMITTER
    } else if is_radio_item_class(classname) {
        MSG_UPDATE_ITEM_RADIO
    } else {
        MSG_UPDATE_INVENTORY_ITEM
    }
}

/// `CreateBuilding(98)` (`Building`, `op = -1`, `StreamRoute = -1`):
/// 1 mandatory (`objectId`) + 18 optional (`bit 0..17`, 3-byte presence mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateBuildingMsg {
    /// Fields `0..16` (`objectId` + optional bits `0..15`).
    pub vehicle: CreateVehicleMsg,
    /// bit 16 (`EntityAI(-1)`): `(7, 0)`
    pub script_synchronization: Option<Vec<u8>>,
    /// bit 17 (`Building(-1)`): `(7, 2)` raw uncompressed `doorStates` bytes (`2 * door_count`).
    pub door_states: Option<Vec<u8>>,
}

impl CreateBuildingMsg {
    /// Build a `CreateBuilding(98)` payload with initial `doorStates`.
    pub fn with_door_states(
        object_id: u64,
        position: [f32; 3],
        orientation: [f32; 9],
        entity_type: impl Into<String>,
        doors: &[BuildingDoorState],
    ) -> Self {
        let quat = quat_from_matrix3(&orientation);
        Self {
            vehicle: CreateVehicleMsg {
                object_id,
                is_static_creation: Some(true),
                creation_position: Some(position),
                creation_orientation: Some(orientation),
                entity_type: Some(entity_type.into()),
                create_location: Some(encode_ground_create_location(position, quat)),
                scale: Some(1.0),
                ..Default::default()
            },
            script_synchronization: None,
            door_states: Some(encode_door_states(doors)),
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | (u64::from(self.script_synchronization.is_some()) << 16)
            | (u64::from(self.door_states.is_some()) << 17)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 18);
        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(ref v) = self.script_synchronization {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.door_states {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        let vehicle = CreateVehicleMsg::decode_fields_with_mask(mask & 0xFFFF, rd)?;
        Ok(Self {
            vehicle,
            script_synchronization: if (mask & (1 << 16)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
            door_states: if (mask & (1 << 17)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
        })
    }
}

/// `UpdateBuilding(99)` (`Building`, `op = 0`, `StreamRoute = 0`):
/// 1 mandatory (`objectId`) + 18 optional (`bit 0..17`, 3-byte presence mask).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateBuildingMsg {
    /// `objectId` + optional `UpdateVehicle(36)` bits `0..8`.
    pub vehicle: UpdateVehicleMsg,
    /// bit 9 (`EntityAI(0)`): `(0, 0)`
    pub pilot_light: Option<bool>,
    /// bit 10 (`EntityAI(0)`): `(0, 0)`
    pub collision_light: Option<bool>,
    /// bit 11 (`EntityAI(0)`): `(0, 0)`
    pub is_pending_deletion: Option<bool>,
    /// bit 12 (`EntityAI(0)`): `(2, 0)`
    pub inventory_lock_data: Option<i32>,
    /// bit 13 (`EntityAI(0)`): `(2, 0)`
    pub inventory_script_lock_count: Option<i32>,
    /// bit 14 (`EntityAI(0)`): `(13, 0)` `AutoArray<i32>`
    pub attachment_locks: Option<Vec<i32>>,
    /// bit 15 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub textures: Option<Vec<String>>,
    /// bit 16 (`EntityAI(0)`): `(17, 0)` `AutoArray<RString>`
    pub materials: Option<Vec<String>>,
    /// bit 17 (`Building(0)`): `(7, 2)` raw uncompressed `doorStates` bytes (`2 * door_count`).
    pub door_states: Option<Vec<u8>>,
}

impl UpdateBuildingMsg {
    /// Construct an `UpdateBuilding(99)` message updating `doorStates` (bit `17`).
    pub fn door_states_update(object_id: u64, doors: &[BuildingDoorState]) -> Self {
        Self {
            vehicle: UpdateVehicleMsg {
                object_id,
                ..Default::default()
            },
            door_states: Some(encode_door_states(doors)),
            ..Default::default()
        }
    }

    /// Construct a `.423` `UpdateBuilding(99)` message updating door animation phases (`bit 8`,
    /// `0.0` = closed, `1.0` = open) and 2-bit packed lock states (`bit 17`).
    pub fn static_door_animation_update(
        object_id: u64,
        anim_phases: Vec<f32>,
        door_locked: &[bool],
    ) -> Self {
        Self {
            vehicle: UpdateVehicleMsg {
                object_id,
                animations: Some(anim_phases),
                ..Default::default()
            },
            door_states: Some(encode_door_states_2bit(door_locked)),
            ..Default::default()
        }
    }

    #[inline]
    fn ai_fields(&self) -> EntityAiUpdateFieldsRef<'_> {
        EntityAiUpdateFieldsRef {
            pilot_light: self.pilot_light,
            collision_light: self.collision_light,
            is_pending_deletion: self.is_pending_deletion,
            inventory_lock_data: self.inventory_lock_data,
            inventory_script_lock_count: self.inventory_script_lock_count,
            attachment_locks: self.attachment_locks.as_deref(),
            textures: self.textures.as_deref(),
            materials: self.materials.as_deref(),
        }
    }

    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask()
            | entity_ai_update_mask(&self.ai_fields())
            | (u64::from(self.door_states.is_some()) << 17)
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 18);
        self.vehicle.encode_fields_after_mask(buf)?;
        encode_entity_ai_update_fields(&self.ai_fields(), buf)?;
        if let Some(ref v) = self.door_states {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        let vehicle = UpdateVehicleMsg::decode_fields_with_mask(mask & 0x1FF, rd)?;
        let ai = decode_entity_ai_update_fields(mask, rd)?;
        Ok(Self {
            vehicle,
            pilot_light: ai.pilot_light,
            collision_light: ai.collision_light,
            is_pending_deletion: ai.is_pending_deletion,
            inventory_lock_data: ai.inventory_lock_data,
            inventory_script_lock_count: ai.inventory_script_lock_count,
            attachment_locks: ai.attachment_locks,
            textures: ai.textures,
            materials: ai.materials,
            door_states: if (mask & (1 << 17)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
        })
    }
}

/// `UpdateDayZCreatureIncremental(57)` (`DayZCreature`, `op = 2`, `StreamRoute = 2`):
/// 1 mandatory (`objectId`) + 2 optional (`bit 0..1`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateDayZCreatureIncrementalMsg {
    pub object_id: u64,
    /// bit 0 (`EntityAI(2)`): `(7, 0)`
    pub script_synchronization: Option<Vec<u8>>,
    /// bit 1 (`DayZCreature(2)`): `(7, 0)`
    pub update_state: Option<Vec<u8>>,
}

impl UpdateDayZCreatureIncrementalMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = u64::from(self.script_synchronization.is_some())
            | (u64::from(self.update_state.is_some()) << 1);
        write_presence_mask_u64(buf, mask, 2);
        write_uleb128_u64(buf, self.object_id);
        if let Some(ref v) = self.script_synchronization {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.update_state {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 2)?;
        let object_id = rd.read_uleb128_u64()?;
        Ok(Self {
            object_id,
            script_synchronization: if (mask & (1 << 0)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
            update_state: if (mask & (1 << 1)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
        })
    }
}

/// `UpdateDayZCreatureAIIncremental(58)` (`DayZCreatureAI`, `op = 2`, `StreamRoute = 2`):
/// 1 mandatory (`objectId`) + 3 optional (`bit 0..2`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateDayZCreatureAIIncrementalMsg {
    pub object_id: u64,
    /// bit 0 (`EntityAI(2)`): `(7, 0)`
    pub script_synchronization: Option<Vec<u8>>,
    /// bit 1 (`DayZCreature(2)`): `(7, 0)`
    pub update_state: Option<Vec<u8>>,
    /// bit 2 (`DayZCreatureAI(2)`): `(7, 0)`
    pub update_state_ai: Option<Vec<u8>>,
}

impl UpdateDayZCreatureAIIncrementalMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = u64::from(self.script_synchronization.is_some())
            | (u64::from(self.update_state.is_some()) << 1)
            | (u64::from(self.update_state_ai.is_some()) << 2);
        write_presence_mask_u64(buf, mask, 3);
        write_uleb128_u64(buf, self.object_id);
        if let Some(ref v) = self.script_synchronization {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.update_state {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.update_state_ai {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 3)?;
        let object_id = rd.read_uleb128_u64()?;
        Ok(Self {
            object_id,
            script_synchronization: if (mask & (1 << 0)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
            update_state: if (mask & (1 << 1)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
            update_state_ai: if (mask & (1 << 2)) != 0 {
                Some(rd.read_byte_array()?)
            } else {
                None
            },
        })
    }
}

/// `UpdatePositionVehicle(37)` (`Vehicle`, `op = 1`): 1 mandatory (`objectId`) + 4 optional (`bit 0..3`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdatePositionVehicleMsg {
    pub object_id: u64,
    /// bit 0: `(4, 4)` `deltaT` (`[0.0, 1.0] -> u8`)
    pub delta_t: Option<f32>,
    /// bit 1: `(9, 0)`
    pub position: Option<[f32; 3]>,
    /// bit 2: `(10, 12)`
    pub orientation: Option<[f32; 9]>,
    /// bit 3: `(2, 1)`
    pub pos_flags: Option<u32>,
}

impl UpdatePositionVehicleMsg {
    #[inline]
    fn opt_mask(&self) -> u64 {
        u64::from(self.delta_t.is_some())
            | (u64::from(self.position.is_some()) << 1)
            | (u64::from(self.orientation.is_some()) << 2)
            | (u64::from(self.pos_flags.is_some()) << 3)
    }

    #[inline]
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        if let (Some(dt), Some(pos), Some(ori), Some(flags)) = (
            self.delta_t,
            self.position,
            self.orientation,
            self.pos_flags,
        ) {
            let q_dt = pack_float_fmt4(dt)?;
            let mat = pack_matrix3_fmt12(&ori)?;
            // Max: 1B mask + 10B oid + 1B dt + 12B pos + 10B mat3 + 5B flags = 39B.
            let mut pkt = [0u8; 40];
            pkt[0] = 0x0F;
            let oid_len = write_uleb128_u64_slice(&mut pkt[1..], self.object_id);
            let p = 1 + oid_len;
            pkt[p] = q_dt;
            pkt[p + 1..p + 5].copy_from_slice(&pos[0].to_le_bytes());
            pkt[p + 5..p + 9].copy_from_slice(&pos[1].to_le_bytes());
            pkt[p + 9..p + 13].copy_from_slice(&pos[2].to_le_bytes());
            pkt[p + 13..p + 23].copy_from_slice(&mat);
            let fl_len = write_uleb128_u64_slice(&mut pkt[p + 23..], u64::from(flags));
            buf.extend_from_slice(&pkt[..p + 23 + fl_len]);
            return Ok(());
        }
        write_presence_mask_u64(buf, self.opt_mask(), 4);
        self.encode_fields_after_mask(buf)
    }

    #[inline]
    fn encode_fields_after_mask(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        if let (Some(dt), Some(pos), Some(ori), Some(flags)) = (
            self.delta_t,
            self.position,
            self.orientation,
            self.pos_flags,
        ) {
            let q_dt = pack_float_fmt4(dt)?;
            let mat = pack_matrix3_fmt12(&ori)?;
            // Max: 10B oid + 1B dt + 12B pos + 10B mat3 + 5B flags = 38B.
            let mut pkt = [0u8; 40];
            let oid_len = write_uleb128_u64_slice(&mut pkt, self.object_id);
            pkt[oid_len] = q_dt;
            pkt[oid_len + 1..oid_len + 5].copy_from_slice(&pos[0].to_le_bytes());
            pkt[oid_len + 5..oid_len + 9].copy_from_slice(&pos[1].to_le_bytes());
            pkt[oid_len + 9..oid_len + 13].copy_from_slice(&pos[2].to_le_bytes());
            pkt[oid_len + 13..oid_len + 23].copy_from_slice(&mat);
            let fl_len = write_uleb128_u64_slice(&mut pkt[oid_len + 23..], u64::from(flags));
            buf.extend_from_slice(&pkt[..oid_len + 23 + fl_len]);
            return Ok(());
        }
        write_uleb128_u64(buf, self.object_id);
        if let Some(v) = self.delta_t {
            buf.push(pack_float_fmt4(v)?);
        }
        if let Some(v) = self.position {
            write_vec3(buf, v, 0)?;
        }
        if let Some(v) = self.orientation {
            let mat = pack_matrix3_fmt12(&v)?;
            buf.extend_from_slice(&mat);
        }
        if let Some(v) = self.pos_flags {
            write_uleb128_u32(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 4)?;
        Self::decode_fields_with_mask(mask, rd)
    }

    fn decode_fields_with_mask(mask: u64, rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let object_id = rd.read_uleb128_u64()?;
        Ok(Self {
            object_id,
            delta_t: if (mask & (1 << 0)) != 0 { Some(rd.read_float(4)?) } else { None },
            position: if (mask & (1 << 1)) != 0 { Some(rd.read_vec3(0)?) } else { None },
            orientation: if (mask & (1 << 2)) != 0 { Some(rd.read_matrix3(12)?) } else { None },
            pos_flags: if (mask & (1 << 3)) != 0 { Some(rd.read_uleb128_u32()?) } else { None },
        })
    }
}

/// `UpdatePositionWeapon(92)` (`Weapon`, `op = 1`, `StreamRoute = 1`):
/// 1 mandatory (`objectId`) + 5 optional (`bit 0..4`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdatePositionWeaponMsg {
    /// Fields `0..3` (`UpdatePositionVehicle(37)`).
    pub vehicle: UpdatePositionVehicleMsg,
    /// bit 4 (`Weapon(1)`): `(19, 0)` `AutoArray<WeaponMuzzle*>`
    pub muzzles: Option<Vec<Vec<u8>>>,
}

impl UpdatePositionWeaponMsg {
    #[inline]
    fn opt_mask(&self) -> u64 {
        self.vehicle.opt_mask() | (u64::from(self.muzzles.is_some()) << 4)
    }

    #[inline]
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_presence_mask_u64(buf, self.opt_mask(), 5);
        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(ref entries) = self.muzzles {
            encode_weapon_muzzles(entries, buf);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 5)?;
        let vehicle = UpdatePositionVehicleMsg::decode_fields_with_mask(mask & 0x0F, rd)?;
        let muzzles = if (mask & (1 << 4)) != 0 {
            Some(decode_weapon_muzzles(rd)?)
        } else {
            None
        };
        Ok(Self { vehicle, muzzles })
    }
}

/// `BacktrackingStateVehicle(38)` (`Vehicle`, `op = 5`): 6 mandatory fields, 0 mask bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct BacktrackingStateVehicleMsg {
    pub object_id: u64,
    pub input_timestamp: u32,
    pub position: [f32; 3],
    pub orientation: [f32; 9],
    pub linear_velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
}

/// `UpdateDayZPlayer(53)` (`DayZPlayer`, `op = 3`): 1 mandatory (`objectId`) + 2 optional (`bit 0..1`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateDayZPlayerMsg {
    pub object_id: u64,
    /// bit 0 (`Man(3)`): `(7, 0)`
    pub update_state: Option<Vec<u8>>,
    /// bit 1 (`DayZPlayer(3)`): `(7, 0)`
    pub input_for_remotes: Option<Vec<u8>>,
}

impl UpdateDayZPlayerMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = u64::from(self.update_state.is_some())
            | (u64::from(self.input_for_remotes.is_some()) << 1);
        write_presence_mask_u64(buf, mask, 2);
        write_uleb128_u64(buf, self.object_id);
        if let Some(ref v) = self.update_state {
            write_byte_array(buf, v);
        }
        if let Some(ref v) = self.input_for_remotes {
            write_byte_array(buf, v);
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 2)?;
        let object_id = rd.read_uleb128_u64()?;
        Ok(Self {
            object_id,
            update_state: if (mask & (1 << 0)) != 0 { Some(rd.read_byte_array()?) } else { None },
            input_for_remotes: if (mask & (1 << 1)) != 0 { Some(rd.read_byte_array()?) } else { None },
        })
    }
}

/// `BacktrackingStateDayZPlayer(54)` (`DayZPlayer`, `op = 5`): 6 mandatory fields, 0 mask bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct BacktrackingStateDayZPlayerMsg {
    pub object_id: u64,
    pub input_timestamp: u32,
    pub position: [f32; 3],
    pub orientation: [f32; 9],
    pub heading: f32,
    pub stance: i32,
}

/// `InteractBuilding(100)`: `building (21, 0)` + `door (2, 2)` ZigZag32, 0 mask bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractBuildingMsg {
    pub building: u64,
    pub door: i32,
}

/// `ScriptRPC(101)`: `rpcType (2, 2)` + `rpcTarget (21, 0)` + `rpcParams (7, 0)`, 0 mask bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRpcMsg {
    pub rpc_type: i32,
    pub rpc_target: u64,
    pub rpc_params: Vec<u8>,
}

impl ScriptRpcMsg {
    pub fn damage_value_sync(player_object_id: u64, value_type: i32, normalized_value: f32) -> Self {
        let mut q = QStreamWriter::with_capacity(8);
        q.write_i32(value_type);
        q.write_f32(normalized_value);
        Self {
            rpc_type: ERPC_DAMAGE_VALUE_SYNC,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn shock(player_object_id: u64, shock_damage: f32) -> Self {
        let mut q = QStreamWriter::with_capacity(4);
        q.write_f32(shock_damage);
        Self {
            rpc_type: ERPC_SHOCK,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn player_stat(player_object_id: u64, stat_type: i32, value: f32) -> Self {
        let mut q = QStreamWriter::with_capacity(8);
        q.write_i32(stat_type);
        q.write_f32(value);
        Self {
            rpc_type: ERPC_PLAYER_STAT,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn sync_display_status(player_object_id: u64, mask_words: &[i32]) -> Self {
        let mut q = QStreamWriter::with_capacity(4 + mask_words.len() * 4);
        q.write_i32_array(mask_words);
        Self {
            rpc_type: ERPC_SYNC_DISPLAY_STATUS,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn symptom_on(player_object_id: u64, symptom_id: i32, uid: i32) -> Self {
        let mut q = QStreamWriter::with_capacity(8);
        q.write_i32(symptom_id);
        q.write_i32(uid);
        Self {
            rpc_type: ERPC_PLAYER_SYMPTOM_ON,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn symptom_off(player_object_id: u64, symptom_id: i32, uid: i32) -> Self {
        let mut q = QStreamWriter::with_capacity(8);
        q.write_i32(symptom_id);
        q.write_i32(uid);
        Self {
            rpc_type: ERPC_PLAYER_SYMPTOM_OFF,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn sync_thermometer(player_object_id: u64, temperature: f32) -> Self {
        let mut q = QStreamWriter::with_capacity(4);
        q.write_f32(temperature);
        Self {
            rpc_type: ERPC_SYNC_THERMOMETER,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn user_action_message(player_object_id: u64, message: &str) -> Self {
        let mut q = QStreamWriter::with_capacity(4 + message.len());
        q.write_string(message);
        Self {
            rpc_type: ERPC_USER_ACTION_MESSAGE,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    /// Global `RPC_SYNC_EVENT(63)` with `ESyncEvent.EntityKill = 1` (`rpcTarget = 0`).
    pub fn sync_entity_kill(
        victim_object_id: u64,
        killer_object_id: u64,
        source_object_id: u64,
        is_headshot: bool,
    ) -> Self {
        let mut q = QStreamWriter::with_capacity(40);
        q.write_i32(SYNC_EVENT_ENTITY_KILL);
        q.write_i32(0); // SyncData.m_SyncInt
        q.write_i32(0); // SyncData.m_ServerPlayerList count = 0
        q.write_object(victim_object_id);
        q.write_object(killer_object_id);
        q.write_object(source_object_id);
        q.write_bool(is_headshot);
        Self {
            rpc_type: ERPC_SYNC_EVENT,
            rpc_target: 0,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn write_note(paper_object_id: u64, text: &str) -> Self {
        let mut q = QStreamWriter::with_capacity(4 + text.len());
        q.write_string(text);
        Self {
            rpc_type: ERPC_WRITE_NOTE,
            rpc_target: paper_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn init_set_quickbar(player_object_id: u64, shortcuts: &[(u64, i32)]) -> Self {
        let mut q = QStreamWriter::with_capacity(4 + shortcuts.len() * 12);
        q.write_i32(shortcuts.len() as i32);
        for &(entity_oid, slot) in shortcuts {
            q.write_object(entity_oid);
            q.write_i32(slot);
        }
        Self {
            rpc_type: ERPC_INIT_SET_QUICKBAR,
            rpc_target: player_object_id,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn sound_helicrash(pos: [f32; 3], soundset_hash: i32) -> Self {
        let mut q = QStreamWriter::with_capacity(20);
        q.write_bool(true);
        q.write_vec3(pos);
        q.write_i32(soundset_hash);
        Self {
            rpc_type: ERPC_SOUND_HELICRASH,
            rpc_target: 0,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn sound_artillery(pos: [f32; 3]) -> Self {
        let mut q = QStreamWriter::with_capacity(12);
        q.write_vec3(pos);
        Self {
            rpc_type: ERPC_SOUND_ARTILLERY,
            rpc_target: 0,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn sound_contamination(pos: [f32; 3]) -> Self {
        let mut q = QStreamWriter::with_capacity(12);
        q.write_vec3(pos);
        Self {
            rpc_type: ERPC_SOUND_CONTAMINATION,
            rpc_target: 0,
            rpc_params: q.into_bytes(),
        }
    }

    pub fn code_lock_response(lock_object_id: u64, accepted: bool) -> Self {
        let mut q = QStreamWriter::with_capacity(4);
        q.write_bool(accepted);
        Self {
            rpc_type: ERPC_CODE_LOCK_RESPONSE,
            rpc_target: lock_object_id,
            rpc_params: q.into_bytes(),
        }
    }
}

/// `SyncJuncture(30)` (`0x140890B50`, all `a6 = 0` -> 0 mask bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncJunctureMsg {
    pub juncture_id: u32,
    pub params: Vec<u8>,
}

impl SyncJunctureMsg {
    /// Validate the registered Params layout before accepting an echo.
    /// Inventory location and hand-event tails have separate, command-specific
    /// codecs. A valid prefix never authorizes an inventory mutation.
    pub fn validate_params(&self) -> Result<(), WireError> {
        use ParamKind::*;
        enum ParamKind { Int, Float, Bool, Object }
        let layout: &[ParamKind] = match self.juncture_id {
            SJ_DAMAGE_HIT => &[Int, Float, Float, Bool, Bool],
            SJ_INJURY => &[Bool, Int],
            SJ_ACTION_INTERRUPT | SJ_INVENTORY_REPAIR | SJ_WEAPON_RAISE_COMPLETED | SJ_ADS_RESET => &[],
            SJ_PLAYER_STATES => &[Int, Int, Int, Float],
            SJ_QUICKBAR_SET_SHORTCUT => &[Object, Int, Bool],
            SJ_INVENTORY | SJ_INVENTORY_FAILURE | SJ_PLAYER_ADD_MODIFIER => &[Int, Int],
            SJ_ACTION_ACK_ACCEPT | SJ_ACTION_ACK_REJECT | SJ_WEAPON_ACTION_ACK_ACCEPT
            | SJ_WEAPON_ACTION_ACK_REJECT | SJ_PLAYER_FB_MODIFIER | SJ_BROKEN_LEGS => &[Int],
            SJ_WEAPON_SET_JAMMING_CHANCE | SJ_KURU_REQUEST | SJ_SHOCK => &[Float],
            SJ_UNCONSCIOUSNESS | SJ_WEAPON_LIFT => &[Bool],
            SJ_DEATH => &[Int, Float],
            SJ_GESTURE_REQUEST => &[Int, Int, Int, Bool],
            SJ_DELETE_ITEM => &[Object],
            SJ_STAMINA => &[Float, Float, Bool],
            SJ_STAMINA_MISC => &[Float, Float],
            other => return Err(WireError::InvalidMessageType(other)),
        };
        let mut rd = ParamsReader::new(&self.params);
        for field in layout {
            match field {
                Int => { rd.read_int()?; }
                Float => {
                    if !rd.read_float()?.is_finite() {
                        return Err(WireError::NonFiniteFloat);
                    }
                }
                Bool => { rd.read_bool()?; }
                Object => { rd.read_network_id()?; }
            }
        }
        if self.juncture_id == SJ_INVENTORY_FAILURE && rd.is_empty() {
            return Err(WireError::Truncated);
        }
        if !rd.is_empty() && !matches!(self.juncture_id, SJ_INVENTORY | SJ_INVENTORY_FAILURE) {
            return Err(WireError::InvalidCount(rd.remaining()));
        }
        Ok(())
    }

    /// Build `SJ_DELETE_ITEM(20)` (`DayZPlayerSyncJunctures.c:356-362`) deleting an item from
    /// a player's hands/inventory on the client.
    pub fn delete_item(item_oid: u64) -> Self {
        let mut pw = ParamsWriter::with_capacity(10);
        pw.write_network_id(item_oid);
        Self {
            juncture_id: SJ_DELETE_ITEM,
            params: pw.into_bytes(),
        }
    }

    /// Build `SJ_WEAPON_ACTION_ACK_ACCEPT(8)` or `SJ_WEAPON_ACTION_ACK_REJECT(9)`.
    pub fn weapon_action_ack(ack_id: i32, accept: bool) -> Self {
        let mut pw = ParamsWriter::with_capacity(5);
        pw.write_int(ack_id);
        Self {
            juncture_id: if accept {
                SJ_WEAPON_ACTION_ACK_ACCEPT
            } else {
                SJ_WEAPON_ACTION_ACK_REJECT
            },
            params: pw.into_bytes(),
        }
    }

    /// Build `SJ_WEAPON_SET_JAMMING_CHANCE(10)`.
    pub fn weapon_jam_chance(jam_chance: f32) -> Result<Self, WireError> {
        let mut pw = ParamsWriter::with_capacity(5);
        pw.write_float(jam_chance)?;
        Ok(Self {
            juncture_id: SJ_WEAPON_SET_JAMMING_CHANCE,
            params: pw.into_bytes(),
        })
    }

    /// Build `SJ_UNCONSCIOUSNESS(11)` (`DayZPlayerSyncJunctures.c:168-174`).
    pub fn unconsciousness(enable: bool) -> Self {
        let mut pw = ParamsWriter::with_capacity(2);
        pw.write_bool(enable);
        Self {
            juncture_id: SJ_UNCONSCIOUSNESS,
            params: pw.into_bytes(),
        }
    }

    /// Build `SJ_BROKEN_LEGS(21)` (`ReadBrokenLegsParamsEx`: `(currentState: i32)`).
    pub fn broken_legs(current_state: i32) -> Self {
        let mut pw = ParamsWriter::with_capacity(5);
        pw.write_int(current_state);
        Self {
            juncture_id: SJ_BROKEN_LEGS,
            params: pw.into_bytes(),
        }
    }

    /// Build `SJ_SHOCK(22)` (`DayZPlayerSyncJunctures.c:413-419`).
    pub fn shock(shock_value: f32) -> Result<Self, WireError> {
        let mut pw = ParamsWriter::with_capacity(5);
        pw.write_float(shock_value)?;
        Ok(Self {
            juncture_id: SJ_SHOCK,
            params: pw.into_bytes(),
        })
    }

    /// Build `SJ_KURU_REQUEST(15)` (`DayZPlayerSyncJunctures.c:313-318`).
    pub fn kuru_request(amount: f32) -> Result<Self, WireError> {
        let mut pw = ParamsWriter::with_capacity(5);
        pw.write_float(amount)?;
        Ok(Self {
            juncture_id: SJ_KURU_REQUEST,
            params: pw.into_bytes(),
        })
    }

    /// Build `SJ_DAMAGE_HIT(0)` (`ReadDamageHitParamsEx` / `SyncHitInfo`: 5 fields).
    pub fn damage_hit(
        anim_type: i32,
        hit_dir: f32,
        health_damage: f32,
        fullbody: bool,
        has_source: bool,
    ) -> Result<Self, WireError> {
        let mut pw = ParamsWriter::with_capacity(18);
        pw.write_int(anim_type);
        pw.write_float(hit_dir)?;
        pw.write_float(health_damage)?;
        pw.write_bool(fullbody);
        pw.write_bool(has_source);
        Ok(Self {
            juncture_id: SJ_DAMAGE_HIT,
            params: pw.into_bytes(),
        })
    }

    /// Build `SJ_INJURY(1)` (`DayZPlayerSyncJunctures.c:144-150`).
    pub fn injury(enable: bool, level: i32) -> Self {
        let mut pw = ParamsWriter::with_capacity(7);
        pw.write_bool(enable);
        pw.write_int(level);
        Self {
            juncture_id: SJ_INJURY,
            params: pw.into_bytes(),
        }
    }
}

/// `ImpactEffects(26 | 27 | 28)`: projectile/explosion/melee surface impact & hit effect event.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImpactEffectsMsg {
    pub msg_type: u32,
    pub sources: Vec<u64>,
    pub direct_hit_oid: u64,
    pub component_index: i32,
    pub ammo_type: String,
    pub surface: String,
    pub is_water: bool,
    /// Present on all 3 impact variants (`26`, `27`, `28`), `(9, 0)`.
    pub pos: Option<[f32; 3]>,
    /// `27` (`FirearmEffects`) field [6] `(9, 0)`.
    pub exit_pos: Option<[f32; 3]>,
    /// Present on all 3 impact variants (`26` [7], `27` [7], `28` [6]), `(9, 0)`.
    pub surf_normal: Option<[f32; 3]>,
    /// `26` [8] & `27` [8], `(9, 0)`.
    pub in_speed: Option<[f32; 3]>,
    /// `27` [9], `(9, 0)`.
    pub out_speed: Option<[f32; 3]>,
    /// `27` [10], `(0, 0)`.
    pub deflected: bool,
    /// `26` [9], `(4, 8)`.
    pub energy_factor: f32,
    /// `26` [10], `(4, 4)`.
    pub explosion_factor: f32,
    /// `26` [11], `(4, 0)`.
    pub surface_noise_multiplier: f32,
}

impl ImpactEffectsMsg {
    pub fn has_sources(&self) -> bool {
        self.msg_type == MSG_IMPACT_EFFECTS_SOURCES
    }

    pub fn has_pos(&self) -> bool {
        matches!(
            self.msg_type,
            MSG_IMPACT_EFFECTS_SOURCES | MSG_IMPACT_EFFECTS_27 | MSG_IMPACT_EFFECTS_28
        )
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        if !self.has_pos() {
            return Err(WireError::InvalidMessageType(self.msg_type));
        }
        if self.has_sources() {
            write_uleb128_u64(buf, self.sources.len() as u64);
            for &s in &self.sources {
                write_uleb128_u64(buf, s);
            }
        }
        write_uleb128_u64(buf, self.direct_hit_oid);
        buf.extend_from_slice(&self.component_index.to_le_bytes());
        write_rstring(buf, &self.ammo_type, 2)?;
        write_rstring(buf, &self.surface, 2)?;
        buf.push(u8::from(self.is_water));
        write_vec3(buf, self.pos.unwrap_or([0.0; 3]), 0)?;
        match self.msg_type {
            MSG_IMPACT_EFFECTS_SOURCES => {
                write_vec3(buf, self.surf_normal.unwrap_or([0.0, 1.0, 0.0]), 0)?;
                write_vec3(buf, self.in_speed.unwrap_or([0.0; 3]), 0)?;
                write_float(buf, self.energy_factor, 8)?;
                write_float(buf, self.explosion_factor, 4)?;
                write_float(buf, self.surface_noise_multiplier, 0)?;
            }
            MSG_IMPACT_EFFECTS_27 => {
                write_vec3(buf, self.exit_pos.unwrap_or([0.0; 3]), 0)?;
                write_vec3(buf, self.surf_normal.unwrap_or([0.0, 1.0, 0.0]), 0)?;
                write_vec3(buf, self.in_speed.unwrap_or([0.0; 3]), 0)?;
                write_vec3(buf, self.out_speed.unwrap_or([0.0; 3]), 0)?;
                buf.push(u8::from(self.deflected));
            }
            _ => {
                write_vec3(buf, self.surf_normal.unwrap_or([0.0, 1.0, 0.0]), 0)?;
            }
        }
        Ok(())
    }

    fn decode(msg_type: u32, rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let sources = if msg_type == MSG_IMPACT_EFFECTS_SOURCES {
            let cnt = rd.read_uleb128_usize()?;
            rd.checked_array_len(cnt, 1)?;
            let mut out = Vec::with_capacity(cnt);
            for _ in 0..cnt {
                out.push(rd.read_uleb128_u64()?);
            }
            out
        } else {
            Vec::new()
        };
        let direct_hit_oid = rd.read_uleb128_u64()?;
        let component_index = rd.read_i32_le()?;
        let ammo_type = read_rstring(rd, 2)?;
        let surface = read_rstring(rd, 2)?;
        let is_water = rd.read_bool()?;
        let pos = Some(read_vec3(rd, 0)?);
        let mut msg = Self {
            msg_type,
            sources,
            direct_hit_oid,
            component_index,
            ammo_type,
            surface,
            is_water,
            pos,
            ..Default::default()
        };
        match msg_type {
            MSG_IMPACT_EFFECTS_SOURCES => {
                msg.surf_normal = Some(read_vec3(rd, 0)?);
                msg.in_speed = Some(read_vec3(rd, 0)?);
                msg.energy_factor = read_float(rd, 8)?;
                msg.explosion_factor = read_float(rd, 4)?;
                msg.surface_noise_multiplier = read_float(rd, 0)?;
            }
            MSG_IMPACT_EFFECTS_27 => {
                msg.exit_pos = Some(read_vec3(rd, 0)?);
                msg.surf_normal = Some(read_vec3(rd, 0)?);
                msg.in_speed = Some(read_vec3(rd, 0)?);
                msg.out_speed = Some(read_vec3(rd, 0)?);
                msg.deflected = rd.read_bool()?;
            }
            _ => {
                msg.surf_normal = Some(read_vec3(rd, 0)?);
            }
        }
        Ok(msg)
    }
}

/// `FireWeapon(29)` (`0x140885400`): client/server firearm discharge notification.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FireWeaponMsg {
    pub weapon_oid: u64,
    pub weapon_type: String,
    pub muzzle: i32,
    pub mode: i32,
    pub pos: [f32; 3],
    pub weapon_sound_ext_index: i32,
    pub shooter_inside_building: bool,
    pub shooter_inside_vehicle: bool,
    pub obstruction: f32,
    pub occlusion: f32,
}

impl FireWeaponMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_uleb128_u64(buf, self.weapon_oid);
        write_rstring(buf, &self.weapon_type, 2)?;
        write_zigzag_i32(buf, self.muzzle);
        write_zigzag_i32(buf, self.mode);
        write_vec3(buf, self.pos, 0)?;
        write_zigzag_i32(buf, self.weapon_sound_ext_index);
        buf.push(u8::from(self.shooter_inside_building));
        buf.push(u8::from(self.shooter_inside_vehicle));
        write_float(buf, self.obstruction, 0)?;
        write_float(buf, self.occlusion, 0)?;
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            weapon_oid: rd.read_uleb128_u64()?,
            weapon_type: read_rstring(rd, 2)?,
            muzzle: rd.read_zigzag_i32()?,
            mode: rd.read_zigzag_i32()?,
            pos: read_vec3(rd, 0)?,
            weapon_sound_ext_index: rd.read_zigzag_i32()?,
            shooter_inside_building: rd.read_bool()?,
            shooter_inside_vehicle: rd.read_bool()?,
            obstruction: read_float(rd, 0)?,
            occlusion: read_float(rd, 0)?,
        })
    }
}

/// `FirearmDamage(113)` (`13` fields, `StreamRoute = -1`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FirearmDamageMsg {
    pub target_oid: u64,
    pub components: Vec<u32>,
    pub proxies: Vec<u32>,
    pub packed_flags: u32,
    pub hit_obj_pos: [f32; 3],
    pub hit_obj_rot_raw: u32,
    pub in_pos: [f32; 3],
    pub in_speed: [f32; 3],
    pub out_pos: [f32; 3],
    pub out_speed: [f32; 3],
    pub surf_normal_raw: u32,
    pub surface: String,
    pub hit_sound: u32,
}

impl FirearmDamageMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_uleb128_u64(buf, self.target_oid);
        write_uleb128_u64(buf, self.components.len() as u64);
        for &c in &self.components {
            write_uleb128_u32(buf, c);
        }
        write_uleb128_u64(buf, self.proxies.len() as u64);
        for &p in &self.proxies {
            write_uleb128_u32(buf, p);
        }
        write_uleb128_u32(buf, self.packed_flags);
        write_vec3(buf, self.hit_obj_pos, 0)?;
        buf.extend_from_slice(&self.hit_obj_rot_raw.to_le_bytes());
        write_vec3(buf, self.in_pos, 0)?;
        write_vec3(buf, self.in_speed, 0)?;
        write_vec3(buf, self.out_pos, 0)?;
        write_vec3(buf, self.out_speed, 0)?;
        buf.extend_from_slice(&self.surf_normal_raw.to_le_bytes());
        write_rstring(buf, &self.surface, 2)?;
        write_uleb128_u32(buf, self.hit_sound);
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let target_oid = rd.read_uleb128_u64()?;
        let comp_cnt = rd.read_uleb128_usize()?;
        rd.checked_array_len(comp_cnt, 1)?;
        let mut components = Vec::with_capacity(comp_cnt);
        for _ in 0..comp_cnt {
            components.push(rd.read_uleb128_u32()?);
        }
        let proxy_cnt = rd.read_uleb128_usize()?;
        rd.checked_array_len(proxy_cnt, 1)?;
        let mut proxies = Vec::with_capacity(proxy_cnt);
        for _ in 0..proxy_cnt {
            proxies.push(rd.read_uleb128_u32()?);
        }
        let packed_flags = rd.read_uleb128_u32()?;
        let hit_obj_pos = read_vec3(rd, 0)?;
        let hit_obj_rot_raw = rd.read_u32_le()?;
        let in_pos = read_vec3(rd, 0)?;
        let in_speed = read_vec3(rd, 0)?;
        let out_pos = read_vec3(rd, 0)?;
        let out_speed = read_vec3(rd, 0)?;
        let surf_normal_raw = rd.read_u32_le()?;
        let surface = read_rstring(rd, 2)?;
        let hit_sound = rd.read_uleb128_u32()?;
        Ok(Self {
            target_oid,
            components,
            proxies,
            packed_flags,
            hit_obj_pos,
            hit_obj_rot_raw,
            in_pos,
            in_speed,
            out_pos,
            out_speed,
            surf_normal_raw,
            surface,
            hit_sound,
        })
    }
}

/// `ShotEvent(110)` embedded inside `ShotEventBatch(111)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShotEventMsg {
    pub source_oid: u64,
    pub projectile_id: [u8; 6],
    pub terminate: bool,
    pub simulation_time: u32,
    pub in_pos: [f32; 3],
    pub in_speed: [f32; 3],
    pub out_pos: [f32; 3],
    pub out_speed: [f32; 3],
    pub hits: Vec<Option<FirearmDamageMsg>>,
}

impl ShotEventMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_uleb128_u64(buf, self.source_oid);
        buf.extend_from_slice(&self.projectile_id);
        buf.push(u8::from(self.terminate));
        write_uleb128_u32(buf, self.simulation_time);
        write_vec3(buf, self.in_pos, 0)?;
        write_vec3(buf, self.in_speed, 0)?;
        write_vec3(buf, self.out_pos, 0)?;
        write_vec3(buf, self.out_speed, 0)?;
        write_uleb128_u64(buf, self.hits.len() as u64);
        for hit_opt in &self.hits {
            match hit_opt {
                None => buf.push(0),
                Some(hit) => {
                    buf.push(1);
                    write_uleb128_u32(buf, MSG_FIREARM_DAMAGE);
                    hit.encode(buf)?;
                }
            }
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let source_oid = rd.read_uleb128_u64()?;
        let pid_slice = rd.read_bytes(6)?;
        let mut projectile_id = [0u8; 6];
        projectile_id.copy_from_slice(pid_slice);
        let terminate = rd.read_bool()?;
        let simulation_time = rd.read_uleb128_u32()?;
        let in_pos = read_vec3(rd, 0)?;
        let in_speed = read_vec3(rd, 0)?;
        let out_pos = read_vec3(rd, 0)?;
        let out_speed = read_vec3(rd, 0)?;
        let hit_cnt = rd.read_uleb128_usize()?;
        rd.checked_array_len(hit_cnt, 1)?;
        let mut hits = Vec::with_capacity(hit_cnt);
        for _ in 0..hit_cnt {
            let present = rd.read_bool()?;
            if !present {
                hits.push(None);
                continue;
            }
            let hit_eid = rd.read_uleb128_u32()?;
            if hit_eid != MSG_FIREARM_DAMAGE {
                return Err(WireError::InvalidMessageType(hit_eid));
            }
            hits.push(Some(FirearmDamageMsg::decode(rd)?));
        }
        Ok(Self {
            source_oid,
            projectile_id,
            terminate,
            simulation_time,
            in_pos,
            in_speed,
            out_pos,
            out_speed,
            hits,
        })
    }
}

/// `ShotEventBatch(111)`: client/server projectile trajectory & hit-registration batch.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShotEventBatchMsg {
    pub response: bool,
    pub events: Vec<Option<ShotEventMsg>>,
}

impl ShotEventBatchMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        buf.push(u8::from(self.response));
        write_uleb128_u64(buf, self.events.len() as u64);
        for ev_opt in &self.events {
            match ev_opt {
                None => buf.push(0),
                Some(ev) => {
                    buf.push(1);
                    write_uleb128_u32(buf, MSG_SHOT_EVENT);
                    ev.encode(buf)?;
                }
            }
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let response = rd.read_bool()?;
        let ev_cnt = rd.read_uleb128_usize()?;
        rd.checked_array_len(ev_cnt, 1)?;
        let mut events = Vec::with_capacity(ev_cnt);
        for _ in 0..ev_cnt {
            let present = rd.read_bool()?;
            if !present {
                events.push(None);
                continue;
            }
            let sub_eid = rd.read_uleb128_u32()?;
            if sub_eid != MSG_SHOT_EVENT {
                return Err(WireError::InvalidMessageType(sub_eid));
            }
            events.push(Some(ShotEventMsg::decode(rd)?));
        }
        Ok(Self { response, events })
    }
}

/// `CreateObjectDestructed(42)`: `1` mandatory (`objectId`) + `18` optional (`Vehicle(0..15)`,
/// bit `16` `destroy: NetworkId`, bit `17` `timeToLive: f32`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CreateObjectDestructedMsg {
    pub vehicle: CreateVehicleMsg,
    /// bit 16 (`(21, 0)`): `destroy` single `NetworkId`
    pub destroy: Option<u64>,
    /// bit 17 (`(4, 0)`): `timeToLive`
    pub time_to_live: Option<f32>,
}

impl CreateObjectDestructedMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let mask = self.vehicle.opt_mask()
            | (u64::from(self.destroy.is_some()) << 16)
            | (u64::from(self.time_to_live.is_some()) << 17);
        write_presence_mask_u64(buf, mask, 18);
        self.vehicle.encode_fields_after_mask(buf)?;
        if let Some(id) = self.destroy {
            write_network_id(buf, id, 0)?;
        }
        if let Some(ttl) = self.time_to_live {
            write_float(buf, ttl, 0)?;
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let mask = read_presence_mask_u64(rd, 18)?;
        let vehicle = CreateVehicleMsg::decode_fields_with_mask(mask & 0xFFFF, rd)?;
        let destroy = if (mask & (1 << 16)) != 0 {
            Some(rd.read_network_id(0)?)
        } else {
            None
        };
        let time_to_live = if (mask & (1 << 17)) != 0 {
            Some(read_float(rd, 0)?)
        } else {
            None
        };
        Ok(Self {
            vehicle,
            destroy,
            time_to_live,
        })
    }
}

/// `InventoryCommand(122)`: `object (21, 0)` + `buff (7, 0)` (exactly 2 fields in `.423`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryCommandMsg {
    pub object: u64,
    pub buff: Vec<u8>,
}

/// `LogoutRequest(132)`: `type (2, 0)` `i32` LE, 0 mask bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoutRequestMsg {
    pub logout_type: i32,
}

/// `LogoutResponse(133)`: `time (2, 0)` `i32` LE, 0 mask bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoutResponseMsg {
    pub time: i32,
}

/// Deterministically merge base mission addOn identifiers with extra `-mod=` / server addOn
/// entries in `O(n)` time, preserving first-seen order, trimming whitespace, skipping empty
/// strings, and deduplicating case-insensitively.
pub fn merge_addon_lists<I, S>(base: &[String], extra: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut extra_iter = extra.into_iter();
    let (_, extra_hi) = extra_iter.size_hint();
    let cap = base.len() + extra_hi.unwrap_or(0);
    let mut out = Vec::with_capacity(cap);
    let mut seen = HashSet::with_capacity(cap);
    let mut push_unique = |raw: &str| {
        for part in raw.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_ascii_lowercase()) {
                out.push(trimmed.to_owned());
            }
        }
    };
    for addon in base {
        push_unique(addon);
    }
    for addon in &mut extra_iter {
        push_unique(addon.as_ref());
    }
    out
}

/// Deterministically merge mission `addOns` entries with modded addOn identifiers for
/// `MissionHeader.addOns`, preserving first-seen order and deduplicating case-insensitively.
#[inline]
pub fn merge_mission_addons(base: &[String], mod_addons: &[String]) -> Vec<String> {
    merge_addon_lists(base, mod_addons)
}

/// `MissionHeader(20)` (`op = -1`, `0` mask bytes): 29 unconditional fields (`§3.1`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MissionHeaderMsg {
    pub game_type: String,
    pub island: String,
    pub name: String,
    pub description: String,
    pub file_name: String,
    pub file_dir: String,
    pub file_size_l: u32,
    pub file_size_h: u32,
    pub file_crc: u32,
    pub create_players: bool,
    pub disabled_ai: bool,
    pub update_only: bool,
    pub add_ons: Vec<String>,
    pub estimated_end_time: u32,
    pub force_camera_type: i32,
    pub disable_crosshair: i32,
    pub enabled_mouse_and_keyboard: i32,
    pub environment_time_mul: f32,
    pub environment_night_time_mul: f32,
    pub random_seed: i32,
    pub default_visibility: f32,
    pub default_object_view_distance: f32,
    pub ping_warning: i32,
    pub ping_critical: i32,
    pub server_fps_warning: f32,
    pub maximum_client_inputs: i32,
    pub enable_new_car_networking: bool,
    pub enable_ragdolls: i32,
    pub logout_after_cancel_timeout: i32,
}

impl MissionHeaderMsg {
    /// Merge extra `-mod=` / active addOn identifiers into [`Self::add_ons`] cleanly in place.
    pub fn merge_addons<I, S>(&mut self, extra: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.add_ons = merge_addon_lists(&self.add_ons, extra);
    }

    /// Builder returning this header with extra `-mod=` / active addOn identifiers merged cleanly.
    pub fn with_extra_addons<I, S>(mut self, extra: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.merge_addons(extra);
        self
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_rstring(buf, &self.game_type, 0)?;
        write_rstring(buf, &self.island, 0)?;
        write_sized_rstring(buf, &self.name, 0)?;
        write_sized_rstring(buf, &self.description, 0)?;
        write_rstring(buf, &self.file_name, 0)?;
        write_rstring(buf, &self.file_dir, 0)?;
        buf.extend_from_slice(&self.file_size_l.to_le_bytes());
        buf.extend_from_slice(&self.file_size_h.to_le_bytes());
        buf.extend_from_slice(&self.file_crc.to_le_bytes());
        buf.push(u8::from(self.create_players));
        buf.push(u8::from(self.disabled_ai));
        buf.push(u8::from(self.update_only));
        write_uleb128_u64(buf, self.add_ons.len() as u64);
        for addon in &self.add_ons {
            write_rstring(buf, addon, 0)?;
        }
        buf.extend_from_slice(&self.estimated_end_time.to_le_bytes());
        write_int(buf, self.force_camera_type, 0)?;
        write_int(buf, self.disable_crosshair, 0)?;
        write_int(buf, self.enabled_mouse_and_keyboard, 0)?;
        write_float(buf, self.environment_time_mul, 0)?;
        write_float(buf, self.environment_night_time_mul, 0)?;
        write_int(buf, self.random_seed, 0)?;
        write_float(buf, self.default_visibility, 0)?;
        write_float(buf, self.default_object_view_distance, 0)?;
        write_int(buf, self.ping_warning, 0)?;
        write_int(buf, self.ping_critical, 0)?;
        write_float(buf, self.server_fps_warning, 0)?;
        write_int(buf, self.maximum_client_inputs, 0)?;
        buf.push(u8::from(self.enable_new_car_networking));
        write_int(buf, self.enable_ragdolls, 0)?;
        write_int(buf, self.logout_after_cancel_timeout, 0)?;
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let game_type = read_rstring(rd, 0)?;
        let island = read_rstring(rd, 0)?;
        let name = read_sized_rstring(rd, 0)?;
        let description = read_sized_rstring(rd, 0)?;
        let file_name = read_rstring(rd, 0)?;
        let file_dir = read_rstring(rd, 0)?;
        let file_size_l = rd.read_u32_le()?;
        let file_size_h = rd.read_u32_le()?;
        let file_crc = rd.read_u32_le()?;
        let create_players = rd.read_bool()?;
        let disabled_ai = rd.read_bool()?;
        let update_only = rd.read_bool()?;
        let addon_count = rd.read_uleb128_usize()?;
        rd.checked_array_len(addon_count, 1)?;
        let mut add_ons = Vec::with_capacity(addon_count);
        for _ in 0..addon_count {
            add_ons.push(read_rstring(rd, 0)?);
        }
        Ok(Self {
            game_type,
            island,
            name,
            description,
            file_name,
            file_dir,
            file_size_l,
            file_size_h,
            file_crc,
            create_players,
            disabled_ai,
            update_only,
            add_ons,
            estimated_end_time: rd.read_u32_le()?,
            force_camera_type: rd.read_int(0)?,
            disable_crosshair: rd.read_int(0)?,
            enabled_mouse_and_keyboard: rd.read_int(0)?,
            environment_time_mul: read_float(rd, 0)?,
            environment_night_time_mul: read_float(rd, 0)?,
            random_seed: rd.read_int(0)?,
            default_visibility: read_float(rd, 0)?,
            default_object_view_distance: read_float(rd, 0)?,
            ping_warning: rd.read_int(0)?,
            ping_critical: rd.read_int(0)?,
            server_fps_warning: read_float(rd, 0)?,
            maximum_client_inputs: rd.read_int(0)?,
            enable_new_car_networking: rd.read_bool()?,
            enable_ragdolls: rd.read_int(0)?,
            logout_after_cancel_timeout: rd.read_int(0)?,
        })
    }
}

/// `MissionParams(68)` (`op = -2`, `0` mask bytes): 4 unconditional fields (`§3.2`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MissionParamsMsg {
    pub param1: f32,
    pub param2: f32,
    pub params_array: Vec<f32>,
    pub update_only: bool,
}

impl MissionParamsMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_float(buf, self.param1, 0)?;
        write_float(buf, self.param2, 0)?;
        write_f32_array(buf, &self.params_array, 0)?;
        buf.push(u8::from(self.update_only));
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            param1: read_float(rd, 0)?,
            param2: read_float(rd, 0)?,
            params_array: rd.read_f32_array(0)?,
            update_only: rd.read_bool()?,
        })
    }
}

/// `ServerTime(85)` (`op = -2`, `0` mask bytes): 8 unconditional fields (`§3.3`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerTimeMsg {
    pub time: i32,
    pub end_time: i32,
    pub time_content: Vec<u8>,
    pub time_on_server: u32,
    pub simulation_timestamp: i32,
    pub water_time: f32,
    pub physics_timestamp: i32,
    pub initial: bool,
}

impl ServerTimeMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_int(buf, self.time, 0)?;
        write_int(buf, self.end_time, 0)?;
        write_byte_array(buf, &self.time_content);
        buf.extend_from_slice(&self.time_on_server.to_le_bytes());
        write_int(buf, self.simulation_timestamp, 0)?;
        write_float(buf, self.water_time, 0)?;
        write_int(buf, self.physics_timestamp, 0)?;
        buf.push(u8::from(self.initial));
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            time: rd.read_int(0)?,
            end_time: rd.read_int(0)?,
            time_content: rd.read_byte_array()?,
            time_on_server: rd.read_u32_le()?,
            simulation_timestamp: rd.read_int(0)?,
            water_time: read_float(rd, 0)?,
            physics_timestamp: rd.read_int(0)?,
            initial: rd.read_bool()?,
        })
    }
}

/// `WeatherPropertyInit(128)` (`op = -2`, `0` mask bytes): 13 unconditional fields (`§3.4`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WeatherPropertyInitMsg {
    pub actual: f32,
    pub min: f32,
    pub max: f32,
    pub forecast: f32,
    pub forecast_min_delta: f32,
    pub forecast_max_delta: f32,
    pub time_min_delta: f32,
    pub time_max_delta: f32,
    pub time_next_change: f32,
    pub time_duration: f32,
    /// Quantized `(4, 4)` (`1B [0.0..=1.0]`).
    pub threshold_min: f32,
    /// Quantized `(4, 4)` (`1B [0.0..=1.0]`).
    pub threshold_max: f32,
    pub threshold_time: f32,
}

impl WeatherPropertyInitMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_float(buf, self.actual, 0)?;
        write_float(buf, self.min, 0)?;
        write_float(buf, self.max, 0)?;
        write_float(buf, self.forecast, 0)?;
        write_float(buf, self.forecast_min_delta, 0)?;
        write_float(buf, self.forecast_max_delta, 0)?;
        write_float(buf, self.time_min_delta, 0)?;
        write_float(buf, self.time_max_delta, 0)?;
        write_float(buf, self.time_next_change, 0)?;
        write_float(buf, self.time_duration, 0)?;
        write_float(buf, self.threshold_min, 4)?;
        write_float(buf, self.threshold_max, 4)?;
        write_float(buf, self.threshold_time, 0)?;
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            actual: read_float(rd, 0)?,
            min: read_float(rd, 0)?,
            max: read_float(rd, 0)?,
            forecast: read_float(rd, 0)?,
            forecast_min_delta: read_float(rd, 0)?,
            forecast_max_delta: read_float(rd, 0)?,
            time_min_delta: read_float(rd, 0)?,
            time_max_delta: read_float(rd, 0)?,
            time_next_change: read_float(rd, 0)?,
            time_duration: read_float(rd, 0)?,
            threshold_min: read_float(rd, 4)?,
            threshold_max: read_float(rd, 4)?,
            threshold_time: read_float(rd, 0)?,
        })
    }
}

/// `WeatherInit(123)` (`op = -2`, `0` mask bytes): 19 unconditional fields (`§3.4`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherInitMsg {
    pub player: i32,
    pub overcast: WeatherPropertyInitMsg,
    pub fog: WeatherPropertyInitMsg,
    pub rain: WeatherPropertyInitMsg,
    pub snowfall: WeatherPropertyInitMsg,
    pub wind_direction: WeatherPropertyInitMsg,
    pub wind_magnitude: WeatherPropertyInitMsg,
    pub vol_fog_height_density: WeatherPropertyInitMsg,
    pub vol_fog_distance_density: WeatherPropertyInitMsg,
    pub vol_fog_height_bias: WeatherPropertyInitMsg,
    pub sandstorm_magnitude: WeatherPropertyInitMsg,
    pub sandstorm_position: WeatherPropertyInitMsg,
    pub weather_time: f32,
    pub storm_density: f32,
    pub storm_threshold: f32,
    pub lightning_timeout: f32,
    pub wind_fn_speed: f32,
    pub wind_fn_min: f32,
    pub wind_fn_max: f32,
}

impl Default for WeatherInitMsg {
    fn default() -> Self {
        Self {
            player: 0,
            overcast: WeatherPropertyInitMsg::default(),
            fog: WeatherPropertyInitMsg::default(),
            rain: WeatherPropertyInitMsg::default(),
            snowfall: WeatherPropertyInitMsg::default(),
            wind_direction: WeatherPropertyInitMsg::default(),
            wind_magnitude: WeatherPropertyInitMsg::default(),
            vol_fog_height_density: WeatherPropertyInitMsg::default(),
            vol_fog_distance_density: WeatherPropertyInitMsg::default(),
            vol_fog_height_bias: WeatherPropertyInitMsg::default(),
            sandstorm_magnitude: WeatherPropertyInitMsg::default(),
            sandstorm_position: WeatherPropertyInitMsg::default(),
            weather_time: 0.0,
            storm_density: 0.0,
            storm_threshold: 0.0,
            lightning_timeout: 0.0,
            wind_fn_speed: 1.0,
            wind_fn_min: 0.0,
            wind_fn_max: 1.0,
        }
    }
}

impl WeatherInitMsg {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_int(buf, self.player, 0)?;
        for prop in [
            &self.overcast,
            &self.fog,
            &self.rain,
            &self.snowfall,
            &self.wind_direction,
            &self.wind_magnitude,
            &self.vol_fog_height_density,
            &self.vol_fog_distance_density,
            &self.vol_fog_height_bias,
            &self.sandstorm_magnitude,
            &self.sandstorm_position,
        ] {
            prop.encode(buf)?;
        }
        write_float(buf, self.weather_time, 0)?;
        write_float(buf, self.storm_density, 0)?;
        write_float(buf, self.storm_threshold, 0)?;
        write_float(buf, self.lightning_timeout, 0)?;
        write_float(buf, self.wind_fn_speed, 0)?;
        write_float(buf, self.wind_fn_min, 0)?;
        write_float(buf, self.wind_fn_max, 0)?;
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            player: rd.read_int(0)?,
            overcast: WeatherPropertyInitMsg::decode(rd)?,
            fog: WeatherPropertyInitMsg::decode(rd)?,
            rain: WeatherPropertyInitMsg::decode(rd)?,
            snowfall: WeatherPropertyInitMsg::decode(rd)?,
            wind_direction: WeatherPropertyInitMsg::decode(rd)?,
            wind_magnitude: WeatherPropertyInitMsg::decode(rd)?,
            vol_fog_height_density: WeatherPropertyInitMsg::decode(rd)?,
            vol_fog_distance_density: WeatherPropertyInitMsg::decode(rd)?,
            vol_fog_height_bias: WeatherPropertyInitMsg::decode(rd)?,
            sandstorm_magnitude: WeatherPropertyInitMsg::decode(rd)?,
            sandstorm_position: WeatherPropertyInitMsg::decode(rd)?,
            weather_time: read_float(rd, 0)?,
            storm_density: read_float(rd, 0)?,
            storm_threshold: read_float(rd, 0)?,
            lightning_timeout: read_float(rd, 0)?,
            wind_fn_speed: read_float(rd, 0)?,
            wind_fn_min: read_float(rd, 0)?,
            wind_fn_max: read_float(rd, 0)?,
        })
    }
}

/// `WeatherUpdate(124)` (`op = -2`, `0` mask bytes): incremental phenomenon forecast (`§3.4`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherUpdateMsg {
    /// `(2, 1)` `ULEB128(u32)` phenomenon index.
    pub phenomenon_type: u32,
    pub forecast: f32,
    pub next_change: f32,
    pub duration: f32,
}

/// `WeatherWind(125)` (`op = -2`, `0` mask bytes): 3 `f32` wind function params (`§3.4`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherWindMsg {
    pub wind_fn_speed: f32,
    pub wind_fn_min: f32,
    pub wind_fn_max: f32,
}

/// `WeatherStorm(126)` (`op = -2`, `0` mask bytes): 3 `f32` storm params (`§3.4`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherStormMsg {
    pub storm_density: f32,
    pub storm_threshold: f32,
    pub lightning_timeout: f32,
}

/// `WeatherProperty(127)` (`op = -2`, `0` mask bytes): phenomenon limits & thresholds (`§3.4`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherPropertyMsg {
    /// `(2, 0)` raw `4B` `i32` LE phenomenon type.
    pub phenomenon_type: i32,
    pub min: f32,
    pub max: f32,
    pub forecast_min_delta: f32,
    pub forecast_max_delta: f32,
    pub time_min_delta: f32,
    pub time_max_delta: f32,
    pub threshold_min: f32,
    pub threshold_max: f32,
    pub threshold_time: f32,
}

/// Pair `(i32 id, quantized u8 value)` inside `wire_type=33` `NetworkInputData` chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputU8Sample {
    pub id: i32,
    pub value_q: u8,
}

impl InputU8Sample {
    pub fn from_unit_f32(id: i32, v: f32) -> Self {
        let q = (v * 254.0).round().clamp(0.0, 254.0) as u8;
        Self { id, value_q: q }
    }

    pub fn to_unit_f32(self) -> f32 {
        f32::from(self.value_q) / 254.0
    }
}

/// Pair `(i32 id, fixed-point i16 value * 256)` for bit `0x008` in `wire_type=33`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputI16Sample {
    pub id: i32,
    pub value_q: i16,
}

impl InputI16Sample {
    pub fn from_f32(id: i32, v: f32) -> Self {
        let q = (v * 256.0)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        Self { id, value_q: q }
    }

    pub fn to_f32(self) -> f32 {
        f32::from(self.value_q) / 256.0
    }
}

/// Structured `bit_4000` (`0x4000`) target/reconciliation payload inside `NetworkInputChunk`
/// (`DayZ_x64.exe!0x140AC4F90`, `DayZServer_x64.exe!0x1409FE130` / `0x1409FDD30`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InputBit4000Payload {
    pub scalar: f32,
    pub vec0: [f32; 3],
    pub vec1: [f32; 3],
    pub vec2: [f32; 3],
    pub vec3: [f32; 3],
    pub obj_mask: u8,
    pub obj0: Option<u64>,
    pub obj1: Option<u64>,
    pub obj2: Option<u64>,
}

/// Structured `bit_4000` (`0x4000`) record inside `NetworkInputChunk`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InputBit4000 {
    pub flags: u8,
    pub payload: Option<InputBit4000Payload>,
}

impl InputBit4000 {
    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        buf.push(self.flags);
        if (self.flags & 0x03) != 0 {
            let default_payload = InputBit4000Payload::default();
            let p = self.payload.as_ref().unwrap_or(&default_payload);
            write_float(buf, p.scalar, 2)?;
            write_vec3(buf, p.vec0, 0)?;
            write_vec3(buf, p.vec1, 0)?;
            write_vec3(buf, p.vec2, 0)?;
            write_vec3(buf, p.vec3, 0)?;
            let mut effective_mask = p.obj_mask;
            if p.obj0.is_some() && (effective_mask & 0x03) == 0 {
                effective_mask |= 0x01;
            }
            if p.obj1.is_some() && (effective_mask & 0x0C) == 0 {
                effective_mask |= 0x04;
            }
            if p.obj2.is_some() && (effective_mask & 0x30) == 0 {
                effective_mask |= 0x10;
            }
            buf.push(effective_mask);
            if (effective_mask & 0x03) != 0 {
                buf.extend_from_slice(&p.obj0.unwrap_or(0).to_le_bytes());
            }
            if (effective_mask & 0x0C) != 0 {
                buf.extend_from_slice(&p.obj1.unwrap_or(0).to_le_bytes());
            }
            if (effective_mask & 0x30) != 0 {
                buf.extend_from_slice(&p.obj2.unwrap_or(0).to_le_bytes());
            }
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let flags = rd.read_u8()?;
        if (flags & 0x03) == 0 {
            return Ok(Self {
                flags,
                payload: None,
            });
        }
        let scalar = read_float(rd, 2)?;
        let vec0 = rd.read_vec3(0)?;
        let vec1 = rd.read_vec3(0)?;
        let vec2 = rd.read_vec3(0)?;
        let vec3 = rd.read_vec3(0)?;
        let obj_mask = rd.read_u8()?;
        let obj0 = if (obj_mask & 0x03) != 0 {
            Some(rd.read_u64_le()?)
        } else {
            None
        };
        let obj1 = if (obj_mask & 0x0C) != 0 {
            Some(rd.read_u64_le()?)
        } else {
            None
        };
        let obj2 = if (obj_mask & 0x30) != 0 {
            Some(rd.read_u64_le()?)
        } else {
            None
        };
        Ok(Self {
            flags,
            payload: Some(InputBit4000Payload {
                scalar,
                vec0,
                vec1,
                vec2,
                vec3,
                obj_mask,
                obj0,
                obj1,
                obj2,
            }),
        })
    }
}

/// One chunk inside `wire_type=33` `'inputData'` (`0x140865FD4..0x140866674`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetworkInputChunk {
    pub chunk_id: u32,
    pub bit_001: Option<Vec<InputU8Sample>>,
    pub bit_002: Option<Vec<InputU8Sample>>,
    pub bit_004: Option<Vec<InputU8Sample>>,
    pub bit_040: Option<Vec<InputU8Sample>>,
    pub bit_080: Option<Vec<InputU8Sample>>,
    pub bit_200: Option<Vec<InputU8Sample>>,
    pub bit_100: Option<Vec<InputU8Sample>>,
    pub bit_008: Option<Vec<InputI16Sample>>,
    pub bit_010: Option<Vec<Vec<u8>>>,
    pub bit_020: Option<Vec<(i32, Vec<u8>)>>,
    pub bit_400: Option<[f32; 3]>,
    pub bit_800: Option<[f32; 3]>,
    pub bit_1000: Option<[f32; 3]>,
    pub bit_2000: Option<Option<u64>>,
    pub bit_4000: Option<InputBit4000>,
}

impl NetworkInputChunk {
    pub fn section_mask(&self) -> u32 {
        let mut mask = 0u32;
        if self.bit_001.is_some() { mask |= 0x001; }
        if self.bit_002.is_some() { mask |= 0x002; }
        if self.bit_004.is_some() { mask |= 0x004; }
        if self.bit_008.is_some() { mask |= 0x008; }
        if self.bit_010.is_some() { mask |= 0x010; }
        if self.bit_020.is_some() { mask |= 0x020; }
        if self.bit_040.is_some() { mask |= 0x040; }
        if self.bit_080.is_some() { mask |= 0x080; }
        if self.bit_100.is_some() { mask |= 0x100; }
        if self.bit_200.is_some() { mask |= 0x200; }
        if self.bit_400.is_some() { mask |= 0x400; }
        if self.bit_800.is_some() { mask |= 0x800; }
        if self.bit_1000.is_some() { mask |= 0x1000; }
        if self.bit_2000.is_some() { mask |= 0x2000; }
        if self.bit_4000.is_some() { mask |= 0x4000; }
        mask
    }

    fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_uleb128_u32(buf, self.chunk_id);
        let mask = self.section_mask();
        write_uleb128_u32(buf, mask);

        // Exact `.423` wire order (`0x140865FD4..0x140866674`): 0x200 precedes 0x100.
        for items in [
            &self.bit_001,
            &self.bit_002,
            &self.bit_004,
            &self.bit_040,
            &self.bit_080,
            &self.bit_200,
            &self.bit_100,
        ]
        .into_iter()
        .flatten()
        {
            write_u8_samples(buf, items);
        }
        if let Some(items) = &self.bit_008 {
            write_uleb128_u64(buf, items.len() as u64);
            for s in items {
                write_uleb128_u32(buf, s.id as u32);
                buf.extend_from_slice(&s.value_q.to_le_bytes());
            }
        }
        if let Some(items) = &self.bit_010 {
            write_uleb128_u64(buf, items.len() as u64);
            for b in items {
                write_byte_array(buf, b);
            }
        }
        if let Some(items) = &self.bit_020 {
            write_uleb128_u64(buf, items.len() as u64);
            for (id, b) in items {
                write_uleb128_u32(buf, *id as u32);
                write_byte_array(buf, b);
            }
        }
        if let Some(v) = self.bit_400 {
            write_vec3(buf, v, 0)?;
        }
        if let Some(v) = self.bit_800 {
            write_vec3(buf, v, 0)?;
        }
        if let Some(v) = self.bit_1000 {
            write_vec3(buf, v, 0)?;
        }
        if let Some(opt_net_id) = self.bit_2000 {
            match opt_net_id {
                Some(net_id) => {
                    buf.push(1);
                    write_uleb128_u64(buf, net_id);
                }
                None => buf.push(0),
            }
        }
        if let Some(target_info) = &self.bit_4000 {
            target_info.encode(buf)?;
        }
        Ok(())
    }

    fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let chunk_id = rd.read_uleb128_u32()?;
        let mask = rd.read_uleb128_u32()?;
        if mask & !0x7fff != 0 { return Err(WireError::InvalidPresenceMask); }
        let mut chunk = Self {
            chunk_id,
            ..Default::default()
        };
        if (mask & 0x001) != 0 { chunk.bit_001 = Some(read_u8_samples(rd)?); }
        if (mask & 0x002) != 0 { chunk.bit_002 = Some(read_u8_samples(rd)?); }
        if (mask & 0x004) != 0 { chunk.bit_004 = Some(read_u8_samples(rd)?); }
        if (mask & 0x040) != 0 { chunk.bit_040 = Some(read_u8_samples(rd)?); }
        if (mask & 0x080) != 0 { chunk.bit_080 = Some(read_u8_samples(rd)?); }
        if (mask & 0x200) != 0 { chunk.bit_200 = Some(read_u8_samples(rd)?); }
        if (mask & 0x100) != 0 { chunk.bit_100 = Some(read_u8_samples(rd)?); }
        if (mask & 0x008) != 0 {
            let cnt = rd.read_uleb128_usize()?;
            rd.checked_array_len(cnt, 3)?;
            let mut items = Vec::with_capacity(cnt);
            for _ in 0..cnt {
                let id = rd.read_uleb128_u32()? as i32;
                let value_q = rd.read_i16_le()?;
                items.push(InputI16Sample { id, value_q });
            }
            chunk.bit_008 = Some(items);
        }
        if (mask & 0x010) != 0 {
            let cnt = rd.read_uleb128_usize()?;
            rd.checked_array_len(cnt, 1)?;
            let mut items = Vec::with_capacity(cnt);
            for _ in 0..cnt {
                items.push(rd.read_byte_array()?);
            }
            chunk.bit_010 = Some(items);
        }
        if (mask & 0x020) != 0 {
            let cnt = rd.read_uleb128_usize()?;
            rd.checked_array_len(cnt, 2)?;
            let mut items = Vec::with_capacity(cnt);
            for _ in 0..cnt {
                let id = rd.read_uleb128_u32()? as i32;
                let bytes = rd.read_byte_array()?;
                items.push((id, bytes));
            }
            chunk.bit_020 = Some(items);
        }
        if (mask & 0x400) != 0 { chunk.bit_400 = Some(rd.read_vec3(0)?); }
        if (mask & 0x800) != 0 { chunk.bit_800 = Some(rd.read_vec3(0)?); }
        if (mask & 0x1000) != 0 { chunk.bit_1000 = Some(rd.read_vec3(0)?); }
        if (mask & 0x2000) != 0 {
            let flag = rd.read_u8()?;
            chunk.bit_2000 = Some(if flag != 0 {
                Some(rd.read_uleb128_u64()?)
            } else {
                None
            });
        }
        if (mask & 0x4000) != 0 {
            chunk.bit_4000 = Some(InputBit4000::decode(rd)?);
        }
        Ok(chunk)
    }
}

fn write_u8_samples(buf: &mut Vec<u8>, items: &[InputU8Sample]) {
    write_uleb128_u64(buf, items.len() as u64);
    for s in items {
        write_uleb128_u32(buf, s.id as u32);
        buf.push(s.value_q);
    }
}

fn read_u8_samples(rd: &mut WireReader<'_>) -> Result<Vec<InputU8Sample>, WireError> {
    let cnt = rd.read_uleb128_usize()?;
    rd.checked_array_len(cnt, 2)?;
    let mut items = Vec::with_capacity(cnt);
    for _ in 0..cnt {
        let id = rd.read_uleb128_u32()? as i32;
        let value_q = rd.read_u8()?;
        items.push(InputU8Sample { id, value_q });
    }
    Ok(items)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetworkInputData {
    pub frame_or_timestamp: u32,
    pub chunks: Vec<NetworkInputChunk>,
}

const MAX_INPUT_CHUNKS: usize = 256;

impl NetworkInputData {
    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        if self.chunks.len() > MAX_INPUT_CHUNKS {
            return Err(WireError::InvalidCount(self.chunks.len()));
        }
        write_uleb128_u32(buf, self.frame_or_timestamp);
        write_uleb128_u64(buf, self.chunks.len() as u64);
        for chunk in &self.chunks {
            chunk.encode(buf)?;
        }
        Ok(())
    }

    pub fn decode(rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        let frame_or_timestamp = rd.read_uleb128_u32()?;
        let count = rd.read_uleb128_usize()?;
        if count > MAX_INPUT_CHUNKS { return Err(WireError::InvalidCount(count)); }
        rd.checked_array_len(count, 2)?;
        let mut chunks = Vec::with_capacity(count);
        for _ in 0..count {
            chunks.push(NetworkInputChunk::decode(rd)?);
        }
        Ok(Self {
            frame_or_timestamp,
            chunks,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateNetworkInputActionsMsg {
    pub input_data: NetworkInputData,
    pub latest_move: Vec<u8>,
}

/// Typed Stage 5–6 replication messages verified against `.423` binaries.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplicationMessage {
    MessagesBatch(Vec<ReplicationMessage>),
    AskForHiveUpdate(AskForHiveUpdateMsg),
    AskForHiveUpdateResponse(AskForHiveUpdateResponseMsg),
    UpdateNetworkInputActions(UpdateNetworkInputActionsMsg),
    MissionHeader(MissionHeaderMsg),
    SelectPlayer(SelectPlayerMsg),
    ImpactEffects(ImpactEffectsMsg),
    FireWeapon(FireWeaponMsg),
    SyncJuncture(SyncJunctureMsg),
    NetworkMovement(NetworkMovementMsg),
    DeleteObject(DeleteObjectMsg),
    CreateVehicle(CreateVehicleMsg),
    UpdateVehicle(UpdateVehicleMsg),
    UpdatePositionVehicle(UpdatePositionVehicleMsg),
    BacktrackingStateVehicle(BacktrackingStateVehicleMsg),
    CreateShot(CreateShotMsg),
    UpdateShot(UpdateShotMsg),
    CreateObjectDestructed(CreateObjectDestructedMsg),
    CreateWeapon(CreateWeaponMsg),
    UpdateWeapon(UpdateWeaponMsg),
    UpdatePositionWeapon(UpdatePositionWeaponMsg),
    UpdateMagazine(UpdateInventoryItemMsg),
    UpdateItemRadio(UpdateInventoryItemMsg),
    UpdateItemTransmitter(UpdateInventoryItemMsg),
    CreateEntityAi(CreateEntityAiMsg),
    UpdateEntityAi(UpdateEntityAiMsg),
    UpdateEntityAiIncremental(UpdateEntityAiIncrementalMsg),
    CreatePawn(CreatePawnMsg),
    UpdatePositionPawnIncremental(UpdatePositionPawnIncrementalMsg),
    UpdatePerson(UpdatePersonMsg),
    CreateDayZPlayer(CreateDayZPlayerMsg),
    UpdateDayZPlayer(UpdateDayZPlayerMsg),
    BacktrackingStateDayZPlayer(BacktrackingStateDayZPlayerMsg),
    CreateDayZCreature(CreateDayZCreatureMsg),
    UpdateDayZCreature(UpdateDayZCreatureMsg),
    UpdateDayZCreatureIncremental(UpdateDayZCreatureIncrementalMsg),
    UpdateDayZCreatureAIIncremental(UpdateDayZCreatureAIIncrementalMsg),
    CreateTransport(CreateTransportMsg),
    UpdateTransport(UpdateTransportMsg),
    UpdatePositionTransportIncremental(UpdatePositionTransportIncrementalMsg),
    CreateCar(CreateTransportMsg),
    UpdateCar(UpdateTransportMsg),
    CreateBoat(CreateTransportMsg),
    MissionParams(MissionParamsMsg),
    VoiceOn(VoiceOnMsg),
    ServerTime(ServerTimeMsg),
    UpdateInventoryItem(UpdateInventoryItemMsg),
    CreateBuilding(CreateBuildingMsg),
    UpdateBuilding(UpdateBuildingMsg),
    InteractBuilding(InteractBuildingMsg),
    ScriptRPC(ScriptRpcMsg),
    PasBroadcasterState(PasBroadcasterStateMsg),
    PasReceiverState(PasReceiverStateMsg),
    TransmitterState(TransmitterStateMsg),
    ShotEvent(ShotEventMsg),
    FirearmDamage(FirearmDamageMsg),
    ShotEventBatch(ShotEventBatchMsg),
    InventoryCommand(InventoryCommandMsg),
    WeatherInit(Box<WeatherInitMsg>),
    WeatherUpdate(WeatherUpdateMsg),
    WeatherWind(WeatherWindMsg),
    WeatherStorm(WeatherStormMsg),
    WeatherProperty(WeatherPropertyMsg),
    WeatherPropertyInit(WeatherPropertyInitMsg),
    BunkerCodeStart,
    UpdatePositionMuzzle,
    AskForStaticInventoryDebugDump,
    AttachObject(AttachObjectMsg),
    DetachObject(DetachObjectMsg),
    CreateHelicopter(CreateHelicopterMsg),
    UpdateHelicopter(UpdateHelicopterMsg),
    UpdatePositionHelicopter(UpdatePositionHelicopterMsg),
    RequestRespawn,
    LogoutRequest(LogoutRequestMsg),
    LogoutResponse(LogoutResponseMsg),
    VoiceLevel(VoiceLevelMsg),
    VonMute(VonMuteMsg),
    VonDpid(VonDpidMsg),
    BlockPlayersRequest(PlayerIdsListMsg),
    ResetBlockListRequest(PlayerIdsListMsg),
    MutePlayersPlatformRequest(PlayerIdsListMsg),
    ResetMuteListPlatformRequest(PlayerIdsListMsg),
}

impl ReplicationMessage {
    pub const fn msg_type(&self) -> u32 {
        match self {
            Self::MessagesBatch(_) => MSG_MESSAGES_BATCH,
            Self::AskForHiveUpdate(_) => MSG_ASK_FOR_HIVE_UPDATE,
            Self::AskForHiveUpdateResponse(_) => MSG_ASK_FOR_HIVE_UPDATE_RESPONSE,
            Self::UpdateNetworkInputActions(_) => MSG_UPDATE_NETWORK_INPUT_ACTIONS,
            Self::MissionHeader(_) => MSG_MISSION_HEADER,
            Self::SelectPlayer(_) => MSG_SELECT_PLAYER,
            Self::ImpactEffects(m) => m.msg_type,
            Self::FireWeapon(_) => MSG_FIRE_WEAPON,
            Self::SyncJuncture(_) => MSG_SYNC_JUNCTURE,
            Self::NetworkMovement(_) => MSG_NETWORK_MOVEMENT,
            Self::DeleteObject(_) => MSG_DELETE_OBJECT,
            Self::CreateVehicle(_) => MSG_CREATE_VEHICLE,
            Self::UpdateVehicle(_) => MSG_UPDATE_VEHICLE,
            Self::UpdatePositionVehicle(_) => MSG_UPDATE_POSITION_VEHICLE,
            Self::BacktrackingStateVehicle(_) => MSG_BACKTRACKING_STATE_VEHICLE,
            Self::CreateShot(_) => MSG_CREATE_SHOT,
            Self::UpdateShot(_) => MSG_UPDATE_SHOT,
            Self::CreateObjectDestructed(_) => MSG_CREATE_OBJECT_DESTRUCTED,
            Self::CreateWeapon(_) => MSG_CREATE_WEAPON,
            Self::UpdateWeapon(_) => MSG_UPDATE_WEAPON,
            Self::UpdatePositionWeapon(_) => MSG_UPDATE_POSITION_WEAPON,
            Self::UpdateMagazine(_) => MSG_UPDATE_MAGAZINE,
            Self::UpdateItemRadio(_) => MSG_UPDATE_ITEM_RADIO,
            Self::UpdateItemTransmitter(_) => MSG_UPDATE_ITEM_TRANSMITTER,
            Self::CreateEntityAi(_) => MSG_CREATE_ENTITY_AI,
            Self::UpdateEntityAi(_) => MSG_UPDATE_ENTITY_AI,
            Self::UpdateEntityAiIncremental(_) => MSG_UPDATE_ENTITY_AI_INCREMENTAL,
            Self::CreatePawn(_) => MSG_CREATE_PAWN,
            Self::UpdatePositionPawnIncremental(_) => MSG_UPDATE_POSITION_PAWN_INCREMENTAL,
            Self::UpdatePerson(_) => MSG_UPDATE_PERSON,
            Self::CreateDayZPlayer(_) => MSG_CREATE_DAYZ_PLAYER,
            Self::UpdateDayZPlayer(_) => MSG_UPDATE_DAYZ_PLAYER,
            Self::BacktrackingStateDayZPlayer(_) => MSG_BACKTRACKING_STATE_DAYZ_PLAYER,
            Self::CreateDayZCreature(_) => MSG_CREATE_DAYZ_CREATURE,
            Self::UpdateDayZCreature(_) => MSG_UPDATE_DAYZ_CREATURE,
            Self::UpdateDayZCreatureIncremental(_) => MSG_UPDATE_DAYZ_CREATURE_INCREMENTAL,
            Self::UpdateDayZCreatureAIIncremental(_) => MSG_UPDATE_DAYZ_CREATURE_AI_INCREMENTAL,
            Self::CreateTransport(_) => MSG_CREATE_TRANSPORT,
            Self::UpdateTransport(_) => MSG_UPDATE_TRANSPORT,
            Self::UpdatePositionTransportIncremental(_) => MSG_UPDATE_POSITION_TRANSPORT_INCREMENTAL,
            Self::CreateCar(_) => MSG_CREATE_CAR,
            Self::UpdateCar(_) => MSG_UPDATE_CAR,
            Self::CreateBoat(_) => MSG_CREATE_BOAT,
            Self::MissionParams(_) => MSG_MISSION_PARAMS,
            Self::VoiceOn(_) => MSG_VOICE_ON,
            Self::ServerTime(_) => MSG_SERVER_TIME,
            Self::UpdateInventoryItem(_) => MSG_UPDATE_INVENTORY_ITEM,
            Self::CreateBuilding(_) => MSG_CREATE_BUILDING,
            Self::UpdateBuilding(_) => MSG_UPDATE_BUILDING,
            Self::InteractBuilding(_) => MSG_INTERACT_BUILDING,
            Self::ScriptRPC(_) => MSG_SCRIPT_RPC,
            Self::PasBroadcasterState(_) => MSG_PAS_BROADCASTER_STATE,
            Self::PasReceiverState(_) => MSG_PAS_RECEIVER_STATE,
            Self::TransmitterState(_) => MSG_TRANSMITTER_STATE,
            Self::ShotEvent(_) => MSG_SHOT_EVENT,
            Self::FirearmDamage(_) => MSG_FIREARM_DAMAGE,
            Self::ShotEventBatch(_) => MSG_SHOT_EVENT_BATCH,
            Self::InventoryCommand(_) => MSG_INVENTORY_COMMAND,
            Self::WeatherInit(_) => MSG_WEATHER_INIT,
            Self::WeatherUpdate(_) => MSG_WEATHER_UPDATE,
            Self::WeatherWind(_) => MSG_WEATHER_WIND,
            Self::WeatherStorm(_) => MSG_WEATHER_STORM,
            Self::WeatherProperty(_) => MSG_WEATHER_PROPERTY,
            Self::WeatherPropertyInit(_) => MSG_WEATHER_PROPERTY_INIT,
            Self::BunkerCodeStart => MSG_BUNKER_CODE_START,
            Self::UpdatePositionMuzzle => MSG_UPDATE_POSITION_MUZZLE,
            Self::AskForStaticInventoryDebugDump => MSG_ASK_FOR_STATIC_INVENTORY_DEBUG_DUMP,
            Self::AttachObject(_) => MSG_ATTACH_OBJECT,
            Self::DetachObject(_) => MSG_DETACH_OBJECT,
            Self::CreateHelicopter(_) => MSG_CREATE_HELICOPTER,
            Self::UpdateHelicopter(_) => MSG_UPDATE_HELICOPTER,
            Self::UpdatePositionHelicopter(_) => MSG_UPDATE_POSITION_HELICOPTER,
            Self::RequestRespawn => MSG_REQUEST_RESPAWN,
            Self::LogoutRequest(_) => MSG_LOGOUT_REQUEST,
            Self::LogoutResponse(_) => MSG_LOGOUT_RESPONSE,
            Self::VoiceLevel(_) => MSG_VOICE_LEVEL,
            Self::VonMute(_) => MSG_VON_MUTE,
            Self::VonDpid(_) => MSG_VON_DPID,
            Self::BlockPlayersRequest(_) => MSG_BLOCK_PLAYERS_REQUEST,
            Self::ResetBlockListRequest(_) => MSG_RESET_BLOCK_LIST_REQUEST,
            Self::MutePlayersPlatformRequest(_) => MSG_MUTE_PLAYERS_PLATFORM_REQUEST,
            Self::ResetMuteListPlatformRequest(_) => MSG_RESET_MUTE_LIST_PLATFORM_REQUEST,
        }
    }

    pub const fn stream_route(&self) -> StreamRoute {
        // ImpactEffects carries the numeric subtype supplied by the caller.
        // Its field encoder rejects unsupported subtypes.
        match stream_route_for_enum(self.msg_type()) {
            Some(route) => route,
            None => StreamRoute::ObjectGuaranteed,
        }
    }

    /// Encode only the message field payload (without leading `ULEB128(msg_type)`).
    pub fn encode_fields(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        match self {
            Self::MessagesBatch(items) => {
                write_batch_count(buf, items.len())?;
                for sub in items {
                    if matches!(sub, Self::MessagesBatch(_)) {
                        return Err(WireError::UnsupportedFormat(MSG_MESSAGES_BATCH as u8));
                    }
                    write_uleb128_u32(buf, sub.msg_type());
                    sub.encode_fields(buf)?;
                }
                Ok(())
            }
            Self::AskForHiveUpdate(m) => write_int(buf, m.update_type, 0),
            Self::AskForHiveUpdateResponse(m) => {
                write_byte_array(buf, &m.bin_data);
                Ok(())
            }
            Self::UpdateNetworkInputActions(m) => {
                m.input_data.encode(buf)?;
                write_byte_array(buf, &m.latest_move);
                Ok(())
            }
            Self::MissionHeader(m) => m.encode(buf),
            Self::SelectPlayer(m) => {
                write_uleb128_u64(buf, m.id);
                Ok(())
            }
            Self::ImpactEffects(m) => m.encode(buf),
            Self::FireWeapon(m) => m.encode(buf),
            Self::SyncJuncture(m) => {
                write_uleb128_u32(buf, m.juncture_id);
                write_byte_array(buf, &m.params);
                Ok(())
            }
            Self::NetworkMovement(m) => {
                write_byte_array(buf, &m.data);
                Ok(())
            }
            Self::DeleteObject(m) => {
                write_uleb128_u64(buf, m.id);
                Ok(())
            }
            Self::CreateVehicle(m) => m.encode(buf),
            Self::UpdateVehicle(m) => m.encode(buf),
            Self::UpdatePositionVehicle(m) => m.encode(buf),
            Self::BacktrackingStateVehicle(m) => {
                write_uleb128_u64(buf, m.object_id);
                write_uleb128_u32(buf, m.input_timestamp);
                write_vec3(buf, m.position, 0)?;
                write_matrix3(buf, m.orientation, 12)?;
                write_vec3(buf, m.linear_velocity, 0)?;
                write_vec3(buf, m.angular_velocity, 0)?;
                Ok(())
            }
            Self::CreateShot(m) => m.encode(buf),
            Self::UpdateShot(m) => m.encode(buf),
            Self::CreateObjectDestructed(m) => m.encode(buf),
            Self::CreateWeapon(m) => m.encode(buf),
            Self::UpdateWeapon(m) => m.encode(buf),
            Self::UpdatePositionWeapon(m) => m.encode(buf),
            Self::UpdateMagazine(m) => m.encode_magazine(buf),
            Self::UpdateItemRadio(m) | Self::UpdateItemTransmitter(m) => m.encode(buf),
            Self::CreateEntityAi(m) => m.encode(buf),
            Self::UpdateEntityAi(m) => m.encode(buf),
            Self::UpdateEntityAiIncremental(m) => m.encode(buf),
            Self::CreatePawn(m) => m.encode(buf),
            Self::UpdatePositionPawnIncremental(m) => m.encode(buf),
            Self::UpdatePerson(m) => m.encode(buf),
            Self::CreateDayZPlayer(m) => m.encode(buf),
            Self::UpdateDayZPlayer(m) => m.encode(buf),
            Self::BacktrackingStateDayZPlayer(m) => {
                write_uleb128_u64(buf, m.object_id);
                write_uleb128_u32(buf, m.input_timestamp);
                write_vec3(buf, m.position, 0)?;
                write_matrix3(buf, m.orientation, 12)?;
                write_float(buf, m.heading, 0)?;
                write_zigzag_i32(buf, m.stance);
                Ok(())
            }
            Self::CreateDayZCreature(m) => m.encode(buf),
            Self::UpdateDayZCreature(m) => m.encode(buf),
            Self::UpdateDayZCreatureIncremental(m) => m.encode(buf),
            Self::UpdateDayZCreatureAIIncremental(m) => m.encode(buf),
            Self::CreateTransport(m) | Self::CreateCar(m) | Self::CreateBoat(m) => m.encode(buf),
            Self::UpdateTransport(m) | Self::UpdateCar(m) => m.encode(buf),
            Self::UpdatePositionTransportIncremental(m) => m.encode(buf),
            Self::MissionParams(m) => m.encode(buf),
            Self::VoiceOn(m) => {
                write_int(buf, m.dpnid as i32, 0)?;
                buf.push(u8::from(m.voice_on));
                Ok(())
            }
            Self::ServerTime(m) => m.encode(buf),
            Self::UpdateInventoryItem(m) => m.encode(buf),
            Self::CreateBuilding(m) => m.encode(buf),
            Self::UpdateBuilding(m) => m.encode(buf),
            Self::InteractBuilding(m) => {
                write_network_id(buf, m.building, 0)?;
                write_zigzag_i32(buf, m.door);
                Ok(())
            }
            Self::ScriptRPC(m) => {
                write_zigzag_i32(buf, m.rpc_type);
                write_network_id(buf, m.rpc_target, 0)?;
                write_byte_array(buf, &m.rpc_params);
                Ok(())
            }
            Self::PasBroadcasterState(m) => m.encode(buf),
            Self::PasReceiverState(m) => m.encode(buf),
            Self::TransmitterState(m) => m.encode(buf),
            Self::ShotEvent(m) => m.encode(buf),
            Self::FirearmDamage(m) => m.encode(buf),
            Self::ShotEventBatch(m) => m.encode(buf),
            Self::InventoryCommand(m) => {
                write_network_id(buf, m.object, 0)?;
                write_byte_array(buf, &m.buff);
                Ok(())
            }
            Self::WeatherInit(m) => m.encode(buf),
            Self::WeatherUpdate(m) => {
                write_uleb128_u32(buf, m.phenomenon_type);
                write_float(buf, m.forecast, 0)?;
                write_float(buf, m.next_change, 0)?;
                write_float(buf, m.duration, 0)?;
                Ok(())
            }
            Self::WeatherWind(m) => {
                write_float(buf, m.wind_fn_speed, 0)?;
                write_float(buf, m.wind_fn_min, 0)?;
                write_float(buf, m.wind_fn_max, 0)?;
                Ok(())
            }
            Self::WeatherStorm(m) => {
                write_float(buf, m.storm_density, 0)?;
                write_float(buf, m.storm_threshold, 0)?;
                write_float(buf, m.lightning_timeout, 0)?;
                Ok(())
            }
            Self::WeatherProperty(m) => {
                write_int(buf, m.phenomenon_type, 0)?;
                write_float(buf, m.min, 0)?;
                write_float(buf, m.max, 0)?;
                write_float(buf, m.forecast_min_delta, 0)?;
                write_float(buf, m.forecast_max_delta, 0)?;
                write_float(buf, m.time_min_delta, 0)?;
                write_float(buf, m.time_max_delta, 0)?;
                write_float(buf, m.threshold_min, 0)?;
                write_float(buf, m.threshold_max, 0)?;
                write_float(buf, m.threshold_time, 0)?;
                Ok(())
            }
            Self::WeatherPropertyInit(m) => m.encode(buf),
            Self::BunkerCodeStart => Ok(()),
            Self::UpdatePositionMuzzle => Ok(()),
            Self::AskForStaticInventoryDebugDump => Ok(()),
            Self::AttachObject(m) => m.encode(buf),
            Self::DetachObject(m) => m.encode(buf),
            Self::CreateHelicopter(m) => m.encode(buf),
            Self::UpdateHelicopter(m) => m.encode(buf),
            Self::UpdatePositionHelicopter(m) => m.encode(buf),
            Self::RequestRespawn => Ok(()),
            Self::LogoutRequest(m) => write_int(buf, m.logout_type, 0),
            Self::LogoutResponse(m) => write_int(buf, m.time, 0),
            Self::VoiceLevel(m) => write_int(buf, m.level as i32, 0),
            Self::VonMute(m) => {
                buf.push(u8::from(m.mute));
                Ok(())
            }
            Self::VonDpid(m) => write_int(buf, m.dpid as i32, 0),
            Self::BlockPlayersRequest(m)
            | Self::ResetBlockListRequest(m)
            | Self::MutePlayersPlatformRequest(m)
            | Self::ResetMuteListPlatformRequest(m) => write_rstring_array(buf, &m.player_ids, 0),
        }
    }

    fn estimated_wire_bytes(&self) -> usize {
        match self {
            Self::MessagesBatch(items) => items.iter().map(Self::estimated_wire_bytes).sum(),
            Self::DeleteObject(_) | Self::SelectPlayer(_) => 10,
            Self::CreateDayZPlayer(_) => 288,
            Self::CreateDayZCreature(_) | Self::CreateBuilding(_) => 192,
            Self::MissionHeader(_) => 192,
            Self::WeatherInit(_) => 540,
            Self::CreateVehicle(_)
            | Self::CreateEntityAi(_)
            | Self::CreateWeapon(_)
            | Self::CreateTransport(_)
            | Self::CreateCar(_)
            | Self::CreateBoat(_)
            | Self::CreateHelicopter(_) => 128,
            Self::UpdatePositionVehicle(_)
            | Self::UpdatePositionWeapon(_)
            | Self::UpdatePositionTransportIncremental(_) => 48,
            Self::UpdatePositionHelicopter(_) => 64,
            Self::UpdateEntityAiIncremental(_) => 24,
            Self::BacktrackingStateDayZPlayer(_) | Self::BacktrackingStateVehicle(_) => 64,
            Self::UpdateDayZPlayer(_) => 80,
            Self::UpdateHelicopter(_) => 96,
            Self::UpdateEntityAi(_)
            | Self::UpdatePerson(_)
            | Self::UpdateVehicle(_)
            | Self::UpdateTransport(_)
            | Self::UpdateCar(_)
            | Self::UpdateInventoryItem(_)
            | Self::UpdateWeapon(_)
            | Self::UpdateMagazine(_)
            | Self::UpdateItemRadio(_)
            | Self::UpdateItemTransmitter(_)
            | Self::UpdateDayZCreature(_)
            | Self::UpdateBuilding(_)
            | Self::PasBroadcasterState(_)
            | Self::PasReceiverState(_)
            | Self::TransmitterState(_)
            | Self::ServerTime(_) => 64,
            _ => 48,
        }
    }

    /// Encode a single framed message (`ULEB128(msg_type)` + fields) into `buf`.
    #[inline]
    pub fn encode_framed_into(&self, buf: &mut Vec<u8>) -> Result<(), WireError> {
        write_uleb128_u32(buf, self.msg_type());
        self.encode_fields(buf)
    }

    /// Encode a single framed message (`ULEB128(msg_type)` + fields) per `0x140868BE0`.
    pub fn encode_framed(&self) -> Result<Vec<u8>, WireError> {
        let mut buf = Vec::with_capacity(self.estimated_wire_bytes());
        self.encode_framed_into(&mut buf)?;
        Ok(buf)
    }

    /// Decode message fields given an already-parsed `msg_type`.
    pub fn decode_fields(msg_type: u32, rd: &mut WireReader<'_>) -> Result<Self, WireError> {
        match msg_type {
            MSG_MESSAGES_BATCH => MessageRegistry::Client.read_fields(msg_type, rd),
            MSG_ASK_FOR_HIVE_UPDATE => Ok(Self::AskForHiveUpdate(AskForHiveUpdateMsg {
                update_type: rd.read_int(0)?,
            })),
            MSG_ASK_FOR_HIVE_UPDATE_RESPONSE => {
                Ok(Self::AskForHiveUpdateResponse(AskForHiveUpdateResponseMsg {
                    bin_data: rd.read_byte_array()?,
                }))
            }
            MSG_UPDATE_NETWORK_INPUT_ACTIONS => {
                let input_data = NetworkInputData::decode(rd)?;
                let latest_move = rd.read_byte_array()?;
                Ok(Self::UpdateNetworkInputActions(
                    UpdateNetworkInputActionsMsg {
                        input_data,
                        latest_move,
                    },
                ))
            }
            MSG_MISSION_HEADER => Ok(Self::MissionHeader(MissionHeaderMsg::decode(rd)?)),
            MSG_SELECT_PLAYER => Ok(Self::SelectPlayer(SelectPlayerMsg {
                id: rd.read_uleb128_u64()?,
            })),
            MSG_IMPACT_EFFECTS_SOURCES
            | MSG_IMPACT_EFFECTS_27
            | MSG_IMPACT_EFFECTS_28 => Ok(Self::ImpactEffects(ImpactEffectsMsg::decode(msg_type, rd)?)),
            MSG_FIRE_WEAPON => Ok(Self::FireWeapon(FireWeaponMsg::decode(rd)?)),
            MSG_SYNC_JUNCTURE => Ok(Self::SyncJuncture(SyncJunctureMsg {
                juncture_id: rd.read_uleb128_u32()?,
                params: rd.read_byte_array()?,
            })),
            MSG_NETWORK_MOVEMENT => Ok(Self::NetworkMovement(NetworkMovementMsg {
                data: rd.read_byte_array()?,
            })),
            MSG_DELETE_OBJECT => Ok(Self::DeleteObject(DeleteObjectMsg {
                id: rd.read_uleb128_u64()?,
            })),
            MSG_CREATE_VEHICLE => Ok(Self::CreateVehicle(CreateVehicleMsg::decode(rd)?)),
            MSG_UPDATE_VEHICLE => Ok(Self::UpdateVehicle(UpdateVehicleMsg::decode(rd)?)),
            MSG_UPDATE_POSITION_VEHICLE => Ok(Self::UpdatePositionVehicle(
                UpdatePositionVehicleMsg::decode(rd)?,
            )),
            MSG_BACKTRACKING_STATE_VEHICLE => {
                Ok(Self::BacktrackingStateVehicle(BacktrackingStateVehicleMsg {
                    object_id: rd.read_uleb128_u64()?,
                    input_timestamp: rd.read_uleb128_u32()?,
                    position: rd.read_vec3(0)?,
                    orientation: rd.read_matrix3(12)?,
                    linear_velocity: rd.read_vec3(0)?,
                    angular_velocity: rd.read_vec3(0)?,
                }))
            }
            MSG_CREATE_SHOT => Ok(Self::CreateShot(CreateShotMsg::decode(rd)?)),
            MSG_UPDATE_SHOT => Ok(Self::UpdateShot(UpdateShotMsg::decode(rd)?)),
            MSG_CREATE_OBJECT_DESTRUCTED => Ok(Self::CreateObjectDestructed(
                CreateObjectDestructedMsg::decode(rd)?,
            )),
            MSG_CREATE_WEAPON => Ok(Self::CreateWeapon(CreateWeaponMsg::decode(rd)?)),
            MSG_UPDATE_WEAPON => Ok(Self::UpdateWeapon(UpdateWeaponMsg::decode(rd)?)),
            MSG_UPDATE_POSITION_WEAPON => Ok(Self::UpdatePositionWeapon(
                UpdatePositionWeaponMsg::decode(rd)?,
            )),
            MSG_UPDATE_MAGAZINE => Ok(Self::UpdateMagazine(
                UpdateInventoryItemMsg::decode_with_bit_count(rd, 19, MSG_UPDATE_MAGAZINE)?,
            )),
            MSG_UPDATE_ITEM_RADIO => Ok(Self::UpdateItemRadio(
                UpdateInventoryItemMsg::decode_with_bit_count(rd, 20, MSG_UPDATE_ITEM_RADIO)?,
            )),
            MSG_UPDATE_ITEM_TRANSMITTER => Ok(Self::UpdateItemTransmitter(
                UpdateInventoryItemMsg::decode_with_bit_count(rd, 22, MSG_UPDATE_ITEM_TRANSMITTER)?,
            )),
            MSG_CREATE_ENTITY_AI => Ok(Self::CreateEntityAi(CreateEntityAiMsg::decode(rd)?)),
            MSG_UPDATE_ENTITY_AI => Ok(Self::UpdateEntityAi(UpdateEntityAiMsg::decode(rd)?)),
            MSG_UPDATE_ENTITY_AI_INCREMENTAL => Ok(Self::UpdateEntityAiIncremental(
                UpdateEntityAiIncrementalMsg::decode(rd)?,
            )),
            MSG_CREATE_PAWN => Ok(Self::CreatePawn(CreatePawnMsg::decode(rd)?)),
            MSG_UPDATE_POSITION_PAWN_INCREMENTAL => Ok(Self::UpdatePositionPawnIncremental(
                UpdatePositionPawnIncrementalMsg::decode(rd)?,
            )),
            MSG_UPDATE_PERSON => Ok(Self::UpdatePerson(UpdatePersonMsg::decode(rd)?)),
            MSG_CREATE_DAYZ_PLAYER => Ok(Self::CreateDayZPlayer(CreateDayZPlayerMsg::decode(rd)?)),
            MSG_UPDATE_DAYZ_PLAYER => Ok(Self::UpdateDayZPlayer(UpdateDayZPlayerMsg::decode(rd)?)),
            MSG_BACKTRACKING_STATE_DAYZ_PLAYER => Ok(Self::BacktrackingStateDayZPlayer(
                BacktrackingStateDayZPlayerMsg {
                    object_id: rd.read_uleb128_u64()?,
                    input_timestamp: rd.read_uleb128_u32()?,
                    position: rd.read_vec3(0)?,
                    orientation: rd.read_matrix3(12)?,
                    heading: rd.read_float(0)?,
                    stance: rd.read_zigzag_i32()?,
                },
            )),
            MSG_CREATE_DAYZ_CREATURE => {
                Ok(Self::CreateDayZCreature(CreateDayZCreatureMsg::decode(rd)?))
            }
            MSG_UPDATE_DAYZ_CREATURE => {
                Ok(Self::UpdateDayZCreature(UpdateDayZCreatureMsg::decode(rd)?))
            }
            MSG_UPDATE_DAYZ_CREATURE_INCREMENTAL => Ok(Self::UpdateDayZCreatureIncremental(
                UpdateDayZCreatureIncrementalMsg::decode(rd)?,
            )),
            MSG_UPDATE_DAYZ_CREATURE_AI_INCREMENTAL => Ok(Self::UpdateDayZCreatureAIIncremental(
                UpdateDayZCreatureAIIncrementalMsg::decode(rd)?,
            )),
            MSG_CREATE_TRANSPORT => Ok(Self::CreateTransport(CreateTransportMsg::decode(rd)?)),
            MSG_UPDATE_TRANSPORT => Ok(Self::UpdateTransport(UpdateTransportMsg::decode(rd)?)),
            MSG_UPDATE_POSITION_TRANSPORT_INCREMENTAL => Ok(Self::UpdatePositionTransportIncremental(
                UpdatePositionTransportIncrementalMsg::decode(rd)?,
            )),
            MSG_CREATE_CAR => Ok(Self::CreateCar(CreateTransportMsg::decode(rd)?)),
            MSG_UPDATE_CAR => Ok(Self::UpdateCar(UpdateTransportMsg::decode(rd)?)),
            MSG_CREATE_BOAT => Ok(Self::CreateBoat(CreateTransportMsg::decode(rd)?)),
            MSG_MISSION_PARAMS => Ok(Self::MissionParams(MissionParamsMsg::decode(rd)?)),
            MSG_VOICE_ON => Ok(Self::VoiceOn(VoiceOnMsg {
                dpnid: rd.read_int(0)? as u32,
                voice_on: rd.read_bool()?,
            })),
            MSG_SERVER_TIME => Ok(Self::ServerTime(ServerTimeMsg::decode(rd)?)),
            MSG_UPDATE_INVENTORY_ITEM => Ok(Self::UpdateInventoryItem(
                UpdateInventoryItemMsg::decode(rd)?,
            )),
            MSG_CREATE_BUILDING => Ok(Self::CreateBuilding(CreateBuildingMsg::decode(rd)?)),
            MSG_UPDATE_BUILDING => Ok(Self::UpdateBuilding(UpdateBuildingMsg::decode(rd)?)),
            MSG_INTERACT_BUILDING => Ok(Self::InteractBuilding(InteractBuildingMsg {
                building: rd.read_network_id(0)?,
                door: rd.read_zigzag_i32()?,
            })),
            MSG_SCRIPT_RPC => Ok(Self::ScriptRPC(ScriptRpcMsg {
                rpc_type: rd.read_zigzag_i32()?,
                rpc_target: rd.read_network_id(0)?,
                rpc_params: rd.read_byte_array()?,
            })),
            MSG_PAS_BROADCASTER_STATE => {
                Ok(Self::PasBroadcasterState(PasBroadcasterStateMsg::decode(rd)?))
            }
            MSG_PAS_RECEIVER_STATE => {
                Ok(Self::PasReceiverState(PasReceiverStateMsg::decode(rd)?))
            }
            MSG_TRANSMITTER_STATE => Ok(Self::TransmitterState(TransmitterStateMsg::decode(rd)?)),
            MSG_SHOT_EVENT => Ok(Self::ShotEvent(ShotEventMsg::decode(rd)?)),
            MSG_FIREARM_DAMAGE => Ok(Self::FirearmDamage(FirearmDamageMsg::decode(rd)?)),
            MSG_SHOT_EVENT_BATCH => Ok(Self::ShotEventBatch(ShotEventBatchMsg::decode(rd)?)),
            MSG_INVENTORY_COMMAND => Ok(Self::InventoryCommand(InventoryCommandMsg {
                object: rd.read_network_id(0)?,
                buff: rd.read_byte_array()?,
            })),
            MSG_WEATHER_INIT => Ok(Self::WeatherInit(Box::new(WeatherInitMsg::decode(rd)?))),
            MSG_WEATHER_UPDATE => Ok(Self::WeatherUpdate(WeatherUpdateMsg {
                phenomenon_type: rd.read_uleb128_u32()?,
                forecast: read_float(rd, 0)?,
                next_change: read_float(rd, 0)?,
                duration: read_float(rd, 0)?,
            })),
            MSG_WEATHER_WIND => Ok(Self::WeatherWind(WeatherWindMsg {
                wind_fn_speed: read_float(rd, 0)?,
                wind_fn_min: read_float(rd, 0)?,
                wind_fn_max: read_float(rd, 0)?,
            })),
            MSG_WEATHER_STORM => Ok(Self::WeatherStorm(WeatherStormMsg {
                storm_density: read_float(rd, 0)?,
                storm_threshold: read_float(rd, 0)?,
                lightning_timeout: read_float(rd, 0)?,
            })),
            MSG_WEATHER_PROPERTY => Ok(Self::WeatherProperty(WeatherPropertyMsg {
                phenomenon_type: rd.read_int(0)?,
                min: read_float(rd, 0)?,
                max: read_float(rd, 0)?,
                forecast_min_delta: read_float(rd, 0)?,
                forecast_max_delta: read_float(rd, 0)?,
                time_min_delta: read_float(rd, 0)?,
                time_max_delta: read_float(rd, 0)?,
                threshold_min: read_float(rd, 0)?,
                threshold_max: read_float(rd, 0)?,
                threshold_time: read_float(rd, 0)?,
            })),
            MSG_WEATHER_PROPERTY_INIT => {
                Ok(Self::WeatherPropertyInit(WeatherPropertyInitMsg::decode(rd)?))
            }
            MSG_BUNKER_CODE_START => Ok(Self::BunkerCodeStart),
            MSG_UPDATE_POSITION_MUZZLE => Ok(Self::UpdatePositionMuzzle),
            MSG_ASK_FOR_STATIC_INVENTORY_DEBUG_DUMP => Ok(Self::AskForStaticInventoryDebugDump),
            MSG_ATTACH_OBJECT => Ok(Self::AttachObject(AttachObjectMsg::decode(rd)?)),
            MSG_DETACH_OBJECT => Ok(Self::DetachObject(DetachObjectMsg::decode(rd)?)),
            MSG_CREATE_HELICOPTER => Ok(Self::CreateHelicopter(CreateHelicopterMsg::decode(rd)?)),
            MSG_UPDATE_HELICOPTER => Ok(Self::UpdateHelicopter(UpdateHelicopterMsg::decode(rd)?)),
            MSG_UPDATE_POSITION_HELICOPTER => Ok(Self::UpdatePositionHelicopter(UpdatePositionHelicopterMsg::decode(rd)?)),
            MSG_REQUEST_RESPAWN => Ok(Self::RequestRespawn),
            MSG_LOGOUT_REQUEST => Ok(Self::LogoutRequest(LogoutRequestMsg {
                logout_type: rd.read_int(0)?,
            })),
            MSG_LOGOUT_RESPONSE => Ok(Self::LogoutResponse(LogoutResponseMsg {
                time: rd.read_int(0)?,
            })),
            MSG_VOICE_LEVEL => Ok(Self::VoiceLevel(VoiceLevelMsg {
                level: rd.read_int(0)? as u32,
            })),
            MSG_VON_MUTE => Ok(Self::VonMute(VonMuteMsg {
                mute: rd.read_bool()?,
            })),
            MSG_VON_DPID => Ok(Self::VonDpid(VonDpidMsg {
                dpid: rd.read_int(0)? as u32,
            })),
            MSG_BLOCK_PLAYERS_REQUEST => Ok(Self::BlockPlayersRequest(PlayerIdsListMsg {
                player_ids: rd.read_rstring_array(0)?,
            })),
            MSG_RESET_BLOCK_LIST_REQUEST => Ok(Self::ResetBlockListRequest(PlayerIdsListMsg {
                player_ids: rd.read_rstring_array(0)?,
            })),
            MSG_MUTE_PLAYERS_PLATFORM_REQUEST => {
                Ok(Self::MutePlayersPlatformRequest(PlayerIdsListMsg {
                    player_ids: rd.read_rstring_array(0)?,
                }))
            }
            MSG_RESET_MUTE_LIST_PLATFORM_REQUEST => {
                Ok(Self::ResetMuteListPlatformRequest(PlayerIdsListMsg {
                    player_ids: rd.read_rstring_array(0)?,
                }))
            }
            other => Err(WireError::InvalidMessageType(other)),
        }
    }

    /// Decode a single framed message (`ULEB128(msg_type)` + fields), rejecting trailing bytes.
    pub fn decode_framed(bytes: &[u8]) -> Result<Self, WireError> {
        MessageRegistry::Client.decode(bytes)
    }
}

/// Encode 1 or N messages per `EncodeMessage` (`0x140868BE0`) into `buf`.
pub fn encode_message_packet_into(
    messages: &[ReplicationMessage],
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    if messages.len() == 1 {
        return messages[0].encode_framed_into(buf);
    }
    let est: usize = messages.iter().map(|m| m.estimated_wire_bytes()).sum();
    buf.reserve(4 + est);
    write_uleb128_u32(buf, MSG_MESSAGES_BATCH);
    write_batch_count(buf, messages.len())?;
    for msg in messages {
        if matches!(msg, ReplicationMessage::MessagesBatch(_)) {
            return Err(WireError::UnsupportedFormat(MSG_MESSAGES_BATCH as u8));
        }
        write_uleb128_u32(buf, msg.msg_type());
        msg.encode_fields(buf)?;
    }
    Ok(())
}

/// Encode 1 or N messages per `EncodeMessage` (`0x140868BE0`):
/// - `len == 1`: single framed message
/// - `len != 1`: `ULEB128(3)` + `ULEB128(count)` + submessages.
pub fn encode_message_packet(messages: &[ReplicationMessage]) -> Result<Vec<u8>, WireError> {
    if messages.len() == 1 {
        return messages[0].encode_framed();
    }
    let est: usize = messages.iter().map(|m| m.estimated_wire_bytes()).sum();
    let mut buf = Vec::with_capacity(4 + est);
    encode_message_packet_into(messages, &mut buf)?;
    Ok(buf)
}

/// Same ceiling as the session ingress visitor.
const MAX_BATCH_ITEMS: usize = 256;

fn write_batch_count(buf: &mut Vec<u8>, count: usize) -> Result<(), WireError> {
    if count > MAX_BATCH_ITEMS {
        return Err(WireError::InvalidCount(count));
    }
    write_uleb128_u64(buf, count as u64);
    Ok(())
}

/// Default safe MTU budget for coalescing `MessagesBatch(3)` packets under 1512B UDP MTU.
pub const DEFAULT_COALESCE_MTU_BYTES: usize = 1200;

fn flush_coalesced_chunk(out: &mut Vec<Vec<u8>>, chunk: &mut Vec<u8>, count: usize) {
    if count == 0 {
        return;
    }
    if count == 1 {
        out.push(std::mem::take(chunk));
        return;
    }
    let mut pkt = Vec::with_capacity(1 + uleb128_len(count as u64) + chunk.len());
    write_uleb128_u32(&mut pkt, MSG_MESSAGES_BATCH);
    write_uleb128_u64(&mut pkt, count as u64);
    pkt.extend_from_slice(chunk);
    out.push(pkt);
    chunk.clear();
}

fn append_or_flush_chunk(
    out: &mut Vec<Vec<u8>>,
    cur_chunk: &mut Vec<u8>,
    cur_count: &mut usize,
    item: &[u8],
    max_packet_bytes: usize,
) {
    // An already-framed batch must stay at the top level.
    if item.first() == Some(&(MSG_MESSAGES_BATCH as u8)) {
        flush_coalesced_chunk(out, cur_chunk, *cur_count);
        *cur_count = 0;
        out.push(item.to_vec());
        return;
    }
    if *cur_count == 0 {
        cur_chunk.extend_from_slice(item);
        *cur_count = 1;
        return;
    }
    let next_count = *cur_count + 1;
    let batch_len = 1 + uleb128_len(next_count as u64) + cur_chunk.len() + item.len();
    if next_count <= MAX_BATCH_ITEMS && batch_len <= max_packet_bytes {
        cur_chunk.extend_from_slice(item);
        *cur_count = next_count;
    } else {
        flush_coalesced_chunk(out, cur_chunk, *cur_count);
        cur_chunk.extend_from_slice(item);
        *cur_count = 1;
    }
}

/// Coalesce `messages` into `.423` packets bounded by `max_packet_bytes` (using single framed
/// packets when `count == 1` and `MessagesBatch(3)` when `count >= 2`). An individual message
/// exceeding `max_packet_bytes` is emitted intact as a standalone packet.
pub fn coalesce_messages_into_mtu_batches(
    messages: &[ReplicationMessage],
    max_packet_bytes: usize,
) -> Result<Vec<Vec<u8>>, WireError> {
    if max_packet_bytes == 0 {
        return Err(WireError::InvalidCount(0));
    }
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(messages.len().min(8));
    let mut item_buf = Vec::with_capacity(64);
    let mut cur_chunk = Vec::with_capacity(max_packet_bytes.min(1536));
    let mut cur_count = 0usize;

    for msg in messages {
        item_buf.clear();
        msg.encode_framed_into(&mut item_buf)?;
        append_or_flush_chunk(
            &mut out,
            &mut cur_chunk,
            &mut cur_count,
            &item_buf,
            max_packet_bytes,
        );
    }
    flush_coalesced_chunk(&mut out, &mut cur_chunk, cur_count);
    Ok(out)
}

/// Coalesce already-framed messages (e.g. `ClientOutboundBatch` packets) into `.423`
/// `MessagesBatch(3)` packets bounded by `max_packet_bytes`, writing directly into caller-reused
/// `slab` + `ranges` buffers with zero steady-state heap allocations.
pub fn coalesce_framed_packets_into_mtu_batches_into(
    framed_messages: &[Vec<u8>],
    max_packet_bytes: usize,
    slab: &mut Vec<u8>,
    ranges: &mut Vec<std::ops::Range<usize>>,
) -> Result<(), WireError> {
    slab.clear();
    ranges.clear();
    if max_packet_bytes == 0 {
        return Err(WireError::InvalidCount(0));
    }
    if framed_messages.is_empty() {
        return Ok(());
    }
    let mut i = 0usize;
    while i < framed_messages.len() {
        let first = &framed_messages[i];
        if first.is_empty() {
            return Err(WireError::Truncated);
        }
        if first[0] == MSG_MESSAGES_BATCH as u8 {
            let start = slab.len();
            slab.extend_from_slice(first);
            ranges.push(start..slab.len());
            i += 1;
            continue;
        }
        let mut count = 1usize;
        let mut payload_bytes = first.len();
        let mut end = i + 1;
        while end < framed_messages.len() {
            let next = &framed_messages[end];
            if next.is_empty() {
                return Err(WireError::Truncated);
            }
            if next[0] == MSG_MESSAGES_BATCH as u8 {
                break;
            }
            let next_count = count + 1;
            let batch_len = 1 + uleb128_len(next_count as u64) + payload_bytes + next.len();
            if next_count <= MAX_BATCH_ITEMS && batch_len <= max_packet_bytes {
                payload_bytes += next.len();
                count = next_count;
                end += 1;
            } else {
                break;
            }
        }
        let start = slab.len();
        if count == 1 {
            slab.extend_from_slice(first);
        } else {
            slab.reserve(1 + uleb128_len(count as u64) + payload_bytes);
            write_uleb128_u32(slab, MSG_MESSAGES_BATCH);
            write_uleb128_u64(slab, count as u64);
            for item in &framed_messages[i..end] {
                slab.extend_from_slice(item);
            }
        }
        ranges.push(start..slab.len());
        i = end;
    }
    Ok(())
}

/// Coalesce already-framed messages (e.g. `ClientOutboundBatch` packets) into `.423`
/// `MessagesBatch(3)` packets bounded by `max_packet_bytes`.
pub fn coalesce_framed_packets_into_mtu_batches(
    framed_messages: &[Vec<u8>],
    max_packet_bytes: usize,
) -> Result<Vec<Vec<u8>>, WireError> {
    if max_packet_bytes == 0 {
        return Err(WireError::InvalidCount(0));
    }
    if framed_messages.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(framed_messages.len().min(8));
    let mut i = 0usize;
    while i < framed_messages.len() {
        let first = &framed_messages[i];
        if first.is_empty() {
            return Err(WireError::Truncated);
        }
        if first[0] == MSG_MESSAGES_BATCH as u8 {
            out.push(first.clone());
            i += 1;
            continue;
        }
        let mut count = 1usize;
        let mut payload_bytes = first.len();
        let mut end = i + 1;
        while end < framed_messages.len() {
            let next = &framed_messages[end];
            if next.is_empty() {
                return Err(WireError::Truncated);
            }
            if next[0] == MSG_MESSAGES_BATCH as u8 {
                break;
            }
            let next_count = count + 1;
            let batch_len = 1 + uleb128_len(next_count as u64) + payload_bytes + next.len();
            if next_count <= MAX_BATCH_ITEMS && batch_len <= max_packet_bytes {
                payload_bytes += next.len();
                count = next_count;
                end += 1;
            } else {
                break;
            }
        }
        if count == 1 {
            out.push(first.clone());
        } else {
            let mut pkt = Vec::with_capacity(1 + uleb128_len(count as u64) + payload_bytes);
            write_uleb128_u32(&mut pkt, MSG_MESSAGES_BATCH);
            write_uleb128_u64(&mut pkt, count as u64);
            for item in &framed_messages[i..end] {
                pkt.extend_from_slice(item);
            }
            out.push(pkt);
        }
        i = end;
    }
    Ok(out)
}

/// Decode either a single framed message or an `enum=3 Messages` batch packet.
pub fn decode_message_packet(bytes: &[u8]) -> Result<Vec<ReplicationMessage>, WireError> {
    match ReplicationMessage::decode_framed(bytes)? {
        ReplicationMessage::MessagesBatch(items) => Ok(items),
        single => Ok(vec![single]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn door_states_2bit_round_trips_across_byte_boundaries() {
        for len in [0usize, 1, 4, 5, 13] {
            let flags: Vec<bool> = (0..len).map(|i| i % 3 == 1 || i % 5 == 0).collect();
            let encoded = encode_door_states_2bit(&flags);
            assert_eq!(encoded.len(), len.div_ceil(4));
            let decoded = decode_door_states_2bit(&encoded, len).expect("decode 2bit");
            assert_eq!(decoded, flags);
        }
        assert_eq!(
            decode_door_states_2bit(&[0x00], 5),
            Err(WireError::Truncated)
        );
    }

    #[test]
    fn static_door_animation_update_round_trips() {
        let oid = 0x8004_6000_6A81_AB3Fu64;
        let msg = UpdateBuildingMsg::static_door_animation_update(
            oid,
            vec![1.0, 0.0, 1.0],
            &[false, true, false],
        );
        let mask = msg.opt_mask();
        assert_ne!(mask & (1 << 8), 0);
        assert_ne!(mask & (1 << 17), 0);
        let wire = ReplicationMessage::UpdateBuilding(msg.clone())
            .encode_framed()
            .expect("encode static door update");
        let decoded = decode_message_packet(&wire).expect("decode static door update");
        assert_eq!(decoded.len(), 1);
        match &decoded[0] {
            ReplicationMessage::UpdateBuilding(got) => {
                assert_eq!(got, &msg);
                assert_eq!(got.vehicle.animations.as_deref(), Some(&[1.0, 0.0, 1.0][..]));
                let locks = decode_door_states_2bit(
                    got.door_states.as_deref().expect("door_states"),
                    3,
                )
                .expect("decode locks");
                assert_eq!(locks, vec![false, true, false]);
            }
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[test]
    fn network_movement_approval_round_trips() {
        let object_id = 0x0102_0304_0506_0708u64;
        let ack_input_ts = 0x1122_3344u32;
        let move_ts = 0x5566_7788u32;
        let msg = NetworkMovementMsg::approval(object_id, ack_input_ts, move_ts);
        assert_eq!(msg.data.len(), 17);
        assert_eq!(msg.decode_approval(), Some((0, ack_input_ts, object_id, move_ts)));

        let wire = ReplicationMessage::NetworkMovement(msg.clone())
            .encode_framed()
            .expect("encode NetworkMovement");
        assert!(wire.starts_with(&[31, 17]));

        let decoded = decode_message_packet(&wire).expect("decode NetworkMovement");
        assert_eq!(decoded, vec![ReplicationMessage::NetworkMovement(msg)]);
    }

    #[test]
    fn update_entity_ai_incremental_46_and_sj_delete_item_20_round_trip() {
        let oid = 0x1F7Cu64;
        let sync_bytes = encode_var_quantity_script_sync(62.5, 0.0, 125.0, true);
        let msg = UpdateEntityAiIncrementalMsg::script_sync(oid, sync_bytes.clone());
        let wire = ReplicationMessage::UpdateEntityAiIncremental(msg.clone())
            .encode_framed()
            .expect("encode Msg 46");
        assert_eq!(wire[0], 46);
        assert_eq!(wire[1], 0x01); // 1-bit presence mask set
        assert_eq!(
            stream_route_for_enum(MSG_UPDATE_ENTITY_AI_INCREMENTAL),
            Some(StreamRoute::SecondaryUpdate2)
        );
        let decoded = decode_message_packet(&wire).expect("decode Msg 46");
        assert_eq!(decoded, vec![ReplicationMessage::UpdateEntityAiIncremental(msg)]);
        assert_eq!(
            decode_var_quantity_script_sync(&sync_bytes, 0.0, 125.0, true).unwrap(),
            Some(62.5)
        );

        let empty_msg = UpdateEntityAiIncrementalMsg {
            object_id: oid,
            script_synchronization: None,
        };
        let empty_wire = ReplicationMessage::UpdateEntityAiIncremental(empty_msg.clone())
            .encode_framed()
            .unwrap();
        assert_eq!(empty_wire[1], 0x00);
        assert_eq!(
            decode_message_packet(&empty_wire).unwrap(),
            vec![ReplicationMessage::UpdateEntityAiIncremental(empty_msg)]
        );

        let sj = SyncJunctureMsg::delete_item(oid);
        assert_eq!(sj.juncture_id, SJ_DELETE_ITEM);
        assert_eq!(SJ_DELETE_ITEM, 20);
        let mut pr = crate::wire_codec::ParamsReader::new(&sj.params);
        assert_eq!(pr.read_network_id().unwrap(), oid);
        assert!(pr.is_empty());
    }

    #[test]
    fn create_weapon_default_empty_muzzle_is_2_bytes_and_round_trips_with_fsm() {
        assert_eq!(CreateWeaponMsg::default_empty_muzzle(), vec![0x00, 0x00]);
        assert_eq!(CreateWeaponMsg::default_fsm_state(), vec![0x00]);
        let cw = CreateWeaponMsg {
            vehicle: CreateVehicleMsg {
                object_id: 0x4321,
                entity_type: Some("M4A1".to_owned()),
                ..Default::default()
            },
            script_synchronization: None,
            current_muzzle: Some(0),
            muzzles: Some(vec![CreateWeaponMsg::default_empty_muzzle()]),
            fsm_state: Some(CreateWeaponMsg::default_fsm_state()),
        };
        let wire = ReplicationMessage::CreateWeapon(cw.clone())
            .encode_framed()
            .unwrap();
        // Verify trailing muzzle bytes ([0x01, 0x00, 0x00]) + fsm_state ([0x01, 0x00]) at end of packet
        assert!(wire.ends_with(&[0x01, 0x01, 0x00, 0x00, 0x01, 0x00]));
        let decoded = decode_message_packet(&wire).unwrap();
        assert_eq!(decoded, vec![ReplicationMessage::CreateWeapon(cw)]);

        // Non-empty chambered muzzle (`currentMode = 0`, `ammo_count = 1`, `ammo_type_id = 5`, `damage = 1.0`)
        // serialized with retail ParamsWriter int+float before `fsm_state = [0x00]`.
        let mut muzzle = Vec::new();
        write_int(&mut muzzle, 0, 2).unwrap();
        write_uleb128_u64(&mut muzzle, 1);
        let mut pw = ParamsWriter::new();
        pw.write_int(5);
        pw.write_float(1.0).unwrap();
        muzzle.extend_from_slice(pw.as_bytes());
        let chambered = CreateWeaponMsg {
            vehicle: CreateVehicleMsg {
                object_id: 0x4322,
                entity_type: Some("M4A1".to_owned()),
                ..Default::default()
            },
            script_synchronization: None,
            current_muzzle: Some(0),
            muzzles: Some(vec![muzzle]),
            fsm_state: Some(CreateWeaponMsg::default_fsm_state()),
        };
        let wire_chambered = ReplicationMessage::CreateWeapon(chambered.clone())
            .encode_framed()
            .unwrap();
        let dec_chambered = decode_message_packet(&wire_chambered).unwrap();
        assert_eq!(
            dec_chambered,
            vec![ReplicationMessage::CreateWeapon(chambered)]
        );
    }

    #[test]
    fn fire_weapon_29_shot_event_batch_111_and_impact_effects_round_trip() {
        let fire = FireWeaponMsg {
            weapon_oid: 0x1_0000_0055,
            weapon_type: "AKM".to_owned(),
            muzzle: 0,
            mode: 1,
            pos: [6500.0, 12.5, 2500.0],
            weapon_sound_ext_index: -1,
            shooter_inside_building: false,
            shooter_inside_vehicle: false,
            obstruction: 0.25,
            occlusion: 0.1,
        };
        let fire_wire = ReplicationMessage::FireWeapon(fire.clone())
            .encode_framed()
            .unwrap();
        assert_eq!(fire_wire[0], MSG_FIRE_WEAPON as u8);
        assert_eq!(
            decode_message_packet(&fire_wire).unwrap(),
            vec![ReplicationMessage::FireWeapon(fire)]
        );

        let batch = ShotEventBatchMsg {
            response: false,
            events: vec![Some(ShotEventMsg {
                source_oid: 0x1_0000_0055,
                projectile_id: [1, 0, 0, 0, 2, 3],
                terminate: true,
                simulation_time: 450,
                in_pos: [6500.0, 12.5, 2500.0],
                in_speed: [0.0, 0.0, 715.0],
                out_pos: [6500.0, 12.4, 2550.0],
                out_speed: [0.0, -1.0, 650.0],
                hits: vec![Some(FirearmDamageMsg {
                    target_oid: 0x1_0000_0099,
                    components: vec![1, 4],
                    proxies: Vec::new(),
                    packed_flags: 3,
                    hit_obj_pos: [6500.0, 11.0, 2550.0],
                    hit_obj_rot_raw: 0x1234_5678,
                    in_pos: [6500.0, 12.4, 2550.0],
                    in_speed: [0.0, -1.0, 650.0],
                    out_pos: [6500.0, 12.4, 2550.2],
                    out_speed: [0.0, -0.5, 620.0],
                    surf_normal_raw: 0x89AB_CDEF,
                    surface: "cp_concrete".to_owned(),
                    hit_sound: 2,
                })],
            })],
        };
        let batch_wire = ReplicationMessage::ShotEventBatch(batch.clone())
            .encode_framed()
            .unwrap();
        assert_eq!(batch_wire[0], MSG_SHOT_EVENT_BATCH as u8);
        assert_eq!(
            decode_message_packet(&batch_wire).unwrap(),
            vec![ReplicationMessage::ShotEventBatch(batch)]
        );

        let imp = ImpactEffectsMsg {
            msg_type: MSG_IMPACT_EFFECTS_28,
            sources: Vec::new(),
            direct_hit_oid: 0x1_0000_0099,
            component_index: 2,
            ammo_type: "Bullet_762x39".to_owned(),
            surface: "cp_concrete".to_owned(),
            is_water: false,
            pos: Some([6500.0, 12.4, 2550.0]),
            surf_normal: Some([0.0, 1.0, 0.0]),
            ..Default::default()
        };
        let imp_wire = ReplicationMessage::ImpactEffects(imp.clone())
            .encode_framed()
            .unwrap();
        assert_eq!(imp_wire[0], MSG_IMPACT_EFFECTS_28 as u8);
        assert_eq!(
            decode_message_packet(&imp_wire).unwrap(),
            vec![ReplicationMessage::ImpactEffects(imp)]
        );

        let create_shot = ReplicationMessage::CreateShot(CreateShotMsg {
            object_id: 9001,
            ammo_type: Some("Bullet_556x45".to_owned()),
            parent: Some(42),
            time_to_live: Some(6.0),
            create_pos: Some([6500.0, 12.0, 2500.0]),
            create_speed: Some([0.0, 0.0, 850.0]),
            create_orient: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        });
        assert_eq!(
            decode_message_packet(&create_shot.encode_framed().unwrap()).unwrap(),
            vec![create_shot]
        );
        let update_shot = ReplicationMessage::UpdateShot(UpdateShotMsg::health_update(
            9001,
            false,
            0,
            None,
        ));
        assert_eq!(
            decode_message_packet(&update_shot.encode_framed().unwrap()).unwrap(),
            vec![update_shot]
        );
        let create_pawn = ReplicationMessage::CreatePawn(CreatePawnMsg::from_vehicle(
            CreateVehicleMsg {
                object_id: 9002,
                entity_type: Some("SurvivorM_Mirek".to_owned()),
                ..Default::default()
            },
        ));
        assert_eq!(
            decode_message_packet(&create_pawn.encode_framed().unwrap()).unwrap(),
            vec![create_pawn]
        );
        let upd_pawn = ReplicationMessage::UpdatePositionPawnIncremental(
            UpdatePositionPawnIncrementalMsg {
                object_id: 9002,
                update_state: Some(vec![1, 2, 3]),
            },
        );
        assert_eq!(
            decode_message_packet(&upd_pawn.encode_framed().unwrap()).unwrap(),
            vec![upd_pawn]
        );
    }

    #[test]
    fn create_car_boat_update_car_crew_and_transport_incremental_roundtrip() {
        let create_car = CreateTransportMsg {
            vehicle: CreateVehicleMsg {
                object_id: 0x2000_0001,
                is_static_creation: Some(false),
                is_destroyed: Some(false),
                is_custom_primary: Some(false),
                creation_position: Some([6510.0, 12.0, 2500.0]),
                creation_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
                creation_scale: Some(1.0),
                list: Some(0),
                entity_type: Some("OffroadHatchback".to_owned()),
                shape: Some(String::new()),
                create_location: Some(encode_ground_create_location(
                    [6510.0, 12.0, 2500.0],
                    [0.0, 0.0, 0.0, 1.0],
                )),
                ..Default::default()
            },
            script_synchronization: Some(vec![0xAA, 0xBB]),
            initial_state: None,
        };
        let car_wire = ReplicationMessage::CreateCar(create_car.clone())
            .encode_framed()
            .unwrap();
        assert_eq!(car_wire[0], MSG_CREATE_CAR as u8);
        assert_eq!(
            stream_route_for_enum(MSG_CREATE_CAR),
            Some(StreamRoute::ObjectGuaranteed)
        );
        assert_eq!(
            decode_message_packet(&car_wire).unwrap(),
            vec![ReplicationMessage::CreateCar(create_car.clone())]
        );

        let boat_wire = ReplicationMessage::CreateBoat(CreateTransportMsg::from_vehicle(
            CreateVehicleMsg {
                object_id: 0x2000_0002,
                entity_type: Some("Boat_01_Orange".to_owned()),
                ..create_car.vehicle.clone()
            },
        ))
        .encode_framed()
        .unwrap();
        assert_eq!(boat_wire[0], MSG_CREATE_BOAT as u8);
        assert_eq!(
            stream_route_for_enum(MSG_CREATE_BOAT),
            Some(StreamRoute::ObjectGuaranteed)
        );
        assert!(matches!(
            decode_message_packet(&boat_wire).unwrap().as_slice(),
            [ReplicationMessage::CreateBoat(m)] if m.vehicle.entity_type.as_deref() == Some("Boat_01_Orange")
        ));

        let mut upd_car = UpdateTransportMsg::crew_update(0x2000_0001, vec![0x1000_0001, 0, 0x1000_0002, 0]);
        upd_car.pilot_light = Some(true);
        let upd_wire = ReplicationMessage::UpdateCar(upd_car.clone())
            .encode_framed()
            .unwrap();
        assert_eq!(upd_wire[0], MSG_UPDATE_CAR as u8);
        assert_eq!(stream_route_for_enum(MSG_UPDATE_CAR), Some(StreamRoute::Update0));
        assert_eq!(
            decode_message_packet(&upd_wire).unwrap(),
            vec![ReplicationMessage::UpdateCar(upd_car)]
        );

        let inc = UpdatePositionTransportIncrementalMsg {
            object_id: 0x2000_0001,
            update_state: Some(vec![1, 2, 3, 4]),
        };
        let inc_wire = ReplicationMessage::UpdatePositionTransportIncremental(inc.clone())
            .encode_framed()
            .unwrap();
        assert_eq!(inc_wire[0], MSG_UPDATE_POSITION_TRANSPORT_INCREMENTAL as u8);
        assert_eq!(
            stream_route_for_enum(MSG_UPDATE_POSITION_TRANSPORT_INCREMENTAL),
            Some(StreamRoute::Volatile3)
        );
        assert_eq!(
            decode_message_packet(&inc_wire).unwrap(),
            vec![ReplicationMessage::UpdatePositionTransportIncremental(inc)]
        );
    }

    #[test]
    fn truncated_batch_and_shot_event_counts_fail_without_large_allocation() {
        // MSG_MESSAGES_BATCH (3), count = 50_000, empty trailing payload
        let bad_batch = [0x03, 0xD0, 0x86, 0x03];
        assert!(matches!(decode_message_packet(&bad_batch), Err(WireError::Truncated)));

        // MSG_SHOT_EVENT_BATCH (111), response=false, ev_cnt=50_000
        let bad_shots = [0x6F, 0x00, 0xD0, 0x86, 0x03];
        assert!(matches!(decode_message_packet(&bad_shots), Err(WireError::Truncated)));
    }

    #[test]
    fn sj_stamina_validates_two_floats_and_retail_bool_cooldown() {
        let mut pw = ParamsWriter::with_capacity(16);
        pw.write_float(75.5).unwrap();
        pw.write_float(100.0).unwrap();
        pw.write_bool(true);
        assert_eq!(
            pw.as_bytes(),
            &[
                0xCA,
                0x00, 0x00, 0x97, 0x42, // 75.5f32 LE
                0xCA,
                0x00, 0x00, 0xC8, 0x42, // 100.0f32 LE
                0x01,
            ]
        );
        let sj = SyncJunctureMsg {
            juncture_id: SJ_STAMINA,
            params: pw.into_bytes(),
        };
        sj.validate_params().unwrap();
    }

    #[test]
    fn verified_primitive_script_rpc_builders_roundtrip() {
        use crate::wire_codec::QStreamReader;
        let note = ScriptRpcMsg::write_note(42, "hello");
        assert_eq!(note.rpc_type, ERPC_WRITE_NOTE);
        assert_eq!(note.rpc_target, 42);
        let mut nr = QStreamReader::new(&note.rpc_params);
        assert_eq!(nr.read_string().unwrap(), "hello");

        let qb = ScriptRpcMsg::init_set_quickbar(7, &[(101, 0), (202, 3)]);
        assert_eq!(qb.rpc_type, ERPC_INIT_SET_QUICKBAR);
        let mut qbr = QStreamReader::new(&qb.rpc_params);
        assert_eq!(qbr.read_i32().unwrap(), 2);
        assert_eq!(qbr.read_object().unwrap(), 101);
        assert_eq!(qbr.read_i32().unwrap(), 0);

        let heli = ScriptRpcMsg::sound_helicrash([10.0, 20.0, 30.0], 123);
        assert_eq!(heli.rpc_type, ERPC_SOUND_HELICRASH);
        let art = ScriptRpcMsg::sound_artillery([1.0, 2.0, 3.0]);
        assert_eq!(art.rpc_type, ERPC_SOUND_ARTILLERY);
        let cont = ScriptRpcMsg::sound_contamination([4.0, 5.0, 6.0]);
        assert_eq!(cont.rpc_type, ERPC_SOUND_CONTAMINATION);
        let lock = ScriptRpcMsg::code_lock_response(99, true);
        assert_eq!(lock.rpc_type, ERPC_CODE_LOCK_RESPONSE);
        let mut lr = QStreamReader::new(&lock.rpc_params);
        assert!(lr.read_bool().unwrap());
    }

    #[test]
    fn firearm_class_check_covers_cr527_pioneer_bizon_and_savannah() {
        for cls in ["CR527", "CR527_Black", "Pioneer", "Bizon", "PP19_Bizon", "Savannah"] {
            assert!(
                is_firearm_weapon_class(cls),
                "expected {cls} to be classified as a firearm weapon class"
            );
        }
    }

    #[test]
    fn ammo_type_net_id_and_update_magazine_bit18_roundtrip() {
        // Exact DayZ 1.30 AmmoTypes::HashName (`r13d = 0`, `h = h * 37 + tolower(c)`).
        let bullet = bullet_classname_for_magazine_or_ammo("Mag_IJ70_8Rnd").unwrap();
        assert_eq!(bullet, "Bullet_380");
        assert_eq!(
            bullet_classname_for_magazine_or_ammo("Ammo_380"),
            Some("Bullet_380")
        );
        let expected_hash = "bullet_380"
            .bytes()
            .fold(0i32, |h, b| h.wrapping_mul(37).wrapping_add(i32::from(b as i8)));
        let hash = ammo_type_net_id(bullet);
        assert_eq!(hash, expected_hash);
        assert_ne!(hash, 0);
        assert!(is_magazine_item_class("Clip_762x39_10Rnd"));

        let cartridges = vec![
            MagazineCartridge {
                ammo_type_id: hash,
                damage: 0.0,
            },
            MagazineCartridge {
                ammo_type_id: hash,
                damage: 0.25,
            },
        ];
        let msg = ReplicationMessage::UpdateMagazine(UpdateInventoryItemMsg {
            vehicle: UpdateVehicleMsg {
                object_id: 0x1234,
                ..Default::default()
            },
            pilot_light: None,
            collision_light: None,
            is_pending_deletion: None,
            inventory_lock_data: None,
            inventory_script_lock_count: None,
            attachment_locks: None,
            textures: None,
            materials: None,
            is_on: None,
            ammo: Some(cartridges.clone()),
        });
        let framed = msg.encode_framed().expect("encode UpdateMagazine bit 18");
        let msgs = decode_message_packet(&framed).expect("decode UpdateMagazine bit 18");
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            ReplicationMessage::UpdateMagazine(decoded) => {
                assert_eq!(decoded.vehicle.object_id, 0x1234);
                let got = decoded.ammo.as_deref().expect("decoded bit 18 ammo");
                assert_eq!(got.len(), cartridges.len());
                for (g, w) in got.iter().zip(cartridges.iter()) {
                    assert_eq!(g.ammo_type_id, w.ammo_type_id);
                    assert!(
                        (g.damage - w.damage).abs() < 1e-4,
                        "quantized damage drift: got {}, want {}",
                        g.damage,
                        w.damage
                    );
                }
            }
            other => panic!("expected UpdateMagazine, got {other:?}"),
        }
    }
}
