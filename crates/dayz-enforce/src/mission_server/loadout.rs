//! Deterministic fresh-spawn loadout table, RNG/seed policies, and safe item validation
//! matching vanilla 1.30 `dayzOffline.chernarusplus/init.c` and `cfgCharacterCreation`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};

pub const VANILLA_MALE_CHARACTERS: [&str; 20] = [
    "SurvivorM_Mirek",
    "SurvivorM_Boris",
    "SurvivorM_Cyril",
    "SurvivorM_Denis",
    "SurvivorM_Elias",
    "SurvivorM_Francis",
    "SurvivorM_Guo",
    "SurvivorM_Hassan",
    "SurvivorM_Indar",
    "SurvivorM_Jose",
    "SurvivorM_Kaito",
    "SurvivorM_Lewis",
    "SurvivorM_Manua",
    "SurvivorM_Niki",
    "SurvivorM_Oliver",
    "SurvivorM_Peter",
    "SurvivorM_Quinn",
    "SurvivorM_Rolf",
    "SurvivorM_Seth",
    "SurvivorM_Taiki",
];

pub const VANILLA_FEMALE_CHARACTERS: [&str; 11] = [
    "SurvivorF_Eva",
    "SurvivorF_Frida",
    "SurvivorF_Gabi",
    "SurvivorF_Helga",
    "SurvivorF_Irena",
    "SurvivorF_Judy",
    "SurvivorF_Keiko",
    "SurvivorF_Linda",
    "SurvivorF_Maria",
    "SurvivorF_Naomi",
    "SurvivorF_Baty",
];

/// Vanilla `cfgCharacterCreation.top` (`Body` slot).
pub const VANILLA_SHIRTS: [&str; 9] = [
    "TShirt_Beige",
    "TShirt_Black",
    "TShirt_Blue",
    "TShirt_Green",
    "TShirt_OrangeWhiteStripes",
    "TShirt_Red",
    "TShirt_RedBlackStripes",
    "TShirt_White",
    "TShirt_Grey",
];

/// Vanilla `cfgCharacterCreation.bottom` (`Legs` slot).
pub const VANILLA_PANTS: [&str; 5] = [
    "CanvasPantsMidi_Beige",
    "CanvasPantsMidi_Blue",
    "CanvasPantsMidi_Grey",
    "CanvasPantsMidi_Red",
    "CanvasPantsMidi_Violet",
];

/// Vanilla `cfgCharacterCreation.shoe` (`Feet` slot).
pub const VANILLA_SHOES: [&str; 5] = [
    "AthleticShoes_Black",
    "AthleticShoes_Blue",
    "AthleticShoes_Brown",
    "AthleticShoes_Green",
    "AthleticShoes_Grey",
];

/// Vanilla `init.c` `chemlightArray`.
pub const VANILLA_CHEMLIGHTS: [&str; 4] = [
    "Chemlight_White",
    "Chemlight_Yellow",
    "Chemlight_Green",
    "Chemlight_Red",
];

/// Vanilla `init.c` fruit choices (`rand < 0.35` Apple, `rand > 0.65` Pear, else Plum).
pub const VANILLA_FOODS: [(&str, f32); 3] = [("Apple", 0.35), ("Plum", 0.30), ("Pear", 0.35)];

/// Vanilla `init.c` bandage classname.
pub const VANILLA_BANDAGE: &str = "BandageDressing";

/// Additional safe starter-gear items (`TShirt_Beige`, `Jeans_Blue`, `AthleticShoes_Blue`, `Rag`, `Apple`, `Roadflare`).
pub const STARTER_PRESET_SHIRT: &str = "TShirt_Beige";
pub const STARTER_PRESET_PANTS: &str = "Jeans_Blue";
pub const STARTER_PRESET_SHOES: &str = "AthleticShoes_Blue";
pub const STARTER_PRESET_BANDAGE: &str = "Rag";
pub const STARTER_PRESET_FOOD: &str = "Apple";
pub const STARTER_PRESET_LIGHT: &str = "Roadflare";

