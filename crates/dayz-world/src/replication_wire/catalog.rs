//! 1.30.164446 registrations. Width and field count alone do not
//! determine a byte length or authorize decoding an unknown payload.
use super::StreamRoute;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRegistry {
    Client,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageDescriptor {
    pub kind: NetworkMessageType,
    pub name: &'static str,
    pub op: i8,
    pub route: StreamRoute,
    pub mask_bits: u8,
    pub fields: u8,
}

impl MessageDescriptor {
    pub const fn max_mask_bytes(self) -> u8 {
        self.mask_bits.div_ceil(7)
    }

    pub const fn id(self, registry: MessageRegistry) -> Option<u32> {
        let client = self.kind as u32;
        match (registry, client) {
            (MessageRegistry::Server, 150 | 151) => None,
            (MessageRegistry::Server, 152..) => Some(client - 2),
            _ => Some(client),
        }
    }
}

macro_rules! registry {
    ($($id:literal $name:ident $constant:ident $route:ident $bits:literal $fields:literal,)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u32)]
        pub enum NetworkMessageType { $($name = $id,)+ }
        $(pub const $constant: u32 = NetworkMessageType::$name as u32;)+
        pub const NETWORK_MESSAGES: [MessageDescriptor; 155] = [
            $(MessageDescriptor {
                kind: NetworkMessageType::$name, name: stringify!($name),
                op: StreamRoute::$route as i8, route: StreamRoute::$route,
                mask_bits: $bits, fields: $fields,
            },)+
        ];
    };
}

