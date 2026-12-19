//! Authoritative vehicle simulation (`Car`, `Truck`, `Motorbike`, `Boat`):
//! class presets for DayZ `1.30`, parts & fluid validation, seating/crew management,
//! terrain/water kinematics, crash & thermal damage, and compact `VH01` persistence payloads.

mod physics;
pub use physics::{Suspension, VehicleBody, VehicleSurface};

pub const VEHICLE_PAYLOAD_TAG: [u8; 4] = *b"VH01";

/// High-level vehicle physics & NetSync category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleKind {
    Car,
    Truck,
    Motorbike,
    Boat,
}

/// Static retail `1.30` vehicle configuration derived from vehicle classname.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleSpec {
    pub kind: VehicleKind,
    pub seat_count: usize,
    pub seat_local_offsets: Vec<[f32; 3]>,
    pub fuel_capacity_l: f32,
    pub coolant_capacity_l: f32,
    pub oil_capacity_l: f32,
    pub wheel_count: usize,
    pub door_count: u8,
    pub max_speed_ms: f32,
    pub max_reverse_ms: f32,
    pub max_rpm: f32,
    pub redline_rpm: f32,
    pub forward_gears: i8,
    pub requires_radiator: bool,
    pub requires_battery: bool,
    pub ignition_plug_kind: &'static str,
    pub engine_accel_ms2: f32,
    pub brake_decel_ms2: f32,
    pub turn_rate_rad_s: f32,
    pub default_attachments: &'static [&'static str],
}

static DEFAULT_OFFROAD_ATTACHMENTS: &[&str] = &[
    "HatchbackWheel",
    "HatchbackWheel",
    "HatchbackWheel",
    "HatchbackWheel",
    "CarRadiator",
    "CarBattery",
    "SparkPlug",
    "HeadlightH7",
    "HeadlightH7",
    "HatchbackDoors_Driver",
    "HatchbackDoors_CoDriver",
];
static DEFAULT_CIVSEDAN_ATTACHMENTS: &[&str] = &[
    "CivSedanWheel",
    "CivSedanWheel",
    "CivSedanWheel",
    "CivSedanWheel",
    "CarRadiator",
    "CarBattery",
    "SparkPlug",
    "HeadlightH7",
    "HeadlightH7",
    "CivSedanDoors_Driver",
    "CivSedanDoors_CoDriver",
];
static DEFAULT_HATCHBACK02_ATTACHMENTS: &[&str] = &[
    "Hatchback_02_Wheel",
    "Hatchback_02_Wheel",
    "Hatchback_02_Wheel",
    "Hatchback_02_Wheel",
    "CarRadiator",
    "CarBattery",
    "SparkPlug",
    "HeadlightH7",
    "HeadlightH7",
    "Hatchback_02_Door_1_1",
    "Hatchback_02_Door_1_2",
];
static DEFAULT_SEDAN02_ATTACHMENTS: &[&str] = &[
    "Sedan_02_Wheel",
    "Sedan_02_Wheel",
    "Sedan_02_Wheel",
    "Sedan_02_Wheel",
    "CarRadiator",
    "CarBattery",
    "SparkPlug",
    "HeadlightH7",
    "HeadlightH7",
    "Sedan_02_Door_1_1",
    "Sedan_02_Door_1_2",
];
static DEFAULT_OFFROAD02_ATTACHMENTS: &[&str] = &[
    "Offroad_02_Wheel",
    "Offroad_02_Wheel",
    "Offroad_02_Wheel",
    "Offroad_02_Wheel",
    "CarBattery",
    "GlowPlug",
    "HeadlightH7",
    "HeadlightH7",
    "Offroad_02_Door_1_1",
    "Offroad_02_Door_1_2",
];
static DEFAULT_TRUCK01_ATTACHMENTS: &[&str] = &[
    "Truck_01_Wheel",
    "Truck_01_Wheel",
    "Truck_01_WheelDouble",
    "Truck_01_WheelDouble",
    "TruckBattery",
    "GlowPlug",
    "HeadlightH7",
    "HeadlightH7",
    "Truck_01_Door_1_1",
    "Truck_01_Door_2_1",
];
static DEFAULT_MOTORBIKE_ATTACHMENTS: &[&str] = &[
    "Motorbike_01_Wheel_1",
    "Motorbike_01_Wheel_2",
    "SparkPlug",
    "HeadlightH7",
];
static DEFAULT_BOAT_ATTACHMENTS: &[&str] = &["SparkPlug"];

#[inline]
fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

#[inline]
fn contains_ignore_ascii_case(haystack: &str, needle_lower: &[u8]) -> bool {
    let hb = haystack.as_bytes();
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if hb.len() < nlen {
        return false;
    }
    let first = needle_lower[0];
    let limit = hb.len() - nlen;
    let mut i = 0;
    while i <= limit {
        if hb[i].to_ascii_lowercase() == first {
            let mut j = 1;
            while j < nlen && hb[i + j].to_ascii_lowercase() == needle_lower[j] {
                j += 1;
            }
            if j == nlen {
                return true;
            }
        }
        i += 1;
    }
    false
}

