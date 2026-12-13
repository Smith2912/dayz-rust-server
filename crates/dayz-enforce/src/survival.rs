//! Authoritative player survival metabolism, stamina, bleeding, thermal stress,
//! and consumable/medical item action evaluation (`SurvivalEngine`).

use crate::{environment::WorldEnvironment, player_sim::PlayerVitals};
use serde::{Deserialize, Serialize};

pub const MAX_HEALTH: f32 = 100.0;
pub const MAX_BLOOD: f32 = 5000.0;
pub const MAX_SHOCK: f32 = 100.0;
pub const MAX_ENERGY: f32 = 5000.0;
pub const MAX_WATER: f32 = 5000.0;
pub const MAX_STAMINA: f32 = 100.0;
pub const UNCONSCIOUS_SHOCK_THRESHOLD: f32 = 50.0;
pub const BLEED_LOSS_MIN_PER_SOURCE_PER_SEC: f32 = 0.5;
pub const BLEED_LOSS_MAX_PER_SOURCE_PER_SEC: f32 = 2.5;

// Retail `EStatLevels` (`PlayerConstants.c` / `PlayerBase.c:5565-5584`)
pub const STAT_LEVEL_GREAT: i32 = 0;
pub const STAT_LEVEL_HIGH: i32 = 1;
pub const STAT_LEVEL_MEDIUM: i32 = 2;
pub const STAT_LEVEL_LOW: i32 = 3;
pub const STAT_LEVEL_CRITICAL: i32 = 4;

// Retail `PlayerConstants.c:26-51` boundaries (`<=` thresholds)
pub const SL_HEALTH_CRITICAL: f32 = 15.0;
pub const SL_HEALTH_LOW: f32 = 30.0;
pub const SL_HEALTH_NORMAL: f32 = 50.0;
pub const SL_HEALTH_HIGH: f32 = 80.0;

pub const SL_BLOOD_CRITICAL: f32 = 3000.0;
pub const SL_BLOOD_LOW: f32 = 3500.0;
pub const SL_BLOOD_NORMAL: f32 = 4000.0;
pub const SL_BLOOD_HIGH: f32 = 4500.0;

pub const SL_ENERGY_CRITICAL: f32 = 0.0;
pub const SL_ENERGY_LOW: f32 = 300.0;
pub const SL_ENERGY_NORMAL: f32 = 800.0;
pub const SL_ENERGY_HIGH: f32 = 3500.0;

pub const SL_WATER_CRITICAL: f32 = 0.0;
pub const SL_WATER_LOW: f32 = 300.0;
pub const SL_WATER_NORMAL: f32 = 1000.0;
pub const SL_WATER_HIGH: f32 = 3500.0;

// Retail `PlayerConstants.c` stomach transfer baselines
pub const STOMACH_ENERGY_TRANSFERED_PER_SEC: f32 = 3.0;
pub const STOMACH_WATER_TRANSFERED_PER_SEC: f32 = 6.0;
pub const STOMACH_SOLID_EMPTIED_PER_SEC: f32 = 7.0;
pub const DEFAULT_STOMACH_MAX_VOLUME: f32 = 2500.0;
pub const DEFAULT_DIGESTION_TARGET_SECS: f32 = 35.0;

// StaminaHandler retail-aligned tuning constants
pub const STAMINA_MIN_CAP: f32 = 25.0;
pub const STAMINA_WEIGHT_THRESHOLD_KG: f32 = 6.0;
pub const STAMINA_WEIGHT_PENALTY_PER_KG: f32 = 1.75;
pub const STAMINA_DRAIN_SPRINT_PER_SEC: f32 = 7.0;
pub const STAMINA_DRAIN_JUMP: f32 = 12.0;
pub const STAMINA_DRAIN_VAULT: f32 = 10.0;
pub const STAMINA_DRAIN_MELEE_LIGHT: f32 = 8.0;
pub const STAMINA_DRAIN_MELEE_HEAVY: f32 = 18.0;
pub const STAMINA_RECOVERY_COOLDOWN_SECS: f32 = 1.25;
pub const STAMINA_REGEN_STANDING_PER_SEC: f32 = 20.0;
pub const STAMINA_REGEN_WALKING_PER_SEC: f32 = 12.0;
pub const STAMINA_RECOVERY_THRESHOLD: f32 = 15.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(i32)]
pub enum StatLevel {
    Great = STAT_LEVEL_GREAT,
    High = STAT_LEVEL_HIGH,
    Medium = STAT_LEVEL_MEDIUM,
    Low = STAT_LEVEL_LOW,
    Critical = STAT_LEVEL_CRITICAL,
}

impl StatLevel {
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

#[inline]
pub fn health_stat_level(health: f32) -> i32 {
    if !health.is_finite() || health <= SL_HEALTH_CRITICAL {
        STAT_LEVEL_CRITICAL
    } else if health <= SL_HEALTH_LOW {
        STAT_LEVEL_LOW
    } else if health <= SL_HEALTH_NORMAL {
        STAT_LEVEL_MEDIUM
    } else if health <= SL_HEALTH_HIGH {
        STAT_LEVEL_HIGH
    } else {
        STAT_LEVEL_GREAT
    }
}

#[inline]
pub fn blood_stat_level(blood: f32) -> i32 {
    if !blood.is_finite() || blood <= SL_BLOOD_CRITICAL {
        STAT_LEVEL_CRITICAL
    } else if blood <= SL_BLOOD_LOW {
        STAT_LEVEL_LOW
    } else if blood <= SL_BLOOD_NORMAL {
        STAT_LEVEL_MEDIUM
    } else if blood <= SL_BLOOD_HIGH {
        STAT_LEVEL_HIGH
    } else {
        STAT_LEVEL_GREAT
    }
}

#[inline]
pub fn energy_stat_level(energy: f32) -> i32 {
    if !energy.is_finite() || energy <= SL_ENERGY_CRITICAL {
        STAT_LEVEL_CRITICAL
    } else if energy <= SL_ENERGY_LOW {
        STAT_LEVEL_LOW
    } else if energy <= SL_ENERGY_NORMAL {
        STAT_LEVEL_MEDIUM
    } else if energy <= SL_ENERGY_HIGH {
        STAT_LEVEL_HIGH
    } else {
        STAT_LEVEL_GREAT
    }
}

#[inline]
pub fn water_stat_level(water: f32) -> i32 {
    if !water.is_finite() || water <= SL_WATER_CRITICAL {
        STAT_LEVEL_CRITICAL
    } else if water <= SL_WATER_LOW {
        STAT_LEVEL_LOW
    } else if water <= SL_WATER_NORMAL {
        STAT_LEVEL_MEDIUM
    } else if water <= SL_WATER_HIGH {
        STAT_LEVEL_HIGH
    } else {
        STAT_LEVEL_GREAT
    }
}

#[inline]
pub fn temperature_stat_level(temp_c: f32) -> i32 {
    if !temp_c.is_finite() {
        0
    } else if temp_c < 34.5 {
        2
    } else if temp_c < 35.5 {
        1
    } else if temp_c > 38.5 {
        5
    } else if temp_c > 37.5 {
        4
    } else {
        0
    }
}

/// Encodes signed arrow steps (`-3..=3`) into retail `DisplayElementTendency` 3-bit wire values:
/// `0` = steady, `1..=3` = upward (`+1..=+3`), `4..=6` = downward (`-1..=-3`).
#[inline]
pub const fn encode_tendency_wire(steps: i32) -> i32 {
    let clamped = if steps < -3 {
        -3
    } else if steps > 3 {
        3
    } else {
        steps
    };
    if clamped < 0 {
        3 - clamped
    } else {
        clamped
    }
}

/// Decodes retail `DisplayElementTendency.c:22-28` wire value (`0..=6`) back to `-3..=3`.
#[inline]
pub const fn decode_tendency_wire(wire: i32) -> i32 {
    let masked = wire & 7;
    if masked > 3 {
        -(masked - 3)
    } else {
        masked
    }
}

/// Maps a continuous rate (`units/sec`) against 3 positive magnitude thresholds into `-3..=3` steps.
#[inline]
pub fn tendency_steps_from_rate(net_rate_per_sec: f32, thresholds: [f32; 3]) -> i32 {
    if !net_rate_per_sec.is_finite() {
        return 0;
    }
    let abs = net_rate_per_sec.abs();
    let mag = if abs >= thresholds[2] {
        3
    } else if abs >= thresholds[1] {
        2
    } else if abs >= thresholds[0] {
        1
    } else {
        0
    };
    if net_rate_per_sec < 0.0 { -mag } else { mag }
}

/// Maps a continuous rate (`units/sec`) directly into retail 3-bit tendency wire encoding (`0..=6`).
#[inline]
pub fn encode_tendency_from_rate(net_rate_per_sec: f32, thresholds: [f32; 3]) -> i32 {
    encode_tendency_wire(tendency_steps_from_rate(net_rate_per_sec, thresholds))
}

/// Per-player stomach digestion buffer converting eaten/drunk food & water into `PlayerVitals`
/// smoothly over ~20–60s so `VirtualHud` emits sustained upward arrows (`1..=3`) while digesting.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StomachDigestion {
    pub stomach_energy: f32,
    pub stomach_water: f32,
    pub stomach_volume: f32,
    pub max_stomach_volume: f32,
    pub target_digestion_secs: f32,
    pub min_energy_digest_per_sec: f32,
    pub min_water_digest_per_sec: f32,
    pub last_net_energy_rate: f32,
    pub last_net_water_rate: f32,
}

impl Default for StomachDigestion {
    fn default() -> Self {
        Self {
            stomach_energy: 0.0,
            stomach_water: 0.0,
            stomach_volume: 0.0,
            max_stomach_volume: DEFAULT_STOMACH_MAX_VOLUME,
            target_digestion_secs: DEFAULT_DIGESTION_TARGET_SECS,
            min_energy_digest_per_sec: STOMACH_ENERGY_TRANSFERED_PER_SEC,
            min_water_digest_per_sec: STOMACH_WATER_TRANSFERED_PER_SEC,
            last_net_energy_rate: 0.0,
            last_net_water_rate: 0.0,
        }
    }
}

impl StomachDigestion {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_digesting(&self) -> bool {
        self.stomach_energy > 0.0 || self.stomach_water > 0.0
    }

    /// Queues consumed energy, water, and physical stomach volume for gradual absorption.
    pub fn feed(&mut self, energy: f32, water: f32, volume: f32) {
        if energy.is_finite() && energy > 0.0 {
            self.stomach_energy += energy;
        }
        if water.is_finite() && water > 0.0 {
            self.stomach_water += water;
        }
        if volume.is_finite() && volume > 0.0 {
            self.stomach_volume = (self.stomach_volume + volume).clamp(0.0, self.max_stomach_volume);
        }
    }

    /// Digests queued nutrients into `vitals` over `dt_secs` and records net rate for `VirtualHud`.
    pub fn digest_step(
        &mut self,
        vitals: &mut PlayerVitals,
        energy_burn_per_sec: f32,
        water_burn_per_sec: f32,
        dt_secs: f32,
    ) -> (f32, f32) {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return (0.0, 0.0);
        }
        let target_secs = self.target_digestion_secs.max(1.0);
        let absorbed_energy = if self.stomach_energy > 0.0 {
            let rate = (self.stomach_energy / target_secs).max(self.min_energy_digest_per_sec);
            let chunk = (rate * dt_secs).min(self.stomach_energy);
            self.stomach_energy = (self.stomach_energy - chunk).max(0.0);
            if self.stomach_energy < 1e-4 {
                self.stomach_energy = 0.0;
            }
            let prev = vitals.energy;
            vitals.energy = (vitals.energy + chunk).clamp(0.0, MAX_ENERGY);
            (vitals.energy - prev).max(0.0)
        } else {
            0.0
        };