/// Optional vanilla drink items if a server profile enables starting drinks.
pub const VANILLA_OPTIONAL_DRINKS: [&str; 6] = [
    "SodaCan_Cola",
    "SodaCan_Kvass",
    "SodaCan_Pipsi",
    "SodaCan_Spite",
    "SodaCan_Fronta",
    "WaterBottle",
];

pub const MAX_CLASSNAME_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ItemSlot {
    Character,
    Body,
    Legs,
    Feet,
    Food,
    Drink,
    Light,
    Bandage,
    Shoulder,
    Melee,
    Headgear,
    Mask,
    Eyewear,
    Gloves,
    Armband,
    Vest,
    Back,
    Hips,
    Hands,
}

/// Canonical DayZ attachment slot IDs matching `DefaultCharacterCreationMethods::m_AttachmentSlots`.
pub mod attachment_slots {
    pub const SHOULDER: i32 = 1;
    pub const MELEE: i32 = 2;
    pub const HEADGEAR: i32 = 3;
    pub const MASK: i32 = 4;
    pub const EYEWEAR: i32 = 5;
    pub const GLOVES: i32 = 6;
    pub const ARMBAND: i32 = 7;
    pub const BODY: i32 = 8;
    pub const VEST: i32 = 9;
    pub const BACK: i32 = 10;
    pub const HIPS: i32 = 11;
    pub const LEGS: i32 = 12;
    pub const FEET: i32 = 13;
    pub const HANDS: i32 = 14;
}

impl ItemSlot {
    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::Character => 0,
            Self::Body => 1,
            Self::Legs => 2,
            Self::Feet => 3,
            Self::Food => 4,
            Self::Drink => 5,
            Self::Light => 6,
            Self::Bandage => 7,
            Self::Shoulder => 8,
            Self::Melee => 9,
            Self::Headgear => 10,
            Self::Mask => 11,
            Self::Eyewear => 12,
            Self::Gloves => 13,
            Self::Armband => 14,
            Self::Vest => 15,
            Self::Back => 16,
            Self::Hips => 17,
            Self::Hands => 18,
        }
    }

    #[inline]
    pub const fn attachment_slot_id(self) -> Option<i32> {
        match self {
            Self::Body => Some(attachment_slots::BODY),
            Self::Legs => Some(attachment_slots::LEGS),
            Self::Feet => Some(attachment_slots::FEET),
            Self::Shoulder => Some(attachment_slots::SHOULDER),
            Self::Melee => Some(attachment_slots::MELEE),
            Self::Headgear => Some(attachment_slots::HEADGEAR),
            Self::Mask => Some(attachment_slots::MASK),
            Self::Eyewear => Some(attachment_slots::EYEWEAR),
            Self::Gloves => Some(attachment_slots::GLOVES),
            Self::Armband => Some(attachment_slots::ARMBAND),
            Self::Vest => Some(attachment_slots::VEST),
            Self::Back => Some(attachment_slots::BACK),
            Self::Hips => Some(attachment_slots::HIPS),
            Self::Hands => Some(attachment_slots::HANDS),
            _ => None,
        }
    }

    #[inline]
    pub const fn attachment_slot_name(self) -> &'static str {
        match self {
            Self::Character => "Character",
            Self::Body => "Body",
            Self::Legs => "Legs",
            Self::Feet => "Feet",
            Self::Shoulder => "Shoulder",
            Self::Melee => "Melee",
            Self::Headgear => "Headgear",
            Self::Mask => "Mask",
            Self::Eyewear => "Eyewear",
            Self::Gloves => "Gloves",
            Self::Armband => "Armband",
            Self::Vest => "Vest",
            Self::Back => "Back",
            Self::Hips => "Hips",
            Self::Hands => "Hands",
            Self::Food | Self::Drink | Self::Light | Self::Bandage => "Cargo",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemValidationError {
    EmptyClassname,
    TooLong { len: usize, max: usize },
    InvalidCharacters { classname: String },
    DisallowedForSlot { slot: ItemSlot, classname: String },
    EmptyPool { slot: ItemSlot },
    InvalidHealthRange { min: u32, max: u32 },
    InvalidWeight { classname: String },
}

impl fmt::Display for ItemValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyClassname => write!(f, "item classname must not be empty"),
            Self::TooLong { len, max } => {
                write!(f, "item classname length {len} exceeds maximum {max}")
            }
            Self::InvalidCharacters { classname } => {
                write!(f, "item classname `{classname}` contains invalid characters")
            }
            Self::DisallowedForSlot { slot, classname } => {
                write!(f, "item `{classname}` is not permitted for slot {slot:?}")
            }
            Self::EmptyPool { slot } => {
                write!(f, "loadout pool for slot {slot:?} must not be empty")
            }
            Self::InvalidHealthRange { min, max } => {
                write!(f, "invalid health range bits ({min:#x}..{max:#x})")
            }
            Self::InvalidWeight { classname } => {
                write!(f, "invalid weight for food item `{classname}`")
            }
        }
    }
}