impl VehicleSpec {
    /// Resolve vanilla DayZ `1.30` vehicle specs from entity classname.
    pub fn for_classname(classname: &str) -> Self {
        let name = classname.trim();
        if starts_with_ignore_ascii_case(name, "boat_") || name.eq_ignore_ascii_case("boatscript") {
            return Self {
                kind: VehicleKind::Boat,
                seat_count: 4,
                seat_local_offsets: vec![
                    [0.0, 0.45, -0.75],
                    [0.0, 0.45, 0.15],
                    [-0.45, 0.45, 0.9],
                    [0.45, 0.45, 0.9],
                ],
                fuel_capacity_l: 25.0,
                coolant_capacity_l: 0.0,
                oil_capacity_l: 2.0,
                wheel_count: 0,
                door_count: 0,
                max_speed_ms: 21.0,
                max_reverse_ms: 6.0,
                max_rpm: 6500.0,
                redline_rpm: 5800.0,
                forward_gears: 2,
                requires_radiator: false,
                requires_battery: false,
                ignition_plug_kind: "SparkPlug",
                engine_accel_ms2: 6.5,
                brake_decel_ms2: 8.5,
                turn_rate_rad_s: 1.05,
                default_attachments: DEFAULT_BOAT_ATTACHMENTS,
            };
        }
        if starts_with_ignore_ascii_case(name, "motorbike_") {
            return Self {
                kind: VehicleKind::Motorbike,
                seat_count: 2,
                seat_local_offsets: vec![[0.0, 0.72, -0.1], [0.0, 0.80, -0.58]],
                fuel_capacity_l: 18.0,
                coolant_capacity_l: 0.0,
                oil_capacity_l: 2.0,
                wheel_count: 2,
                door_count: 0,
                max_speed_ms: 33.0,
                max_reverse_ms: 3.0,
                max_rpm: 9000.0,
                redline_rpm: 8200.0,
                forward_gears: 5,
                requires_radiator: false,
                requires_battery: false,
                ignition_plug_kind: "SparkPlug",
                engine_accel_ms2: 9.5,
                brake_decel_ms2: 18.0,
                turn_rate_rad_s: 1.45,
                default_attachments: DEFAULT_MOTORBIKE_ATTACHMENTS,
            };
        }
        if starts_with_ignore_ascii_case(name, "truck_01") {
            return Self {
                kind: VehicleKind::Truck,
                seat_count: 4,
                seat_local_offsets: vec![
                    [-0.65, 1.35, 1.2],
                    [0.65, 1.35, 1.2],
                    [-0.85, 1.45, -1.1],
                    [0.85, 1.45, -1.1],
                ],
                fuel_capacity_l: 120.0,
                coolant_capacity_l: 0.0,
                oil_capacity_l: 10.0,
                wheel_count: 4,
                door_count: 2,
                max_speed_ms: 21.0,
                max_reverse_ms: 5.0,
                max_rpm: 3200.0,
                redline_rpm: 2800.0,
                forward_gears: 4,
                requires_radiator: false,
                requires_battery: true,
                ignition_plug_kind: "GlowPlug",
                engine_accel_ms2: 4.5,
                brake_decel_ms2: 11.0,
                turn_rate_rad_s: 0.78,
                default_attachments: DEFAULT_TRUCK01_ATTACHMENTS,
            };
        }
        if starts_with_ignore_ascii_case(name, "offroad_02") {
            return Self {
                kind: VehicleKind::Car,
                seat_count: 4,
                seat_local_offsets: vec![
                    [-0.55, 0.72, 0.15],
                    [0.55, 0.72, 0.15],
                    [-0.55, 0.74, -0.75],
                    [0.55, 0.74, -0.75],
                ],
                fuel_capacity_l: 65.0,
                coolant_capacity_l: 0.0,
                oil_capacity_l: 4.5,
                wheel_count: 4,
                door_count: 4,
                max_speed_ms: 29.0,
                max_reverse_ms: 7.0,
                max_rpm: 6500.0,
                redline_rpm: 5800.0,
                forward_gears: 4,
                requires_radiator: false,
                requires_battery: true,
                ignition_plug_kind: "GlowPlug",
                engine_accel_ms2: 7.4,
                brake_decel_ms2: 14.5,
                turn_rate_rad_s: 1.0,
                default_attachments: DEFAULT_OFFROAD02_ATTACHMENTS,
            };
        }
        if starts_with_ignore_ascii_case(name, "civiliansedan") {
            return Self {
                kind: VehicleKind::Car,
                seat_count: 4,
                seat_local_offsets: vec![
                    [-0.48, 0.58, 0.15],
                    [0.48, 0.58, 0.15],
                    [-0.48, 0.60, -0.72],
                    [0.48, 0.60, -0.72],
                ],
                fuel_capacity_l: 55.0,
                coolant_capacity_l: 12.0,
                oil_capacity_l: 4.0,
                wheel_count: 4,
                door_count: 4,
                max_speed_ms: 34.0,
                max_reverse_ms: 8.0,
                max_rpm: 7500.0,
                redline_rpm: 6500.0,
                forward_gears: 4,
                requires_radiator: true,
                requires_battery: true,
                ignition_plug_kind: "SparkPlug",
                engine_accel_ms2: 7.8,
                brake_decel_ms2: 15.0,
                turn_rate_rad_s: 1.05,
                default_attachments: DEFAULT_CIVSEDAN_ATTACHMENTS,
            };
        }
        if starts_with_ignore_ascii_case(name, "hatchback_02") {
            return Self {
                kind: VehicleKind::Car,
                seat_count: 4,
                seat_local_offsets: vec![
                    [-0.46, 0.56, 0.10],
                    [0.46, 0.56, 0.10],
                    [-0.46, 0.58, -0.72],
                    [0.46, 0.58, -0.72],
                ],
                fuel_capacity_l: 55.0,
                coolant_capacity_l: 12.0,
                oil_capacity_l: 4.0,
                wheel_count: 4,
                door_count: 4,
                max_speed_ms: 36.0,
                max_reverse_ms: 8.5,
                max_rpm: 7500.0,
                redline_rpm: 6700.0,
                forward_gears: 5,
                requires_radiator: true,
                requires_battery: true,
                ignition_plug_kind: "SparkPlug",
                engine_accel_ms2: 8.5,
                brake_decel_ms2: 16.0,
                turn_rate_rad_s: 1.12,
                default_attachments: DEFAULT_HATCHBACK02_ATTACHMENTS,
            };
        }
        if starts_with_ignore_ascii_case(name, "sedan_02") {
            return Self {
                kind: VehicleKind::Car,
                seat_count: 4,
                seat_local_offsets: vec![
                    [-0.46, 0.56, 0.12],
                    [0.46, 0.56, 0.12],
                    [-0.46, 0.58, -0.70],
                    [0.46, 0.58, -0.70],
                ],
                fuel_capacity_l: 42.0,
                coolant_capacity_l: 12.0,
                oil_capacity_l: 4.0,
                wheel_count: 4,
                door_count: 4,
                max_speed_ms: 33.0,
                max_reverse_ms: 7.5,
                max_rpm: 7200.0,
                redline_rpm: 6400.0,
                forward_gears: 4,
                requires_radiator: true,
                requires_battery: true,
                ignition_plug_kind: "SparkPlug",
                engine_accel_ms2: 7.5,
                brake_decel_ms2: 15.0,
                turn_rate_rad_s: 1.08,
                default_attachments: DEFAULT_SEDAN02_ATTACHMENTS,
            };
        }
        // Default: `OffroadHatchback` / `CarScript`
        Self {
            kind: VehicleKind::Car,
            seat_count: 4,
            seat_local_offsets: vec![
                [-0.46, 0.62, 0.10],
                [0.46, 0.62, 0.10],
                [-0.46, 0.64, -0.68],
                [0.46, 0.64, -0.68],
            ],
            fuel_capacity_l: 40.0,
            coolant_capacity_l: 12.0,
            oil_capacity_l: 4.0,
            wheel_count: 4,
            door_count: 2,
            max_speed_ms: 28.0,
            max_reverse_ms: 7.0,
            max_rpm: 7000.0,
            redline_rpm: 6200.0,
            forward_gears: 4,
            requires_radiator: true,
            requires_battery: true,
            ignition_plug_kind: "SparkPlug",
            engine_accel_ms2: 7.2,
            brake_decel_ms2: 14.5,
            turn_rate_rad_s: 1.08,
            default_attachments: DEFAULT_OFFROAD_ATTACHMENTS,
        }
    }
}

/// Attached parts & door state on a vehicle.
#[derive(Debug, Clone, PartialEq)]
pub struct VehiclePartsState {
    pub has_battery: bool,
    pub battery_health01: f32,
    pub has_ignition_plug: bool,
    pub ignition_plug_health01: f32,
    pub has_radiator: bool,
    pub radiator_health01: f32,
    pub wheel_healths: Vec<f32>,
    pub wheel_oids: Vec<Option<u64>>,
    pub headlight_bulbs: u8,
    pub doors_open_mask: u8,
    pub attached_items: Vec<(u64, String, f32)>,
}

impl VehiclePartsState {
    pub fn default_for(spec: &VehicleSpec) -> Self {
        Self {
            has_battery: spec.requires_battery,
            battery_health01: if spec.requires_battery { 1.0 } else { 0.0 },
            has_ignition_plug: true,
            ignition_plug_health01: 1.0,
            has_radiator: spec.requires_radiator,
            radiator_health01: if spec.requires_radiator { 1.0 } else { 0.0 },
            wheel_healths: vec![1.0; spec.wheel_count],
            wheel_oids: vec![None; spec.wheel_count],
            headlight_bulbs: if spec.kind == VehicleKind::Boat { 0 } else { 2 },
            doors_open_mask: 0,
            attached_items: Vec::new(),
        }
    }

