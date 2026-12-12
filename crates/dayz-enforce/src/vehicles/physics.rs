//! Server dynamics. Units are metres, seconds and radians. The vehicle origin
//! is the ground projection of the sprung body at rest, or the waterline.
use super::{VehicleDriverInput, VehicleKind, VehicleRuntimeState, VehicleStepOutcome};

#[derive(Clone, Copy, Debug)]
pub struct VehicleSurface {
    pub bed: f32,
    pub water: Option<f32>,
}

impl VehicleSurface {
    fn depth(self) -> f32 {
        (self.water.unwrap_or(self.bed) - self.bed).max(0.)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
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
}

#[derive(Clone, Copy, Debug)]
pub struct VehicleBody {
    pub position: [f32; 3],
    pub yaw: f32,
    pub half_width: f32,
    pub half_length: f32,
}

impl VehicleBody {
    fn point(self, side: f32, forward: f32) -> [f32; 3] {
        let (s, c) = self.yaw.sin_cos();
        [
            self.position[0] + side * c + forward * s,
            self.position[1],
            self.position[2] - side * s + forward * c,
        ]
    }

    /// Sweep both bumpers, including the outside corners on a turn.
    pub fn blocked(self, next: Self, mut hits: impl FnMut([f32; 3], [f32; 3]) -> bool) -> bool {
        for end in [-self.half_length, self.half_length] {
            for side in [-self.half_width, 0., self.half_width] {
                if hits(self.point(side, end), next.point(side, end)) {
                    return true;
                }
            }
        }
        false
    }

    /// Separating axes of both oriented footprints.
    pub fn overlaps(self, other: Self) -> bool {
        let [x, y, z] = std::array::from_fn(|i| self.position[i] - other.position[i]);
        if y.abs() > 1.8 || x.abs() > 9. || z.abs() > 9. {
            return false;
        }
        let (s, c) = (self.yaw - other.yaw).sin_cos();
        for (a, b) in [(self, other), (other, self)] {
            let (sa, ca) = a.yaw.sin_cos();
            if (x * ca - z * sa).abs()
                >= a.half_width + c.abs() * b.half_width + s.abs() * b.half_length
                || (x * sa + z * ca).abs()
                    >= a.half_length + c.abs() * b.half_length + s.abs() * b.half_width
            {
                return false;
            }
        }
        true
    }
}

impl VehicleRuntimeState {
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
        let before = self.body();
        let mut out = VehicleStepOutcome {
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
        if !dt.is_finite() || dt <= 0. {
            return out;
        }
        let dt = dt.min(0.25);
        if self.driver_oid().is_none() {
            input = VehicleDriverInput::default();
            self.suspension.manual = false;
        }
        let axis = |x: f32| if x.is_finite() { x.clamp(-1., 1.) } else { 0. };
        input.throttle = axis(input.throttle).max(0.);
        input.brake = axis(input.brake).max(0.);
        input.steer = axis(input.steer);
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
        let steps = (dt * 60.).ceil() as u32;
        let h = dt / steps as f32;
        for _ in 0..steps {
            let body = self.body();
            let Some(center) = sample(body.position[0], body.position[2]) else {
                self.speed_ms = 0.;
                self.velocity = [0.; 3];
                break;
            };
            let boat = self.kind == VehicleKind::Boat;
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
            let (grip, grade) = if boat {
                let floating = center.depth() > 0.2;
                self.position[1] = center.water.unwrap_or(center.bed).max(center.bed);
                self.pitch = 0.;
                self.roll = 0.;
                if !floating && self.engine_on {
                    self.stop_engine();
                }
                (if floating { 1. } else { 0. }, 0.)
            } else {
                self.suspension_step(h, center, &sample, &mut out)
            };
            if out.crash_severity > 0 {
                break;
            }
            let old_speed = self.speed_ms;
            let turn = self.drive(h, input, grip, grade);
            let mut next = self.body();
            next.yaw = (next.yaw + h * turn).rem_euclid(std::f32::consts::TAU);
            let (s, c) = next.yaw.sin_cos();
            self.velocity = [
                s * self.speed_ms,
                self.suspension.vertical_speed,
                c * self.speed_ms,
            ];
            for (i, k) in [0, 2].into_iter().enumerate() {
                let delta = self.velocity[k] * h + self.suspension.residual[i];
                next.position[k] += delta;
                self.suspension.residual[i] = delta - (next.position[k] - body.position[k]);
            }
            if self.speed_ms != 0. {
                let end = self.speed_ms.signum() * body.half_length;
                let obstruction = [-body.half_width, 0., body.half_width]
                    .into_iter()
                    .any(|side| {
                        let p = next.point(side, end);
                        let Some(surface) = sample(p[0], p[2]) else {
                            return true;
                        };
                        if boat {
                            return surface.depth() < 0.15 && center.depth() > 0.2;
                        }
                        let old = body.point(side, end);
                        let rise =
                            surface.bed - sample(old[0], old[2]).map_or(center.bed, |g| g.bed);
                        rise > 0.32 + (p[0] - old[0]).hypot(p[2] - old[2])
                    });
                if obstruction || blocked(body, next) {
                    self.impact(self.speed_ms.abs().max(old_speed.abs()), &mut out);
                    if boat && obstruction && self.engine_on {
                        self.stop_engine();
                    }
                    break;
                }
            }
            self.position = next.position;
            self.yaw = next.yaw;
        }
        out.moved =
            self.position != before.position || self.orientation_matrix() != out.orientation;
        out.orientation = self.orientation_matrix();
        out.netsync_dirty |= prev
            != (
                self.brakes_pressed,
                self.horn_mode,
                self.last_engine_sound_state,
                self.push_sound_active,
            );
        out
    }

