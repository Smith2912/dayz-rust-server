//! Full DayZ 1.30 `ActionConstructor` (`338` retail actions) and `ActionManagerServer` UDT decoder/state machine.

use dayz_enforce::ConsumableEffect;
use dayz_world::replication_wire::{
    AT_WPN_ATTACH_MAGAZINE, AT_WPN_DETACH_MAGAZINE, AT_WPN_LOAD_BULLET,
    AT_WPN_LOAD_MULTI_BULLETS_START, AT_WPN_SWAP_MAGAZINE, INPUT_UDT_ADVANCED_PLACEMENT,
    INPUT_UDT_GESTURE, INPUT_UDT_HAND_REMOTE_EVENT, INPUT_UDT_INVENTORY,
    INPUT_UDT_INVENTORY_CHECK, INPUT_UDT_ITEM_MANIPULATION, INPUT_UDT_MELEE_TARGET,
    INPUT_UDT_QUICKABARSHORTCUT, INPUT_UDT_RESET_ADS, INPUT_UDT_STANDARD_ACTION_END_REQUEST,
    INPUT_UDT_STANDARD_ACTION_INPUT_END, INPUT_UDT_STANDARD_ACTION_START,
    INPUT_UDT_UNDERGROUND_SYNC, INPUT_UDT_USER_MUTE_XBOX, INPUT_UDT_WEAPON_ACTION,
    INPUT_UDT_WEAPON_LIFT_EVENT, INPUT_UDT_WEAPON_REMOTE_EVENT,
};
use dayz_world::wire_codec::{ParamsReader, ParamsWriter, WireError};

#[cfg_attr(not(test), allow(dead_code))]
pub(super) const CMD_ACTIONINT_INTERRUPT: i32 = -2;
#[allow(dead_code)]
pub(super) const CMD_ACTIONINT_END: i32 = 0;
#[allow(dead_code)]
pub(super) const CMD_ACTIONINT_FINISH: i32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ActionCategory {
    Field,
    Treatment,
    OpenDoor,
    CloseDoor,
    LockedDoor,
    OpenFence,
    CloseFence,
    TakeItem,
    TakeItemToHands,
    DropItem,
    SwapItem,
    Eat,
    Drink,
    DrinkWell,
    DrinkPond,
    BandageSelf,
    BandageTarget,
    ForceFeedTarget,
    EatSnow,
    WashHands,
    EnterLadder,
    ExitLadder,
    Craft,
    PlaceFireplace,
    IgniteFireplace,
    ExtinguishFireplace,
    CookOnStick,
    BuildOrDismantle,
    RepairItem,
    FirearmAction,
    Splint,
    Restrain,
    Unrestrain,
    GiveBloodOrSaline,
    CheckPulse,
    ComboLockDial,
    VehicleGetIn,
    VehicleGetOut,
    VehicleSwitchSeat,
    VehicleStartEngine,
    VehicleStopEngine,
    VehicleFillFluid,
    VehicleDoor,
    VehicleLights,
    VehicleHorn,
    VehiclePush,
    VehicleRepair,
    OpenItem,
    TurnOnInHands,
    TurnOffInHands,
    UnpinOrArmExplosive,
    PinExplosive,
    GenericSingleUse,
    GenericInteract,
    GenericContinuous,
}

impl ActionCategory {
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenDoor => "OpenDoor",
            Self::CloseDoor => "CloseDoor",
            Self::LockedDoor => "LockedDoor",
            Self::OpenFence => "OpenFence",
            Self::CloseFence => "CloseFence",
            Self::TakeItem => "TakeItem",
            Self::TakeItemToHands => "TakeItemToHands",
            Self::DropItem => "DropItem",
            Self::SwapItem => "SwapItem",
            Self::Eat => "Eat",
            Self::Drink => "Drink",
            Self::DrinkWell => "DrinkWell",
            Self::DrinkPond => "DrinkPond",
            Self::BandageSelf => "BandageSelf",
            Self::BandageTarget => "BandageTarget",
            Self::ForceFeedTarget => "ForceFeedTarget",
            Self::EatSnow => "EatSnow",
            Self::Treatment => "Treatment",
            Self::Field => "Field",
            Self::WashHands => "WashHands",
            Self::EnterLadder => "EnterLadder",
            Self::ExitLadder => "ExitLadder",
            Self::Craft => "Craft",
            Self::PlaceFireplace => "PlaceFireplace",
            Self::IgniteFireplace => "IgniteFireplace",
            Self::ExtinguishFireplace => "ExtinguishFireplace",
            Self::CookOnStick => "CookOnStick",
            Self::BuildOrDismantle => "BuildOrDismantle",
            Self::RepairItem => "RepairItem",
            Self::FirearmAction => "FirearmAction",
            Self::Splint => "Splint",
            Self::Restrain => "Restrain",
            Self::Unrestrain => "Unrestrain",
            Self::GiveBloodOrSaline => "GiveBloodOrSaline",
            Self::CheckPulse => "CheckPulse",
            Self::ComboLockDial => "ComboLockDial",
            Self::VehicleGetIn => "VehicleGetIn",
            Self::VehicleGetOut => "VehicleGetOut",
            Self::VehicleSwitchSeat => "VehicleSwitchSeat",
            Self::VehicleStartEngine => "VehicleStartEngine",
            Self::VehicleStopEngine => "VehicleStopEngine",
            Self::VehicleFillFluid => "VehicleFillFluid",
            Self::VehicleDoor => "VehicleDoor",
            Self::VehicleLights => "VehicleLights",
            Self::VehicleHorn => "VehicleHorn",
            Self::VehiclePush => "VehiclePush",
            Self::VehicleRepair => "VehicleRepair",
            Self::OpenItem => "OpenItem",
            Self::TurnOnInHands => "TurnOnInHands",
            Self::TurnOffInHands => "TurnOffInHands",
            Self::UnpinOrArmExplosive => "UnpinOrArmExplosive",
            Self::PinExplosive => "PinExplosive",
            Self::GenericSingleUse => "GenericSingleUse",
            Self::GenericInteract => "GenericInteract",
            Self::GenericContinuous => "GenericContinuous",
        }
    }
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(super) struct ActionMeta {
    pub ci_id: i32,
    pub ascii_id: i32,
    pub name: &'static str,
    pub category: ActionCategory,
    pub use_main_item: bool,
    pub has_target: bool,
    pub use_proxies: bool,
    pub use_ack: bool,
    pub default_duration_ms: u64,
}

