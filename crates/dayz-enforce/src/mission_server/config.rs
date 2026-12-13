//! Pure-Rust `WorldInitConfig` matching vanilla ChernarusPlus 1.30 `init.c`,
//! `cfgweather.xml`, `cfggameplay.json`, `db/globals.xml`, and `serverDZ.cfg`.

use crate::mission_entry::MissionDate;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Calendar date and wall-clock time on the mission world.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldDate {
    pub year: i32,
    pub month: i32,
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
}

impl WorldDate {
    pub const fn new(year: i32, month: i32, day: i32, hour: i32, minute: i32) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
        }
    }

    /// Checks whether the date components fall within valid Gregorian calendar ranges.
    #[inline]
    pub fn is_valid(self) -> bool {
        if !(1..=12).contains(&self.month)
            || !(0..=23).contains(&self.hour)
            || !(0..=59).contains(&self.minute)
        {
            return false;
        }
        let max_day = days_in_month(self.year, self.month);
        (1..=max_day).contains(&self.day)
    }

    /// Returns `true` when the hour is in ChernarusPlus daytime (06:00..20:00).
    #[inline]
    pub fn is_daytime(self) -> bool {
        (6..20).contains(&self.hour)
    }

    /// Advances the clock by `minutes` whole minutes, rolling hours, days, months, and years.
    pub fn advance_minutes(&mut self, minutes: u32) {
        if minutes == 0 || !self.is_valid() {
            return;
        }
        let total_minutes = u64::from(self.minute as u32) + u64::from(minutes);
        self.minute = (total_minutes % 60) as i32;
        let carry_hours = total_minutes / 60;

        let total_hours = u64::from(self.hour as u32) + carry_hours;
        self.hour = (total_hours % 24) as i32;
        let mut carry_days = total_hours / 24;

        while carry_days > 0 {
            let month_days = days_in_month(self.year, self.month) as u64;
            let remaining_in_month = month_days - (self.day as u64) + 1;
            if carry_days < remaining_in_month {
                self.day += carry_days as i32;
                carry_days = 0;
            } else {
                carry_days -= remaining_in_month;
                self.day = 1;
                if self.month == 12 {
                    self.month = 1;
                    self.year = self.year.saturating_add(1);
                } else {
                    self.month += 1;
                }
            }
        }
    }
}

impl From<MissionDate> for WorldDate {
    fn from(d: MissionDate) -> Self {
        Self {
            year: d.year,
            month: d.month,
            day: d.day,
            hour: d.hour,
            minute: d.minute,
        }
    }
}

