//! Deterministic server world clock, time acceleration, and smooth weather
//! interpolation (`WorldEnvironment`, `WeatherState`, `GameDateTime`).

use crate::mission_server::config::{WeatherInitConfig, WorldDate, WorldInitConfig};
use serde::{Deserialize, Serialize};
use std::f32::consts::{PI, TAU};

const GAME_DAY_START_HOUR: u8 = 6;
const GAME_NIGHT_START_HOUR: u8 = 20;
const DAY_DURATION_GAME_SECS: f64 = 14.0 * 3600.0;
const NIGHT_DURATION_GAME_SECS: f64 = 10.0 * 3600.0;
const FULL_DAY_GAME_SECS: f64 = DAY_DURATION_GAME_SECS + NIGHT_DURATION_GAME_SECS;
const DEFAULT_BROADCAST_INTERVAL_SECS: f64 = 10.0;
const MAX_WIND_SPEED: f32 = 100.0;

/// Sub-minute calendar clock used by [`WorldEnvironment`] for smooth `dt_secs` progression.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GameDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: f64,
}

impl GameDateTime {
    /// Creates a new `GameDateTime`.
    pub const fn new(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: f64) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    /// Returns `true` when calendar components and fractional seconds fall in valid ranges.
    pub fn is_valid(self) -> bool {
        self.second.is_finite()
            && (0.0..60.0).contains(&self.second)
            && self.to_world_date().is_valid()
    }

    /// Returns `true` during ChernarusPlus daytime (`06:00:00..20:00:00`).
    pub const fn is_daytime(self) -> bool {
        self.hour >= GAME_DAY_START_HOUR && self.hour < GAME_NIGHT_START_HOUR
    }

    /// Returns `true` during ChernarusPlus nighttime (`20:00:00..06:00:00`).
    pub const fn is_nighttime(self) -> bool {
        !self.is_daytime()
    }

    /// Converts to whole-minute [`WorldDate`].
    pub const fn to_world_date(self) -> WorldDate {
        WorldDate::new(
            self.year,
            self.month as i32,
            self.day as i32,
            self.hour as i32,
            self.minute as i32,
        )
    }

    /// Game-clock seconds remaining until the next `06:00:00` or `20:00:00` boundary.
    pub fn seconds_until_next_day_night_transition(self) -> f64 {
        let sec_of_day =
            f64::from(self.hour) * 3600.0 + f64::from(self.minute) * 60.0 + self.second;
        let next_edge = if self.hour < GAME_DAY_START_HOUR {
            f64::from(GAME_DAY_START_HOUR) * 3600.0
        } else if self.hour < GAME_NIGHT_START_HOUR {
            f64::from(GAME_NIGHT_START_HOUR) * 3600.0
        } else {
            f64::from(GAME_DAY_START_HOUR + 24) * 3600.0
        };
        (next_edge - sec_of_day).max(0.0)
    }

    /// Deterministically advances the clock by `game_secs` game seconds.
    #[inline]
    pub fn advance_seconds(&mut self, game_secs: f64) {
        if !game_secs.is_finite() || game_secs <= 0.0 {
            return;
        }
        // Fast path for the common intra-minute tick when `second` stays in `[0.0, 60.0)`.
        let total_secs = self.second + game_secs;
        if total_secs < 60.0 && self.second >= 0.0 && (1..=12).contains(&self.month)
            && (1..=31).contains(&self.day)
            && self.hour < 24
            && self.minute < 60
            && (self.day <= 28 || self.to_world_date().is_valid())
        {
            self.second = total_secs;
            return;
        }
        if !self.is_valid() {
            return;
        }
        let add_mins = (total_secs / 60.0).floor();
        let rem_secs = total_secs - add_mins * 60.0;
        self.second = if !(0.0..60.0).contains(&rem_secs) {
            0.0
        } else {
            rem_secs
        };

        let mut remaining_mins = if add_mins.is_finite() && add_mins >= 0.0 {
            add_mins as u64
        } else {
            0
        };
        while remaining_mins > 0 {
            let chunk = remaining_mins.min(u64::from(u32::MAX)) as u32;
            let mut wd = self.to_world_date();
            wd.advance_minutes(chunk);
            self.year = wd.year;
            self.month = wd.month as u8;
            self.day = wd.day as u8;
            self.hour = wd.hour as u8;
            self.minute = wd.minute as u8;
            remaining_mins -= u64::from(chunk);
        }
    }
}