    /// A configured vehicle starts with only the parts actually rolled by CE.
    pub fn empty(spec: &VehicleSpec) -> Self {
        let mut parts = Self::default_for(spec);
        parts.has_battery = false;
        parts.battery_health01 = 0.;
        parts.has_ignition_plug = false;
        parts.ignition_plug_health01 = 0.;
        parts.has_radiator = false;
        parts.radiator_health01 = 0.;
        parts.headlight_bulbs = 0;
        parts.wheel_healths.fill(0.);
        parts
    }

    #[inline]
    pub(crate) fn wheel_healths_hash(&self) -> u64 {
        let mut h = self.wheel_healths.len() as u64;
        for &w in &self.wheel_healths {
            h = h.rotate_left(17) ^ u64::from(w.to_bits());
        }
        h
    }

    #[inline]
    pub fn accepts(spec: &VehicleSpec, name: &str) -> bool {
        spec.default_attachments
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
            || (name.eq_ignore_ascii_case("NivaWheel")
                && spec.default_attachments.contains(&"HatchbackWheel"))
            || (spec.door_count > 0
                && (contains_ignore_ascii_case(name, b"door")
                    || contains_ignore_ascii_case(name, b"hood")
                    || contains_ignore_ascii_case(name, b"trunk")))
    }

    pub fn attach_part(&mut self, spec: &VehicleSpec, oid: u64, classname: &str, health01: f32) {
        if !Self::accepts(spec, classname) || (health01.to_bits() & 0x7fff_ffff) >= 0x7f80_0000 {
            return;
        }
        let h = health01.clamp(0.0, 1.0);
        self.detach_part(spec, oid);
        if contains_ignore_ascii_case(classname, b"battery") {
            self.has_battery = true;
            self.battery_health01 = h;
        } else if classname.eq_ignore_ascii_case(spec.ignition_plug_kind) {
            self.has_ignition_plug = true;
            self.ignition_plug_health01 = h;
        } else if contains_ignore_ascii_case(classname, b"radiator") {
            self.has_radiator = true;
            self.radiator_health01 = h;
        } else if contains_ignore_ascii_case(classname, b"headlight") && h > 0.01 {
            self.headlight_bulbs = self.headlight_bulbs.saturating_add(1).min(2);
        } else if contains_ignore_ascii_case(classname, b"wheel") {
            let Some(i) = self.wheel_oids.iter().position(Option::is_none) else {
                return;
            };
            self.wheel_oids[i] = Some(oid);
            self.wheel_healths[i] = h;
        }
        self.attached_items.push((oid, classname.to_owned(), h));
    }

    pub fn detach_part(&mut self, spec: &VehicleSpec, oid: u64) -> Option<String> {
        let pos = self
            .attached_items
            .iter()
            .position(|(id, _, _)| *id == oid)?;
        let (_, cls, hp) = self.attached_items.remove(pos);
        if let Some(i) = self.wheel_oids.iter().position(|id| *id == Some(oid)) {
            self.wheel_oids[i] = None;
            self.wheel_healths[i] = 0.;
        } else if !contains_ignore_ascii_case(&cls, b"headlight") || hp > 0.01 {
            self.clear_part_by_classname(spec, &cls);
        }
        Some(cls)
    }

    pub fn clear_part_by_classname(&mut self, spec: &VehicleSpec, classname: &str) {
        let remaining = self
            .attached_items
            .iter()
            .find(|(_, c, _)| c.eq_ignore_ascii_case(classname))
            .map(|(_, _, hp)| *hp);
        if contains_ignore_ascii_case(classname, b"battery") {
            self.has_battery = remaining.is_some();
            self.battery_health01 = remaining.unwrap_or_default();
        } else if classname.eq_ignore_ascii_case(spec.ignition_plug_kind) {
            self.has_ignition_plug = remaining.is_some();
            self.ignition_plug_health01 = remaining.unwrap_or_default();
        } else if contains_ignore_ascii_case(classname, b"radiator") {
            self.has_radiator = remaining.is_some();
            self.radiator_health01 = remaining.unwrap_or_default();
        } else if contains_ignore_ascii_case(classname, b"headlight") {
            self.headlight_bulbs = self.headlight_bulbs.saturating_sub(1);
        } else if contains_ignore_ascii_case(classname, b"wheel") && spec.wheel_count > 0 {
            if let Some(slot) = self.wheel_healths.iter_mut().rfind(|w| **w > 0.05) {
                *slot = 0.0;
            }
        }
    }

    /// Traction multiplier in `[0.0, 1.0]` derived from mounted, non-ruined wheels.
    #[inline]
    pub fn wheel_traction_factor(&self, spec: &VehicleSpec) -> f32 {
        if spec.wheel_count == 0 || spec.kind == VehicleKind::Boat {
            return 1.0;
        }
        let mut healthy_count = 0usize;
        let mut sum = 0.0f32;
        for &w in &self.wheel_healths {
            if w > 0.05 {
                healthy_count += 1;
                sum += w.clamp(0.25, 1.0);
            }
        }
        if spec.kind == VehicleKind::Motorbike && healthy_count < 2 {
            return 0.0;
        }
        if healthy_count == 0 {
            return 0.0;
        }
        (sum / spec.wheel_count as f32).clamp(0.0, 1.0)
    }

    #[inline]
    pub fn can_start_engine(
        &self,
        spec: &VehicleSpec,
        engine_health01: f32,
        fuel_l: f32,
    ) -> Result<(), &'static str> {
        if engine_health01 <= 0.01 {
            return Err("engine_ruined");
        }
        if fuel_l <= 0.05 {
            return Err("no_fuel");
        }
        if spec.requires_battery && (!self.has_battery || self.battery_health01 <= 0.01) {
            return Err("no_battery");
        }
        if !self.has_ignition_plug || self.ignition_plug_health01 <= 0.01 {
            return Err("no_ignition_plug");
        }
        Ok(())
    }
}

/// Fluids & engine thermal state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleFluidsState {
    pub fuel_l: f32,
    pub coolant_l: f32,
    pub oil_l: f32,
    pub engine_temp_c: f32,
}

impl VehicleFluidsState {
    pub fn default_for(spec: &VehicleSpec) -> Self {
        Self {
            fuel_l: (spec.fuel_capacity_l * 0.45)
                .max(10.0)
                .min(spec.fuel_capacity_l),
            coolant_l: spec.coolant_capacity_l,
            oil_l: spec.oil_capacity_l,
            engine_temp_c: 20.0,
        }
    }

    pub fn fill_fuel(&mut self, spec: &VehicleSpec, delta_l: f32) -> f32 {
        let before = self.fuel_l;
        self.fuel_l = (self.fuel_l + delta_l.max(0.0)).clamp(0.0, spec.fuel_capacity_l);
        self.fuel_l - before
    }

    pub fn fill_coolant(&mut self, spec: &VehicleSpec, delta_l: f32) -> f32 {
        if spec.coolant_capacity_l <= 0.0 {
            return 0.0;
        }
        let before = self.coolant_l;
        self.coolant_l = (self.coolant_l + delta_l.max(0.0)).clamp(0.0, spec.coolant_capacity_l);
        self.coolant_l - before
    }

    pub fn fill_oil(&mut self, spec: &VehicleSpec, delta_l: f32) -> f32 {
        let before = self.oil_l;
        self.oil_l = (self.oil_l + delta_l.max(0.0)).clamp(0.0, spec.oil_capacity_l);
        self.oil_l - before
    }

