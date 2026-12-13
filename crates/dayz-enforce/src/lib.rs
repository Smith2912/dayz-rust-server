//! Lossless byte tokenizer for the measured Enforce source corpus.
//!
//! This is an initial front-end layer, not an Enforce parser/compiler/VM.
//! Directives, quoted payloads and numeric suffixes remain raw. Punctuation is
//! emitted per byte so a future parser can resolve operators versus generics.
use std::{fmt, ops::Range};

pub mod anti_cheat;
pub mod base_building;
pub mod bodies;
pub mod combat;
pub mod crafting;
pub mod declarations;
pub mod dispatcher;
pub mod environment;
pub(crate) mod fast_hash;
pub mod fireplace;
pub mod gameplay_rpc;
pub mod mission_entry;
pub mod mission_server;
pub mod player_sim;
pub mod player_stance;
pub mod players_db;
pub mod plugin_partial;
pub mod scheduler;
pub mod script_slice;
pub mod script_vm;
pub mod storage_file;
pub mod survival;
pub mod vehicles;
pub mod world_storage;

pub use anti_cheat::{
    AntiCheatPolicy, AntiCheatTelemetry, CombatAntiCheatTelemetry, CombatValidationDecision,
    CombatValidationPolicy, CombatValidator, CombatViolationKind, InventoryValidationError,
    InventoryValidator, MovementCheckOutcome, MovementStance, MovementState, MovementValidator,
    WorldBounds,
};
pub use combat::{
    AT_WPN_ATTACH_MAGAZINE, AT_WPN_DETACH_MAGAZINE, AT_WPN_EJECT_BULLET, AT_WPN_LOAD_BULLET,
    AT_WPN_LOAD_MULTI_BULLETS_END, AT_WPN_LOAD_MULTI_BULLETS_START, AT_WPN_SET_NEXT_MUZZLE_MODE,
    AT_WPN_SWAP_MAGAZINE, AT_WPN_UNJAM, ArmorProfile, BallisticHitValidationInput,
    BallisticHitValidationOutcome, BallisticProfile, BallisticRejectReason, DamageType, FireMode,
    FirearmFireResult, FirearmSpec, HitDamageOutcome, HitDamageRequest, HitZone, MeleeProfile,
    PveKillOutcome, PvpHitOutcome, WeaponFsmOutcome, WeaponRemoteEventKind, WeaponRuntimeState,
    health_level_0_to_4, resolve_hit_against_player, resolve_hit_on_creature,
    resolve_pve_creature_hit, validate_ballistic_hit_against_creature,
    validate_ballistic_hit_against_player,
};
pub use environment::{EnvironmentSyncSnapshot, GameDateTime, WeatherState, WorldEnvironment};
pub use base_building::{
    BasePartOutcome, BaseStructureKind, BaseStructureState, CombinationLockState,
};
pub use crafting::{
    CRAFTING_RECIPES, CraftExecutionOutcome, CraftIngredientInput, CraftingRecipe,
    execute_crafting, lookup_recipe_by_id,
};
pub use fireplace::{
    CookingMethodType, CookingSlotState, FireplaceFireState, FireplaceState,
    FireplaceTickOutcome, FoodStageType,
};
pub use gameplay_rpc::{
    BuildingState, ChatBroadcastOutcome, ChatBroadcastRequest, ChatChannel,
    DoorBroadcastDescriptor, DoorState, GameplayRpcHandler, GameplayRpcTelemetry, GroundItemEntry,
    InteractBuildingRequest, InventoryCommandAction, InventoryCommandRequest, LogoutRpcOutcome,
    RespawnRequest, ScriptRpcAllowlist, ScriptRpcOutcome, ScriptRpcRequest,
    collect_ready_network_ids_within_into,
};
pub use mission_server::{
    MissionLifecycle, StartingGearDescriptor, VanillaChernarusMission, WorldInitConfig,
};
pub use player_sim::{
    MAX_WALKABLE_SLOPE_DEGREES, PlayerEntityState, PlayerInputFrame, PlayerStance, PlayerVitals,
    TerrainSample, TerrainStepOutcome,
};
pub use players_db::{
    CharacterBlobV2, DbBatchCommand, InMemoryPlayersDb, PlayersDbBackend,
    migration::{
        VanillaMigrationError, VanillaMigrationReport, VanillaStorageMigrator,
        export_vanilla_storage, import_vanilla_storage,
    },
    sqlite_store::{
        AsyncSqlitePlayersDb, SqlitePlayersDb, SqlitePlayersSnapshot, SqliteStorageError,
    },
    vanilla_ce::{
        PersistentId, VanillaCeError, VanillaCeItemKind, VanillaCeItemRecord, VanillaCeTypeEntry,
        VanillaTypesBin, VanillaVehicleRecord, VanillaVehiclesBin,
    },
};
pub use scheduler::{
    AdminActionKind, AdminAuditEntry, AdminAuditLog, ScheduledBroadcast, ScheduledMessageRule,
    ServerMessageScheduler, expand_placeholders_into, expand_placeholders_with_port_into,
};
pub use script_vm::{
    CfRpcCall, CompiledFunction, CompiledScriptProgram, DEFAULT_VM_MAX_STEPS, EnforceVmRuntime,
    ModParamValue, ModRpcDecision, ModRpcRouter, ModRpcTelemetry, ModScriptSource,
    PreprocessError, PreprocessorConfig, ScriptCompileError, ScriptIncludeResolver, StrId,
    StringInterner, VirtualIncludeMap, VmExecContext, VmExecError, VmHookOutcome, VmOp,
    VmRuntimeTelemetry, VppAction, preprocess_source,
};
pub use storage_file::{
    AsyncDbMetrics, AsyncFilePlayersDb, DEFAULT_MAX_PERSISTENCE_BACKUPS, DbWriteCmd,
    FilePlayersDb, MAX_PERSISTENCE_BACKUPS, StorageFileError, crc32_ieee,
};
pub use survival::{
    ActivityLevel, BloodType, ConsumableActionOutcome, ConsumableEffect, DiseaseKind,
    MedicalAction, MedicalStatusState, MedicalTickOutcome, SurvivalConfig, SurvivalEngine,
    SurvivalTickOutcome, SymptomEventKind, ThermalStress, VirtualHudStatus,
};
pub use vehicles::{
    PersistedVehicleSnapshot, VEHICLE_PAYLOAD_TAG, VehicleDriverInput, VehicleFluidsState,
    VehicleKind, VehiclePartsState, VehicleRuntimeState, VehicleSpec, VehicleStepOutcome,
    decode_vehicle_payload, encode_vehicle_payload, yaw_pitch_roll_to_mat3,
};
pub use world_storage::{
    AsyncWorldObjectStore, PersistedChildItem, PersistedWorldObject, WorldObjectKind,
    WorldObjectStore, WorldStorageError, WorldStoreStats, decode_world_base_structure_payload,
    decode_world_container_payload, decode_world_fireplace_payload, decode_world_weapon_payload,
    encode_world_base_structure_payload, encode_world_container_payload,
    encode_world_fireplace_payload, encode_world_weapon_payload,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bom,
    Space,
    Newline,
    LineComment,
    BlockComment,
    Identifier,
    Number,
    DoubleQuoted,
    SingleQuoted,
    Directive,
    Symbol,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    pub span: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    UnterminatedComment,
    UnterminatedQuote,
    UnexpectedByte(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub offset: usize,
    pub kind: ErrorKind,
}
impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{:?} at source byte {}", self.kind, self.offset)
    }
}
impl std::error::Error for Error {}