pub(super) const ACTION_CONSTRUCTOR_TABLE: [ActionMeta; 338] = [
    ActionMeta { ci_id: 0, ascii_id: 0, name: "ActionOpen", category: ActionCategory::OpenItem, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 1, ascii_id: 1, name: "ActionClose", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 2, ascii_id: 2, name: "ActionConsumeSingle", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 3, ascii_id: 3, name: "ActionForceConsumeSingle", category: ActionCategory::ForceFeedTarget, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 4, ascii_id: 4, name: "ActionMeasureTemperatureSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 5, ascii_id: 5, name: "ActionMeasureTemperatureTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 6, ascii_id: 6, name: "ActionDisinfectSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 7, ascii_id: 7, name: "ActionDisinfectTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 8, ascii_id: 8, name: "ActionPlugIn", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 9, ascii_id: 9, name: "ActionTogglePlaceObject", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 10, ascii_id: 10, name: "ActionTogglePlaceObjectDigging", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 11, ascii_id: 11, name: "ActionTurnOnWhileInHands", category: ActionCategory::TurnOnInHands, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 12, ascii_id: 12, name: "ActionTurnOffWhileInHands", category: ActionCategory::TurnOffInHands, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 13, ascii_id: 13, name: "ActionPlantSeed", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 14, ascii_id: 14, name: "ActionAttachSeeds", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 15, ascii_id: 15, name: "ActionDisinfectPlantBit", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 16, ascii_id: 16, name: "ActionTurnOnHeatpack", category: ActionCategory::TurnOnInHands, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 17, ascii_id: 17, name: "ActionTurnOnTransmitter", category: ActionCategory::TurnOnInHands, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 18, ascii_id: 18, name: "ActionTurnOffTransmitter", category: ActionCategory::TurnOffInHands, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 19, ascii_id: 19, name: "ActionPlaceFireplaceIndoor", category: ActionCategory::PlaceFireplace, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 20, ascii_id: 20, name: "ActionPlaceOvenIndoor", category: ActionCategory::PlaceFireplace, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 21, ascii_id: 21, name: "ActionCreateIndoorFireplace", category: ActionCategory::PlaceFireplace, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 22, ascii_id: 22, name: "ActionCreateGreenhouseGardenPlot", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 23, ascii_id: 23, name: "ActionCreateIndoorOven", category: ActionCategory::PlaceFireplace, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 24, ascii_id: 24, name: "ActionAttach", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 25, ascii_id: 25, name: "ActionAttachOnProxy", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 26, ascii_id: 26, name: "ActionAttachOnTrap", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 27, ascii_id: 27, name: "ActionPlugTargetIntoThis", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 28, ascii_id: 28, name: "ActionEmptySeedsPack", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 29, ascii_id: 29, name: "ActionInjectSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 30, ascii_id: 30, name: "ActionInjectTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 31, ascii_id: 31, name: "ActionInjectEpinephrineSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 32, ascii_id: 32, name: "ActionInjectEpinephrineTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 33, ascii_id: 33, name: "ActionInjectMorphineSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 34, ascii_id: 34, name: "ActionInjectMorphineTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 35, ascii_id: 35, name: "ActionAttachOnSelection", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 36, ascii_id: 36, name: "ActionTurnOnWeaponFlashlight", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 37, ascii_id: 37, name: "ActionTurnOffWeaponFlashlight", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 38, ascii_id: 38, name: "ActionNextCombinationLockDial", category: ActionCategory::ComboLockDial, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 39, ascii_id: 39, name: "ActionCombinationLockUnlock", category: ActionCategory::ComboLockDial, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 40, ascii_id: 40, name: "ActionAttachToConstruction", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 41, ascii_id: 41, name: "ActionClapBearTrapWithThisItem", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 42, ascii_id: 42, name: "ActionDisarmMine", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 43, ascii_id: 43, name: "ActionPlaceFireplaceIntoBarrel", category: ActionCategory::PlaceFireplace, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 44, ascii_id: 44, name: "ActionStopEngine", category: ActionCategory::VehicleStopEngine, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 45, ascii_id: 45, name: "ActionStopEngineBoat", category: ActionCategory::VehicleStopEngine, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 46, ascii_id: 46, name: "ActionStopEngineMotorbike", category: ActionCategory::VehicleStopEngine, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 47, ascii_id: 47, name: "ActionUnfoldMap", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 48, ascii_id: 48, name: "ActionFoldMap", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 49, ascii_id: 49, name: "ActionDropItem", category: ActionCategory::DropItem, use_main_item: true, has_target: false, use_proxies: false, use_ack: false, default_duration_ms: 0  },
    ActionMeta { ci_id: 50, ascii_id: 50, name: "ActionDropItemSimple", category: ActionCategory::DropItem, use_main_item: true, has_target: false, use_proxies: false, use_ack: false, default_duration_ms: 0  },
    ActionMeta { ci_id: 51, ascii_id: 51, name: "ActionSwitchSeats", category: ActionCategory::VehicleSwitchSeat, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 52, ascii_id: 52, name: "ActionTurnOnHeadtorch", category: ActionCategory::TurnOnInHands, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 53, ascii_id: 53, name: "ActionTurnOffHeadtorch", category: ActionCategory::TurnOffInHands, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 54, ascii_id: 54, name: "ActionTurnOnHelmetFlashlight", category: ActionCategory::GenericSingleUse, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 55, ascii_id: 55, name: "ActionTurnOffHelmetFlashlight", category: ActionCategory::GenericSingleUse, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 56, ascii_id: 56, name: "ActionToggleNVG", category: ActionCategory::Field, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 57, ascii_id: 57, name: "ActionAttachOnTentProxy", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 58, ascii_id: 58, name: "ActionTriggerRemotely", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 59, ascii_id: 59, name: "ActionDisarmExplosive", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 60, ascii_id: 60, name: "ActionDisarmExplosiveWithRemoteDetonator", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 61, ascii_id: 61, name: "ActionDisarmExplosiveWithRemoteDetonatorUnpaired", category: ActionCategory::GenericSingleUse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 62, ascii_id: 62, name: "ActionEatPillFromBottle", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 63, ascii_id: 63, name: "ActionEatTabletFromWrapper", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 64, ascii_id: 64, name: "ActionWorldCraft", category: ActionCategory::Craft, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 65, ascii_id: 65, name: "ActionCraftImprovisedHandsCover", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 66, ascii_id: 66, name: "ActionCraftImprovisedHeadCover", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 67, ascii_id: 67, name: "ActionCraftImprovisedFeetCover", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 68, ascii_id: 68, name: "ActionCraftImprovisedFaceCover", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 69, ascii_id: 69, name: "ActionCraftImprovisedTorsoCover", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 70, ascii_id: 70, name: "ActionCraftImprovisedLegsCover", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 71, ascii_id: 71, name: "ActionCraftImprovisedEyePatch", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 72, ascii_id: 72, name: "ActionCraftRopeBelt", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 73, ascii_id: 73, name: "ActionDeCraftRopeBelt", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 74, ascii_id: 74, name: "ActionCraftBoneKnife", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 75, ascii_id: 75, name: "ActionCraftArmband", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 76, ascii_id: 76, name: "ActionCraftBoneKnifeEnv", category: ActionCategory::Craft, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 77, ascii_id: 77, name: "ActionCraftStoneKnifeEnv", category: ActionCategory::Craft, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 78, ascii_id: 78, name: "ActionSkinning", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 79, ascii_id: 79, name: "ActionPlaceObject", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 80, ascii_id: 80, name: "ActionDeployObject", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 81, ascii_id: 81, name: "ActionDeployHuntingTrap", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 82, ascii_id: 82, name: "ActionMineTree", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 83, ascii_id: 83, name: "ActionMineBush", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 84, ascii_id: 84, name: "ActionMineRock", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 85, ascii_id: 85, name: "ActionMineRock1H", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 86, ascii_id: 86, name: "ActionDigGardenPlot", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 87, ascii_id: 87, name: "ActionDismantleGardenPlot", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 88, ascii_id: 88, name: "ActionWaterPlant", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 89, ascii_id: 89, name: "ActionFertilizeSlot", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 90, ascii_id: 90, name: "ActionDisinfectPlant", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 91, ascii_id: 91, name: "ActionFillObject", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 92, ascii_id: 92, name: "ActionDefibrilateSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 93, ascii_id: 93, name: "ActionDefibrilateTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 94, ascii_id: 94, name: "ActionTestBloodSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 95, ascii_id: 95, name: "ActionTestBloodTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 96, ascii_id: 96, name: "ActionGiveBloodSelf", category: ActionCategory::GiveBloodOrSaline, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 97, ascii_id: 97, name: "ActionGiveBloodTarget", category: ActionCategory::GiveBloodOrSaline, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 98, ascii_id: 98, name: "ActionGiveSalineSelf", category: ActionCategory::GiveBloodOrSaline, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 99, ascii_id: 99, name: "ActionGiveSalineTarget", category: ActionCategory::GiveBloodOrSaline, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 100, ascii_id: 100, name: "ActionCollectBloodSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 101, ascii_id: 101, name: "ActionCollectBloodTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 102, ascii_id: 102, name: "ActionCollectSampleSelf", category: ActionCategory::Treatment, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 103, ascii_id: 103, name: "ActionCollectSampleTarget", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 104, ascii_id: 104, name: "ActionCoverHeadSelf", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 105, ascii_id: 105, name: "ActionUncoverHeadSelf", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 106, ascii_id: 106, name: "ActionCoverHeadTarget", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 107, ascii_id: 107, name: "ActionShave", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 108, ascii_id: 108, name: "ActionSplintSelf", category: ActionCategory::Splint, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 109, ascii_id: 109, name: "ActionSplintTarget", category: ActionCategory::Splint, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 110, ascii_id: 110, name: "ActionForceDrink", category: ActionCategory::ForceFeedTarget, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 111, ascii_id: 111, name: "ActionForceFeed", category: ActionCategory::ForceFeedTarget, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 112, ascii_id: 112, name: "ActionForceFeedSmall", category: ActionCategory::ForceFeedTarget, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 113, ascii_id: 113, name: "ActionEatBig", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 114, ascii_id: 114, name: "ActionEatMeat", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 115, ascii_id: 115, name: "ActionEatFruit", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 116, ascii_id: 116, name: "ActionDrink", category: ActionCategory::Drink, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 117, ascii_id: 117, name: "ActionDrinkCookingPot", category: ActionCategory::Drink, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 118, ascii_id: 118, name: "ActionBandageSelf", category: ActionCategory::BandageSelf, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 119, ascii_id: 119, name: "ActionBandageTarget", category: ActionCategory::BandageTarget, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 120, ascii_id: 120, name: "ActionRestrainTarget", category: ActionCategory::Restrain, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 121, ascii_id: 121, name: "ActionRestrainSelf", category: ActionCategory::Restrain, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 122, ascii_id: 122, name: "ActionUnrestrainTarget", category: ActionCategory::Unrestrain, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 123, ascii_id: 123, name: "ActionUnrestrainSelf", category: ActionCategory::Unrestrain, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 124, ascii_id: 124, name: "ActionObtainLiquidBase", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 125, ascii_id: 125, name: "ActionMixMortarAtWater", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 126, ascii_id: 126, name: "ActionMixMortarAtWell", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 127, ascii_id: 127, name: "ActionFillBottleSnow", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 128, ascii_id: 128, name: "ActionUpgradeTorchFromGasPump", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 129, ascii_id: 129, name: "ActionRefuelTorch", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 130, ascii_id: 130, name: "ActionTuneFrequency", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 131, ascii_id: 131, name: "ActionTuneRadioStation", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 132, ascii_id: 132, name: "ActionIgniteFireplaceByAir", category: ActionCategory::IgniteFireplace, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 133, ascii_id: 133, name: "ActionLightItemOnFire", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 134, ascii_id: 134, name: "ActionLightItemOnFireWithBlowtorch", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 135, ascii_id: 135, name: "ActionExtinguishFireplaceByLiquid", category: ActionCategory::ExtinguishFireplace, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 136, ascii_id: 136, name: "ActionExtinguishFireplaceByExtinguisher", category: ActionCategory::ExtinguishFireplace, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 137, ascii_id: 137, name: "ActionSewSelf", category: ActionCategory::BandageSelf, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 138, ascii_id: 138, name: "ActionSewTarget", category: ActionCategory::BandageTarget, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 139, ascii_id: 139, name: "ActionBuryAshes", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 140, ascii_id: 140, name: "ActionCookOnStick", category: ActionCategory::CookOnStick, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 141, ascii_id: 141, name: "ActionFillGeneratorTank", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 142, ascii_id: 142, name: "ActionSawPlanks", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 143, ascii_id: 143, name: "ActionPickUpBricks", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 144, ascii_id: 144, name: "ActionBuryBody", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 145, ascii_id: 145, name: "ActionEatCan", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 146, ascii_id: 146, name: "ActionEatSmallCan", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 147, ascii_id: 147, name: "ActionForceFeedCan", category: ActionCategory::ForceFeedTarget, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 148, ascii_id: 148, name: "ActionWaterGardenSlot", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 149, ascii_id: 149, name: "ActionWringClothes", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 150, ascii_id: 150, name: "ActionWashHandsItemContinuous", category: ActionCategory::WashHands, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 151, ascii_id: 151, name: "ActionWashHeadItemContinuous", category: ActionCategory::WashHands, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 152, ascii_id: 152, name: "ActionLoadMagazine", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 30_000  },
    ActionMeta { ci_id: 153, ascii_id: 153, name: "ActionEmptyMagazine", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 154, ascii_id: 154, name: "ActionBuildPart", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 155, ascii_id: 155, name: "ActionBuildPartHandsGeneric", category: ActionCategory::BuildOrDismantle, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 156, ascii_id: 156, name: "ActionDismantlePart", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 157, ascii_id: 157, name: "ActionDestroyPart", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 158, ascii_id: 158, name: "ActionCPR", category: ActionCategory::Treatment, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 159, ascii_id: 159, name: "ActionDrinkPondContinuous", category: ActionCategory::DrinkPond, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 160, ascii_id: 160, name: "ActionEatSnowContinuous", category: ActionCategory::EatSnow, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 161, ascii_id: 161, name: "ActionDrinkThroughContinuous", category: ActionCategory::DrinkWell, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 162, ascii_id: 162, name: "ActionDrinkWellContinuousBucket", category: ActionCategory::DrinkWell, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 163, ascii_id: 163, name: "ActionEat", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 164, ascii_id: 164, name: "ActionEatSmall", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 165, ascii_id: 165, name: "ActionMineTreeBark", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 166, ascii_id: 166, name: "ActionDigWorms", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 167, ascii_id: 167, name: "ActionShaveTarget", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 168, ascii_id: 168, name: "ActionDrinkWellContinuous", category: ActionCategory::DrinkWell, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 169, ascii_id: 169, name: "ActionUncoverHeadTarget", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 170, ascii_id: 170, name: "ActionLockDoors", category: ActionCategory::CloseDoor, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 171, ascii_id: 171, name: "ActionUnlockDoors", category: ActionCategory::OpenDoor, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 172, ascii_id: 172, name: "ActionUnpackBox", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 173, ascii_id: 173, name: "ActionWashHandsWater", category: ActionCategory::WashHands, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 174, ascii_id: 174, name: "ActionWashHandsSnow", category: ActionCategory::WashHands, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 175, ascii_id: 175, name: "ActionWashHandsWell", category: ActionCategory::WashHands, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 176, ascii_id: 176, name: "ActionDrinkCan", category: ActionCategory::Drink, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 177, ascii_id: 177, name: "ActionWashHeadWater", category: ActionCategory::WashHands, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 178, ascii_id: 178, name: "ActionWashHeadWell", category: ActionCategory::WashHands, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2000  },
    ActionMeta { ci_id: 179, ascii_id: 179, name: "ActionWetClothingInHandsWater", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 180, ascii_id: 180, name: "ActionWetClothingInHandsWell", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 181, ascii_id: 181, name: "ActionWetClothingFromContainer", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 182, ascii_id: 182, name: "ActionBuildOven", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 183, ascii_id: 183, name: "ActionDismantleOven", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 184, ascii_id: 184, name: "ActionBuildStoneCircle", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 185, ascii_id: 185, name: "ActionDismantleStoneCircle", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 186, ascii_id: 186, name: "ActionFillFuel", category: ActionCategory::VehicleFillFluid, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 187, ascii_id: 187, name: "ActionDrainLiquid", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 188, ascii_id: 188, name: "ActionPourLiquid", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 189, ascii_id: 189, name: "ActionStartEngine", category: ActionCategory::VehicleStartEngine, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 1000  },
    ActionMeta { ci_id: 190, ascii_id: 190, name: "ActionStartEngineBoat", category: ActionCategory::VehicleStartEngine, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 1000  },
    ActionMeta { ci_id: 191, ascii_id: 191, name: "ActionStartEngineMotorbike", category: ActionCategory::VehicleStartEngine, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 1000  },
    ActionMeta { ci_id: 192, ascii_id: 192, name: "ActionRaiseMegaphone", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 193, ascii_id: 193, name: "ActionActivateTrap", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 194, ascii_id: 194, name: "ActionEmptyBottleBase", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 195, ascii_id: 195, name: "ActionEmptyCookingPot", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 196, ascii_id: 196, name: "ActionViewOptics", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 197, ascii_id: 197, name: "ActionToggleNVMode", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 198, ascii_id: 198, name: "ActionViewBinoculars", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 199, ascii_id: 199, name: "ActionFoldBaseBuildingObject", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 200, ascii_id: 200, name: "ActionMountBarbedWire", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 201, ascii_id: 201, name: "ActionUnmountBarbedWire", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 202, ascii_id: 202, name: "ActionDialCombinationLock", category: ActionCategory::ComboLockDial, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 1200  },
    ActionMeta { ci_id: 203, ascii_id: 203, name: "ActionDialCombinationLockOnTarget", category: ActionCategory::ComboLockDial, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 1200  },
    ActionMeta { ci_id: 204, ascii_id: 204, name: "ActionFillCoolant", category: ActionCategory::VehicleFillFluid, use_main_item: true, has_target: true, use_proxies: true, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 205, ascii_id: 205, name: "ActionFillOil", category: ActionCategory::VehicleFillFluid, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 206, ascii_id: 206, name: "ActionGagSelf", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 207, ascii_id: 207, name: "ActionGagTarget", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 208, ascii_id: 208, name: "ActionUngagSelf", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 209, ascii_id: 209, name: "ActionUngagTarget", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 210, ascii_id: 210, name: "ActionDigInStash", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 211, ascii_id: 211, name: "ActionDigOutStash", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 212, ascii_id: 212, name: "ActionMineBushByHand", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 213, ascii_id: 213, name: "ActionBreakLongWoodenStick", category: ActionCategory::Field, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 214, ascii_id: 214, name: "ActionFishingNew", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 215, ascii_id: 215, name: "ActionRepairTent", category: ActionCategory::RepairItem, use_main_item: true, has_target: true, use_proxies: true, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 216, ascii_id: 216, name: "ActionRepairTentPart", category: ActionCategory::RepairItem, use_main_item: true, has_target: true, use_proxies: true, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 217, ascii_id: 217, name: "ActionRepairPart", category: ActionCategory::RepairItem, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 218, ascii_id: 218, name: "ActionRepairCarPart", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 219, ascii_id: 219, name: "ActionRepairCarPartWithBlowtorch", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 220, ascii_id: 220, name: "ActionRepairMotorbikePart", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 221, ascii_id: 221, name: "ActionRepairMotorbikePartWithBlowTorch", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 222, ascii_id: 222, name: "ActionRepairCarChassis", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 223, ascii_id: 223, name: "ActionRepairMotorbikeChassis", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 224, ascii_id: 224, name: "ActionRepairBoatChassis", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 225, ascii_id: 225, name: "ActionRepairCarChassisWithBlowtorch", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 226, ascii_id: 226, name: "ActionRepairCarEngineWithBlowtorch", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 227, ascii_id: 227, name: "ActionRepairMotorbikeChassisWithBlowtorch", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 228, ascii_id: 228, name: "ActionRepairMotorbikeEngineWithBlowtorch", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 229, ascii_id: 229, name: "ActionRepairBoatEngine", category: ActionCategory::VehicleRepair, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 230, ascii_id: 230, name: "ActionRepairShelter", category: ActionCategory::RepairItem, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 231, ascii_id: 231, name: "ActionRepairItemWithBlowtorch", category: ActionCategory::RepairItem, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 232, ascii_id: 232, name: "ActionLockAttachment", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 233, ascii_id: 233, name: "ActionUnpackGift", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 234, ascii_id: 234, name: "ActionPackGift", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 235, ascii_id: 235, name: "ActionAttachExplosivesTrigger", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 236, ascii_id: 236, name: "ActionArmExplosive", category: ActionCategory::UnpinOrArmExplosive, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 237, ascii_id: 237, name: "ActionTurnValve", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 238, ascii_id: 238, name: "ActionTurnValveUndergroundReservoir", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 239, ascii_id: 239, name: "ActionEatCereal", category: ActionCategory::Eat, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 240, ascii_id: 240, name: "ActionUnlockShippingContainer", category: ActionCategory::OpenDoor, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 2500  },
    ActionMeta { ci_id: 241, ascii_id: 241, name: "ActionPullOutPlug", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 242, ascii_id: 242, name: "ActionUnplugThisByCord", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 243, ascii_id: 243, name: "ActionTurnOnWhileOnGround", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 244, ascii_id: 244, name: "ActionTurnOffWhileOnGround", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 245, ascii_id: 245, name: "ActionTurnOnPowerGenerator", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 246, ascii_id: 246, name: "ActionTurnOffPowerGenerator", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 247, ascii_id: 247, name: "ActionTurnOnSpotlight", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 248, ascii_id: 248, name: "ActionTurnOffSpotlight", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 249, ascii_id: 249, name: "ActionRemoveSeed", category: ActionCategory::Field, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 250, ascii_id: 250, name: "ActionRemovePlant", category: ActionCategory::Field, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 251, ascii_id: 251, name: "ActionHarvestCrops", category: ActionCategory::Field, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 252, ascii_id: 252, name: "ActionFoldObject", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 253, ascii_id: 253, name: "ActionRepositionPluggedItem", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 254, ascii_id: 254, name: "ActionTurnOnTransmitterOnGround", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 255, ascii_id: 255, name: "ActionTurnOffTransmitterOnGround", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 256, ascii_id: 256, name: "ActionTuneFrequencyOnGround", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 257, ascii_id: 257, name: "ActionToggleTentOpen", category: ActionCategory::Field, use_main_item: false, has_target: true, use_proxies: true, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 258, ascii_id: 258, name: "ActionPackTent", category: ActionCategory::Field, use_main_item: false, has_target: true, use_proxies: true, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 259, ascii_id: 259, name: "ActionOpenBarrel", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 260, ascii_id: 260, name: "ActionCloseBarrel", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 261, ascii_id: 261, name: "ActionOpenBarrelHoles", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 262, ascii_id: 262, name: "ActionCloseBarrelHoles", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 263, ascii_id: 263, name: "ActionOpenDoors", category: ActionCategory::OpenDoor, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 264, ascii_id: 264, name: "ActionCloseDoors", category: ActionCategory::CloseDoor, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 265, ascii_id: 265, name: "ActionLockedDoors", category: ActionCategory::LockedDoor, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 266, ascii_id: 266, name: "ActionEnterLadder", category: ActionCategory::EnterLadder, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 120_000  },
    ActionMeta { ci_id: 267, ascii_id: 267, name: "ActionExitLadder", category: ActionCategory::ExitLadder, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 268, ascii_id: 268, name: "ActionGetInTransport", category: ActionCategory::VehicleGetIn, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 269, ascii_id: 269, name: "ActionTakeItem", category: ActionCategory::TakeItem, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 270, ascii_id: 270, name: "ActionDetachPowerSourceFromPanel", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 271, ascii_id: 271, name: "ActionSwapItemToHands", category: ActionCategory::SwapItem, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 272, ascii_id: 272, name: "ActionTakeItemToHands", category: ActionCategory::TakeItemToHands, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 273, ascii_id: 273, name: "ActionOpenCarDoors", category: ActionCategory::VehicleDoor, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 274, ascii_id: 274, name: "ActionCloseCarDoors", category: ActionCategory::VehicleDoor, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 275, ascii_id: 275, name: "ActionOpenCarDoorsOutside", category: ActionCategory::VehicleDoor, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 276, ascii_id: 276, name: "ActionCloseCarDoorsOutside", category: ActionCategory::VehicleDoor, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 277, ascii_id: 277, name: "ActionGetOutTransport", category: ActionCategory::VehicleGetOut, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 278, ascii_id: 278, name: "ActionAnimateSeats", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 279, ascii_id: 279, name: "ActionAnimateMotorbikeSeat", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 280, ascii_id: 280, name: "ActionSidePlateInteract", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 281, ascii_id: 281, name: "ActionDetach", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 282, ascii_id: 282, name: "ActionOpenFence", category: ActionCategory::OpenFence, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 283, ascii_id: 283, name: "ActionCloseFence", category: ActionCategory::CloseFence, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 284, ascii_id: 284, name: "ActionNextCombinationLockDialOnTarget", category: ActionCategory::ComboLockDial, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 285, ascii_id: 285, name: "ActionCheckPulseTarget", category: ActionCategory::CheckPulse, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 286, ascii_id: 286, name: "ActionUnpin", category: ActionCategory::UnpinOrArmExplosive, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 287, ascii_id: 287, name: "ActionPin", category: ActionCategory::PinExplosive, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 288, ascii_id: 288, name: "ActionRaiseFlag", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 289, ascii_id: 289, name: "ActionLowerFlag", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 290, ascii_id: 290, name: "ActionDeconstructShelter", category: ActionCategory::BuildOrDismantle, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 291, ascii_id: 291, name: "ActionDetachFromTarget", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 292, ascii_id: 292, name: "ActionDetachFromTarget_SpecificSlot_WoodenLogs", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 293, ascii_id: 293, name: "ActionDetachFromTarget_SpecificSlot_WoodenPlanks", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 294, ascii_id: 294, name: "ActionDetachFromTarget_SpecificSlot_MetalSheets", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 295, ascii_id: 295, name: "ActionDetachFromTarget_SpecificSlotsCategory_Barrel", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 296, ascii_id: 296, name: "ActionDetachFromTarget_SpecificSlotsCategory_WoodenCrate", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 297, ascii_id: 297, name: "ActionTakeArrow", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 298, ascii_id: 298, name: "ActionTakeArrowToHands", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 299, ascii_id: 299, name: "ActionOperatePanelPowerStation", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 300, ascii_id: 300, name: "ActionInteractCodeLockItem", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 301, ascii_id: 301, name: "ActionResetCodeOnCodeLock", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 302, ascii_id: 302, name: "ActionDetachBattery", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 303, ascii_id: 303, name: "ActionSwitchLights", category: ActionCategory::VehicleLights, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 304, ascii_id: 304, name: "ActionVehicleHornShort", category: ActionCategory::VehicleHorn, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 305, ascii_id: 305, name: "ActionVehicleHornLong", category: ActionCategory::VehicleHorn, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 306, ascii_id: 306, name: "ActionCarHornShort", category: ActionCategory::VehicleHorn, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 307, ascii_id: 307, name: "ActionCarHornLong", category: ActionCategory::VehicleHorn, use_main_item: false, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 308, ascii_id: 308, name: "ActionPushCar", category: ActionCategory::VehiclePush, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 309, ascii_id: 309, name: "ActionPushBoat", category: ActionCategory::VehiclePush, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 310, ascii_id: 310, name: "ActionPickUpMotorbike", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 311, ascii_id: 311, name: "FirearmActionAttachMagazine", category: ActionCategory::FirearmAction, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 312, ascii_id: 312, name: "FirearmActionLoadMultiBullet", category: ActionCategory::FirearmAction, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 313, ascii_id: 313, name: "FirearmActionLoadBullet", category: ActionCategory::FirearmAction, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 314, ascii_id: 314, name: "ActionLoadMagazineQuick", category: ActionCategory::GenericContinuous, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 30_000  },
    ActionMeta { ci_id: 315, ascii_id: 315, name: "FirearmActionAttachMagazineQuick", category: ActionCategory::FirearmAction, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 316, ascii_id: 316, name: "FirearmActionMechanicManipulate", category: ActionCategory::FirearmAction, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 317, ascii_id: 317, name: "FirearmActionUnjam", category: ActionCategory::FirearmAction, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 318, ascii_id: 318, name: "FirearmActionDetachMagazine", category: ActionCategory::FirearmAction, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 319, ascii_id: 319, name: "FirearmActionLoadBulletQuick", category: ActionCategory::FirearmAction, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 320, ascii_id: 320, name: "FirearmActionLoadMultiBulletQuick", category: ActionCategory::FirearmAction, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 321, ascii_id: 321, name: "FirearmActionLoadMultiBulletRadial", category: ActionCategory::FirearmAction, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 322, ascii_id: 322, name: "ActionPullBodyFromTransport", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 323, ascii_id: 323, name: "ActionSetAlarmClock", category: ActionCategory::GenericInteract, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 324, ascii_id: 324, name: "ActionTurnOnAlarmClock", category: ActionCategory::GenericInteract, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 325, ascii_id: 325, name: "ActionTurnOffAlarmClock", category: ActionCategory::GenericInteract, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 326, ascii_id: 326, name: "ActionAttachWithSwitch", category: ActionCategory::GenericInteract, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 327, ascii_id: 327, name: "ActionSetKitchenTimer", category: ActionCategory::GenericInteract, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 328, ascii_id: 328, name: "ActionResetKitchenTimer", category: ActionCategory::GenericInteract, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 329, ascii_id: 329, name: "ActionUseUndergroundPanel", category: ActionCategory::GenericInteract, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 330, ascii_id: 330, name: "ActionUseUndergroundLever", category: ActionCategory::GenericInteract, use_main_item: false, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 331, ascii_id: 331, name: "ActionUnrestrainTargetHands", category: ActionCategory::Unrestrain, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 332, ascii_id: 332, name: "ActionCraftBolts", category: ActionCategory::Craft, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 333, ascii_id: 333, name: "ActionCraftBoltsFeather", category: ActionCategory::Craft, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 334, ascii_id: 334, name: "ActionDeCraftWitchHoodCoif", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 335, ascii_id: 335, name: "ActionDeCraftDrysackBag", category: ActionCategory::Craft, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 336, ascii_id: 336, name: "ActionDummyContinuousRelease", category: ActionCategory::GenericInteract, use_main_item: true, has_target: false, use_proxies: false, use_ack: true, default_duration_ms: 0  },
    ActionMeta { ci_id: 337, ascii_id: 337, name: "ActionConstructionPartInfoContinuous", category: ActionCategory::GenericInteract, use_main_item: true, has_target: true, use_proxies: false, use_ack: true, default_duration_ms: 0  },
];