// Registration op and stream flag agree on every row in this build.
// Client ID, name, public constant, route, mask width, field count.
registry! {
    0 MsgFormatItem MSG_MSG_FORMAT_ITEM ObjectGuaranteed 0 2,
    1 MsgFormat MSG_MSG_FORMAT ObjectGuaranteed 0 2,
    2 RequestIdentity MSG_REQUEST_IDENTITY ObjectGuaranteed 0 11,
    3 Messages MSG_MESSAGES_BATCH ObjectGuaranteed 0 0,
    4 ServerState MSG_SERVER_STATE ControlGuaranteed 0 1,
    5 ClientState MSG_CLIENT_STATE ControlGuaranteed 0 1,
    6 PlayerClientState MSG_PLAYER_CLIENT_STATE ControlGuaranteed 0 2,
    7 AskForHiveUpdate MSG_ASK_FOR_HIVE_UPDATE ControlGuaranteed 0 1,
    8 AskForHiveUpdateResponse MSG_ASK_FOR_HIVE_UPDATE_RESPONSE ControlGuaranteed 0 1,
    9 UpdateNetworkInputActions MSG_UPDATE_NETWORK_INPUT_ACTIONS Update0 0 2,
    10 CreateIdentity MSG_CREATE_IDENTITY ObjectGuaranteed 0 16,
    11 Logout MSG_LOGOUT ObjectGuaranteed 0 1,
    12 Chat MSG_CHAT ObjectGuaranteed 0 4,
    13 BunkerCodeStart MSG_BUNKER_CODE_START ControlGuaranteed 0 0,
    14 BunkerCode MSG_BUNKER_CODE ControlGuaranteed 0 1,
    15 BunkerCodeEnd MSG_BUNKER_CODE_END ControlGuaranteed 0 1,
    16 BunkerCodeSetSpeed MSG_BUNKER_CODE_SET_SPEED ControlGuaranteed 0 4,
    17 BunkerCodeSetBunkerRepeat MSG_BUNKER_CODE_SET_BUNKER_REPEAT ControlGuaranteed 0 1,
    18 BunkerCodeSetTotalRepeat MSG_BUNKER_CODE_SET_TOTAL_REPEAT ControlGuaranteed 0 1,
    19 BunkerCodeSetPauseBetweenBunkers MSG_BUNKER_CODE_SET_PAUSE_BETWEEN_BUNKERS ControlGuaranteed 0 1,
    20 MissionHeader MSG_MISSION_HEADER ObjectGuaranteed 0 29,
    21 SelectPlayer MSG_SELECT_PLAYER ObjectGuaranteed 0 1,
    22 SelectSpectator MSG_SELECT_SPECTATOR ControlGuaranteed 0 2,
    23 SpectatorUpdate MSG_SPECTATOR_UPDATE ControlGuaranteed 0 1,
    24 AskForMoveVector MSG_ASK_FOR_MOVE_VECTOR ObjectGuaranteed 0 2,
    25 AskForMoveMatrix MSG_ASK_FOR_MOVE_MATRIX ObjectGuaranteed 0 3,
    26 ExplosionEffects MSG_IMPACT_EFFECTS_SOURCES ObjectGuaranteed 0 12,
    27 FirearmEffects MSG_IMPACT_EFFECTS_27 ObjectGuaranteed 0 11,
    28 CloseCombatEffects MSG_IMPACT_EFFECTS_28 ObjectGuaranteed 0 7,
    29 FireWeapon MSG_FIRE_WEAPON ObjectGuaranteed 0 10,
    30 SyncJuncture MSG_SYNC_JUNCTURE ObjectGuaranteed 0 2,
    31 NetworkMovement MSG_NETWORK_MOVEMENT ObjectGuaranteed 0 1,
    32 DeleteObject MSG_DELETE_OBJECT ObjectGuaranteed 0 1,
    33 CreateObject MSG_CREATE_OBJECT ObjectGuaranteed 7 8,
    34 UpdateObject MSG_UPDATE_OBJECT Update0 3 4,
    35 CreateVehicle MSG_CREATE_VEHICLE ObjectGuaranteed 16 17,
    36 UpdateVehicle MSG_UPDATE_VEHICLE Update0 9 10,
    37 UpdatePositionVehicle MSG_UPDATE_POSITION_VEHICLE UpdatePosition1 4 5,
    38 BacktrackingStateVehicle MSG_BACKTRACKING_STATE_VEHICLE Backtracking5 0 6,
    39 CreateShot MSG_CREATE_SHOT ObjectGuaranteed 6 7,
    40 UpdateShot MSG_UPDATE_SHOT Update0 9 10,
    41 CreateSoundOnVehicle MSG_CREATE_SOUND_ON_VEHICLE ObjectGuaranteed 18 19,
    42 CreateObjectDestructed MSG_CREATE_OBJECT_DESTRUCTED ObjectGuaranteed 18 19,
    43 CreateWeapon MSG_CREATE_WEAPON ObjectGuaranteed 20 21,
    44 CreateVehicleAI MSG_CREATE_ENTITY_AI ObjectGuaranteed 17 18,
    45 UpdateVehicleAI MSG_UPDATE_ENTITY_AI Update0 17 18,
    46 UpdateVehicleAIIncremental MSG_UPDATE_ENTITY_AI_INCREMENTAL SecondaryUpdate2 1 2,
    47 UpdateScriptedEntity MSG_UPDATE_SCRIPTED_ENTITY Update0 21 22,
    48 CreatePawn MSG_CREATE_PAWN ObjectGuaranteed 18 19,
    49 UpdatePositionPawnIncremental MSG_UPDATE_POSITION_PAWN_INCREMENTAL Volatile3 1 2,
    50 CreateVehicleBrain MSG_CREATE_VEHICLE_BRAIN ObjectGuaranteed 21 22,
    51 UpdateVehicleBrain MSG_UPDATE_PERSON Update0 18 19,
    52 CreateDayZPlayer MSG_CREATE_DAYZ_PLAYER ObjectGuaranteed 21 22,
    53 UpdatePositionDayZPlayerIncremental MSG_UPDATE_DAYZ_PLAYER Volatile3 2 3,
    54 BacktrackingStateDayZPlayer MSG_BACKTRACKING_STATE_DAYZ_PLAYER Backtracking5 0 6,
    55 CreateDayZCreature MSG_CREATE_DAYZ_CREATURE ObjectGuaranteed 17 19,
    56 UpdateDayZCreature MSG_UPDATE_DAYZ_CREATURE Update0 18 19,
    57 UpdateDayZCreatureIncremental MSG_UPDATE_DAYZ_CREATURE_INCREMENTAL SecondaryUpdate2 2 3,
    58 UpdateDayZCreatureAIIncremental MSG_UPDATE_DAYZ_CREATURE_AI_INCREMENTAL SecondaryUpdate2 3 4,
    59 CreateTransport MSG_CREATE_TRANSPORT ObjectGuaranteed 18 19,
    60 UpdateTransport MSG_UPDATE_TRANSPORT Update0 18 19,
    61 UpdatePositionTransportIncremental MSG_UPDATE_POSITION_TRANSPORT_INCREMENTAL Volatile3 1 2,
    62 CreateCar MSG_CREATE_CAR ObjectGuaranteed 18 19,
    63 UpdateCar MSG_UPDATE_CAR Update0 18 19,
    64 CreateBoat MSG_CREATE_BOAT ObjectGuaranteed 18 19,
    65 CreateMotorbike MSG_CREATE_MOTORBIKE ObjectGuaranteed 18 19,
    66 NetworkCommand MSG_NETWORK_COMMAND ObjectGuaranteed 0 2,
    67 PlayerUpdate MSG_PLAYER_UPDATE UpdatePosition1 10 10,
    68 MissionParams MSG_MISSION_PARAMS ControlGuaranteed 0 4,
    69 UpdateTransferAmmoInfo MSG_UPDATE_TRANSFER_AMMO_INFO Update0 0 2,
    70 VoiceOn MSG_VOICE_ON ControlGuaranteed 0 2,
    71 CreateDynSoundSource MSG_CREATE_DYN_SOUND_SOURCE ObjectGuaranteed 17 18,
    72 LocalizedChat MSG_LOCALIZED_CHAT ControlGuaranteed 0 3,
    73 ServerTimeout MSG_SERVER_TIMEOUT ControlGuaranteed 0 1,
    74 CompressedDataSegment MSG_COMPRESSED_DATA_SEGMENT ControlGuaranteed 0 5,
    75 CompressedDataEnd MSG_COMPRESSED_DATA_END ControlGuaranteed 0 6,
    76 CompressedData MSG_COMPRESSED_DATA ControlGuaranteed 0 6,
    77 DataSignatureAsk MSG_DATA_SIGNATURE_ASK ControlGuaranteed 0 2,
    78 DataSignatureAnswer MSG_DATA_SIGNATURE_ANSWER ControlGuaranteed 0 8,
    79 HackedData MSG_HACKED_DATA ControlGuaranteed 0 2,
    80 ReportCheat MSG_REPORT_CHEAT ControlGuaranteed 0 1,
    81 Disconnect MSG_DISCONNECT ControlGuaranteed 0 1,
    82 BattlEye MSG_BATTL_EYE ControlGuaranteed 0 1,
    83 LocPlayerInfo MSG_LOC_PLAYER_INFO ObjectGuaranteed 0 3,
    84 LocPlayerInfoList MSG_LOC_PLAYER_INFO_LIST ObjectGuaranteed 0 1,
    85 ServerTime MSG_SERVER_TIME ControlGuaranteed 0 8,
    86 ServerAdmin MSG_SERVER_ADMIN ControlGuaranteed 0 1,
    87 FileSignatureAsk MSG_FILE_SIGNATURE_ASK ControlGuaranteed 0 2,
    88 FileSignatureAnswer MSG_FILE_SIGNATURE_ANSWER ControlGuaranteed 0 8,
    89 ServerInfo MSG_SERVER_INFO ControlGuaranteed 0 2,
    90 AskWeaponSynch MSG_ASK_WEAPON_SYNCH ControlGuaranteed 0 1,
    91 UpdateWeapon MSG_UPDATE_WEAPON Update0 21 22,
    92 UpdatePositionWeapon MSG_UPDATE_POSITION_WEAPON UpdatePosition1 5 6,
    93 CreateMuzzle MSG_CREATE_MUZZLE ObjectGuaranteed 0 2,
    94 UpdateMuzzle MSG_UPDATE_MUZZLE Update0 0 1,
    95 UpdatePositionMuzzle MSG_UPDATE_POSITION_MUZZLE UpdatePosition1 0 0,
    96 UpdateMagazine MSG_UPDATE_MAGAZINE Update0 19 20,
    97 UpdateInventoryItem MSG_UPDATE_INVENTORY_ITEM Update0 18 19,
    98 CreateBuilding MSG_CREATE_BUILDING ObjectGuaranteed 18 19,
    99 UpdateBuilding MSG_UPDATE_BUILDING Update0 18 19,
    100 InteractBuilding MSG_INTERACT_BUILDING Update0 0 2,
    101 ScriptRPC MSG_SCRIPT_RPC ControlGuaranteed 0 3,
    102 UpdateItemGrenade MSG_UPDATE_ITEM_GRENADE Update0 19 20,
    103 UpdateItemRadio MSG_UPDATE_ITEM_RADIO Update0 20 21,
    104 UpdateItemTransmitter MSG_UPDATE_ITEM_TRANSMITTER Update0 22 23,
    105 UpdatePASBroadcaster MSG_PAS_BROADCASTER_STATE Update0 19 20,
    106 UpdatePASReceiver MSG_PAS_RECEIVER_STATE Update0 18 19,
    107 UpdateStaticTransmitter MSG_TRANSMITTER_STATE Update0 21 22,
    108 ServerFps MSG_SERVER_FPS ControlGuaranteed 0 3,
    109 StatusChat MSG_STATUS_CHAT ControlGuaranteed 0 2,
    110 ShotEvent MSG_SHOT_EVENT ObjectGuaranteed 0 9,
    111 ShotEventBatch MSG_SHOT_EVENT_BATCH ObjectGuaranteed 0 2,
    112 ShotDiag MSG_SHOT_DIAG ControlGuaranteed 0 5,
    113 FirearmDamage MSG_FIREARM_DAMAGE ObjectGuaranteed 0 13,
    114 AskForDamageSystemDiag MSG_ASK_FOR_DAMAGE_SYSTEM_DIAG ControlGuaranteed 0 2,
    115 DamageSystemDiagAnswer MSG_DAMAGE_SYSTEM_DIAG_ANSWER ControlGuaranteed 0 7,
    116 AskForBuildingDiag MSG_ASK_FOR_BUILDING_DIAG ControlGuaranteed 0 2,
    117 BuildingDiagAnswer MSG_BUILDING_DIAG_ANSWER ControlGuaranteed 0 5,
    118 AskForInventoryDebugDump MSG_ASK_FOR_INVENTORY_DEBUG_DUMP ControlGuaranteed 0 1,
    119 SetInventoryDebugDumpSize MSG_SET_INVENTORY_DEBUG_DUMP_SIZE ControlGuaranteed 0 2,
    120 AskForStaticInventoryDebugDump MSG_ASK_FOR_STATIC_INVENTORY_DEBUG_DUMP ControlGuaranteed 0 0,
    121 SetStaticInventoryDebugDumpSize MSG_SET_STATIC_INVENTORY_DEBUG_DUMP_SIZE ControlGuaranteed 0 1,
    122 InventoryCommand MSG_INVENTORY_COMMAND ControlGuaranteed 0 2,
    123 WeatherInit MSG_WEATHER_INIT ControlGuaranteed 0 19,
    124 WeatherUpdate MSG_WEATHER_UPDATE ControlGuaranteed 0 4,
    125 WeatherWind MSG_WEATHER_WIND ControlGuaranteed 0 3,
    126 WeatherStorm MSG_WEATHER_STORM ControlGuaranteed 0 3,
    127 WeatherProperty MSG_WEATHER_PROPERTY ControlGuaranteed 0 10,
    128 WeatherPropertyInit MSG_WEATHER_PROPERTY_INIT ControlGuaranteed 0 13,
    129 PositionOnServer MSG_POSITION_ON_SERVER ObjectGuaranteed 0 6,
    130 PositionOnServerToggled MSG_POSITION_ON_SERVER_TOGGLED ObjectGuaranteed 0 2,
    131 RequestRespawn MSG_REQUEST_RESPAWN ObjectGuaranteed 0 0,
    132 LogoutRequest MSG_LOGOUT_REQUEST ObjectGuaranteed 0 1,
    133 LogoutResponse MSG_LOGOUT_RESPONSE ObjectGuaranteed 0 1,
    134 CameraPosition MSG_CAMERA_POSITION ObjectGuaranteed 0 1,
    135 LoginData MSG_LOGIN_DATA ObjectGuaranteed 0 1,
    136 LoginTime MSG_LOGIN_TIME ObjectGuaranteed 0 4,
    137 LoginPreload MSG_LOGIN_PRELOAD ObjectGuaranteed 0 7,
    138 LoginStatus MSG_LOGIN_STATUS ObjectGuaranteed 0 2,
    139 VoiceLevel MSG_VOICE_LEVEL ControlGuaranteed 0 1,
    140 TrackingAddAgent MSG_TRACKING_ADD_AGENT ControlGuaranteed 0 2,
    141 TrackingRemoveAgent MSG_TRACKING_REMOVE_AGENT ControlGuaranteed 0 1,
    142 TrackingAddAgentPoint MSG_TRACKING_ADD_AGENT_POINT ControlGuaranteed 0 4,
    143 TrackingRemoveAgentPoint MSG_TRACKING_REMOVE_AGENT_POINT ControlGuaranteed 0 1,
    144 MuteAllRequest MSG_MUTE_ALL_REQUEST ControlGuaranteed 0 1,
    145 AskForCrashServer MSG_ASK_FOR_CRASH_SERVER ControlGuaranteed 0 1,
    146 BlockPlayersRequest MSG_BLOCK_PLAYERS_REQUEST ControlGuaranteed 0 1,
    147 ResetBlockListRequest MSG_RESET_BLOCK_LIST_REQUEST ControlGuaranteed 0 1,
    148 MutePlayersPlatformRequest MSG_MUTE_PLAYERS_PLATFORM_REQUEST ControlGuaranteed 0 1,
    149 ResetMuteListPlatformRequest MSG_RESET_MUTE_LIST_PLATFORM_REQUEST ControlGuaranteed 0 1,
    150 AttachObject MSG_ATTACH_OBJECT ControlGuaranteed 0 5,
    151 DetachObject MSG_DETACH_OBJECT ControlGuaranteed 0 1,
    152 CreateHelicopter MSG_CREATE_HELICOPTER ObjectGuaranteed 19 20,
    153 UpdateHelicopter MSG_UPDATE_HELICOPTER Update0 29 30,
    154 UpdatePositionHelicopter MSG_UPDATE_POSITION_HELICOPTER UpdatePosition1 13 14,
}