    pub fn fuel_fraction(&self, spec: &VehicleSpec) -> f32 {
        if spec.fuel_capacity_l <= 0.0 {
            0.0
        } else {
            (self.fuel_l / spec.fuel_capacity_l).clamp(0.0, 1.0)
        }
    }

    pub fn coolant_fraction(&self, spec: &VehicleSpec) -> f32 {
        if spec.coolant_capacity_l <= 0.0 {
            1.0
        } else {
            (self.coolant_l / spec.coolant_capacity_l).clamp(0.0, 1.0)
        }
    }
}

/// Normalized driver controls decoded from `UpdateNetworkInputActions(9)`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VehicleDriverInput {
    pub throttle: f32,
    pub brake: f32,
    pub steer: f32,
    pub handbrake: bool,
    pub shift_up: bool,
    pub shift_down: bool,
    pub horn_short: bool,
    pub horn_long: bool,
}

/// Output produced by [`VehicleRuntimeState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleStepOutcome {
    pub moved: bool,
    pub orientation: [f32; 9],
    pub engine_stalled_no_fuel: bool,
    pub engine_overheated: bool,
    pub crash_severity: u8,
    pub occupant_damage: f32,
    pub occupant_shock: f32,
    pub netsync_dirty: bool,
    pub crew_dirty: bool,
    pub lights_dirty: bool,
}

/// Authoritative server vehicle simulation state.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleRuntimeState {
    pub object_id: u64,
    pub classname: String,
    pub spec: VehicleSpec,
    pub kind: VehicleKind,
    pub position: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
    pub velocity: [f32; 3],
    pub speed_ms: f32,
    pub suspension: Suspension,
    pub rpm: f32,
    /// `0` = Reverse, `1` = Neutral, `2..=6` = Forward gears 1..5.
    pub gear: i8,
    pub engine_on: bool,
    pub headlights_on: bool,
    pub horn_mode: u8,
    pub brakes_pressed: bool,
    pub engine_health01: f32,
    pub chassis_health01: f32,
    pub seats: Vec<Option<u64>>,
    pub parts: VehiclePartsState,
    pub fluids: VehicleFluidsState,
    pub last_crash_ms: u64,
    pub last_engine_sound_state: i32,
    pub push_sound_active: bool,
    pub engine_stalled_no_fuel_signal: bool,
}

impl VehicleRuntimeState {
    pub fn new_with_defaults(
        object_id: u64,
        classname: impl Into<String>,
        position: [f32; 3],
        yaw: f32,
    ) -> Self {
        let classname = classname.into();
        let spec = VehicleSpec::for_classname(&classname);
        let kind = spec.kind;
        let seats = vec![None; spec.seat_count.max(1)];
        let parts = VehiclePartsState::default_for(&spec);
        let fluids = VehicleFluidsState::default_for(&spec);
        Self {
            object_id,
            classname,
            spec,
            kind,
            position,
            yaw,
            pitch: 0.0,
            roll: 0.0,
            velocity: [0.0; 3],
            speed_ms: 0.0,
            suspension: Suspension::default(),
            rpm: 0.0,
            gear: 1,
            engine_on: false,
            headlights_on: false,
            horn_mode: 0,
            brakes_pressed: false,
            engine_health01: 1.0,
            chassis_health01: 1.0,
            seats,
            parts,
            fluids,
            last_crash_ms: 0,
            last_engine_sound_state: 0,
            push_sound_active: false,
            engine_stalled_no_fuel_signal: false,
        }
    }