impl From<WorldDate> for GameDateTime {
    fn from(d: WorldDate) -> Self {
        Self {
            year: d.year,
            month: d.month.clamp(1, 12) as u8,
            day: d.day.clamp(1, 31) as u8,
            hour: d.hour.clamp(0, 23) as u8,
            minute: d.minute.clamp(0, 59) as u8,
            second: 0.0,
        }
    }
}

impl From<GameDateTime> for WorldDate {
    fn from(dt: GameDateTime) -> Self {
        dt.to_world_date()
    }
}

/// Instantaneous atmospheric/weather state on the server.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WeatherState {
    pub overcast: f32,
    pub fog: f32,
    pub rain: f32,
    pub wind_speed: f32,
    pub wind_dir: f32,
    pub storm: f32,
    pub snowfall: f32,
}

impl Default for WeatherState {
    fn default() -> Self {
        Self::from_init_config(&WeatherInitConfig::default())
    }
}

impl WeatherState {
    /// Builds initial runtime weather state from mission `WeatherInitConfig`.
    pub fn from_init_config(cfg: &WeatherInitConfig) -> Self {
        let initial_storm = if cfg.overcast >= cfg.storm_threshold {
            cfg.storm_density
        } else {
            0.0
        };
        Self {
            overcast: cfg.overcast,
            fog: cfg.fog,
            rain: cfg.rain,
            wind_speed: cfg.wind_magnitude,
            wind_dir: cfg.wind_direction_rad,
            storm: initial_storm,
            snowfall: cfg.snowfall,
        }
        .clamped()
    }