        let absorbed_water = if self.stomach_water > 0.0 {
            let rate = (self.stomach_water / target_secs).max(self.min_water_digest_per_sec);
            let chunk = (rate * dt_secs).min(self.stomach_water);
            self.stomach_water = (self.stomach_water - chunk).max(0.0);
            if self.stomach_water < 1e-4 {
                self.stomach_water = 0.0;
            }
            let prev = vitals.water;
            vitals.water = (vitals.water + chunk).clamp(0.0, MAX_WATER);
            (vitals.water - prev).max(0.0)
        } else {
            0.0
        };

        if self.stomach_volume > 0.0 {
            self.stomach_volume =
                (self.stomach_volume - STOMACH_SOLID_EMPTIED_PER_SEC * dt_secs).max(0.0);
        }

        let e_burn = if energy_burn_per_sec.is_finite() {
            energy_burn_per_sec.max(0.0)
        } else {
            0.0
        };
        let w_burn = if water_burn_per_sec.is_finite() {
            water_burn_per_sec.max(0.0)
        } else {
            0.0
        };
        self.last_net_energy_rate = (absorbed_energy / dt_secs) - e_burn;
        self.last_net_water_rate = (absorbed_water / dt_secs) - w_burn;

        (absorbed_energy, absorbed_water)
    }

    pub fn energy_tendency_wire(&self, fallback_burn_per_sec: f32) -> i32 {
        let rate = if self.stomach_energy > 0.0 {
            (self.stomach_energy / self.target_digestion_secs.max(1.0))
                .max(self.min_energy_digest_per_sec)
                - fallback_burn_per_sec.max(0.0)
        } else if self.last_net_energy_rate > 0.0 {
            self.last_net_energy_rate
        } else if fallback_burn_per_sec > 0.0 {
            -fallback_burn_per_sec
        } else {
            self.last_net_energy_rate
        };
        let thresholds = if rate >= 0.0 {
            [0.02, 1.5, 6.0]
        } else {
            [0.02, 0.45, 1.4]
        };
        encode_tendency_from_rate(rate, thresholds)
    }

    pub fn water_tendency_wire(&self, fallback_burn_per_sec: f32) -> i32 {
        let rate = if self.stomach_water > 0.0 {
            (self.stomach_water / self.target_digestion_secs.max(1.0))
                .max(self.min_water_digest_per_sec)
                - fallback_burn_per_sec.max(0.0)
        } else if self.last_net_water_rate > 0.0 {
            self.last_net_water_rate
        } else if fallback_burn_per_sec > 0.0 {
            -fallback_burn_per_sec
        } else {
            self.last_net_water_rate
        };
        let thresholds = if rate >= 0.0 {
            [0.02, 2.5, 8.0]
        } else {
            [0.02, 0.65, 2.0]
        };
        encode_tendency_from_rate(rate, thresholds)
    }
}

/// Retail `VirtualHud` stat levels (`0..=4`), 3-bit tendency arrows (`0..=6`), and badge mask (`0..=10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualHudStatus {
    pub health_level: i32,
    pub health_tendency: i32,
    pub blood_level: i32,
    pub blood_tendency: i32,
    pub temp_level: i32,
    pub temp_tendency: i32,
    pub energy_level: i32,
    pub energy_tendency: i32,
    pub water_level: i32,
    pub water_tendency: i32,
    #[serde(default)]
    pub badge_mask: i32,
}

impl VirtualHudStatus {
    pub fn from_vitals(
        vitals: &PlayerVitals,
        stomach: Option<&StomachDigestion>,
        activity: ActivityLevel,
        energy_burn_per_sec: f32,
        water_burn_per_sec: f32,
    ) -> Self {
        let activity_mult = match activity {
            ActivityLevel::Idle => 1.0,
            ActivityLevel::Walk => 1.5,
            ActivityLevel::Sprint => 2.6,
        };
        let eff_energy_burn = energy_burn_per_sec.max(0.0) * activity_mult;
        let eff_water_burn = water_burn_per_sec.max(0.0) * activity_mult;

        let health_level = health_stat_level(vitals.health);
        let health_rate = if vitals.energy <= 0.0 || vitals.water <= 0.0 || vitals.blood < 2500.0 {
            -0.5
        } else if vitals.bleeding_sources > 0 {
            -0.25
        } else if vitals.health < MAX_HEALTH
            && vitals.blood >= 3500.0
            && vitals.energy >= 350.0
            && vitals.water >= 350.0
        {
            0.15
        } else {
            0.0
        };
        let health_tendency = encode_tendency_from_rate(health_rate, [0.05, 0.35, 0.8]);

        let blood_level = blood_stat_level(vitals.blood);
        let blood_rate = if vitals.bleeding_sources > 0 {
            -(vitals.bleeding_sources as f32 * 1.5)
        } else if vitals.blood < MAX_BLOOD && vitals.energy >= 250.0 && vitals.water >= 250.0 {
            3.0
        } else {
            0.0
        };
        let blood_tendency = encode_tendency_from_rate(blood_rate, [0.25, 2.0, 5.0]);

        let temp_level = temperature_stat_level(vitals.temperature_c);
        let temp_tendency = if vitals.temperature_c < 35.5 {
            encode_tendency_wire(-1)
        } else if vitals.temperature_c > 37.5 {
            encode_tendency_wire(1)
        } else {
            0
        };

        let energy_level = energy_stat_level(vitals.energy);
        let water_level = water_stat_level(vitals.water);

        let (energy_tendency, water_tendency) = if let Some(st) = stomach {
            (
                st.energy_tendency_wire(eff_energy_burn),
                st.water_tendency_wire(eff_water_burn),
            )
        } else {
            (
                encode_tendency_from_rate(-eff_energy_burn, [0.02, 0.45, 1.4]),
                encode_tendency_from_rate(-eff_water_burn, [0.02, 0.65, 2.0]),
            )
        };

        Self {
            health_level,
            health_tendency,
            blood_level,
            blood_tendency,
            temp_level,
            temp_tendency,
            energy_level,
            energy_tendency,
            water_level,
            water_tendency,
            badge_mask: 0,
        }
    }

    pub fn with_medical_badges(mut self, medical: &MedicalStatusState, stomach_stuffed: u8) -> Self {
        self.badge_mask = medical.hud_badge_bits(stomach_stuffed);
        self
    }

