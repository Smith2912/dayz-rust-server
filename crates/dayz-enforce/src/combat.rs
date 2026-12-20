//! Authoritative ballistic/melee/infected/fall combat damage resolution,
//! armor mitigation, hit-zone multipliers, bleeding/shock rolls, and
//! `UpdateVehicle(36)` `global_health_level` (`0..=4`) + `is_destroyed` helpers.

use crate::{
    player_sim::PlayerVitals,
    survival::{
        STAMINA_DRAIN_MELEE_HEAVY, STAMINA_DRAIN_MELEE_LIGHT, StaminaHandler,
        UNCONSCIOUS_SHOCK_THRESHOLD,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const HEALTH_LEVEL_PRISTINE: i32 = 0;
pub const HEALTH_LEVEL_WORN: i32 = 1;
pub const HEALTH_LEVEL_DAMAGED: i32 = 2;
pub const HEALTH_LEVEL_BADLY_DAMAGED: i32 = 3;
pub const HEALTH_LEVEL_RUINED: i32 = 4;
pub const DEFAULT_MELEE_HIT_REACH_M: f32 = 3.25;
pub const MAX_MELEE_HIT_POS_OFFSET_M: f32 = 2.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HitZone {
    Head,
    Torso,
    LeftArm,
    RightArm,
    LeftLeg,
    RightLeg,
}

impl HitZone {
    /// Returns DayZ hit-zone damage multiplier (`Head` 2.5x, `Torso` 1.0x, limbs 0.6x).
    #[inline]
    pub const fn multiplier(self) -> f32 {
        match self {
            Self::Head => 2.5,
            Self::Torso => 1.0,
            Self::LeftArm | Self::RightArm | Self::LeftLeg | Self::RightLeg => 0.6,
        }
    }

    /// Returns default bleeding weight factor for the hit zone.
    #[inline]
    pub const fn bleed_factor(self) -> f32 {
        match self {
            Self::Head => 0.9,
            Self::Torso => 1.0,
            Self::LeftArm | Self::RightArm | Self::LeftLeg | Self::RightLeg => 0.7,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DamageType {
    Ballistic,
    Melee,
    InfectedAttack,
    Fall,
    Bleed,
    Explosion,
    Fire,
    Chemical,
    Drowning,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BallisticProfile {
    pub base_health_damage: f32,
    pub base_blood_damage: f32,
    pub base_shock_damage: f32,
    pub effective_range_m: f32,
    pub min_falloff_fraction: f32,
    pub bleed_probability: f32,
}

impl BallisticProfile {
    pub const fn rifle_556() -> Self {
        Self {
            base_health_damage: 65.0,
            base_blood_damage: 140.0,
            base_shock_damage: 55.0,
            effective_range_m: 450.0,
            min_falloff_fraction: 0.25,
            bleed_probability: 0.75,
        }
    }

    pub const fn pistol_9mm() -> Self {
        Self {
            base_health_damage: 34.0,
            base_blood_damage: 75.0,
            base_shock_damage: 30.0,
            effective_range_m: 150.0,
            min_falloff_fraction: 0.20,
            bleed_probability: 0.55,
        }
    }

    pub fn falloff_factor(&self, distance_m: f32) -> f32 {
        compute_distance_falloff(
            distance_m,
            self.effective_range_m,
            self.min_falloff_fraction,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeleeProfile {
    pub health_damage: f32,
    pub blood_damage: f32,
    pub shock_damage: f32,
    pub bleed_probability: f32,
}

impl MeleeProfile {
    pub const fn light_punch() -> Self {
        Self {
            health_damage: 6.0,
            blood_damage: 5.0,
            shock_damage: 14.0,
            bleed_probability: 0.05,
        }
    }

    pub const fn heavy_punch() -> Self {
        Self {
            health_damage: 14.0,
            blood_damage: 25.0,
            shock_damage: 28.0,
            bleed_probability: 0.15,
        }
    }

    pub const fn knife_slash() -> Self {
        Self {
            health_damage: 24.0,
            blood_damage: 80.0,
            shock_damage: 16.0,
            bleed_probability: 0.80,
        }
    }

    pub const fn blunt_heavy() -> Self {
        Self {
            health_damage: 32.0,
            blood_damage: 40.0,
            shock_damage: 46.0,
            bleed_probability: 0.35,
        }
    }

    pub const fn infected_swipe() -> Self {
        Self {
            health_damage: 18.0,
            blood_damage: 60.0,
            shock_damage: 18.0,
            bleed_probability: 0.45,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MeleeAttackKind {
    Light,
    Heavy,
    Finisher,
}

impl MeleeAttackKind {
    /// Maps retail `INPUT_UDT_MELEE_TARGET(5)` `finisher_type` (`0=light`, `1=heavy`, `>=2=finisher`).
    pub const fn from_finisher_type(finisher_type: i32) -> Self {
        if finisher_type >= 2 {
            Self::Finisher
        } else if finisher_type == 1 {
            Self::Heavy
        } else {
            Self::Light
        }
    }

    pub const fn is_heavy(self) -> bool {
        !matches!(self, Self::Light)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeleeWeaponSpec {
    pub is_sharp: bool,
    pub reach_m: f32,
    pub light_profile: MeleeProfile,
    pub heavy_profile: MeleeProfile,
    pub finisher_profile: MeleeProfile,
    pub light_stamina_cost: f32,
    pub heavy_stamina_cost: f32,
}

impl MeleeWeaponSpec {
    pub const fn unarmed_fists() -> Self {
        Self {
            is_sharp: false,
            reach_m: DEFAULT_MELEE_HIT_REACH_M,
            light_profile: MeleeProfile::light_punch(),
            heavy_profile: MeleeProfile::heavy_punch(),
            finisher_profile: MeleeProfile {
                health_damage: 40.0,
                blood_damage: 40.0,
                shock_damage: 55.0,
                bleed_probability: 0.25,
            },
            light_stamina_cost: STAMINA_DRAIN_MELEE_LIGHT,
            heavy_stamina_cost: STAMINA_DRAIN_MELEE_HEAVY,
        }
    }

    pub fn from_weapon_classname(weapon: Option<&str>) -> Self {
        let Some(name) = weapon.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::unarmed_fists();
        };
        with_lower_ascii(name, |lower| {
            if lower.contains("axe") || lower.contains("hatchet") || lower.contains("pickaxe") {
                Self {
                    is_sharp: true,
                    reach_m: 3.5,
                    light_profile: MeleeProfile {
                        health_damage: 22.0,
                        blood_damage: 55.0,
                        shock_damage: 18.0,
                        bleed_probability: 0.65,
                    },
                    heavy_profile: MeleeProfile {
                        health_damage: 38.0,
                        blood_damage: 95.0,
                        shock_damage: 32.0,
                        bleed_probability: 0.85,
                    },
                    finisher_profile: MeleeProfile {
                        health_damage: 110.0,
                        blood_damage: 140.0,
                        shock_damage: 50.0,
                        bleed_probability: 0.95,
                    },
                    light_stamina_cost: STAMINA_DRAIN_MELEE_LIGHT,
                    heavy_stamina_cost: STAMINA_DRAIN_MELEE_HEAVY,
                }
            } else if lower.contains("knife")
                || lower.contains("machete")
                || lower.contains("sword")
                || lower.contains("cleaver")
                || lower.contains("kukri")
                || lower.contains("bayonet")
                || lower.contains("sickle")
                || lower.contains("scythe")
                || lower.contains("jambiya")
                || lower.contains("akinaka")
                || lower.contains("scimitar")
                || lower.contains("fange")
                || lower.contains("doner")
                || lower.contains("screwdriver")
                || lower.contains("hayhook")
                || lower.contains("pitchfork")
                || lower.contains("spear")
                || lower.contains("farminghoe")
                || lower.contains("handsaw")
                || lower.contains("hacksaw")
                || lower.contains("canopener")
                || lower.contains("barbedbaseballbat")
                || lower.contains("nailedbaseballbat")
            {
                Self {
                    is_sharp: true,
                    reach_m: 3.35,
                    light_profile: MeleeProfile {
                        health_damage: 16.0,
                        blood_damage: 45.0,
                        shock_damage: 12.0,
                        bleed_probability: 0.55,
                    },
                    heavy_profile: MeleeProfile::knife_slash(),
                    finisher_profile: MeleeProfile {
                        health_damage: 100.0,
                        blood_damage: 120.0,
                        shock_damage: 40.0,
                        bleed_probability: 0.95,
                    },
                    light_stamina_cost: STAMINA_DRAIN_MELEE_LIGHT,
                    heavy_stamina_cost: STAMINA_DRAIN_MELEE_HEAVY,
                }
            } else if lower.contains("sledge")
                || lower.contains("crowbar")
                || lower.contains("pipe")
                || lower.contains("bat")
                || lower.contains("hammer")
                || lower.contains("wrench")
                || lower.contains("shovel")
            {
                Self {
                    is_sharp: false,
                    reach_m: 3.5,
                    light_profile: MeleeProfile {
                        health_damage: 18.0,
                        blood_damage: 20.0,
                        shock_damage: 26.0,
                        bleed_probability: 0.15,
                    },
                    heavy_profile: MeleeProfile::blunt_heavy(),
                    finisher_profile: MeleeProfile {
                        health_damage: 100.0,
                        blood_damage: 60.0,
                        shock_damage: 75.0,
                        bleed_probability: 0.50,
                    },
                    light_stamina_cost: STAMINA_DRAIN_MELEE_LIGHT,
                    heavy_stamina_cost: STAMINA_DRAIN_MELEE_HEAVY,
                }
            } else {
                Self {
                    is_sharp: false,
                    reach_m: DEFAULT_MELEE_HIT_REACH_M,
                    light_profile: MeleeProfile {
                        health_damage: 10.0,
                        blood_damage: 12.0,
                        shock_damage: 18.0,
                        bleed_probability: 0.10,
                    },
                    heavy_profile: MeleeProfile {
                        health_damage: 20.0,
                        blood_damage: 25.0,
                        shock_damage: 32.0,
                        bleed_probability: 0.20,
                    },
                    finisher_profile: MeleeProfile {
                        health_damage: 60.0,
                        blood_damage: 45.0,
                        shock_damage: 60.0,
                        bleed_probability: 0.35,
                    },
                    light_stamina_cost: STAMINA_DRAIN_MELEE_LIGHT,
                    heavy_stamina_cost: STAMINA_DRAIN_MELEE_HEAVY,
                }
            }
        })
    }

    pub const fn profile_for(self, kind: MeleeAttackKind) -> MeleeProfile {
        match kind {
            MeleeAttackKind::Light => self.light_profile,
            MeleeAttackKind::Heavy => self.heavy_profile,
            MeleeAttackKind::Finisher => self.finisher_profile,
        }
    }

    pub const fn stamina_cost_for(self, kind: MeleeAttackKind) -> f32 {
        if kind.is_heavy() {
            self.heavy_stamina_cost
        } else {
            self.light_stamina_cost
        }
    }
}

/// Zero-allocation stack-buffered ASCII lowercasing for weapon classnames (`<= 96` bytes).
#[inline]
fn with_lower_ascii<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    let bytes = s.as_bytes();
    if bytes.len() <= 96 {
        let mut buf = [0u8; 96];
        let mut needs_lower = false;
        for (dst, &b) in buf.iter_mut().zip(bytes.iter()) {
            if b.is_ascii_uppercase() {
                needs_lower = true;
                *dst = b + 32;
            } else {
                *dst = b;
            }
        }
        if !needs_lower {
            return f(s);
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..bytes.len()]) {
            return f(lower);
        }
    }
    let owned = s.to_ascii_lowercase();
    f(&owned)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ArmorProfile {
    pub head_mitigation: f32,
    pub torso_mitigation: f32,
    pub limb_mitigation: f32,
    pub shock_mitigation: f32,
    pub armor_durability01: f32,
}

impl Default for ArmorProfile {
    fn default() -> Self {
        Self::none()
    }
}

impl ArmorProfile {
    pub const fn none() -> Self {
        Self {
            head_mitigation: 0.0,
            torso_mitigation: 0.0,
            limb_mitigation: 0.0,
            shock_mitigation: 0.0,
            armor_durability01: 0.0,
        }
    }

    pub const fn plate_carrier_and_helmet() -> Self {
        Self {
            head_mitigation: 0.72,
            torso_mitigation: 0.65,
            limb_mitigation: 0.10,
            shock_mitigation: 0.50,
            armor_durability01: 1.0,
        }
    }

    pub const fn stab_vest() -> Self {
        Self {
            head_mitigation: 0.0,
            torso_mitigation: 0.40,
            limb_mitigation: 0.0,
            shock_mitigation: 0.25,
            armor_durability01: 1.0,
        }
    }

    #[inline]
    fn zone_mitigation(&self, zone: HitZone) -> f32 {
        match zone {
            HitZone::Head => self.head_mitigation,
            HitZone::Torso => self.torso_mitigation,
            HitZone::LeftArm | HitZone::RightArm | HitZone::LeftLeg | HitZone::RightLeg => {
                self.limb_mitigation
            }
        }
    }

    #[inline(always)]
    fn effective_mitigation_for_base(&self, base_zone: f32) -> (f32, f32) {
        let dur_raw = self.armor_durability01;
        if !is_pos_finite(dur_raw) {
            return (0.0, 0.0);
        }
        let dur_scale = 0.4 + 0.6 * dur_raw.min(1.0);
        let health_mit = sanitize_unit_clamp(base_zone, 0.95) * dur_scale;
        let shock_mit = sanitize_unit_clamp(self.shock_mitigation, 0.95) * dur_scale;
        (health_mit, shock_mit)
    }

    /// Returns effective `(health_mitigation, shock_mitigation)` for `zone`.
    #[inline]
    pub fn effective_mitigation(&self, zone: HitZone) -> (f32, f32) {
        self.effective_mitigation_for_base(self.zone_mitigation(zone))
    }

    #[inline(always)]
    fn degrade_with_base(&mut self, base_zone: f32, raw_damage: f32) {
        if self.armor_durability01 > 0.0 && raw_damage > 0.0 && base_zone > 0.0 {
            let wear = (raw_damage * 0.0025).clamp(0.01, 0.35);
            self.armor_durability01 = (self.armor_durability01 - wear).clamp(0.0, 1.0);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HitDamageRequest {
    pub attacker_net_id: Option<u32>,
    pub target_net_id: u32,
    pub hit_zone: HitZone,
    pub damage_type: DamageType,
    pub base_health_damage: f32,
    pub base_blood_damage: f32,
    pub base_shock_damage: f32,
    pub distance_m: f32,
    pub effective_range_m: f32,
    pub min_falloff_fraction: f32,
    pub bleed_probability: f32,
    #[serde(default)]
    pub armor_penetration: f32,
    pub deterministic_seed: u64,
}

impl HitDamageRequest {
    #[inline]
    pub const fn from_ballistic(
        attacker_net_id: Option<u32>,
        target_net_id: u32,
        hit_zone: HitZone,
        profile: BallisticProfile,
        distance_m: f32,
        deterministic_seed: u64,
    ) -> Self {
        Self {
            attacker_net_id,
            target_net_id,
            hit_zone,
            damage_type: DamageType::Ballistic,
            base_health_damage: profile.base_health_damage,
            base_blood_damage: profile.base_blood_damage,
            base_shock_damage: profile.base_shock_damage,
            distance_m,
            effective_range_m: profile.effective_range_m,
            min_falloff_fraction: profile.min_falloff_fraction,
            bleed_probability: profile.bleed_probability,
            armor_penetration: 0.0,
            deterministic_seed,
        }
    }

    #[inline]
    pub const fn from_melee(
        attacker_net_id: Option<u32>,
        target_net_id: u32,
        hit_zone: HitZone,
        damage_type: DamageType,
        profile: MeleeProfile,
        deterministic_seed: u64,
    ) -> Self {
        Self {
            attacker_net_id,
            target_net_id,
            hit_zone,
            damage_type,
            base_health_damage: profile.health_damage,
            base_blood_damage: profile.blood_damage,
            base_shock_damage: profile.shock_damage,
            distance_m: 0.0,
            effective_range_m: 0.0,
            min_falloff_fraction: 1.0,
            bleed_probability: profile.bleed_probability,
            armor_penetration: 0.0,
            deterministic_seed,
        }
    }

    #[inline]
    pub const fn from_explosion(
        attacker_net_id: Option<u32>,
        target_net_id: u32,
        distance_m: f32,
        blast_radius_m: f32,
        base_health_damage: f32,
        deterministic_seed: u64,
    ) -> Self {
        Self {
            attacker_net_id,
            target_net_id,
            hit_zone: HitZone::Torso,
            damage_type: DamageType::Explosion,
            base_health_damage,
            base_blood_damage: base_health_damage * 1.2,
            base_shock_damage: base_health_damage * 0.75,
            distance_m,
            effective_range_m: blast_radius_m,
            min_falloff_fraction: 0.05,
            bleed_probability: 0.65,
            armor_penetration: 0.0,
            deterministic_seed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HitDamageOutcome {
    pub hit_zone: HitZone,
    pub damage_type: DamageType,
    pub distance_falloff: f32,
    pub armor_mitigation: f32,
    pub health_damage_applied: f32,
    pub blood_damage_applied: f32,
    pub shock_damage_applied: f32,
    pub bleeding_added: u32,
    pub remaining_health: f32,
    pub global_health_level: i32,
    pub is_destroyed: bool,
    pub unconscious: bool,
    pub killed: bool,
}

/// Maps `(health, max_health)` to exact DayZ `UpdateVehicle(36)` `globalHealthLevel`
/// (`0` = Pristine, `1` = Worn, `2` = Damaged, `3` = BadlyDamaged, `4` = Ruined)
/// paired with `is_destroyed`.
#[inline]
pub fn health_level_0_to_4(health: f32, max_health: f32) -> (i32, bool) {
    if !is_pos_finite(health) || !is_pos_finite(max_health) {
        return (HEALTH_LEVEL_RUINED, true);
    }
    let ratio = (health / max_health).min(1.0);
    let level = i32::from(ratio < 0.70) + i32::from(ratio < 0.50) + i32::from(ratio < 0.30);
    (level, false)
}

#[cold]
#[inline(never)]
fn dead_hit_outcome(hit_zone: HitZone, damage_type: DamageType) -> HitDamageOutcome {
    HitDamageOutcome {
        hit_zone,
        damage_type,
        distance_falloff: 0.0,
        armor_mitigation: 0.0,
        health_damage_applied: 0.0,
        blood_damage_applied: 0.0,
        shock_damage_applied: 0.0,
        bleeding_added: 0,
        remaining_health: 0.0,
        global_health_level: HEALTH_LEVEL_RUINED,
        is_destroyed: true,
        unconscious: false,
        killed: false,
    }
}

/// Resolves an authoritative hit against a player (`PlayerVitals` + mutable `ArmorProfile`).
#[inline(always)]
pub fn resolve_hit_against_player(
    vitals: &mut PlayerVitals,
    armor: &mut ArmorProfile,
    req: &HitDamageRequest,
) -> HitDamageOutcome {
    if !vitals.is_alive() {
        return dead_hit_outcome(req.hit_zone, req.damage_type);
    }

    let prev_health = vitals.health;
    let prev_blood = vitals.blood;
    let prev_shock = vitals.shock;

    // Start the independent deterministic bleed RNG early so its integer multiplies
    // overlap with the FP damage/falloff pipeline (zero extra critical-path latency).
    let raw_bleed_prob = sanitize_unit_clamp(req.bleed_probability, 1.0);
    let bleed_roll = if raw_bleed_prob > 0.0 {
        deterministic_unit_f32(req.deterministic_seed, req.target_net_id)
    } else {
        1.0
    };

    let (zone_mult, bleed_factor, base_zone) = match req.hit_zone {
        HitZone::Head => (2.5f32, 0.9f32, armor.head_mitigation),
        HitZone::Torso => (1.0f32, 1.0f32, armor.torso_mitigation),
        HitZone::LeftArm | HitZone::RightArm | HitZone::LeftLeg | HitZone::RightLeg => {
            (0.6f32, 0.7f32, armor.limb_mitigation)
        }
    };

    let falloff = if matches!(req.damage_type, DamageType::Ballistic | DamageType::Explosion) {
        compute_distance_falloff(
            req.distance_m,
            req.effective_range_m,
            req.min_falloff_fraction,
        )
    } else {
        1.0
    };

    let armor_applies = matches!(
        req.damage_type,
        DamageType::Ballistic
            | DamageType::Melee
            | DamageType::InfectedAttack
            | DamageType::Explosion
    );
    let (health_mit, shock_mit) = if armor_applies {
        let (hm, sm) = armor.effective_mitigation_for_base(base_zone);
        match req.damage_type {
            DamageType::Ballistic => {
                let ap = sanitize_unit_clamp(req.armor_penetration, 0.95);
                (hm * (1.0 - ap), sm * (1.0 - ap * 0.75))
            }
            DamageType::Explosion => (hm * 0.5, sm * 0.5),
            _ => (hm, sm),
        }
    } else {
        (0.0, 0.0)
    };

    let zf = zone_mult * falloff;
    let raw_health = sanitize_non_negative(req.base_health_damage) * zf;
    let raw_blood = sanitize_non_negative(req.base_blood_damage) * (bleed_factor * falloff);
    let raw_shock = sanitize_non_negative(req.base_shock_damage) * zf;

    let health_dmg = raw_health * (1.0 - health_mit);
    let blood_dmg = raw_blood * (1.0 - health_mit * 0.8);
    let shock_dmg = raw_shock * (1.0 - shock_mit);

    if armor_applies {
        armor.degrade_with_base(base_zone, raw_health);
    }

    let new_health = (prev_health - health_dmg).clamp(0.0, 100.0);
    let new_blood = (prev_blood - blood_dmg).clamp(0.0, 5000.0);
    let new_shock = (prev_shock + shock_dmg).clamp(0.0, 100.0);
    vitals.health = new_health;
    vitals.blood = new_blood;
    vitals.shock = new_shock;

    let alive = (new_health > 0.0) & (new_blood > 0.0);
    let effective_bleed_prob = raw_bleed_prob * (1.0 - health_mit * 0.75);
    // `bleed_roll >= 0.0` always (and `1.0` when `raw_bleed_prob == 0.0`), so
    // `bleed_roll < effective_bleed_prob` implies `effective_bleed_prob > 0.0`.
    let bleeding_added = u32::from(alive & (bleed_roll < effective_bleed_prob));
    vitals.bleeding_sources = vitals.bleeding_sources.saturating_add(bleeding_added);

    let live_level = i32::from(new_health < 70.0)
        + i32::from(new_health < 50.0)
        + i32::from(new_health < 30.0);
    let global_health_level = if alive {
        live_level
    } else {
        HEALTH_LEVEL_RUINED
    };

    HitDamageOutcome {
        hit_zone: req.hit_zone,
        damage_type: req.damage_type,
        distance_falloff: falloff,
        armor_mitigation: health_mit,
        health_damage_applied: (prev_health - new_health).max(0.0),
        blood_damage_applied: (prev_blood - new_blood).max(0.0),
        shock_damage_applied: (new_shock - prev_shock).max(0.0),
        bleeding_added,
        remaining_health: new_health,
        global_health_level,
        is_destroyed: !alive,
        unconscious: alive && new_shock >= UNCONSCIOUS_SHOCK_THRESHOLD,
        killed: !alive,
    }
}

/// Resolves an authoritative hit against an Infected/Animal/Entity health pool.
pub fn resolve_hit_on_creature(
    health: &mut f32,
    max_health: f32,
    armor: &ArmorProfile,
    req: &HitDamageRequest,
) -> HitDamageOutcome {
    let was_alive = health.is_finite() && *health > 0.0 && max_health.is_finite() && max_health > 0.0;
    if !was_alive {
        *health = 0.0;
        return HitDamageOutcome {
            hit_zone: req.hit_zone,
            damage_type: req.damage_type,
            distance_falloff: 0.0,
            armor_mitigation: 0.0,
            health_damage_applied: 0.0,
            blood_damage_applied: 0.0,
            shock_damage_applied: 0.0,
            bleeding_added: 0,
            remaining_health: 0.0,
            global_health_level: HEALTH_LEVEL_RUINED,
            is_destroyed: true,
            unconscious: false,
            killed: false,
        };
    }

    let falloff = match req.damage_type {
        DamageType::Ballistic | DamageType::Explosion => compute_distance_falloff(
            req.distance_m,
            req.effective_range_m,
            req.min_falloff_fraction,
        ),
        DamageType::Melee
        | DamageType::InfectedAttack
        | DamageType::Fall
        | DamageType::Bleed
        | DamageType::Fire
        | DamageType::Chemical
        | DamageType::Drowning => 1.0,
    };
    let (health_mit, _) = armor.effective_mitigation(req.hit_zone);
    let raw_health = sanitize_non_negative(req.base_health_damage) * req.hit_zone.multiplier() * falloff;
    let applied = raw_health * (1.0 - health_mit);

    let prev = *health;
    *health = (*health - applied).clamp(0.0, max_health);
    let (global_health_level, is_destroyed) = health_level_0_to_4(*health, max_health);

    HitDamageOutcome {
        hit_zone: req.hit_zone,
        damage_type: req.damage_type,
        distance_falloff: falloff,
        armor_mitigation: health_mit,
        health_damage_applied: (prev - *health).max(0.0),
        blood_damage_applied: 0.0,
        shock_damage_applied: 0.0,
        bleeding_added: 0,
        remaining_health: *health,
        global_health_level,
        is_destroyed,
        unconscious: false,
        killed: was_alive && is_destroyed,
    }
}

/// Outcome of resolving a hit against a PvE creature (Infected or Wildlife).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PveKillOutcome {
    pub creature_id: u64,
    pub damage: HitDamageOutcome,
    pub killed: bool,
    pub loot_drop_eligible: bool,
}

/// Resolves an authoritative PvE hit against a creature health pool and reports kill/loot eligibility.
pub fn resolve_pve_creature_hit(
    creature_id: u64,
    health: &mut f32,
    max_health: f32,
    armor: &ArmorProfile,
    req: &HitDamageRequest,
) -> PveKillOutcome {
    let damage = resolve_hit_on_creature(health, max_health, armor, req);
    PveKillOutcome {
        creature_id,
        damage,
        killed: damage.killed,
        loot_drop_eligible: damage.killed && damage.is_destroyed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MeleeRejectReason {
    InvalidCoords,
    AttackerIncapacitated,
    InvalidTarget,
    SelfHit,
    TargetOutOfReach,
    HitPosOutOfReach,
    HitPosDetachedFromTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeleeHitValidationInput {
    pub attacker_id: u64,
    pub attacker_alive: bool,
    pub attacker_unconscious: bool,
    pub attacker_pos: [f32; 3],
    pub target_id: u64,
    pub target_pos: [f32; 3],
    pub hit_pos: [f32; 3],
    pub hit_zone: HitZone,
    pub attack_kind: MeleeAttackKind,
    pub max_reach_m: f32,
    pub deterministic_seed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MeleeResolutionOutcome {
    pub accepted: bool,
    pub reject_reason: Option<MeleeRejectReason>,
    pub effective_attack_kind: MeleeAttackKind,
    pub stamina_cost: f32,
    pub stamina_remaining: f32,
    pub stamina_cooldown: bool,
    pub distance_m: f32,
    pub damage: Option<HitDamageOutcome>,
}

/// Maps relative vertical impact offset (`hit_pos.y - target_pos.y`) into a `HitZone`.
#[inline]
pub fn hit_zone_from_relative_height(dy: f32) -> HitZone {
    if !dy.is_finite() {
        HitZone::Torso
    } else if dy >= 1.45 {
        HitZone::Head
    } else if dy >= 0.85 {
        HitZone::Torso
    } else {
        HitZone::LeftLeg
    }
}

/// Resolves `HitZone` from `INPUT_UDT_MELEE_TARGET(5)` `hit_zone_idx` with height-based fallback.
#[inline]
pub fn hit_zone_from_index(
    hit_zone_idx: i32,
    hit_pos: Option<[f32; 3]>,
    target_pos: [f32; 3],
) -> HitZone {
    match hit_zone_idx {
        1 => HitZone::Head,
        2 => HitZone::LeftArm,
        3 => HitZone::RightArm,
        4 => HitZone::LeftLeg,
        5 => HitZone::RightLeg,
        0 => {
            if let Some(hp) = hit_pos {
                hit_zone_from_relative_height(hp[1] - target_pos[1])
            } else {
                HitZone::Torso
            }
        }
        _ => {
            if let Some(hp) = hit_pos {
                hit_zone_from_relative_height(hp[1] - target_pos[1])
            } else {
                HitZone::Torso
            }
        }
    }
}

/// Explicit melee targets must be in the attacker's forward half-plane.
pub fn melee_target_in_front(attacker: [f32; 3], yaw: f32, target: [f32; 3]) -> bool {
    let (sin, cos) = yaw.sin_cos();
    let forward = (target[0] - attacker[0]) * sin + (target[2] - attacker[2]) * cos;
    forward.is_finite() && forward >= -f32::EPSILON * DEFAULT_MELEE_HIT_REACH_M
}

/// Validates reach from synchronized `attacker_pos` to `target_pos` and `hit_pos`
/// (with `~3.0–3.5m` tolerance for latency/bounding radius).
pub fn validate_melee_hit_reach(
    attacker_pos: [f32; 3],
    target_pos: [f32; 3],
    hit_pos: [f32; 3],
    max_reach_m: f32,
) -> Result<f32, MeleeRejectReason> {
    if attacker_pos.iter().any(|v| !v.is_finite())
        || target_pos.iter().any(|v| !v.is_finite())
        || hit_pos.iter().any(|v| !v.is_finite())
        || !max_reach_m.is_finite()
        || max_reach_m <= 0.0
    {
        return Err(MeleeRejectReason::InvalidCoords);
    }

    let target_dist = dist_3d(attacker_pos, target_pos);
    if target_dist > max_reach_m {
        return Err(MeleeRejectReason::TargetOutOfReach);
    }

    let attacker_chest = [attacker_pos[0], attacker_pos[1] + 1.2, attacker_pos[2]];
    let hit_dist_from_feet = dist_3d(attacker_pos, hit_pos);
    let hit_dist_from_chest = dist_3d(attacker_chest, hit_pos);
    if hit_dist_from_feet.min(hit_dist_from_chest) > max_reach_m {
        return Err(MeleeRejectReason::HitPosOutOfReach);
    }

    let target_center = [target_pos[0], target_pos[1] + 1.0, target_pos[2]];
    let hit_offset_from_feet = dist_3d(target_pos, hit_pos);
    let hit_offset_from_center = dist_3d(target_center, hit_pos);
    if hit_offset_from_feet.min(hit_offset_from_center) > MAX_MELEE_HIT_POS_OFFSET_M {
        return Err(MeleeRejectReason::HitPosDetachedFromTarget);
    }

    Ok(target_dist)
}

fn precheck_melee_input(
    input: &MeleeHitValidationInput,
    weapon_reach_m: f32,
) -> Result<f32, MeleeRejectReason> {
    if !input.attacker_alive || input.attacker_unconscious {
        return Err(MeleeRejectReason::AttackerIncapacitated);
    }
    if input.target_id == 0 {
        return Err(MeleeRejectReason::InvalidTarget);
    }
    if input.attacker_id == input.target_id {
        return Err(MeleeRejectReason::SelfHit);
    }
    let reach = if input.max_reach_m.is_finite() && input.max_reach_m > 0.0 {
        input.max_reach_m
    } else {
        weapon_reach_m
    };
    validate_melee_hit_reach(input.attacker_pos, input.target_pos, input.hit_pos, reach)
}

/// Validates & resolves an unarmed or weapon melee strike against an infected/wildlife `DayZCreature`,
/// integrating stamina cost (`light ~8`, `heavy ~18` + cooldown) with `StaminaHandler`.
pub fn resolve_melee_attack_against_creature(
    stamina: &mut StaminaHandler,
    weapon_classname: Option<&str>,
    input: &MeleeHitValidationInput,
    creature_health: &mut f32,
    creature_max_health: f32,
    creature_armor: &ArmorProfile,
) -> MeleeResolutionOutcome {
    let spec = MeleeWeaponSpec::from_weapon_classname(weapon_classname);
    let dist_m = match precheck_melee_input(input, spec.reach_m) {
        Ok(d) => d,
        Err(reason) => {
            return MeleeResolutionOutcome {
                accepted: false,
                reject_reason: Some(reason),
                effective_attack_kind: input.attack_kind,
                stamina_cost: 0.0,
                stamina_remaining: stamina.stamina,
                stamina_cooldown: stamina.cooldown,
                distance_m: 0.0,
                damage: None,
            };
        }
    };

    let effective_kind = if input.attack_kind.is_heavy() && stamina.stamina <= 0.0 {
        MeleeAttackKind::Light
    } else {
        input.attack_kind
    };
    let stamina_cost = stamina.consume_melee(effective_kind.is_heavy());
    let mut profile = spec.profile_for(effective_kind);
    if weapon_classname.is_none() {
        profile.health_damage *= 1.6;
        profile.shock_damage *= 1.25;
    }
    let req = HitDamageRequest::from_melee(
        Some(input.attacker_id.min(u32::MAX as u64) as u32),
        input.target_id.min(u32::MAX as u64) as u32,
        input.hit_zone,
        DamageType::Melee,
        profile,
        input.deterministic_seed,
    );
    let damage = resolve_hit_on_creature(creature_health, creature_max_health, creature_armor, &req);
    MeleeResolutionOutcome {
        accepted: true,
        reject_reason: None,
        effective_attack_kind: effective_kind,
        stamina_cost,
        stamina_remaining: stamina.stamina,
        stamina_cooldown: stamina.cooldown,
        distance_m: dist_m,
        damage: Some(damage),
    }
}

/// Validates & resolves an unarmed or weapon melee strike against another player (`PlayerBase`),
/// applying hit-zone health/shock damage, bleed chance, armor mitigation, and `StaminaHandler` drain.
pub fn resolve_melee_attack_against_player(
    stamina: &mut StaminaHandler,
    weapon_classname: Option<&str>,
    input: &MeleeHitValidationInput,
    target_vitals: &mut PlayerVitals,
    target_armor: &mut ArmorProfile,
) -> MeleeResolutionOutcome {
    let spec = MeleeWeaponSpec::from_weapon_classname(weapon_classname);
    let dist_m = match precheck_melee_input(input, spec.reach_m) {
        Ok(d) => d,
        Err(reason) => {
            return MeleeResolutionOutcome {
                accepted: false,
                reject_reason: Some(reason),
                effective_attack_kind: input.attack_kind,
                stamina_cost: 0.0,
                stamina_remaining: stamina.stamina,
                stamina_cooldown: stamina.cooldown,
                distance_m: 0.0,
                damage: None,
            };
        }
    };

    let effective_kind = if input.attack_kind.is_heavy() && stamina.stamina <= 0.0 {
        MeleeAttackKind::Light
    } else {
        input.attack_kind
    };
    let stamina_cost = stamina.consume_melee(effective_kind.is_heavy());
    let mut profile = spec.profile_for(effective_kind);
    if weapon_classname.is_none() {
        profile.health_damage *= 1.6;
        profile.shock_damage *= 1.25;
    }
    let req = HitDamageRequest::from_melee(
        Some(input.attacker_id.min(u32::MAX as u64) as u32),
        input.target_id.min(u32::MAX as u64) as u32,
        input.hit_zone,
        DamageType::Melee,
        profile,
        input.deterministic_seed,
    );
    let damage = resolve_hit_against_player(target_vitals, target_armor, &req);
    MeleeResolutionOutcome {
        accepted: true,
        reject_reason: None,
        effective_attack_kind: effective_kind,
        stamina_cost,
        stamina_remaining: stamina.stamina,
        stamina_cooldown: stamina.cooldown,
        distance_m: dist_m,
        damage: Some(damage),
    }
}

#[inline]
fn dist_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Outcome of resolving an authoritative PvP hit against a live player.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PvpHitOutcome {
    pub attacker_uid: Option<String>,
    pub victim_uid: String,
    pub damage: HitDamageOutcome,
    pub victim_alive: bool,
    pub victim_unconscious: bool,
    pub killed: bool,
}

#[inline(always)]
fn is_pos_finite(v: f32) -> bool {
    v.to_bits().wrapping_sub(1) < 0x7f7f_ffff
}

#[inline(always)]
fn compute_distance_falloff(
    distance_m: f32,
    effective_range_m: f32,
    min_falloff_fraction: f32,
) -> f32 {
    if !is_pos_finite(effective_range_m) {
        return 1.0;
    }
    let min_frac = sanitize_unit_clamp(min_falloff_fraction, 1.0);
    // For NaN or +Inf, IEEE minNum(x, 1.0) yields 1.0 (matching full-range fallback).
    // Only -Inf must explicitly map to min_frac (full-range fallback).
    if distance_m == f32::NEG_INFINITY {
        return min_frac;
    }
    let t = (distance_m * effective_range_m.recip()).min(1.0).max(0.0);
    (1.0 - t * (1.0 - min_frac)).max(min_frac)
}

#[inline(always)]
fn sanitize_non_negative(v: f32) -> f32 {
    let b = v.to_bits();
    f32::from_bits(if b < 0x7f80_0000 { b } else { 0 })
}

#[inline(always)]
fn sanitize_unit_clamp(v: f32, max: f32) -> f32 {
    let b = v.to_bits();
    let mb = max.to_bits();
    f32::from_bits(if b < 0x7f80_0000 { b.min(mb) } else { 0 })
}

/// Firing mode supported by a firearm muzzle (`0 = Semi`, `1 = Burst`, `2 = FullAuto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum FireMode {
    Semi = 0,
    Burst = 1,
    FullAuto = 2,
}

/// Retail `WeaponManager` action IDs (`4_World/Classes/UserActionsComponent/_constants.c`).
pub const AT_WPN_ATTACH_MAGAZINE: i32 = 1501;
pub const AT_WPN_SWAP_MAGAZINE: i32 = 1502;
pub const AT_WPN_DETACH_MAGAZINE: i32 = 1503;
pub const AT_WPN_LOAD_BULLET: i32 = 1504;
pub const AT_WPN_UNJAM: i32 = 1505;
pub const AT_WPN_EJECT_BULLET: i32 = 1506;
pub const AT_WPN_LOAD_MULTI_BULLETS_START: i32 = 1507;
pub const AT_WPN_LOAD_MULTI_BULLETS_END: i32 = 1508;
pub const AT_WPN_SET_NEXT_MUZZLE_MODE: i32 = 1509;

/// Retail `WeaponEventID` (`4_World/Entities/Firearms/FSM/Events.c`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum WeaponRemoteEventKind {
    Unknown = 0,
    Mechanism = 1,
    Trigger = 2,
    TriggerJam = 3,
    TriggerAutoStart = 4,
    TriggerAutoEnd = 5,
    Load1Bullet = 6,
    ContinuousLoadBulletStart = 7,
    ContinuousLoadBulletEnd = 8,
    Unjam = 9,
    AttachMagazine = 10,
    UnjammingFailedTimeout = 11,
    UnjammingTimeout = 12,
    DetachMagazine = 13,
    SwapMagazine = 14,
    HumanCommandActionFinished = 15,
    HumanCommandActionAborted = 16,
    ReloadTimeout = 17,
    DryFireTimeout = 18,
    SetNextMuzzleMode = 19,
    AnimationEvent = 20,
}

impl WeaponRemoteEventKind {
    pub const fn from_packed_or_id(event_id: i32) -> Self {
        match event_id {
            1 => Self::Mechanism,
            2 => Self::Trigger,
            3 => Self::TriggerJam,
            4 => Self::TriggerAutoStart,
            5 => Self::TriggerAutoEnd,
            6 => Self::Load1Bullet,
            7 => Self::ContinuousLoadBulletStart,
            8 => Self::ContinuousLoadBulletEnd,
            9 => Self::Unjam,
            10 => Self::AttachMagazine,
            11 => Self::UnjammingFailedTimeout,
            12 => Self::UnjammingTimeout,
            13 => Self::DetachMagazine,
            14 => Self::SwapMagazine,
            15 => Self::HumanCommandActionFinished,
            16 => Self::HumanCommandActionAborted,
            17 => Self::ReloadTimeout,
            18 => Self::DryFireTimeout,
            19 => Self::SetNextMuzzleMode,
            20 => Self::AnimationEvent,
            _ => Self::Unknown,
        }
    }
}

/// Authoritative ballistic & reliability profile for a DayZ firearm class.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FirearmSpec {
    pub caliber_name: &'static str,
    pub ballistic: BallisticProfile,
    pub muzzle_velocity_mps: f32,
    pub armor_penetration: f32,
    pub rpm: f32,
    pub fire_modes: &'static [FireMode],
    pub auto_cycles_action: bool,
    pub internal_mag_capacity: u16,
    pub base_jam_chance_by_level: [f32; 5],
    pub wear_per_shot: f32,
    pub recoil_per_shot: f32,
    pub loud_sound_radius_m: f32,
    pub suppressed_sound_radius_m: f32,
}

impl FirearmSpec {
    /// Look up vanilla DayZ ballistic, cyclic rate, reliability, and magazine specs by classname.
    pub fn from_classname(classname: &str) -> Self {
        with_lower_ascii(classname.trim(), Self::from_lower_classname)
    }

    fn from_lower_classname(low: &str) -> Self {
        let auto_modes: &[FireMode] = &[FireMode::Semi, FireMode::FullAuto];
        let semi_only: &[FireMode] = &[FireMode::Semi];
        let burst_auto: &[FireMode] = &[FireMode::Semi, FireMode::Burst, FireMode::FullAuto];

        if low.contains("m4a1")
            || low.contains("aug")
            || low.contains("ak101")
            || low.contains("pioneer")
            || low.contains("scout")
            || low.contains("scarl")
            || low.contains("m249")
        {
            let is_bolt = low.contains("pioneer") || low.contains("scout");
            Self {
                caliber_name: "5.56x45",
                ballistic: BallisticProfile::rifle_556(),
                muzzle_velocity_mps: 880.0,
                armor_penetration: 0.35,
                rpm: if is_bolt { 45.0 } else { 900.0 },
                fire_modes: if is_bolt { semi_only } else { auto_modes },
                auto_cycles_action: !is_bolt,
                internal_mag_capacity: 0,
                base_jam_chance_by_level: [0.001, 0.003, 0.015, 0.06, 1.0],
                wear_per_shot: 0.22,
                recoil_per_shot: 1.0,
                loud_sound_radius_m: 1200.0,
                suppressed_sound_radius_m: 160.0,
            }
        } else if low.contains("m16") || low.contains("famas") {
            Self {
                caliber_name: "5.56x45",
                ballistic: BallisticProfile {
                    base_health_damage: 70.0,
                    base_blood_damage: 145.0,
                    base_shock_damage: 58.0,
                    effective_range_m: 500.0,
                    min_falloff_fraction: 0.28,
                    bleed_probability: 0.78,
                },
                muzzle_velocity_mps: 920.0,
                armor_penetration: 0.38,
                rpm: 850.0,
                fire_modes: burst_auto,
                auto_cycles_action: true,
                internal_mag_capacity: 0,
                base_jam_chance_by_level: [0.001, 0.0025, 0.012, 0.05, 1.0],
                wear_per_shot: 0.20,
                recoil_per_shot: 0.95,
                loud_sound_radius_m: 1200.0,
                suppressed_sound_radius_m: 160.0,
            }
        } else if low.contains("ak74") || low.contains("aks74u") || low.contains("ssg82") {
            let is_bolt = low.contains("ssg82");
            Self {
                caliber_name: "5.45x39",
                ballistic: BallisticProfile {
                    base_health_damage: 62.0,
                    base_blood_damage: 130.0,
                    base_shock_damage: 50.0,
                    effective_range_m: 430.0,
                    min_falloff_fraction: 0.24,
                    bleed_probability: 0.72,
                },
                muzzle_velocity_mps: 860.0,
                armor_penetration: 0.32,
                rpm: if is_bolt { 45.0 } else { 650.0 },
                fire_modes: if is_bolt { semi_only } else { auto_modes },
                auto_cycles_action: !is_bolt,
                internal_mag_capacity: 0,
                base_jam_chance_by_level: [0.0008, 0.002, 0.010, 0.045, 1.0],
                wear_per_shot: 0.18,
                recoil_per_shot: 0.95,
                loud_sound_radius_m: 1150.0,
                suppressed_sound_radius_m: 150.0,
            }
        } else if low.contains("akm") || low.contains("sks") || low.contains("cr527") || low.contains("cz527") {
            let is_sks = low.contains("sks");
            let is_bolt = low.contains("cr527") || low.contains("cz527");
            Self {
                caliber_name: "7.62x39",
                ballistic: BallisticProfile {
                    base_health_damage: 78.0,
                    base_blood_damage: 160.0,
                    base_shock_damage: 65.0,
                    effective_range_m: 450.0,
                    min_falloff_fraction: 0.28,
                    bleed_probability: 0.80,
                },
                muzzle_velocity_mps: 715.0,
                armor_penetration: 0.36,
                rpm: if is_bolt { 45.0 } else if is_sks { 240.0 } else { 600.0 },
                fire_modes: if is_sks || is_bolt { semi_only } else { auto_modes },
                auto_cycles_action: !is_bolt,
                internal_mag_capacity: if is_sks { 10 } else { 0 },
                base_jam_chance_by_level: [0.0005, 0.0018, 0.008, 0.035, 1.0],
                wear_per_shot: 0.16,
                recoil_per_shot: 1.25,
                loud_sound_radius_m: 1300.0,
                suppressed_sound_radius_m: 170.0,
            }
        } else if low.contains("svd")
            || low.contains("sv98")
            || low.contains("mosin")
            || low.contains("winchester")
            || low.contains("blaze")
            || low.contains("b95")
            || low.contains("fal")
            || low.contains("lar")
            || low.contains("tundra")
            || low.contains("savannah")
            || low.contains("cz550")
            || low.contains("m14")
            || low.contains("scarh")
        {
            let is_semi = low.contains("svd")
                || low.contains("fal")
                || low.contains("lar")
                || low.contains("m14")
                || low.contains("scarh");
            let is_fal = low.contains("fal") || low.contains("lar") || low.contains("scarh");
            let internal_cap = if low.contains("mosin") || low.contains("winchester") || low.contains("tundra") {
                5
            } else {
                0
            };
            Self {
                caliber_name: if is_fal
                    || low.contains("winchester")
                    || low.contains("tundra")
                    || low.contains("blaze")
                    || low.contains("b95")
                    || low.contains("savannah")
                    || low.contains("cz550")
                    || low.contains("m14")
                {
                    ".308"
                } else {
                    "7.62x54R"
                },
                ballistic: BallisticProfile {
                    base_health_damage: 108.0,
                    base_blood_damage: 210.0,
                    base_shock_damage: 85.0,
                    effective_range_m: 850.0,
                    min_falloff_fraction: 0.35,
                    bleed_probability: 0.90,
                },
                muzzle_velocity_mps: 840.0,
                armor_penetration: 0.55,
                rpm: if is_fal { 700.0 } else if low.contains("svd") { 240.0 } else { 42.0 },
                fire_modes: if is_fal { auto_modes } else { semi_only },
                auto_cycles_action: is_semi,
                internal_mag_capacity: internal_cap,
                base_jam_chance_by_level: [0.001, 0.003, 0.012, 0.05, 1.0],
                wear_per_shot: 0.30,
                recoil_per_shot: 1.8,
                loud_sound_radius_m: 1600.0,
                suppressed_sound_radius_m: 210.0,
            }
        } else if low.contains("mp5") || low.contains("ump") || low.contains("pp19") || low.contains("bizon") {
            let is_ump = low.contains("ump");
            Self {
                caliber_name: if is_ump { ".45ACP" } else { "9x19" },
                ballistic: BallisticProfile {
                    base_health_damage: if is_ump { 40.0 } else { 32.0 },
                    base_blood_damage: 85.0,
                    base_shock_damage: 34.0,
                    effective_range_m: 200.0,
                    min_falloff_fraction: 0.22,
                    bleed_probability: 0.55,
                },
                muzzle_velocity_mps: if is_ump { 300.0 } else { 380.0 },
                armor_penetration: 0.18,
                rpm: if is_ump { 600.0 } else { 800.0 },
                fire_modes: auto_modes,
                auto_cycles_action: true,
                internal_mag_capacity: 0,
                base_jam_chance_by_level: [0.001, 0.004, 0.015, 0.055, 1.0],
                wear_per_shot: 0.14,
                recoil_per_shot: 0.65,
                loud_sound_radius_m: 650.0,
                suppressed_sound_radius_m: 95.0,
            }
        } else if low.contains("mp133") || low.contains("bk133") || low.contains("saiga") || low.contains("vaiga") || low.contains("izh43") || low.contains("bk43") {
            let is_saiga = low.contains("saiga") || low.contains("vaiga");
            let is_pump = low.contains("mp133") || low.contains("bk133");
            Self {
                caliber_name: "12ga",
                ballistic: BallisticProfile {
                    base_health_damage: 85.0,
                    base_blood_damage: 180.0,
                    base_shock_damage: 75.0,
                    effective_range_m: 110.0,
                    min_falloff_fraction: 0.15,
                    bleed_probability: 0.85,
                },
                muzzle_velocity_mps: 340.0,
                armor_penetration: 0.20,
                rpm: if is_saiga { 360.0 } else { 75.0 },
                fire_modes: if is_saiga { auto_modes } else { semi_only },
                auto_cycles_action: is_saiga,
                internal_mag_capacity: if is_pump { 6 } else { 0 },
                base_jam_chance_by_level: [0.001, 0.003, 0.015, 0.05, 1.0],
                wear_per_shot: 0.25,
                recoil_per_shot: 2.1,
                loud_sound_radius_m: 1400.0,
                suppressed_sound_radius_m: 350.0,
            }
        } else if low.contains("deagle") || low.contains("magnum") || low.contains("revolver") {
            Self {
                caliber_name: ".357",
                ballistic: BallisticProfile {
                    base_health_damage: 62.0,
                    base_blood_damage: 130.0,
                    base_shock_damage: 55.0,
                    effective_range_m: 220.0,
                    min_falloff_fraction: 0.25,
                    bleed_probability: 0.72,
                },
                muzzle_velocity_mps: 470.0,
                armor_penetration: 0.28,
                rpm: 240.0,
                fire_modes: semi_only,
                auto_cycles_action: true,
                internal_mag_capacity: if low.contains("magnum") || low.contains("revolver") { 6 } else { 0 },
                base_jam_chance_by_level: [0.0005, 0.002, 0.01, 0.04, 1.0],
                wear_per_shot: 0.22,
                recoil_per_shot: 1.4,
                loud_sound_radius_m: 900.0,
                suppressed_sound_radius_m: 130.0,
            }
        } else if low.contains("mkii") || low.contains("amphibia") {
            Self {
                caliber_name: ".22LR",
                ballistic: BallisticProfile {
                    base_health_damage: 21.0,
                    base_blood_damage: 45.0,
                    base_shock_damage: 18.0,
                    effective_range_m: 120.0,
                    min_falloff_fraction: 0.20,
                    bleed_probability: 0.35,
                },
                muzzle_velocity_mps: 320.0,
                armor_penetration: 0.05,
                rpm: 360.0,
                fire_modes: semi_only,
                auto_cycles_action: true,
                internal_mag_capacity: 0,
                base_jam_chance_by_level: [0.002, 0.005, 0.02, 0.06, 1.0],
                wear_per_shot: 0.12,
                recoil_per_shot: 0.3,
                loud_sound_radius_m: 90.0,
                suppressed_sound_radius_m: 45.0,
            }
        } else if low.contains("ij70") || low.contains("makarov") || low.contains("glock") || low.contains("cr75") || low.contains("p1") || low.contains("fnx") || low.contains("1911") || low.contains("derringer") {
            let is_45 = low.contains("fnx") || low.contains("1911") || low.contains("derringer");
            Self {
                caliber_name: if is_45 { ".45ACP" } else { "9x19" },
                ballistic: BallisticProfile {
                    base_health_damage: if is_45 { 40.0 } else { 34.0 },
                    base_blood_damage: 78.0,
                    base_shock_damage: if is_45 { 40.0 } else { 30.0 },
                    effective_range_m: 150.0,
                    min_falloff_fraction: 0.20,
                    bleed_probability: 0.55,
                },
                muzzle_velocity_mps: if is_45 { 270.0 } else { 360.0 },
                armor_penetration: 0.12,
                rpm: 360.0,
                fire_modes: semi_only,
                auto_cycles_action: true,
                internal_mag_capacity: 0,
                base_jam_chance_by_level: [0.001, 0.003, 0.014, 0.05, 1.0],
                wear_per_shot: 0.15,
                recoil_per_shot: 0.75,
                loud_sound_radius_m: 550.0,
                suppressed_sound_radius_m: 85.0,
            }
        } else if low.contains("crossbow") {
            Self {
                caliber_name: "Bolt",
                ballistic: BallisticProfile {
                    base_health_damage: 90.0,
                    base_blood_damage: 190.0,
                    base_shock_damage: 60.0,
                    effective_range_m: 140.0,
                    min_falloff_fraction: 0.40,
                    bleed_probability: 0.90,
                },
                muzzle_velocity_mps: 95.0,
                armor_penetration: 0.25,
                rpm: 30.0,
                fire_modes: semi_only,
                auto_cycles_action: false,
                internal_mag_capacity: 0,
                base_jam_chance_by_level: [0.0, 0.0, 0.005, 0.02, 1.0],
                wear_per_shot: 0.20,
                recoil_per_shot: 0.4,
                loud_sound_radius_m: 35.0,
                suppressed_sound_radius_m: 35.0,
            }
        } else {
            // Default rifle/carbine fallback
            Self {
                caliber_name: "5.56x45",
                ballistic: BallisticProfile::rifle_556(),
                muzzle_velocity_mps: 820.0,
                armor_penetration: 0.30,
                rpm: 650.0,
                fire_modes: auto_modes,
                auto_cycles_action: true,
                internal_mag_capacity: 0,
                base_jam_chance_by_level: [0.001, 0.003, 0.015, 0.06, 1.0],
                wear_per_shot: 0.20,
                recoil_per_shot: 1.0,
                loud_sound_radius_m: 1100.0,
                suppressed_sound_radius_m: 150.0,
            }
        }
    }

    pub const fn min_shot_interval_ms(&self) -> u64 {
        if self.rpm <= 1.0 {
            1000
        } else {
            ((60_000.0 / self.rpm) * 0.72) as u64
        }
    }
}

/// Authoritative per-firearm runtime & WeaponFSM state held on the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeaponRuntimeState {
    pub classname: String,
    pub durability_hp: f32,
    pub chambered: bool,
    pub chamber_fired_out: bool,
    pub chamber_ammo: Option<String>,
    pub internal_ammo_count: u16,
    pub attached_mag_oid: Option<u64>,
    pub attached_optic_oid: Option<u64>,
    pub attached_suppressor_oid: Option<u64>,
    pub fire_mode_idx: u8,
    pub is_jammed: bool,
    pub jam_chance: f32,
    pub fsm_state_id: i32,
    pub last_shot_ms: u64,
    pub shots_fired_burst: u32,
    pub recoil_accum: f32,
}

impl WeaponRuntimeState {
    pub fn new(classname: &str, chambered: bool) -> Self {
        let spec = FirearmSpec::from_classname(classname);
        Self {
            classname: classname.to_owned(),
            durability_hp: 100.0,
            chambered,
            chamber_fired_out: false,
            chamber_ammo: chambered.then(|| format!("Ammo_{}", spec.caliber_name)),
            internal_ammo_count: 0,
            attached_mag_oid: None,
            attached_optic_oid: None,
            attached_suppressor_oid: None,
            fire_mode_idx: 0,
            is_jammed: false,
            jam_chance: spec.base_jam_chance_by_level[0],
            fsm_state_id: 0,
            last_shot_ms: 0,
            shots_fired_burst: 0,
            recoil_accum: 0.0,
        }
    }

    #[inline]
    pub fn spec(&self) -> FirearmSpec {
        FirearmSpec::from_classname(&self.classname)
    }

    #[inline]
    pub fn health_level(&self) -> (i32, bool) {
        health_level_0_to_4(self.durability_hp, 100.0)
    }

    #[inline]
    pub fn current_fire_mode(&self) -> FireMode {
        let spec = self.spec();
        spec.fire_modes
            .get(usize::from(self.fire_mode_idx) % spec.fire_modes.len().max(1))
            .copied()
            .unwrap_or(FireMode::Semi)
    }

    #[inline]
    pub fn effective_max_range_m(&self) -> f32 {
        let base = self.spec().ballistic.effective_range_m;
        if self.attached_optic_oid.is_some() {
            (base * 1.45).max(800.0)
        } else {
            (base * 1.25).max(300.0)
        }
    }

    #[inline]
    pub fn sound_radius_m(&self) -> f32 {
        let spec = self.spec();
        if self.attached_suppressor_oid.is_some() {
            spec.suppressed_sound_radius_m
        } else {
            spec.loud_sound_radius_m
        }
    }

    /// Recompute weapon jam probability from weapon durability level (`0..=4`).
    pub fn update_jam_chance(&mut self, mag_badly_damaged: bool) -> f32 {
        let spec = self.spec();
        self.update_jam_chance_with_spec(&spec, mag_badly_damaged)
    }

    #[inline]
    fn update_jam_chance_with_spec(&mut self, spec: &FirearmSpec, mag_badly_damaged: bool) -> f32 {
        let (lvl, ruined) = self.health_level();
        let mut p = if ruined {
            1.0
        } else {
            spec.base_jam_chance_by_level[(lvl.clamp(0, 4)) as usize]
        };
        if mag_badly_damaged {
            p = (p * 2.5 + 0.02).min(0.85);
        }
        self.jam_chance = p;
        p
    }

    pub fn has_live_round(&self) -> bool {
        self.chambered && !self.chamber_fired_out
    }

    // A round can belong to only one counter, including after an empty start.
    fn refill_chamber_with_spec(&mut self, spec: &FirearmSpec, mag: Option<&mut u16>) {
        self.chamber_fired_out = false;
        self.chambered = if let Some(count) = mag.filter(|n| **n > 0) {
            *count -= 1;
            true
        } else if self.internal_ammo_count > 0 {
            self.internal_ammo_count -= 1;
            true
        } else {
            false
        };
        if self.chambered {
            if self.chamber_ammo.is_none() {
                self.chamber_ammo = Some(format!("Ammo_{}", spec.caliber_name));
            }
        } else {
            self.chamber_ammo = None;
        }
    }

    fn refill_chamber(&mut self, mag: Option<&mut u16>) {
        let spec = self.spec();
        self.refill_chamber_with_spec(&spec, mag);
    }

    /// Process a live trigger pull (`FireWeapon(29)`): enforces fire-rate cooldown,
    /// consumes chambered/mag round, applies weapon wear, rolls jam check, and updates recoil.
    pub fn try_fire(
        &mut self,
        now_ms: u64,
        mut mag_ammo_count: Option<&mut u16>,
        rng_seed: u64,
    ) -> FirearmFireResult {
        let spec = self.spec();
        let (_, ruined) = self.health_level();
        if ruined || self.is_jammed {
            return FirearmFireResult {
                fired: false,
                jammed: self.is_jammed,
                ammo_consumed: false,
                new_jam_chance: self.jam_chance,
                profile: spec.ballistic,
                suppressed: self.attached_suppressor_oid.is_some(),
                sound_radius_m: 0.0,
            };
        }
        let min_dt = spec.min_shot_interval_ms();
        if self.shots_fired_burst > 0 && now_ms.saturating_sub(self.last_shot_ms) < min_dt {
            return FirearmFireResult {
                fired: false,
                jammed: false,
                ammo_consumed: false,
                new_jam_chance: self.jam_chance,
                profile: spec.ballistic,
                suppressed: self.attached_suppressor_oid.is_some(),
                sound_radius_m: 0.0,
            };
        }

        if !self.chambered {
            self.refill_chamber_with_spec(&spec, mag_ammo_count.as_deref_mut());
        }
        if !self.has_live_round() {
            return FirearmFireResult {
                fired: false,
                jammed: false,
                ammo_consumed: false,
                new_jam_chance: self.jam_chance,
                profile: spec.ballistic,
                suppressed: self.attached_suppressor_oid.is_some(),
                sound_radius_m: 0.0,
            };
        }

        if spec.auto_cycles_action {
            self.refill_chamber_with_spec(&spec, mag_ammo_count);
        } else {
            self.chamber_fired_out = true;
            self.chamber_ammo = None;
        }

        let prev_ms = self.last_shot_ms;
        self.last_shot_ms = now_ms;
        if now_ms.saturating_sub(prev_ms) <= 350 {
            self.shots_fired_burst = self.shots_fired_burst.saturating_add(1);
        } else {
            self.shots_fired_burst = 1;
        }
        self.recoil_accum = (self.recoil_accum * 0.6 + spec.recoil_per_shot).clamp(0.0, 12.0);
        self.durability_hp = (self.durability_hp - spec.wear_per_shot).clamp(0.0, 100.0);
        let new_jam = self.update_jam_chance_with_spec(&spec, false);

        let roll = deterministic_unit_f32(rng_seed ^ now_ms, self.shots_fired_burst);
        if roll < new_jam && self.durability_hp < 70.0 {
            self.is_jammed = true;
        }

        let suppressed = self.attached_suppressor_oid.is_some();
        FirearmFireResult {
            fired: true,
            jammed: self.is_jammed,
            ammo_consumed: true,
            new_jam_chance: new_jam,
            profile: spec.ballistic,
            suppressed,
            sound_radius_m: if suppressed {
                spec.suppressed_sound_radius_m
            } else {
                spec.loud_sound_radius_m
            },
        }
    }

    /// Process a `WeaponManager` client-requested action (`INPUT_UDT_WEAPON_ACTION = 6`).
    pub fn apply_weapon_action(
        &mut self,
        action_id: i32,
        mag_oid: Option<u64>,
        mut mag_ammo: Option<&mut u16>,
    ) -> WeaponFsmOutcome {
        let (_, ruined) = self.health_level();
        if ruined {
            return WeaponFsmOutcome {
                accepted: false,
                chambered: self.chambered,
                is_jammed: self.is_jammed,
                jam_chance: self.jam_chance,
                fire_mode: self.current_fire_mode(),
            };
        }
        let spec = self.spec();
        let accepted = match action_id {
            AT_WPN_ATTACH_MAGAZINE | AT_WPN_SWAP_MAGAZINE => {
                let swapping = action_id == AT_WPN_SWAP_MAGAZINE;
                if let Some(m) = mag_oid.filter(|&o| o != 0)
                    && self.attached_mag_oid.is_some() == swapping
                    && self.attached_mag_oid != Some(m)
                {
                    self.attached_mag_oid = Some(m);
                    if !self.chambered && !self.is_jammed {
                        self.refill_chamber(mag_ammo);
                    }
                    true
                } else {
                    false
                }
            }
            AT_WPN_DETACH_MAGAZINE => self.attached_mag_oid.take().is_some(),
            AT_WPN_LOAD_BULLET => {
                let has_ammo = mag_ammo.as_deref().is_some_and(|cnt| *cnt > 0);
                if !has_ammo {
                    false
                } else if !self.chambered || self.chamber_fired_out {
                    if let Some(ref mut cnt) = mag_ammo
                        && **cnt > 0
                    {
                        **cnt -= 1;
                    }
                    self.chambered = true;
                    self.chamber_fired_out = false;
                    self.chamber_ammo = Some(format!("Ammo_{}", spec.caliber_name));
                    true
                } else if self.internal_ammo_count < spec.internal_mag_capacity {
                    if let Some(ref mut cnt) = mag_ammo
                        && **cnt > 0
                    {
                        **cnt -= 1;
                    }
                    self.internal_ammo_count += 1;
                    true
                } else {
                    false
                }
            }
            AT_WPN_LOAD_MULTI_BULLETS_START => {
                let space = spec
                    .internal_mag_capacity
                    .saturating_sub(self.internal_ammo_count);
                if let Some(cnt) = mag_ammo.filter(|n| **n > 0 && space > 0) {
                    let transfer = (*cnt).min(space);
                    *cnt -= transfer;
                    self.internal_ammo_count += transfer;
                    if !self.has_live_round() {
                        self.refill_chamber(None);
                    }
                    true
                } else {
                    false
                }
            }
            AT_WPN_LOAD_MULTI_BULLETS_END => true,
            AT_WPN_UNJAM if self.is_jammed => {
                self.is_jammed = false;
                if !self.has_live_round() {
                    self.refill_chamber(mag_ammo);
                }
                true
            }
            AT_WPN_EJECT_BULLET if !self.is_jammed => {
                if !self.has_live_round() {
                    self.refill_chamber(mag_ammo);
                    true
                } else {
                    false
                }
            }
            AT_WPN_SET_NEXT_MUZZLE_MODE => {
                let len = spec.fire_modes.len().max(1) as u8;
                self.fire_mode_idx = (self.fire_mode_idx % len + 1) % len;
                true
            }
            _ => false,
        };
        let jam = self.update_jam_chance(false);
        WeaponFsmOutcome {
            accepted,
            chambered: self.chambered,
            is_jammed: self.is_jammed,
            jam_chance: jam,
            fire_mode: self.current_fire_mode(),
        }
    }

    /// Update weapon state from `INPUT_UDT_WEAPON_REMOTE_EVENT(10)` transitions.
    pub fn apply_remote_event(&mut self, event_id: i32, mag_oid: Option<u64>) {
        self.apply_remote_event_with_mag(event_id, mag_oid, None);
    }

    /// Update weapon state from `INPUT_UDT_WEAPON_REMOTE_EVENT(10)` transitions,
    /// feeding `Mechanism` chamber cycling from an attached magazine when present.
    pub fn apply_remote_event_with_mag(
        &mut self,
        event_id: i32,
        mag_oid: Option<u64>,
        mag_ammo: Option<&mut u16>,
    ) {
        match WeaponRemoteEventKind::from_packed_or_id(event_id) {
            WeaponRemoteEventKind::Mechanism => {
                if self.chamber_fired_out && !self.is_jammed {
                    self.refill_chamber(mag_ammo);
                }
            }
            WeaponRemoteEventKind::TriggerJam => {
                self.is_jammed = true;
            }
            WeaponRemoteEventKind::Unjam | WeaponRemoteEventKind::UnjammingTimeout => {
                self.is_jammed = false;
            }
            WeaponRemoteEventKind::AttachMagazine | WeaponRemoteEventKind::SwapMagazine => {
                if let Some(m) = mag_oid.filter(|&o| o != 0) {
                    self.attached_mag_oid = Some(m);
                }
            }
            WeaponRemoteEventKind::DetachMagazine => {
                self.attached_mag_oid = None;
            }
            WeaponRemoteEventKind::SetNextMuzzleMode => {
                let len = self.spec().fire_modes.len().max(1) as u8;
                self.fire_mode_idx = (self.fire_mode_idx % len + 1) % len;
            }
            _ => {}
        }
    }

    /// Track optic or suppressor attachment changes by attached item classname.
    pub fn on_attachment_changed(&mut self, item_oid: u64, item_classname: &str, attached: bool) {
        let low = item_classname.trim().to_ascii_lowercase();
        if low.contains("optic") || low.contains("scope") || low.contains("acog") || low.contains("kashtan") || low.contains("kobra") || low.contains("pso") || low.contains("rds") || low.contains("reflex") || low.contains("pu_") {
            if attached {
                self.attached_optic_oid = Some(item_oid);
            } else if self.attached_optic_oid == Some(item_oid) {
                self.attached_optic_oid = None;
            }
        } else if low.contains("suppressor") || low.contains("silencer") {
            if attached {
                self.attached_suppressor_oid = Some(item_oid);
            } else if self.attached_suppressor_oid == Some(item_oid) {
                self.attached_suppressor_oid = None;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmmoBoxContents {
    pub ammo_classname: &'static str,
    pub count: u16,
}

/// Unpack a DayZ `AmmoBox_*` (or `NailBox`) classname into its loose round classname and count.
pub fn unpack_ammo_box(classname: &str) -> Option<AmmoBoxContents> {
    let low = classname.trim().to_ascii_lowercase();
    let (ammo_classname, count) = match low.as_str() {
        "ammobox_00buck_10rnd" => ("Ammo_12gaPellets", 10),
        "ammobox_12garubberslug_10rnd" => ("Ammo_12gaRubberSlug", 10),
        "ammobox_12gaslug_10rnd" => ("Ammo_12gaSlug", 10),
        "ammobox_22_50rnd" => ("Ammo_22", 50),
        "ammobox_308win_20rnd" => ("Ammo_308Win", 20),
        "ammobox_308wintracer_20rnd" => ("Ammo_308WinTracer", 20),
        "ammobox_357_20rnd" => ("Ammo_357", 20),
        "ammobox_380_35rnd" => ("Ammo_380", 35),
        "ammobox_45acp_25rnd" => ("Ammo_45ACP", 25),
        "ammobox_545x39_20rnd" => ("Ammo_545x39", 20),
        "ammobox_545x39tracer_20rnd" => ("Ammo_545x39Tracer", 20),
        "ammobox_556x45_20rnd" => ("Ammo_556x45", 20),
        "ammobox_556x45tracer_20rnd" => ("Ammo_556x45Tracer", 20),
        "ammobox_762x39_20rnd" => ("Ammo_762x39", 20),
        "ammobox_762x39tracer_20rnd" => ("Ammo_762x39Tracer", 20),
        "ammobox_762x54_20rnd" => ("Ammo_762x54", 20),
        "ammobox_762x54tracer_20rnd" => ("Ammo_762x54Tracer", 20),
        "ammobox_9x19_25rnd" => ("Ammo_9x19", 25),
        "ammobox_9x39_20rnd" => ("Ammo_9x39", 20),
        "ammobox_9x39ap_20rnd" => ("Ammo_9x39AP", 20),
        "nailbox" => ("Nail", 70),
        _ => return None,
    };
    Some(AmmoBoxContents {
        ammo_classname,
        count,
    })
}

/// Normalized caliber tag for loose `Ammo_*` piles.
pub fn ammo_caliber_tag(classname: &str) -> Option<&'static str> {
    let low = classname.trim().to_ascii_lowercase();
    if !low.starts_with("ammo_") {
        return None;
    }
    if low.starts_with("ammo_12ga") {
        Some("12ga")
    } else if low == "ammo_22" {
        Some("22")
    } else if low.starts_with("ammo_308win") {
        Some("308")
    } else if low == "ammo_357" {
        Some("357")
    } else if low == "ammo_380" {
        Some("380")
    } else if low == "ammo_45acp" {
        Some("45acp")
    } else if low.starts_with("ammo_545x39") {
        Some("545x39")
    } else if low.starts_with("ammo_556x45") {
        Some("556x45")
    } else if low.starts_with("ammo_762x39") {
        Some("762x39")
    } else if low.starts_with("ammo_762x54") {
        Some("762x54")
    } else if low == "ammo_9x19" {
        Some("9x19")
    } else if low.starts_with("ammo_9x39") {
        Some("9x39")
    } else if low.contains("bolt") {
        Some("bolt")
    } else if low.starts_with("ammo_flare") {
        Some("flare")
    } else if low.starts_with("ammo_40mm_") {
        Some("40mm")
    } else {
        None
    }
}

/// Normalized caliber tag for detachable `Mag_*` / `Clip_*` items.
pub fn magazine_caliber_tag(classname: &str) -> Option<&'static str> {
    let low = classname.trim().to_ascii_lowercase();
    if !(low.starts_with("mag_") || low.starts_with("clip_")) {
        return None;
    }
    if low.starts_with("mag_saiga") {
        Some("12ga")
    } else if low.starts_with("mag_mkii") || low.starts_with("mag_ruger1022") {
        Some("22")
    } else if low.starts_with("mag_fal")
        || low.starts_with("mag_cz550")
        || low.starts_with("mag_m14")
        || low.starts_with("mag_scarh")
        || low.starts_with("mag_leeenfield")
    {
        Some("308")
    } else if low.starts_with("mag_deagle") {
        Some("357")
    } else if low.starts_with("mag_ij70")
        || low.starts_with("mag_cz61")
        || low.starts_with("mag_pm73")
    {
        Some("380")
    } else if low.starts_with("mag_1911")
        || low.starts_with("mag_fnx45")
        || low.starts_with("mag_ump")
    {
        Some("45acp")
    } else if low.starts_with("mag_ak74") || low.starts_with("mag_ssg82") {
        Some("545x39")
    } else if low.starts_with("mag_stanag")
        || low.starts_with("mag_cmag")
        || low.starts_with("mag_ak101")
        || low.starts_with("mag_aug")
        || low.starts_with("mag_famas")
        || low.starts_with("mag_scout")
        || low.starts_with("mag_pioneer")
        || low.starts_with("mag_scarl")
        || low.starts_with("mag_m249")
    {
        Some("556x45")
    } else if low.starts_with("mag_akm")
        || low.starts_with("mag_cz527")
        || low.starts_with("mag_cr527")
        || low.starts_with("clip_762x39")
    {
        Some("762x39")
    } else if low.starts_with("mag_svd")
        || low.starts_with("mag_sv98")
        || low.starts_with("mag_mp18")
        || low.starts_with("clip_762x54")
    {
        Some("762x54")
    } else if low.starts_with("mag_glock")
        || low.starts_with("mag_cz75")
        || low.starts_with("mag_cr75")
        || low.starts_with("mag_mp5")
        || low.starts_with("mag_p1")
        || low.starts_with("mag_luger")
        || low.starts_with("mag_pp19")
        || low.starts_with("mag_bizon")
    {
        Some("9x19")
    } else if low.starts_with("mag_vss")
        || low.starts_with("mag_val")
        || low.starts_with("mag_vikhr")
    {
        Some("9x39")
    } else {
        None
    }
}

/// Normalized caliber tag for firearms (`Weapon_Base`).
pub fn weapon_caliber_tag(classname: &str) -> Option<&'static str> {
    let low = classname.trim().to_ascii_lowercase();
    if low.contains("saiga")
        || low.contains("vaiga")
        || low.contains("mp133")
        || low.contains("bk133")
        || low.contains("izh43")
        || low.contains("bk43")
        || low.contains("r12")
    {
        Some("12ga")
    } else if low.contains("mkii") || low.contains("amphibia") || low.contains("ruger1022") {
        Some("22")
    } else if low.contains("fal")
        || low.contains("lar")
        || low.contains("cz550")
        || low.contains("savannah")
        || low.contains("winchester")
        || low.contains("tundra")
        || low.contains("blaze")
        || low.contains("b95")
        || low.contains("m14")
        || low.contains("scarh")
        || low.contains("longhorn")
    {
        Some("308")
    } else if low.contains("deagle")
        || low.contains("magnum")
        || low.contains("revolver")
        || low.contains("repeater")
    {
        Some("357")
    } else if low.contains("ij70")
        || low.contains("makarov")
        || low.contains("cz61")
        || low.contains("pm73")
    {
        Some("380")
    } else if low.contains("1911")
        || low.contains("fnx")
        || low.contains("ump")
        || low.contains("derringer")
    {
        Some("45acp")
    } else if low.contains("ak74") || low.contains("aks74u") || low.contains("ssg82") {
        Some("545x39")
    } else if low.contains("m4a1")
        || low.contains("m16")
        || low.contains("aug")
        || low.contains("ak101")
        || low.contains("famas")
        || low.contains("pioneer")
        || low.contains("scout")
        || low.contains("scarl")
        || low.contains("m249")
    {
        Some("556x45")
    } else if low.contains("akm")
        || low.contains("sks")
        || low.contains("cr527")
        || low.contains("cz527")
    {
        Some("762x39")
    } else if low.contains("svd")
        || low.contains("sv98")
        || low.contains("mosin")
        || low.contains("mp18")
        || low.contains("izh18")
    {
        Some("762x54")
    } else if low.contains("glock")
        || low.contains("cz75")
        || low.contains("cr75")
        || low.contains("mp5")
        || low.contains("p1")
        || low.contains("luger")
        || low.contains("pp19")
        || low.contains("bizon")
    {
        Some("9x19")
    } else if low.contains("vss") || low.contains("asval") || low.contains("vikhr") {
        Some("9x39")
    } else if low.contains("crossbow") {
        Some("bolt")
    } else if low.contains("flaregun") {
        Some("flare")
    } else if low.contains("m79") {
        Some("40mm")
    } else {
        None
    }
}

/// Default loose `Ammo_*` classname produced when emptying a magazine (`ActionEmptyMagazine`).
pub fn loose_ammo_for_magazine(mag_classname: &str) -> Option<&'static str> {
    match magazine_caliber_tag(mag_classname)? {
        "12ga" => Some("Ammo_12gaPellets"),
        "22" => Some("Ammo_22"),
        "308" => Some("Ammo_308Win"),
        "357" => Some("Ammo_357"),
        "380" => Some("Ammo_380"),
        "45acp" => Some("Ammo_45ACP"),
        "545x39" => Some("Ammo_545x39"),
        "556x45" => Some("Ammo_556x45"),
        "762x39" => Some("Ammo_762x39"),
        "762x54" => Some("Ammo_762x54"),
        "9x19" => Some("Ammo_9x19"),
        "9x39" => Some("Ammo_9x39"),
        _ => None,
    }
}

/// Maximum loose stack size for a `Ammo_*` classname.
pub fn ammo_stack_max(ammo_classname: &str) -> u16 {
    match ammo_caliber_tag(ammo_classname) {
        Some("12ga") => 10,
        Some("22") => 50,
        Some("380") => 35,
        Some("45acp" | "9x19") => 25,
        Some("308" | "357" | "545x39" | "556x45" | "762x39" | "762x54" | "9x39") => 20,
        Some("bolt" | "flare") => 5,
        Some("40mm") => 1,
        _ => 20,
    }
}

/// Returns `true` when loose `ammo_classname` can be loaded into `mag_classname`.
pub fn ammo_compatible_with_magazine(ammo_classname: &str, mag_classname: &str) -> bool {
    match (ammo_caliber_tag(ammo_classname), magazine_caliber_tag(mag_classname)) {
        (Some(a), Some(m)) => a == m,
        _ => false,
    }
}

/// Returns `true` when loose `ammo_classname` can be chambered/loaded into `weapon_classname`.
pub fn weapon_compatible_with_ammo(weapon_classname: &str, ammo_classname: &str) -> bool {
    match (weapon_caliber_tag(weapon_classname), ammo_caliber_tag(ammo_classname)) {
        (Some(w), Some(a)) => w == a,
        _ => false,
    }
}

/// Returns `true` when `mag_classname` fits `weapon_classname`.
pub fn weapon_compatible_with_magazine(weapon_classname: &str, mag_classname: &str) -> bool {
    let w_low = weapon_classname.trim().to_ascii_lowercase();
    let m_low = mag_classname.trim().to_ascii_lowercase();
    if !(m_low.starts_with("mag_") || m_low.starts_with("clip_")) {
        return false;
    }
    if w_low.contains("m4a1") || w_low.contains("m16") || w_low.contains("famas")
        || w_low.contains("scarl")
    {
        return m_low.starts_with("mag_stanag")
            || m_low.starts_with("mag_cmag")
            || m_low.starts_with("mag_famas");
    }
    if w_low.contains("aug") {
        return m_low.starts_with("mag_aug")
            || m_low.starts_with("mag_stanag")
            || m_low.starts_with("mag_cmag");
    }
    if w_low.contains("ak101") {
        return m_low.starts_with("mag_ak101");
    }
    if w_low.contains("pioneer") || w_low.contains("scout") {
        return m_low.starts_with("mag_scout")
            || m_low.starts_with("mag_pioneer")
            || m_low.starts_with("mag_stanag")
            || m_low.starts_with("mag_cmag");
    }
    if w_low.contains("ak74") || w_low.contains("aks74u") {
        return m_low.starts_with("mag_ak74");
    }
    if w_low.contains("ssg82") {
        return m_low.starts_with("mag_ssg82");
    }
    if w_low.contains("akm") {
        return m_low.starts_with("mag_akm");
    }
    if w_low.contains("cr527") || w_low.contains("cz527") {
        return m_low.starts_with("mag_cz527") || m_low.starts_with("mag_cr527");
    }
    if w_low.contains("cz550") || w_low.contains("savannah") {
        return m_low.starts_with("mag_cz550");
    }
    if w_low.contains("fal") || w_low.contains("lar") {
        return m_low.starts_with("mag_fal");
    }
    if w_low.contains("svd") {
        return m_low.starts_with("mag_svd");
    }
    if w_low.contains("sv98") {
        return m_low.starts_with("mag_sv98");
    }
    if w_low.contains("saiga") || w_low.contains("vaiga") {
        return m_low.starts_with("mag_saiga");
    }
    match (weapon_caliber_tag(weapon_classname), magazine_caliber_tag(mag_classname)) {
        (Some(w), Some(m)) => w == m,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FirearmFireResult {
    pub fired: bool,
    pub jammed: bool,
    pub ammo_consumed: bool,
    pub new_jam_chance: f32,
    pub profile: BallisticProfile,
    pub suppressed: bool,
    pub sound_radius_m: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponFsmOutcome {
    pub accepted: bool,
    pub chambered: bool,
    pub is_jammed: bool,
    pub jam_chance: f32,
    pub fire_mode: FireMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BallisticRejectReason {
    InvalidCoords,
    AttackerIncapacitated,
    InvalidTarget,
    SelfHit,
    OutOfRange,
    DetachedHitPos,
    ExcessiveSpeed,
}

#[derive(Debug, Clone, Copy)]
pub struct RecentFirearmShot {
    pub weapon_oid: u64,
    pub spec: FirearmSpec,
    pub origin: [f32; 3],
    pub max_range_m: f32,
    pub fired_at_ms: u64,
    pub remaining_hits: u8,
}

impl RecentFirearmShot {
    /// Charge at least one hit for a miss. One event cannot borrow hits from
    /// a second shot, even if both are waiting in the same session queue.
    pub fn claim(
        shots: &mut VecDeque<Self>,
        source_oid: u64,
        requested: usize,
        now_ms: u64,
    ) -> Option<Self> {
        shots.retain(|s| s.remaining_hits > 0 && now_ms.saturating_sub(s.fired_at_ms) <= 1_500);
        let idx = shots
            .iter()
            .position(|s| source_oid == 0 || s.weapon_oid == source_oid)?;
        let mut claimed = shots[idx];
        claimed.remaining_hits = requested.clamp(1, usize::from(claimed.remaining_hits)) as u8;
        shots[idx].remaining_hits -= claimed.remaining_hits;
        if shots[idx].remaining_hits == 0 {
            shots.remove(idx);
        }
        Some(claimed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BallisticHitValidationInput {
    pub attacker_id: u64,
    pub attacker_alive: bool,
    pub attacker_unconscious: bool,
    pub shooter_pos: [f32; 3],
    pub target_id: u64,
    pub target_pos: [f32; 3],
    pub hit_pos: [f32; 3],
    pub in_speed: [f32; 3],
    pub hit_zone: HitZone,
    pub spec: FirearmSpec,
    pub max_range_m: f32,
    pub deterministic_seed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BallisticHitValidationOutcome {
    pub accepted: bool,
    pub reject_reason: Option<BallisticRejectReason>,
    pub distance_m: f32,
    pub leg_fracture_triggered: bool,
    pub damage: Option<HitDamageOutcome>,
}

impl BallisticHitValidationInput {
    /// Build the same validated request for live damage and standalone simulation.
    pub fn damage_request(&self) -> Result<HitDamageRequest, BallisticRejectReason> {
        let distance = precheck_ballistic_hit(self)?;
        let mut request = HitDamageRequest::from_ballistic(
            Some(self.attacker_id.min(u32::MAX as u64) as u32),
            self.target_id.min(u32::MAX as u64) as u32,
            self.hit_zone,
            self.spec.ballistic,
            distance,
            self.deterministic_seed,
        );
        request.armor_penetration = self.spec.armor_penetration;
        Ok(request)
    }
}

impl HitDamageOutcome {
    pub fn triggers_leg_fracture(&self) -> bool {
        matches!(self.hit_zone, HitZone::LeftLeg | HitZone::RightLeg)
            && self.health_damage_applied >= 18.0
            && !self.is_destroyed
    }
}

/// Validates a client `ShotEvent(110)` / `FirearmDamage(113)` hit against range, hit-box bounds,
/// and projectile speed before resolving authoritative damage.
pub fn validate_ballistic_hit_against_player(
    input: &BallisticHitValidationInput,
    target_vitals: &mut PlayerVitals,
    target_armor: &mut ArmorProfile,
) -> BallisticHitValidationOutcome {
    match input.damage_request() {
        Ok(req) => {
            let distance_m = req.distance_m;
            let damage = resolve_hit_against_player(target_vitals, target_armor, &req);
            let leg_fracture_triggered = damage.triggers_leg_fracture();
            BallisticHitValidationOutcome {
                accepted: true,
                reject_reason: None,
                distance_m,
                leg_fracture_triggered,
                damage: Some(damage),
            }
        }
        Err(reason) => BallisticHitValidationOutcome {
            accepted: false,
            reject_reason: Some(reason),
            distance_m: 0.0,
            leg_fracture_triggered: false,
            damage: None,
        },
    }
}

pub fn validate_ballistic_hit_against_creature(
    input: &BallisticHitValidationInput,
    creature_health: &mut f32,
    creature_max_health: f32,
    creature_armor: &ArmorProfile,
) -> BallisticHitValidationOutcome {
    match input.damage_request() {
        Ok(req) => {
            let distance_m = req.distance_m;
            let damage = resolve_hit_on_creature(creature_health, creature_max_health, creature_armor, &req);
            BallisticHitValidationOutcome {
                accepted: true,
                reject_reason: None,
                distance_m,
                leg_fracture_triggered: false,
                damage: Some(damage),
            }
        }
        Err(reason) => BallisticHitValidationOutcome {
            accepted: false,
            reject_reason: Some(reason),
            distance_m: 0.0,
            leg_fracture_triggered: false,
            damage: None,
        },
    }
}

fn precheck_ballistic_hit(input: &BallisticHitValidationInput) -> Result<f32, BallisticRejectReason> {
    if !input.attacker_alive || input.attacker_unconscious {
        return Err(BallisticRejectReason::AttackerIncapacitated);
    }
    if input.target_id == 0 {
        return Err(BallisticRejectReason::InvalidTarget);
    }
    if input.attacker_id == input.target_id {
        return Err(BallisticRejectReason::SelfHit);
    }
    if input.shooter_pos.iter().any(|v| !v.is_finite())
        || input.target_pos.iter().any(|v| !v.is_finite())
        || input.hit_pos.iter().any(|v| !v.is_finite())
        || input.in_speed.iter().any(|v| !v.is_finite())
        || !input.max_range_m.is_finite()
        || input.max_range_m <= 0.0
    {
        return Err(BallisticRejectReason::InvalidCoords);
    }
    let dist_m = dist_3d(input.shooter_pos, input.target_pos);
    if dist_m > input.max_range_m {
        return Err(BallisticRejectReason::OutOfRange);
    }
    let target_center = [input.target_pos[0], input.target_pos[1] + 1.0, input.target_pos[2]];
    let hit_offset = dist_3d(input.target_pos, input.hit_pos).min(dist_3d(target_center, input.hit_pos));
    if hit_offset > 3.5 {
        return Err(BallisticRejectReason::DetachedHitPos);
    }
    let speed_mag = (input.in_speed[0] * input.in_speed[0]
        + input.in_speed[1] * input.in_speed[1]
        + input.in_speed[2] * input.in_speed[2])
        .sqrt();
    if speed_mag > (input.spec.muzzle_velocity_mps * 1.6).max(1600.0) {
        return Err(BallisticRejectReason::ExcessiveSpeed);
    }
    Ok(dist_m)
}

#[inline]
fn deterministic_unit_f32(seed: u64, target_id: u32) -> f32 {
    let mut z = seed ^ u64::from(target_id).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    ((z >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headshot_armor_mitigation_vs_unarmored_limb_hits() {
        let mut armored_vitals = PlayerVitals::default();
        let mut unarmored_vitals = PlayerVitals::default();
        let mut armor = ArmorProfile::plate_carrier_and_helmet();
        let mut naked = ArmorProfile::none();

        let head_shot = HitDamageRequest::from_ballistic(
            Some(10),
            20,
            HitZone::Head,
            BallisticProfile::rifle_556(),
            50.0,
            42,
        );
        let armored_out = resolve_hit_against_player(&mut armored_vitals, &mut armor, &head_shot);
        let unarmored_out = resolve_hit_against_player(&mut unarmored_vitals, &mut naked, &head_shot);

        assert!(!armored_out.killed);
        assert!(unarmored_out.killed);
        assert!(unarmored_out.is_destroyed);
        assert_eq!(unarmored_out.global_health_level, HEALTH_LEVEL_RUINED);
        assert!(armored_out.armor_mitigation > 0.6);
        assert!(armored_vitals.health > 40.0);

        let mut limb_vitals = PlayerVitals::default();
        let leg_shot = HitDamageRequest::from_ballistic(
            Some(10),
            21,
            HitZone::LeftLeg,
            BallisticProfile::rifle_556(),
            50.0,
            42,
        );
        let limb_out = resolve_hit_against_player(&mut limb_vitals, &mut naked, &leg_shot);
        assert!(!limb_out.killed);
        // Limb multiplier is 0.6x vs Head 2.5x.
        assert!(limb_out.health_damage_applied < 40.0);
        assert!(limb_out.global_health_level <= HEALTH_LEVEL_WORN);
    }

    #[test]
    fn ballistic_distance_falloff_creature_hits_and_health_levels() {
        let mut hp_near = 100.0;
        let mut hp_far = 100.0;
        let near = HitDamageRequest::from_ballistic(
            Some(1),
            100,
            HitZone::Torso,
            BallisticProfile::pistol_9mm(),
            5.0,
            99,
        );
        let far = HitDamageRequest::from_ballistic(
            Some(1),
            100,
            HitZone::Torso,
            BallisticProfile::pistol_9mm(),
            150.0,
            99,
        );
        let out_near = resolve_hit_on_creature(&mut hp_near, 100.0, &ArmorProfile::none(), &near);
        let out_far = resolve_hit_on_creature(&mut hp_far, 100.0, &ArmorProfile::none(), &far);

        assert!(out_near.health_damage_applied > out_far.health_damage_applied);
        assert_eq!(health_level_0_to_4(100.0, 100.0), (0, false));
        assert_eq!(health_level_0_to_4(60.0, 100.0), (1, false));
        assert_eq!(health_level_0_to_4(40.0, 100.0), (2, false));
        assert_eq!(health_level_0_to_4(15.0, 100.0), (3, false));
        assert_eq!(health_level_0_to_4(0.0, 100.0), (4, true));

        let head_kill = HitDamageRequest::from_ballistic(
            Some(1),
            100,
            HitZone::Head,
            BallisticProfile::rifle_556(),
            10.0,
            7,
        );
        let kill_out = resolve_hit_on_creature(&mut hp_near, 100.0, &ArmorProfile::none(), &head_kill);
        assert!(kill_out.killed);
        assert!(kill_out.is_destroyed);
        assert_eq!(kill_out.global_health_level, 4);
    }

    #[test]
    fn targeted_melee_uses_server_yaw() {
        let origin = [1.0, 0.0, 1.0];
        let east = std::f32::consts::FRAC_PI_2;
        assert!(melee_target_in_front(origin, east, [2.0, 0.0, 1.0]));
        assert!(!melee_target_in_front(origin, east, [0.0, 0.0, 1.0]));
        assert!(!melee_target_in_front(origin, 0.0, [1.0, 0.0, 0.0]));
        assert!(!melee_target_in_front(origin, f32::NAN, origin));
    }

    #[test]
    fn melee_fists_and_weapon_against_creature_and_player_with_reach_and_stamina() {
        let mut stamina = StaminaHandler::new();

        // 1. Unarmed light punch against infected within 3.25m reach
        let mut zed_hp = 100.0;
        let light_input = MeleeHitValidationInput {
            attacker_id: 1,
            attacker_alive: true,
            attacker_unconscious: false,
            attacker_pos: [6500.0, 10.0, 2500.0],
            target_id: 200,
            target_pos: [6500.0, 10.0, 2502.4],
            hit_pos: [6500.0, 11.5, 2502.3],
            hit_zone: hit_zone_from_index(0, Some([6500.0, 11.5, 2502.3]), [6500.0, 10.0, 2502.4]),
            attack_kind: MeleeAttackKind::from_finisher_type(0),
            max_reach_m: DEFAULT_MELEE_HIT_REACH_M,
            deterministic_seed: 77,
        };
        assert_eq!(light_input.hit_zone, HitZone::Head);
        let zed_light = resolve_melee_attack_against_creature(
            &mut stamina,
            None,
            &light_input,
            &mut zed_hp,
            100.0,
            &ArmorProfile::none(),
        );
        assert!(zed_light.accepted);
        assert!((zed_light.stamina_cost - STAMINA_DRAIN_MELEE_LIGHT).abs() < 1e-4);
        assert!(!zed_light.stamina_cooldown);
        let dmg_light = zed_light.damage.unwrap();
        assert!(dmg_light.health_damage_applied > 10.0); // 6.0 * 2.5 Head = 15.0

        // 2. Heavy kitchen knife strike against player causes health, shock, bleed, and triggers stamina cooldown
        let mut victim_vitals = PlayerVitals::default();
        let mut victim_armor = ArmorProfile::none();
        let knife_input = MeleeHitValidationInput {
            attacker_id: 1,
            attacker_alive: true,
            attacker_unconscious: false,
            attacker_pos: [6500.0, 10.0, 2500.0],
            target_id: 2,
            target_pos: [6500.0, 10.0, 2501.8],
            hit_pos: [6500.0, 11.1, 2501.8],
            hit_zone: HitZone::Torso,
            attack_kind: MeleeAttackKind::from_finisher_type(1),
            max_reach_m: 0.0, // use weapon reach
            deterministic_seed: 12345,
        };
        let pvp_out = resolve_melee_attack_against_player(
            &mut stamina,
            Some("KitchenKnife"),
            &knife_input,
            &mut victim_vitals,
            &mut victim_armor,
        );
        assert!(pvp_out.accepted);
        assert!((pvp_out.stamina_cost - STAMINA_DRAIN_MELEE_HEAVY).abs() < 1e-4);
        assert!(pvp_out.stamina_cooldown);
        let pvp_dmg = pvp_out.damage.unwrap();
        assert!(pvp_dmg.health_damage_applied >= 24.0);
        assert!(pvp_dmg.shock_damage_applied > 0.0);

        // 3. Out-of-reach hit or detached hit_pos is rejected without damage or stamina cost
        let stamina_before_reject = stamina.stamina;
        let far_input = MeleeHitValidationInput {
            target_pos: [6500.0, 10.0, 2506.0],
            hit_pos: [6500.0, 11.2, 2506.0],
            ..knife_input
        };
        let rejected = resolve_melee_attack_against_creature(
            &mut stamina,
            Some("FirefighterAxe"),
            &far_input,
            &mut zed_hp,
            100.0,
            &ArmorProfile::none(),
        );
        assert!(!rejected.accepted);
        assert_eq!(rejected.reject_reason, Some(MeleeRejectReason::TargetOutOfReach));
        assert_eq!(rejected.stamina_cost, 0.0);
        assert_eq!(stamina.stamina, stamina_before_reject);

        let detached_hit_pos = MeleeHitValidationInput {
            target_pos: [6500.0, 10.0, 2501.5],
            hit_pos: [6520.0, 11.0, 2520.0],
            ..knife_input
        };
        let rejected_hit = resolve_melee_attack_against_player(
            &mut stamina,
            None,
            &detached_hit_pos,
            &mut victim_vitals,
            &mut victim_armor,
        );
        assert!(!rejected_hit.accepted);
        assert_eq!(
            rejected_hit.reject_reason,
            Some(MeleeRejectReason::HitPosOutOfReach)
        );
    }

    #[test]
    fn firearm_fsm_fire_reload_jam_unjam_and_ballistic_hit_validation() {
        let mut akm = WeaponRuntimeState::new("AKM", false);
        let mut mag_ammo: u16 = 30;
        let attach = akm.apply_weapon_action(AT_WPN_ATTACH_MAGAZINE, Some(0x9001), Some(&mut mag_ammo));
        assert!(attach.accepted);
        assert!(attach.chambered);
        assert_eq!(mag_ammo, 29);

        let loud_r = akm.sound_radius_m();
        akm.on_attachment_changed(0x9002, "AK_Suppressor", true);
        assert!(akm.sound_radius_m() < loud_r);

        let shot1 = akm.try_fire(1_000, Some(&mut mag_ammo), 17);
        assert!(shot1.fired);
        assert!(shot1.ammo_consumed);
        assert!(shot1.suppressed);
        assert_eq!(mag_ammo, 28);

        // Rapid-fire anti-cheat guard rejects shots faster than cyclic rate interval.
        let too_fast = akm.try_fire(1_010, Some(&mut mag_ammo), 18);
        assert!(!too_fast.fired);
        assert_eq!(mag_ammo, 28);

        // Toggle full-auto mode via WeaponManager action.
        let mode_sw = akm.apply_weapon_action(AT_WPN_SET_NEXT_MUZZLE_MODE, None, None);
        assert!(mode_sw.accepted);
        assert_eq!(mode_sw.fire_mode, FireMode::FullAuto);

        // Jam + unjam cycle clears jam cleanly.
        akm.is_jammed = true;
        assert!(!akm.try_fire(2_000, Some(&mut mag_ammo), 19).fired);
        let unjam = akm.apply_weapon_action(AT_WPN_UNJAM, None, Some(&mut mag_ammo));
        assert!(unjam.accepted);
        assert!(!unjam.is_jammed);
        assert!(akm.try_fire(2_500, Some(&mut mag_ammo), 20).fired);

        // Ballistic leg hit validates range/speed and flags fracture.
        let mut target_vitals = PlayerVitals::default();
        let mut target_armor = ArmorProfile::none();
        let b_in = BallisticHitValidationInput {
            attacker_id: 1,
            attacker_alive: true,
            attacker_unconscious: false,
            shooter_pos: [6500.0, 10.0, 2500.0],
            target_id: 2,
            target_pos: [6500.0, 10.0, 2580.0],
            hit_pos: [6500.0, 10.4, 2580.0],
            in_speed: [0.0, 0.0, 680.0],
            hit_zone: HitZone::LeftLeg,
            spec: akm.spec(),
            max_range_m: akm.effective_max_range_m(),
            deterministic_seed: 55,
        };
        let b_out = validate_ballistic_hit_against_player(&b_in, &mut target_vitals, &mut target_armor);
        assert!(b_out.accepted);
        assert!(b_out.leg_fracture_triggered);
        assert!(b_out.damage.unwrap().health_damage_applied > 30.0);

        // AT_WPN_LOAD_BULLET must NOT chamber or mint bullets without real ammo.
        let mut dry = WeaponRuntimeState::new("Mosin9130", false);
        assert!(!dry.apply_weapon_action(AT_WPN_LOAD_BULLET, None, None).accepted);
        assert!(!dry.chambered);
        let mut zero_ammo: u16 = 0;
        assert!(!dry.apply_weapon_action(AT_WPN_LOAD_BULLET, None, Some(&mut zero_ammo)).accepted);
        assert!(!dry.chambered);
        let mut loose: u16 = 2;
        assert!(dry.apply_weapon_action(AT_WPN_LOAD_BULLET, None, Some(&mut loose)).accepted);
        assert!(dry.chambered);
        assert_eq!(loose, 1);
    }

    #[test]
    fn shot_events_respect_source_expiry_and_per_hit_budget() {
        let shot = RecentFirearmShot {
            weapon_oid: 10,
            spec: FirearmSpec::from_classname("AKM"),
            origin: [0.0; 3],
            max_range_m: 100.0,
            fired_at_ms: 10,
            remaining_hits: 1,
        };
        let mut shots = VecDeque::from([
            shot,
            RecentFirearmShot {
                remaining_hits: 8,
                ..shot
            },
        ]);
        assert!(RecentFirearmShot::claim(&mut shots, 99, 1, 11).is_none());
        assert_eq!(
            RecentFirearmShot::claim(&mut shots, 10, 4, 11)
                .unwrap()
                .remaining_hits,
            1
        );
        assert_eq!(shots.len(), 1);
        assert_eq!(
            RecentFirearmShot::claim(&mut shots, 0, 3, 12)
                .unwrap()
                .remaining_hits,
            3
        );
        assert_eq!(shots[0].remaining_hits, 5);
        assert!(RecentFirearmShot::claim(&mut shots, 10, 0, 1510).is_some());
        assert_eq!(shots[0].remaining_hits, 4);
        assert!(RecentFirearmShot::claim(&mut shots, 10, 1, 1511).is_none());
        assert!(shots.is_empty());
    }

    #[test]
    fn empty_start_conserves_ammo_and_enforces_cooldown_at_tick_zero() {
        let mut state = WeaponRuntimeState::new("AKM", false);
        let mut count = 3;
        assert!(state.try_fire(0, Some(&mut count), 1).fired);
        assert_eq!(count + u16::from(state.has_live_round()), 2);
        assert!(!state.try_fire(1, Some(&mut count), 2).fired);
        assert!(state.try_fire(500, Some(&mut count), 3).fired);
        assert!(state.try_fire(1000, Some(&mut count), 4).fired);
        assert!(!state.try_fire(1500, Some(&mut count), 5).fired);
        assert_eq!(count, 0);
        assert_eq!(state.chamber_ammo, None);
    }

    #[test]
    fn spent_round_cannot_be_reused_by_remote_events() {
        let mut state = WeaponRuntimeState::new("Mosin9130", true);
        assert!(
            !state
                .apply_weapon_action(AT_WPN_LOAD_MULTI_BULLETS_START, None, None)
                .accepted
        );
        state.internal_ammo_count = 1;
        assert!(state.try_fire(1000, None, 1).fired);
        assert!(!state.has_live_round());
        state.apply_remote_event(WeaponRemoteEventKind::Unjam as i32, None);
        assert!(!state.try_fire(4000, None, 2).fired);
        assert_eq!(state.internal_ammo_count, 1);
        state.apply_remote_event(WeaponRemoteEventKind::Mechanism as i32, None);
        assert!(state.has_live_round());
        assert_eq!(state.internal_ammo_count, 0);
    }

    #[test]
    fn magazine_actions_require_consistent_state() {
        let mut state = WeaponRuntimeState::new("AKM", false);
        let mut count = 4;
        assert!(
            !state
                .apply_weapon_action(AT_WPN_SWAP_MAGAZINE, Some(1), Some(&mut count))
                .accepted
        );
        assert!(
            state
                .apply_weapon_action(AT_WPN_ATTACH_MAGAZINE, Some(1), Some(&mut count))
                .accepted
        );
        assert!(
            !state
                .apply_weapon_action(AT_WPN_ATTACH_MAGAZINE, Some(2), Some(&mut count))
                .accepted
        );
        assert!(
            !state
                .apply_weapon_action(AT_WPN_UNJAM, None, Some(&mut count))
                .accepted
        );
        assert_eq!(count, 3);
        assert!(
            state
                .apply_weapon_action(AT_WPN_SWAP_MAGAZINE, Some(2), Some(&mut count))
                .accepted
        );
        assert_eq!(state.attached_mag_oid, Some(2));
        assert!(
            state
                .apply_weapon_action(AT_WPN_DETACH_MAGAZINE, None, None)
                .accepted
        );
        assert!(
            !state
                .apply_weapon_action(AT_WPN_DETACH_MAGAZINE, None, None)
                .accepted
        );
    }

    #[test]
    fn armor_penetration_scales_mitigation_and_wears_armor() {
        let low_ap_spec = FirearmSpec {
            ballistic: BallisticProfile {
                base_health_damage: 60.0,
                ..BallisticProfile::rifle_556()
            },
            armor_penetration: 0.1,
            ..FirearmSpec::from_classname("M4A1")
        };
        let high_ap_spec = FirearmSpec {
            armor_penetration: 0.85,
            ..low_ap_spec.clone()
        };
        let make_input = |spec| BallisticHitValidationInput {
            attacker_id: 1,
            attacker_alive: true,
            attacker_unconscious: false,
            shooter_pos: [100.0, 10.0, 100.0],
            target_id: 2,
            target_pos: [115.0, 10.0, 100.0],
            hit_pos: [115.0, 11.1, 100.0],
            in_speed: [850.0, 0.0, 0.0],
            hit_zone: HitZone::Torso,
            spec,
            max_range_m: 300.0,
            deterministic_seed: 42,
        };
        let mut vitals_low = PlayerVitals::default();
        let mut armor_low = ArmorProfile::plate_carrier_and_helmet();
        let out_low =
            validate_ballistic_hit_against_player(&make_input(low_ap_spec), &mut vitals_low, &mut armor_low);

        let mut vitals_high = PlayerVitals::default();
        let mut armor_high = ArmorProfile::plate_carrier_and_helmet();
        let out_high =
            validate_ballistic_hit_against_player(&make_input(high_ap_spec), &mut vitals_high, &mut armor_high);

        assert!(out_low.accepted && out_high.accepted);
        let d_low = out_low.damage.unwrap();
        let d_high = out_high.damage.unwrap();
        assert!(
            d_high.health_damage_applied > d_low.health_damage_applied,
            "expected high AP ({}) > low AP ({})",
            d_high.health_damage_applied,
            d_low.health_damage_applied
        );
        assert!(armor_high.armor_durability01 < 1.0);
    }

    #[test]
    fn p2_explosion_fire_chemical_and_drowning_damage_profiles() {
        let mut vitals = PlayerVitals::default();
        let mut armor = ArmorProfile::plate_carrier_and_helmet();
        let drown_req = HitDamageRequest::from_melee(
            None,
            1,
            HitZone::Torso,
            DamageType::Drowning,
            MeleeProfile {
                health_damage: 20.0,
                blood_damage: 0.0,
                shock_damage: 5.0,
                bleed_probability: 0.0,
            },
            1,
        );
        let d_out = resolve_hit_against_player(&mut vitals, &mut armor, &drown_req);
        assert!((d_out.health_damage_applied - 20.0).abs() < 0.01);
        assert!((armor.armor_durability01 - 1.0).abs() < 0.001, "drowning bypasses armor");

        let fire_req = HitDamageRequest::from_melee(
            None,
            1,
            HitZone::Torso,
            DamageType::Fire,
            MeleeProfile {
                health_damage: 15.0,
                blood_damage: 0.0,
                shock_damage: 0.0,
                bleed_probability: 0.0,
            },
            2,
        );
        let f_out = resolve_hit_against_player(&mut vitals, &mut armor, &fire_req);
        assert!((f_out.health_damage_applied - 15.0).abs() < 0.01);

        let exp_req = HitDamageRequest::from_explosion(Some(2), 1, 2.0, 10.0, 120.0, 3);
        let e_out = resolve_hit_against_player(&mut vitals, &mut armor, &exp_req);
        assert!(e_out.health_damage_applied > 0.0);
        assert!(armor.armor_durability01 < 1.0, "explosion degrades armor");
    }

    #[test]
    fn branchless_combat_nan_inf_and_health_level_parity() {
        // Exact health_level_0_to_4 boundaries and non-finite guards
        assert_eq!(health_level_0_to_4(70.0, 100.0), (HEALTH_LEVEL_PRISTINE, false));
        assert_eq!(health_level_0_to_4(69.999, 100.0), (HEALTH_LEVEL_WORN, false));
        assert_eq!(health_level_0_to_4(50.0, 100.0), (HEALTH_LEVEL_WORN, false));
        assert_eq!(health_level_0_to_4(49.999, 100.0), (HEALTH_LEVEL_DAMAGED, false));
        assert_eq!(health_level_0_to_4(30.0, 100.0), (HEALTH_LEVEL_DAMAGED, false));
        assert_eq!(health_level_0_to_4(29.999, 100.0), (HEALTH_LEVEL_BADLY_DAMAGED, false));
        assert_eq!(health_level_0_to_4(0.0, 100.0), (HEALTH_LEVEL_RUINED, true));
        assert_eq!(health_level_0_to_4(f32::NAN, 100.0), (HEALTH_LEVEL_RUINED, true));
        assert_eq!(health_level_0_to_4(f32::INFINITY, 100.0), (HEALTH_LEVEL_RUINED, true));

        // compute_distance_falloff parity for NaN, +Inf, -Inf, negative, and zero range
        assert!((compute_distance_falloff(f32::NAN, 450.0, 0.25) - 0.25).abs() < 1e-6);
        assert!((compute_distance_falloff(f32::INFINITY, 450.0, 0.25) - 0.25).abs() < 1e-6);
        assert!((compute_distance_falloff(f32::NEG_INFINITY, 450.0, 0.25) - 0.25).abs() < 1e-6);
        assert!((compute_distance_falloff(-5.0, 450.0, 0.25) - 1.0).abs() < 1e-6);
        assert!((compute_distance_falloff(100.0, f32::NAN, 0.25) - 1.0).abs() < 1e-6);
        assert!((compute_distance_falloff(100.0, 0.0, 0.25) - 1.0).abs() < 1e-6);

        // sanitize_non_negative & sanitize_unit_clamp parity for NaN, +-Inf, -0.0
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, -0.0, 0.0] {
            assert_eq!(sanitize_non_negative(bad), 0.0);
            assert_eq!(sanitize_unit_clamp(bad, 0.95), 0.0);
        }
        assert_eq!(sanitize_unit_clamp(2.5, 0.95), 0.95);
        assert_eq!(sanitize_unit_clamp(0.5, 0.95), 0.5);

        // Non-finite armor durability yields zero mitigation without NaN corruption
        let mut vitals = PlayerVitals::default();
        let mut armor = ArmorProfile {
            armor_durability01: f32::NAN,
            ..ArmorProfile::plate_carrier_and_helmet()
        };
        let req = HitDamageRequest::from_ballistic(
            Some(1),
            2,
            HitZone::Torso,
            BallisticProfile::rifle_556(),
            50.0,
            7,
        );
        let out = resolve_hit_against_player(&mut vitals, &mut armor, &req);
        assert_eq!(out.armor_mitigation, 0.0);
        assert!(out.remaining_health.is_finite() && out.remaining_health > 0.0);
    }

    #[test]
    fn manual_action_external_mag_cycling_and_ammo_box_helpers() {
        for rifle in ["CR527", "CZ527", "CZ550", "SSG82", "Pioneer", "Scout", "SV98"] {
            let mut w = WeaponRuntimeState::new(rifle, false);
            assert!(!w.spec().auto_cycles_action, "{rifle} must be manual action");
            assert_eq!(w.spec().internal_mag_capacity, 0, "{rifle} uses external mag");

            let mut mag_ammo = 5u16;
            let attach = w.apply_weapon_action(AT_WPN_ATTACH_MAGAZINE, Some(0x1111), Some(&mut mag_ammo));
            assert!(attach.accepted && w.has_live_round());
            assert_eq!(mag_ammo, 4);

            // Firing ejects/spends the chambered round and leaves chamber_fired_out = true.
            let shot = w.try_fire(1_000, Some(&mut mag_ammo), 77);
            assert!(shot.fired);
            assert!(!w.has_live_round());
            assert!(w.chamber_fired_out);
            assert_eq!(mag_ammo, 4);

            // Mechanism remote event cycles next round from attached magazine.
            w.apply_remote_event_with_mag(
                WeaponRemoteEventKind::Mechanism as i32,
                Some(0x1111),
                Some(&mut mag_ammo),
            );
            assert!(w.has_live_round(), "{rifle} must chamber next round on Mechanism");
            assert!(!w.chamber_fired_out);
            assert_eq!(mag_ammo, 3);
        }

        // Empty magazine leaves chamber empty on Mechanism.
        let mut ssg = WeaponRuntimeState::new("SSG82", false);
        let mut one = 1u16;
        assert!(ssg.apply_weapon_action(AT_WPN_ATTACH_MAGAZINE, Some(0x2222), Some(&mut one)).accepted);
        assert_eq!(one, 0);
        assert!(ssg.try_fire(1_000, Some(&mut one), 1).fired);
        ssg.apply_remote_event_with_mag(WeaponRemoteEventKind::Mechanism as i32, Some(0x2222), Some(&mut one));
        assert!(!ssg.has_live_round());

        // Ammo box unpack and magazine/ammo compatibility checks.
        let box_556 = unpack_ammo_box("AmmoBox_556x45_20Rnd").unwrap();
        assert_eq!(box_556.ammo_classname, "Ammo_556x45");
        assert_eq!(box_556.count, 20);
        assert!(ammo_compatible_with_magazine("Ammo_556x45", "Mag_STANAG_30Rnd"));
        assert!(!ammo_compatible_with_magazine("Ammo_762x39", "Mag_STANAG_30Rnd"));
        assert_eq!(loose_ammo_for_magazine("Mag_CZ550_10Rnd"), Some("Ammo_308Win"));
        assert!(weapon_compatible_with_magazine("CZ550", "Mag_CZ550_10Rnd"));
        assert!(!weapon_compatible_with_magazine("CZ550", "Mag_STANAG_30Rnd"));

        // Mag_Bizon_64Rnd (9x19) and Mag_Pioneer_5Rnd (5.56x45) compatibility + loose ammo.
        assert_eq!(magazine_caliber_tag("Mag_Bizon_64Rnd"), Some("9x19"));
        assert_eq!(magazine_caliber_tag("Mag_Pioneer_5Rnd"), Some("556x45"));
        assert_eq!(loose_ammo_for_magazine("Mag_Bizon_64Rnd"), Some("Ammo_9x19"));
        assert_eq!(loose_ammo_for_magazine("Mag_Pioneer_5Rnd"), Some("Ammo_556x45"));
        assert!(ammo_compatible_with_magazine("Ammo_9x19", "Mag_Bizon_64Rnd"));
        assert!(ammo_compatible_with_magazine("Ammo_556x45", "Mag_Pioneer_5Rnd"));
        assert!(weapon_compatible_with_magazine("Bizon", "Mag_Bizon_64Rnd"));
        assert!(weapon_compatible_with_magazine("Pioneer", "Mag_Pioneer_5Rnd"));

        // AT_WPN_EJECT_BULLET must NOT burn mag ammo when a live round is already chambered.
        let mut live_rifle = WeaponRuntimeState::new("CZ550", false);
        let mut rifle_mag = 5u16;
        assert!(live_rifle.apply_weapon_action(AT_WPN_ATTACH_MAGAZINE, Some(0x3333), Some(&mut rifle_mag)).accepted);
        assert_eq!(rifle_mag, 4);
        assert!(live_rifle.has_live_round());
        assert!(!live_rifle.apply_weapon_action(AT_WPN_EJECT_BULLET, None, Some(&mut rifle_mag)).accepted);
        assert_eq!(rifle_mag, 4, "live chamber must not burn magazine ammo on AT_WPN_EJECT_BULLET");
        assert!(live_rifle.has_live_round());
    }

    #[test]
    fn sharp_melee_tools_cause_high_bleed_probability() {
        for name in [
            "Pickaxe",
            "Screwdriver",
            "Jambiya",
            "KitchenKnife",
            "Hacksaw",
            "Pitchfork",
            "BarbedBaseballBat",
            "NailedBaseballBat",
        ] {
            let spec = MeleeWeaponSpec::from_weapon_classname(Some(name));
            assert!(spec.is_sharp, "{name} must be classified as sharp");
            assert!(
                spec.light_profile.bleed_probability >= 0.50,
                "{name} light bleed probability too low: {}",
                spec.light_profile.bleed_probability
            );
            assert!(
                spec.heavy_profile.bleed_probability >= 0.80,
                "{name} heavy bleed probability too low: {}",
                spec.heavy_profile.bleed_probability
            );
        }
    }
}