    fn suspension_step(
        &mut self,
        dt: f32,
        center: VehicleSurface,
        sample: &impl Fn(f32, f32) -> Option<VehicleSurface>,
        out: &mut VehicleStepOutcome,
    ) -> (f32, f32) {
        let b = self.body();
        let bike = self.kind == VehicleKind::Motorbike;
        let track = if bike { 0. } else { b.half_width * 0.85 };
        let axle = b.half_length * 0.66;
        let travel = if self.kind == VehicleKind::Truck {
            0.38
        } else {
            0.24
        };
        let omega = if self.kind == VehicleKind::Truck {
            9.
        } else {
            13.
        };
        let mut lift = 0.;
        let mut grip = 0.;
        let mut beds = [0.; 4];
        self.suspension.contacts = 0;
        for (i, health) in self.parts.wheel_healths.iter().enumerate() {
            let side = if i % 2 == 0 { -track } else { track };
            let forward = if i < self.spec.wheel_count / 2 {
                axle
            } else {
                -axle
            };
            let p = b.point(side, forward);
            let ground = sample(p[0], p[2]).unwrap_or(center);
            let gap =
                b.position[1] + side * self.roll.sin() - forward * self.pitch.sin() - ground.bed;
            self.suspension.compression[i] = (-gap).clamp(-travel, travel);
            // Independent spring support. A ruined tyre rests on its rim,
            // with reduced ride height and no drive force.
            let rim_drop = if *health <= 0.05 { travel * 0.65 } else { 0. };
            let compression = self.suspension.compression[i] - rim_drop;
            if gap + rim_drop <= travel {
                lift += (9.81 + compression * omega * omega
                    - 1.6 * omega * self.suspension.vertical_speed)
                    .max(0.);
            }
            if gap <= travel && *health > 0.05 {
                self.suspension.contacts |= 1 << i;
                grip += health.clamp(0.2, 1.) * (1. - ground.depth() * 0.7).max(0.15);
            }
            beds[i] = ground.bed - rim_drop;
        }
        let (front, rear, cross) = if bike {
            (beds[0], beds[1], 0.)
        } else {
            (
                (beds[0] + beds[1]) * 0.5,
                (beds[2] + beds[3]) * 0.5,
                ((beds[1] + beds[3] - beds[0] - beds[2]) * 0.5).atan2(2. * track),
            )
        };
        let grade = (front - rear).atan2(2. * axle).clamp(-0.75, 0.75);
        let target = ((front + rear) * 0.5).max(center.bed - travel);
        let gap = self.position[1] - target;
        let vy = &mut self.suspension.vertical_speed;
        if lift <= 0. && gap > travel {
            *vy -= 9.81 * dt;
        } else {
            let acceleration = (lift / self.spec.wheel_count as f32 - 9.81).min(60.);
            let landing = -*vy;
            *vy += acceleration * dt;
            self.pitch += (-grade - self.pitch) * (omega * dt);
            if !bike {
                self.roll += (cross.clamp(-0.6, 0.6) - self.roll) * (omega * dt);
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
        (grip / self.spec.wheel_count as f32, grade.sin())
    }

    fn drive(&mut self, dt: f32, input: VehicleDriverInput, grip: f32, grade: f32) -> f32 {
        let spec = &self.spec;
        let boat = self.kind == VehicleKind::Boat;
        let speed = self.speed_ms;
        let manual = self.suspension.manual;
        // Reverse, neutral, then forward ratios. Each ratio sets both the
        // wheel torque and the road speed at engine redline.
        let redline = |gear: i8| match gear {
            0 => spec.max_reverse_ms,
            1 => 0.,
            _ => {
                spec.max_speed_ms
                    * (0.16 + 0.84 * f32::from(gear - 1) / f32::from(spec.forward_gears))
            }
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
        let revs = if ratio > 0. {
            speed.abs() / ratio
        } else {
            pedal
        };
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
            0.13 + 0.006 * speed.abs()
        } else {
            0.025 + 0.0018 * speed.abs()
        };
        let mut resistance = drag * speed.abs();
        if grip > 0. {
            resistance += 0.12;
        } else if boat || self.suspension.contacts != 0 || self.suspension.flooded {
            resistance += 4.;
        }
        if input.handbrake || self.driver_oid().is_none() {
            resistance += spec.brake_decel_ms2 * grip;
        } else if braking {
            resistance += spec.brake_decel_ms2 * grip * brake;
        }
        let free = speed + accel * dt;
        self.speed_ms = (free.signum() * (free.abs() - resistance * dt).max(0.))
            .clamp(-spec.max_reverse_ms, spec.max_speed_ms);
        let turn = input.steer
            * grip
            * self.speed_ms.signum()
            * (spec.turn_rate_rad_s * (self.speed_ms.abs() / 5.).min(1.))
                .min(9.0 / self.speed_ms.abs().max(1.));
        if self.kind == VehicleKind::Motorbike {
            let lean = -(turn * self.speed_ms / 9.81).atan();
            self.roll += (lean - self.roll) * dt * 8.;
        }
        turn
    }

    fn impact(&mut self, speed: f32, out: &mut VehicleStepOutcome) {
        self.velocity = [0.; 3];
        self.speed_ms = 0.;
        self.suspension.residual = [0.; 2];
        if speed < 5. {
            return;
        }
        let heavy = speed >= 15.;
        out.crash_severity = if heavy { 2 } else { 1 };
        out.netsync_dirty = true;
        let loss = (speed * speed / 900.).clamp(0.05, 1.);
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
}