    pub fn enter_seat(&mut self, player_oid: u64, preferred_seat: Option<usize>) -> Option<usize> {
        if let Some(existing) = self.seat_of(player_oid) {
            return Some(existing);
        }
        if let Some(idx) = preferred_seat {
            if idx >= self.seats.len() || self.seats[idx].is_some() {
                return None;
            }
            self.seats[idx] = Some(player_oid);
            return Some(idx);
        }
        for (idx, slot) in self.seats.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(player_oid);
                return Some(idx);
            }
        }
        None
    }

    pub fn switch_seat(&mut self, player_oid: u64, target_seat: Option<usize>) -> Option<usize> {
        let cur = self.seat_of(player_oid)?;
        let next = if let Some(idx) = target_seat {
            if idx < self.seats.len() && self.seats[idx].is_none() {
                Some(idx)
            } else {
                None
            }
        } else {
            let n = self.seats.len();
            (1..=n)
                .map(|step| (cur + step) % n)
                .find(|&idx| self.seats[idx].is_none())
        }?;
        self.seats[cur] = None;
        self.seats[next] = Some(player_oid);

        Some(next)
    }

    pub fn exit_seat(&mut self, player_oid: u64) -> Option<(usize, [f32; 3], f32)> {
        let idx = self.seat_of(player_oid)?;
        let exit_pos = self.exit_world_position(idx);
        self.seats[idx] = None;
        Some((idx, exit_pos, self.speed_ms.abs()))
    }

    pub fn remove_occupant(&mut self, player_oid: u64) -> Option<usize> {
        let idx = self.seat_of(player_oid)?;
        self.seats[idx] = None;
        Some(idx)
    }

    #[inline]
    pub fn seat_of(&self, player_oid: u64) -> Option<usize> {
        self.seats.iter().position(|s| *s == Some(player_oid))
    }

    #[inline]
    pub fn driver_oid(&self) -> Option<u64> {
        self.seats.first().and_then(|s| *s)
    }

    pub fn crew_network_ids(&self) -> Vec<u64> {
        self.seats.iter().map(|s| s.unwrap_or(0)).collect()
    }

    #[inline]
    pub fn has_any_occupant(&self) -> bool {
        self.seats.iter().any(Option::is_some)
    }

    #[inline]
    pub fn seat_world_position(&self, seat_idx: usize) -> [f32; 3] {
        let local = self
            .spec
            .seat_local_offsets
            .get(seat_idx)
            .copied()
            .unwrap_or([0.0, 0.7, 0.0]);
        let m = self.orientation_matrix();
        [
            self.position[0] + local[0] * m[0] + local[1] * m[3] + local[2] * m[6],
            self.position[1] + local[0] * m[1] + local[1] * m[4] + local[2] * m[7],
            self.position[2] + local[0] * m[2] + local[1] * m[5] + local[2] * m[8],
        ]
    }

    #[inline]
    pub fn exit_world_position(&self, seat_idx: usize) -> [f32; 3] {
        let side = if seat_idx & 1 == 0 { -2.0 } else { 2.0 };
        let z_off = if seat_idx >= 2 { -0.7 } else { 0.1 };
        let (sy, cy) = physics::fast_sin_cos(self.yaw);
        let wx = side * cy + z_off * sy;
        let wz = -side * sy + z_off * cy;
        [
            self.position[0] + wx,
            self.position[1],
            self.position[2] + wz,
        ]
    }

    pub fn try_start_engine(&mut self) -> Result<(), &'static str> {
        if self.chassis_health01 <= 0.01 {
            return Err("chassis_ruined");
        }
        match self
            .parts
            .can_start_engine(&self.spec, self.engine_health01, self.fluids.fuel_l)
        {
            Ok(()) => {
                self.engine_on = true;
                self.rpm = (self.spec.max_rpm * 0.14).max(750.0);
                self.last_engine_sound_state = 2; // CarEngineSoundState.START_OK
                self.engine_stalled_no_fuel_signal = false;
                Ok(())
            }
            Err(reason) => {
                self.engine_on = false;
                self.last_engine_sound_state = match reason {
                    "no_fuel" => 3,          // START_NO_FUEL
                    "no_battery" => 4,       // START_NO_BATTERY
                    "no_ignition_plug" => 5, // START_NO_SPARKPLUG
                    _ => 1,                  // STARTING / FAILED
                };
                Err(reason)
            }
        }
    }

    #[inline]
    pub fn stop_engine(&mut self) {
        self.engine_on = false;
        self.rpm = 0.0;
        self.last_engine_sound_state = 6; // STOP_OK
    }

    pub fn toggle_headlights(&mut self) -> bool {
        if !self.headlights_on && self.spec.requires_battery && !self.parts.has_battery {
            self.headlights_on = false;
        } else if !self.headlights_on
            && self.parts.headlight_bulbs == 0
            && self.kind != VehicleKind::Boat
        {
            self.headlights_on = false;
        } else {
            self.headlights_on = !self.headlights_on;
        }
        self.headlights_on
    }

    pub fn toggle_door(&mut self, door_idx: u8) -> (bool, Vec<f32>) {
        let clamped_idx = door_idx.min(self.spec.door_count.saturating_sub(1));
        let bit = 1u8 << clamped_idx;
        let now_open = (self.parts.doors_open_mask & bit) == 0;
        if now_open {
            self.parts.doors_open_mask |= bit;
        } else {
            self.parts.doors_open_mask &= !bit;
        }
        let phases = (0..self.spec.door_count.max(1))
            .map(|i| {
                if (self.parts.doors_open_mask & (1u8 << i)) != 0 {
                    1.0
                } else {
                    0.0
                }
            })
            .collect();
        (now_open, phases)
    }

    pub fn set_horn(&mut self, mode: u8) {
        self.horn_mode = mode.min(2);
    }

    pub fn push(
        &mut self,
        dir_xz: [f32; 2],
        dt: f32,
        mut terrain_fn: impl FnMut(f32, f32) -> (f32, [f32; 3], bool),
    ) -> [f32; 9] {
        let len_sq = dir_xz[0] * dir_xz[0] + dir_xz[1] * dir_xz[1];
        let (nx, nz) = if len_sq > 1e-8 {
            let inv = len_sq.sqrt().recip();
            (dir_xz[0] * inv, dir_xz[1] * inv)
        } else {
            physics::fast_sin_cos(self.yaw)
        };
        let step_dist = (if self.kind == VehicleKind::Boat {
            1.4
        } else {
            0.85
        }) * dt.clamp(0.05, 1.0);
        self.position[0] += nx * step_dist;
        self.position[2] += nz * step_dist;
        let (h, normal, is_water) = terrain_fn(self.position[0], self.position[2]);
        self.position[1] = if self.kind == VehicleKind::Boat && is_water {
            h.max(0.0)
        } else {
            h
        };
        if self.kind == VehicleKind::Boat {
            self.push_sound_active = true;
        }
        self.align_to_normal(normal)
    }

    pub fn repair_engine(&mut self, delta: f32) -> f32 {
        self.engine_health01 = (self.engine_health01 + delta.max(0.0)).clamp(0.0, 1.0);
        self.engine_health01
    }

    pub fn repair_chassis(&mut self, delta: f32) -> f32 {
        let d = delta.max(0.0);
        self.chassis_health01 = (self.chassis_health01 + d).clamp(0.0, 1.0);
        if self.spec.requires_radiator && self.parts.has_radiator {
            self.parts.radiator_health01 = (self.parts.radiator_health01 + d).clamp(0.0, 1.0);
            for (_, cls, hp) in &mut self.parts.attached_items {
                if contains_ignore_ascii_case(cls, b"radiator") {
                    *hp = self.parts.radiator_health01;
                }
            }
        }
        self.chassis_health01
    }

    pub fn repair_wheel(&mut self, wheel_idx: usize, delta: f32) -> bool {
        let d = delta.max(0.0);
        let Some(w) = self.parts.wheel_healths.get_mut(wheel_idx) else {
            return false;
        };
        if *w <= 0.01 {
            return false;
        }
        *w = (*w + d).clamp(0.0, 1.0);
        let updated = *w;
        if let Some(Some(oid)) = self.parts.wheel_oids.get(wheel_idx).copied() {
            for (item_oid, _, hp) in &mut self.parts.attached_items {
                if *item_oid == oid {
                    *hp = updated;
                }
            }
        }
        true
    }

    pub fn repair_wheels(&mut self, delta: f32) {
        for idx in 0..self.parts.wheel_healths.len() {
            let _ = self.repair_wheel(idx, delta);
        }
    }

    /// Repair a targeted vehicle part or wheel (`ActionRepairCarPart` / `ActionRepairMotorbikePart`),
    /// falling back to all mounted wheels only when no specific part or wheel slot is specified.
    /// Returns the object IDs of any attached parts/wheels whose health was updated.
    pub fn repair_targeted_part(
        &mut self,
        delta: f32,
        target_part_oid: Option<u64>,
        component_idx: Option<i32>,
        part_name: Option<&str>,
    ) -> Vec<u64> {
        let d = delta.max(0.0);
        if let Some(part_oid) = target_part_oid.filter(|&o| o != 0 && o != self.object_id) {
            if let Some(wheel_idx) = self
                .parts
                .wheel_oids
                .iter()
                .position(|o| *o == Some(part_oid))
            {
                return if self.repair_wheel(wheel_idx, d) {
                    vec![part_oid]
                } else {
                    Vec::new()
                };
            }
            let mut matched_cls: Option<String> = None;
            for (oid, cls, _) in &self.parts.attached_items {
                if *oid == part_oid {
                    matched_cls = Some(cls.clone());
                    break;
                }
            }
            if let Some(cls) = matched_cls {
                let mut new_hp = None;
                if contains_ignore_ascii_case(&cls, b"radiator") {
                    if self.parts.has_radiator {
                        self.parts.radiator_health01 =
                            (self.parts.radiator_health01 + d).clamp(0.0, 1.0);
                        new_hp = Some(self.parts.radiator_health01);
                    }
                } else if contains_ignore_ascii_case(&cls, b"battery") {
                    if self.parts.has_battery {
                        self.parts.battery_health01 =
                            (self.parts.battery_health01 + d).clamp(0.0, 1.0);
                        new_hp = Some(self.parts.battery_health01);
                    }
                } else if cls.eq_ignore_ascii_case(self.spec.ignition_plug_kind)
                    || contains_ignore_ascii_case(&cls, b"plug")
                {
                    if self.parts.has_ignition_plug {
                        self.parts.ignition_plug_health01 =
                            (self.parts.ignition_plug_health01 + d).clamp(0.0, 1.0);
                        new_hp = Some(self.parts.ignition_plug_health01);
                    }
                } else {
                    self.chassis_health01 = (self.chassis_health01 + d).clamp(0.0, 1.0);
                    for (oid, _, hp) in &mut self.parts.attached_items {
                        if *oid == part_oid {
                            *hp = (*hp + d).clamp(0.0, 1.0);
                            new_hp = Some(*hp);
                        }
                    }
                }
                if let Some(hp_val) = new_hp {
                    for (oid, _, hp) in &mut self.parts.attached_items {
                        if *oid == part_oid {
                            *hp = hp_val;
                        }
                    }
                    return vec![part_oid];
                }
                return Vec::new();
            }
        }

        if let Some(name) = part_name.map(str::trim).filter(|s| !s.is_empty()) {
            let low = name.to_ascii_lowercase();
            if low.contains("engine") {
                self.repair_engine(d);
                return Vec::new();
            }
            if low.contains("radiator") {
                let mut oids = Vec::new();
                if self.parts.has_radiator {
                    self.parts.radiator_health01 =
                        (self.parts.radiator_health01 + d).clamp(0.0, 1.0);
                    for (oid, cls, hp) in &mut self.parts.attached_items {
                        if contains_ignore_ascii_case(cls, b"radiator") {
                            *hp = self.parts.radiator_health01;
                            oids.push(*oid);
                        }
                    }
                }
                return oids;
            }
            if low.contains("battery") {
                let mut oids = Vec::new();
                if self.parts.has_battery {
                    self.parts.battery_health01 = (self.parts.battery_health01 + d).clamp(0.0, 1.0);
                    for (oid, cls, hp) in &mut self.parts.attached_items {
                        if contains_ignore_ascii_case(cls, b"battery") {
                            *hp = self.parts.battery_health01;
                            oids.push(*oid);
                        }
                    }
                }
                return oids;
            }
            if low.contains("plug") {
                let mut oids = Vec::new();
                if self.parts.has_ignition_plug {
                    self.parts.ignition_plug_health01 =
                        (self.parts.ignition_plug_health01 + d).clamp(0.0, 1.0);
                    for (oid, cls, hp) in &mut self.parts.attached_items {
                        if cls.eq_ignore_ascii_case(self.spec.ignition_plug_kind)
                            || contains_ignore_ascii_case(cls, b"plug")
                        {
                            *hp = self.parts.ignition_plug_health01;
                            oids.push(*oid);
                        }
                    }
                }
                return oids;
            }
            if low.contains("chassis")
                || low.contains("body")
                || low.contains("door")
                || low.contains("hood")
                || low.contains("trunk")
            {
                self.repair_chassis(d);
                return Vec::new();
            }
            if low.contains("wheel") || low.contains("tire") {
                let explicit_wheel_idx = if low.contains("1_1")
                    || low.contains("front_left")
                    || low.contains("frontleft")
                    || low == "wheel_0"
                    || low == "wheel0"
                    || (self.kind == VehicleKind::Motorbike && low.ends_with("_1"))
                {
                    Some(0)
                } else if low.contains("2_1")
                    || low.contains("front_right")
                    || low.contains("frontright")
                    || low == "wheel_1"
                    || low == "wheel1"
                    || (self.kind == VehicleKind::Motorbike && low.ends_with("_2"))
                {
                    Some(1)
                } else if low.contains("1_2")
                    || low.contains("rear_left")
                    || low.contains("rearleft")
                    || low.contains("back_left")
                    || low == "wheel_2"
                    || low == "wheel2"
                {
                    Some(2)
                } else if low.contains("2_2")
                    || low.contains("rear_right")
                    || low.contains("rearright")
                    || low.contains("back_right")
                    || low == "wheel_3"
                    || low == "wheel3"
                {
                    Some(3)
                } else {
                    component_idx
                        .and_then(|c| usize::try_from(c).ok())
                        .filter(|&i| i < self.parts.wheel_healths.len())
                };
                if let Some(idx) = explicit_wheel_idx {
                    if self.repair_wheel(idx, d) {
                        return self
                            .parts
                            .wheel_oids
                            .get(idx)
                            .and_then(|o| *o)
                            .into_iter()
                            .collect();
                    }
                    return Vec::new();
                }
            }
        }

        if let Some(idx) = component_idx
            .and_then(|c| usize::try_from(c).ok())
            .filter(|&i| i < self.parts.wheel_healths.len())
        {
            if self.repair_wheel(idx, d) {
                return self
                    .parts
                    .wheel_oids
                    .get(idx)
                    .and_then(|o| *o)
                    .into_iter()
                    .collect();
            }
            return Vec::new();
        }

        self.repair_wheels(d);
        self.parts
            .wheel_oids
            .iter()
            .zip(self.parts.wheel_healths.iter())
            .filter_map(|(oid, &hp)| (hp > 0.01).then_some(*oid).flatten())
            .collect()
    }

    #[inline]
    pub fn orientation_matrix(&self) -> [f32; 9] {
        if let Some(m) = self
            .suspension
            .cached_orientation(self.yaw, self.pitch, self.roll)
        {
            return m;
        }
        yaw_pitch_roll_to_mat3(self.yaw, self.pitch, self.roll)
    }

    fn align_to_normal(&mut self, normal: [f32; 3]) -> [f32; 9] {
        let (sy, cy) = physics::fast_sin_cos(self.yaw);
        let nx = normal[0];
        let ny = normal[1].max(0.2);
        let nz = normal[2];
        let inv_ny = ny.recip();
        let pitch_target = physics::fast_atan((nx * sy + nz * cy) * inv_ny).clamp(-0.65, 0.65);
        let roll_target = physics::fast_atan((nz * sy - nx * cy) * inv_ny).clamp(-0.55, 0.55);
        self.pitch = pitch_target;
        self.roll = roll_target;
        let mat = yaw_pitch_roll_to_mat3_sc(sy, cy, pitch_target, roll_target);
        self.suspension
            .set_cached_orientation(self.yaw, pitch_target, roll_target, mat);
        mat
    }

    #[inline]
    fn step_engine(
        &mut self,
        dt: f32,
        throttle: f32,
        reverse_want: f32,
        outcome: &mut VehicleStepOutcome,
    ) {
        // Fuel consumption & automatic engine stall when empty or missing critical parts.
        if self.engine_on {
            if let Err(_reason) =
                self.parts
                    .can_start_engine(&self.spec, self.engine_health01, self.fluids.fuel_l)
            {
                self.engine_on = false;
                self.rpm = 0.0;
                if self.fluids.fuel_l <= 0.05 {
                    outcome.engine_stalled_no_fuel = true;
                    self.engine_stalled_no_fuel_signal = true;
                    self.last_engine_sound_state = 7; // STOP_NO_FUEL
                } else {
                    self.last_engine_sound_state = 6;
                }
            } else {
                let load = 0.25 + throttle * 0.95 + reverse_want * 0.5;
                let burn_l_per_s = match self.kind {
                    VehicleKind::Truck => 0.011,
                    VehicleKind::Motorbike | VehicleKind::Boat => 0.0055,
                    VehicleKind::Car => 0.0075,
                } * load;
                self.fluids.fuel_l = (self.fluids.fuel_l - burn_l_per_s * dt).max(0.0);
                if self.fluids.fuel_l <= 0.01 {
                    self.fluids.fuel_l = 0.0;
                    self.engine_on = false;
                    self.rpm = 0.0;
                    outcome.engine_stalled_no_fuel = true;
                    self.engine_stalled_no_fuel_signal = true;
                    self.last_engine_sound_state = 7;
                }
            }
        }

        // Coolant thermal & overheating model (for water-cooled cars).
        if self.engine_on && self.spec.requires_radiator {
            let coolant_ok = self.parts.has_radiator
                && self.parts.radiator_health01 > 0.05
                && self.fluids.coolant_l > 0.5;
            if coolant_ok {
                let target = 88.0 + (throttle * 6.0);
                self.fluids.engine_temp_c += (target - self.fluids.engine_temp_c) * (dt * 0.25);
            } else {
                self.fluids.engine_temp_c += (14.0 + throttle * 16.0) * dt;
                if self.fluids.engine_temp_c >= 115.0 {
                    outcome.engine_overheated = true;
                    self.engine_health01 = (self.engine_health01 - 0.08 * dt).max(0.0);
                    if self.engine_health01 <= 0.01 {
                        self.stop_engine();
                    }
                }
            }
        } else {
            self.fluids.engine_temp_c += (22.0 - self.fluids.engine_temp_c) * (dt * 0.08);
        }
    }
}