impl std::error::Error for ItemValidationError {}

/// Validates an Enforce/DayZ classname token (`[A-Za-z_][A-Za-z0-9_]{0,63}`).
pub fn validate_classname(classname: &str) -> Result<(), ItemValidationError> {
    if classname.is_empty() {
        return Err(ItemValidationError::EmptyClassname);
    }
    if classname.len() > MAX_CLASSNAME_LEN {
        return Err(ItemValidationError::TooLong {
            len: classname.len(),
            max: MAX_CLASSNAME_LEN,
        });
    }
    let bytes = classname.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return Err(ItemValidationError::InvalidCharacters {
            classname: classname.to_string(),
        });
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err(ItemValidationError::InvalidCharacters {
            classname: classname.to_string(),
        });
    }
    Ok(())
}

/// Slot-scoped allowlist preventing unauthorized or malformed item injection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemValidator {
    allowed: [crate::fast_hash::FxHashSet<String>; 19],
}

impl Default for ItemValidator {
    fn default() -> Self {
        Self::vanilla_chernarus()
    }
}

impl ItemValidator {
    /// Constructs an empty validator with no allowed items.
    pub fn empty() -> Self {
        Self {
            allowed: std::array::from_fn(|_| crate::fast_hash::FxHashSet::default()),
        }
    }

    /// Standard vanilla 1.30 ChernarusPlus allowlist (including starter gear variants).
    pub fn vanilla_chernarus() -> Self {
        let mut validator = Self::empty();
        for c in VANILLA_MALE_CHARACTERS
            .iter()
            .chain(VANILLA_FEMALE_CHARACTERS.iter())
        {
            validator.insert_unchecked(ItemSlot::Character, c);
        }
        for s in VANILLA_SHIRTS {
            validator.insert_unchecked(ItemSlot::Body, s);
        }
        for p in VANILLA_PANTS {
            validator.insert_unchecked(ItemSlot::Legs, p);
        }
        validator.insert_unchecked(ItemSlot::Legs, STARTER_PRESET_PANTS);
        for f in VANILLA_SHOES {
            validator.insert_unchecked(ItemSlot::Feet, f);
        }
        for (food, _) in VANILLA_FOODS {
            validator.insert_unchecked(ItemSlot::Food, food);
        }
        for drink in VANILLA_OPTIONAL_DRINKS {
            validator.insert_unchecked(ItemSlot::Drink, drink);
        }
        for light in VANILLA_CHEMLIGHTS {
            validator.insert_unchecked(ItemSlot::Light, light);
        }
        validator.insert_unchecked(ItemSlot::Light, STARTER_PRESET_LIGHT);
        validator.insert_unchecked(ItemSlot::Bandage, VANILLA_BANDAGE);
        validator.insert_unchecked(ItemSlot::Bandage, STARTER_PRESET_BANDAGE);
        validator
    }

    #[inline]
    fn insert_unchecked(&mut self, slot: ItemSlot, classname: &str) {
        self.allowed[slot.index()].insert(classname.to_string());
    }

    /// Registers an additional safe item classname for `slot`.
    pub fn allow_item(
        &mut self,
        slot: ItemSlot,
        classname: &str,
    ) -> Result<(), ItemValidationError> {
        validate_classname(classname)?;
        self.insert_unchecked(slot, classname);
        Ok(())
    }

