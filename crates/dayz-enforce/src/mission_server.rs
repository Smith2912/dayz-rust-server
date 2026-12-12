//! Pure-Rust vanilla `MissionServer` / `dayzOffline.chernarusplus/init.c`
//! lifecycle, world initialization defaults, fresh-spawn loadout tables,
//! safe item validation, and mission state telemetry.

pub mod config;
pub mod lifecycle;
pub mod loadout;

pub use config::{
    CeInitConfig, ConfigValidationError, TimeInitConfig, WeatherInitConfig, WorldDate,
    WorldInitConfig,
};
pub use lifecycle::{
    CharacterCreateRequest, CharacterRecord, ClientReadyInfo, DisconnectOutcome, DisconnectRequest,
    KickReason, MissionError, MissionInitReport, MissionLifecycle, MissionTelemetry,
    PlayerIdentity, PlayerLifecycleState, UpdateSummary, VanillaChernarusMission, Vec3,
};
pub use loadout::{
    DeterministicRng, ItemDimensions, ItemSlot, ItemValidationError, ItemValidator, LoadoutItem,
    LoadoutTable, MAX_CLASSNAME_LEN, RequestedClothing, STARTER_PRESET_BANDAGE,
    STARTER_PRESET_FOOD, STARTER_PRESET_LIGHT, STARTER_PRESET_PANTS, STARTER_PRESET_SHIRT,
    STARTER_PRESET_SHOES, SeedPolicy, SpawnLoadout, StartingGearDescriptor, VANILLA_BANDAGE,
    VANILLA_CHEMLIGHTS, VANILLA_FEMALE_CHARACTERS, VANILLA_FOODS, VANILLA_MALE_CHARACTERS,
    VANILLA_OPTIONAL_DRINKS, VANILLA_PANTS, VANILLA_SHIRTS, VANILLA_SHOES, WeightedItem,
    attachment_slots, default_alpha_starting_descriptors, validate_classname,
    vanilla_item_dimensions,
};