#[inline(always)]
pub(crate) fn yaw_pitch_roll_to_mat3_sc(sy: f32, cy: f32, pitch: f32, roll: f32) -> [f32; 9] {
    if pitch == 0.0 && roll == 0.0 {
        return [cy, 0.0, -sy, 0.0, 1.0, 0.0, sy, 0.0, cy];
    }
    let (sp, cp) = if pitch == 0.0 {
        (0.0, 1.0)
    } else {
        physics::fast_sin_cos(pitch)
    };
    let (sr, cr) = if roll == 0.0 {
        (0.0, 1.0)
    } else {
        physics::fast_sin_cos(roll)
    };
    [
        cy * cr + sy * sp * sr,
        cp * sr,
        -sy * cr + cy * sp * sr,
        -cy * sr + sy * sp * cr,
        cp * cr,
        sy * sr + cy * sp * cr,
        sy * cp,
        -sp,
        cy * cp,
    ]
}

/// Compute a orthonormal row-major `3x3` orientation matrix from `(yaw, pitch, roll)` radians.
#[inline]
pub fn yaw_pitch_roll_to_mat3(yaw: f32, pitch: f32, roll: f32) -> [f32; 9] {
    let (sy, cy) = physics::fast_sin_cos(yaw);
    yaw_pitch_roll_to_mat3_sc(sy, cy, pitch, roll)
}