    /// Validates both syntax and slot allowlist membership.
    #[inline]
    pub fn validate(&self, slot: ItemSlot, classname: &str) -> Result<(), ItemValidationError> {
        validate_classname(classname)?;
        if !self.allowed[slot.index()].contains(classname) {
            return Err(ItemValidationError::DisallowedForSlot {
                slot,
                classname: classname.to_string(),
            });
        }
        Ok(())
    }
}

/// Seed strategy for fresh-spawn character & loadout generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeedPolicy {
    /// Deterministic global sequence starting at the given 64-bit seed.
    Fixed(u64),
    /// Deterministic per-player sequence derived from `base_seed` + player UID.
    PerPlayer { base_seed: u64 },
    /// Non-deterministic runtime seed sourced from wall clock + call counter.
    RuntimeRandom,
}

impl Default for SeedPolicy {
    fn default() -> Self {
        Self::Fixed(0x4461_795A_3133_3001)
    }
}

/// Lightweight deterministic 64-bit SplitMix64 PRNG (zero external dependencies).
#[derive(Debug, Clone)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    pub fn from_seed(seed: u64) -> Self {
        // Avoid degenerate zero state by mixing once if zero.
        let initial = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self { state: initial }
    }

    pub fn from_player_uid(base_seed: u64, uid: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(base_seed.to_le_bytes());
        hasher.update(uid.as_bytes());
        let digest = hasher.finalize();
        let seed = u64::from_le_bytes(digest[..8].try_into().expect("8-byte prefix"));
        Self::from_seed(seed)
    }

    pub fn from_runtime(nonce: u64) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0u64, |d| d.as_nanos() as u64);
        Self::from_seed(nanos ^ nonce.wrapping_mul(0xBF58_476D_1CE4_E5B9))
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform `f32` in `[0.0, 1.0)`.
    pub fn next_unit_f32(&mut self) -> f32 {
        let bits = (self.next_u64() >> 40) as u32;
        (bits as f32) / ((1u32 << 24) as f32)
    }

    /// Uniform `f32` in `[min, max]`.
    pub fn next_range_f32(&mut self, min: f32, max: f32) -> f32 {
        if (max - min).abs() <= f32::EPSILON {
            min
        } else {
            min + (max - min) * self.next_unit_f32()
        }
    }

    pub fn choose_index(&mut self, len: usize) -> usize {
        debug_assert!(len > 0);
        (self.next_u64() as usize) % len
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeightedItem {
    pub classname: String,
    pub weight: f32,
}

/// Optional client-requested clothing (`MenuDefaultCharacterData`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedClothing {
    pub body: Option<String>,
    pub legs: Option<String>,
    pub feet: Option<String>,
}

/// Configurable fresh-spawn loadout table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadoutTable {
    pub character_types: Vec<String>,
    pub shirts: Vec<String>,
    pub pants: Vec<String>,
    pub shoes: Vec<String>,
    pub foods: Vec<WeightedItem>,
    /// Empty by default in vanilla 1.30 ChernarusPlus `init.c`.
    pub drinks: Vec<String>,
    pub lights: Vec<String>,
    pub bandages: Vec<String>,
    /// Vanilla `init.c`: `Math.RandomFloat(0.45, 0.65)`
    pub health_min: f32,
    pub health_max: f32,
}

impl Default for LoadoutTable {
    fn default() -> Self {
        Self::vanilla_chernarus()
    }
}