    /// Clamps all weather channels to valid physical ranges and wraps `wind_dir` into `[-PI, PI]`.
    pub fn clamped(self) -> Self {
        Self {
            overcast: clamp_01(self.overcast),
            fog: clamp_01(self.fog),
            rain: clamp_01(self.rain),
            wind_speed: clamp_finite(self.wind_speed, 0.0, MAX_WIND_SPEED),
            wind_dir: normalize_angle_pi(self.wind_dir),
            storm: clamp_01(self.storm),
            snowfall: clamp_01(self.snowfall),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct WeatherTarget {
    target: f32,
    remaining_secs: f32,
    active: bool,
}

impl Default for WeatherTarget {
    fn default() -> Self {
        Self {
            target: 0.0,
            remaining_secs: 0.0,
            active: false,
        }
    }
}

/// Snapshot emitted when [`WorldEnvironment`] reaches a dirty broadcast point.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentSyncSnapshot {
    pub server_time_secs: f64,
    pub date_time: GameDateTime,
    pub time_acceleration: f32,
    pub night_time_acceleration: f32,
    pub weather: WeatherState,
}

/// Authoritative server environment state tracking `serverTime`, day/night time
/// acceleration, smooth weather transitions, and network broadcast dirtiness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "WorldEnvironmentWire")]
pub struct WorldEnvironment {
    server_time_secs: f64,
    date_time: GameDateTime,
    time_acceleration: f32,
    night_time_acceleration: f32,
    weather: WeatherState,
    overcast_target: WeatherTarget,
    fog_target: WeatherTarget,
    rain_target: WeatherTarget,
    wind_speed_target: WeatherTarget,
    wind_dir_target: WeatherTarget,
    storm_target: WeatherTarget,
    snowfall_target: WeatherTarget,
    dirty: bool,
    broadcast_interval_secs: f64,
    elapsed_since_broadcast_secs: f64,
    #[serde(skip)]
    cached_ambient_chill_c: f32,
}

#[derive(Deserialize)]
struct WorldEnvironmentWire {
    server_time_secs: f64,
    date_time: GameDateTime,
    time_acceleration: f32,
    night_time_acceleration: f32,
    weather: WeatherState,
    overcast_target: WeatherTarget,
    fog_target: WeatherTarget,
    rain_target: WeatherTarget,
    wind_speed_target: WeatherTarget,
    wind_dir_target: WeatherTarget,
    storm_target: WeatherTarget,
    snowfall_target: WeatherTarget,
    dirty: bool,
    broadcast_interval_secs: f64,
    elapsed_since_broadcast_secs: f64,
}

impl From<WorldEnvironmentWire> for WorldEnvironment {
    fn from(w: WorldEnvironmentWire) -> Self {
        let cached_ambient_chill_c = compute_ambient_chill_c(w.date_time, &w.weather);
        Self {
            server_time_secs: w.server_time_secs,
            date_time: w.date_time,
            time_acceleration: w.time_acceleration,
            night_time_acceleration: w.night_time_acceleration,
            weather: w.weather,
            overcast_target: w.overcast_target,
            fog_target: w.fog_target,
            rain_target: w.rain_target,
            wind_speed_target: w.wind_speed_target,
            wind_dir_target: w.wind_dir_target,
            storm_target: w.storm_target,
            snowfall_target: w.snowfall_target,
            dirty: w.dirty,
            broadcast_interval_secs: w.broadcast_interval_secs,
            elapsed_since_broadcast_secs: w.elapsed_since_broadcast_secs,
            cached_ambient_chill_c,
        }
    }
}

#[inline]
fn compute_ambient_chill_c(date_time: GameDateTime, weather: &WeatherState) -> f32 {
    let night = if date_time.is_nighttime() { 1.6 } else { 0.0 };
    night
        + weather.rain * 1.8
        + weather.snowfall * 2.5
        + (weather.wind_speed * 0.05).clamp(0.0, 1.0) * 0.9
}

impl Default for WorldEnvironment {
    fn default() -> Self {
        Self::chernarus_plus()
    }
}

impl WorldEnvironment {
    /// Creates an environment from explicit date/time acceleration and starting weather.
    pub fn new(
        date_time: GameDateTime,
        time_acceleration: f32,
        night_time_acceleration: f32,
        weather: WeatherState,
    ) -> Self {
        let weather = weather.clamped();
        let cached_ambient_chill_c = compute_ambient_chill_c(date_time, &weather);
        Self {
            server_time_secs: 0.0,
            date_time,
            time_acceleration: sanitize_non_negative_f32(time_acceleration, 1.0),
            night_time_acceleration: sanitize_non_negative_f32(night_time_acceleration, 1.0),
            weather,
            overcast_target: WeatherTarget::default(),
            fog_target: WeatherTarget::default(),
            rain_target: WeatherTarget::default(),
            wind_speed_target: WeatherTarget::default(),
            wind_dir_target: WeatherTarget::default(),
            storm_target: WeatherTarget::default(),
            snowfall_target: WeatherTarget::default(),
            dirty: true,
            broadcast_interval_secs: DEFAULT_BROADCAST_INTERVAL_SECS,
            elapsed_since_broadcast_secs: 0.0,
            cached_ambient_chill_c,
        }
    }

    #[inline]
    fn refresh_ambient_chill(&mut self) {
        self.cached_ambient_chill_c = compute_ambient_chill_c(self.date_time, &self.weather);
    }

    /// Initializes the vanilla ChernarusPlus 1.30 environment defaults.
    pub fn chernarus_plus() -> Self {
        Self::from_world_config(&WorldInitConfig::chernarus_plus())
    }

    /// Initializes the environment from [`WorldInitConfig`].
    pub fn from_world_config(cfg: &WorldInitConfig) -> Self {
        Self::new(
            GameDateTime::from(cfg.time.default_date),
            cfg.time.day_time_acceleration,
            cfg.time.night_time_acceleration,
            WeatherState::from_init_config(&cfg.weather),
        )
    }

    pub fn server_time_secs(&self) -> f64 {
        self.server_time_secs
    }

    pub fn set_server_time_secs(&mut self, server_time_secs: f64) {
        if server_time_secs.is_finite() && server_time_secs >= 0.0 {
            self.server_time_secs = server_time_secs;
            self.dirty = true;
        }
    }

    #[inline]
    pub fn date_time(&self) -> GameDateTime {
        self.date_time
    }

    pub fn set_date_time(&mut self, date_time: GameDateTime) {
        if date_time.is_valid() {
            self.date_time = date_time;
            self.refresh_ambient_chill();
            self.dirty = true;
        }
    }

    pub fn time_acceleration(&self) -> f32 {
        self.time_acceleration
    }

    pub fn set_time_acceleration(&mut self, accel: f32) {
        if accel.is_finite() && accel >= 0.0 {
            self.time_acceleration = accel;
            self.dirty = true;
        }
    }

    pub fn night_time_acceleration(&self) -> f32 {
        self.night_time_acceleration
    }

    pub fn set_night_time_acceleration(&mut self, night_accel: f32) {
        if night_accel.is_finite() && night_accel >= 0.0 {
            self.night_time_acceleration = night_accel;
            self.dirty = true;
        }
    }

    /// Returns the instantaneous time multiplier (`time_acceleration` in daytime,
    /// `time_acceleration * night_time_acceleration` at night).
    #[inline]
    pub fn effective_time_acceleration(&self) -> f64 {
        let base = f64::from(self.time_acceleration.max(0.0));
        if self.date_time.is_daytime() {
            base
        } else {
            base * f64::from(self.night_time_acceleration.max(0.0))
        }
    }

    #[inline]
    pub fn weather(&self) -> WeatherState {
        self.weather
    }

    /// Cached ambient chill factor (°C) used by `SurvivalEngine::step_player` (O(1) single-load read).
    #[inline]
    pub fn ambient_chill_c(&self) -> f32 {
        self.cached_ambient_chill_c
    }

    pub fn broadcast_interval_secs(&self) -> f64 {
        self.broadcast_interval_secs
    }

    pub fn set_broadcast_interval_secs(&mut self, interval_secs: f64) {
        if interval_secs.is_finite() && interval_secs >= 0.0 {
            self.broadcast_interval_secs = interval_secs;
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
        self.elapsed_since_broadcast_secs = 0.0;
    }

    pub fn snapshot(&self) -> EnvironmentSyncSnapshot {
        EnvironmentSyncSnapshot {
            server_time_secs: self.server_time_secs,
            date_time: self.date_time,
            time_acceleration: self.time_acceleration,
            night_time_acceleration: self.night_time_acceleration,
            weather: self.weather,
        }
    }

    /// Returns `Some(snapshot)` and clears the dirty flag if an environment broadcast is due.
    pub fn take_dirty_snapshot(&mut self) -> Option<EnvironmentSyncSnapshot> {
        if !self.dirty {
            return None;
        }
        let snap = self.snapshot();
        self.clear_dirty();
        Some(snap)
    }

    pub fn set_overcast_target(&mut self, target: f32, duration_secs: f32) {
        let changed = set_scalar_target(
            &mut self.weather.overcast,
            &mut self.overcast_target,
            clamp_01(target),
            duration_secs,
        );
        if changed {
            self.dirty = true;
        }
    }

    pub fn set_fog_target(&mut self, target: f32, duration_secs: f32) {
        let changed = set_scalar_target(
            &mut self.weather.fog,
            &mut self.fog_target,
            clamp_01(target),
            duration_secs,
        );
        if changed {
            self.dirty = true;
        }
    }

    pub fn set_rain_target(&mut self, target: f32, duration_secs: f32) {
        let changed = set_scalar_target(
            &mut self.weather.rain,
            &mut self.rain_target,
            clamp_01(target),
            duration_secs,
        );
        if changed {
            self.refresh_ambient_chill();
            self.dirty = true;
        }
    }

    pub fn set_wind_speed_target(&mut self, target: f32, duration_secs: f32) {
        let changed = set_scalar_target(
            &mut self.weather.wind_speed,
            &mut self.wind_speed_target,
            clamp_finite(target, 0.0, MAX_WIND_SPEED),
            duration_secs,
        );
        if changed {
            self.refresh_ambient_chill();
            self.dirty = true;
        }
    }

    pub fn set_wind_dir_target(&mut self, target_rad: f32, duration_secs: f32) {
        let wrapped = normalize_angle_pi(target_rad);
        let changed = set_angle_target(
            &mut self.weather.wind_dir,
            &mut self.wind_dir_target,
            wrapped,
            duration_secs,
        );
        if changed {
            self.dirty = true;
        }
    }

    pub fn set_wind_target(&mut self, wind_speed: f32, wind_dir_rad: f32, duration_secs: f32) {
        self.set_wind_speed_target(wind_speed, duration_secs);
        self.set_wind_dir_target(wind_dir_rad, duration_secs);
    }

    pub fn set_storm_target(&mut self, target: f32, duration_secs: f32) {
        let changed = set_scalar_target(
            &mut self.weather.storm,
            &mut self.storm_target,
            clamp_01(target),
            duration_secs,
        );
        if changed {
            self.dirty = true;
        }
    }

    pub fn set_snowfall_target(&mut self, target: f32, duration_secs: f32) {
        let changed = set_scalar_target(
            &mut self.weather.snowfall,
            &mut self.snowfall_target,
            clamp_01(target),
            duration_secs,
        );
        if changed {
            self.refresh_ambient_chill();
            self.dirty = true;
        }
    }

    /// Sets interpolation targets for all seven weather channels simultaneously.
    pub fn set_weather_target(&mut self, target: WeatherState, duration_secs: f32) {
        self.set_overcast_target(target.overcast, duration_secs);
        self.set_fog_target(target.fog, duration_secs);
        self.set_rain_target(target.rain, duration_secs);
        self.set_wind_speed_target(target.wind_speed, duration_secs);
        self.set_wind_dir_target(target.wind_dir, duration_secs);
        self.set_storm_target(target.storm, duration_secs);
        self.set_snowfall_target(target.snowfall, duration_secs);
    }

    /// Advances `serverTime`, game date/time (respecting day/night acceleration),
    /// smooth weather interpolation, and periodic network broadcast dirtiness.
    #[inline]
    pub fn step(&mut self, dt_secs: f64) {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return;
        }

        let prev_night = self.date_time.is_nighttime();
        self.server_time_secs += dt_secs;
        self.advance_clock_by_real_secs(dt_secs);

        let dt_f32 = dt_secs as f32;
        let mut weather_changed = false;
        let mut chill_dirty = prev_night != self.date_time.is_nighttime();
        if self.overcast_target.active
            || self.fog_target.active
            || self.rain_target.active
            || self.wind_speed_target.active
            || self.wind_dir_target.active
            || self.storm_target.active
            || self.snowfall_target.active
        {
            weather_changed |= step_scalar_target(
                &mut self.weather.overcast,
                &mut self.overcast_target,
                dt_f32,
            );
            weather_changed |=
                step_scalar_target(&mut self.weather.fog, &mut self.fog_target, dt_f32);
            let rain_changed =
                step_scalar_target(&mut self.weather.rain, &mut self.rain_target, dt_f32);
            let wind_changed = step_scalar_target(
                &mut self.weather.wind_speed,
                &mut self.wind_speed_target,
                dt_f32,
            );
            weather_changed |= step_angle_target(
                &mut self.weather.wind_dir,
                &mut self.wind_dir_target,
                dt_f32,
            );
            weather_changed |=
                step_scalar_target(&mut self.weather.storm, &mut self.storm_target, dt_f32);
            let snow_changed = step_scalar_target(
                &mut self.weather.snowfall,
                &mut self.snowfall_target,
                dt_f32,
            );
            weather_changed |= rain_changed | wind_changed | snow_changed;
            chill_dirty |= rain_changed | wind_changed | snow_changed;
        }

        if chill_dirty {
            self.refresh_ambient_chill();
        }

        self.elapsed_since_broadcast_secs += dt_secs;
        let periodic_due = self.broadcast_interval_secs > 0.0
            && self.elapsed_since_broadcast_secs >= self.broadcast_interval_secs;
        if weather_changed || periodic_due {
            self.dirty = true;
        }
    }

    #[inline]
    fn advance_clock_by_real_secs(&mut self, dt_secs: f64) {
        let day_rate = f64::from(self.time_acceleration.max(0.0));
        if day_rate <= 0.0 {
            return;
        }
        // Ultra-fast path: common tick stays inside current minute (and thus current day/night half).
        let rate = self.effective_time_acceleration();
        if rate > 0.0 {
            let game_delta = dt_secs * rate;
            let total_secs = self.date_time.second + game_delta;
            if total_secs < 60.0
                && self.date_time.second >= 0.0
                && (1..=12).contains(&self.date_time.month)
                && (1..=31).contains(&self.date_time.day)
                && self.date_time.hour < 24
                && self.date_time.minute < 60
                && (self.date_time.day <= 28 || self.date_time.to_world_date().is_valid())
            {
                self.date_time.second = total_secs;
                return;
            }
        }
        if !self.date_time.is_valid() {
            return;
        }
        let night_mult = f64::from(self.night_time_acceleration.max(0.0));
        let mut remaining_real = dt_secs;

        if night_mult > 0.0 {
            let full_cycle_real =
                DAY_DURATION_GAME_SECS / day_rate + NIGHT_DURATION_GAME_SECS / (day_rate * night_mult);
            if full_cycle_real > 0.0 && remaining_real >= full_cycle_real {
                let whole_cycles = (remaining_real / full_cycle_real).floor();
                if whole_cycles >= 1.0 {
                    self.date_time
                        .advance_seconds(whole_cycles * FULL_DAY_GAME_SECS);
                    remaining_real -= whole_cycles * full_cycle_real;
                }
            }
        }

        for _ in 0..8 {
            if remaining_real <= 1e-12 {
                break;
            }
            let rate = self.effective_time_acceleration();
            if rate <= 0.0 {
                break;
            }
            let secs_to_edge = self.date_time.seconds_until_next_day_night_transition();
            let real_to_edge = secs_to_edge / rate;
            if remaining_real <= real_to_edge + 1e-12 {
                self.date_time.advance_seconds(remaining_real * rate);
                break;
            }
            self.date_time.advance_seconds(secs_to_edge);
            remaining_real -= real_to_edge;
        }
    }
}

fn sanitize_non_negative_f32(val: f32, fallback: f32) -> f32 {
    if val.is_finite() && val >= 0.0 {
        val
    } else {
        fallback
    }
}

fn clamp_01(val: f32) -> f32 {
    clamp_finite(val, 0.0, 1.0)
}

fn clamp_finite(val: f32, min: f32, max: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        min
    }
}

fn normalize_angle_pi(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    let wrapped = (angle + PI).rem_euclid(TAU) - PI;
    if wrapped <= -PI { PI } else { wrapped }
}

fn shortest_angle_diff(target: f32, current: f32) -> f32 {
    normalize_angle_pi(target - current)
}

fn set_scalar_target(
    current: &mut f32,
    slot: &mut WeatherTarget,
    clamped_target: f32,
    duration_secs: f32,
) -> bool {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        let changed = (*current - clamped_target).abs() > 1e-6;
        *current = clamped_target;
        *slot = WeatherTarget::default();
        changed
    } else {
        *slot = WeatherTarget {
            target: clamped_target,
            remaining_secs: duration_secs,
            active: true,
        };
        false
    }
}