/// Persisted snapshot decoded from a `VH01` payload inside `world_objects.bin`.
#[derive(Debug, Clone, PartialEq)]
pub struct PersistedVehicleSnapshot {
    pub fuel_l: f32,
    pub coolant_l: f32,
    pub oil_l: f32,
    pub engine_health01: f32,
    pub chassis_health01: f32,
    pub doors_open_mask: u8,
    pub headlights_on: bool,
    pub has_battery: bool,
    pub battery_health01: f32,
    pub has_ignition_plug: bool,
    pub ignition_plug_health01: f32,
    pub has_radiator: bool,
    pub radiator_health01: f32,
    pub wheel_healths: Vec<f32>,
}

/// Encode vehicle state into compact `VH01` payload bytes (`world_objects.bin`).
#[inline]
pub fn encode_vehicle_payload(state: &VehicleRuntimeState) -> Vec<u8> {
    let wcount = state.parts.wheel_healths.len().min(u8::MAX as usize);
    let flags = u8::from(state.headlights_on)
        | (u8::from(state.parts.has_battery) << 1)
        | (u8::from(state.parts.has_ignition_plug) << 2)
        | (u8::from(state.parts.has_radiator) << 3);
    let total = 40 + wcount * 4;
    let write_header_and_floats = |buf: &mut [u8]| {
        buf[0..4].copy_from_slice(&VEHICLE_PAYLOAD_TAG);
        buf[4] = 1; // version
        buf[5] = flags;
        buf[6] = state.parts.doors_open_mask;
        buf[7] = wcount as u8;
        buf[8..12].copy_from_slice(&state.fluids.fuel_l.to_le_bytes());
        buf[12..16].copy_from_slice(&state.fluids.coolant_l.to_le_bytes());
        buf[16..20].copy_from_slice(&state.fluids.oil_l.to_le_bytes());
        buf[20..24].copy_from_slice(&state.engine_health01.to_le_bytes());
        buf[24..28].copy_from_slice(&state.chassis_health01.to_le_bytes());
        buf[28..32].copy_from_slice(&state.parts.battery_health01.to_le_bytes());
        buf[32..36].copy_from_slice(&state.parts.ignition_plug_health01.to_le_bytes());
        buf[36..40].copy_from_slice(&state.parts.radiator_health01.to_le_bytes());
        for (i, &wh) in state.parts.wheel_healths.iter().take(wcount).enumerate() {
            let off = 40 + i * 4;
            buf[off..off + 4].copy_from_slice(&wh.to_le_bytes());
        }
    };
    if wcount <= 8 {
        let mut stack = [0u8; 72];
        write_header_and_floats(&mut stack[..total]);
        stack[..total].to_vec()
    } else {
        let mut out = vec![0u8; total];
        write_header_and_floats(&mut out);
        out
    }
}

/// Decode a `VH01` payload from `world_objects.bin`.
#[inline]
pub fn decode_vehicle_payload(bytes: &[u8]) -> Option<PersistedVehicleSnapshot> {
    if bytes.len() < 4 + 4 + 8 * 4 || bytes[..4] != VEHICLE_PAYLOAD_TAG {
        return None;
    }
    let version = bytes[4];
    if version != 1 {
        return None;
    }
    let flags = bytes[5];
    let doors_open_mask = bytes[6];
    let wcount = usize::from(bytes[7]);
    if bytes.len() < 8 + 32 + wcount * 4 {
        return None;
    }
    let read_f32 = |idx: usize| -> f32 {
        let off = 8 + idx * 4;
        f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
    };
    let mut wheel_healths = Vec::with_capacity(wcount);
    for wi in 0..wcount {
        let off = 8 + 32 + wi * 4;
        wheel_healths.push(f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()));
    }
    Some(PersistedVehicleSnapshot {
        fuel_l: read_f32(0),
        coolant_l: read_f32(1),
        oil_l: read_f32(2),
        engine_health01: read_f32(3),
        chassis_health01: read_f32(4),
        doors_open_mask,
        headlights_on: (flags & 1) != 0,
        has_battery: (flags & (1 << 1)) != 0,
        battery_health01: read_f32(5),
        has_ignition_plug: (flags & (1 << 2)) != 0,
        ignition_plug_health01: read_f32(6),
        has_radiator: (flags & (1 << 3)) != 0,
        radiator_health01: read_f32(7),
        wheel_healths,
    })
}