impl MessageRegistry {
    pub const fn lookup(self, id: u32) -> Option<&'static MessageDescriptor> {
        let index = match (self, id) {
            (_, 0..=149) | (Self::Client, 150..=154) => id,
            (Self::Server, 150..=152) => id + 2,
            _ => return None,
        };
        Some(&NETWORK_MESSAGES[index as usize])
    }
}

pub const fn stream_route_for_enum(id: u32) -> Option<StreamRoute> {
    match MessageRegistry::Client.lookup(id) {
        Some(entry) => Some(entry.route),
        None => None,
    }
}

use super::{
    MAX_BATCH_ITEMS, ReplicationMessage, WireError, WireReader, write_batch_count,
    write_uleb128_u32,
};

impl MessageRegistry {
    /// Convert every frame header, including batch members. Nested batches
    /// have no independent boundary and are rejected by both registries.
    pub fn encode(self, message: &ReplicationMessage) -> Result<Vec<u8>, WireError> {
        let mut buf = Vec::with_capacity(message.estimated_wire_bytes());
        self.write(message, &mut buf)?;
        Ok(buf)
    }

    fn write(self, message: &ReplicationMessage, buf: &mut Vec<u8>) -> Result<(), WireError> {
        let id = message.msg_type();
        let wire_id = Self::Client
            .lookup(id)
            .and_then(|entry| entry.id(self))
            .ok_or(WireError::InvalidMessageType(id))?;
        write_uleb128_u32(buf, wire_id);
        if let ReplicationMessage::MessagesBatch(items) = message {
            write_batch_count(buf, items.len())?;
            for item in items {
                if item.msg_type() == MSG_MESSAGES_BATCH {
                    return Err(WireError::UnsupportedFormat(MSG_MESSAGES_BATCH as u8));
                }
                self.write(item, buf)?;
            }
            Ok(())
        } else {
            message.encode_fields(buf)
        }
    }

