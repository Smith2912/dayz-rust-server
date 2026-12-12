use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum FoodStageType {
    None = 0,
    Raw = 1,
    Baked = 2,
    Boiled = 3,
    Dried = 4,
    Burned = 5,
    Rotten = 6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum CookingMethodType {
    None = 0,
    Baking = 1,
    Boiling = 2,
    Drying = 3,
}

/// Retail `FireplaceFireState` enum (`FireplaceBase.c`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum FireplaceFireState {
    NoFire = 1,
    StartFire = 2,
    SmallFire = 3,
    NormalFire = 4,
    EndFire = 5,
    ExtinguishingFire = 6,
    ExtinguishedFire = 7,
    ReignitedFire = 8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CookingSlotState {
    pub item_oid: u64,
    pub classname: String,
    pub stage: FoodStageType,
    pub method: CookingMethodType,
    pub cooking_time_s: f32,
    pub temperature_c: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FireplaceState {
    pub entity_oid: u64,
    pub position: [f32; 3],
    pub is_burning: bool,
    pub has_ashes: bool,
    pub is_oven: bool,
    pub has_stone_circle: bool,
    pub roof_above: bool,
    pub no_ignite: bool,
    pub fire_state: FireplaceFireState,
    pub fuel_energy: f32,
    pub kindling_energy: f32,
    pub temperature_c: f32,
    pub wetness01: f32,
    pub cooking_slots: Vec<CookingSlotState>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireplaceTickOutcome {
    pub state_changed: bool,
    pub extinguished_by_rain: bool,
    pub burned_out: bool,
    pub finished_cooking_items: usize,
}

impl FireplaceState {
    pub fn new(entity_oid: u64, position: [f32; 3]) -> Self {
        Self {
            entity_oid,
            position,
            is_burning: false,
            has_ashes: false,
            is_oven: false,
            has_stone_circle: false,
            roof_above: false,
            no_ignite: false,
            fire_state: FireplaceFireState::NoFire,
            fuel_energy: 60.0,
            kindling_energy: 15.0,
            temperature_c: 20.0,
            wetness01: 0.0,
            cooking_slots: Vec::new(),
        }
    }

    pub fn add_consumable(&mut self, classname: &str, count: u16) -> bool {
        let low = classname.trim().to_ascii_lowercase();
        let n = f32::from(count.max(1));
        if low.contains("firewood") {
            self.fuel_energy = (self.fuel_energy + 100.0 * n).min(1200.0);
            true
        } else if low.contains("woodenstick") || low.contains("stick") {
            self.fuel_energy = (self.fuel_energy + 30.0 * n).min(1200.0);
            true
        } else if low.contains("rag")
            || low.contains("bandage")
            || low.contains("bark")
            || low.contains("paper")
            || low.contains("book")
        {
            self.kindling_energy = (self.kindling_energy + 10.0 * n).min(200.0);
            true
        } else {
            false
        }
    }

    pub fn total_energy(&self) -> f32 {
        self.fuel_energy + self.kindling_energy
    }

    pub fn try_ignite(
        &mut self,
        has_ignition_source: bool,
        wind_speed_01: f32,
        rain_intensity_01: f32,
    ) -> Result<(), &'static str> {
        if self.no_ignite {
            return Err("fireplace_cannot_ignite");
        }
        if !has_ignition_source {
            return Err("missing_ignition_source");
        }
        if self.is_burning {
            return Ok(());
        }
        if self.kindling_energy <= 0.1 && self.fuel_energy <= 1.0 {
            return Err("no_kindling_or_fuel");
        }
        if self.wetness01 > 0.7 && !self.is_oven {
            return Err("fireplace_too_wet");
        }
        if rain_intensity_01 > 0.35 && !self.roof_above && !self.is_oven {
            return Err("rain_blocks_ignition");
        }
        if wind_speed_01 > 0.85 && !self.has_stone_circle && !self.is_oven && !self.roof_above {
            return Err("wind_extinguished_spark");
        }
        self.is_burning = true;
        self.fire_state = if self.has_ashes {
            FireplaceFireState::ReignitedFire
        } else {
            FireplaceFireState::StartFire
        };
        self.temperature_c = self.temperature_c.max(220.0);
        Ok(())
    }

    pub fn extinguish(&mut self, by_water: bool) {
        self.is_burning = false;
        self.fire_state = FireplaceFireState::ExtinguishedFire;
        if by_water {
            self.wetness01 = (self.wetness01 + 0.5).min(1.0);
            self.temperature_c = self.temperature_c.min(90.0);
        }
    }

    pub fn attach_food_on_stick(&mut self, item_oid: u64, classname: &str) {
        if let Some(existing) = self.cooking_slots.iter_mut().find(|s| s.item_oid == item_oid) {
            existing.classname = classname.to_owned();
            return;
        }
        self.cooking_slots.push(CookingSlotState {
            item_oid,
            classname: classname.to_owned(),
            stage: FoodStageType::Raw,
            method: CookingMethodType::Baking,
            cooking_time_s: 0.0,
            temperature_c: 20.0,
        });
    }

    pub fn tick(
        &mut self,
        dt_s: f32,
        rain_intensity_01: f32,
        ambient_temp_c: f32,
    ) -> FireplaceTickOutcome {
        let mut outcome = FireplaceTickOutcome {
            state_changed: false,
            extinguished_by_rain: false,
            burned_out: false,
            finished_cooking_items: 0,
        };
        if dt_s <= 0.0 || !dt_s.is_finite() {
            return outcome;
        }

        let prev_burning = self.is_burning;
        let prev_state = self.fire_state;
        let prev_ashes = self.has_ashes;

        if self.is_burning {
            if rain_intensity_01 > 0.45 && !self.roof_above && !self.is_oven {
                self.wetness01 = (self.wetness01 + rain_intensity_01 * 0.05 * dt_s).min(1.0);
                if self.wetness01 >= 0.75 {
                    self.extinguish(true);
                    outcome.extinguished_by_rain = true;
                }
            } else {
                self.wetness01 = (self.wetness01 - 0.04 * dt_s).max(0.0);
            }
        } else if rain_intensity_01 > 0.05 && !self.roof_above && !self.is_oven {
            self.wetness01 = (self.wetness01 + rain_intensity_01 * 0.03 * dt_s).min(1.0);
        }

        if self.is_burning {
            let burn_rate = 1.0 * dt_s;
            if self.kindling_energy > 0.0 {
                self.kindling_energy = (self.kindling_energy - burn_rate).max(0.0);
            } else {
                self.fuel_energy = (self.fuel_energy - burn_rate).max(0.0);
            }
            self.has_ashes = true;
            let total = self.total_energy();
            if total <= 0.0 {
                self.is_burning = false;
                self.fire_state = FireplaceFireState::ExtinguishedFire;
                outcome.burned_out = true;
            } else {
                self.fire_state = if total < 20.0 {
                    FireplaceFireState::EndFire
                } else if total >= 120.0 {
                    FireplaceFireState::NormalFire
                } else {
                    FireplaceFireState::SmallFire
                };
                let target_temp = match self.fire_state {
                    FireplaceFireState::NormalFire => 850.0,
                    FireplaceFireState::SmallFire | FireplaceFireState::ReignitedFire => 650.0,
                    FireplaceFireState::StartFire => 420.0,
                    FireplaceFireState::EndFire => 320.0,
                    _ => ambient_temp_c,
                };
                self.temperature_c += (target_temp - self.temperature_c) * (0.25 * dt_s).clamp(0.0, 1.0);
            }

            // Advance cooking slots when fire is hot (>= 150 C).
            if self.temperature_c >= 150.0 {
                for slot in &mut self.cooking_slots {
                    slot.temperature_c =
                        (slot.temperature_c + 12.0 * dt_s).min(self.temperature_c.min(200.0));
                    if slot.temperature_c >= 100.0 {
                        slot.cooking_time_s += dt_s;
                        let target_stage = match (slot.method, slot.cooking_time_s) {
                            (CookingMethodType::Boiling, t) if t >= 20.0 => FoodStageType::Boiled,
                            (CookingMethodType::Drying, t) if t >= 35.0 => FoodStageType::Dried,
                            (_, t) if t >= 45.0 => FoodStageType::Burned,
                            (_, t) if t >= 15.0 => FoodStageType::Baked,
                            _ => slot.stage,
                        };
                        if target_stage != slot.stage {
                            slot.stage = target_stage;
                            if target_stage != FoodStageType::Burned {
                                outcome.finished_cooking_items += 1;
                            }
                        }
                    }
                }
            }
        } else {
            self.temperature_c += (ambient_temp_c - self.temperature_c) * (0.08 * dt_s).clamp(0.0, 1.0);
            if self.temperature_c < ambient_temp_c + 1.0
                && self.fire_state == FireplaceFireState::ExtinguishedFire
            {
                self.fire_state = FireplaceFireState::NoFire;
            }
        }

        if self.is_burning != prev_burning
            || self.fire_state != prev_state
            || self.has_ashes != prev_ashes
        {
            outcome.state_changed = true;
        }
        outcome
    }

    /// Warmth (+C/heat-comfort delta) & clothing drying boost at `distance_m` from this fireplace.
    pub fn radial_warmth_and_drying(&self, distance_m: f32) -> (f32, f32) {
        if !self.is_burning || !distance_m.is_finite() || distance_m > 5.0 {
            return (0.0, 0.0);
        }
        let atten = (1.0 - (distance_m.max(0.0) / 5.0)).clamp(0.0, 1.0);
        let temp_factor = ((self.temperature_c - 100.0) / 750.0).clamp(0.0, 1.0);
        let heat_comfort_gain = 18.0 * atten * temp_factor;
        let drying_rate_per_s = 0.035 * atten * temp_factor;
        (heat_comfort_gain, drying_rate_per_s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fireplace_ignite_burn_cook_and_extinguish_lifecycle() {
        let mut fp = FireplaceState::new(100, [5000.0, 10.0, 5000.0]);
        assert!(fp.try_ignite(true, 0.1, 0.8).is_err()); // blocked by rain outdoors
        assert!(fp.try_ignite(true, 0.1, 0.0).is_ok());
        assert!(fp.is_burning);

        fp.attach_food_on_stick(200, "ChickenBreastMeat");
        let mut baked = false;
        for _ in 0..30 {
            let out = fp.tick(1.0, 0.0, 15.0);
            if out.finished_cooking_items > 0 {
                baked = true;
            }
        }
        assert!(baked);
        assert_eq!(fp.cooking_slots[0].stage, FoodStageType::Baked);
        let (warmth, dry) = fp.radial_warmth_and_drying(1.5);
        assert!(warmth > 0.0 && dry > 0.0);

        fp.extinguish(true);
        assert!(!fp.is_burning);
        assert_eq!(fp.fire_state, FireplaceFireState::ExtinguishedFire);
    }
}