impl LoadoutTable {
    /// Exact vanilla 1.30 ChernarusPlus `init.c` + `cfgCharacterCreation` table.
    pub fn vanilla_chernarus() -> Self {
        let character_types = VANILLA_MALE_CHARACTERS
            .iter()
            .chain(VANILLA_FEMALE_CHARACTERS.iter())
            .map(|s| (*s).to_string())
            .collect();
        Self {
            character_types,
            shirts: VANILLA_SHIRTS.iter().map(|s| (*s).to_string()).collect(),
            pants: VANILLA_PANTS.iter().map(|s| (*s).to_string()).collect(),
            shoes: VANILLA_SHOES.iter().map(|s| (*s).to_string()).collect(),
            foods: VANILLA_FOODS
                .iter()
                .map(|(name, weight)| WeightedItem {
                    classname: (*name).to_string(),
                    weight: *weight,
                })
                .collect(),
            drinks: Vec::new(),
            lights: VANILLA_CHEMLIGHTS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            bandages: vec![VANILLA_BANDAGE.to_string()],
            health_min: 0.45,
            health_max: 0.65,
        }
    }

    /// Deterministic minimal starter gear preset (`TShirt_Beige`, `Jeans_Blue`,
    /// `AthleticShoes_Blue`, `Rag`, `Apple`, `Roadflare`) for `CreateVehicle(35)` replication.
    pub fn starter_gear_preset() -> Self {
        let character_types = VANILLA_MALE_CHARACTERS
            .iter()
            .chain(VANILLA_FEMALE_CHARACTERS.iter())
            .map(|s| (*s).to_string())
            .collect();
        Self {
            character_types,
            shirts: vec![STARTER_PRESET_SHIRT.to_string()],
            pants: vec![STARTER_PRESET_PANTS.to_string()],
            shoes: vec![STARTER_PRESET_SHOES.to_string()],
            foods: vec![WeightedItem {
                classname: STARTER_PRESET_FOOD.to_string(),
                weight: 1.0,
            }],
            drinks: Vec::new(),
            lights: vec![STARTER_PRESET_LIGHT.to_string()],
            bandages: vec![STARTER_PRESET_BANDAGE.to_string()],
            health_min: 0.45,
            health_max: 0.65,
        }
    }

    /// Validates that every slot pool and item passes `validator`.
    pub fn validate(&self, validator: &ItemValidator) -> Result<(), ItemValidationError> {
        if !self.health_min.is_finite()
            || !self.health_max.is_finite()
            || self.health_min <= 0.0
            || self.health_max > 1.0
            || self.health_min > self.health_max
        {
            return Err(ItemValidationError::InvalidHealthRange {
                min: self.health_min.to_bits(),
                max: self.health_max.to_bits(),
            });
        }

        validate_pool(ItemSlot::Character, &self.character_types, validator, true)?;
        validate_pool(ItemSlot::Body, &self.shirts, validator, true)?;
        validate_pool(ItemSlot::Legs, &self.pants, validator, true)?;
        validate_pool(ItemSlot::Feet, &self.shoes, validator, true)?;
        validate_pool(ItemSlot::Light, &self.lights, validator, true)?;
        validate_pool(ItemSlot::Bandage, &self.bandages, validator, true)?;
        validate_pool(ItemSlot::Drink, &self.drinks, validator, false)?;

        if self.foods.is_empty() {
            return Err(ItemValidationError::EmptyPool {
                slot: ItemSlot::Food,
            });
        }
        let mut total_weight = 0.0f32;
        for item in &self.foods {
            validator.validate(ItemSlot::Food, &item.classname)?;
            if !item.weight.is_finite() || item.weight <= 0.0 {
                return Err(ItemValidationError::InvalidWeight {
                    classname: item.classname.clone(),
                });
            }
            total_weight += item.weight;
        }
        if !total_weight.is_finite() || total_weight <= 0.0 {
            return Err(ItemValidationError::InvalidWeight {
                classname: "<total>".to_string(),
            });
        }
        Ok(())
    }

    pub(crate) fn select_character_type(
        &self,
        requested: Option<&str>,
        allow_custom: bool,
        validator: &ItemValidator,
        rng: &mut DeterministicRng,
    ) -> (String, bool) {
        self.select_clothing_slot(
            ItemSlot::Character,
            &self.character_types,
            requested,
            allow_custom,
            validator,
            rng,
        )
    }