    /// Packs into the two 32-bit `ScriptRpcMsg::sync_display_status` bitmasks.
    pub const fn to_masks(self) -> [i32; 2] {
        let health_bits = ((self.health_level & 7) << 3) | (self.health_tendency & 7);
        let blood_bits = ((self.blood_level & 7) << 3) | (self.blood_tendency & 7);
        let temp_bits = ((self.temp_level & 7) << 3) | (self.temp_tendency & 7);
        let energy_bits = ((self.energy_level & 7) << 3) | (self.energy_tendency & 7);
        let water_bits = ((self.water_level & 7) << 3) | (self.water_tendency & 7);

        let mask0 = (self.badge_mask & 0x7FF)
            | (health_bits << 11)
            | (blood_bits << 17)
            | (temp_bits << 23);
        let mask1 = energy_bits | (water_bits << 6);
        [mask0, mask1]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum BloodType {
    OPos = 0,
    ONeg = 1,
    APos = 2,
    ANeg = 3,
    BPos = 4,
    BNeg = 5,
    ABPos = 6,
    ABNeg = 7,
}

impl BloodType {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::OPos),
            1 => Some(Self::ONeg),
            2 => Some(Self::APos),
            3 => Some(Self::ANeg),
            4 => Some(Self::BPos),
            5 => Some(Self::BNeg),
            6 => Some(Self::ABPos),
            7 => Some(Self::ABNeg),
            _ => None,
        }
    }

    pub fn from_uid_deterministic(uid: &str) -> Self {
        let mut h = 0u64;
        for b in uid.as_bytes() {
            h = h.wrapping_mul(131).wrapping_add(u64::from(*b));
        }
        Self::from_u8((h % 8) as u8).unwrap_or(Self::OPos)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::OPos => "O+",
            Self::ONeg => "O-",
            Self::APos => "A+",
            Self::ANeg => "A-",
            Self::BPos => "B+",
            Self::BNeg => "B-",
            Self::ABPos => "AB+",
            Self::ABNeg => "AB-",
        }
    }

    /// Standard DayZ ABO + Rh compatibility check (`O-` universal donor, `AB+` universal recipient).
    pub const fn is_compatible_donor(donor: Self, recipient: Self) -> bool {
        let donor_rh_pos = matches!(donor, Self::OPos | Self::APos | Self::BPos | Self::ABPos);
        let recip_rh_pos = matches!(recipient, Self::OPos | Self::APos | Self::BPos | Self::ABPos);
        if donor_rh_pos && !recip_rh_pos {
            return false;
        }
        let donor_abo = (donor as u8) / 2; // 0=O, 1=A, 2=B, 3=AB
        let recip_abo = (recipient as u8) / 2;
        match donor_abo {
            0 => true,
            1 => recip_abo == 1 || recip_abo == 3,
            2 => recip_abo == 2 || recip_abo == 3,
            3 => recip_abo == 3,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiseaseKind {
    Cholera,
    Salmonella,
    Influenza,
    WoundInfection,
    Kuru,
    ChemicalPoisoning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(i32)]
pub enum SymptomEventKind {
    Cough = 1,
    Vomit = 2,
    Sneeze = 4,
    Fever = 5,
    Laugh = 7,
    Pain = 8,
}

/// Retail `eModifierSyncIDs` bitmask constants (`scripts.pbo` `eModifierSyncIDs.c`).
pub const MODIFIER_SYNC_WOUND_INFECT_1: i32 = 1;
pub const MODIFIER_SYNC_WOUND_INFECT_2: i32 = 2;
pub const MODIFIER_SYNC_CONTAMINATION_1: i32 = 4;
pub const MODIFIER_SYNC_CONTAMINATION_2: i32 = 8;
pub const MODIFIER_SYNC_FEVER: i32 = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MedicalStatusState {
    pub blood_type: BloodType,
    pub cholera_level: f32,
    pub salmonella_level: f32,
    pub influenza_level: f32,
    /// `0` = clean, `1` = stage 1 treatable by disinfectant, `2` = stage 2 requiring antibiotics.
    pub wound_infection_stage: u8,
    pub wound_infection_timer_s: f32,
    pub kuru_active: bool,
    pub chemical_poisoning_level: f32,
    pub antibiotic_secs_remaining: f32,
    pub charcoal_secs_remaining: f32,
    pub vitamin_secs_remaining: f32,
    pub epinephrine_secs_remaining: f32,
    pub painkiller_secs_remaining: f32,
    /// `0` = healthy, `1` = broken legs, `2` = splinted healing.
    pub broken_legs_state: u8,
    pub splint_recovery_secs: f32,
    pub restraint_classname: Option<String>,
    pub restraint_struggle_progress: f32,
    pub clothing_wetness01: f32,
    pub clothing_insulation: f32,
    pub clothing_durability01: f32,
    #[serde(skip)]
    pub symptom_cooldown_s: f32,
}

impl Default for MedicalStatusState {
    fn default() -> Self {
        Self {
            blood_type: BloodType::OPos,
            cholera_level: 0.0,
            salmonella_level: 0.0,
            influenza_level: 0.0,
            wound_infection_stage: 0,
            wound_infection_timer_s: 0.0,
            kuru_active: false,
            chemical_poisoning_level: 0.0,
            antibiotic_secs_remaining: 0.0,
            charcoal_secs_remaining: 0.0,
            vitamin_secs_remaining: 0.0,
            epinephrine_secs_remaining: 0.0,
            painkiller_secs_remaining: 0.0,
            broken_legs_state: 0,
            splint_recovery_secs: 0.0,
            restraint_classname: None,
            restraint_struggle_progress: 0.0,
            clothing_wetness01: 0.0,
            clothing_insulation: 0.65,
            clothing_durability01: 1.0,
            symptom_cooldown_s: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MedicalTickOutcome {
    pub modifier_sync_mask: i32,
    pub triggered_symptom: Option<SymptomEventKind>,
    pub broken_legs_changed: bool,
    pub hemolytic_or_poison_damage: f32,
}

pub fn garment_wetness(
    wetness: f32,
    immersed: bool,
    near_heat: bool,
    drying_rate: f32,
    rain: f32,
    dt: f32,
) -> f32 {
    if immersed {
        return 1.0;
    }
    let rate = if near_heat {
        -drying_rate.max(0.02)
    } else if rain > 0.05 {
        rain * 0.025
    } else {
        -0.004
    };
    (wetness + rate * dt.max(0.0)).clamp(0.0, 1.0)
}

impl MedicalStatusState {
    pub fn has_any_disease(&self) -> bool {
        self.cholera_level > 0.01
            || self.salmonella_level > 0.01
            || self.influenza_level > 0.01
            || self.wound_infection_stage > 0
            || self.kuru_active
    }

    pub fn has_pills_active(&self) -> bool {
        self.antibiotic_secs_remaining > 0.0
            || self.charcoal_secs_remaining > 0.0
            || self.vitamin_secs_remaining > 0.0
            || self.painkiller_secs_remaining > 0.0
    }

    pub fn modifier_sync_mask(&self) -> i32 {
        let mut mask = 0i32;
        if self.wound_infection_stage == 1 {
            mask |= MODIFIER_SYNC_WOUND_INFECT_1;
        } else if self.wound_infection_stage >= 2 {
            mask |= MODIFIER_SYNC_WOUND_INFECT_2;
        }
        if self.chemical_poisoning_level >= 0.5 {
            mask |= MODIFIER_SYNC_CONTAMINATION_2;
        } else if self.chemical_poisoning_level > 0.05 {
            mask |= MODIFIER_SYNC_CONTAMINATION_1;
        }
        if self.cholera_level > 0.3 || self.influenza_level > 0.3 || self.wound_infection_stage >= 2 {
            mask |= MODIFIER_SYNC_FEVER;
        }
        mask
    }

    /// Packs `VirtualHud` badges into bits `0..=10` matching `scripts.pbo` `VirtualHud::RegisterElement`.
    pub fn hud_badge_bits(&self, stomach_stuffed: u8) -> i32 {
        let stuffed = i32::from(stomach_stuffed.min(2));
        let wet = i32::from(self.clothing_wetness01 >= 0.25);
        let sick = i32::from(self.has_any_disease());
        let pills = i32::from(self.has_pills_active());
        let poisoned = i32::from(self.chemical_poisoning_level > 0.05);
        let fracture = i32::from(self.broken_legs_state == 1);
        let legs = i32::from(self.broken_legs_state.min(2));
        stuffed
            | (wet << 2)
            | (sick << 3)
            | (pills << 4)
            | (poisoned << 5)
            | (fracture << 6)
            | (legs << 9)
    }

    pub fn trigger_disease(&mut self, kind: DiseaseKind, amount01: f32) {
        if !amount01.is_finite() || amount01 <= 0.0 {
            return;
        }
        let amt = amount01.min(1.0);
        match kind {
            DiseaseKind::Cholera => self.cholera_level = (self.cholera_level + amt).min(1.0),
            DiseaseKind::Salmonella => {
                self.salmonella_level = (self.salmonella_level + amt).min(1.0)
            }
            DiseaseKind::Influenza => self.influenza_level = (self.influenza_level + amt).min(1.0),
            DiseaseKind::WoundInfection => {
                if self.wound_infection_stage == 0 {
                    self.wound_infection_stage = 1;
                    self.wound_infection_timer_s = 0.0;
                }
            }
            DiseaseKind::Kuru => self.kuru_active = true,
            DiseaseKind::ChemicalPoisoning => {
                self.chemical_poisoning_level = (self.chemical_poisoning_level + amt).min(1.0)
            }
        }
    }

    #[inline]
    pub fn movement_limit(&self) -> Option<f32> {
        match self.broken_legs_state {
            1 => Some(0.7),
            2 => Some(2.0),
            _ => None,
        }
    }

    pub fn ingest(&mut self, classname: &str, contaminated_water: bool, fraction: f32) {
        self.ingest_with_stage(classname, None, contaminated_water, fraction);
    }

    pub fn ingest_with_stage(
        &mut self,
        classname: &str,
        stage: Option<crate::fireplace::FoodStageType>,
        contaminated_water: bool,
        fraction: f32,
    ) {
        use crate::fireplace::FoodStageType;
        if !fraction.is_finite() || fraction <= 0.0 {
            return;
        }
        let low = classname.to_ascii_lowercase();
        if contaminated_water {
            self.trigger_disease(DiseaseKind::Cholera, 0.35 * fraction);
        }
        if low.starts_with("human") && (low.contains("meat") || low.contains("steak")) {
            self.trigger_disease(DiseaseKind::Kuru, 1.0);
        }
        let cooked = match stage {
            Some(FoodStageType::Baked | FoodStageType::Boiled | FoodStageType::Dried) => true,
            None | Some(FoodStageType::None) => ["baked", "boiled", "dried", "cooked"]
                .iter()
                .any(|s| low.contains(s)),
            _ => false,
        };
        if !cooked && (low.contains("meat") || low == "guts" || low == "smallguts") {
            self.trigger_disease(DiseaseKind::Salmonella, 0.35 * fraction);
        }
    }

    /// Hysteresis prevents repeated wake / collapse near the shock threshold.
    pub fn unconscious(&self, vitals: &PlayerVitals, was_unconscious: bool) -> bool {
        vitals.is_alive()
            && (vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD
                || (was_unconscious && (vitals.shock > 25.0 || vitals.blood < 2000.0)))
    }

    pub fn collect_blood(&self, vitals: &mut PlayerVitals) -> Option<BloodType> {
        if !vitals.is_alive() || vitals.blood < 3000.0 {
            return None;
        }
        vitals.blood -= 500.0;
        Some(self.blood_type)
    }

    pub fn inflict_leg_fracture(&mut self) -> bool {
        if self.broken_legs_state == 0 {
            self.broken_legs_state = 1;
            self.splint_recovery_secs = 0.0;
            true
        } else {
            false
        }
    }

    pub fn apply_splint(&mut self) -> bool {
        if self.broken_legs_state == 1 {
            self.broken_legs_state = 2;
            self.splint_recovery_secs = 60.0;
            true
        } else {
            false
        }
    }

    pub fn apply_restraint(&mut self, classname: &str) {
        self.restraint_classname = Some(classname.to_owned());
        self.restraint_struggle_progress = 0.0;
    }

    pub fn struggle_or_unrestrain(&mut self, amount01: f32, force_unrestrain: bool) -> bool {
        if self.restraint_classname.is_none() {
            return false;
        }
        if force_unrestrain {
            self.restraint_classname = None;
            self.restraint_struggle_progress = 0.0;
            return true;
        }
        self.restraint_struggle_progress =
            (self.restraint_struggle_progress + amount01.max(0.0)).min(1.0);
        if self.restraint_struggle_progress >= 1.0 {
            self.restraint_classname = None;
            self.restraint_struggle_progress = 0.0;
            true
        } else {
            false
        }
    }

    /// Applies medical item treatment (antibiotics, charcoal, vitamins, disinfectants, antidote).
    pub fn apply_medicine(&mut self, vitals: &mut PlayerVitals, classname: &str) -> bool {
        let low = classname.trim().to_ascii_lowercase();
        if low.contains("tetracycline") || low.contains("antibiotic") {
            self.antibiotic_secs_remaining = 300.0;
            true
        } else if low.contains("charcoal") {
            self.charcoal_secs_remaining = 300.0;
            true
        } else if low.contains("vitamin") {
            self.vitamin_secs_remaining = 300.0;
            true
        } else if low.contains("painkiller") {
            self.painkiller_secs_remaining = 300.0;
            true
        } else if low.contains("epinephrine") {
            self.epinephrine_secs_remaining = 60.0;
            vitals.shock = (vitals.shock - 60.0).max(0.0);
            true
        } else if low.contains("morphine") {
            self.painkiller_secs_remaining = 180.0;
            vitals.shock = (vitals.shock - 30.0).max(0.0);
            true
        } else if low.contains("disinfect") || low.contains("iodine") || low.contains("alcohol") {
            if self.wound_infection_stage == 1 {
                self.wound_infection_stage = 0;
                self.wound_infection_timer_s = 0.0;
            }
            true
        } else if low.contains("antichem") || low.contains("pox") || low.contains("antidote") {
            self.chemical_poisoning_level = 0.0;
            true
        } else {
            false
        }
    }

    /// Applies IV saline or whole blood transfusion. Incompatible blood causes hemolytic shock!
    pub fn apply_transfusion(
        &mut self,
        vitals: &mut PlayerVitals,
        donor_blood_type: Option<BloodType>,
        volume_ml: f32,
    ) -> bool {
        if !vitals.is_alive() || !volume_ml.is_finite() || volume_ml <= 0.0 {
            return false;
        }
        let vol = volume_ml.min(500.0);
        match donor_blood_type {
            None => {
                // Saline IV
                vitals.blood = (vitals.blood + vol * 0.5).clamp(0.0, MAX_BLOOD);
                vitals.water = (vitals.water + vol * 0.6).clamp(0.0, MAX_WATER);
                true
            }
            Some(donor) => {
                if BloodType::is_compatible_donor(donor, self.blood_type) {
                    vitals.blood = (vitals.blood + vol).clamp(0.0, MAX_BLOOD);
                    true
                } else {
                    // Acute hemolytic transfusion reaction
                    vitals.blood = (vitals.blood - 400.0).clamp(0.0, MAX_BLOOD);
                    vitals.health = (vitals.health - 35.0).clamp(0.0, MAX_HEALTH);
                    vitals.shock = (vitals.shock + 75.0).clamp(0.0, 100.0);
                    false
                }
            }
        }
    }

    #[inline]
    pub fn step(
        &mut self,
        vitals: &mut PlayerVitals,
        rain_01: f32,
        near_heat: bool,
        drying_rate_per_s: f32,
        dt_secs: f32,
    ) -> MedicalTickOutcome {
        if vitals.is_alive() && dt_secs.is_finite() && dt_secs > 0.0 {
            self.clothing_wetness01 = garment_wetness(
                self.clothing_wetness01,
                false,
                near_heat,
                drying_rate_per_s,
                rain_01,
                dt_secs,
            );
        }
        self.step_with_worn_clothing(vitals, rain_01, near_heat, dt_secs)
    }

    /// Use the measured wetness of equipped garments without applying rain twice.
    #[inline]
    pub fn step_with_worn_clothing(
        &mut self,
        vitals: &mut PlayerVitals,
        rain_01: f32,
        near_heat: bool,
        dt_secs: f32,
    ) -> MedicalTickOutcome {
        if dt_secs <= 0.0 || !dt_secs.is_finite() || !vitals.is_alive() {
            return MedicalTickOutcome {
                modifier_sync_mask: self.modifier_sync_mask(),
                triggered_symptom: None,
                broken_legs_changed: false,
                hemolytic_or_poison_damage: 0.0,
            };
        }
        // Fast-path for healthy dry players with no active diseases, medications, or fractures.
        if self.clothing_wetness01 <= 0.0
            && rain_01 <= 0.0
            && self.antibiotic_secs_remaining <= 0.0
            && self.charcoal_secs_remaining <= 0.0
            && self.vitamin_secs_remaining <= 0.0
            && self.painkiller_secs_remaining <= 0.0
            && self.epinephrine_secs_remaining <= 0.0
            && self.influenza_level <= 0.05
            && self.cholera_level <= 0.05
            && self.salmonella_level <= 0.05
            && self.wound_infection_stage == 0
            && self.chemical_poisoning_level <= 0.05
            && self.broken_legs_state == 0
            && !self.kuru_active
        {
            if self.symptom_cooldown_s > 0.0 {
                self.symptom_cooldown_s = (self.symptom_cooldown_s - dt_secs).max(0.0);
            }
            return MedicalTickOutcome {
                modifier_sync_mask: self.modifier_sync_mask(),
                triggered_symptom: None,
                broken_legs_changed: false,
                hemolytic_or_poison_damage: 0.0,
            };
        }
        let mut outcome = MedicalTickOutcome {
            modifier_sync_mask: self.modifier_sync_mask(),
            triggered_symptom: None,
            broken_legs_changed: false,
            hemolytic_or_poison_damage: 0.0,
        };

        let protection = self.clothing_insulation
            * self.clothing_durability01
            * (1.0 - 0.8 * self.clothing_wetness01);
        if !near_heat {
            let cooling = (1.0 - protection.clamp(0.0, 1.0))
                * (0.18 * self.clothing_wetness01 + 0.04 * rain_01);
            vitals.temperature_c = (vitals.temperature_c - cooling * dt_secs).max(30.0);
        }
        if self.clothing_wetness01 > 0.45 && vitals.temperature_c < 35.8 {
            vitals.temperature_c = (vitals.temperature_c - 0.03 * dt_secs).max(30.0);
            if self.vitamin_secs_remaining <= 0.0 {
                self.influenza_level = (self.influenza_level + 0.004 * dt_secs).min(1.0);
            }
        }

        // Medicine timers & cure progression.
        if self.antibiotic_secs_remaining > 0.0 {
            self.antibiotic_secs_remaining = (self.antibiotic_secs_remaining - dt_secs).max(0.0);
            self.cholera_level = (self.cholera_level - 0.03 * dt_secs).max(0.0);
            self.influenza_level = (self.influenza_level - 0.025 * dt_secs).max(0.0);
            if self.wound_infection_stage > 0 {
                self.wound_infection_timer_s -= 3.0 * dt_secs;
                if self.wound_infection_timer_s <= 0.0 {
                    self.wound_infection_stage = 0;
                    self.wound_infection_timer_s = 0.0;
                }
            }
        }
        if self.charcoal_secs_remaining > 0.0 {
            self.charcoal_secs_remaining = (self.charcoal_secs_remaining - dt_secs).max(0.0);
            self.salmonella_level = (self.salmonella_level - 0.035 * dt_secs).max(0.0);
            self.chemical_poisoning_level =
                (self.chemical_poisoning_level - 0.015 * dt_secs).max(0.0);
        }
        if self.vitamin_secs_remaining > 0.0 {
            self.vitamin_secs_remaining = (self.vitamin_secs_remaining - dt_secs).max(0.0);
            self.influenza_level = (self.influenza_level - 0.02 * dt_secs).max(0.0);
            self.cholera_level = (self.cholera_level - 0.01 * dt_secs).max(0.0);
        }
        if self.painkiller_secs_remaining > 0.0 {
            self.painkiller_secs_remaining = (self.painkiller_secs_remaining - dt_secs).max(0.0);
        }
        if self.epinephrine_secs_remaining > 0.0 {
            self.epinephrine_secs_remaining = (self.epinephrine_secs_remaining - dt_secs).max(0.0);
        }

        // Disease effects.
        if self.influenza_level > 0.05 {
            vitals.water = (vitals.water - self.influenza_level * dt_secs).max(0.0);
            vitals.temperature_c =
                (vitals.temperature_c + 0.08 * self.influenza_level * dt_secs).min(40.5);
        }
        if self.cholera_level > 0.05 {
            vitals.water = (vitals.water - 3.5 * self.cholera_level * dt_secs).max(0.0);
            vitals.temperature_c = (vitals.temperature_c + 0.05 * self.cholera_level * dt_secs)
                .clamp(30.0, 40.5);
        }
        if self.salmonella_level > 0.05 {
            vitals.energy = (vitals.energy - 3.0 * self.salmonella_level * dt_secs).max(0.0);
            vitals.water = (vitals.water - 2.0 * self.salmonella_level * dt_secs).max(0.0);
        }
        if self.wound_infection_stage == 1 {
            self.wound_infection_timer_s += dt_secs;
            if self.wound_infection_timer_s >= 60.0 {
                self.wound_infection_stage = 2;
            }
        } else if self.wound_infection_stage >= 2 {
            vitals.blood = (vitals.blood - 4.0 * dt_secs).max(0.0);
            vitals.health = (vitals.health - 0.6 * dt_secs).max(0.0);
        }
        if self.chemical_poisoning_level > 0.05 {
            let dmg = 1.8 * self.chemical_poisoning_level * dt_secs;
            vitals.health = (vitals.health - dmg).max(0.0);
            vitals.blood = (vitals.blood - 6.0 * self.chemical_poisoning_level * dt_secs).max(0.0);
            outcome.hemolytic_or_poison_damage = dmg;
        }

        // Broken leg splint healing.
        if self.broken_legs_state == 2 {
            self.splint_recovery_secs = (self.splint_recovery_secs - dt_secs).max(0.0);
            if self.splint_recovery_secs <= 0.0 {
                self.broken_legs_state = 0;
                outcome.broken_legs_changed = true;
            }
        }

        // Periodic symptom events.
        self.symptom_cooldown_s = (self.symptom_cooldown_s - dt_secs).max(0.0);
        if self.symptom_cooldown_s <= 0.0 {
            let sym = if self.chemical_poisoning_level > 0.1 || self.influenza_level > 0.15 {
                Some(SymptomEventKind::Cough)
            } else if self.cholera_level > 0.25 || self.salmonella_level > 0.25 {
                Some(SymptomEventKind::Vomit)
            } else if self.wound_infection_stage >= 2 {
                Some(SymptomEventKind::Fever)
            } else if self.kuru_active {
                Some(SymptomEventKind::Laugh)
            } else if self.broken_legs_state == 1 && self.painkiller_secs_remaining <= 0.0 {
                Some(SymptomEventKind::Pain)
            } else {
                None
            };
            if sym.is_some() {
                outcome.triggered_symptom = sym;
                self.symptom_cooldown_s = 12.0;
            }
        }

        outcome.modifier_sync_mask = self.modifier_sync_mask();
        outcome
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StaminaAction {
    Jump,
    Vault,
    MeleeLight,
    MeleeHeavy,
}

impl StaminaAction {
    pub const fn base_cost(self) -> f32 {
        match self {
            Self::Jump => STAMINA_DRAIN_JUMP,
            Self::Vault => STAMINA_DRAIN_VAULT,
            Self::MeleeLight => STAMINA_DRAIN_MELEE_LIGHT,
            Self::MeleeHeavy => STAMINA_DRAIN_MELEE_HEAVY,
        }
    }

    pub const fn triggers_cooldown(self) -> bool {
        matches!(self, Self::Jump | Self::Vault | Self::MeleeHeavy)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StaminaRegenStance {
    Standing,
    Walking,
    Sprinting,
    Aiming,
}

impl StaminaRegenStance {
    pub const fn regen_per_sec(self) -> f32 {
        match self {
            Self::Standing => STAMINA_REGEN_STANDING_PER_SEC,
            Self::Walking => STAMINA_REGEN_WALKING_PER_SEC,
            Self::Sprinting | Self::Aiming => 0.0,
        }
    }
}

/// Retail-aligned `StaminaHandler` tracking weight-reduced stamina cap (`25..=100`),
/// action/sprint drains, recovery cooldown (`1.0..=1.5s`), stance-dependent regen,
/// and `SJ_STAMINA(23)` / `SJ_STAMINA_MISC(24)` sync parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StaminaHandler {
    pub stamina: f32,
    pub stamina_max: f32,
    pub stamina_cap: f32,
    pub cooldown: bool,
    pub exhausted: bool,
    pub cooldown_remaining_secs: f32,
    pub recovery_cooldown_secs: f32,
    pub depletion_mult: f32,
    pub recovery_mult: f32,
    pub cargo_weight_kg: f32,
}

impl Default for StaminaHandler {
    fn default() -> Self {
        Self {
            stamina: MAX_STAMINA,
            stamina_max: MAX_STAMINA,
            stamina_cap: MAX_STAMINA,
            cooldown: false,
            exhausted: false,
            cooldown_remaining_secs: 0.0,
            recovery_cooldown_secs: STAMINA_RECOVERY_COOLDOWN_SECS,
            depletion_mult: 1.0,
            recovery_mult: 1.0,
            cargo_weight_kg: 0.0,
        }
    }
}

impl StaminaHandler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_weight_kg(weight_kg: f32) -> Self {
        let mut h = Self::default();
        h.set_cargo_weight_kg(weight_kg);
        h.stamina = h.stamina_cap;
        h
    }

    pub fn compute_cap_from_weight_kg(weight_kg: f32) -> f32 {
        if !weight_kg.is_finite() {
            return MAX_STAMINA;
        }
        let excess_kg = (weight_kg.max(0.0) - STAMINA_WEIGHT_THRESHOLD_KG).max(0.0);
        (MAX_STAMINA - excess_kg * STAMINA_WEIGHT_PENALTY_PER_KG).clamp(STAMINA_MIN_CAP, MAX_STAMINA)
    }

    pub fn set_cargo_weight_kg(&mut self, weight_kg: f32) {
        self.cargo_weight_kg = if weight_kg.is_finite() {
            weight_kg.max(0.0)
        } else {
            0.0
        };
        self.stamina_cap = Self::compute_cap_from_weight_kg(self.cargo_weight_kg);
        self.stamina = self.stamina.clamp(0.0, self.stamina_cap);
    }

    pub fn can_sprint(&self) -> bool {
        !self.exhausted && self.stamina > 0.0
    }

    pub fn can_heavy_action(&self) -> bool {
        !self.cooldown && self.stamina > 0.0
    }

    /// Consumes stamina for a discrete action (`Jump`, `Vault`, `MeleeLight`, `MeleeHeavy`).
    /// Returns the actual stamina deducted.
    pub fn consume_action(&mut self, action: StaminaAction) -> f32 {
        let mult = if self.depletion_mult.is_finite() && self.depletion_mult >= 0.0 {
            self.depletion_mult
        } else {
            1.0
        };
        let drain = action.base_cost() * mult;
        let prev = self.stamina.clamp(0.0, self.stamina_cap);
        self.stamina = (prev - drain).clamp(0.0, self.stamina_cap);
        if self.stamina <= 0.0 {
            self.exhausted = true;
            self.cooldown_remaining_secs = self.recovery_cooldown_secs;
            self.cooldown = true;
        } else if action.triggers_cooldown() {
            self.cooldown_remaining_secs = self.recovery_cooldown_secs;
            self.cooldown = true;
        }
        (prev - self.stamina).max(0.0)
    }

    /// Consumes stamina for light or heavy melee swing (`~8` light, `~18` heavy).
    pub fn consume_melee(&mut self, is_heavy: bool) -> f32 {
        if is_heavy {
            self.consume_action(StaminaAction::MeleeHeavy)
        } else {
            self.consume_action(StaminaAction::MeleeLight)
        }
    }

    /// Restores stamina directly (e.g. epinephrine injector) and clears exhaustion if above threshold.
    pub fn restore(&mut self, amount: f32) -> f32 {
        if !amount.is_finite() || amount <= 0.0 {
            return 0.0;
        }
        let prev = self.stamina.clamp(0.0, self.stamina_cap);
        self.stamina = (prev + amount).clamp(0.0, self.stamina_cap);
        if self.stamina >= STAMINA_RECOVERY_THRESHOLD.min(self.stamina_cap) {
            self.exhausted = false;
            if self.cooldown_remaining_secs <= 0.0 {
                self.cooldown = false;
            }
        }
        (self.stamina - prev).max(0.0)
    }

    /// Steps sprint drain or stance-dependent recovery & cooldown over `dt_secs`.
    /// Returns whether sprinting was allowed during this step.
    pub fn step(&mut self, stance: StaminaRegenStance, dt_secs: f32) -> bool {
        if !self.stamina.is_finite() {
            self.stamina = 0.0;
        } else {
            self.stamina = self.stamina.clamp(0.0, self.stamina_cap);
        }
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return self.can_sprint();
        }

        let dep_mult = if self.depletion_mult.is_finite() && self.depletion_mult >= 0.0 {
            self.depletion_mult
        } else {
            1.0
        };
        let rec_mult = if self.recovery_mult.is_finite() && self.recovery_mult >= 0.0 {
            self.recovery_mult
        } else {
            1.0
        };

        if stance == StaminaRegenStance::Sprinting && self.can_sprint() {
            self.stamina =
                (self.stamina - STAMINA_DRAIN_SPRINT_PER_SEC * dep_mult * dt_secs).clamp(0.0, self.stamina_cap);
            if self.stamina <= 0.0 {
                self.exhausted = true;
                self.cooldown_remaining_secs = self.recovery_cooldown_secs;
                self.cooldown = true;
            }
            return self.can_sprint();
        }

        let mut regen_dt = dt_secs;
        if self.cooldown_remaining_secs > 0.0 {
            let consumed = regen_dt.min(self.cooldown_remaining_secs);
            self.cooldown_remaining_secs = (self.cooldown_remaining_secs - consumed).max(0.0);
            regen_dt -= consumed;
        }

        if self.cooldown_remaining_secs <= 0.0 && regen_dt > 0.0 {
            let rate = match stance {
                StaminaRegenStance::Sprinting => STAMINA_REGEN_WALKING_PER_SEC,
                _ => stance.regen_per_sec(),
            };
            if rate > 0.0 {
                self.stamina =
                    (self.stamina + rate * rec_mult * regen_dt).clamp(0.0, self.stamina_cap);
            }
        }

        if self.exhausted && self.stamina >= STAMINA_RECOVERY_THRESHOLD.min(self.stamina_cap) {
            self.exhausted = false;
        }
        self.cooldown = self.exhausted || self.cooldown_remaining_secs > 0.0;
        self.can_sprint()
    }

    /// Parameters for `SJ_STAMINA(23)`: `(stamina, stamina_cap, cooldown)`.
    pub const fn stamina_sync_params(&self) -> (f32, f32, bool) {
        (self.stamina, self.stamina_cap, self.cooldown)
    }

    /// Parameters for `SJ_STAMINA_MISC(24)`: `(depletion_mult, recovery_mult)`.
    pub const fn stamina_misc_params(&self) -> (f32, f32) {
        (self.depletion_mult, self.recovery_mult)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivityLevel {
    Idle,
    Walk,
    Sprint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThermalStress {
    Normal,
    Hypothermia,
    Hyperthermia,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum MedicalAction {
    Bandage { sources_stopped: u32 },
    SalineBag { blood_restored: f32, water_restored: f32 },
    Epinephrine { shock_reduced: f32, stamina_restored: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ConsumableEffect {
    Eat {
        energy: f32,
        water: f32,
        blood: f32,
    },
    Drink {
        water: f32,
    },
    Medical(MedicalAction),
    IgniteHeatSource {
        warmth_c: f32,
        duration_secs: f32,
    },
}

impl ConsumableEffect {
    pub const fn canned_food() -> Self {
        Self::Eat {
            energy: 350.0,
            water: 120.0,
            blood: 25.0,
        }
    }

    pub const fn apple() -> Self {
        Self::Eat {
            energy: 150.0,
            water: 125.0,
            blood: 0.0,
        }
    }

    pub const fn well_drink() -> Self {
        Self::Drink { water: 250.0 }
    }

    pub const fn water_canteen() -> Self {
        Self::Drink { water: 400.0 }
    }

    pub const fn rag_bandage() -> Self {
        Self::Medical(MedicalAction::Bandage { sources_stopped: 1 })
    }

    pub const fn medical_bandage() -> Self {
        Self::Medical(MedicalAction::Bandage { sources_stopped: 2 })
    }

    pub const fn saline_iv() -> Self {
        Self::Medical(MedicalAction::SalineBag {
            blood_restored: 500.0,
            water_restored: 300.0,
        })
    }

    pub const fn epi_pen() -> Self {
        Self::Medical(MedicalAction::Epinephrine {
            shock_reduced: 60.0,
            stamina_restored: 100.0,
        })
    }

    pub const fn campfire() -> Self {
        Self::IgniteHeatSource {
            warmth_c: 12.0,
            duration_secs: 600.0,
        }
    }

    pub const fn roadflare() -> Self {
        Self::IgniteHeatSource {
            warmth_c: 4.5,
            duration_secs: 180.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ConsumableActionOutcome {
    pub applied: bool,
    pub delta_energy: f32,
    pub delta_water: f32,
    pub delta_blood: f32,
    pub delta_shock: f32,
    pub delta_stamina: f32,
    pub bleeding_stopped: u32,
    pub heat_source_ignited: bool,
    pub warmth_bonus_c: f32,
    pub heat_duration_secs: f32,
    pub alive: bool,
    pub unconscious: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SurvivalTickOutcome {
    pub stamina: f32,
    pub sprint_allowed: bool,
    pub bleed_blood_loss: f32,
    pub blood_regen: f32,
    pub health_regen: f32,
    pub shock_delta: f32,
    pub thermal_stress: ThermalStress,
    pub temperature_c: f32,
    pub unconscious: bool,
    pub alive: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SurvivalConfig {
    pub base_energy_burn_per_sec: f32,
    pub base_water_burn_per_sec: f32,
    pub bleed_loss_per_source_per_sec: f32,
    pub sprint_stamina_drain_per_sec: f32,
    pub walk_stamina_recovery_per_sec: f32,
    pub idle_stamina_recovery_per_sec: f32,
    pub blood_regen_per_sec: f32,
    pub health_regen_per_sec: f32,
    pub shock_recovery_per_sec: f32,
    pub heat_source_warmth_bonus_c: f32,
}

impl Default for SurvivalConfig {
    fn default() -> Self {
        Self {
            base_energy_burn_per_sec: 0.35,
            base_water_burn_per_sec: 0.45,
            bleed_loss_per_source_per_sec: 1.5,
            sprint_stamina_drain_per_sec: 14.0,
            walk_stamina_recovery_per_sec: 8.0,
            idle_stamina_recovery_per_sec: 16.0,
            blood_regen_per_sec: 3.0,
            health_regen_per_sec: 0.15,
            shock_recovery_per_sec: 5.0,
            heat_source_warmth_bonus_c: 8.0,
        }
    }
}

/// Deterministic server-side player survival engine stepping metabolism, stamina,
/// bleeding, regeneration, shock unconsciousness, thermal stress, and item actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SurvivalEngine {
    pub config: SurvivalConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FullSurvivalTickOutcome {
    pub base: SurvivalTickOutcome,
    pub stamina_sync: (f32, f32, bool),
    pub stamina_misc: (f32, f32),
    pub digested_energy: f32,
    pub digested_water: f32,
    pub hud_status: VirtualHudStatus,
}

impl SurvivalEngine {
    pub fn new(config: SurvivalConfig) -> Self {
        Self { config }
    }

    /// Steps survival, `StaminaHandler`, and `StomachDigestion` together, returning full
    /// `SJ_STAMINA(23)` / `SJ_STAMINA_MISC(24)` and `VirtualHudStatus` outputs.
    #[allow(clippy::too_many_arguments)]
    pub fn step_player_full(
        &self,
        vitals: &mut PlayerVitals,
        stamina: &mut StaminaHandler,
        stomach: &mut StomachDigestion,
        env: &WorldEnvironment,
        activity: ActivityLevel,
        aiming: bool,
        near_heat_source: bool,
        dt_secs: f32,
    ) -> FullSurvivalTickOutcome {
        let regen_stance = if activity == ActivityLevel::Sprint && stamina.can_sprint() {
            StaminaRegenStance::Sprinting
        } else if aiming {
            StaminaRegenStance::Aiming
        } else if activity == ActivityLevel::Walk {
            StaminaRegenStance::Walking
        } else {
            StaminaRegenStance::Standing
        };
        let sprint_allowed = stamina.step(regen_stance, dt_secs);
        let effective_activity = if activity == ActivityLevel::Sprint && !sprint_allowed {
            ActivityLevel::Walk
        } else {
            activity
        };

        let mut dummy_stamina = stamina.stamina;
        let mut base = self.step_player(
            vitals,
            &mut dummy_stamina,
            env,
            effective_activity,
            near_heat_source,
            dt_secs,
        );
        base.stamina = stamina.stamina;
        base.sprint_allowed = base.alive && sprint_allowed;

        let activity_mult = match effective_activity {
            ActivityLevel::Idle => 1.0,
            ActivityLevel::Walk => 1.5,
            ActivityLevel::Sprint => 2.6,
        };
        let (digested_energy, digested_water) = if base.alive {
            stomach.digest_step(
                vitals,
                self.config.base_energy_burn_per_sec * activity_mult,
                self.config.base_water_burn_per_sec * activity_mult,
                dt_secs,
            )
        } else {
            (0.0, 0.0)
        };

        let hud_status = VirtualHudStatus::from_vitals(
            vitals,
            Some(stomach),
            effective_activity,
            self.config.base_energy_burn_per_sec,
            self.config.base_water_burn_per_sec,
        );

        FullSurvivalTickOutcome {
            base,
            stamina_sync: stamina.stamina_sync_params(),
            stamina_misc: stamina.stamina_misc_params(),
            digested_energy,
            digested_water,
            hud_status,
        }
    }

    /// Applies an authoritative consumable/medical action using `StomachDigestion` for food/water
    /// (so `VirtualHud` emits sustained upward arrows while digesting) and `StaminaHandler`.
    pub fn apply_consumable_with_stomach(
        &self,
        vitals: &mut PlayerVitals,
        stomach: &mut StomachDigestion,
        stamina: &mut StaminaHandler,
        effect: ConsumableEffect,
    ) -> ConsumableActionOutcome {
        if !vitals.is_alive() {
            return self.apply_consumable(vitals, &mut stamina.stamina, effect);
        }
        match effect {
            ConsumableEffect::Eat {
                energy,
                water,
                blood,
            } => {
                let prev_blood = vitals.blood;
                stomach.feed(energy, water, (energy.max(0.0) + water.max(0.0)) * 0.5);
                if blood.is_finite() && blood > 0.0 {
                    vitals.blood = (vitals.blood + blood).clamp(0.0, MAX_BLOOD);
                }
                let alive = vitals.is_alive();
                ConsumableActionOutcome {
                    applied: true,
                    delta_energy: 0.0,
                    delta_water: 0.0,
                    delta_blood: vitals.blood - prev_blood,
                    delta_shock: 0.0,
                    delta_stamina: 0.0,
                    bleeding_stopped: 0,
                    heat_source_ignited: false,
                    warmth_bonus_c: 0.0,
                    heat_duration_secs: 0.0,
                    alive,
                    unconscious: alive && vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD,
                }
            }
            ConsumableEffect::Drink { water } => {
                stomach.feed(0.0, water, water.max(0.0));
                let alive = vitals.is_alive();
                ConsumableActionOutcome {
                    applied: true,
                    delta_energy: 0.0,
                    delta_water: 0.0,
                    delta_blood: 0.0,
                    delta_shock: 0.0,
                    delta_stamina: 0.0,
                    bleeding_stopped: 0,
                    heat_source_ignited: false,
                    warmth_bonus_c: 0.0,
                    heat_duration_secs: 0.0,
                    alive,
                    unconscious: alive && vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD,
                }
            }
            ConsumableEffect::Medical(MedicalAction::Epinephrine {
                shock_reduced,
                stamina_restored,
            }) => {
                let prev_shock = vitals.shock;
                if shock_reduced.is_finite() && shock_reduced > 0.0 {
                    vitals.shock = (vitals.shock - shock_reduced).clamp(0.0, MAX_SHOCK);
                }
                let delta_stamina = stamina.restore(stamina_restored);
                let alive = vitals.is_alive();
                ConsumableActionOutcome {
                    applied: true,
                    delta_energy: 0.0,
                    delta_water: 0.0,
                    delta_blood: 0.0,
                    delta_shock: vitals.shock - prev_shock,
                    delta_stamina,
                    bleeding_stopped: 0,
                    heat_source_ignited: false,
                    warmth_bonus_c: 0.0,
                    heat_duration_secs: 0.0,
                    alive,
                    unconscious: alive && vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD,
                }
            }
            other => self.apply_consumable(vitals, &mut stamina.stamina, other),
        }
    }

    /// Advances `vitals` and `stamina` by `dt_secs` under `env`, `activity`, and nearby heat.
    #[inline]
    pub fn step_player(
        &self,
        vitals: &mut PlayerVitals,
        stamina: &mut f32,
        env: &WorldEnvironment,
        activity: ActivityLevel,
        near_heat_source: bool,
        dt_secs: f32,
    ) -> SurvivalTickOutcome {
        if !stamina.is_finite() {
            *stamina = 0.0;
        } else {
            *stamina = stamina.clamp(0.0, MAX_STAMINA);
        }

        if !dt_secs.is_finite() || dt_secs <= 0.0 || !vitals.is_alive() {
            let alive = vitals.is_alive();
            return SurvivalTickOutcome {
                stamina: *stamina,
                sprint_allowed: alive && *stamina > 0.0,
                bleed_blood_loss: 0.0,
                blood_regen: 0.0,
                health_regen: 0.0,
                shock_delta: 0.0,
                thermal_stress: classify_thermal_stress(vitals.temperature_c),
                temperature_c: vitals.temperature_c,
                unconscious: alive && vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD,
                alive,
            };
        }

        // 1. Stamina & effective activity (single match yielding activity_mult + sprint_allowed)
        let (activity_mult, sprint_allowed) = match activity {
            ActivityLevel::Sprint if *stamina > 0.0 => {
                *stamina = (*stamina - self.config.sprint_stamina_drain_per_sec * dt_secs)
                    .clamp(0.0, MAX_STAMINA);
                (2.6f32, *stamina > 0.0)
            }
            ActivityLevel::Sprint | ActivityLevel::Walk => {
                *stamina = (*stamina + self.config.walk_stamina_recovery_per_sec * dt_secs)
                    .clamp(0.0, MAX_STAMINA);
                (1.5f32, *stamina > 5.0)
            }
            ActivityLevel::Idle => {
                *stamina = (*stamina + self.config.idle_stamina_recovery_per_sec * dt_secs)
                    .clamp(0.0, MAX_STAMINA);
                (1.0f32, *stamina > 5.0)
            }
        };

        // 2. Ambient thermal drift & stress
        let target_core_c = compute_target_core_temp_c(env, near_heat_source, &self.config);
        let temp_rate = if near_heat_source { 0.25 } else { 0.08 };
        let alpha = (temp_rate * dt_secs).clamp(0.0, 1.0);
        let next_temp = (vitals.temperature_c + (target_core_c - vitals.temperature_c) * alpha)
            .clamp(30.0, 42.0);
        vitals.temperature_c = next_temp;
        let thermal_stress = classify_thermal_stress(next_temp);

        // 3. Calorie & water metabolism scaled by activity + thermal stress
        let (cold_energy_mult, heat_water_mult, thermal_drain) = match thermal_stress {
            ThermalStress::Normal => (1.0f32, 1.0f32, 0.0f32),
            ThermalStress::Hypothermia => (1.6f32, 1.0f32, 0.25f32),
            ThermalStress::Hyperthermia => (1.0f32, 1.75f32, 0.25f32),
        };

        let act_dt = activity_mult * dt_secs;
        vitals.energy =
            (vitals.energy - self.config.base_energy_burn_per_sec * cold_energy_mult * act_dt)
                .clamp(0.0, MAX_ENERGY);
        vitals.water =
            (vitals.water - self.config.base_water_burn_per_sec * heat_water_mult * act_dt)
                .clamp(0.0, MAX_WATER);

        // 4. Bleeding blood loss
        let bleed_blood_loss = if vitals.bleeding_sources > 0 {
            let bleed_rate = self.config.bleed_loss_per_source_per_sec.clamp(
                BLEED_LOSS_MIN_PER_SOURCE_PER_SEC,
                BLEED_LOSS_MAX_PER_SOURCE_PER_SEC,
            );
            let loss = (vitals.bleeding_sources as f32 * bleed_rate * dt_secs).min(vitals.blood);
            vitals.blood = (vitals.blood - loss).clamp(0.0, MAX_BLOOD);
            loss
        } else {
            0.0
        };

        // 5. Blood & health regeneration vs starvation/dehydration/hypothermia/low-blood decay
        let mut blood_regen = 0.0;
        if vitals.bleeding_sources == 0
            && vitals.blood > 0.0
            && vitals.blood < MAX_BLOOD
            && vitals.energy >= 250.0
            && vitals.water >= 250.0
        {
            let before = vitals.blood;
            let hydr_factor =
                ((vitals.energy * 0.001).min(1.5) + (vitals.water * 0.001).min(1.5)) * 0.5;
            vitals.blood = (vitals.blood
                + self.config.blood_regen_per_sec * hydr_factor.max(0.5) * dt_secs)
                .clamp(0.0, MAX_BLOOD);
            blood_regen = (vitals.blood - before).max(0.0);
        }

        let mut health_regen = 0.0;
        let mut health_drain = thermal_drain;
        if vitals.energy <= 0.0 {
            health_drain += 0.35;
        }
        if vitals.water <= 0.0 {
            health_drain += 0.5;
        }
        if vitals.blood < 2500.0 {
            health_drain += 0.4;
        }

        if health_drain > 0.0 {
            vitals.health = (vitals.health - health_drain * dt_secs).clamp(0.0, MAX_HEALTH);
        } else if vitals.health < MAX_HEALTH
            && vitals.bleeding_sources == 0
            && vitals.blood >= 3500.0
            && vitals.energy >= 350.0
            && vitals.water >= 350.0
        {
            let before = vitals.health;
            vitals.health =
                (vitals.health + self.config.health_regen_per_sec * dt_secs).clamp(0.0, MAX_HEALTH);
            health_regen = (vitals.health - before).max(0.0);
        }

        // 6. Shock accumulation / recovery & unconsciousness
        let prev_shock = vitals.shock;
        if vitals.blood < 2000.0 && vitals.is_alive() {
            let shock_gain = ((2000.0 - vitals.blood) / 2000.0) * 12.0 * dt_secs;
            vitals.shock = (vitals.shock + shock_gain).clamp(0.0, MAX_SHOCK);
        } else if vitals.shock > 0.0 {
            let recovery_mult = if vitals.bleeding_sources == 0 {
                1.0
            } else {
                0.35
            };
            vitals.shock = (vitals.shock
                - self.config.shock_recovery_per_sec * recovery_mult * dt_secs)
                .clamp(0.0, MAX_SHOCK);
        }
        let shock_delta = vitals.shock - prev_shock;

        let alive = vitals.is_alive();
        let unconscious = alive && vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD;

        SurvivalTickOutcome {
            stamina: *stamina,
            sprint_allowed: alive && sprint_allowed,
            bleed_blood_loss,
            blood_regen,
            health_regen,
            shock_delta,
            thermal_stress,
            temperature_c: vitals.temperature_c,
            unconscious,
            alive,
        }
    }

    /// Applies an authoritative consumable, medical treatment, or heat-source ignition action.
    pub fn apply_consumable(
        &self,
        vitals: &mut PlayerVitals,
        stamina: &mut f32,
        effect: ConsumableEffect,
    ) -> ConsumableActionOutcome {
        if !vitals.is_alive() {
            return ConsumableActionOutcome {
                applied: false,
                delta_energy: 0.0,
                delta_water: 0.0,
                delta_blood: 0.0,
                delta_shock: 0.0,
                delta_stamina: 0.0,
                bleeding_stopped: 0,
                heat_source_ignited: false,
                warmth_bonus_c: 0.0,
                heat_duration_secs: 0.0,
                alive: false,
                unconscious: false,
            };
        }

        let prev_energy = vitals.energy;
        let prev_water = vitals.water;
        let prev_blood = vitals.blood;
        let prev_shock = vitals.shock;
        let prev_stamina = stamina.clamp(0.0, MAX_STAMINA);
        *stamina = prev_stamina;

        let mut bleeding_stopped = 0u32;
        let mut heat_source_ignited = false;
        let mut warmth_bonus_c = 0.0;
        let mut heat_duration_secs = 0.0;

        match effect {
            ConsumableEffect::Eat {
                energy,
                water,
                blood,
            } => {
                if energy.is_finite() && energy > 0.0 {
                    vitals.energy = (vitals.energy + energy).clamp(0.0, MAX_ENERGY);
                }
                if water.is_finite() && water > 0.0 {
                    vitals.water = (vitals.water + water).clamp(0.0, MAX_WATER);
                }
                if blood.is_finite() && blood > 0.0 {
                    vitals.blood = (vitals.blood + blood).clamp(0.0, MAX_BLOOD);
                }
            }
            ConsumableEffect::Drink { water } => {
                if water.is_finite() && water > 0.0 {
                    vitals.water = (vitals.water + water).clamp(0.0, MAX_WATER);
                }
            }
            ConsumableEffect::Medical(MedicalAction::Bandage { sources_stopped }) => {
                bleeding_stopped = sources_stopped.min(vitals.bleeding_sources);
                vitals.bleeding_sources = vitals.bleeding_sources.saturating_sub(bleeding_stopped);
            }
            ConsumableEffect::Medical(MedicalAction::SalineBag {
                blood_restored,
                water_restored,
            }) => {
                if blood_restored.is_finite() && blood_restored > 0.0 {
                    vitals.blood = (vitals.blood + blood_restored).clamp(0.0, MAX_BLOOD);
                }
                if water_restored.is_finite() && water_restored > 0.0 {
                    vitals.water = (vitals.water + water_restored).clamp(0.0, MAX_WATER);
                }
            }
            ConsumableEffect::Medical(MedicalAction::Epinephrine {
                shock_reduced,
                stamina_restored,
            }) => {
                if shock_reduced.is_finite() && shock_reduced > 0.0 {
                    vitals.shock = (vitals.shock - shock_reduced).clamp(0.0, MAX_SHOCK);
                }
                if stamina_restored.is_finite() && stamina_restored > 0.0 {
                    *stamina = (*stamina + stamina_restored).clamp(0.0, MAX_STAMINA);
                }
            }
            ConsumableEffect::IgniteHeatSource {
                warmth_c,
                duration_secs,
            } => {
                heat_source_ignited = true;
                warmth_bonus_c = if warmth_c.is_finite() {
                    warmth_c.max(0.0)
                } else {
                    0.0
                };
                heat_duration_secs = if duration_secs.is_finite() {
                    duration_secs.max(0.0)
                } else {
                    0.0
                };
            }
        }

        let alive = vitals.is_alive();
        ConsumableActionOutcome {
            applied: true,
            delta_energy: vitals.energy - prev_energy,
            delta_water: vitals.water - prev_water,
            delta_blood: vitals.blood - prev_blood,
            delta_shock: vitals.shock - prev_shock,
            delta_stamina: *stamina - prev_stamina,
            bleeding_stopped,
            heat_source_ignited,
            warmth_bonus_c,
            heat_duration_secs,
            alive,
            unconscious: alive && vitals.shock >= UNCONSCIOUS_SHOCK_THRESHOLD,
        }
    }
}

#[inline]
fn classify_thermal_stress(temp_c: f32) -> ThermalStress {
    if temp_c < 35.0 {
        ThermalStress::Hypothermia
    } else if temp_c > 38.5 {
        ThermalStress::Hyperthermia
    } else {
        ThermalStress::Normal
    }
}

#[inline]
fn compute_target_core_temp_c(
    env: &WorldEnvironment,
    near_heat_source: bool,
    cfg: &SurvivalConfig,
) -> f32 {
    let ambient_chill = env.ambient_chill_c();
    let heat_offset = if near_heat_source {
        cfg.heat_source_warmth_bonus_c
    } else {
        0.0
    };

    (36.5 - ambient_chill + heat_offset * 0.25).clamp(33.0, 39.5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::{GameDateTime, WeatherState};

    #[test]
    fn metabolism_stamina_bleeding_and_regen_work_deterministically() {
        let engine = SurvivalEngine::default();
        let env = WorldEnvironment::chernarus_plus();
        let mut vitals = PlayerVitals::default();
        let mut stamina = MAX_STAMINA;

        let sprint = engine.step_player(
            &mut vitals,
            &mut stamina,
            &env,
            ActivityLevel::Sprint,
            false,
            2.0,
        );
        assert!(sprint.alive);
        assert!(sprint.sprint_allowed);
        assert!(stamina < MAX_STAMINA);
        assert!(vitals.energy < 600.0);
        assert!(vitals.water < 600.0);

        // Bleeding loses between 0.5 and 2.5 blood/s per source.
        vitals.bleeding_sources = 2;
        let blood_before = vitals.blood;
        let bleed_tick = engine.step_player(
            &mut vitals,
            &mut stamina,
            &env,
            ActivityLevel::Idle,
            false,
            2.0,
        );
        assert!(bleed_tick.bleed_blood_loss >= 2.0 && bleed_tick.bleed_blood_loss <= 10.0);
        assert!(vitals.blood < blood_before);

        // Bandaging stops bleeding, then natural blood + health regen resumes when fed/hydrated.
        let bandage = engine.apply_consumable(&mut vitals, &mut stamina, ConsumableEffect::medical_bandage());
        assert!(bandage.applied);
        assert_eq!(bandage.bleeding_stopped, 2);
        assert_eq!(vitals.bleeding_sources, 0);

        vitals.health = 80.0;
        let blood_mid = vitals.blood;
        let regen_tick = engine.step_player(
            &mut vitals,
            &mut stamina,
            &env,
            ActivityLevel::Idle,
            false,
            4.0,
        );
        assert!(regen_tick.blood_regen > 0.0);
        assert!(regen_tick.health_regen > 0.0);
        assert!(vitals.blood > blood_mid);
        assert!(vitals.health > 80.0);
    }

    #[test]
    fn shock_unconsciousness_thermal_stress_and_consumables() {
        let engine = SurvivalEngine::default();
        let storm_env = WorldEnvironment::new(
            GameDateTime::new(2026, 9, 20, 23, 0, 0.0),
            12.0,
            1.0,
            WeatherState {
                overcast: 1.0,
                fog: 0.4,
                rain: 1.0,
                wind_speed: 18.0,
                wind_dir: 0.0,
                storm: 1.0,
                snowfall: 1.0,
            },
        );
        let mut vitals = PlayerVitals {
            shock: 55.0,
            energy: 200.0,
            water: 200.0,
            ..PlayerVitals::default()
        };
        let mut stamina = 25.0;

        let tick = engine.step_player(
            &mut vitals,
            &mut stamina,
            &storm_env,
            ActivityLevel::Idle,
            false,
            1.0,
        );
        assert!(tick.unconscious);

        let eat = engine.apply_consumable(&mut vitals, &mut stamina, ConsumableEffect::canned_food());
        assert!(eat.applied);
        assert!(eat.delta_energy > 0.0);
        assert!(eat.delta_water > 0.0);
        assert!(eat.delta_blood >= 0.0);

        let epi = engine.apply_consumable(&mut vitals, &mut stamina, ConsumableEffect::epi_pen());
        assert!(epi.applied);
        assert!(!epi.unconscious);
        assert_eq!(stamina, MAX_STAMINA);

        let fire = engine.apply_consumable(&mut vitals, &mut stamina, ConsumableEffect::campfire());
        assert!(fire.applied);
        assert!(fire.heat_source_ignited);
        assert!(fire.warmth_bonus_c > 0.0);

        // Fatal blood drain kills cleanly and disables consumable actions.
        vitals.blood = 1.0;
        vitals.bleeding_sources = 2;
        let dead = engine.step_player(
            &mut vitals,
            &mut stamina,
            &storm_env,
            ActivityLevel::Idle,
            false,
            5.0,
        );
        assert!(!dead.alive);
        assert!(!vitals.is_alive());
        let refused = engine.apply_consumable(&mut vitals, &mut stamina, ConsumableEffect::water_canteen());
        assert!(!refused.applied);
    }

    #[test]
    fn retail_stat_level_exact_le_boundaries_and_tendency_wire_mapping() {
        // Health: <=15 -> 4, <=30 -> 3, <=50 -> 2, <=80 -> 1, >80 -> 0
        assert_eq!(health_stat_level(15.0), STAT_LEVEL_CRITICAL);
        assert_eq!(health_stat_level(15.01), STAT_LEVEL_LOW);
        assert_eq!(health_stat_level(30.0), STAT_LEVEL_LOW);
        assert_eq!(health_stat_level(30.01), STAT_LEVEL_MEDIUM);
        assert_eq!(health_stat_level(50.0), STAT_LEVEL_MEDIUM);
        assert_eq!(health_stat_level(50.01), STAT_LEVEL_HIGH);
        assert_eq!(health_stat_level(80.0), STAT_LEVEL_HIGH);
        assert_eq!(health_stat_level(80.01), STAT_LEVEL_GREAT);

        // Blood: <=3000 -> 4, <=3500 -> 3, <=4000 -> 2, <=4500 -> 1, >4500 -> 0
        assert_eq!(blood_stat_level(3000.0), STAT_LEVEL_CRITICAL);
        assert_eq!(blood_stat_level(3000.1), STAT_LEVEL_LOW);
        assert_eq!(blood_stat_level(3500.0), STAT_LEVEL_LOW);
        assert_eq!(blood_stat_level(3500.1), STAT_LEVEL_MEDIUM);
        assert_eq!(blood_stat_level(4000.0), STAT_LEVEL_MEDIUM);
        assert_eq!(blood_stat_level(4000.1), STAT_LEVEL_HIGH);
        assert_eq!(blood_stat_level(4500.0), STAT_LEVEL_HIGH);
        assert_eq!(blood_stat_level(4500.1), STAT_LEVEL_GREAT);

        // Energy: <=0 -> 4, <=300 -> 3, <=800 -> 2, <=3500 -> 1, >3500 -> 0
        assert_eq!(energy_stat_level(0.0), STAT_LEVEL_CRITICAL);
        assert_eq!(energy_stat_level(0.01), STAT_LEVEL_LOW);
        assert_eq!(energy_stat_level(300.0), STAT_LEVEL_LOW);
        assert_eq!(energy_stat_level(300.01), STAT_LEVEL_MEDIUM);
        assert_eq!(energy_stat_level(800.0), STAT_LEVEL_MEDIUM);
        assert_eq!(energy_stat_level(800.01), STAT_LEVEL_HIGH);
        assert_eq!(energy_stat_level(3500.0), STAT_LEVEL_HIGH);
        assert_eq!(energy_stat_level(3500.01), STAT_LEVEL_GREAT);

        // Water: <=0 -> 4, <=300 -> 3, <=1000 -> 2, <=3500 -> 1, >3500 -> 0
        assert_eq!(water_stat_level(0.0), STAT_LEVEL_CRITICAL);
        assert_eq!(water_stat_level(0.01), STAT_LEVEL_LOW);
        assert_eq!(water_stat_level(300.0), STAT_LEVEL_LOW);
        assert_eq!(water_stat_level(300.01), STAT_LEVEL_MEDIUM);
        assert_eq!(water_stat_level(1000.0), STAT_LEVEL_MEDIUM);
        assert_eq!(water_stat_level(1000.01), STAT_LEVEL_HIGH);
        assert_eq!(water_stat_level(3500.0), STAT_LEVEL_HIGH);
        assert_eq!(water_stat_level(3500.01), STAT_LEVEL_GREAT);

        // DisplayElementTendency 3-bit wire round-trip: 0=steady, 1..=3 up, 4..=6 down
        for signed in -3..=3 {
            let wire = encode_tendency_wire(signed);
            assert_eq!(decode_tendency_wire(wire), signed);
            if signed == 0 {
                assert_eq!(wire, 0);
            } else if signed > 0 {
                assert!((1..=3).contains(&wire));
            } else {
                assert!((4..=6).contains(&wire));
            }
        }
    }

    #[test]
    fn stomach_digestion_absorbs_over_20_to_60s_with_upward_hud_arrows() {
        let engine = SurvivalEngine::default();
        let env = WorldEnvironment::chernarus_plus();
        let mut vitals = PlayerVitals {
            energy: 250.0,
            water: 250.0,
            ..PlayerVitals::default()
        };
        let mut stamina = StaminaHandler::new();
        let mut stomach = StomachDigestion::new();

        let eat = engine.apply_consumable_with_stomach(
            &mut vitals,
            &mut stomach,
            &mut stamina,
            ConsumableEffect::apple(),
        );
        assert!(eat.applied);
        assert!(stomach.is_digesting());
        assert_eq!(vitals.energy, 250.0);
        assert_eq!(vitals.water, 250.0);

        // Step for 10s: energy & water absorb smoothly, HUD emits upward arrows (1..=3).
        let mut saw_up_energy = false;
        let mut saw_up_water = false;
        for _ in 0..10 {
            let tick = engine.step_player_full(
                &mut vitals,
                &mut stamina,
                &mut stomach,
                &env,
                ActivityLevel::Idle,
                false,
                false,
                1.0,
            );
            if (1..=3).contains(&tick.hud_status.energy_tendency) {
                saw_up_energy = true;
            }
            if (1..=3).contains(&tick.hud_status.water_tendency) {
                saw_up_water = true;
            }
        }
        assert!(saw_up_energy);
        assert!(saw_up_water);
        assert!(stomach.is_digesting(), "should still be digesting at 10s");
        assert!(vitals.energy > 280.0);
        assert!(vitals.water > 300.0);

        // Step another 50s (total 60s): stomach finishes digesting and HUD falls back to down arrows (4..=6).
        for _ in 0..50 {
            engine.step_player_full(
                &mut vitals,
                &mut stamina,
                &mut stomach,
                &env,
                ActivityLevel::Idle,
                false,
                false,
                1.0,
            );
        }
        assert!(!stomach.is_digesting());
        let final_tick = engine.step_player_full(
            &mut vitals,
            &mut stamina,
            &mut stomach,
            &env,
            ActivityLevel::Idle,
            false,
            false,
            1.0,
        );
        assert!((4..=6).contains(&final_tick.hud_status.energy_tendency));
        assert!((4..=6).contains(&final_tick.hud_status.water_tendency));

        // Verify bitmask packing matches VirtualHudStatus fields.
        let masks = final_tick.hud_status.to_masks();
        assert_eq!((masks[1] >> 3) & 7, final_tick.hud_status.energy_level);
        assert_eq!(masks[1] & 7, final_tick.hud_status.energy_tendency);
    }

    #[test]
    fn stamina_handler_weight_cap_actions_cooldown_and_stance_regen() {
        let mut light = StaminaHandler::with_weight_kg(4.0);
        assert_eq!(light.stamina_cap, 100.0);

        let heavy = StaminaHandler::with_weight_kg(30.0);
        assert!((heavy.stamina_cap - (100.0 - 24.0 * 1.75)).abs() < 1e-4);
        assert!(heavy.stamina_cap >= STAMINA_MIN_CAP);

        let crushed = StaminaHandler::with_weight_kg(120.0);
        assert_eq!(crushed.stamina_cap, STAMINA_MIN_CAP);

        // Heavy melee drains ~18 and triggers ~1.25s cooldown (no regen while cooldown active).
        let drained = light.consume_melee(true);
        assert!((drained - STAMINA_DRAIN_MELEE_HEAVY).abs() < 1e-4);
        assert!(light.cooldown);
        let after_half_sec = light.stamina;
        light.step(StaminaRegenStance::Standing, 0.5);
        assert_eq!(light.stamina, after_half_sec);
        assert!(light.cooldown);

        // Once 1.25s cooldown elapses, standing regen (~20/s) restores stamina.
        light.step(StaminaRegenStance::Standing, 1.0);
        assert!(!light.cooldown);
        assert!(light.stamina > after_half_sec);

        // Aiming yields 0 regen, walking yields ~12/s.
        let before_aim = light.stamina;
        light.step(StaminaRegenStance::Aiming, 1.0);
        assert_eq!(light.stamina, before_aim);
        light.step(StaminaRegenStance::Walking, 0.5);
        assert!((light.stamina - (before_aim + 6.0).min(100.0)).abs() < 1e-4);

        // Jump + Vault drains, then sprint until exhaustion -> cooldown = true until recovery threshold.
        light.consume_action(StaminaAction::Jump);
        light.consume_action(StaminaAction::Vault);
        for _ in 0..30 {
            if !light.step(StaminaRegenStance::Sprinting, 0.5) {
                break;
            }
        }
        assert_eq!(light.stamina, 0.0);
        assert!(light.cooldown);
        assert!(!light.can_sprint());
        assert_eq!(light.stamina_sync_params(), (0.0, 100.0, true));
        assert_eq!(light.stamina_misc_params(), (1.0, 1.0));
        // Still blocked at 1.0s while recovery cooldown (1.25s) active.
        light.step(StaminaRegenStance::Standing, 1.0);
        assert_eq!(light.stamina, 0.0);
        assert!(light.cooldown);
        let _ = heavy.stamina_sync_params();
    }

    #[test]
    fn virtual_hud_negative_tendency_distinguishes_idle_sprint_and_extreme_drain() {
        let vitals = PlayerVitals::default();
        let mut stomach = StomachDigestion::default();

        // Idle (0.20 / 0.30 burn) -> -1 (wire 4)
        let idle_none = VirtualHudStatus::from_vitals(&vitals, None, ActivityLevel::Idle, 0.2, 0.3);
        let idle_empty =
            VirtualHudStatus::from_vitals(&vitals, Some(&stomach), ActivityLevel::Idle, 0.2, 0.3);
        assert_eq!(idle_none.energy_tendency, 4);
        assert_eq!(idle_none.water_tendency, 4);
        assert_eq!(idle_empty.energy_tendency, 4);
        assert_eq!(idle_empty.water_tendency, 4);

        // Sprint (2.6 * 0.2 = 0.52 / 2.6 * 0.3 = 0.78) -> -2 (wire 5)
        let sprint_none =
            VirtualHudStatus::from_vitals(&vitals, None, ActivityLevel::Sprint, 0.2, 0.3);
        let sprint_empty =
            VirtualHudStatus::from_vitals(&vitals, Some(&stomach), ActivityLevel::Sprint, 0.2, 0.3);
        assert_eq!(sprint_none.energy_tendency, 5);
        assert_eq!(sprint_none.water_tendency, 5);
        assert_eq!(sprint_empty.energy_tendency, 5);
        assert_eq!(sprint_empty.water_tendency, 5);

        // Extreme drain -> -3 (wire 6)
        assert_eq!(stomach.energy_tendency_wire(1.5), 6);
        assert_eq!(stomach.water_tendency_wire(2.1), 6);

        // Positive digestion -> upward arrows (1..=3)
        stomach.feed(200.0, 200.0, 200.0);
        assert!((1..=3).contains(&stomach.energy_tendency_wire(0.52)));
        assert!((1..=3).contains(&stomach.water_tendency_wire(0.78)));
    }

    #[test]
    fn all_six_diseases_blood_compatibility_splint_restraints_and_hud_badges() {
        let mut vitals = PlayerVitals::default();
        let mut med = MedicalStatusState {
            blood_type: BloodType::ANeg,
            ..Default::default()
        };

        // Test blood compatibility + hemolytic shock on AB+ into A-
        assert!(!med.apply_transfusion(&mut vitals, Some(BloodType::ABPos), 500.0));
        assert!(vitals.shock >= 70.0 && vitals.health < 70.0);
        vitals = PlayerVitals::default();
        vitals.blood = 4000.0;
        assert!(med.apply_transfusion(&mut vitals, Some(BloodType::ONeg), 500.0));
        assert_eq!(vitals.blood, 4500.0);

        // Trigger all 6 diseases and verify symptoms & cures.
        for kind in [
            DiseaseKind::Cholera,
            DiseaseKind::Salmonella,
            DiseaseKind::Influenza,
            DiseaseKind::WoundInfection,
            DiseaseKind::Kuru,
            DiseaseKind::ChemicalPoisoning,
        ] {
            med.trigger_disease(kind, 0.5);
        }
        assert!(med.has_any_disease());
        assert_ne!(med.modifier_sync_mask(), 0);
        med.inflict_leg_fracture();
        med.apply_restraint("Handcuffs");
        med.clothing_wetness01 = 0.6;

        let badges = med.hud_badge_bits(1);
        assert_ne!(badges & (1 << 2), 0); // WET
        assert_ne!(badges & (1 << 3), 0); // SICK
        assert_ne!(badges & (1 << 5), 0); // POISONED
        assert_ne!(badges & (1 << 6), 0); // FRACTURE
        assert_eq!((badges >> 9) & 3, 1); // LEGS

        // Disinfect stage-1 wound infection, splint leg, anti-chem antidote, struggle restraint free.
        assert!(med.apply_medicine(&mut vitals, "DisinfectantAlcohol"));
        assert_eq!(med.wound_infection_stage, 0);
        assert!(med.apply_medicine(&mut vitals, "AntiChemInjector"));
        assert_eq!(med.chemical_poisoning_level, 0.0);
        assert!(med.apply_splint());
        assert_eq!(med.broken_legs_state, 2);
        assert!(med.struggle_or_unrestrain(1.0, false));
        assert!(med.restraint_classname.is_none());

        // Step splint & drying near fireplace.
        for _ in 0..65 {
            med.step(&mut vitals, 0.0, true, 0.05, 1.0);
        }
        assert_eq!(med.broken_legs_state, 0);
        assert!(med.clothing_wetness01 < 0.05);
    }
}

#[cfg(test)]
mod exposure_tests {
    use super::*;
    #[test]
    fn collected_blood_preserves_donor_and_recovery_requires_stable_vitals() {
        let mut donor = MedicalStatusState::default();
        donor.blood_type = BloodType::ABPos;
        let mut v = PlayerVitals::default();
        let bag = donor.collect_blood(&mut v);
        assert_eq!(v.blood, 4500.0);
        let mut recipient = MedicalStatusState::default();
        assert!(!recipient.apply_transfusion(&mut v, bag, 500.0));
        assert!(recipient.unconscious(&v, false));
        v.shock = 40.0;
        assert!(recipient.unconscious(&v, true));
        v.shock = 20.0;
        assert!(!recipient.unconscious(&v, true));
        v.blood = 1900.0;
        assert!(recipient.unconscious(&v, true));
        assert!(donor.collect_blood(&mut v).is_none());
    }

    #[test]
    fn ingestion_cooking_and_thermal_protection() {
        let mut m = MedicalStatusState::default();
        m.ingest("HumanSteakMeat_Baked", false, 1.0);
        assert!(m.kuru_active && m.salmonella_level == 0.0);
        for stage in [crate::FoodStageType::Baked, crate::FoodStageType::Boiled, crate::FoodStageType::Dried] {
            m.ingest_with_stage("ChickenBreastMeat", Some(stage), false, 1.0);
            assert_eq!(m.salmonella_level, 0.0);
        }
        m.ingest("CarpFilletMeat", false, 1.0);
        m.ingest("WaterBottle", true, 1.0);
        assert!(m.salmonella_level > 0.0 && m.cholera_level > 0.0);
        let mut v = PlayerVitals::default();
        let mut cold = v;
        m.clothing_wetness01 = 1.0;
        m.step(&mut v, 1.0, false, 0.0, 1.0);
        m.clothing_durability01 = 0.0;
        m.step(&mut cold, 1.0, false, 0.0, 1.0);
        assert!(cold.temperature_c < v.temperature_c);
    }
}