    pub fn decode(self, bytes: &[u8]) -> Result<ReplicationMessage, WireError> {
        let mut rd = WireReader::new(bytes);
        let id = rd.read_uleb128_u32()?;
        let msg = self.read_fields(id, &mut rd)?;
        if !rd.is_empty() {
            return Err(WireError::InvalidCount(rd.remaining()));
        }
        Ok(msg)
    }

    pub(super) fn read_fields(
        self,
        id: u32,
        rd: &mut WireReader<'_>,
    ) -> Result<ReplicationMessage, WireError> {
        let entry = self.lookup(id).ok_or(WireError::InvalidMessageType(id))?;
        if id != MSG_MESSAGES_BATCH {
            return ReplicationMessage::decode_fields(entry.kind as u32, rd);
        }
        let count = rd.read_uleb128_usize()?;
        rd.checked_array_len(count, 1)?;
        if count > MAX_BATCH_ITEMS {
            return Err(WireError::InvalidCount(count));
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let sub = rd.read_uleb128_u32()?;
            if sub == MSG_MESSAGES_BATCH {
                return Err(WireError::UnsupportedFormat(MSG_MESSAGES_BATCH as u8));
            }
            items.push(self.read_fields(sub, rd)?);
        }
        Ok(ReplicationMessage::MessagesBatch(items))
    }
}