impl From<WorldDate> for MissionDate {
    fn from(d: WorldDate) -> Self {
        Self {
            year: d.year,
            month: d.month,
            day: d.day,
            hour: d.hour,
            minute: d.minute,
        }
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Central Economy (CE) / Hive initialization defaults matching `init.c` and `db/globals.xml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CeInitConfig {
    /// Mirrors `Hive ce = CreateHive(); if (ce) ce.InitOffline();` in vanilla `init.c`.
    pub hive_enabled: bool,
    pub init_offline: bool,
    pub storage_auto_fix: bool,
    pub respawn_attempt: u32,
    pub respawn_limit: u32,
    pub spawn_initial: u32,
    pub cleanup_lifetime_dead_player_secs: u32,
    pub cleanup_lifetime_ruined_secs: u32,
}

impl Default for CeInitConfig {
    fn default() -> Self {
        Self {
            hive_enabled: true,
            init_offline: true,
            storage_auto_fix: true,
            respawn_attempt: 2,
            respawn_limit: 20,
            spawn_initial: 1200,
            cleanup_lifetime_dead_player_secs: 3600,
            cleanup_lifetime_ruined_secs: 330,
        }
    }
}

/// Date reset and time acceleration defaults matching `init.c` and `serverDZ.cfg`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimeInitConfig {
    /// Vanilla `init.c`: `int reset_month = 9;`
    pub reset_month: i32,
    /// Vanilla `init.c`: `int reset_day = 20;`
    pub reset_day: i32,
    /// Fallback/default date when starting a clean mission.
    pub default_date: WorldDate,
    /// `serverTimeAcceleration` in `serverDZ.cfg` (0..=24).
    pub day_time_acceleration: f32,
    /// `serverNightTimeAcceleration` in `serverDZ.cfg` (0.1..=64).
    pub night_time_acceleration: f32,
    /// `serverTimePersistent` in `serverDZ.cfg`.
    pub persistent_time: bool,
}

impl Default for TimeInitConfig {
    fn default() -> Self {
        Self {
            reset_month: 9,
            reset_day: 20,
            default_date: WorldDate::new(2026, 9, 20, 12, 0),
            day_time_acceleration: 12.0,
            night_time_acceleration: 1.0,
            persistent_time: false,
        }
    }
}

/// Weather defaults matching `dayzOffline.chernarusplus/cfgweather.xml` and `ChernarusPlusData`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeatherInitConfig {
    pub reset_from_storage: bool,
    pub xml_enabled: bool,
    pub overcast: f32,
    pub overcast_limits: (f32, f32),
    pub fog: f32,
    pub fog_limits: (f32, f32),
    pub rain: f32,
    pub rain_limits: (f32, f32),
    pub rain_overcast_thresholds: (f32, f32),
    pub rain_end_secs: f32,
    pub wind_magnitude: f32,
    pub wind_limits: (f32, f32),
    pub wind_direction_rad: f32,
    pub snowfall: f32,
    pub snowfall_limits: (f32, f32),
    pub storm_density: f32,
    pub storm_threshold: f32,
    pub storm_timeout_secs: f32,
}

impl Default for WeatherInitConfig {
    fn default() -> Self {
        Self {
            reset_from_storage: false,
            xml_enabled: false,
            overcast: 0.45,
            overcast_limits: (0.0, 1.0),
            fog: 0.05,
            fog_limits: (0.02, 0.08),
            rain: 0.0,
            rain_limits: (0.0, 1.0),
            rain_overcast_thresholds: (0.6, 1.0),
            rain_end_secs: 60.0,
            wind_magnitude: 8.0,
            wind_limits: (0.0, 20.0),
            wind_direction_rad: 0.0,
            snowfall: 0.0,
            snowfall_limits: (0.0, 0.0),
            storm_density: 1.0,
            storm_threshold: 0.9,
            storm_timeout_secs: 45.0,
        }
    }
}

/// Top-level vanilla ChernarusPlus world/mission initialization configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldInitConfig {
    pub world_name: String,
    pub mission_template: String,
    pub ce: CeInitConfig,
    pub time: TimeInitConfig,
    pub weather: WeatherInitConfig,
    pub lighting_config: u32,
    pub disable_personal_light: bool,
    pub disable_respawn_dialog: bool,
    pub logout_time_secs: u32,
    pub scheduler_players_per_tick: usize,
    pub max_players: usize,
    pub default_spawn_pos: [f32; 3],
}

impl Default for WorldInitConfig {
    fn default() -> Self {
        Self::chernarus_plus()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigValidationError {
    pub field: &'static str,
    pub message: &'static str,
}

impl fmt::Display for ConfigValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid config `{}`: {}", self.field, self.message)
    }
}

impl std::error::Error for ConfigValidationError {}

fn err(field: &'static str, message: &'static str) -> ConfigValidationError {
    ConfigValidationError { field, message }
}

impl WorldInitConfig {
    /// Vanilla 1.30 `dayzOffline.chernarusplus` defaults.
    pub fn chernarus_plus() -> Self {
        Self {
            world_name: "ChernarusPlus".to_string(),
            mission_template: "dayzOffline.chernarusplus".to_string(),
            ce: CeInitConfig::default(),
            time: TimeInitConfig::default(),
            weather: WeatherInitConfig::default(),
            lighting_config: 0,
            disable_personal_light: true,
            disable_respawn_dialog: false,
            logout_time_secs: 15,
            scheduler_players_per_tick: 5,
            max_players: 60,
            default_spawn_pos: [1189.3, 0.0, 5392.48],
        }
    }

    /// Evaluates the vanilla `init.c` date reset rule against `observed`.
    ///
    /// Dates inside `[reset_month/reset_day .. (reset_month + 1)/reset_day]` are preserved;
    /// dates outside that window are reset to `(observed.year, reset_month, reset_day, hour, minute)`.
    /// Returns `(effective_date, was_reset)`.
    pub fn apply_date_reset(&self, observed: WorldDate) -> (WorldDate, bool) {
        let rm = self.time.reset_month;
        let rd = self.time.reset_day;
        let should_reset = (observed.month == rm && observed.day < rd)
            || (observed.month == rm + 1 && observed.day > rd)
            || (observed.month < rm || observed.month > rm + 1);
        if should_reset {
            (
                WorldDate::new(observed.year, rm, rd, observed.hour, observed.minute),
                true,
            )
        } else {
            (observed, false)
        }
    }

    /// Validates all numeric bounds and invariants before mission initialization.
    pub fn validate(&self) -> Result<(), ConfigValidationError> {
        if self.world_name.trim().is_empty() {
            return Err(err("world_name", "must not be empty"));
        }
        if self.mission_template.trim().is_empty() {
            return Err(err("mission_template", "must not be empty"));
        }
        if !(1..=12).contains(&self.time.reset_month) {
            return Err(err("time.reset_month", "must be in 1..=12"));
        }
        let max_reset_day = days_in_month(self.time.default_date.year, self.time.reset_month);
        if !(1..=max_reset_day).contains(&self.time.reset_day) {
            return Err(err("time.reset_day", "must be valid day for reset_month"));
        }
        if !self.time.default_date.is_valid() {
            return Err(err("time.default_date", "must be a valid calendar date"));
        }
        if !self.time.day_time_acceleration.is_finite()
            || !(0.0..=24.0).contains(&self.time.day_time_acceleration)
        {
            return Err(err(
                "time.day_time_acceleration",
                "must be finite and in 0.0..=24.0",
            ));
        }
        if !self.time.night_time_acceleration.is_finite()
            || !(0.1..=64.0).contains(&self.time.night_time_acceleration)
        {
            return Err(err(
                "time.night_time_acceleration",
                "must be finite and in 0.1..=64.0",
            ));
        }

        let w = &self.weather;
        validate_range_01("weather.overcast", w.overcast, w.overcast_limits)?;
        validate_range_01("weather.fog", w.fog, w.fog_limits)?;
        validate_range_01("weather.rain", w.rain, w.rain_limits)?;
        validate_range_01("weather.snowfall", w.snowfall, w.snowfall_limits)?;
        validate_bounds(
            "weather.wind_magnitude",
            w.wind_magnitude,
            w.wind_limits,
            0.0,
            100.0,
        )?;
        if !w.wind_direction_rad.is_finite()
            || !(-std::f32::consts::TAU..=std::f32::consts::TAU).contains(&w.wind_direction_rad)
        {
            return Err(err(
                "weather.wind_direction_rad",
                "must be finite and within [-TAU, TAU]",
            ));
        }
        if !w.storm_density.is_finite()
            || !(0.0..=1.0).contains(&w.storm_density)
            || !w.storm_threshold.is_finite()
            || !(0.0..=1.0).contains(&w.storm_threshold)
            || !w.storm_timeout_secs.is_finite()
            || w.storm_timeout_secs < 0.0
        {
            return Err(err("weather.storm", "storm parameters out of bounds"));
        }
        if self.scheduler_players_per_tick == 0 {
            return Err(err("scheduler_players_per_tick", "must be >= 1"));
        }
        if self.max_players == 0 {
            return Err(err("max_players", "must be >= 1"));
        }
        if self.default_spawn_pos.iter().any(|v| !v.is_finite()) {
            return Err(err("default_spawn_pos", "coordinates must be finite"));
        }
        Ok(())
    }
}

fn validate_range_01(
    field: &'static str,
    val: f32,
    limits: (f32, f32),
) -> Result<(), ConfigValidationError> {
    validate_bounds(field, val, limits, 0.0, 1.0)
}

fn validate_bounds(
    field: &'static str,
    val: f32,
    limits: (f32, f32),
    domain_min: f32,
    domain_max: f32,
) -> Result<(), ConfigValidationError> {
    if !val.is_finite() || !limits.0.is_finite() || !limits.1.is_finite() {
        return Err(err(field, "values must be finite"));
    }
    if limits.0 < domain_min || limits.1 > domain_max || limits.0 > limits.1 {
        return Err(err(field, "limits out of domain"));
    }
    if val < limits.0 || val > limits.1 {
        return Err(err(field, "initial value outside configured limits"));
    }
    Ok(())
}