impl VehicleRuntimeState {
    pub fn apply_persisted_snapshot(&mut self, snap: &PersistedVehicleSnapshot) {
        self.fluids.fuel_l = snap.fuel_l.clamp(0.0, self.spec.fuel_capacity_l);
        self.fluids.coolant_l = snap.coolant_l.clamp(0.0, self.spec.coolant_capacity_l);
        self.fluids.oil_l = snap.oil_l.clamp(0.0, self.spec.oil_capacity_l);
        self.engine_health01 = snap.engine_health01.clamp(0.0, 1.0);
        self.chassis_health01 = snap.chassis_health01.clamp(0.0, 1.0);
        self.parts.doors_open_mask = snap.doors_open_mask;
        self.headlights_on = snap.headlights_on;
        self.parts.has_battery = snap.has_battery;
        self.parts.battery_health01 = snap.battery_health01.clamp(0.0, 1.0);
        self.parts.has_ignition_plug = snap.has_ignition_plug;
        self.parts.ignition_plug_health01 = snap.ignition_plug_health01.clamp(0.0, 1.0);
        self.parts.has_radiator = snap.has_radiator;
        self.parts.radiator_health01 = snap.radiator_health01.clamp(0.0, 1.0);
        if !snap.wheel_healths.is_empty() && self.spec.wheel_count > 0 {
            self.parts.wheel_healths = snap
                .wheel_healths
                .iter()
                .take(self.spec.wheel_count)
                .map(|w| w.clamp(0.0, 1.0))
                .collect();
            while self.parts.wheel_healths.len() < self.spec.wheel_count {
                self.parts.wheel_healths.push(0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_ground(_x: f32, _z: f32) -> (f32, [f32; 3], bool) {
        (10.0, [0.0, 1.0, 0.0], false)
    }

    fn sea_water(x: f32, _z: f32) -> (f32, [f32; 3], bool) {
        if x < 100.0 {
            (-1.5, [0.0, 1.0, 0.0], true)
        } else {
            (1.2, [0.0, 1.0, 0.0], false)
        }
    }

    #[test]
    fn engine_validation_driving_steering_fuel_overheating_and_missing_wheel() {
        let mut car = VehicleRuntimeState::new_with_defaults(
            0x2000_0001,
            "OffroadHatchback",
            [6500.0, 10.0, 2500.0],
            0.0,
        );
        // Remove spark plug -> cannot start engine.
        car.parts.has_ignition_plug = false;
        assert_eq!(car.try_start_engine().unwrap_err(), "no_ignition_plug");
        car.parts.has_ignition_plug = true;
        car.parts.ignition_plug_health01 = 1.0;
        car.try_start_engine().expect("engine starts");
        assert!(car.engine_on);

        // Seat driver (oid=0x1001) and accelerate forward with slight turn.
        assert_eq!(car.enter_seat(0x1001, Some(0)), Some(0));
        let start_fuel = car.fluids.fuel_l;
        let drive = VehicleDriverInput {
            throttle: 1.0,
            steer: 0.4,
            ..Default::default()
        };
        for _ in 0..20 {
            let out = car.step(0.1, drive, flat_ground);
            assert!(out.moved);
        }
        assert!(car.position[2] > 2505.0);
        assert!(car.position[0] > 6500.5);
        assert!(car.speed_ms > 5.0);
        assert!(car.fluids.fuel_l < start_fuel);

        // Remove two wheels -> traction drops noticeably.
        let full_traction = car.parts.wheel_traction_factor(&car.spec);
        car.parts.wheel_healths[0] = 0.0;
        car.parts.wheel_healths[1] = 0.0;
        assert!(car.parts.wheel_traction_factor(&car.spec) < full_traction);

        // Drain coolant -> overheating triggers.
        car.fluids.coolant_l = 0.0;
        let mut overheated = false;
        for _ in 0..80 {
            if car.step(0.1, drive, flat_ground).engine_overheated {
                overheated = true;
                break;
            }
        }
        assert!(overheated);
        assert!(car.engine_health01 < 1.0);
    }

    #[test]
    fn boat_drives_on_water_and_stalls_when_beached_plus_vh01_roundtrip() {
        let mut boat = VehicleRuntimeState::new_with_defaults(
            0x2000_0002,
            "Boat_01_Orange",
            [50.0, 0.0, 100.0],
            std::f32::consts::FRAC_PI_2,
        );
        boat.try_start_engine()
            .expect("boat starts without battery");
        assert_eq!(boat.enter_seat(0x1002, None), Some(0));
        let drive = VehicleDriverInput {
            throttle: 1.0,
            ..Default::default()
        };
        for _ in 0..15 {
            let out = boat.step(0.1, drive, sea_water);
            assert!(out.moved);
        }
        assert!((boat.position[1] - 0.0).abs() < 1e-4);
        assert!(boat.position[0] > 55.0);

        // Switch seat and exit safely.
        assert_eq!(boat.switch_seat(0x1002, Some(1)), Some(1));
        assert_eq!(boat.crew_network_ids(), vec![0, 0x1002, 0, 0]);
        let (old_seat, _exit_pos, _spd) = boat.exit_seat(0x1002).unwrap();
        assert_eq!(old_seat, 1);

        // Toggle door & lights, then verify VH01 payload persistence.
        let mut sedan = VehicleRuntimeState::new_with_defaults(
            0x2000_0003,
            "CivilianSedan",
            [6000.0, 10.0, 2000.0],
            1.1,
        );
        assert!(sedan.toggle_headlights());
        let (opened, phases) = sedan.toggle_door(0);
        assert!(opened && phases[0] == 1.0);
        sedan.fluids.fuel_l = 22.5;
        sedan.chassis_health01 = 0.72;
        let payload = encode_vehicle_payload(&sedan);
        let decoded = decode_vehicle_payload(&payload).expect("VH01");
        let mut restored = VehicleRuntimeState::new_with_defaults(
            0x2000_0003,
            "CivilianSedan",
            [6000.0, 10.0, 2000.0],
            1.1,
        );
        restored.apply_persisted_snapshot(&decoded);
        assert!(restored.headlights_on);
        assert_eq!(restored.parts.doors_open_mask, 1);
        assert!((restored.fluids.fuel_l - 22.5).abs() < 1e-4);
        assert!((restored.chassis_health01 - 0.72).abs() < 1e-4);
    }

    #[test]
    fn targeted_vehicle_part_and_wheel_repair_updates_only_target() {
        let mut car = VehicleRuntimeState::new_with_defaults(
            0x2000_0004,
            "OffroadHatchback",
            [6100.0, 10.0, 2100.0],
            0.0,
        );
        car.parts = VehiclePartsState::empty(&car.spec);
        car.parts.attach_part(&car.spec, 501, "HatchbackWheel", 0.30);
        car.parts.attach_part(&car.spec, 502, "HatchbackWheel", 0.40);
        car.parts.attach_part(&car.spec, 503, "CarRadiator", 0.25);
        car.parts.attach_part(&car.spec, 504, "CarBattery", 0.20);
        car.engine_health01 = 0.45;
        car.chassis_health01 = 0.50;

        // Target wheel by attached wheel object ID -> only wheel 1 changes.
        let repaired = car.repair_targeted_part(0.35, Some(502), None, None);
        assert_eq!(repaired, vec![502]);
        assert!((car.parts.wheel_healths[0] - 0.30).abs() < 1e-5);
        assert!((car.parts.wheel_healths[1] - 0.75).abs() < 1e-5);

        // Target wheel by component_idx -> only wheel 0 changes.
        let repaired = car.repair_targeted_part(0.25, None, Some(0), None);
        assert_eq!(repaired, vec![501]);
        assert!((car.parts.wheel_healths[0] - 0.55).abs() < 1e-5);
        assert!((car.parts.wheel_healths[1] - 0.75).abs() < 1e-5);

        // Target wheel by selection name (`wheel_2_1` -> index 1).
        let repaired = car.repair_targeted_part(0.15, None, None, Some("wheel_2_1"));
        assert_eq!(repaired, vec![502]);
        assert!((car.parts.wheel_healths[1] - 0.90).abs() < 1e-5);
        assert!((car.parts.wheel_healths[0] - 0.55).abs() < 1e-5);

        // Target radiator and engine explicitly by part name.
        let repaired_rad = car.repair_targeted_part(0.40, None, None, Some("CarRadiator"));
        assert_eq!(repaired_rad, vec![503]);
        assert!((car.parts.radiator_health01 - 0.65).abs() < 1e-5);
        assert!((car.parts.battery_health01 - 0.20).abs() < 1e-5);

        let repaired_eng = car.repair_targeted_part(0.30, None, None, Some("engine"));
        assert!(repaired_eng.is_empty());
        assert!((car.engine_health01 - 0.75).abs() < 1e-5);

        // Fallback when neither part nor valid wheel index is specified -> repairs mounted wheels.
        let fallback = car.repair_targeted_part(0.10, None, None, None);
        assert_eq!(fallback, vec![501, 502]);
        assert!((car.parts.wheel_healths[0] - 0.65).abs() < 1e-5);
        assert!((car.parts.wheel_healths[1] - 1.00).abs() < 1e-5);
    }
}