    pub(crate) fn select_clothing_slot(
        &self,
        slot: ItemSlot,
        pool: &[String],
        requested: Option<&str>,
        allow_custom: bool,
        validator: &ItemValidator,
        rng: &mut DeterministicRng,
    ) -> (String, bool) {
        if allow_custom && let Some(req) = requested {
            if validator.validate(slot, req).is_ok() && pool.iter().any(|item| item == req) {
                return (req.to_string(), false);
            }
            let idx = rng.choose_index(pool.len());
            return (pool[idx].clone(), true);
        }
        let idx = rng.choose_index(pool.len());
        (pool[idx].clone(), false)
    }

    pub(crate) fn select_food(&self, rng: &mut DeterministicRng) -> String {
        let total: f32 = self.foods.iter().map(|f| f.weight).sum();
        let mut roll = rng.next_unit_f32() * total;
        for entry in &self.foods {
            if roll < entry.weight {
                return entry.classname.clone();
            }
            roll -= entry.weight;
        }
        self.foods
            .last()
            .expect("validated non-empty food pool")
            .classname
            .clone()
    }
}

fn validate_pool(
    slot: ItemSlot,
    pool: &[String],
    validator: &ItemValidator,
    required_non_empty: bool,
) -> Result<(), ItemValidationError> {
    if required_non_empty && pool.is_empty() {
        return Err(ItemValidationError::EmptyPool { slot });
    }
    for item in pool {
        validator.validate(slot, item)?;
    }
    Ok(())
}

/// An equipped/spawned item instance produced by `StartingEquipSetup`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadoutItem {
    pub slot: ItemSlot,
    pub classname: String,
    /// Normalized health in `[0.0, 1.0]` (`SetHealth01`).
    pub health01: f32,
    /// Optional DayZ quickbar index (`SetQuickBarEntityShortcut`).
    pub quickbar_slot: Option<u8>,
}

/// Complete fresh-spawn loadout matching vanilla `init.c::StartingEquipSetup`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpawnLoadout {
    pub clothes_chosen: bool,
    pub shirt: LoadoutItem,
    pub pants: LoadoutItem,
    pub shoes: LoadoutItem,
    pub food: LoadoutItem,
    pub drink: Option<LoadoutItem>,
    pub light: LoadoutItem,
    pub bandage: LoadoutItem,
}

impl SpawnLoadout {
    /// Iterates all populated items in deterministic slot order.
    pub fn items(&self) -> impl Iterator<Item = &LoadoutItem> {
        [
            Some(&self.shirt),
            Some(&self.pants),
            Some(&self.shoes),
            Some(&self.bandage),
            Some(&self.light),
            Some(&self.food),
            self.drink.as_ref(),
        ]
        .into_iter()
        .flatten()
    }

    /// Produces attachment-slot + item-dimension descriptors for `CreateVehicle(35)` replication.
    pub fn to_equipment_descriptors(&self) -> Vec<StartingGearDescriptor> {
        self.items()
            .map(StartingGearDescriptor::from_loadout_item)
            .collect()
    }
}

/// Grid dimensions `(width, height)` in DayZ inventory cargo cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemDimensions {
    pub width: u8,
    pub height: u8,
}

/// Replication-ready starting equipment descriptor (`CreateVehicle(35)` attachment/cargo metadata).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartingGearDescriptor {
    pub slot: ItemSlot,
    pub attachment_slot_id: Option<i32>,
    pub attachment_slot_name: &'static str,
    pub classname: String,
    pub dimensions: ItemDimensions,
    pub health01: f32,
    pub quickbar_slot: Option<u8>,
    /// Parent clothing slot when item spawns inside cargo (`Body` or `Legs`), `None` for body attachments.
    pub in_cargo_of: Option<ItemSlot>,
}

impl StartingGearDescriptor {
    pub fn from_loadout_item(item: &LoadoutItem) -> Self {
        let in_cargo_of = match item.slot {
            ItemSlot::Bandage | ItemSlot::Light | ItemSlot::Food | ItemSlot::Drink => {
                Some(ItemSlot::Body)
            }
            _ => None,
        };
        Self {
            slot: item.slot,
            attachment_slot_id: item.slot.attachment_slot_id(),
            attachment_slot_name: item.slot.attachment_slot_name(),
            classname: item.classname.clone(),
            dimensions: vanilla_item_dimensions(&item.classname),
            health01: item.health01,
            quickbar_slot: item.quickbar_slot,
            in_cargo_of,
        }
    }
}