fn identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}
fn identifier_continue(byte: u8) -> bool {
    identifier_start(byte) || byte.is_ascii_digit()
}

/// Return spans covering every byte, including comments, BOM and whitespace.
/// No source text, preprocessor instruction, or embedded URI is executed.
pub fn tokenize(source: &[u8]) -> Result<Vec<Token>, Error> {
    let mut tokens = Vec::new();
    let mut offset = 0;
    let mut line_start = true;
    while offset < source.len() {
        let start = offset;
        let byte = source[offset];
        let kind;
        if offset == 0 && source.starts_with(b"\xef\xbb\xbf") {
            offset = 3;
            kind = Kind::Bom;
        } else if byte == b'\n' {
            offset += 1;
            line_start = true;
            kind = Kind::Newline;
        } else if byte.is_ascii_whitespace() {
            while offset < source.len()
                && source[offset].is_ascii_whitespace()
                && source[offset] != b'\n'
            {
                offset += 1;
            }
            kind = Kind::Space;
        } else if source[offset..].starts_with(b"//") {
            offset += 2;
            while offset < source.len() && source[offset] != b'\n' {
                offset += 1;
            }
            kind = Kind::LineComment;
        } else if source[offset..].starts_with(b"/*") {
            offset += 2;
            while offset + 1 < source.len() && &source[offset..offset + 2] != b"*/" {
                if source[offset] == b'\n' {
                    line_start = true;
                }
                offset += 1;
            }
            if offset + 1 >= source.len() {
                return Err(Error {
                    offset: start,
                    kind: ErrorKind::UnterminatedComment,
                });
            }
            offset += 2;
            kind = Kind::BlockComment;
        } else if byte == b'#' && line_start {
            offset += 1;
            while offset < source.len() {
                if source[offset] == b'\n' {
                    let previous = if offset > start && source[offset - 1] == b'\r' {
                        offset - 2
                    } else {
                        offset - 1
                    };
                    if source[previous] != b'\\' {
                        break;
                    }
                }
                offset += 1;
            }
            line_start = false;
            kind = Kind::Directive;
        } else if byte == b'"' || byte == b'\'' {
            offset += 1;
            let mut closed = false;
            while offset < source.len() {
                if source[offset] == b'\\' {
                    offset = (offset + 2).min(source.len());
                } else if source[offset] == byte {
                    offset += 1;
                    closed = true;
                    break;
                } else {
                    offset += 1;
                }
            }
            if !closed {
                return Err(Error {
                    offset: start,
                    kind: ErrorKind::UnterminatedQuote,
                });
            }
            line_start = false;
            kind = if byte == b'"' {
                Kind::DoubleQuoted
            } else {
                Kind::SingleQuoted
            };
        } else if identifier_start(byte) {
            offset += 1;
            while offset < source.len() && identifier_continue(source[offset]) {
                offset += 1;
            }
            line_start = false;
            kind = Kind::Identifier;
        } else if byte.is_ascii_digit()
            || (byte == b'.' && source.get(offset + 1).is_some_and(u8::is_ascii_digit))
        {
            offset += 1;
            if byte == b'0' && source.get(offset).is_some_and(|b| matches!(b, b'x' | b'X')) {
                offset += 1;
                while offset < source.len() && source[offset].is_ascii_hexdigit() {
                    offset += 1;
                }
            } else {
                while offset < source.len() && source[offset].is_ascii_digit() {
                    offset += 1;
                }
                if byte != b'.' && source.get(offset) == Some(&b'.') {
                    offset += 1;
                    while offset < source.len() && source[offset].is_ascii_digit() {
                        offset += 1;
                    }
                }
                if source.get(offset).is_some_and(|b| matches!(b, b'e' | b'E')) {
                    let mut end = offset + 1;
                    if source.get(end).is_some_and(|b| matches!(b, b'+' | b'-')) {
                        end += 1;
                    }
                    if source.get(end).is_some_and(u8::is_ascii_digit) {
                        while end < source.len() && source[end].is_ascii_digit() {
                            end += 1;
                        }
                        offset = end;
                    }
                }
            }
            // Suffix spelling is preserved; type validity belongs to the parser.
            while offset < source.len() && identifier_continue(source[offset]) {
                offset += 1;
            }
            line_start = false;
            kind = Kind::Number;
        } else if byte.is_ascii_punctuation() {
            offset += 1;
            line_start = false;
            kind = Kind::Symbol;
        } else {
            return Err(Error {
                offset,
                kind: ErrorKind::UnexpectedByte(byte),
            });
        }
        tokens.push(Token {
            kind,
            span: start..offset,
        });
    }
    Ok(tokens)
}

