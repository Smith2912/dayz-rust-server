//! Server dynamics. Units are metres, seconds and radians. The vehicle origin
//! is the ground projection of the sprung body at rest, or the waterline.
use super::{
    VehicleDriverInput, VehicleKind, VehicleRuntimeState, VehicleStepOutcome,
    yaw_pitch_roll_to_mat3, yaw_pitch_roll_to_mat3_sc,
};

#[inline(always)]
fn is_pos_finite(v: f32) -> bool {
    v.to_bits().wrapping_sub(1) < 0x7f7f_ffff
}

#[inline(always)]
fn sanitize_unit_signed(x: f32) -> f32 {
    if (x.to_bits() & 0x7fff_ffff) < 0x7f80_0000 {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline(always)]
fn sanitize_unit_pos(x: f32) -> f32 {
    const ONE_BITS: u32 = 1.0f32.to_bits();
    let b = x.to_bits();
    f32::from_bits(if b < 0x7f80_0000 { b.min(ONE_BITS) } else { 0 })
}

#[inline(always)]
fn fast_ceil_u32(x: f32) -> u32 {
    let i = x as u32;
    i + u32::from(x > i as f32)
}

#[cold]
#[inline(never)]
fn fast_sin_cos_fallback(x: f32) -> (f32, f32) {
    x.sin_cos()
}

/// Cross-platform deterministic sub-1-ULP `sin_cos` (`<= 1.19e-7` error on `[-1024, 1024]`)
/// eliminating glibc/MSVC `sincosf@PLT` calls and caller-saved XMM register spills.
#[inline(always)]
pub(crate) fn fast_sin_cos(x: f32) -> (f32, f32) {
    if x == 0.0 {
        return (0.0, 1.0);
    }
    // Range check via integer bit pattern (`|x| <= 1024.0`, automatically rejects NaN/Inf).
    if (x.to_bits() & 0x7fff_ffff) > 1024.0f32.to_bits() {
        return fast_sin_cos_fallback(x);
    }
    let kf = x * std::f32::consts::FRAC_2_PI;
    let ki = (kf + if kf >= 0.0 { 0.5 } else { -0.5 }) as i32;
    let r = (f64::from(x) - f64::from(ki) * std::f64::consts::FRAC_PI_2) as f32;
    let r2 = r * r;
    let r4 = r2 * r2;
    let s = r
        + (r * r2)
            * ((-1.0f32 / 6.0 + r2 * (1.0f32 / 120.0))
                + r4 * (-1.0f32 / 5040.0 + r2 * (1.0f32 / 362_880.0)));
    let c = 1.0
        + r2 * ((-0.5f32 + r2 * (1.0f32 / 24.0))
            + r4 * (-1.0f32 / 720.0 + r2 * (1.0f32 / 40_320.0)));
    match ki & 3 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Cross-platform deterministic 1-ULP `atan(u)` for `|u| <= 1.0` (`<= 1.19e-7` rad error).
#[inline(always)]
pub(crate) fn fast_atan_unit(u: f32) -> f32 {
    const TAN_PI_8: f32 = 0.41421357;
    let neg = u < 0.0;
    let a = u.abs();
    let (t, bias) = if a > TAN_PI_8 {
        ((a - 1.0) / (a + 1.0), std::f32::consts::FRAC_PI_4)
    } else {
        (a, 0.0)
    };
    let t2 = t * t;
    let t4 = t2 * t2;
    let p = (-1.0f32 / 3.0 + t2 * (1.0f32 / 5.0))
        + t4 * ((-1.0f32 / 7.0 + t2 * (1.0f32 / 9.0))
            + t4 * (-1.0f32 / 11.0 + t2 * (1.0f32 / 13.0)));
    let res = bias + (t + (t * t2) * p);
    if neg { -res } else { res }
}

/// Cross-platform deterministic 1-ULP `atan(x)` for all finite `f32`.
#[inline(always)]
pub(crate) fn fast_atan(x: f32) -> f32 {
    if x == 0.0 {
        return 0.0;
    }
    let a = x.abs();
    if a <= 1.0 {
        fast_atan_unit(x)
    } else {
        let res = std::f32::consts::FRAC_PI_2 - fast_atan_unit(a.recip());
        if x < 0.0 { -res } else { res }
    }
}

#[cold]
#[inline(never)]
fn wrap_yaw_tau_slow(yaw: f32) -> f32 {
    yaw.rem_euclid(std::f32::consts::TAU)
}

#[inline(always)]
fn wrap_yaw_tau(yaw: f32) -> f32 {
    const TAU: f32 = std::f32::consts::TAU;
    if yaw >= 0.0 && yaw < TAU {
        yaw
    } else if yaw >= TAU && yaw < 2.0 * TAU {
        yaw - TAU
    } else if yaw < 0.0 && yaw >= -TAU {
        let y = yaw + TAU;
        if y >= TAU { 0.0 } else { y }
    } else {
        wrap_yaw_tau_slow(yaw)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VehicleSurface {
    pub bed: f32,
    pub water: Option<f32>,
}

impl VehicleSurface {
    #[inline(always)]
    fn depth(self) -> f32 {
        (self.water.unwrap_or(self.bed) - self.bed).max(0.)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Suspension {
    /// Front left, front right, rear left, rear right. Bikes use front, rear.
    pub compression: [f32; 4],
    pub contacts: u8,
    vertical_speed: f32,
    shift_held: bool,
    manual: bool,
    flooded: bool,
    // Retain motion smaller than one f32 ULP at large map coordinates.
    residual: [f32; 2],
    // Private caches excluded from `PartialEq` so equality reflects physics state only.
    cached_angles: [f32; 3],
    cached_mat3: [f32; 9],
    settled: bool,
    settled_pos: [f32; 3],
    settled_yaw: f32,
    settled_pitch: f32,
    settled_roll: f32,
    settled_center_bed_bits: u32,
    settled_center_water_bits: Option<u32>,
    settled_wheel_hash: u64,
    settled_slope_force: f32,
    settled_grip: f32,
}

impl Default for Suspension {
    fn default() -> Self {
        Self {
            compression: [0.0; 4],
            contacts: 0,
            vertical_speed: 0.0,
            shift_held: false,
            manual: false,
            flooded: false,
            residual: [0.0; 2],
            cached_angles: [f32::NAN; 3],
            cached_mat3: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            settled: false,
            settled_pos: [0.0; 3],
            settled_yaw: 0.0,
            settled_pitch: 0.0,
            settled_roll: 0.0,
            settled_center_bed_bits: 0,
            settled_center_water_bits: None,
            settled_wheel_hash: 0,
            settled_slope_force: 0.0,
            settled_grip: 0.0,
        }
    }
}

impl PartialEq for Suspension {
    fn eq(&self, other: &Self) -> bool {
        self.compression == other.compression
            && self.contacts == other.contacts
            && self.vertical_speed == other.vertical_speed
            && self.shift_held == other.shift_held
            && self.manual == other.manual
            && self.flooded == other.flooded
            && self.residual == other.residual
    }
}

impl Suspension {
    #[inline(always)]
    pub(crate) fn cached_orientation(&self, yaw: f32, pitch: f32, roll: f32) -> Option<[f32; 9]> {
        if self.cached_angles[0] == yaw
            && self.cached_angles[1] == pitch
            && self.cached_angles[2] == roll
        {
            Some(self.cached_mat3)
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) fn set_cached_orientation(&mut self, yaw: f32, pitch: f32, roll: f32, mat: [f32; 9]) {
        self.cached_angles = [yaw, pitch, roll];
        self.cached_mat3 = mat;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VehicleBody {
    pub position: [f32; 3],
    pub yaw: f32,
    pub half_width: f32,
    pub half_length: f32,
}

impl VehicleBody {
    #[inline(always)]
    fn point_sc(self, side: f32, forward: f32, s: f32, c: f32) -> [f32; 3] {
        [
            self.position[0] + side * c + forward * s,
            self.position[1],
            self.position[2] - side * s + forward * c,
        ]
    }

    /// Sweep both bumpers, including the outside corners on a turn.
    #[inline]
    pub fn blocked(self, next: Self, mut hits: impl FnMut([f32; 3], [f32; 3]) -> bool) -> bool {
        let (s0, c0) = fast_sin_cos(self.yaw);
        let (s1, c1) = if next.yaw == self.yaw {
            (s0, c0)
        } else {
            fast_sin_cos(next.yaw)
        };
        for end in [-self.half_length, self.half_length] {
            for side in [-self.half_width, 0., self.half_width] {
                if hits(
                    self.point_sc(side, end, s0, c0),
                    next.point_sc(side, end, s1, c1),
                ) {
                    return true;
                }
            }
        }
        false
    }

    /// Separating axes of both oriented footprints.
    #[inline(always)]
    pub fn overlaps(self, other: Self) -> bool {
        let x = self.position[0] - other.position[0];
        let y = self.position[1] - other.position[1];
        let z = self.position[2] - other.position[2];
        if y.abs() > 1.8 || x.abs() > 9. || z.abs() > 9. {
            return false;
        }
        self.overlaps_narrow(other, x, z)
    }

    #[inline(never)]
    fn overlaps_narrow(self, other: Self, x: f32, z: f32) -> bool {
        // Tight bounding-circle reject before any trigonometry:
        // `half_width + half_length >= hypot(half_width, half_length)` strictly.
        let r_sum = self.half_width + self.half_length + other.half_width + other.half_length;
        if x.abs() >= r_sum || z.abs() >= r_sum || x * x + z * z >= r_sum * r_sum {
            return false;
        }
        let (sa, ca) = fast_sin_cos(self.yaw);
        let (sb, cb) = fast_sin_cos(other.yaw);
        // Angle-difference identity avoids a 3rd trig call:
        // `sin(a - b) = sa*cb - ca*sb`, `cos(a - b) = ca*cb + sa*sb`.
        let abs_s = (sa * cb - ca * sb).abs();
        let abs_c = (ca * cb + sa * sb).abs();
        if (x * ca - z * sa).abs()
            >= self.half_width + abs_c * other.half_width + abs_s * other.half_length
            || (x * sa + z * ca).abs()
                >= self.half_length + abs_c * other.half_length + abs_s * other.half_width
        {
            return false;
        }
        if (x * cb - z * sb).abs()
            >= other.half_width + abs_c * self.half_width + abs_s * self.half_length
            || (x * sb + z * cb).abs()
                >= other.half_length + abs_c * self.half_length + abs_s * self.half_width
        {
            return false;
        }
        true
    }
}

struct SuspensionStepInfo {
    grip: f32,
    grade_sin: f32,
    settled_vertically: bool,
}

impl VehicleRuntimeState {
    #[inline]
    pub fn body(&self) -> VehicleBody {
        let (half_width, half_length) = match self.kind {
            VehicleKind::Car => (0.88, 2.05),
            VehicleKind::Truck => (1.2, 3.45),
            VehicleKind::Motorbike => (0.32, 1.05),
            VehicleKind::Boat => (0.85, 1.9),
        };
        VehicleBody {
            position: self.position,
            yaw: self.yaw,
            half_width,
            half_length,
        }
    }

    /// Compatibility entry point for heightfields with sea-level water.
    #[inline]
    pub fn step(
        &mut self,
        dt: f32,
        input: VehicleDriverInput,
        terrain: impl Fn(f32, f32) -> (f32, [f32; 3], bool),
    ) -> VehicleStepOutcome {
        self.step_in_world(
            dt,
            input,
            |x, z| {
                let (bed, normal, wet) = terrain(x, z);
                (normal[1] >= 0.65 || wet).then_some(VehicleSurface {
                    bed,
                    water: wet.then_some(0.),
                })
            },
            |_, _| false,
        )
    }

    /// A missing sample is a world boundary. Obstacles are tested before
    /// committing each small step, including when the engine is off.
    pub fn step_in_world(
        &mut self,
        dt: f32,
        mut input: VehicleDriverInput,
        sample: impl Fn(f32, f32) -> Option<VehicleSurface>,
        mut blocked: impl FnMut(VehicleBody, VehicleBody) -> bool,
    ) -> VehicleStepOutcome {
        if !is_pos_finite(dt) {
            return VehicleStepOutcome {
                moved: false,
                orientation: self.orientation_matrix(),
                engine_stalled_no_fuel: false,
                engine_overheated: false,
                crash_severity: 0,
                occupant_damage: 0.,
                occupant_shock: 0.,
                netsync_dirty: false,
                crew_dirty: false,
                lights_dirty: false,
            };
        }

        let before_pos = self.position;
        let before_angles = (self.yaw, self.pitch, self.roll);
        let dt = dt.min(0.25);
        let has_driver = self.driver_oid().is_some();
        if !has_driver {
            input = VehicleDriverInput::default();
            self.suspension.manual = false;
        }
        input.throttle = sanitize_unit_pos(input.throttle);
        input.brake = sanitize_unit_pos(input.brake);
        input.steer = sanitize_unit_signed(input.steer);

        let prev = (
            self.brakes_pressed,
            self.horn_mode,
            self.last_engine_sound_state,
            self.push_sound_active,
        );
        self.push_sound_active = false;
        self.horn_mode = if input.horn_long {
            2
        } else {
            u8::from(input.horn_short)
        };
        let shifting = input.shift_up ^ input.shift_down;
        if shifting && !self.suspension.shift_held {
            let next = self.gear + if input.shift_up { 1 } else { -1 };
            if (0..=self.spec.forward_gears + 1).contains(&next)
                && !(next == 0 && self.speed_ms > 0.5 || next >= 2 && self.speed_ms < -0.5)
            {
                self.gear = next;
                self.suspension.manual = true;
            }
        }
        self.suspension.shift_held = shifting;

        let steps = fast_ceil_u32(dt * 60.0);
        let h = dt / steps as f32;
        let boat = self.kind == VehicleKind::Boat;
        let wheel_hash = self.parts.wheel_healths_hash();

        // Fast path for fully settled, parked, engine-off vehicles:
        // 1 center surface probe (verifying ground/water/bounds), 0 wheel probes, 0 trig calls,
        // exact thermal cooling and brake/horn dirty tracking.
        if self.suspension.settled
            && !self.engine_on
            && self.speed_ms == 0.0
            && self.suspension.vertical_speed == 0.0
            && !shifting
            && (!has_driver
                || (input.throttle <= 0.05 && input.brake <= 0.05 && input.steer == 0.0))
            && self.position == self.suspension.settled_pos
            && self.yaw == self.suspension.settled_yaw
            && self.pitch == self.suspension.settled_pitch
            && self.roll == self.suspension.settled_roll
            && self.suspension.settled_wheel_hash == wheel_hash
        {
            let braking = has_driver && input.handbrake;
            let hold_resistance = if boat {
                f32::INFINITY
            } else if !has_driver || input.handbrake {
                0.12 + self.spec.brake_decel_ms2 * self.suspension.settled_grip
            } else {
                0.12
            };
            if self.suspension.settled_slope_force <= hold_resistance
                && let Some(center) = sample(self.position[0], self.position[2])
                && center.bed.to_bits() == self.suspension.settled_center_bed_bits
                && center.water.map(f32::to_bits) == self.suspension.settled_center_water_bits
            {
                self.brakes_pressed = braking && !boat;
                self.rpm = 0.0;
                self.velocity = [0.0; 3];
                let temp_diff = 22.0 - self.fluids.engine_temp_c;
                if temp_diff.abs() > 1e-6 {
                    let factor = h * 0.08;
                    for _ in 0..steps {
                        self.fluids.engine_temp_c += (22.0 - self.fluids.engine_temp_c) * factor;
                    }
                } else {
                    self.fluids.engine_temp_c = 22.0;
                }
                let orientation = self.orientation_matrix();
                return VehicleStepOutcome {
                    moved: false,
                    orientation,
                    engine_stalled_no_fuel: false,
                    engine_overheated: false,
                    crash_severity: 0,
                    occupant_damage: 0.0,
                    occupant_shock: 0.0,
                    netsync_dirty: prev
                        != (
                            self.brakes_pressed,
                            self.horn_mode,
                            self.last_engine_sound_state,
                            self.push_sound_active,
                        ),
                    crew_dirty: false,
                    lights_dirty: false,
                };
            }
            self.suspension.settled = false;
        }

        let mut out = VehicleStepOutcome {
            moved: false,
            orientation: [0.0; 9],
            engine_stalled_no_fuel: false,
            engine_overheated: false,
            crash_severity: 0,
            occupant_damage: 0.,
            occupant_shock: 0.,
            netsync_dirty: false,
            crew_dirty: false,
            lights_dirty: false,
        };

        // Hoist per-vehicle invariants outside the substep loop.
        let (half_width, half_length) = match self.kind {
            VehicleKind::Car => (0.88f32, 2.05f32),
            VehicleKind::Truck => (1.2f32, 3.45f32),
            VehicleKind::Motorbike => (0.32f32, 1.05f32),
            VehicleKind::Boat => (0.85f32, 1.9f32),
        };
        let bike = self.kind == VehicleKind::Motorbike;
        let track = if bike { 0.0 } else { half_width * 0.85 };
        let axle = half_length * 0.66;
        let travel = if self.kind == VehicleKind::Truck {
            0.38f32
        } else {
            0.24f32
        };
        let omega = if self.kind == VehicleKind::Truck {
            9.0f32
        } else {
            13.0f32
        };
        let inv_forward_gears = 1.0 / f32::from(self.spec.forward_gears.max(1));

        let (mut cur_sy, mut cur_cy) = fast_sin_cos(self.yaw);

        // Intra-tick caches avoid redundant terrain+building queries when stationary or steady-driving.
        let mut cached_center: Option<(f32, f32, VehicleSurface)> = None;
        let mut cached_wheel_grounds: Option<(f32, f32, f32, [VehicleSurface; 4])> = None;
        // Carry over substep `k-1` next-bumper beds as substep `k` old-bumper beds (saves 3 samples/substep).
        let mut prev_bumper_beds: Option<(f32, [f32; 3])> = None;

        let mut last_center: Option<VehicleSurface> = None;
        let mut last_grip = 0.0f32;
        let mut last_grade_sin = 0.0f32;
        let mut last_settled_vert = false;
        let mut completed_all = true;

        for _ in 0..steps {
            let body = VehicleBody {
                position: self.position,
                yaw: self.yaw,
                half_width,
                half_length,
            };
            let center = if let Some((cx, cz, csurf)) = cached_center
                && cx == body.position[0]
                && cz == body.position[2]
            {
                csurf
            } else {
                let Some(c) = sample(body.position[0], body.position[2]) else {
                    self.speed_ms = 0.;
                    self.velocity = [0.; 3];
                    completed_all = false;
                    break;
                };
                cached_center = Some((body.position[0], body.position[2], c));
                c
            };
            last_center = Some(center);

            let flooded = !boat && center.depth() > 1.1;
            if flooded {
                if !self.suspension.flooded {
                    self.engine_health01 = (self.engine_health01 - 0.25).max(0.);
                    self.speed_ms *= 0.25;
                    out.netsync_dirty = true;
                }
                if self.engine_on {
                    self.stop_engine();
                }
            }
            self.suspension.flooded = flooded;
            self.step_engine(h, input.throttle, input.brake, &mut out);

            let step_info = if boat {
                let floating = center.depth() > 0.2;
                let water_y = center.water.unwrap_or(center.bed).max(center.bed);
                self.position[1] = water_y;
                self.pitch = 0.;
                self.roll = 0.;
                if !floating && self.engine_on {
                    self.stop_engine();
                }
                SuspensionStepInfo {
                    grip: if floating { 1. } else { 0. },
                    grade_sin: 0.,
                    settled_vertically: true,
                }
            } else {
                self.suspension_step_fast(
                    h,
                    body,
                    cur_sy,
                    cur_cy,
                    center,
                    bike,
                    track,
                    axle,
                    travel,
                    omega,
                    &sample,
                    &mut cached_wheel_grounds,
                    &mut out,
                )
            };
            last_grip = step_info.grip;
            last_grade_sin = step_info.grade_sin;
            last_settled_vert = step_info.settled_vertically;
            if out.crash_severity > 0 {
                completed_all = false;
                break;
            }

            let old_speed = self.speed_ms;
            let turn = self.drive_fast(
                h,
                input,
                step_info.grip,
                step_info.grade_sin,
                has_driver,
                inv_forward_gears,
            );
            let mut next = VehicleBody {
                position: self.position,
                yaw: self.yaw,
                half_width,
                half_length,
            };
            let (next_sy, next_cy) = if turn != 0.0 {
                next.yaw = wrap_yaw_tau(next.yaw + h * turn);
                fast_sin_cos(next.yaw)
            } else {
                (cur_sy, cur_cy)
            };
            self.velocity = [
                next_sy * self.speed_ms,
                self.suspension.vertical_speed,
                next_cy * self.speed_ms,
            ];
            if self.speed_ms != 0.0
                || self.suspension.residual[0] != 0.0
                || self.suspension.residual[1] != 0.0
            {
                let d0 = self.velocity[0] * h + self.suspension.residual[0];
                next.position[0] += d0;
                self.suspension.residual[0] = d0 - (next.position[0] - body.position[0]);

                let d2 = self.velocity[2] * h + self.suspension.residual[1];
                next.position[2] += d2;
                self.suspension.residual[1] = d2 - (next.position[2] - body.position[2]);
            }

            if self.speed_ms != 0. {
                let speed_sign = self.speed_ms.signum();
                let end = speed_sign * half_length;
                let sides = [-half_width, 0., half_width];
                let reuse_old = prev_bumper_beds
                    .and_then(|(s, beds)| (s == speed_sign).then_some(beds));
                let mut next_beds = [0.0f32; 3];
                let mut obstruction = false;
                for j in 0..3 {
                    let side = sides[j];
                    let p = next.point_sc(side, end, next_sy, next_cy);
                    let Some(surface) = sample(p[0], p[2]) else {
                        obstruction = true;
                        break;
                    };
                    next_beds[j] = surface.bed;
                    if boat {
                        if surface.depth() < 0.15 && center.depth() > 0.2 {
                            obstruction = true;
                            break;
                        }
                        continue;
                    }
                    let old = body.point_sc(side, end, cur_sy, cur_cy);
                    let old_bed = match reuse_old {
                        Some(beds) => beds[j],
                        None => sample(old[0], old[2]).map_or(center.bed, |g| g.bed),
                    };
                    let rise = surface.bed - old_bed;
                    if rise > 0.32 {
                        let excess = rise - 0.32;
                        let dx = p[0] - old[0];
                        let dz = p[2] - old[2];
                        if excess * excess > dx * dx + dz * dz {
                            obstruction = true;
                            break;
                        }
                    }
                }
                if obstruction || blocked(body, next) {
                    self.impact(self.speed_ms.abs().max(old_speed.abs()), &mut out);
                    if boat && obstruction && self.engine_on {
                        self.stop_engine();
                    }
                    completed_all = false;
                    break;
                }
                prev_bumper_beds = Some((speed_sign, next_beds));
            } else {
                prev_bumper_beds = None;
            }
            self.position = next.position;
            self.yaw = next.yaw;
            cur_sy = next_sy;
            cur_cy = next_cy;
        }

        // Update orientation matrix cache once using final `(cur_sy, cur_cy)` — zero redundant `sin_cos(yaw)`.
        let new_orientation = yaw_pitch_roll_to_mat3_sc(cur_sy, cur_cy, self.pitch, self.roll);
        self.suspension
            .set_cached_orientation(self.yaw, self.pitch, self.roll, new_orientation);

        // Record settled cache if the vehicle is at rest, engine off, grounded/floating, and converged.
        if completed_all
            && !self.engine_on
            && self.speed_ms == 0.0
            && last_settled_vert
            && !self.suspension.flooded
            && self.suspension.residual == [0.0, 0.0]
            && let Some(center) = last_center
        {
            self.suspension.vertical_speed = 0.0;
            self.velocity = [0.0; 3];
            self.suspension.settled = true;
            self.suspension.settled_pos = self.position;
            self.suspension.settled_yaw = self.yaw;
            self.suspension.settled_pitch = self.pitch;
            self.suspension.settled_roll = self.roll;
            self.suspension.settled_center_bed_bits = center.bed.to_bits();
            self.suspension.settled_center_water_bits = center.water.map(f32::to_bits);
            self.suspension.settled_wheel_hash = wheel_hash;
            self.suspension.settled_slope_force = if last_grip > 0.0 {
                9.81 * last_grade_sin.abs()
            } else {
                0.0
            };
            self.suspension.settled_grip = last_grip;
        } else {
            self.suspension.settled = false;
        }

        let pos_moved = self.position != before_pos;
        out.moved = pos_moved
            || ((self.yaw, self.pitch, self.roll) != before_angles
                && new_orientation
                    != yaw_pitch_roll_to_mat3(before_angles.0, before_angles.1, before_angles.2));
        out.orientation = new_orientation;
        out.netsync_dirty |= prev
            != (
                self.brakes_pressed,
                self.horn_mode,
                self.last_engine_sound_state,
                self.push_sound_active,
            );
        out
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn suspension_step_fast(
        &mut self,
        dt: f32,
        b: VehicleBody,
        sb: f32,
        cb: f32,
        center: VehicleSurface,
        bike: bool,
        track: f32,
        axle: f32,
        travel: f32,
        omega: f32,
        sample: &impl Fn(f32, f32) -> Option<VehicleSurface>,
        cached_wheel_grounds: &mut Option<(f32, f32, f32, [VehicleSurface; 4])>,
        out: &mut VehicleStepOutcome,
    ) -> SuspensionStepInfo {
        let wheel_count = self.spec.wheel_count;
        let inv_wheels = 1.0 / wheel_count as f32;
        let half_wheels = wheel_count / 2;
        let omega_sq = omega * omega;
        let damp = 1.6 * omega * self.suspension.vertical_speed;
        let rim_drop_val = travel * 0.65;

        let sin_roll = if self.roll == 0.0 {
            0.0
        } else {
            fast_sin_cos(self.roll).0
        };
        let sin_pitch = if self.pitch == 0.0 {
            0.0
        } else {
            fast_sin_cos(self.pitch).0
        };

        let reuse_grounds = cached_wheel_grounds
            .and_then(|(x, z, y, g)| (x == b.position[0] && z == b.position[2] && y == b.yaw).then_some(g));
        let mut grounds = reuse_grounds.unwrap_or([center; 4]);
        let need_sample = reuse_grounds.is_none();

        let mut lift = 0.0f32;
        let mut grip = 0.0f32;
        let mut beds = [0.0f32; 4];
        self.suspension.contacts = 0;

        for (i, &health) in self.parts.wheel_healths.iter().enumerate() {
            let side = if i & 1 == 0 { -track } else { track };
            let forward = if i < half_wheels { axle } else { -axle };
            let ground = if need_sample {
                let p = b.point_sc(side, forward, sb, cb);
                let g = sample(p[0], p[2]).unwrap_or(center);
                grounds[i] = g;
                g
            } else {
                grounds[i]
            };
            let gap = b.position[1] + side * sin_roll - forward * sin_pitch - ground.bed;
            let comp = (-gap).clamp(-travel, travel);
            self.suspension.compression[i] = comp;
            // Independent spring support. A ruined tyre rests on its rim,
            // with reduced ride height and no drive force.
            let healthy = health > 0.05;
            let rim_drop = if healthy { 0.0 } else { rim_drop_val };
            let compression = comp - rim_drop;
            if gap + rim_drop <= travel {
                lift += (9.81 + compression * omega_sq - damp).max(0.0);
            }
            if gap <= travel && healthy {
                self.suspension.contacts |= 1 << i;
                grip += health.clamp(0.2, 1.0) * (1.0 - ground.depth() * 0.7).max(0.15);
            }
            beds[i] = ground.bed - rim_drop;
        }
        if need_sample {
            *cached_wheel_grounds = Some((b.position[0], b.position[2], b.yaw, grounds));
        }

        let (front, rear, cross_clamped) = if bike {
            (beds[0], beds[1], 0.0)
        } else {
            let cross_dy = (beds[1] + beds[3] - beds[0] - beds[2]) * 0.5;
            let cross_clamped = if cross_dy == 0.0 {
                0.0
            } else {
                // `tan(0.6) == 0.6841368`, so clamp before calling `fast_atan_unit`.
                const TAN_06: f32 = 0.6841368;
                let u = cross_dy / (2.0 * track);
                if u >= TAN_06 {
                    0.6
                } else if u <= -TAN_06 {
                    -0.6
                } else {
                    fast_atan_unit(u)
                }
            };
            ((beds[0] + beds[1]) * 0.5, (beds[2] + beds[3]) * 0.5, cross_clamped)
        };

        let grade_dy = front - rear;
        let (grade, grade_sin) = if grade_dy == 0.0 {
            (0.0, 0.0)
        } else {
            // `tan(0.75) == 0.93159646`, `sin(0.75) == 0.68163876`.
            const TAN_075: f32 = 0.93159646;
            const SIN_075: f32 = 0.68163876;
            let u = grade_dy / (2.0 * axle);
            if u >= TAN_075 {
                (0.75, SIN_075)
            } else if u <= -TAN_075 {
                (-0.75, -SIN_075)
            } else {
                (fast_atan_unit(u), u / (1.0 + u * u).sqrt())
            }
        };

        let target = ((front + rear) * 0.5).max(center.bed - travel);
        let gap = self.position[1] - target;
        let vy = &mut self.suspension.vertical_speed;
        let mut grounded = false;
        if lift <= 0. && gap > travel {
            *vy -= 9.81 * dt;
        } else {
            grounded = true;
            let acceleration = (lift * inv_wheels - 9.81).min(60.);
            let landing = -*vy;
            *vy += acceleration * dt;
            let k = omega * dt;
            self.pitch += (-grade - self.pitch) * k;
            if !bike {
                self.roll += (cross_clamped - self.roll) * k;
            }
            if landing > 7. && gap <= travel {
                *vy = 0.;
                self.impact(landing * 1.5, out);
            }
        }
        self.position[1] =
            (self.position[1] + self.suspension.vertical_speed * dt).max(target - travel);
        if bike && self.suspension.contacts != 3 {
            grip = 0.;
        }
        let settled_vertically = grounded
            && self.suspension.vertical_speed.abs() < 1e-5
            && (self.position[1] - target).abs() < 1e-5
            && (-grade - self.pitch).abs() < 1e-5
            && (bike || (cross_clamped - self.roll).abs() < 1e-5);
        SuspensionStepInfo {
            grip: grip * inv_wheels,
            grade_sin,
            settled_vertically,
        }
    }

    #[inline]
    fn drive_fast(
        &mut self,
        dt: f32,
        input: VehicleDriverInput,
        grip: f32,
        grade: f32,
        has_driver: bool,
        inv_forward_gears: f32,
    ) -> f32 {
        let spec = &self.spec;
        let boat = self.kind == VehicleKind::Boat;
        let speed = self.speed_ms;
        let manual = self.suspension.manual;
        // Reverse, neutral, then forward ratios. Each ratio sets both the
        // wheel torque and the road speed at engine redline.
        let redline = |gear: i8| match gear {
            0 => spec.max_reverse_ms,
            1 => 0.,
            _ => spec.max_speed_ms * (0.16 + 0.84 * f32::from(gear - 1) * inv_forward_gears),
        };
        if self.engine_on && !manual {
            if input.brake > 0.05 && speed <= 0.1 {
                self.gear = 0;
            } else if input.throttle > 0.05 && speed >= -0.1 && self.gear < 2 {
                self.gear = 2;
            }
            if self.gear >= 2 {
                if speed > redline(self.gear) * 0.92 && self.gear <= spec.forward_gears {
                    self.gear += 1;
                } else if self.gear > 2 && speed < redline(self.gear - 1) * 0.7 {
                    self.gear -= 1;
                }
            }
        }
        let reverse = self.gear == 0;
        let pedal = if reverse && !manual {
            input.brake
        } else {
            input.throttle
        };
        let brake = if reverse && !manual {
            input.throttle
        } else {
            input.brake
        };
        let braking = brake > 0.05 || input.handbrake;
        self.brakes_pressed = braking && !boat;
        let ratio = redline(self.gear);
        let abs_speed = speed.abs();
        let revs = if ratio > 0. { abs_speed / ratio } else { pedal };
        self.rpm = if self.engine_on {
            (spec.redline_rpm * revs + pedal * 350.).clamp(750., spec.max_rpm)
        } else {
            0.
        };
        let mut accel = 0.;
        if self.engine_on && !braking && ratio > 0. && revs < 1. {
            let torque = if reverse {
                -0.7
            } else {
                1. / (1. + 0.14 * f32::from(self.gear - 2))
            };
            accel = pedal * spec.engine_accel_ms2 * torque * grip * (1. - 0.18 * revs);
        }
        if grip > 0. {
            accel -= 9.81 * grade;
        }
        let drag = if boat {
            0.13 + 0.006 * abs_speed
        } else {
            0.025 + 0.0018 * abs_speed
        };
        let mut resistance = drag * abs_speed;
        if grip > 0. {
            resistance += 0.12;
        } else if boat || self.suspension.contacts != 0 || self.suspension.flooded {
            resistance += 4.;
        }
        if input.handbrake || !has_driver {
            resistance += spec.brake_decel_ms2 * grip;
        } else if braking {
            resistance += spec.brake_decel_ms2 * grip * brake;
        }
        let free = speed + accel * dt;
        self.speed_ms = (free.signum() * (free.abs() - resistance * dt).max(0.))
            .clamp(-spec.max_reverse_ms, spec.max_speed_ms);
        let new_abs_speed = self.speed_ms.abs();
        let turn = if input.steer == 0.0 || grip == 0.0 || new_abs_speed == 0.0 {
            0.0
        } else {
            input.steer
                * grip
                * self.speed_ms.signum()
                * (spec.turn_rate_rad_s * (new_abs_speed * 0.2).min(1.))
                    .min(9.0 / new_abs_speed.max(1.))
        };
        if self.kind == VehicleKind::Motorbike {
            let lean = if turn == 0.0 {
                0.0
            } else {
                -fast_atan(turn * self.speed_ms * (1.0 / 9.81))
            };
            self.roll += (lean - self.roll) * (dt * 8.);
        }
        turn
    }

    #[cold]
    #[inline(never)]
    fn impact(&mut self, speed: f32, out: &mut VehicleStepOutcome) {
        self.velocity = [0.; 3];
        self.speed_ms = 0.;
        self.suspension.residual = [0.; 2];
        self.suspension.settled = false;
        if speed < 5. {
            return;
        }
        let heavy = speed >= 15.;
        out.crash_severity = if heavy { 2 } else { 1 };
        out.netsync_dirty = true;
        let loss = (speed * speed * (1.0 / 900.)).clamp(0.05, 1.);
        self.chassis_health01 = (self.chassis_health01 - loss).max(0.);
        self.engine_health01 = (self.engine_health01 - 0.75 * loss).max(0.);
        if self.parts.has_radiator {
            self.parts.radiator_health01 = (self.parts.radiator_health01 - 1.25 * loss).max(0.);
        }
        out.occupant_damage = (speed - 3.) * 2.2;
        out.occupant_shock = (speed * 3.).min(100.);
        let eject_at = match self.kind {
            VehicleKind::Motorbike => 7.,
            VehicleKind::Boat => 10.,
            VehicleKind::Car | VehicleKind::Truck => 15.,
        };
        if speed >= eject_at && self.has_any_occupant() {
            self.seats.fill(None);
            out.crew_dirty = true;
        }
        if self.engine_on
            && (out.crew_dirty || self.engine_health01 <= 0.01 || self.chassis_health01 <= 0.01)
        {
            self.stop_engine();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DRIVE: VehicleDriverInput = VehicleDriverInput {
        throttle: 1.,
        brake: 0.,
        steer: 0.,
        shift_up: false,
        shift_down: false,
        handbrake: false,
        horn_long: false,
        horn_short: false,
    };
    fn ready(name: &str) -> VehicleRuntimeState {
        let mut v = VehicleRuntimeState::new_with_defaults(10, name, [9000., 0., 9000.], 0.);
        assert_eq!(v.enter_seat(11, Some(0)), Some(0));
        assert_eq!(v.enter_seat(12, Some(0)), None);
        assert_eq!(v.enter_seat(12, Some(1)), Some(1));
        v.try_start_engine().unwrap();
        v
    }
    fn flat(_: f32, _: f32) -> (f32, [f32; 3], bool) {
        (0., [0., 1., 0.], false)
    }

    #[test]
    fn wheels_sample_separate_contacts_and_bike_needs_both() {
        let mut car = ready("OffroadHatchback");
        let out = car.step(0.05, DRIVE, |x, z| {
            (
                if x < 9000. && z > 9000. { 0.15 } else { 0. },
                [0., 1., 0.],
                false,
            )
        });
        assert!(car.suspension.compression[0] > 0.08);
        assert!(car.suspension.compression[3].abs() < 0.04);
        assert!(car.position[1] > 0. && car.position[1] < 0.15);
        assert!(out.orientation[7] > 0. && out.orientation[1] < 0.);
        assert!(car.seat_world_position(0)[1] > car.seat_world_position(1)[1]);
        let mut bike = ready("Motorbike_01");
        bike.parts.wheel_healths[1] = 0.;
        bike.step(0.25, DRIVE, flat);
        assert_eq!(bike.suspension.contacts, 1);
        assert_eq!(bike.speed_ms, 0.);
        bike.parts.wheel_healths[1] = 1.;
        bike.step(0.25, VehicleDriverInput { steer: 1., ..DRIVE }, flat);
        assert!(bike.speed_ms > 1. && bike.roll < 0.);
    }

    #[test]
    fn grip_and_gravity_affect_motion_and_airborne_wheels_cannot_drive() {
        let mut car = ready("Sedan_02");
        let mut damaged = car.clone();
        let mut airborne = car.clone();
        damaged.parts.wheel_healths.fill(0.35);
        airborne.position[1] = 8.;
        let mut uphill = car.clone();
        let mut downhill = car.clone();
        for _ in 0..5 {
            car.step(0.05, DRIVE, flat);
            damaged.step(0.05, DRIVE, flat);
            airborne.step(0.05, DRIVE, flat);
            uphill.step(0.05, DRIVE, |_, z| ((z - 9000.) * 0.1, [0., 1., 0.], false));
            downhill.step(0.05, DRIVE, |_, z| ((9000. - z) * 0.1, [0., 1., 0.], false));
        }
        assert!(damaged.speed_ms < car.speed_ms * 0.5);
        assert!(downhill.speed_ms > car.speed_ms && car.speed_ms > uphill.speed_ms);
        assert_eq!(airborne.suspension.contacts, 0);
        assert_eq!(airborne.speed_ms, 0.);
        assert!(airborne.velocity[1] < 0. && airborne.position[1] > 7.);
        assert!((0..30).any(|_| airborne.step(0.05, DRIVE, flat).crew_dirty));
    }

    #[test]
    fn truck_automatic_and_manual_ratios_braking_reverse_and_shift_edges() {
        let mut truck = ready("Truck_01_Covered");
        let mut auto = truck.clone();
        let up = VehicleDriverInput {
            shift_up: true,
            ..DRIVE
        };
        for _ in 0..120 {
            truck.step(0.05, up, flat);
            auto.step(0.05, DRIVE, flat);
        }
        assert_eq!(truck.gear, 2);
        assert!(auto.gear > 2 && auto.speed_ms > truck.speed_ms);
        let rpm = truck.rpm;
        truck.step(0.05, DRIVE, flat);
        truck.step(0.05, up, flat);
        assert_eq!(truck.gear, 3);
        assert!(truck.rpm < rpm);
        for _ in 0..35 {
            truck.step(
                0.05,
                VehicleDriverInput {
                    handbrake: true,
                    ..DRIVE
                },
                flat,
            );
        }
        assert_eq!(truck.speed_ms, 0.);
        for _ in 0..3 {
            truck.step(
                0.05,
                VehicleDriverInput {
                    shift_down: true,
                    ..Default::default()
                },
                flat,
            );
            truck.step(0.05, Default::default(), flat);
        }
        assert_eq!(truck.gear, 0);
        truck.step(0.1, DRIVE, flat);
        assert!(truck.speed_ms < 0.);
    }

    #[test]
    fn impacts_stop_at_last_safe_pose_and_eject_once() {
        for (class, speed, eject) in [
            ("OffroadHatchback", 9., false),
            ("Truck_01", 18., true),
            ("Motorbike_01", 9., true),
            ("Boat_01", 12., true),
        ] {
            let mut v = ready(class);
            v.speed_ms = speed;
            let water = v.kind == VehicleKind::Boat;
            let ground = |_, _| {
                Some(VehicleSurface {
                    bed: if water { -2. } else { 0. },
                    water: water.then_some(0.),
                })
            };
            let out = v.step_in_world(0.25, DRIVE, ground, |_, b| b.position[2] >= 9001.);
            assert!(v.position[2] < 9001.);
            assert_eq!(v.velocity, [0.; 3]);
            assert!(out.occupant_damage > 0. && out.occupant_shock > 0. && out.netsync_dirty);
            assert!(v.chassis_health01 < 1. && v.engine_health01 < 1.);
            assert_eq!(out.crew_dirty, eject);
            assert_eq!(v.has_any_occupant(), !eject);
            let after = v.chassis_health01;
            let out = v.step_in_world(0.1, Default::default(), ground, |_, _| true);
            assert_eq!(out.crash_severity, 0);
            assert_eq!(v.chassis_health01, after);
        }
    }

    #[test]
    fn boat_floats_above_pond_bed_and_cannot_drive_ashore() {
        let mut boat = ready("Boat_01");
        let pond = |_, z| {
            Some(VehicleSurface {
                bed: 10.,
                water: (z < 9010.).then_some(13.),
            })
        };
        for _ in 0..40 {
            boat.step_in_world(0.1, DRIVE, pond, |_, _| false);
        }
        assert!(boat.position[2] > 9005. && boat.position[2] < 9010.);
        assert_eq!(boat.position[1], 13.);
        assert!(!boat.engine_on);
        assert_eq!(boat.speed_ms, 0.);
        let mut car = ready("OffroadHatchback");
        car.position[1] = 10.;
        for _ in 0..20 {
            car.step_in_world(0.1, DRIVE, pond, |_, _| false);
        }
        assert!(!car.engine_on);
        assert_eq!(car.engine_health01, 0.75);
    }

    #[test]
    fn parked_vehicles_ignore_driver_input_and_nonfinite_controls() {
        let mut v = ready("Truck_01");
        v.exit_seat(11);
        let start = v.position;
        v.step(0.2, DRIVE, flat);
        assert_eq!(start, v.position);
        v.enter_seat(13, Some(0));
        v.step(
            0.2,
            VehicleDriverInput {
                throttle: f32::NAN,
                steer: f32::INFINITY,
                ..DRIVE
            },
            flat,
        );
        assert_eq!(start, v.position);
        assert!(v.fluids.fuel_l.is_finite());
        let parked = v.body();
        let mut other = parked;
        other.position[0] += 4.;
        assert!(!other.overlaps(parked));
        other.yaw = std::f32::consts::FRAC_PI_2;
        assert!(other.overlaps(parked));
    }

    #[test]
    fn mixed_fleet_settled_fast_path_invalidation_and_fast_trig_parity() {
        use crate::vehicles::{VehiclePartsState, VehicleSpec, encode_vehicle_payload, decode_vehicle_payload};
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Verify fast_sin_cos & fast_atan match IEEE libm within <= 2 ULP across wide range.
        for i in -10_000..=10_000 {
            let x = (i as f32) * 0.0512;
            let (s, c) = fast_sin_cos(x);
            let (rs, rc) = x.sin_cos();
            assert!((s - rs).abs() <= 2.5e-7, "sin mismatch at {x}: {s} vs {rs}");
            assert!((c - rc).abs() <= 2.5e-7, "cos mismatch at {x}: {c} vs {rc}");
            let a = fast_atan(x);
            let ra = x.atan();
            assert!((a - ra).abs() <= 2.5e-7, "atan mismatch at {x}: {a} vs {ra}");
        }

        // 2. Parked settled fast path uses exactly 1 surface probe/tick, preserves exact cooling,
        //    and immediately invalidates on terrain drop, wheel removal, flooding, or driver entry on a slope.
        let mut car = VehicleRuntimeState::new_with_defaults(50, "OffroadHatchback", [6500.0, 10.0, 2500.0], 0.4);
        car.fluids.engine_temp_c = 85.0;
        let flat10 = |_x: f32, _z: f32| Some(VehicleSurface { bed: 10.0, water: None });
        for _ in 0..40 {
            car.step_in_world(0.05, VehicleDriverInput::default(), flat10, |_, _| false);
        }
        assert!(car.suspension.settled, "parked car must converge to settled fast path");

        // Verify settled parked tick calls `sample` exactly ONCE (instead of 5 * 3 = 15 times)
        // and cools engine_temp_c accurately.
        let probes = AtomicUsize::new(0);
        let temp_before = car.fluids.engine_temp_c;
        let out = car.step_in_world(
            0.05,
            VehicleDriverInput::default(),
            |x, z| {
                probes.fetch_add(1, Ordering::Relaxed);
                flat10(x, z)
            },
            |_, _| false,
        );
        assert_eq!(probes.load(Ordering::Relaxed), 1, "settled parked car must do 1 center probe");
        assert!(!out.moved);
        assert!(car.fluids.engine_temp_c < temp_before);
        // Orientation cache hits identically
        assert_eq!(car.orientation_matrix(), out.orientation);

        // Flooding under a settled car must immediately invalidate and apply flood damage.
        let flooded_surface = |_x: f32, _z: f32| Some(VehicleSurface { bed: 10.0, water: Some(12.0) });
        let flood_out = car.step_in_world(0.05, VehicleDriverInput::default(), flooded_surface, |_, _| false);
        assert!(flood_out.netsync_dirty);
        assert!(!car.suspension.settled);
        assert!((car.engine_health01 - 0.75).abs() < 1e-5);

        // Re-settle on dry ground, then remove 2 wheels -> must invalidate settled cache and drop ride height.
        car.engine_health01 = 1.0;
        for _ in 0..40 {
            car.step_in_world(0.05, VehicleDriverInput::default(), flat10, |_, _| false);
        }
        assert!(car.suspension.settled);
        car.parts.wheel_healths[0] = 0.0;
        car.parts.wheel_healths[1] = 0.0;
        let wheel_out = car.step_in_world(0.05, VehicleDriverInput::default(), flat10, |_, _| false);
        assert!(wheel_out.moved, "removing front wheels must wake settled car and pitch nose down");
        assert!(car.pitch > 0.0);

        // Settled car on a 10% slope: stays still when driverless (handbrake resistance),
        // then rolls downhill as soon as a driver enters without holding handbrake!
        let slope = |_x: f32, z: f32| Some(VehicleSurface { bed: 10.0 + (z - 2500.0) * 0.1, water: None });
        let mut sloped_car = VehicleRuntimeState::new_with_defaults(51, "CivilianSedan", [6500.0, 10.0, 2500.0], 0.0);
        for _ in 0..50 {
            sloped_car.step_in_world(0.05, VehicleDriverInput::default(), slope, |_, _| false);
        }
        assert!(sloped_car.suspension.settled);
        assert_eq!(sloped_car.speed_ms, 0.0);
        sloped_car.enter_seat(777, Some(0));
        let roll_out = sloped_car.step_in_world(0.25, VehicleDriverInput::default(), slope, |_, _| false);
        assert!(
            roll_out.moved && !sloped_car.suspension.settled && sloped_car.speed_ms < -0.15,
            "driver without handbrake on slope must roll downhill (speed={})",
            sloped_car.speed_ms
        );

        // 3. Mixed fleet (driving car, truck, motorbike, boat + parked boat) + collision + parts + VH01 roundtrip
        let mut fleet = [
            ready("OffroadHatchback"),
            ready("Truck_01_Covered"),
            ready("Motorbike_01"),
            ready("Boat_01_Orange"),
        ];
        fleet[3].position = [500.0, 12.0, 9000.0];
        let mixed_world = |x: f32, z: f32| {
            let water = (x < 1000.0).then_some(12.0);
            let bed = if x < 1000.0 { 9.0 } else { (z - 9000.0) * 0.03 };
            Some(VehicleSurface { bed, water })
        };
        for _ in 0..20 {
            for v in &mut fleet {
                let out = v.step_in_world(
                    0.05,
                    VehicleDriverInput { throttle: 1.0, steer: 0.2, ..Default::default() },
                    mixed_world,
                    |_, _| false,
                );
                assert!(out.moved);
                assert_eq!(v.orientation_matrix(), out.orientation);
                // Verify seat_world_position uses cached orientation identically
                let s0 = v.seat_world_position(0);
                assert!(s0.iter().all(|c| c.is_finite()));
            }
        }
        assert!(fleet[0].speed_ms > 3.0);
        assert!(fleet[1].speed_ms > 2.0);
        assert!(fleet[2].speed_ms > 4.0 && fleet[2].roll != 0.0);
        assert!(fleet[3].speed_ms > 3.0 && (fleet[3].position[1] - 12.0).abs() < 1e-4);

        // Zero-alloc case-insensitive VehicleSpec & VehiclePartsState attach/detach + VH01 parity
        let sp = VehicleSpec::for_classname("  hAtChBaCk_02_bLuE ");
        assert_eq!(sp.kind, VehicleKind::Car);
        assert_eq!(sp.forward_gears, 5);
        assert!(VehiclePartsState::accepts(&sp, "HATCHBACK_02_DOOR_1_1"));
        assert!(VehiclePartsState::accepts(&sp, "CustomTrunkLid"));
        assert!(!VehiclePartsState::accepts(&sp, "Apple"));
        let mut parts = VehiclePartsState::empty(&sp);
        parts.attach_part(&sp, 1001, "carbattery", 0.85);
        parts.attach_part(&sp, 1002, "SPARKPLUG", 0.9);
        parts.attach_part(&sp, 1003, "carradiator", 0.8);
        parts.attach_part(&sp, 1004, "headlighth7", 1.0);
        parts.attach_part(&sp, 1005, "hatchback_02_wheel", 0.75);
        assert!(parts.has_battery && parts.has_ignition_plug && parts.has_radiator);
        assert_eq!(parts.headlight_bulbs, 1);
        assert!((parts.wheel_healths[0] - 0.75).abs() < 1e-6);
        assert_eq!(parts.detach_part(&sp, 1005).as_deref(), Some("hatchback_02_wheel"));
        assert_eq!(parts.wheel_healths[0], 0.0);

        let bytes = encode_vehicle_payload(&fleet[0]);
        assert_eq!(bytes.len(), 40 + 4 * 4);
        let decoded = decode_vehicle_payload(&bytes).expect("valid VH01");
        assert!((decoded.fuel_l - fleet[0].fluids.fuel_l).abs() < 1e-5);
        assert_eq!(decoded.wheel_healths.len(), 4);
    }

    #[test]
    #[ignore = "release microbenchmark for dayz-enforce vehicle physics and fleet hot paths"]
    fn bench_vehicles_mixed_fleet_micro() {
        use crate::vehicles::{VehiclePartsState, VehicleSpec, encode_vehicle_payload};
        use std::{hint::black_box, time::Instant};

        let sample_terrain = |x: f32, z: f32| -> Option<VehicleSurface> {
            // Mild rolling terrain + coastal water strip
            let bed = 10.0 + ((x * 0.01) as i32 as f32) * 0.001 + (z - 9000.0) * 0.02;
            let water = (x < 1000.0).then_some(12.0);
            Some(VehicleSurface { bed, water })
        };
        let flat_surface = |_x: f32, _z: f32| -> Option<VehicleSurface> {
            Some(VehicleSurface {
                bed: 10.0,
                water: None,
            })
        };

        // 1. 40 parked vehicles (settled, engine off)
        let classes = [
            "OffroadHatchback",
            "CivilianSedan",
            "Hatchback_02",
            "Sedan_02",
            "Offroad_02",
            "Truck_01_Covered",
            "Motorbike_01",
            "Boat_01_Orange",
        ];
        let mut parked: Vec<VehicleRuntimeState> = (0..40)
            .map(|i| {
                let cls = classes[i % classes.len()];
                let x = if cls.starts_with("Boat_") {
                    500.0 + i as f32 * 5.0
                } else {
                    6000.0 + i as f32 * 10.0
                };
                let mut v = VehicleRuntimeState::new_with_defaults(
                    100 + i as u64,
                    cls,
                    [x, 10.0, 9000.0],
                    (i as f32) * 0.15,
                );
                // Settle for 2 seconds
                for _ in 0..40 {
                    v.step_in_world(0.05, VehicleDriverInput::default(), flat_surface, |_, _| false);
                }
                v
            })
            .collect();

        // 2. 10 idling vehicles (engine on, stationary)
        let mut idling: Vec<VehicleRuntimeState> = (0..10)
            .map(|i| {
                let mut v = VehicleRuntimeState::new_with_defaults(
                    200 + i as u64,
                    classes[i % 6],
                    [7000.0 + i as f32 * 12.0, 10.0, 9000.0],
                    0.3,
                );
                v.enter_seat(900 + i as u64, Some(0));
                v.try_start_engine().unwrap();
                for _ in 0..20 {
                    v.step_in_world(0.05, VehicleDriverInput::default(), flat_surface, |_, _| false);
                }
                v
            })
            .collect();

        // 3. 10 actively driving vehicles (cars, trucks, bike, boat) on sloped terrain
        let mut driving: Vec<VehicleRuntimeState> = (0..10)
            .map(|i| {
                let cls = classes[i % classes.len()];
                let x = if cls.starts_with("Boat_") {
                    500.0 + i as f32 * 15.0
                } else {
                    8000.0 + i as f32 * 15.0
                };
                let mut v = VehicleRuntimeState::new_with_defaults(
                    300 + i as u64,
                    cls,
                    [x, 10.0, 9000.0],
                    0.2,
                );
                v.enter_seat(1000 + i as u64, Some(0));
                v.enter_seat(1100 + i as u64, Some(1));
                v.try_start_engine().unwrap();
                v
            })
            .collect();

        let drive_in = VehicleDriverInput {
            throttle: 0.9,
            steer: 0.15,
            ..Default::default()
        };

        // Benchmark parked fleet (5000 ticks * 40 = 200k vehicle-ticks)
        let parked_ticks = 5000usize;
        let t_parked = Instant::now();
        for _ in 0..parked_ticks {
            for v in &mut parked {
                let out = v.step_in_world(
                    black_box(0.05),
                    black_box(VehicleDriverInput::default()),
                    flat_surface,
                    |_, _| false,
                );
                black_box(out);
            }
        }
        let parked_ns = t_parked.elapsed().as_nanos() as f64 / (parked_ticks * parked.len()) as f64;

        // Benchmark idling fleet (5000 ticks * 10 = 50k vehicle-ticks)
        let t_idle = Instant::now();
        for _ in 0..parked_ticks {
            for v in &mut idling {
                let out = v.step_in_world(
                    black_box(0.05),
                    black_box(VehicleDriverInput::default()),
                    flat_surface,
                    |_, _| false,
                );
                black_box(out);
            }
        }
        let idle_ns = t_idle.elapsed().as_nanos() as f64 / (parked_ticks * idling.len()) as f64;

        // Benchmark driving fleet (5000 ticks * 10 = 50k vehicle-ticks, with seat_world_position)
        let t_drive = Instant::now();
        for tick in 0..parked_ticks {
            let inp = if tick % 4 == 0 {
                VehicleDriverInput {
                    throttle: 1.0,
                    steer: 0.0,
                    ..Default::default()
                }
            } else {
                drive_in
            };
            for v in &mut driving {
                v.fluids.fuel_l = 20.0;
                if v.position[2] > 9500.0 || v.position[0] > 9500.0 {
                    v.position[0] = if v.kind == VehicleKind::Boat { 500.0 } else { 8000.0 };
                    v.position[2] = 9000.0;
                }
                let out = v.step_in_world(
                    black_box(0.05),
                    black_box(inp),
                    sample_terrain,
                    |_, _| false,
                );
                black_box(out);
                black_box(v.seat_world_position(0));
                black_box(v.seat_world_position(1));
            }
        }
        let drive_ns = t_drive.elapsed().as_nanos() as f64 / (parked_ticks * driving.len()) as f64;

        // Benchmark VehicleBody::overlaps pairwise (60 bodies -> 3540 pairs * 200 = 708k checks)
        let bodies: Vec<VehicleBody> = parked
            .iter()
            .chain(idling.iter())
            .chain(driving.iter())
            .map(VehicleRuntimeState::body)
            .collect();
        let mut overlap_hits = 0usize;
        let t_ov = Instant::now();
        for _ in 0..200 {
            for (i, a) in bodies.iter().enumerate() {
                for (j, b) in bodies.iter().enumerate() {
                    if i != j && black_box(*a).overlaps(black_box(*b)) {
                        overlap_hits += 1;
                    }
                }
            }
        }
        let ov_ns = t_ov.elapsed().as_nanos() as f64
            / (200 * bodies.len() * (bodies.len() - 1)) as f64;

        // Benchmark VehicleSpec::for_classname + accepts + encode_vehicle_payload
        let spec_iters = 200_000usize;
        let t_spec = Instant::now();
        let ref_spec = VehicleSpec::for_classname("OffroadHatchback");
        for i in 0..spec_iters {
            let cls = classes[i % classes.len()];
            let sp = VehicleSpec::for_classname(black_box(cls));
            black_box(sp.seat_count);
            black_box(VehiclePartsState::accepts(black_box(&ref_spec), black_box("HatchbackDoors_Driver")));
            black_box(VehiclePartsState::accepts(black_box(&ref_spec), black_box("CarRadiator")));
        }
        let spec_ns = t_spec.elapsed().as_nanos() as f64 / spec_iters as f64;

        let t_enc = Instant::now();
        for _ in 0..spec_iters {
            black_box(encode_vehicle_payload(black_box(&parked[0])));
        }
        let enc_ns = t_enc.elapsed().as_nanos() as f64 / spec_iters as f64;

        println!(
            "VEH_BENCH parked={parked_ns:.1} ns/veh/tick | idle={idle_ns:.1} ns/veh/tick | drive+2seats={drive_ns:.1} ns/veh/tick | overlaps={ov_ns:.2} ns/pair (hits={overlap_hits}) | spec+accepts={spec_ns:.1} ns/op | encode_vh01={enc_ns:.1} ns/op"
        );
    }
}