/// Look up an `ActionConstructor` entry by DayZ 1.30 `ActionConstructor` insertion index.
pub(super) fn lookup_action_meta(action_id: i32) -> Option<&'static ActionMeta> {
    usize::try_from(action_id)
        .ok()
        .and_then(|idx| ACTION_CONSTRUCTOR_TABLE.get(idx))
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct StandardActionStartPayload {
    pub action_id: i32,
    pub main_item_oid: Option<u64>,
    pub target_oid: Option<u64>,
    pub target_parent_oid: Option<u64>,
    pub component_idx: Option<i32>,
    pub cursor_hit_pos: Option<[f32; 3]>,
    pub ack_id: Option<i32>,
    pub recipe_id: Option<i32>,
    pub part_type: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct MeleeTargetPayload {
    pub target_oid: u64,
    pub hit_pos: [f32; 3],
    pub hit_zone_idx: i32,
    pub finisher_type: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct GesturePayload {
    pub gesture_id: i32,
    pub cancel_id: i32,
    pub forced: i32,
    pub guaranteed: bool,
    pub random: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum WireInventoryLocation {
    Unknown,
    Ground {
        item_oid: u64,
        position: [f32; 3],
        dir: [f32; 4],
    },
    Attachment {
        parent_oid: u64,
        item_oid: u64,
        slot: i32,
    },
    Cargo {
        parent_oid: u64,
        item_oid: u64,
        idx: i32,
        row: i32,
        col: i32,
        flip: bool,
    },
    Hands {
        parent_oid: u64,
        item_oid: u64,
    },
    ProxyCargo {
        parent_oid: u64,
        item_oid: u64,
        idx: i32,
        row: i32,
        col: i32,
        flip: bool,
    },
    Vehicle {
        parent_oid: u64,
        item_oid: u64,
        idx: i32,
    },
}

impl WireInventoryLocation {
    #[allow(dead_code)]
    pub fn item_oid(&self) -> Option<u64> {
        let oid = match self {
            Self::Unknown => 0,
            Self::Ground { item_oid, .. }
            | Self::Attachment { item_oid, .. }
            | Self::Cargo { item_oid, .. }
            | Self::Hands { item_oid, .. }
            | Self::ProxyCargo { item_oid, .. }
            | Self::Vehicle { item_oid, .. } => *item_oid,
        };
        (oid != 0).then_some(oid)
    }
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct InventoryUdtMove {
    pub item_oid: u64,
    pub src: Option<WireInventoryLocation>,
    pub dst: WireInventoryLocation,
}

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct InventoryUdtPayload {
    pub command_type: i32,
    pub hand_event_id: Option<i32>,
    pub anim_id: i32,
    pub throw_force: Option<[f32; 3]>,
    pub primary: Option<InventoryUdtMove>,
    pub secondary: Option<InventoryUdtMove>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum DecodedUdt {
    StandardActionStart(StandardActionStartPayload),
    StandardActionEndRequest,
    StandardActionInputEnd,
    QuickbarShortcut {
        slot: i32,
        item_oid: u64,
        force: bool,
    },
    MeleeTarget {
        target_oid: u64,
        component_idx: i32,
        hit_pos: Option<[f32; 3]>,
        hit_zone_idx: i32,
        finisher_type: i32,
        raw_len: usize,
    },
    ItemManipulation { kind: i32, item_oid: u64 },
    RetailItemManipulation {
        kind: i32,
        item_oid: u64,
        dst_oid: u64,
        use_stack_max: bool,
        slot_id: i32,
        cargo: Option<(i32, i32, i32)>,
        dst_loc: Option<WireInventoryLocation>,
        raw: Vec<u8>,
    },
    LegacyStack { src_oid: u64, dst_oid: u64, raw: Vec<u8> },
    WeaponAction {
        action_id: i32,
        ack_id: i32,
        target_mag_oid: Option<u64>,
        inv_loc: Option<WireInventoryLocation>,
    },
    WeaponRemoteEvent {
        packed_type: i32,
        event_id: i32,
        anim_event: i32,
        player_oid: u64,
        mag_oid: u64,
        raw: Vec<u8>,
    },
    WeaponLift {
        lifted: bool,
        obstruct: f32,
    },
    AdvancedPlacement,
    UserMuteXbox {
        uid: String,
        mute: bool,
    },
    ResetAds,
    Inventory { raw: Vec<u8> },
    HandRemoteEvent { raw: Vec<u8> },
    Gesture { gesture_id: i32 },
    InventoryCheck { raw: Vec<u8> },
    UndergroundSync { raw: Vec<u8> },
    Unknown { udt_type: i32, raw_hex_prefix: String },
}

pub(super) fn hex_prefix(bytes: &[u8], limit: usize) -> String {
    let mut s = String::new();
    for (i, b) in bytes.iter().take(limit).enumerate() {
        if i > 0 {
            s.push(' ');
        }
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[inline]
fn is_static_wrp_bit63(oid: u64) -> bool {
    oid != 0 && (oid & (1u64 << 63)) != 0
}

#[inline]
fn try_parse_target_tuple(
    rd: &mut ParamsReader<'_>,
    use_ack: bool,
) -> Option<(u64, u64, i32, [f32; 3], Option<i32>)> {
    let target_oid = rd.read_network_id().ok()?;
    let target_parent_oid = rd.read_network_id().ok()?;
    let component_idx = rd.read_int().ok()?;
    let hit_pos = rd.read_vec3().ok()?;
    let ack_id = if use_ack { rd.read_int().ok() } else { None };
    Some((target_oid, target_parent_oid, component_idx, hit_pos, ack_id))
}

pub(super) fn parse_action_start_params(entry: &[u8]) -> Option<StandardActionStartPayload> {
    let mut rd = ParamsReader::new(entry);
    if rd.read_int().ok()? != INPUT_UDT_STANDARD_ACTION_START {
        return None;
    }
    let action_id = rd.read_int().ok()?;
    let after_action = rd.clone();

    let meta = lookup_action_meta(action_id);
    if let Some(m) = meta {
        let mut r = after_action.clone();
        let main_item_oid = if m.use_main_item {
            r.read_network_id().ok()
        } else {
            None
        };
        if m.has_target {
            if action_id == 159
                || action_id == 161
                || matches!(m.category, ActionCategory::DrinkPond | ActionCategory::DrinkWell)
            {
                let mut r_extra = r.clone();
                if let Some((target_oid, target_parent_oid, component_idx, _hit_pos, _)) =
                    try_parse_target_tuple(&mut r_extra, false)
                    && let Ok(extra_pos) = r_extra.read_vec3()
                {
                    let ack_id = if m.use_ack {
                        r_extra.read_int().ok()
                    } else {
                        None
                    };
                    if r_extra.is_empty() {
                        return Some(StandardActionStartPayload {
                            action_id,
                            main_item_oid,
                            target_oid: Some(target_oid),
                            target_parent_oid: Some(target_parent_oid),
                            component_idx: Some(component_idx),
                            cursor_hit_pos: Some(extra_pos),
                            ack_id,
                            recipe_id: None,
                            part_type: None,
                        });
                    }
                }
            }
            // Retail DayZ `ActionManagerClient.c:697-708` calls `action.WriteToContext(ctx)`
            // BEFORE writing `m_PendingActionAcknowledgmentID`. Try retail order first for
            // actions that append `m_RecipeID` (`ActionWorldCraft(64)`) or `m_PartType`.
            if matches!(
                m.category,
                ActionCategory::Craft
                    | ActionCategory::BuildOrDismantle
                    | ActionCategory::VehicleRepair
            ) {
                let mut r_retail = r.clone();
                if let Some((target_oid, target_parent_oid, component_idx, hit_pos, _)) =
                    try_parse_target_tuple(&mut r_retail, false)
                    && !r_retail.is_empty()
                {
                    let (recipe_id, part_type) = match m.category {
                        ActionCategory::Craft => (r_retail.read_int().ok(), None),
                        ActionCategory::BuildOrDismantle | ActionCategory::VehicleRepair => {
                            (None, r_retail.read_string().ok())
                        }
                        _ => (None, None),
                    };
                    let ack_id = if m.use_ack {
                        r_retail.read_int().ok()
                    } else {
                        None
                    };
                    if r_retail.is_empty()
                        && (recipe_id.is_some() || part_type.is_some())
                        && (!m.use_ack || ack_id.is_some())
                    {
                        return Some(StandardActionStartPayload {
                            action_id,
                            main_item_oid,
                            target_oid: Some(target_oid),
                            target_parent_oid: Some(target_parent_oid),
                            component_idx: Some(component_idx),
                            cursor_hit_pos: Some(hit_pos),
                            ack_id,
                            recipe_id,
                            part_type,
                        });
                    }
                }
            }
            if let Some((target_oid, target_parent_oid, component_idx, hit_pos, ack_id)) =
                try_parse_target_tuple(&mut r, m.use_ack)
            {
                let (recipe_id, part_type) = match m.category {
                    ActionCategory::Craft if !r.is_empty() => (r.read_int().ok(), None),
                    ActionCategory::BuildOrDismantle | ActionCategory::VehicleRepair
                        if !r.is_empty() =>
                    {
                        (None, r.read_string().ok())
                    }
                    _ => (None, None),
                };
                if r.is_empty()
                    || recipe_id.is_some()
                    || part_type.is_some()
                    || matches!(
                        m.category,
                        ActionCategory::VehicleGetIn | ActionCategory::VehicleSwitchSeat
                    )
                {
                    return Some(StandardActionStartPayload {
                        action_id,
                        main_item_oid,
                        target_oid: Some(target_oid),
                        target_parent_oid: Some(target_parent_oid),
                        component_idx: Some(component_idx),
                        cursor_hit_pos: Some(hit_pos),
                        ack_id,
                        recipe_id,
                        part_type,
                    });
                }
            }
        } else if !is_static_wrp_bit63(main_item_oid.unwrap_or(0)) {
            let ack_id = if m.use_ack { r.read_int().ok() } else { None };
            if m.category == ActionCategory::VehicleGetOut && !r.is_empty() {
                let _ = r.read_bool();
            }
            if r.is_empty() && (main_item_oid.is_some() || ack_id.is_some()) {
                return Some(StandardActionStartPayload {
                    action_id,
                    main_item_oid,
                    target_oid: None,
                    target_parent_oid: None,
                    component_idx: None,
                    cursor_hit_pos: None,
                    ack_id,
                    recipe_id: None,
                    part_type: None,
                });
            }
        }
    }

    // Structural fallback 1: ActionInteractBase layout `(target, parent, component, hitPos, ack)`.
    {
        let mut r = after_action.clone();
        if let Some((target_oid, target_parent_oid, component_idx, hit_pos, ack_opt)) =
            try_parse_target_tuple(&mut r, true)
            && (target_oid != 0 || component_idx >= 0)
        {
            return Some(StandardActionStartPayload {
                action_id,
                main_item_oid: None,
                target_oid: Some(target_oid),
                target_parent_oid: Some(target_parent_oid),
                component_idx: Some(component_idx),
                cursor_hit_pos: Some(hit_pos),
                ack_id: ack_opt,
                recipe_id: None,
                part_type: None,
            });
        }
    }

    // Structural fallback 2: ActionBase with mainItem `(mainItem, target, parent, component, hitPos, ack)`.
    {
        let mut r = after_action.clone();
        if let Ok(main_item_oid) = r.read_network_id() {
            if let Some((target_oid, target_parent_oid, component_idx, hit_pos, ack_opt)) =
                try_parse_target_tuple(&mut r, true)
            {
                return Some(StandardActionStartPayload {
                    action_id,
                    main_item_oid: Some(main_item_oid),
                    target_oid: Some(target_oid),
                    target_parent_oid: Some(target_parent_oid),
                    component_idx: Some(component_idx),
                    cursor_hit_pos: Some(hit_pos),
                    ack_id: ack_opt,
                    recipe_id: None,
                    part_type: None,
                });
            }
            let mut r2 = after_action.clone();
            if let Ok(m_oid) = r2.read_network_id() {
                let ack_id = r2.read_int().ok();
                return Some(StandardActionStartPayload {
                    action_id,
                    main_item_oid: Some(m_oid),
                    target_oid: None,
                    target_parent_oid: None,
                    component_idx: None,
                    cursor_hit_pos: None,
                    ack_id,
                    recipe_id: None,
                    part_type: None,
                });
            }
        }
    }

    // Structural fallback 3: ack only / bare action_id.
    let mut r3 = after_action;
    let ack_id = r3.read_int().ok();
    Some(StandardActionStartPayload {
        action_id,
        main_item_oid: None,
        target_oid: None,
        target_parent_oid: None,
        component_idx: None,
        cursor_hit_pos: None,
        ack_id,
        recipe_id: None,
        part_type: None,
    })
}

fn parse_action_start_legacy_le(entry: &[u8]) -> Option<StandardActionStartPayload> {
    let action_tag = INPUT_UDT_STANDARD_ACTION_START.to_le_bytes();
    if entry.len() < 12 || !entry.starts_with(&action_tag) {
        return None;
    }
    let action_id = i32::from_le_bytes(entry[4..8].try_into().ok()?);
    let ack_id = i32::from_le_bytes(entry[entry.len() - 4..].try_into().ok()?);
    if entry.len() >= 28 {
        let target_oid = u64::from_le_bytes(entry[8..16].try_into().ok()?);
        let component_idx = i32::from_le_bytes(entry[24..28].try_into().ok()?);
        return Some(StandardActionStartPayload {
            action_id,
            main_item_oid: None,
            target_oid: Some(target_oid),
            target_parent_oid: None,
            component_idx: Some(component_idx),
            cursor_hit_pos: None,
            ack_id: Some(ack_id),
            recipe_id: None,
            part_type: None,
        });
    }
    Some(StandardActionStartPayload {
        action_id,
        main_item_oid: None,
        target_oid: None,
        target_parent_oid: None,
        component_idx: None,
        cursor_hit_pos: None,
        ack_id: Some(ack_id),
        recipe_id: None,
        part_type: None,
    })
}

/// Parse retail `INPUT_UDT_STANDARD_ACTION_END_REQUEST(2)` (`ActionManagerServer.c:85-97`):
/// `(type = 2: i32, command_id: i32)` where `CMD_ACTIONINT_INTERRUPT = -2`, `END = 0`, `FINISH = 1`.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn parse_action_end_request_command_id(entry: &[u8]) -> Option<i32> {
    let mut rd = ParamsReader::new(entry);
    if rd.read_int().ok()? != INPUT_UDT_STANDARD_ACTION_END_REQUEST {
        return None;
    }
    if rd.is_empty() {
        return Some(CMD_ACTIONINT_END);
    }
    let command = rd.read_int().ok()?;
    rd.is_empty().then_some(command)
}

/// Parse retail `INPUT_UDT_MELEE_TARGET(5)` (`DayZPlayerImplementMeleeCombat.c:237-243`):
/// `(type = 5: i32, target: Object, hit_pos: vector, hit_zone_idx: i32, finisher_type: i32)`.
pub(super) fn parse_melee_target_params(entry: &[u8]) -> Option<MeleeTargetPayload> {
    let mut rd = ParamsReader::new(entry);
    if rd.read_int().ok()? != INPUT_UDT_MELEE_TARGET {
        return None;
    }
    let target_oid = rd.read_network_id().ok()?;
    let before_vec = rd.clone();
    if let Ok(hit_pos) = rd.read_vec3() {
        let hit_zone_idx = rd.read_int().ok()?;
        let finisher_type = rd.read_int().ok()?;
        if !rd.is_empty() || !hit_pos.iter().all(|v| v.is_finite()) {
            return None;
        }
        return Some(MeleeTargetPayload {
            target_oid,
            hit_pos,
            hit_zone_idx,
            finisher_type,
        });
    }
    // Legacy synthetic test layout `(5, target_oid, component_idx)` without vec3.
    let mut rd_legacy = before_vec;
    let hit_zone_idx = rd_legacy.read_int().ok()?;
    if !rd_legacy.is_empty() {
        return None;
    }
    Some(MeleeTargetPayload {
        target_oid,
        hit_pos: [0.0; 3],
        hit_zone_idx,
        finisher_type: -1,
    })
}

/// Parse retail `INPUT_UDT_GESTURE(15)` (`EmoteManager.c`):
/// `(type = 15: i32, gesture_id: i32, forced: i32, guaranteed: bool[, random: i32])`.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn parse_gesture_params(entry: &[u8]) -> Option<GesturePayload> {
    let mut rd = ParamsReader::new(entry);
    if rd.read_int().ok()? != INPUT_UDT_GESTURE {
        return None;
    }
    let gesture_id = rd.read_int().ok()?;
    let cancel_id = if gesture_id < 0 { -1 } else { 0 };
    let forced = rd.read_int().ok()?;
    let guaranteed = rd.read_bool().ok()?;
    let random = if rd.is_empty() { None } else { Some(rd.read_int().ok()?) };
    if !rd.is_empty() {
        return None;
    }
    Some(GesturePayload {
        gesture_id,
        cancel_id,
        forced,
        guaranteed,
        random,
    })
}

#[cfg_attr(not(test), allow(dead_code))]
fn read_wire_inventory_location(rd: &mut ParamsReader<'_>) -> Option<WireInventoryLocation> {
    let loc_type = rd.read_int().ok()?;
    match loc_type {
        0 => Some(WireInventoryLocation::Unknown),
        1 => {
            let item_oid = rd.read_network_id().ok()?;
            let position = rd.read_vec3().ok()?;
            let dir = rd.read_script_float4().ok()?;
            Some(WireInventoryLocation::Ground {
                item_oid,
                position,
                dir,
            })
        }
        2 => {
            let parent_oid = rd.read_network_id().ok()?;
            let item_oid = rd.read_network_id().ok()?;
            let slot = rd.read_int().ok()?;
            Some(WireInventoryLocation::Attachment {
                parent_oid,
                item_oid,
                slot,
            })
        }
        3 => {
            let parent_oid = rd.read_network_id().ok()?;
            let item_oid = rd.read_network_id().ok()?;
            let idx = rd.read_int().ok()?;
            let row = rd.read_int().ok()?;
            let col = rd.read_int().ok()?;
            let flip = rd.read_bool().ok()?;
            Some(WireInventoryLocation::Cargo {
                parent_oid,
                item_oid,
                idx,
                row,
                col,
                flip,
            })
        }
        4 => {
            let parent_oid = rd.read_network_id().ok()?;
            let item_oid = rd.read_network_id().ok()?;
            Some(WireInventoryLocation::Hands {
                parent_oid,
                item_oid,
            })
        }
        5 => {
            let parent_oid = rd.read_network_id().ok()?;
            let item_oid = rd.read_network_id().ok()?;
            let idx = rd.read_int().ok()?;
            let row = rd.read_int().ok()?;
            let col = rd.read_int().ok()?;
            let flip = rd.read_bool().ok()?;
            Some(WireInventoryLocation::ProxyCargo {
                parent_oid,
                item_oid,
                idx,
                row,
                col,
                flip,
            })
        }
        6 => {
            let parent_oid = rd.read_network_id().ok()?;
            let item_oid = rd.read_network_id().ok()?;
            let idx = rd.read_int().ok()?;
            Some(WireInventoryLocation::Vehicle {
                parent_oid,
                item_oid,
                idx,
            })
        }
        _ => None,
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn read_optional_wire_inventory_location(
    rd: &mut ParamsReader<'_>,
) -> Option<Option<WireInventoryLocation>> {
    let present = rd.read_bool().ok()?;
    if !present {
        return Some(None);
    }
    read_wire_inventory_location(rd).map(Some)
}

fn write_wire_inventory_location(
    pw: &mut ParamsWriter,
    loc: &WireInventoryLocation,
) -> Result<(), WireError> {
    match *loc {
        WireInventoryLocation::Unknown => {
            pw.write_int(0);
        }
        WireInventoryLocation::Ground {
            item_oid,
            position,
            dir,
        } => {
            pw.write_int(1);
            pw.write_network_id(item_oid);
            pw.write_script_vec3(position)?;
            pw.write_script_float4(dir)?;
        }
        WireInventoryLocation::Attachment {
            parent_oid,
            item_oid,
            slot,
        } => {
            pw.write_int(2);
            pw.write_network_id(parent_oid);
            pw.write_network_id(item_oid);
            pw.write_int(slot);
        }
        WireInventoryLocation::Cargo {
            parent_oid,
            item_oid,
            idx,
            row,
            col,
            flip,
        } => {
            pw.write_int(3);
            pw.write_network_id(parent_oid);
            pw.write_network_id(item_oid);
            pw.write_int(idx);
            pw.write_int(row);
            pw.write_int(col);
            pw.write_bool(flip);
        }
        WireInventoryLocation::Hands {
            parent_oid,
            item_oid,
        } => {
            pw.write_int(4);
            pw.write_network_id(parent_oid);
            pw.write_network_id(item_oid);
        }
        WireInventoryLocation::ProxyCargo {
            parent_oid,
            item_oid,
            idx,
            row,
            col,
            flip,
        } => {
            pw.write_int(5);
            pw.write_network_id(parent_oid);
            pw.write_network_id(item_oid);
            pw.write_int(idx);
            pw.write_int(row);
            pw.write_int(col);
            pw.write_bool(flip);
        }
        WireInventoryLocation::Vehicle {
            parent_oid,
            item_oid,
            idx,
        } => {
            pw.write_int(6);
            pw.write_network_id(parent_oid);
            pw.write_network_id(item_oid);
            pw.write_int(idx);
        }
    }
    Ok(())
}

/// Encode retail `INPUT_UDT_INVENTORY(8)` -> `HAND_EVENT(2)` -> `HandEventDrop(3)` with
/// `m_CanPerformDrop = true`, `m_IsSet = true`, and resolved `Ground` destination for `SJ_INVENTORY(5)`.
pub(super) fn encode_hand_event_drop_udt(
    player_oid: u64,
    src: Option<&WireInventoryLocation>,
    item_oid: u64,
    anim_id: i32,
    drop_pos: [f32; 3],
    drop_quat: [f32; 4],
) -> Result<Vec<u8>, WireError> {
    let mut pw = ParamsWriter::with_capacity(96);
    pw.write_int(INPUT_UDT_INVENTORY);
    pw.write_int(2); // InventoryCommandType.HAND_EVENT
    pw.write_int(3); // HandEventID.DROP
    pw.write_network_id(player_oid);
    pw.write_bool(true);
    let fallback_src = WireInventoryLocation::Hands {
        parent_oid: player_oid,
        item_oid,
    };
    write_wire_inventory_location(&mut pw, src.unwrap_or(&fallback_src))?;
    pw.write_int(anim_id);
    pw.write_bool(true); // m_CanPerformDrop
    pw.write_bool(true); // m_IsSet
    pw.write_bool(true); // OptionalLocation present
    write_wire_inventory_location(
        &mut pw,
        &WireInventoryLocation::Ground {
            item_oid,
            position: drop_pos,
            dir: drop_quat,
        },
    )?;
    Ok(pw.into_bytes())
}

/// Encode retail `INPUT_UDT_INVENTORY(8)` -> `MOVE(0)` / `SYNC_MOVE(1)` with an adjusted
/// destination location (e.g. lifted house-floor Y) for `SJ_INVENTORY(5)`.
pub(super) fn encode_sync_move_udt(
    command_type: i32,
    src: &WireInventoryLocation,
    dst: &WireInventoryLocation,
) -> Result<Vec<u8>, WireError> {
    let mut pw = ParamsWriter::with_capacity(96);
    pw.write_int(INPUT_UDT_INVENTORY);
    pw.write_int(command_type);
    write_wire_inventory_location(&mut pw, src)?;
    write_wire_inventory_location(&mut pw, dst)?;
    Ok(pw.into_bytes())
}

/// Parse retail `INPUT_UDT_INVENTORY(8)` (`DayZPlayerInventory.c` / `HandEvent.c`) into
/// structured source/destination location transitions for server `world_runtime` hands/cargo/ground sync.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn parse_inventory_udt(entry: &[u8]) -> Option<InventoryUdtPayload> {
    let mut rd = ParamsReader::new(entry);
    if rd.read_int().ok()? != INPUT_UDT_INVENTORY {
        return None;
    }
    let command_type = rd.read_int().ok()?;
    match command_type {
        // InventoryCommandType.MOVE (0) / SYNC_MOVE (1)
        0 | 1 => {
            let src = read_wire_inventory_location(&mut rd)?;
            let dst = read_wire_inventory_location(&mut rd)?;
            let item_oid = dst.item_oid().or_else(|| src.item_oid()).unwrap_or(0);
            Some(InventoryUdtPayload {
                command_type,
                hand_event_id: None,
                anim_id: -1,
                throw_force: None,
                primary: Some(InventoryUdtMove {
                    item_oid,
                    src: Some(src),
                    dst,
                }),
                secondary: None,
            })
        }
        // InventoryCommandType.HAND_EVENT (2)
        2 => {
            let event_id = rd.read_int().ok()?;
            let player_oid = rd.read_network_id().ok()?;
            let src = read_optional_wire_inventory_location(&mut rd)?;
            let anim_id = rd.read_int().ok()?;
            let src_item = src.as_ref().and_then(WireInventoryLocation::item_oid).unwrap_or(0);
            match event_id {
                // HandEventID.TAKE (1)
                1 => {
                    let dst = WireInventoryLocation::Hands {
                        parent_oid: player_oid,
                        item_oid: src_item,
                    };
                    Some(InventoryUdtPayload {
                        command_type,
                        hand_event_id: Some(event_id),
                        anim_id,
                        throw_force: None,
                        primary: Some(InventoryUdtMove {
                            item_oid: src_item,
                            src,
                            dst,
                        }),
                        secondary: None,
                    })
                }
                // HandEventID.MOVETO (2)
                2 => {
                    let dst = read_wire_inventory_location(&mut rd)?;
                    let item_oid = dst.item_oid().unwrap_or(src_item);
                    Some(InventoryUdtPayload {
                        command_type,
                        hand_event_id: Some(event_id),
                        anim_id,
                        throw_force: None,
                        primary: Some(InventoryUdtMove {
                            item_oid,
                            src,
                            dst,
                        }),
                        secondary: None,
                    })
                }
                // HandEventID.DROP (3)
                3 => {
                    let _can_drop = rd.read_bool().ok();
                    let _is_set = rd.read_bool().ok();
                    let dst_opt = read_optional_wire_inventory_location(&mut rd)
                        .flatten()
                        .filter(|loc| !matches!(loc, WireInventoryLocation::Unknown));
                    let dst = dst_opt.unwrap_or(WireInventoryLocation::Ground {
                        item_oid: src_item,
                        position: [0.0; 3],
                        dir: [0.0, 0.0, 0.0, 1.0],
                    });
                    let item_oid = dst.item_oid().unwrap_or(src_item);
                    Some(InventoryUdtPayload {
                        command_type,
                        hand_event_id: Some(event_id),
                        anim_id,
                        throw_force: None,
                        primary: Some(InventoryUdtMove {
                            item_oid,
                            src,
                            dst,
                        }),
                        secondary: None,
                    })
                }
                // HandEventID.THROW (4)
                4 => {
                    let dst = read_wire_inventory_location(&mut rd)?;
                    let throw_force = match (rd.read_float(), rd.read_float(), rd.read_float()) {
                        (Ok(fx), Ok(fy), Ok(fz))
                            if fx.is_finite() && fy.is_finite() && fz.is_finite() =>
                        {
                            Some([fx, fy, fz])
                        }
                        _ => None,
                    };
                    let item_oid = dst.item_oid().unwrap_or(src_item);
                    Some(InventoryUdtPayload {
                        command_type,
                        hand_event_id: Some(event_id),
                        anim_id,
                        throw_force,
                        primary: Some(InventoryUdtMove {
                            item_oid,
                            src,
                            dst,
                        }),
                        secondary: None,
                    })
                }
                // HandEventID.SWAP (5) | FORCESWAP (6)
                5 | 6 => {
                    let src2 = read_wire_inventory_location(&mut rd)?;
                    let dst = read_wire_inventory_location(&mut rd)?;
                    let dst2 = read_wire_inventory_location(&mut rd)?;
                    let item1 = dst.item_oid().unwrap_or(src_item);
                    let item2 = dst2
                        .item_oid()
                        .or_else(|| src2.item_oid())
                        .unwrap_or(0);
                    Some(InventoryUdtPayload {
                        command_type,
                        hand_event_id: Some(event_id),
                        anim_id,
                        throw_force: None,
                        primary: Some(InventoryUdtMove {
                            item_oid: item1,
                            src,
                            dst,
                        }),
                        secondary: Some(InventoryUdtMove {
                            item_oid: item2,
                            src: Some(src2),
                            dst: dst2,
                        }),
                    })
                }
                _ => Some(InventoryUdtPayload {
                    command_type,
                    hand_event_id: Some(event_id),
                    anim_id,
                    throw_force: None,
                    primary: None,
                    secondary: None,
                }),
            }
        }
        // InventoryCommandType.SWAP (3) | FORCESWAP (4)
        3 | 4 => {
            let src1 = read_wire_inventory_location(&mut rd)?;
            let src2 = read_wire_inventory_location(&mut rd)?;
            let dst1 = read_wire_inventory_location(&mut rd)?;
            let dst2 = read_wire_inventory_location(&mut rd)?;
            let item1 = dst1.item_oid().or_else(|| src1.item_oid()).unwrap_or(0);
            let item2 = dst2.item_oid().or_else(|| src2.item_oid()).unwrap_or(0);
            Some(InventoryUdtPayload {
                command_type,
                hand_event_id: None,
                anim_id: -1,
                throw_force: None,
                primary: Some(InventoryUdtMove {
                    item_oid: item1,
                    src: Some(src1),
                    dst: dst1,
                }),
                secondary: Some(InventoryUdtMove {
                    item_oid: item2,
                    src: Some(src2),
                    dst: dst2,
                }),
            })
        }
        _ => Some(InventoryUdtPayload {
            command_type,
            hand_event_id: None,
            anim_id: -1,
            throw_force: None,
            primary: None,
            secondary: None,
        }),
    }
}

/// Decode any `ScriptInputUserData` entry from `UpdateNetworkInputActions(9)` (`bit_010` / `bit_020`).
pub(super) fn decode_udt(entry: &[u8]) -> DecodedUdt {
    if entry.is_empty() {
        return DecodedUdt::Unknown {
            udt_type: -1,
            raw_hex_prefix: String::new(),
        };
    }
    if let Some(payload) = parse_action_start_legacy_le(entry) {
        return DecodedUdt::StandardActionStart(payload);
    }
    let mut rd = ParamsReader::new(entry);
    let Ok(udt_type) = rd.read_int() else {
        return DecodedUdt::Unknown {
            udt_type: -1,
            raw_hex_prefix: hex_prefix(entry, 32),
        };
    };
    let invalid = || DecodedUdt::Unknown {
        udt_type,
        raw_hex_prefix: hex_prefix(entry, 32),
    };
    match udt_type {
        INPUT_UDT_STANDARD_ACTION_START => {
            if let Some(payload) = parse_action_start_params(entry) {
                DecodedUdt::StandardActionStart(payload)
            } else {
                DecodedUdt::Unknown {
                    udt_type,
                    raw_hex_prefix: hex_prefix(entry, 32),
                }
            }
        }
        INPUT_UDT_STANDARD_ACTION_END_REQUEST
            if rd.is_empty() || (rd.read_int().is_ok() && rd.is_empty()) =>
        {
            DecodedUdt::StandardActionEndRequest
        }
        INPUT_UDT_STANDARD_ACTION_INPUT_END if rd.is_empty() => DecodedUdt::StandardActionInputEnd,
        INPUT_UDT_QUICKABARSHORTCUT => {
            let (Ok(item_oid), Ok(slot), Ok(force)) =
                (rd.read_network_id(), rd.read_int(), rd.read_bool())
            else {
                return invalid();
            };
            if !rd.is_empty() {
                return invalid();
            }
            DecodedUdt::QuickbarShortcut {
                slot,
                item_oid,
                force,
            }
        }
        INPUT_UDT_MELEE_TARGET => {
            let Ok(target_oid) = rd.read_network_id() else {
                return invalid();
            };
            let before_vec = rd.clone();
            if let Ok(hit_pos) = rd.read_vec3() {
                let (Ok(hit_zone_idx), Ok(finisher_type)) = (rd.read_int(), rd.read_int()) else {
                    return invalid();
                };
                if !rd.is_empty() || !hit_pos.iter().all(|v| v.is_finite()) {
                    return invalid();
                }
                DecodedUdt::MeleeTarget {
                    target_oid,
                    component_idx: hit_zone_idx,
                    hit_pos: Some(hit_pos),
                    hit_zone_idx,
                    finisher_type,
                    raw_len: entry.len(),
                }
            } else {
                let mut rd_legacy = before_vec;
                let Ok(hit_zone_idx) = rd_legacy.read_int() else {
                    return invalid();
                };
                if !rd_legacy.is_empty() {
                    return invalid();
                }
                DecodedUdt::MeleeTarget {
                    target_oid,
                    component_idx: hit_zone_idx,
                    hit_pos: None,
                    hit_zone_idx,
                    finisher_type: -1,
                    raw_len: entry.len(),
                }
            }
        }
        INPUT_UDT_WEAPON_ACTION => {
            let (Ok(action_id), Ok(ack_id)) = (rd.read_int(), rd.read_int()) else {
                return invalid();
            };
            let (target_mag_oid, inv_loc) = match action_id {
                AT_WPN_ATTACH_MAGAZINE | AT_WPN_LOAD_BULLET | AT_WPN_LOAD_MULTI_BULLETS_START => {
                    (rd.read_network_id().ok(), None)
                }
                AT_WPN_SWAP_MAGAZINE => {
                    let mag = rd.read_network_id().ok();
                    let loc = read_wire_inventory_location(&mut rd);
                    (mag, loc)
                }
                AT_WPN_DETACH_MAGAZINE => (None, read_wire_inventory_location(&mut rd)),
                _ => (None, None),
            };
            DecodedUdt::WeaponAction {
                action_id,
                ack_id,
                target_mag_oid,
                inv_loc,
            }
        }
        INPUT_UDT_ITEM_MANIPULATION => {
            // Only the old two explicitly tagged Object fixture means stack.
            // A retail i32 subtype is never a source object identifier.
            let body = &entry[rd.position()..];
            if body.len() == 18 && body[0] == 0xd3 && body[9] == 0xd3 {
                let (Ok(src_oid), Ok(dst_oid)) = (rd.read_network_id(), rd.read_network_id())
                else {
                    return invalid();
                };
                DecodedUdt::LegacyStack {
                    src_oid,
                    dst_oid,
                    raw: entry.to_vec(),
                }
            } else {
                let (Ok(kind), Ok(item_oid)) = (rd.read_int(), rd.read_network_id()) else {
                    return invalid();
                };
                if rd.is_empty() {
                    DecodedUdt::ItemManipulation { kind, item_oid }
                } else {
                    match kind {
                        -1 => match (rd.read_network_id(), rd.read_bool()) {
                            (Ok(dst_oid), Ok(use_stack_max)) => {
                                let slot_id = rd.read_int().unwrap_or(-1);
                                DecodedUdt::RetailItemManipulation {
                                    kind,
                                    item_oid,
                                    dst_oid,
                                    use_stack_max,
                                    slot_id,
                                    cargo: None,
                                    dst_loc: None,
                                    raw: entry.to_vec(),
                                }
                            }
                            _ => invalid(),
                        },
                        1 => match (rd.read_network_id(), rd.read_bool(), rd.read_int()) {
                            (Ok(dst_oid), Ok(use_stack_max), Ok(slot_id)) => {
                                DecodedUdt::RetailItemManipulation {
                                    kind,
                                    item_oid,
                                    dst_oid,
                                    use_stack_max,
                                    slot_id,
                                    cargo: None,
                                    dst_loc: Some(WireInventoryLocation::Attachment {
                                        parent_oid: dst_oid,
                                        item_oid,
                                        slot: slot_id,
                                    }),
                                    raw: entry.to_vec(),
                                }
                            }
                            _ => invalid(),
                        },
                        2 => match (
                            rd.read_network_id(),
                            rd.read_bool(),
                            rd.read_int(),
                            rd.read_int(),
                            rd.read_int(),
                        ) {
                            (Ok(dst_oid), Ok(use_stack_max), Ok(idx), Ok(row), Ok(col)) => {
                                DecodedUdt::RetailItemManipulation {
                                    kind,
                                    item_oid,
                                    dst_oid,
                                    use_stack_max,
                                    slot_id: -1,
                                    cargo: Some((idx, row, col)),
                                    dst_loc: Some(WireInventoryLocation::Cargo {
                                        parent_oid: dst_oid,
                                        item_oid,
                                        idx,
                                        row,
                                        col,
                                        flip: false,
                                    }),
                                    raw: entry.to_vec(),
                                }
                            }
                            _ => invalid(),
                        },
                        4 => match read_wire_inventory_location(&mut rd) {
                            Some(dst_loc) => {
                                let use_stack_max = rd.read_bool().unwrap_or(false);
                                let dst_oid = match &dst_loc {
                                    WireInventoryLocation::Attachment { parent_oid, .. }
                                    | WireInventoryLocation::Cargo { parent_oid, .. }
                                    | WireInventoryLocation::ProxyCargo { parent_oid, .. }
                                    | WireInventoryLocation::Hands { parent_oid, .. }
                                    | WireInventoryLocation::Vehicle { parent_oid, .. } => *parent_oid,
                                    _ => 0,
                                };
                                DecodedUdt::RetailItemManipulation {
                                    kind,
                                    item_oid,
                                    dst_oid,
                                    use_stack_max,
                                    slot_id: -1,
                                    cargo: None,
                                    dst_loc: Some(dst_loc),
                                    raw: entry.to_vec(),
                                }
                            }
                            None => invalid(),
                        },
                        _ => DecodedUdt::ItemManipulation { kind, item_oid },
                    }
                }
            }
        }
        INPUT_UDT_INVENTORY if rd.read_int().is_ok() => DecodedUdt::Inventory {
            raw: entry.to_vec(),
        },
        INPUT_UDT_ADVANCED_PLACEMENT if rd.is_empty() => DecodedUdt::AdvancedPlacement,
        INPUT_UDT_WEAPON_REMOTE_EVENT => {
            let (Ok(packed_type), Ok(player_oid), Ok(mag_oid)) =
                (rd.read_int(), rd.read_network_id(), rd.read_network_id())
            else {
                return invalid();
            };
            let event_id = (packed_type >> 16) & 0xFFFF;
            let anim_event = packed_type & 0xFFFF;
            DecodedUdt::WeaponRemoteEvent {
                packed_type,
                event_id,
                anim_event,
                player_oid,
                mag_oid,
                raw: entry.to_vec(),
            }
        }
        INPUT_UDT_USER_MUTE_XBOX => match (rd.read_string(), rd.read_bool()) {
            (Ok(uid), Ok(mute)) if !uid.is_empty() && rd.is_empty() => {
                DecodedUdt::UserMuteXbox { uid, mute }
            }
            _ => DecodedUdt::Unknown {
                udt_type,
                raw_hex_prefix: hex_prefix(entry, 32),
            },
        },
        INPUT_UDT_HAND_REMOTE_EVENT if !rd.is_empty() => DecodedUdt::HandRemoteEvent {
            raw: entry.to_vec(),
        },
        INPUT_UDT_WEAPON_LIFT_EVENT => match (rd.read_bool(), rd.read_float()) {
            (Ok(lifted), Ok(obstruct)) if obstruct.is_finite() && rd.is_empty() => {
                DecodedUdt::WeaponLift { lifted, obstruct }
            }
            _ => invalid(),
        },
        INPUT_UDT_RESET_ADS if rd.is_empty() => DecodedUdt::ResetAds,
        INPUT_UDT_GESTURE => match parse_gesture_params(entry) {
            Some(g) => DecodedUdt::Gesture {
                gesture_id: g.gesture_id,
            },
            None => invalid(),
        },
        INPUT_UDT_INVENTORY_CHECK => {
            let Some(count) = rd.read_int().ok().and_then(|n| usize::try_from(n).ok()) else {
                return invalid();
            };
            if count > rd.remaining()
                || !(0..count).all(|_| read_wire_inventory_location(&mut rd).is_some())
                || !rd.is_empty()
            {
                return invalid();
            }
            DecodedUdt::InventoryCheck {
                raw: entry.to_vec(),
            }
        }
        INPUT_UDT_UNDERGROUND_SYNC if rd.read_int().is_ok() && rd.is_empty() => {
            DecodedUdt::UndergroundSync {
                raw: entry.to_vec(),
            }
        }
        other => DecodedUdt::Unknown {
            udt_type: other,
            raw_hex_prefix: hex_prefix(entry, 32),
        },
    }
}

#[inline]
pub(super) fn contains_ascii_icase(haystack: &str, needle_lower: &[u8]) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if h.len() < n {
        return false;
    }
    let first = needle_lower[0];
    let mut i = 0;
    let limit = h.len() - n;
    while i <= limit {
        if h[i].to_ascii_lowercase() == first {
            let mut j = 1;
            while j < n && h[i + j].to_ascii_lowercase() == needle_lower[j] {
                j += 1;
            }
            if j == n {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline]
pub(super) fn starts_with_ascii_icase(haystack: &str, prefix_lower: &[u8]) -> bool {
    let h = haystack.as_bytes();
    h.len() >= prefix_lower.len()
        && h[..prefix_lower.len()].eq_ignore_ascii_case(prefix_lower)
}

/// Infer consumable effect from an item classname or action category.
pub(super) fn consumable_from_classname(classname: &str) -> Option<ConsumableEffect> {
    let s = classname.trim();
    if contains_ascii_icase(s, b"seed") || opened_food_classname(classname).is_some() {
        return None;
    }
    if contains_ascii_icase(s, b"bandage")
        || s.eq_ignore_ascii_case("rag")
        || starts_with_ascii_icase(s, b"rag_")
        || contains_ascii_icase(s, b"sewing")
    {
        return Some(ConsumableEffect::medical_bandage());
    }
    if s.eq_ignore_ascii_case("pot")
        || s.eq_ignore_ascii_case("waterbottle")
        || s.eq_ignore_ascii_case("canteen")
        || s.eq_ignore_ascii_case("vodka")
        || s.eq_ignore_ascii_case("ayran")
        || s.eq_ignore_ascii_case("winebottle")
        || starts_with_ascii_icase(s, b"sodacan_")
        || starts_with_ascii_icase(s, b"lassi_")
        || starts_with_ascii_icase(s, b"smallglassbottle_")
    {
        return Some(ConsumableEffect::water_canteen());
    }
    if s.eq_ignore_ascii_case("achar") {
        // Retail `gear_nasdara.pbo` `class Achar`: 300g, energy=200/100g, water=50/100g.
        return Some(ConsumableEffect::Eat {
            energy: 600.0,
            water: 150.0,
            blood: 0.0,
        });
    }
    if contains_ascii_icase(s, b"apple")
        || contains_ascii_icase(s, b"pear")
        || contains_ascii_icase(s, b"plum")
        || contains_ascii_icase(s, b"tomato")
        || contains_ascii_icase(s, b"zucchini")
        || contains_ascii_icase(s, b"pepper")
        || contains_ascii_icase(s, b"potato")
        || contains_ascii_icase(s, b"mushroom")
        || contains_ascii_icase(s, b"berries")
    {
        return Some(ConsumableEffect::Eat {
            energy: 180.0,
            water: 120.0,
            blood: 10.0,
        });
    }
    if contains_ascii_icase(s, b"meat")
        || s.eq_ignore_ascii_case("pumpkin")
        || s.eq_ignore_ascii_case("slicedpumpkin")
        || s.eq_ignore_ascii_case("lard")
        || s.eq_ignore_ascii_case("honey")
        || s.eq_ignore_ascii_case("marmalade")
        || s.eq_ignore_ascii_case("crackers")
        || s.eq_ignore_ascii_case("spicycrackers")
        || s.eq_ignore_ascii_case("saltymix")
        || s.eq_ignore_ascii_case("chips")
        || s.eq_ignore_ascii_case("saltysticks")
        || s.eq_ignore_ascii_case("figs")
        || s.eq_ignore_ascii_case("lizardmeat")
        || s.eq_ignore_ascii_case("dogsteakmeat")
        || s.eq_ignore_ascii_case("roundgoby")
        || s.eq_ignore_ascii_case("guts")
        || s.eq_ignore_ascii_case("smallguts")
        || starts_with_ascii_icase(s, b"zagorky")
        || contains_ascii_icase(s, b"can_opened")
        || contains_ascii_icase(s, b"bacon")
        || contains_ascii_icase(s, b"beans")
        || contains_ascii_icase(s, b"peaches")
        || contains_ascii_icase(s, b"tuna")
        || contains_ascii_icase(s, b"sardines")
        || contains_ascii_icase(s, b"cereal")
        || contains_ascii_icase(s, b"rice")
        || contains_ascii_icase(s, b"steak")
        || contains_ascii_icase(s, b"fillet")
        || contains_ascii_icase(s, b"powderedmilk")
        || contains_ascii_icase(s, b"snack")
        || contains_ascii_icase(s, b"brisket")
        || contains_ascii_icase(s, b"pate")
        || contains_ascii_icase(s, b"pajka")
        || contains_ascii_icase(s, b"lunchmeat")
        || contains_ascii_icase(s, b"pork")
        || contains_ascii_icase(s, b"crab")
        || contains_ascii_icase(s, b"halva")
        || contains_ascii_icase(s, b"sarma")
        || contains_ascii_icase(s, b"dogfood")
        || contains_ascii_icase(s, b"catfood")
        || contains_ascii_icase(s, b"unknownfood")
    {
        return Some(ConsumableEffect::canned_food());
    }
    None
}

/// Map an unopened canned food classname (e.g. `BrisketSpread`, `BakedBeansCan`) to its retail `_Opened` subclass.
pub(super) fn opened_food_classname(classname: &str) -> Option<&'static str> {
    match classname.len() {
        4 if classname.eq_ignore_ascii_case("pate") => Some("Pate_Opened"),
        5 if classname.eq_ignore_ascii_case("pajka") => Some("Pajka_Opened"),
        7 if classname.eq_ignore_ascii_case("tunacan") => Some("TunaCan_Opened"),
        7 if classname.eq_ignore_ascii_case("porkcan") => Some("PorkCan_Opened"),
        7 if classname.eq_ignore_ascii_case("crabcan") => Some("CrabCan_Opened"),
        8 if classname.eq_ignore_ascii_case("halvacan") => Some("HalvaCan_Opened"),
        8 if classname.eq_ignore_ascii_case("sarmacan") => Some("SarmaCan_Opened"),
        9 if classname.eq_ignore_ascii_case("lunchmeat") => Some("Lunchmeat_Opened"),
        10 if classname.eq_ignore_ascii_case("peachescan") => Some("PeachesCan_Opened"),
        10 if classname.eq_ignore_ascii_case("dogfoodcan") => Some("DogFoodCan_Opened"),
        10 if classname.eq_ignore_ascii_case("catfoodcan") => Some("CatFoodCan_Opened"),
        11 if classname.eq_ignore_ascii_case("sardinescan") => Some("SardinesCan_Opened"),
        12 if classname.eq_ignore_ascii_case("spaghettican") => Some("SpaghettiCan_Opened"),
        13 if classname.eq_ignore_ascii_case("bakedbeanscan") => Some("BakedBeansCan_Opened"),
        13 if classname.eq_ignore_ascii_case("brisketspread") => Some("BrisketSpread_Opened"),
        14 if classname.eq_ignore_ascii_case("unknownfoodcan") => Some("UnknownFoodCan_Opened"),
        16 if classname.eq_ignore_ascii_case("tacticalbaconcan") => Some("TacticalBaconCan_Opened"),
        _ => None,
    }
}

pub(super) fn encode_ack_accept(ack_id: i32) -> Vec<u8> {
    let mut pw = ParamsWriter::with_capacity(5);
    pw.write_int(ack_id);
    pw.into_bytes()
}

/// Retail `DayZPlayerSyncJunctures::SendActionInterrupt` (`DayZPlayerSyncJunctures.c:265-269`)
/// writes an empty `ScriptJunctureData` payload (`params: Vec::new()`), never `[0x00]`.
#[allow(dead_code)]
pub(super) fn encode_action_interrupt() -> Vec<u8> {
    Vec::new()
}

/// Retail `EmoteManager::OnInputUserDataProcess` -> `SJ_GESTURE_REQUEST(16)` (`EmoteManager.c`):
/// 4 parameters `(gesture_id: i32, cancel_id: i32, forced: i32, guaranteed: bool)`.
#[allow(dead_code)]
pub(super) fn encode_gesture_request(
    gesture_id: i32,
    cancel_id: i32,
    forced: i32,
    guaranteed: bool,
) -> Vec<u8> {
    let mut pw = ParamsWriter::with_capacity(16);
    pw.write_int(gesture_id);
    pw.write_int(cancel_id);
    pw.write_int(forced);
    pw.write_bool(guaranteed);
    pw.into_bytes()
}

/// Effective resolved action kind after combining `ActionConstructor` table + structural heuristics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum ResolvedActionKind {
    Field,
    Treatment,
    StaticOrDynamicDoor { want_open: Option<bool> },
    EnterLadder,
    ExitLadder,
    Consumable(ConsumableEffect),
    BandageTarget,
    ForceFeedTarget(ConsumableEffect),
    EatSnow,
    WashHands,
    DrinkWaterSource,
    TakeOrMoveItem { to_hands: bool },
    DropOrSwapItem { is_swap: bool },
    PlaceFireplace,
    IgniteFireplace,
    ExtinguishFireplace,
    CookOnStick,
    Craft { recipe_id: Option<i32> },
    BuildOrDismantle { is_dismantle: bool },
    RepairItem,
    FirearmAction,
    LoadMagazine,
    EmptyMagazine,
    UnpackBox,
    CombatTrapAction,
    Splint,
    Restrain,
    Unrestrain,
    GiveBloodOrSaline,
    CheckPulse,
    ComboLock { is_next_dial: bool, on_target: bool },
    VehicleGetIn,
    VehicleGetOut,
    VehicleSwitchSeat,
    VehicleStartEngine,
    VehicleStopEngine,
    VehicleFillFluid { action_id: i32 },
    VehicleDoor { want_open: bool, outside: bool },
    VehicleLights,
    VehicleHorn { long_horn: bool },
    VehiclePush { is_boat: bool },
    VehicleRepair { action_id: i32 },
    OpenItem,
    ToggleBarrel { want_open: bool, is_holes: bool },
    ToggleEnergyItem { turn_on: bool },
    GroundTransmitter { action_id: i32 },
    ArmExplosive,
    DisarmExplosive,
    NoOpAccepted,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ActiveContinuousAction {
    pub action_id: i32,
    pub kind: ResolvedActionKind,
    pub main_item_oid: Option<u64>,
    pub target_oid: Option<u64>,
    pub recipe_id: Option<i32>,
    pub part_type: Option<String>,
    pub cursor_hit_pos: Option<[f32; 3]>,
    pub component_idx: Option<i32>,
    pub started_ms: u64,
    pub duration_ms: u64,
    pub last_tick_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) enum PlayerActionState {
    #[default]
    Idle,
    Active(ActiveContinuousAction),
}

impl PlayerActionState {
    pub fn resolve_start(
        &mut self,
        payload: &StandardActionStartPayload,
        main_item_classname: Option<&str>,
        target_classname: Option<&str>,
        now_ms: u64,
    ) -> ResolvedActionKind {
        let meta = lookup_action_meta(payload.action_id);
        let category = meta.map(|m| m.category);

        let target_oid = payload.target_oid.unwrap_or(0);
        let static_target = is_static_wrp_bit63(target_oid);

        let fire_target = target_classname.is_some_and(|c| {
            c.eq_ignore_ascii_case("Fireplace") || c.eq_ignore_ascii_case("FireplaceIndoor") || c.eq_ignore_ascii_case("OvenIndoor") || starts_with_ascii_icase(c, b"barrelholes_")
        });
        let is_combat_trap_name = |c: &str| -> bool {
            let low = c.trim().to_ascii_lowercase();
            if low.contains("snare") || low.contains("fish") {
                return false;
            }
            low.contains("beartrap")
                || low.contains("landmine")
                || low.contains("tripwire")
        };
        let is_combat_explosive_name = |c: &str| -> bool {
            let low = c.trim().to_ascii_lowercase();
            low.contains("claymore")
                || low == "plastic_explosive"
                || low == "improvisedexplosive"
        };
        let is_combat_deploy_item = main_item_classname
            .is_some_and(|c| is_combat_trap_name(c) || is_combat_explosive_name(c));
        let is_combat_trap_target = target_classname.is_some_and(is_combat_trap_name);
        let is_tripwire_or_explosive_target = target_classname.is_some_and(|c| {
            let low = c.trim().to_ascii_lowercase();
            low.contains("tripwire") || is_combat_explosive_name(c)
        });
        let kind = match category {
            _ if matches!(payload.action_id, 41 | 42 | 58 | 60 | 61 | 235) => {
                ResolvedActionKind::CombatTrapAction
            }
            _ if matches!(payload.action_id, 79 | 80 | 81) && is_combat_deploy_item => {
                ResolvedActionKind::CombatTrapAction
            }
            _ if payload.action_id == 193 && is_combat_trap_target => {
                ResolvedActionKind::CombatTrapAction
            }
            _ if matches!(payload.action_id, 24 | 25 | 26 | 326) && is_tripwire_or_explosive_target => {
                ResolvedActionKind::CombatTrapAction
            }
            _ if payload.action_id == 152 => ResolvedActionKind::LoadMagazine,
            _ if payload.action_id == 314 => {
                if main_item_classname.is_some_and(|c| {
                    let l = c.trim().to_ascii_lowercase();
                    l.starts_with("mag_") || l.starts_with("clip_")
                }) {
                    ResolvedActionKind::LoadMagazine
                } else {
                    ResolvedActionKind::FirearmAction
                }
            }
            _ if payload.action_id == 153 => ResolvedActionKind::EmptyMagazine,
            _ if payload.action_id == 172 => ResolvedActionKind::UnpackBox,
            Some(ActionCategory::GenericSingleUse)
                if fire_target && matches!(payload.action_id, 24 | 25 | 35) =>
            {
                ResolvedActionKind::PlaceFireplace
            }
            Some(ActionCategory::GenericContinuous)
                if fire_target && matches!(payload.action_id, 133 | 134) =>
            {
                ResolvedActionKind::IgniteFireplace
            }
            Some(ActionCategory::Field) => ResolvedActionKind::Field,
            Some(ActionCategory::Treatment) => ResolvedActionKind::Treatment,
            Some(ActionCategory::OpenDoor | ActionCategory::OpenFence) => {
                ResolvedActionKind::StaticOrDynamicDoor {
                    want_open: Some(true),
                }
            }
            Some(ActionCategory::CloseDoor | ActionCategory::CloseFence) => {
                ResolvedActionKind::StaticOrDynamicDoor {
                    want_open: Some(false),
                }
            }
            Some(ActionCategory::LockedDoor) => ResolvedActionKind::NoOpAccepted,
            Some(ActionCategory::EnterLadder) => ResolvedActionKind::EnterLadder,
            Some(ActionCategory::ExitLadder) => ResolvedActionKind::ExitLadder,
            Some(ActionCategory::DrinkWell | ActionCategory::DrinkPond) => {
                ResolvedActionKind::DrinkWaterSource
            }
            Some(ActionCategory::WashHands) => ResolvedActionKind::WashHands,
            Some(ActionCategory::EatSnow) => ResolvedActionKind::EatSnow,
            Some(ActionCategory::BandageSelf) => {
                ResolvedActionKind::Consumable(ConsumableEffect::medical_bandage())
            }
            Some(ActionCategory::BandageTarget) => ResolvedActionKind::BandageTarget,
            Some(ActionCategory::ForceFeedTarget | ActionCategory::Eat | ActionCategory::Drink) => {
                let effect = main_item_classname.and_then(consumable_from_classname);
                let force = category == Some(ActionCategory::ForceFeedTarget);
                let drink = category == Some(ActionCategory::Drink) || payload.action_id == 110;
                match effect {
                    Some(eff @ (ConsumableEffect::Eat { .. } | ConsumableEffect::Drink { .. }))
                        if matches!(payload.action_id, 2 | 3)
                            || matches!(eff, ConsumableEffect::Drink { .. }) == drink =>
                    {
                        if force {
                            ResolvedActionKind::ForceFeedTarget(eff)
                        } else {
                            ResolvedActionKind::Consumable(eff)
                        }
                    }
                    _ => ResolvedActionKind::NoOpAccepted,
                }
            }
            Some(ActionCategory::TakeItem) => {
                ResolvedActionKind::TakeOrMoveItem { to_hands: false }
            }
            Some(ActionCategory::TakeItemToHands) => {
                ResolvedActionKind::TakeOrMoveItem { to_hands: true }
            }
            Some(ActionCategory::DropItem) => ResolvedActionKind::DropOrSwapItem { is_swap: false },
            Some(ActionCategory::SwapItem) => ResolvedActionKind::DropOrSwapItem { is_swap: true },
            Some(ActionCategory::PlaceFireplace) => ResolvedActionKind::PlaceFireplace,
            Some(ActionCategory::IgniteFireplace) => ResolvedActionKind::IgniteFireplace,
            Some(ActionCategory::ExtinguishFireplace) => ResolvedActionKind::ExtinguishFireplace,
            Some(ActionCategory::CookOnStick) => ResolvedActionKind::CookOnStick,
            Some(ActionCategory::Craft) => ResolvedActionKind::Craft {
                recipe_id: payload.recipe_id,
            },
            Some(ActionCategory::BuildOrDismantle) => ResolvedActionKind::BuildOrDismantle {
                is_dismantle: matches!(payload.action_id, 156 | 157 | 183 | 185 | 201 | 258 | 290),
            },
            Some(ActionCategory::RepairItem) => ResolvedActionKind::RepairItem,
            Some(ActionCategory::FirearmAction) => ResolvedActionKind::FirearmAction,
            Some(ActionCategory::Splint) => ResolvedActionKind::Splint,
            Some(ActionCategory::Restrain) => ResolvedActionKind::Restrain,
            Some(ActionCategory::Unrestrain) => ResolvedActionKind::Unrestrain,
            Some(ActionCategory::GiveBloodOrSaline) => ResolvedActionKind::GiveBloodOrSaline,
            Some(ActionCategory::CheckPulse) => ResolvedActionKind::CheckPulse,
            Some(ActionCategory::ComboLockDial) => ResolvedActionKind::ComboLock {
                is_next_dial: matches!(payload.action_id, 38 | 284),
                on_target: matches!(payload.action_id, 39 | 203 | 284),
            },
            Some(ActionCategory::VehicleGetIn) => ResolvedActionKind::VehicleGetIn,
            Some(ActionCategory::VehicleGetOut) => ResolvedActionKind::VehicleGetOut,
            Some(ActionCategory::VehicleSwitchSeat) => ResolvedActionKind::VehicleSwitchSeat,
            Some(ActionCategory::VehicleStartEngine) => ResolvedActionKind::VehicleStartEngine,
            Some(ActionCategory::VehicleStopEngine) => ResolvedActionKind::VehicleStopEngine,
            Some(ActionCategory::VehicleFillFluid) => ResolvedActionKind::VehicleFillFluid {
                action_id: payload.action_id,
            },
            Some(ActionCategory::VehicleDoor) => ResolvedActionKind::VehicleDoor {
                want_open: matches!(payload.action_id, 273 | 275),
                outside: matches!(payload.action_id, 275 | 276),
            },
            Some(ActionCategory::VehicleLights) => ResolvedActionKind::VehicleLights,
            Some(ActionCategory::VehicleHorn) => ResolvedActionKind::VehicleHorn {
                long_horn: matches!(payload.action_id, 305 | 307),
            },
            Some(ActionCategory::VehiclePush) => ResolvedActionKind::VehiclePush {
                is_boat: payload.action_id == 309,
            },
            Some(ActionCategory::VehicleRepair) => ResolvedActionKind::VehicleRepair {
                action_id: payload.action_id,
            },
            Some(ActionCategory::OpenItem) => ResolvedActionKind::OpenItem,
            Some(ActionCategory::GenericInteract)
                if matches!(payload.action_id, 254..=256) =>
            {
                ResolvedActionKind::GroundTransmitter {
                    action_id: payload.action_id,
                }
            }
            Some(ActionCategory::GenericInteract)
                if matches!(payload.action_id, 259 | 260 | 261 | 262) =>
            {
                ResolvedActionKind::ToggleBarrel {
                    want_open: matches!(payload.action_id, 259 | 261),
                    is_holes: matches!(payload.action_id, 261 | 262),
                }
            }
            Some(ActionCategory::TurnOnInHands) => {
                ResolvedActionKind::ToggleEnergyItem { turn_on: true }
            }
            Some(ActionCategory::TurnOffInHands) => {
                ResolvedActionKind::ToggleEnergyItem { turn_on: false }
            }
            Some(ActionCategory::UnpinOrArmExplosive) => ResolvedActionKind::ArmExplosive,
            Some(ActionCategory::PinExplosive) => ResolvedActionKind::DisarmExplosive,
            // Only unknown indices may need the legacy WRP door fallback.
            // A known action on a static target keeps its declared meaning.
            None if static_target && payload.component_idx.is_some_and(|c| c >= 0) => {
                ResolvedActionKind::StaticOrDynamicDoor { want_open: None }
            }
            _ => ResolvedActionKind::NoOpAccepted,
        };

        let dur = meta.map_or(0, |m| m.default_duration_ms);
        if dur > 0
            && matches!(
                kind,
                ResolvedActionKind::Field
                    | ResolvedActionKind::Treatment
                    | ResolvedActionKind::Consumable(_)
                    | ResolvedActionKind::EnterLadder
                    | ResolvedActionKind::BandageTarget
                    | ResolvedActionKind::ForceFeedTarget(_)
                    | ResolvedActionKind::EatSnow
                    | ResolvedActionKind::WashHands
                    | ResolvedActionKind::DrinkWaterSource
                    | ResolvedActionKind::Craft { .. }
                    | ResolvedActionKind::IgniteFireplace
                    | ResolvedActionKind::ExtinguishFireplace
                    | ResolvedActionKind::CookOnStick
                    | ResolvedActionKind::BuildOrDismantle { .. }
                    | ResolvedActionKind::RepairItem
                    | ResolvedActionKind::LoadMagazine
                    | ResolvedActionKind::EmptyMagazine
                    | ResolvedActionKind::UnpackBox
                    | ResolvedActionKind::CombatTrapAction
                    | ResolvedActionKind::Splint
                    | ResolvedActionKind::Restrain
                    | ResolvedActionKind::Unrestrain
                    | ResolvedActionKind::GiveBloodOrSaline
                    | ResolvedActionKind::ArmExplosive
                    | ResolvedActionKind::VehicleStartEngine
                    | ResolvedActionKind::VehicleFillFluid { .. }
                    | ResolvedActionKind::VehicleRepair { .. }
                    | ResolvedActionKind::ComboLock {
                        is_next_dial: false,
                        ..
                    }
            )
        {
            *self = PlayerActionState::Active(ActiveContinuousAction {
                action_id: payload.action_id,
                kind,
                main_item_oid: payload.main_item_oid,
                target_oid: payload.target_oid,
                recipe_id: payload.recipe_id,
                part_type: payload.part_type.clone(),
                cursor_hit_pos: payload.cursor_hit_pos,
                component_idx: payload.component_idx,
                started_ms: now_ms,
                duration_ms: dur,
                last_tick_ms: now_ms,
            });
        } else {
            *self = PlayerActionState::Idle;
        }
        kind
    }

    /// Consume elapsed simulation time once, bounded by the action deadline.
    /// An interrupted or completed action cannot apply a second completion.
    pub fn advance(&mut self, now_ms: u64) -> Option<(ActiveContinuousAction, f32, bool)> {
        let Self::Active(active) = self else {
            return None;
        };
        let end_ms = active.started_ms.saturating_add(active.duration_ms);
        let finished = now_ms >= end_ms;
        let dt_ms = now_ms.min(end_ms).saturating_sub(active.last_tick_ms);
        if dt_ms < 200 && !finished {
            return None;
        }
        active.last_tick_ms = now_ms;
        let snapshot = active.clone();
        if finished {
            *self = Self::Idle;
        }
        Some((snapshot, dt_ms as f32 / 1000.0, finished))
    }

    pub fn end_or_interrupt(&mut self) -> Option<ResolvedActionKind> {
        match std::mem::take(self) {
            PlayerActionState::Idle => None,
            PlayerActionState::Active(active) => Some(active.kind),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_udts_do_not_infer_commands_from_missing_fields() {
        for bytes in [
            &[2, 0xd2][..],
            &[3, 1],
            &[4, 1],
            &[5],
            &[6],
            &[7, 1],
            &[8],
            &[9, 0],
            &[10],
            &[11],
            &[12],
            &[13, 0xc3],
            &[14, 1],
            &[15, 61],
            &[16, 2, 0],
            &[17],
        ] {
            assert!(
                matches!(decode_udt(bytes), DecodedUdt::Unknown { .. }),
                "{bytes:?}"
            );
        }
        assert!(matches!(
            decode_udt(&[16, 1, 0]),
            DecodedUdt::InventoryCheck { .. }
        ));
        assert!(matches!(
            decode_udt(&[17, 1]),
            DecodedUdt::UndergroundSync { .. }
        ));
        let mut item = ParamsWriter::new();
        item.write_int(7);
        item.write_int(3);
        item.write_network_id(42);
        assert!(matches!(
            decode_udt(&item.into_bytes()),
            DecodedUdt::ItemManipulation {
                kind: 3,
                item_oid: 42
            }
        ));
        let mut pair = ParamsWriter::new();
        pair.write_int(7);
        pair.write_network_id(3);
        pair.write_network_id(42);
        assert!(matches!(
            decode_udt(&pair.into_bytes()),
            DecodedUdt::LegacyStack {
                src_oid: 3,
                dst_oid: 42,
                ..
            }
        ));
    }

    #[test]
    fn retail_table_matches_dayz_130_indices() {
        assert_eq!(ACTION_CONSTRUCTOR_TABLE.len(), 338);
        assert_eq!(lookup_action_meta(0).unwrap().name, "ActionOpen");
        assert_eq!(lookup_action_meta(263).unwrap().name, "ActionOpenDoors");
        assert_eq!(lookup_action_meta(264).unwrap().name, "ActionCloseDoors");
        assert_eq!(lookup_action_meta(283).unwrap().name, "ActionCloseFence");
        assert_eq!(lookup_action_meta(266).unwrap().name, "ActionEnterLadder");
        assert_eq!(lookup_action_meta(163).unwrap().name, "ActionEat");
        assert_eq!(lookup_action_meta(118).unwrap().name, "ActionBandageSelf");
        assert_eq!(
            lookup_action_meta(337).unwrap().name,
            "ActionConstructionPartInfoContinuous"
        );
    }

    #[test]
    fn decodes_msgpack_door_open_with_unsigned_fixint_and_bit63_oid() {
        let building_oid = (1u64 << 63) | 0x0001_0002_0003u64;
        let mut pw = ParamsWriter::new();
        pw.write_uint(INPUT_UDT_STANDARD_ACTION_START as u32); // 0x81 unsigned fixint
        pw.write_uint(263); // ActionOpenDoors (retail ActionConstructor index 263)
        pw.write_network_id(building_oid);
        pw.write_network_id(0);
        pw.write_int(4);
        pw.write_vec3([1200.5, 10.2, 3400.1]).unwrap();
        pw.write_int(7);
        let bytes = pw.into_bytes();

        let DecodedUdt::StandardActionStart(parsed) = decode_udt(&bytes) else {
            panic!("expected StandardActionStart");
        };
        assert_eq!(parsed.action_id, 263);
        assert_eq!(parsed.target_oid, Some(building_oid));
        assert_eq!(parsed.component_idx, Some(4));
        assert_eq!(parsed.ack_id, Some(7));

        let mut state = PlayerActionState::Idle;
        let kind = state.resolve_start(&parsed, None, None, 100);
        assert_eq!(
            kind,
            ResolvedActionKind::StaticOrDynamicDoor {
                want_open: Some(true)
            }
        );
    }

    #[test]
    fn decodes_consumable_and_melee_target_udts() {
        let mut pw = ParamsWriter::new();
        pw.write_int(INPUT_UDT_MELEE_TARGET);
        pw.write_network_id(0xDEAD_BEEF);
        pw.write_vec3([6500.25, 12.5, 2500.75]).unwrap();
        pw.write_int(2);
        pw.write_int(1);
        let bytes = pw.into_bytes();
        let DecodedUdt::MeleeTarget {
            target_oid,
            component_idx,
            hit_pos,
            hit_zone_idx,
            finisher_type,
            ..
        } = decode_udt(&bytes)
        else {
            panic!("expected MeleeTarget");
        };
        assert_eq!(target_oid, 0xDEAD_BEEF);
        assert_eq!(component_idx, 2);
        assert_eq!(hit_zone_idx, 2);
        assert_eq!(finisher_type, 1);
        let pos = hit_pos.expect("hit_pos");
        assert!((pos[0] - 6500.25).abs() < 1e-3);
        assert!((pos[1] - 12.5).abs() < 1e-3);
        assert!((pos[2] - 2500.75).abs() < 1e-3);

        let parsed = parse_melee_target_params(&bytes).expect("MeleeTargetPayload");
        assert_eq!(parsed.target_oid, 0xDEAD_BEEF);
        assert_eq!(parsed.hit_zone_idx, 2);
        assert_eq!(parsed.finisher_type, 1);
    }

    #[test]
    fn decodes_captured_task_7247_door_well_and_apple_actions() {
        // Line 45: ActionOpenDoors(263) with 0x83 0xDA Vec3 + ack=2
        let open_door = [
            0x01u8, 0xd1, 0x07, 0x01, 0xd3, 0xd3, 0x9e, 0x81, 0x67, 0x00, 0xf0, 0x04, 0x80, 0x00,
            0x23, 0x83, 0xda, 0x07, 0xe4, 0xf3, 0x42, 0x46, 0xca, 0x3e, 0x10, 0x41, 0xe9, 0x87,
            0x14, 0x46, 0x02,
        ];
        let DecodedUdt::StandardActionStart(door) = decode_udt(&open_door) else {
            panic!("expected StandardActionStart");
        };
        assert_eq!(door.action_id, 263);
        assert_eq!(door.main_item_oid, None);
        assert_eq!(door.target_oid, Some(0x8004_f000_6781_9ed3));
        assert_eq!(door.target_parent_oid, Some(0));
        assert_eq!(door.component_idx, Some(0x23));
        assert_eq!(door.ack_id, Some(2));
        assert!(door.cursor_hit_pos.is_some());

        // Line 51: ActionDrinkWellContinuous(168) with main_item=0, well oid, comp=1, Vec3, ack=5
        let drink_well = [
            0x01u8, 0xd1, 0xa8, 0x00, 0x00, 0xd3, 0xa7, 0x4f, 0x80, 0x67, 0x00, 0xf8, 0x04, 0x80,
            0x00, 0x01, 0x83, 0xda, 0x07, 0x47, 0x6b, 0x42, 0x46, 0xff, 0x95, 0xdf, 0x40, 0xca,
            0x6b, 0x15, 0x46, 0x05,
        ];
        let DecodedUdt::StandardActionStart(well) = decode_udt(&drink_well) else {
            panic!("expected StandardActionStart");
        };
        assert_eq!(well.action_id, 168);
        assert_eq!(well.main_item_oid, Some(0));
        assert_eq!(well.target_oid, Some(0x8004_f800_6780_4fa7));
        assert_eq!(well.component_idx, Some(1));
        assert_eq!(well.ack_id, Some(5));
        assert!(well.cursor_hit_pos.is_some());

        // Line 52: ActionWashHeadWell(178)
        let wash_head = [
            0x01u8, 0xd1, 0xb2, 0x00, 0x00, 0xd3, 0xa7, 0x4f, 0x80, 0x67, 0x00, 0xf8, 0x04, 0x80,
            0x00, 0x01, 0x83, 0xda, 0x07, 0x4a, 0x6b, 0x42, 0x46, 0x57, 0x88, 0xdc, 0x40, 0xca,
            0x6b, 0x15, 0x46, 0x06,
        ];
        let DecodedUdt::StandardActionStart(wash) = decode_udt(&wash_head) else {
            panic!("expected StandardActionStart");
        };
        assert_eq!(wash.action_id, 178);
        assert_eq!(wash.target_oid, Some(0x8004_f800_6780_4fa7));
        assert_eq!(wash.component_idx, Some(1));
        assert_eq!(wash.ack_id, Some(6));

        // Line 56: ActionEatFruit(115) with Apple main_item_oid=0x1f7c, ack=8
        let eat_apple = [0x01u8, 0x73, 0xd1, 0x7c, 0x1f, 0x08];
        let DecodedUdt::StandardActionStart(eat) = decode_udt(&eat_apple) else {
            panic!("expected StandardActionStart");
        };
        assert_eq!(eat.action_id, 115);
        assert_eq!(eat.main_item_oid, Some(0x1f7c));
        assert_eq!(eat.target_oid, None);
        assert_eq!(eat.ack_id, Some(8));
    }

    #[test]
    fn decodes_end_request_command_id_gesture_4param_and_inventory_udt() {
        assert!(encode_action_interrupt().is_empty());

        let mut pw_end = ParamsWriter::new();
        pw_end.write_int(INPUT_UDT_STANDARD_ACTION_END_REQUEST);
        pw_end.write_int(CMD_ACTIONINT_INTERRUPT);
        assert_eq!(
            parse_action_end_request_command_id(&pw_end.into_bytes()),
            Some(CMD_ACTIONINT_INTERRUPT)
        );
        let mut pw_finish = ParamsWriter::new();
        pw_finish.write_int(INPUT_UDT_STANDARD_ACTION_END_REQUEST);
        pw_finish.write_int(CMD_ACTIONINT_FINISH);
        assert_eq!(
            parse_action_end_request_command_id(&pw_finish.into_bytes()),
            Some(CMD_ACTIONINT_FINISH)
        );
        let mut pw_end0 = ParamsWriter::new();
        pw_end0.write_int(INPUT_UDT_STANDARD_ACTION_END_REQUEST);
        pw_end0.write_int(CMD_ACTIONINT_END);
        assert_eq!(
            parse_action_end_request_command_id(&pw_end0.into_bytes()),
            Some(CMD_ACTIONINT_END)
        );

        let mut pw_gest = ParamsWriter::new();
        pw_gest.write_int(INPUT_UDT_GESTURE);
        pw_gest.write_int(61); // ID_EMOTE_SURRENDER
        pw_gest.write_int(0);
        pw_gest.write_bool(true);
        let g = parse_gesture_params(&pw_gest.into_bytes()).expect("gesture payload");
        assert_eq!(g.gesture_id, 61);
        assert_eq!(g.cancel_id, 0);
        assert_eq!(g.forced, 0);
        assert!(g.guaranteed);

        let sj_gest = encode_gesture_request(g.gesture_id, g.cancel_id, g.forced, g.guaranteed);
        let mut pr = ParamsReader::new(&sj_gest);
        assert_eq!(pr.read_int().unwrap(), 61);
        assert_eq!(pr.read_int().unwrap(), 0);
        assert_eq!(pr.read_int().unwrap(), 0);
        assert!(pr.read_bool().unwrap());
        assert!(pr.is_empty());

        // INPUT_UDT_INVENTORY(8) HAND_EVENT(2) TAKE(1) Apple(0x1f7c) from Ground -> Hands(player=0x100)
        let mut pw_inv = ParamsWriter::new();
        pw_inv.write_int(INPUT_UDT_INVENTORY);
        pw_inv.write_int(2); // HAND_EVENT
        pw_inv.write_int(1); // HandEventID.TAKE
        pw_inv.write_network_id(0x100); // player
        pw_inv.write_bool(true); // src present
        pw_inv.write_int(1); // GROUND
        pw_inv.write_network_id(0x1f7c);
        pw_inv.write_vec3([12000.0, 6.0, 3500.0]).unwrap();
        pw_inv.write_float(0.0).unwrap();
        pw_inv.write_float(0.0).unwrap();
        pw_inv.write_float(0.0).unwrap();
        pw_inv.write_float(1.0).unwrap();
        pw_inv.write_int(0); // anim_id
        let inv = parse_inventory_udt(&pw_inv.into_bytes()).expect("inventory payload");
        let primary = inv.primary.expect("primary move");
        assert_eq!(primary.item_oid, 0x1f7c);
        assert_eq!(
            primary.dst,
            WireInventoryLocation::Hands {
                parent_oid: 0x100,
                item_oid: 0x1f7c
            }
        );
    }

    #[test]
    fn decodes_weapon_action_remote_lift_reset_craft_and_build_udts() {
        // INPUT_UDT_WEAPON_ACTION(6): swap magazine 0x3344 with InventoryLocation
        let mut pw_wa = ParamsWriter::new();
        pw_wa.write_int(INPUT_UDT_WEAPON_ACTION);
        pw_wa.write_int(AT_WPN_SWAP_MAGAZINE);
        pw_wa.write_int(42); // ack_id
        pw_wa.write_network_id(0x3344);
        pw_wa.write_int(2); // InventoryLocationType::ATTACHMENT
        pw_wa.write_network_id(0x2200); // parent gun
        pw_wa.write_network_id(0x3344); // item
        pw_wa.write_int(0); // slot
        match decode_udt(&pw_wa.into_bytes()) {
            DecodedUdt::WeaponAction {
                action_id,
                ack_id,
                target_mag_oid,
                inv_loc,
            } => {
                assert_eq!(action_id, AT_WPN_SWAP_MAGAZINE);
                assert_eq!(ack_id, 42);
                assert_eq!(target_mag_oid, Some(0x3344));
                assert!(matches!(
                    inv_loc,
                    Some(WireInventoryLocation::Attachment {
                        parent_oid: 0x2200,
                        item_oid: 0x3344,
                        ..
                    })
                ));
            }
            other => panic!("expected WeaponAction, got {other:?}"),
        }

        // INPUT_UDT_WEAPON_REMOTE_EVENT(10)
        let mut pw_wre = ParamsWriter::new();
        pw_wre.write_int(INPUT_UDT_WEAPON_REMOTE_EVENT);
        pw_wre.write_int((4 << 16) | 12);
        pw_wre.write_network_id(0x100);
        pw_wre.write_network_id(0x3344);
        match decode_udt(&pw_wre.into_bytes()) {
            DecodedUdt::WeaponRemoteEvent {
                event_id,
                anim_event,
                player_oid,
                mag_oid,
                ..
            } => {
                assert_eq!(event_id, 4);
                assert_eq!(anim_event, 12);
                assert_eq!(player_oid, 0x100);
                assert_eq!(mag_oid, 0x3344);
            }
            other => panic!("expected WeaponRemoteEvent, got {other:?}"),
        }

        // INPUT_UDT_WEAPON_LIFT_EVENT(13), INPUT_UDT_ADVANCED_PLACEMENT(9),
        // INPUT_UDT_USER_MUTE_XBOX(11), & INPUT_UDT_RESET_ADS(14)
        let mut pw_lift = ParamsWriter::new();
        pw_lift.write_int(13);
        pw_lift.write_bool(true);
        let _ = pw_lift.write_float(0.25);
        assert!(matches!(
            decode_udt(&pw_lift.into_bytes()),
            DecodedUdt::WeaponLift { lifted: true, obstruct } if (obstruct - 0.25).abs() < 1e-4
        ));

        let mut pw_adv = ParamsWriter::new();
        pw_adv.write_int(9);
        assert!(matches!(
            decode_udt(&pw_adv.into_bytes()),
            DecodedUdt::AdvancedPlacement
        ));

        let mut pw_mute = ParamsWriter::new();
        pw_mute.write_int(11);
        pw_mute.write_string("xbox-uid-123");
        pw_mute.write_bool(true);
        assert!(matches!(
            decode_udt(&pw_mute.into_bytes()),
            DecodedUdt::UserMuteXbox { ref uid, mute: true } if uid == "xbox-uid-123"
        ));

        let mut pw_qb = ParamsWriter::new();
        pw_qb.write_int(4);
        pw_qb.write_network_id(0xABCD);
        pw_qb.write_int(2);
        pw_qb.write_bool(true);
        assert!(matches!(
            decode_udt(&pw_qb.into_bytes()),
            DecodedUdt::QuickbarShortcut { slot: 2, item_oid: 0xABCD, force: true }
        ));

        let mut pw_ads = ParamsWriter::new();
        pw_ads.write_int(14);
        assert!(matches!(
            decode_udt(&pw_ads.into_bytes()),
            DecodedUdt::ResetAds
        ));

        // ActionWorldCraft(64) appends m_RecipeID
        let craft_id = ACTION_CONSTRUCTOR_TABLE
            .iter()
            .position(|a| a.name == "ActionWorldCraft")
            .expect("ActionWorldCraft") as i32;
        let mut pw_craft = ParamsWriter::new();
        pw_craft.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw_craft.write_int(craft_id);
        pw_craft.write_network_id(0x5555); // main_item_oid
        pw_craft.write_network_id(0x4444); // target_oid
        pw_craft.write_network_id(0); // target_parent_oid
        pw_craft.write_int(0); // component_idx
        pw_craft.write_vec3([12000.0, 6.0, 3500.0]).unwrap(); // cursor_hit_pos
        pw_craft.write_int(14); // m_RecipeID (retail ActionManagerClient.c:697-708 order)
        pw_craft.write_int(77); // ack
        let DecodedUdt::StandardActionStart(craft_p) = decode_udt(&pw_craft.into_bytes()) else {
            panic!("expected StandardActionStart for craft");
        };
        assert_eq!(craft_p.recipe_id, Some(14));
        let mut st = PlayerActionState::Idle;
        assert_eq!(
            st.resolve_start(&craft_p, Some("Knife"), None, 1000),
            ResolvedActionKind::Craft {
                recipe_id: Some(14),
            }
        );

        // ActionBuildPart appends m_PartType
        let build_id = ACTION_CONSTRUCTOR_TABLE
            .iter()
            .position(|a| a.name == "ActionBuildPart")
            .expect("ActionBuildPart") as i32;
        let mut pw_build = ParamsWriter::new();
        pw_build.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw_build.write_int(build_id);
        pw_build.write_network_id(0x7777); // main_item_oid
        pw_build.write_network_id(0x6666); // target_oid
        pw_build.write_network_id(0); // target_parent_oid
        pw_build.write_int(0); // component_idx
        pw_build.write_vec3([12002.0, 6.0, 3502.0]).unwrap(); // cursor_hit_pos
        pw_build.write_int(88); // ack
        pw_build.write_string("wall_base_down");
        let DecodedUdt::StandardActionStart(build_p) = decode_udt(&pw_build.into_bytes()) else {
            panic!("expected StandardActionStart for build");
        };
        assert_eq!(build_p.part_type.as_deref(), Some("wall_base_down"));
        let mut st2 = PlayerActionState::Idle;
        assert_eq!(
            st2.resolve_start(&build_p, Some("Hammer"), None, 1000),
            ResolvedActionKind::BuildOrDismantle { is_dismantle: false }
        );
    }

    #[test]
    fn decodes_and_resolves_vehicle_actions() {
        let mut st = PlayerActionState::Idle;
        // ActionGetInTransport (268)
        let mut pw_in = ParamsWriter::new();
        pw_in.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw_in.write_int(268);
        pw_in.write_network_id(0x2000_0001);
        pw_in.write_network_id(0x2000_0001);
        pw_in.write_network_id(0);
        pw_in.write_int(0);
        pw_in.write_vec3([6500.0, 10.0, 2500.0]).unwrap();
        pw_in.write_int(11);
        let DecodedUdt::StandardActionStart(p_in) = decode_udt(&pw_in.into_bytes()) else {
            panic!("expected ActionGetInTransport");
        };
        assert_eq!(
            st.resolve_start(&p_in, None, Some("OffroadHatchback"), 100),
            ResolvedActionKind::VehicleGetIn
        );

        // ActionGetOutTransport (277) with trailing m_WasJumpingOutAnim bool
        let mut pw_out = ParamsWriter::new();
        pw_out.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw_out.write_int(277);
        pw_out.write_network_id(0x2000_0001);
        pw_out.write_int(12);
        pw_out.write_bool(false);
        let DecodedUdt::StandardActionStart(p_out) = decode_udt(&pw_out.into_bytes()) else {
            panic!("expected ActionGetOutTransport");
        };
        assert_eq!(
            st.resolve_start(&p_out, None, None, 200),
            ResolvedActionKind::VehicleGetOut
        );

        // ActionStartEngine (189)
        let mut pw_eng = ParamsWriter::new();
        pw_eng.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw_eng.write_int(189);
        pw_eng.write_int(13);
        let DecodedUdt::StandardActionStart(p_eng) = decode_udt(&pw_eng.into_bytes()) else {
            panic!("expected ActionStartEngine");
        };
        assert_eq!(
            st.resolve_start(&p_eng, None, None, 300),
            ResolvedActionKind::VehicleStartEngine
        );
        assert!(matches!(st, PlayerActionState::Active(_)));

        // ActionFillFuel (186) & ActionSwitchLights (303)
        assert_eq!(lookup_action_meta(186).unwrap().category, ActionCategory::VehicleFillFluid);
        assert_eq!(lookup_action_meta(303).unwrap().category, ActionCategory::VehicleLights);
        assert_eq!(lookup_action_meta(275).unwrap().category, ActionCategory::VehicleDoor);
        assert_eq!(lookup_action_meta(309).unwrap().category, ActionCategory::VehiclePush);
    }

    #[test]
    fn decodes_and_resolves_drink_pond_continuous_with_extra_cursor_vec3() {
        // Exact retail 1.30 wire capture from ActionDrinkPondContinuous(159) (`task-8753.log` line 64).
        let raw: [u8; 39] = [
            0x01, 0xd1, 0x9f, 0x00, 0x00, 0x00, 0x00, 0xff,
            0x83, 0xda, 0x07, 0xba, 0xcc, 0x41, 0x46, 0x5f,
            0x19, 0xc2, 0x40, 0xf4, 0x2d, 0x16, 0x46,
            0x83, 0xda, 0x07, 0xba, 0xcc, 0x41, 0x46, 0x5f,
            0x19, 0xc2, 0x40, 0xf4, 0x2d, 0x16, 0x46,
            0x0e,
        ];
        let DecodedUdt::StandardActionStart(p) = decode_udt(&raw) else {
            panic!("expected StandardActionStart for ActionDrinkPondContinuous(159)");
        };
        assert_eq!(p.action_id, 159);
        assert_eq!(p.target_oid, Some(0));
        assert_eq!(p.component_idx, Some(-1));
        assert_eq!(p.ack_id, Some(14));
        assert!(p.cursor_hit_pos.is_some());

        let mut st = PlayerActionState::Idle;
        assert_eq!(
            st.resolve_start(&p, None, None, 1000),
            ResolvedActionKind::DrinkWaterSource
        );
    }

    #[test]
    fn resolves_open_food_and_toggle_energy_actions() {
        let mut st = PlayerActionState::Idle;

        let open_payload = StandardActionStartPayload {
            action_id: 0,
            main_item_oid: Some(0x1111),
            target_oid: None,
            target_parent_oid: None,
            component_idx: None,
            ack_id: Some(1),
            cursor_hit_pos: None,
            recipe_id: None,
            part_type: None,
        };
        assert_eq!(
            st.resolve_start(&open_payload, Some("BrisketSpread"), None, 100),
            ResolvedActionKind::OpenItem
        );
        assert_eq!(
            opened_food_classname("BrisketSpread"),
            Some("BrisketSpread_Opened")
        );
        assert!(matches!(
            consumable_from_classname("BrisketSpread_Opened"),
            Some(ConsumableEffect::Eat { .. })
        ));
        assert!(matches!(
            consumable_from_classname("Pajka_Opened"),
            Some(ConsumableEffect::Eat { .. })
        ));

        let on_payload = StandardActionStartPayload {
            action_id: 11,
            main_item_oid: Some(0x2222),
            ..open_payload.clone()
        };
        assert_eq!(
            st.resolve_start(&on_payload, Some("Roadflare"), None, 200),
            ResolvedActionKind::ToggleEnergyItem { turn_on: true }
        );

        let off_payload = StandardActionStartPayload {
            action_id: 12,
            main_item_oid: Some(0x2222),
            ..open_payload
        };
        assert_eq!(
            st.resolve_start(&off_payload, Some("Flashlight"), None, 300),
            ResolvedActionKind::ToggleEnergyItem { turn_on: false }
        );
    }

    #[test]
    fn p1_wave1_actions_and_ladder_state() {
        let mut st = PlayerActionState::Idle;
        let base = |action_id: i32| StandardActionStartPayload {
            action_id,
            main_item_oid: Some(0x3333),
            target_oid: Some(0x4444),
            target_parent_oid: None,
            component_idx: None,
            ack_id: Some(7),
            cursor_hit_pos: None,
            recipe_id: None,
            part_type: None,
        };

        assert_eq!(st.resolve_start(&base(24), Some("Rag"), Some("Tent"), 0), ResolvedActionKind::NoOpAccepted);
        assert_eq!(st.resolve_start(&base(24), Some("Rag"), Some("Fireplace"), 0), ResolvedActionKind::PlaceFireplace);
        assert_eq!(st.resolve_start(&base(133), Some("Matchbox"), Some("Fireplace"), 0), ResolvedActionKind::IgniteFireplace);
        assert_eq!(st.end_or_interrupt(), Some(ResolvedActionKind::IgniteFireplace));
        assert_eq!(st.resolve_start(&base(133), Some("Matchbox"), Some("FireplaceIndoor"), 0), ResolvedActionKind::IgniteFireplace);
        let _ = st.end_or_interrupt();
        assert_eq!(st.resolve_start(&base(133), Some("Matchbox"), Some("OvenIndoor"), 0), ResolvedActionKind::IgniteFireplace);
        let _ = st.end_or_interrupt();
        assert_eq!(st.resolve_start(&base(24), Some("Firewood"), Some("FireplaceIndoor"), 0), ResolvedActionKind::PlaceFireplace);
        assert_eq!(st.resolve_start(&base(24), Some("Firewood"), Some("OvenIndoor"), 0), ResolvedActionKind::PlaceFireplace);
        assert_eq!(st.resolve_start(&base(19), None, None, 100), ResolvedActionKind::PlaceFireplace);
        assert_eq!(st.resolve_start(&base(21), None, None, 110), ResolvedActionKind::PlaceFireplace);
        assert_eq!(st.resolve_start(&base(43), None, None, 120), ResolvedActionKind::PlaceFireplace);
        assert_eq!(st.resolve_start(&base(20), None, None, 121), ResolvedActionKind::PlaceFireplace);
        assert_eq!(st.resolve_start(&base(23), None, None, 122), ResolvedActionKind::PlaceFireplace);
        assert_eq!(st.resolve_start(&base(199), None, None, 123), ResolvedActionKind::BuildOrDismantle { is_dismantle: false });
        let _ = st.end_or_interrupt();
        assert_eq!(st.resolve_start(&base(200), None, None, 124), ResolvedActionKind::BuildOrDismantle { is_dismantle: false });
        let _ = st.end_or_interrupt();
        assert_eq!(st.resolve_start(&base(201), None, None, 125), ResolvedActionKind::BuildOrDismantle { is_dismantle: true });
        let _ = st.end_or_interrupt();
        assert_eq!(st.resolve_start(&base(288), None, None, 126), ResolvedActionKind::BuildOrDismantle { is_dismantle: false });
        assert_eq!(st.resolve_start(&base(289), None, None, 127), ResolvedActionKind::BuildOrDismantle { is_dismantle: false });
        assert_eq!(st.resolve_start(&base(290), None, None, 128), ResolvedActionKind::BuildOrDismantle { is_dismantle: true });
        assert!(matches!(
            st.resolve_start(&base(111), Some("BakedBeansCan_Opened"), None, 130),
            ResolvedActionKind::ForceFeedTarget(ConsumableEffect::Eat { .. })
        ));
        let _ = st.end_or_interrupt();
        assert_eq!(st.resolve_start(&base(160), None, None, 140), ResolvedActionKind::EatSnow);
        let _ = st.end_or_interrupt();
        assert_eq!(st.resolve_start(&base(215), None, None, 150), ResolvedActionKind::RepairItem);
        let _ = st.end_or_interrupt();

        // ActionEnterLadder (266) must enter continuous Active state (120s) so end handlers clear climbing_ladder.
        assert_eq!(st.resolve_start(&base(266), None, None, 200), ResolvedActionKind::EnterLadder);
        assert!(matches!(st, PlayerActionState::Active(ref a) if a.duration_ms == 120_000));
        assert_eq!(st.end_or_interrupt(), Some(ResolvedActionKind::EnterLadder));
        assert!(matches!(st, PlayerActionState::Idle));
    }

    #[test]
    fn field_actions_keep_their_targets_and_cancel_cleanly() {
        let mut state = PlayerActionState::Idle;
        let mut p = StandardActionStartPayload {
            action_id: 82,
            main_item_oid: Some(5),
            target_oid: Some(1 << 63),
            target_parent_oid: None,
            component_idx: Some(2),
            ack_id: None,
            cursor_hit_pos: Some([3., 1., 2.]),
            recipe_id: None,
            part_type: None,
        };
        for id in [13, 56, 78, 81, 82, 86, 91, 144, 187, 210, 214, 251, 257] {
            p.action_id = id;
            assert_eq!(
                state.resolve_start(&p, Some("Apple"), None, 0),
                ResolvedActionKind::Field
            );
            if lookup_action_meta(id).unwrap().default_duration_ms > 0 {
                assert!(
                    matches!(&state, PlayerActionState::Active(a) if a.cursor_hit_pos == p.cursor_hit_pos)
                );
                assert_eq!(state.end_or_interrupt(), Some(ResolvedActionKind::Field));
                assert!(state.end_or_interrupt().is_none());
            }
        }
        p.action_id = 188;
        state.resolve_start(&p, Some("Canteen"), None, 500);
        assert!(state.advance(650).is_none());
        assert_eq!(state.advance(1000).unwrap().1, 0.5);
        assert!(state.advance(1000).is_none());
        let (finished, seconds, done) = state.advance(10_000).unwrap();
        assert_eq!(finished.action_id, 188);
        assert_eq!(seconds, 2.0);
        assert!(done && state.advance(10_001).is_none());

        p.action_id = 110;
        assert!(matches!(
            state.resolve_start(&p, Some("WaterBottle"), None, 0),
            ResolvedActionKind::ForceFeedTarget(ConsumableEffect::Drink { .. })
        ));
        assert_eq!(
            state.resolve_start(&p, Some("Apple"), None, 0),
            ResolvedActionKind::NoOpAccepted
        );
        p.action_id = 32;
        assert_eq!(
            state.resolve_start(&p, Some("Epinephrine"), None, 0),
            ResolvedActionKind::Treatment
        );
    }

    #[test]
    fn parses_hand_event_drop_unknown_dst_and_throw_non_optional_dst_with_force() {
        let mut pw_drop = ParamsWriter::new();
        pw_drop.write_int(INPUT_UDT_INVENTORY);
        pw_drop.write_int(2); // HAND_EVENT
        pw_drop.write_int(3); // DROP
        pw_drop.write_network_id(0x4f06);
        pw_drop.write_bool(true);
        write_wire_inventory_location(
            &mut pw_drop,
            &WireInventoryLocation::Hands {
                parent_oid: 0x4f06,
                item_oid: 0x403f,
            },
        )
        .unwrap();
        pw_drop.write_int(-1);
        pw_drop.write_bool(true); // m_CanPerformDrop
        pw_drop.write_bool(false); // m_IsSet
        pw_drop.write_bool(true); // m_Dst present
        pw_drop.write_int(0); // InventoryLocationType.UNKNOWN
        let parsed_drop = parse_inventory_udt(&pw_drop.into_bytes()).expect("drop parses");
        assert_eq!(parsed_drop.hand_event_id, Some(3));
        assert_eq!(parsed_drop.anim_id, -1);
        assert!(matches!(
            parsed_drop.primary.as_ref().map(|m| (&m.item_oid, &m.dst)),
            Some((0x403f, WireInventoryLocation::Ground { .. }))
        ));

        let encoded_drop = encode_hand_event_drop_udt(
            0x4f06,
            parsed_drop.primary.as_ref().and_then(|m| m.src.as_ref()),
            0x403f,
            parsed_drop.anim_id,
            [13102.5, 7.2, 10502.4],
            [0.0, 0.0, 0.0, 1.0],
        )
        .unwrap();
        assert!(
            encoded_drop.windows(2).any(|w| w == [0x83, 0xDA]),
            "expected retail 0x83 static-array tag before Ground pos vec3"
        );
        assert!(
            encoded_drop.windows(2).any(|w| w == [0x84, 0xC7]),
            "expected retail 0x84 static-array tag before Ground dir[4]"
        );
        let mut rd = ParamsReader::new(&encoded_drop);
        assert_eq!(rd.read_int().unwrap(), INPUT_UDT_INVENTORY);
        assert_eq!(rd.read_int().unwrap(), 2);
        assert_eq!(rd.read_int().unwrap(), 3);
        assert_eq!(rd.read_network_id().unwrap(), 0x4f06);
        assert!(matches!(
            read_optional_wire_inventory_location(&mut rd).unwrap(),
            Some(WireInventoryLocation::Hands { item_oid: 0x403f, .. })
        ));
        assert_eq!(rd.read_int().unwrap(), -1);
        assert!(rd.read_bool().unwrap());
        assert!(rd.read_bool().unwrap());
        assert!(matches!(
            read_optional_wire_inventory_location(&mut rd).unwrap(),
            Some(WireInventoryLocation::Ground { item_oid: 0x403f, .. })
        ));

        let mut pw_throw = ParamsWriter::new();
        pw_throw.write_int(INPUT_UDT_INVENTORY);
        pw_throw.write_int(2); // HAND_EVENT
        pw_throw.write_int(4); // THROW
        pw_throw.write_network_id(0x4f06);
        pw_throw.write_bool(true);
        write_wire_inventory_location(
            &mut pw_throw,
            &WireInventoryLocation::Hands {
                parent_oid: 0x4f06,
                item_oid: 0x45ca,
            },
        )
        .unwrap();
        pw_throw.write_int(7);
        write_wire_inventory_location(
            &mut pw_throw,
            &WireInventoryLocation::Ground {
                item_oid: 0x45ca,
                position: [13102.4, 8.5, 10502.3],
                dir: [0.0, 0.0, 0.0, 1.0],
            },
        )
        .unwrap();
        pw_throw.write_float(1.5).unwrap();
        pw_throw.write_float(4.5).unwrap();
        pw_throw.write_float(-8.0).unwrap();
        let parsed_throw = parse_inventory_udt(&pw_throw.into_bytes()).expect("throw parses");
        assert_eq!(parsed_throw.hand_event_id, Some(4));
        assert_eq!(parsed_throw.anim_id, 7);
        assert_eq!(parsed_throw.throw_force, Some([1.5, 4.5, -8.0]));
        assert!(matches!(
            parsed_throw.primary.as_ref().map(|m| (&m.item_oid, &m.dst)),
            Some((0x45ca, WireInventoryLocation::Ground { .. }))
        ));

        // Retail SYNC_MOVE cargo -> Ground drop (e.g., dragging Pear out of T-Shirt) with 0x83 + 0x84 tags
        let mut pw_sync_drop = ParamsWriter::new();
        pw_sync_drop.write_int(INPUT_UDT_INVENTORY);
        pw_sync_drop.write_int(1); // InventoryCommandType.SYNC_MOVE
        write_wire_inventory_location(
            &mut pw_sync_drop,
            &WireInventoryLocation::Cargo {
                parent_oid: 0x4f10,
                item_oid: 0x4f20,
                idx: 0,
                row: 0,
                col: 2,
                flip: false,
            },
        )
        .unwrap();
        write_wire_inventory_location(
            &mut pw_sync_drop,
            &WireInventoryLocation::Ground {
                item_oid: 0x4f20,
                position: [8136.63, 6.04, 3152.99],
                dir: [0.0, 0.0, 0.0, 1.0],
            },
        )
        .unwrap();
        let parsed_sync_drop =
            parse_inventory_udt(&pw_sync_drop.into_bytes()).expect("SYNC_MOVE cargo->ground parses");
        assert_eq!(parsed_sync_drop.command_type, 1);
        assert!(matches!(
            parsed_sync_drop.primary.as_ref().map(|m| (&m.item_oid, &m.dst)),
            Some((0x4f20, WireInventoryLocation::Ground { .. }))
        ));
    }

    #[test]
    fn retail_world_craft_action_order_and_achar_eat_small_decode() {
        // Retail ActionManagerClient.c:697-708 writes m_RecipeID BEFORE ack_id.
        let mut pw_retail = ParamsWriter::new();
        pw_retail.write_int(INPUT_UDT_STANDARD_ACTION_START);
        pw_retail.write_int(64); // ActionWorldCraft
        pw_retail.write_network_id(0x1111); // main_item (KitchenKnife)
        pw_retail.write_network_id(0x2222); // target (BakedBeansCan)
        pw_retail.write_network_id(0); // target_parent
        pw_retail.write_int(0); // component_idx
        pw_retail.write_vec3([1.0, 2.0, 3.0]).unwrap(); // cursor_hit_pos
        pw_retail.write_int(74); // m_RecipeID (OpenCan)
        pw_retail.write_int(17); // ack_id
        let parsed = parse_action_start_params(&pw_retail.into_bytes())
            .expect("retail ActionWorldCraft(64) parses");
        assert_eq!(parsed.action_id, 64);
        assert_eq!(parsed.recipe_id, Some(74));
        assert_eq!(parsed.ack_id, Some(17));
        assert_eq!(parsed.main_item_oid, Some(0x1111));
        assert_eq!(parsed.target_oid, Some(0x2222));

        // Retail ActionWorldCraft(64) has unambiguous (m_RecipeID, ack_id) order; two i32s are
        // indistinguishable if reversed, so m_RecipeID always decodes first.

        // ActionLoadMagazineQuick(314) is continuous with retail 30s repeat budget.
        let meta_314 = lookup_action_meta(314).expect("ActionLoadMagazineQuick meta");
        assert_eq!(meta_314.category, ActionCategory::GenericContinuous);
        assert!(meta_314.default_duration_ms >= 10_000);
        let payload_314 = StandardActionStartPayload {
            action_id: 314,
            main_item_oid: Some(0x3333),
            target_oid: None,
            target_parent_oid: None,
            component_idx: None,
            cursor_hit_pos: None,
            ack_id: Some(1),
            recipe_id: None,
            part_type: None,
        };
        let mut state = PlayerActionState::Idle;
        assert_eq!(
            state.resolve_start(&payload_314, Some("Mag_IJ70_8Rnd"), None, 100),
            ResolvedActionKind::LoadMagazine
        );
        let mut gun_state = PlayerActionState::Idle;
        assert_eq!(
            gun_state.resolve_start(&payload_314, Some("Mosin9130"), None, 100),
            ResolvedActionKind::FirearmAction
        );

        // Bug 5: Achar resolves to edible nutrition via ActionEatSmall(164).
        let achar = consumable_from_classname("Achar").expect("Achar must be consumable");
        match achar {
            ConsumableEffect::Eat { energy, water, .. } => {
                assert!(energy >= 200.0 && water >= 50.0);
            }
            other => panic!("expected Eat for Achar, got {other:?}"),
        }
        assert_eq!(
            lookup_action_meta(164).map(|m| m.category),
            Some(ActionCategory::Eat)
        );
    }
}