fn set_angle_target(
    current: &mut f32,
    slot: &mut WeatherTarget,
    wrapped_target: f32,
    duration_secs: f32,
) -> bool {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        let changed = shortest_angle_diff(wrapped_target, *current).abs() > 1e-6;
        *current = wrapped_target;
        *slot = WeatherTarget::default();
        changed
    } else {
        *slot = WeatherTarget {
            target: wrapped_target,
            remaining_secs: duration_secs,
            active: true,
        };
        false
    }
}

fn step_scalar_target(current: &mut f32, slot: &mut WeatherTarget, dt_secs: f32) -> bool {
    if !slot.active || dt_secs <= 0.0 {
        return false;
    }
    let prev = *current;
    if dt_secs >= slot.remaining_secs || slot.remaining_secs <= 0.0 {
        *current = slot.target;
        *slot = WeatherTarget::default();
    } else {
        let alpha = (dt_secs / slot.remaining_secs).clamp(0.0, 1.0);
        *current += (slot.target - *current) * alpha;
        slot.remaining_secs -= dt_secs;
    }
    (*current - prev).abs() > 1e-6
}

fn step_angle_target(current: &mut f32, slot: &mut WeatherTarget, dt_secs: f32) -> bool {
    if !slot.active || dt_secs <= 0.0 {
        return false;
    }
    let prev = *current;
    if dt_secs >= slot.remaining_secs || slot.remaining_secs <= 0.0 {
        *current = normalize_angle_pi(slot.target);
        *slot = WeatherTarget::default();
    } else {
        let alpha = (dt_secs / slot.remaining_secs).clamp(0.0, 1.0);
        let delta = shortest_angle_diff(slot.target, *current);
        *current = normalize_angle_pi(*current + delta * alpha);
        slot.remaining_secs -= dt_secs;
    }
    shortest_angle_diff(*current, prev).abs() > 1e-6
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn clock_progresses_deterministically_across_day_and_night_acceleration() {
        // Start at 19:50:00 (daytime), day accel = 10x, night accel = 3x (so 30x at night).
        // Real 60s -> 600 game secs (10m) brings clock to 20:00:00.
        // Next real 60s -> 1800 game secs (30m) brings clock to 20:30:00.
        let start = GameDateTime::new(2026, 9, 20, 19, 50, 0.0);
        let mut stepped = WorldEnvironment::new(start, 10.0, 3.0, WeatherState::default());
        let mut batched = stepped.clone();

        for _ in 0..120 {
            stepped.step(1.0);
        }
        batched.step(120.0);

        assert!((stepped.server_time_secs() - 120.0).abs() < 1e-9);
        assert!((batched.server_time_secs() - 120.0).abs() < 1e-9);

        let dt = stepped.date_time();
        assert_eq!((dt.year, dt.month, dt.day, dt.hour, dt.minute), (2026, 9, 20, 20, 30));
        assert!(dt.second < 1e-6);

        let dt_batched = batched.date_time();
        assert_eq!(
            (dt_batched.year, dt_batched.month, dt_batched.day, dt_batched.hour, dt_batched.minute),
            (dt.year, dt.month, dt.day, dt.hour, dt.minute)
        );
        assert!((dt_batched.second - dt.second).abs() < 1e-6);
    }

    #[test]
    fn clock_rolls_month_and_handles_multi_day_steps() {
        // 2026-09-30 23:00:00 with 12x day and 2x night acceleration.
        // Full 24h game cycle takes: 50400/12 + 36000/24 = 4200 + 1500 = 5700 real seconds.
        let start = GameDateTime::new(2026, 9, 30, 23, 0, 0.0);
        let mut env = WorldEnvironment::new(start, 12.0, 2.0, WeatherState::default());
        env.step(5700.0);
        let dt = env.date_time();
        assert_eq!((dt.year, dt.month, dt.day, dt.hour, dt.minute), (2026, 10, 1, 23, 0));
        assert!(dt.second < 1e-6);
    }

    #[test]
    fn weather_interpolates_all_channels_smoothly_and_wraps_wind_dir() {
        let initial = WeatherState {
            overcast: 0.2,
            fog: 0.0,
            rain: 0.0,
            wind_speed: 2.0,
            wind_dir: 3.0, // close to +PI
            storm: 0.0,
            snowfall: 0.0,
        };
        let mut env = WorldEnvironment::new(
            GameDateTime::new(2026, 9, 20, 12, 0, 0.0),
            12.0,
            1.0,
            initial,
        );
        assert!(env.take_dirty_snapshot().is_some());
        assert!(!env.is_dirty());

        let target = WeatherState {
            overcast: 0.8,
            fog: 0.4,
            rain: 0.6,
            wind_speed: 14.0,
            wind_dir: -3.0, // shortest arc passes through +-PI (~0.283 rad away, not 6.0 rad!)
            storm: 0.5,
            snowfall: 0.2,
        };
        env.set_weather_target(target, 10.0);
        assert!(!env.is_dirty());

        // Halfway at t = 5s
        env.step(5.0);
        assert!(env.is_dirty());
        let mid = env.weather();
        assert!(approx_eq(mid.overcast, 0.5, 1e-5));
        assert!(approx_eq(mid.fog, 0.2, 1e-5));
        assert!(approx_eq(mid.rain, 0.3, 1e-5));
        assert!(approx_eq(mid.wind_speed, 8.0, 1e-4));
        assert!(approx_eq(mid.storm, 0.25, 1e-5));
        assert!(approx_eq(mid.snowfall, 0.1, 1e-5));
        // Midpoint between 3.0 and -3.0 via +-PI is +-PI (~3.14159)
        assert!(mid.wind_dir.abs() > 3.13);

        // Clear dirty, then finish remaining 5s
        env.clear_dirty();
        env.step(5.0);
        assert!(env.is_dirty());
        let done = env.weather();
        assert!(approx_eq(done.overcast, 0.8, 1e-6));
        assert!(approx_eq(done.fog, 0.4, 1e-6));
        assert!(approx_eq(done.rain, 0.6, 1e-6));
        assert!(approx_eq(done.wind_speed, 14.0, 1e-5));
        assert!(approx_eq(done.wind_dir, -3.0, 1e-5));
        assert!(approx_eq(done.storm, 0.5, 1e-6));
        assert!(approx_eq(done.snowfall, 0.2, 1e-6));

        // Further steps without active transitions do not mark dirty until broadcast interval elapses.
        env.clear_dirty();
        env.set_broadcast_interval_secs(10.0);
        env.step(4.0);
        assert!(!env.is_dirty());
        env.step(6.0);
        assert!(env.is_dirty());
        let snap = env.take_dirty_snapshot().expect("periodic broadcast due");
        assert_eq!(snap.weather, done);
        assert!(!env.is_dirty());
    }

    #[test]
    fn immediate_weather_snap_and_chernarus_config_defaults_and_clamping() {
        let cfg = WorldInitConfig::chernarus_plus();
        let mut env = WorldEnvironment::from_world_config(&cfg);
        assert_eq!(env.time_acceleration(), cfg.time.day_time_acceleration);
        assert_eq!(
            env.night_time_acceleration(),
            cfg.time.night_time_acceleration
        );
        assert!(approx_eq(env.weather().overcast, cfg.weather.overcast, 1e-6));
        assert!(approx_eq(env.weather().fog, cfg.weather.fog, 1e-6));

        env.clear_dirty();
        env.set_overcast_target(5.0, 0.0);
        env.set_rain_target(-1.0, 0.0);
        env.set_wind_speed_target(f32::NAN, 0.0);
        assert!(env.is_dirty());
        assert!(approx_eq(env.weather().overcast, 1.0, 1e-6));
        assert!(approx_eq(env.weather().rain, 0.0, 1e-6));
        assert!(approx_eq(env.weather().wind_speed, 0.0, 1e-6));
    }

    #[test]
    fn cached_ambient_chill_tracks_day_night_weather_and_serde_roundtrip() {
        let mut env = WorldEnvironment::new(
            GameDateTime::new(2026, 9, 20, 19, 55, 0.0),
            10.0,
            1.0,
            WeatherState::default(),
        );
        let day_chill = env.ambient_chill_c();
        assert!(approx_eq(day_chill, compute_ambient_chill_c(env.date_time(), &env.weather()), 1e-6));

        // Cross into nighttime (20:00+) and verify cache updates
        env.step(60.0);
        assert!(env.date_time().is_nighttime());
        let night_chill = env.ambient_chill_c();
        assert!(night_chill > day_chill + 1.5);
        assert!(approx_eq(night_chill, compute_ambient_chill_c(env.date_time(), &env.weather()), 1e-6));

        // Smooth rain + wind + snowfall transition updates cache every dirty step
        env.set_rain_target(0.8, 10.0);
        env.set_snowfall_target(0.5, 10.0);
        env.set_wind_speed_target(20.0, 10.0);
        env.step(5.0);
        let storm_chill = env.ambient_chill_c();
        assert!(approx_eq(storm_chill, compute_ambient_chill_c(env.date_time(), &env.weather()), 1e-6));
        assert!(storm_chill > night_chill + 1.0);

        // JSON serialize -> deserialize recomputes exact cache without extra wire fields
        let json = serde_json::to_string(&env).expect("serialize");
        assert!(!json.contains("cached_ambient_chill_c"));
        let decoded: WorldEnvironment = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, env);
        assert!(approx_eq(decoded.ambient_chill_c(), storm_chill, 1e-6));
    }
}