/// Returns DayZ inventory grid dimensions (`itemSize[]`) for vanilla fresh-spawn items.
pub fn vanilla_item_dimensions(classname: &str) -> ItemDimensions {
    if classname.starts_with("TShirt_")
        || classname.starts_with("CanvasPants")
        || classname.starts_with("Jeans_")
        || classname.starts_with("AthleticShoes_")
    {
        return ItemDimensions {
            width: 2,
            height: 2,
        };
    }
    match classname {
        "Roadflare" | "WaterBottle" => ItemDimensions {
            width: 1,
            height: 2,
        },
        "Rag" | "BandageDressing" | "Apple" | "Pear" | "Plum" => ItemDimensions {
            width: 1,
            height: 1,
        },
        s if s.starts_with("Chemlight_") || s.starts_with("SodaCan_") => ItemDimensions {
            width: 1,
            height: 1,
        },
        _ => ItemDimensions {
            width: 1,
            height: 1,
        },
    }
}

/// Canonical starting equipment descriptors (`TShirt_Beige`, `Jeans_Blue`,
/// `AthleticShoes_Blue`, `Rag`, `Apple`, `Roadflare`) with attachment slot IDs and dimensions.
pub fn default_alpha_starting_descriptors() -> Vec<StartingGearDescriptor> {
    vec![
        StartingGearDescriptor {
            slot: ItemSlot::Body,
            attachment_slot_id: Some(attachment_slots::BODY),
            attachment_slot_name: "Body",
            classname: STARTER_PRESET_SHIRT.to_string(),
            dimensions: vanilla_item_dimensions(STARTER_PRESET_SHIRT),
            health01: 0.55,
            quickbar_slot: None,
            in_cargo_of: None,
        },
        StartingGearDescriptor {
            slot: ItemSlot::Legs,
            attachment_slot_id: Some(attachment_slots::LEGS),
            attachment_slot_name: "Legs",
            classname: STARTER_PRESET_PANTS.to_string(),
            dimensions: vanilla_item_dimensions(STARTER_PRESET_PANTS),
            health01: 0.55,
            quickbar_slot: None,
            in_cargo_of: None,
        },
        StartingGearDescriptor {
            slot: ItemSlot::Feet,
            attachment_slot_id: Some(attachment_slots::FEET),
            attachment_slot_name: "Feet",
            classname: STARTER_PRESET_SHOES.to_string(),
            dimensions: vanilla_item_dimensions(STARTER_PRESET_SHOES),
            health01: 1.0,
            quickbar_slot: None,
            in_cargo_of: None,
        },
        StartingGearDescriptor {
            slot: ItemSlot::Bandage,
            attachment_slot_id: None,
            attachment_slot_name: "Cargo",
            classname: STARTER_PRESET_BANDAGE.to_string(),
            dimensions: vanilla_item_dimensions(STARTER_PRESET_BANDAGE),
            health01: 1.0,
            quickbar_slot: Some(2),
            in_cargo_of: Some(ItemSlot::Body),
        },
        StartingGearDescriptor {
            slot: ItemSlot::Light,
            attachment_slot_id: None,
            attachment_slot_name: "Cargo",
            classname: STARTER_PRESET_LIGHT.to_string(),
            dimensions: vanilla_item_dimensions(STARTER_PRESET_LIGHT),
            health01: 0.55,
            quickbar_slot: Some(1),
            in_cargo_of: Some(ItemSlot::Body),
        },
        StartingGearDescriptor {
            slot: ItemSlot::Food,
            attachment_slot_id: None,
            attachment_slot_name: "Cargo",
            classname: STARTER_PRESET_FOOD.to_string(),
            dimensions: vanilla_item_dimensions(STARTER_PRESET_FOOD),
            health01: 0.55,
            quickbar_slot: Some(3),
            in_cargo_of: Some(ItemSlot::Body),
        },
    ]
}