/// LF-delimited source line and one-based byte column, not display columns.
pub fn position(source: &[u8], offset: usize) -> Option<(usize, usize)> {
    let prefix = source.get(..offset)?;
    let line = 1 + prefix.iter().filter(|byte| **byte == b'\n').count();
    let column = offset
        - prefix
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |last| last + 1)
        + 1;
    Some((line, column))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_bom_crlf_and_legacy_comment_bytes() {
        let source = b"\xef\xbb\xbf// legacy \x99\r\nclass Example { string s = \"a\\\"b\"; };\r\n";
        let tokens = tokenize(source).unwrap();
        let reconstructed: Vec<u8> = tokens
            .iter()
            .flat_map(|t| source[t.span.clone()].iter().copied())
            .collect();
        assert_eq!(reconstructed, source);
        assert_eq!(tokens[0].kind, Kind::Bom);
        let class = tokens.iter().find(|t| t.kind == Kind::Identifier).unwrap();
        assert_eq!(position(source, class.span.start), Some((2, 1)));
    }

    #[test]
    fn quoted_comment_markers_and_vectors_remain_opaque() {
        let source = br#""text//not/*comment*/" '0 1 0' // comment"#;
        let tokens = tokenize(source).unwrap();
        assert_eq!(
            tokens
                .iter()
                .filter(|t| t.kind == Kind::DoubleQuoted)
                .count(),
            1
        );
        assert_eq!(
            tokens
                .iter()
                .filter(|t| t.kind == Kind::SingleQuoted)
                .count(),
            1
        );
        assert_eq!(
            tokens
                .iter()
                .filter(|t| t.kind == Kind::LineComment)
                .count(),
            1
        );
        assert!(!tokens.iter().any(|t| t.kind == Kind::BlockComment));
    }

    #[test]
    fn separates_operators_from_numeric_literals() {
        let source = b"1+2 0xFF 1.2e-3 .5";
        let tokens = tokenize(source).unwrap();
        let numbers: Vec<&[u8]> = tokens
            .iter()
            .filter(|t| t.kind == Kind::Number)
            .map(|t| &source[t.span.clone()])
            .collect();
        assert_eq!(
            numbers,
            vec![
                &b"1"[..],
                &b"2"[..],
                &b"0xFF"[..],
                &b"1.2e-3"[..],
                &b".5"[..]
            ]
        );
    }

    #[test]
    fn reports_unterminated_source_ranges() {
        assert_eq!(
            tokenize(b"/* no end").unwrap_err().kind,
            ErrorKind::UnterminatedComment
        );
        let error = tokenize(b"x = \"no end").unwrap_err();
        assert_eq!(error.offset, 4);
        assert_eq!(error.kind, ErrorKind::UnterminatedQuote);
    }

    #[test]
    fn preserves_directives_without_evaluating_branches() {
        let source = b"#define X \\\r\n 12\r\n#ifdef SERVER\nint a;\n#else\nint b;\n#endif\n";
        let tokens = tokenize(source).unwrap();
        assert_eq!(
            tokens.iter().filter(|t| t.kind == Kind::Directive).count(),
            4
        );
        assert!(tokens.iter().any(|t| &source[t.span.clone()] == b"a"));
        assert!(tokens.iter().any(|t| &source[t.span.clone()] == b"b"));
    }

    #[test]
    fn rejects_control_bytes_outside_opaque_payloads() {
        assert_eq!(
            tokenize(b"a\0b").unwrap_err(),
            Error {
                offset: 1,
                kind: ErrorKind::UnexpectedByte(0)
            }
        );
        assert!(tokenize(b"// \x99\n").is_ok());
    }
}
