//! Mission-driven world events. All timers use the server's monotonic clock.
use dayz_config::{
    events_xml::{EventDef, EventsConfig},
    mission_economy::{EventSite, GroupChild, MissionEconomy},
    spawnable_types::SpawnableTypesConfig,
    types_xml::{ItemTypeEntry, TypesDatabase},
};
use dayz_world::{
    CeLootSpawner, EntityKind, NetId, NetworkObjectSpec, TerrainHeightfield, WorldBounds,
    WorldReplicationRuntime,
};
use std::collections::HashMap;

// The mission files do not specify warning duration or dynamic cloud dimensions.
pub const STRIKE_WARNING_SECS: u64 = 30;
const DYNAMIC_GAS_RADIUS_M: f32 = 120.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynamicEventKind {
    HeliCrash,
    Convoy,
    Train,
    PoliceCar,
    ContaminatedZone,
    Planks,
}

impl DynamicEventKind {
    fn classify(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        if name.contains("helicrash") {
            Some(Self::HeliCrash)
        } else if name.contains("convoy") {
            Some(Self::Convoy)
        } else if name.contains("train") {
            Some(Self::Train)
        } else if name.contains("policecar") || name.contains("policesituation") {
            Some(Self::PoliceCar)
        } else if name.contains("contaminated") || name.contains("artillery") {
            Some(Self::ContaminatedZone)
        } else if name.contains("itemplanks") {
            Some(Self::Planks)
        } else {
            None
        }
    }
}

#[derive(Debug)]
pub struct DynamicWorldEvent {
    pub id: u64,
    pub event_name: String,
    pub kind: DynamicEventKind,
    pub position: [f32; 3],
    pub radius_m: f32,
    pub entity_net_ids: Vec<NetId>,
    above: f32,
    below: f32,
    expires: Option<u64>,
    impact_ms: u64,
    pending_shape: Option<String>,
    cleanup: f32,
    restock_ms: u64,
}

impl DynamicWorldEvent {
    pub fn exposes(&self, p: [f32; 3]) -> bool {
        self.kind == DynamicEventKind::ContaminatedZone
            && self.pending_shape.is_none()
            && (p[1] - self.position[1]) <= self.above
            && (self.position[1] - p[1]) <= self.below
            && distance_sq(p, self.position) <= self.radius_m * self.radius_m
    }
}

fn distance_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[2] - b[2]).powi(2)
}

fn object(class: &str, position: [f32; 3], yaw: f32, kind: EntityKind) -> NetworkObjectSpec {
    let (s, c) = yaw.sin_cos();
    NetworkObjectSpec {
        kind,
        shape: class.into(),
        position,
        orientation: [c, 0., -s, 0., 1., 0., s, 0., c],
        local: false,
        ..Default::default()
    }
}

#[derive(Default, Debug)]
pub struct EventChanges {
    pub loot: Vec<NetId>,
    pub removed: Vec<NetId>,
    pub warnings: Vec<[f32; 3]>,
    pub heli_crashes: Vec<[f32; 3]>,
    pub contaminations: Vec<[f32; 3]>,
    pub changed: bool,
}

#[derive(Default, Debug)]
pub struct EventScheduler {
    active: Vec<DynamicWorldEvent>,
    cooldowns: HashMap<String, Vec<u64>>,
    rotations: HashMap<String, u64>,
    next_id: u64,
    pub expired_total: u64,
    initialized: bool,
    definitions: Vec<(DynamicEventKind, EventDef)>,
    loot: Vec<ItemTypeEntry>,
}

impl EventScheduler {
    pub fn new(events: &EventsConfig, types: &TypesDatabase) -> Self {
        let definitions = events
            .active_events()
            .filter_map(|ev| Some((DynamicEventKind::classify(&ev.name)?, ev.clone())))
            .collect();
        let loot = types
            .entries()
            .iter()
            .filter(|t| t.nominal > 0 && !t.flags.crafted)
            .cloned()
            .collect();
        Self {
            definitions,
            loot,
            ..Self::default()
        }
    }

    pub fn iter(&self) -> std::slice::Iter<'_, DynamicWorldEvent> {
        self.active.iter()
    }
    pub fn len(&self) -> usize {
        self.active.len()
    }
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub fn in_gas(&self, mission: &MissionEconomy, p: [f32; 3]) -> bool {
        self.active.iter().any(|e| e.exposes(p))
            && !mission.underground.iter().any(|t| t.contains(p))
    }

    /// Move a joining character out of an active strike using mission safe positions.
    pub fn safe_login(
        &self,
        mission: &MissionEconomy,
        pos: [f32; 3],
        terrain: Option<&TerrainHeightfield>,
    ) -> Option<[f32; 3]> {
        if !self.in_gas(mission, pos) {
            return None;
        }
        mission
            .safe_positions
            .iter()
            .filter_map(|&[x, z]| {
                let y = match terrain {
                    Some(tf) => tf.height_at(x, z).ok()?,
                    None => pos[1],
                };
                let candidate = [x, y, z];
                (!self.in_gas(mission, candidate)).then_some(candidate)
            })
            .min_by(|a, b| distance_sq(*a, pos).total_cmp(&distance_sq(*b, pos)))
    }

    fn seed_areas(
        &mut self,
        mission: &MissionEconomy,
        world: &mut WorldReplicationRuntime,
        terrain: Option<&TerrainHeightfield>,
        now: u64,
        changes: &mut EventChanges,
    ) {
        if !self.initialized {
            self.initialized = true;
            for area in &mission.areas {
                if !area.class.to_ascii_lowercase().contains("contaminated") {
                    continue;
                }
                let mut pos = area.position;
                if pos[1] == 0.
                    && let Some(tf) = terrain
                {
                    let Ok(h) = tf.height_at(pos[0], pos[2]) else {
                        continue;
                    };
                    pos[1] = h;
                }
                let Ok(nid) = world.spawn_world_object(
                    object(&area.class, pos, 0., EntityKind::Building),
                    now,
                ) else {
                    continue;
                };
                self.next_id += 1;
                self.active.push(DynamicWorldEvent {
                    id: self.next_id,
                    event_name: area.name.clone(),
                    kind: DynamicEventKind::ContaminatedZone,
                    position: pos,
                    radius_m: area.radius,
                    above: area.above,
                    below: area.below,
                    entity_net_ids: vec![nid],
                    expires: None,
                    impact_ms: 0,
                    pending_shape: None,
                    cleanup: 0.,
                    restock_ms: 0,
                });
                changes.changed = true;
            }
        }
    }

    fn advance(
        &mut self,
        world: &mut WorldReplicationRuntime,
        players: &[[f32; 3]],
        now: u64,
        changes: &mut EventChanges,
    ) {
        self.active.retain_mut(|e| {
            // Spawned roots have no inventory location until the first move. A
            // player can pick up and drop loot between successive event ticks.
            e.entity_net_ids.retain(|&id| {
                world.item_location(id).is_none()
                    && world
                        .registry()
                        .get(id)
                        .is_some_and(|o| o.is_active() && o.parent_net_id.is_none())
            });
            let expired = e.expires.is_some_and(|t| now >= t);
            if expired
                && !players
                    .iter()
                    .any(|p| distance_sq(*p, e.position) < e.cleanup * e.cleanup)
            {
                for &id in &e.entity_net_ids {
                    world.despawn_loot_tree(id, &mut changes.removed);
                }
                self.expired_total += 1;
                self.cooldowns
                    .entry(e.event_name.clone())
                    .or_default()
                    .push(now.saturating_add(e.restock_ms));
                changes.changed = true;
                return false;
            }
            if now >= e.impact_ms
                && let Some(class) = e.pending_shape.as_ref()
                && let Ok(id) = world.spawn_world_object(
                    object(class, e.position, 0., EntityKind::Building),
                    now,
                )
            {
                e.entity_net_ids.push(id);
                e.pending_shape = None;
                if e.kind == DynamicEventKind::ContaminatedZone {
                    changes.contaminations.push(e.position);
                }
                changes.changed = true;
            }
            true
        });
    }

    pub fn tick(
        &mut self,
        mission: &MissionEconomy,
        world: &mut WorldReplicationRuntime,
        terrain: Option<&TerrainHeightfield>,
        world_size: f32,
        players: &[[f32; 3]],
        now: u64,
    ) -> EventChanges {
        let bounds = terrain
            .map(TerrainHeightfield::world_bounds)
            .unwrap_or(WorldBounds {
                min_x: 0.,
                min_z: 0.,
                max_x: world_size,
                max_z: world_size,
                cell_size: 0.,
                columns: 0,
                rows: 0,
            });
        self.tick_in_bounds(mission, world, terrain, bounds, players, now)
    }

    pub fn tick_in_bounds(
        &mut self,
        mission: &MissionEconomy,
        world: &mut WorldReplicationRuntime,
        terrain: Option<&TerrainHeightfield>,
        bounds: WorldBounds,
        players: &[[f32; 3]],
        now: u64,
    ) -> EventChanges {
        let mut changes = EventChanges::default();
        self.seed_areas(mission, world, terrain, now, &mut changes);
        self.advance(world, players, now, &mut changes);
        let mut event_counts = HashMap::<String, u32>::new();
        for id in self.active.iter().flat_map(|e| &e.entity_net_ids) {
            if let Some(o) = world.registry().get(*id)
                && o.kind == EntityKind::Item
                && o.is_active()
                && o.parent_net_id.is_none()
            {
                *event_counts.entry(o.shape.clone()).or_default() += 1;
            }
        }
        let mut spawn = EventSpawn {
            world,
            terrain,
            loot: &self.loot,
            event_counts,
            changes: &mut changes,
            now,
        };
        for (kind, ev) in &self.definitions {
            let cooldowns = self.cooldowns.entry(ev.name.clone()).or_default();
            cooldowns.retain(|&until| now < until);
            let count = self
                .active
                .iter()
                .filter(|e| e.expires.is_some() && e.event_name == ev.name)
                .count();
            // Parent-limited events can specify only min/max, with a zero nominal.
            let target = if ev.limit == "parent" && ev.nominal == 0 {
                ev.min
            } else {
                ev.nominal
            };
            let target = if ev.max > 0 && ev.limit == "parent" {
                target.min(ev.max)
            } else {
                target
            };
            for _ in (count + cooldowns.len())..target.min(1024) as usize {
                let rotation = self.rotations.entry(ev.name.clone()).or_default();
                let sequence = *rotation;
                *rotation += 1;
                self.next_id += 1;
                let id = self.next_id;
                let Some((site, pos)) = choose_site(
                    mission,
                    ev,
                    &self.active,
                    players,
                    terrain,
                    bounds,
                    sequence,
                ) else {
                    break;
                };
                let Some(members) = event_members(mission, ev, &site, sequence) else {
                    break;
                };
                let event = spawn.spawn(id, *kind, ev, &site, pos, members);
                if event.entity_net_ids.is_empty() && event.pending_shape.is_none() {
                    break;
                }
                self.active.push(event);
                spawn.changes.changed = true;
            }
        }
        changes
    }
}

fn event_members(
    mission: &MissionEconomy,
    ev: &EventDef,
    site: &EventSite,
    sequence: u64,
) -> Option<Vec<GroupChild>> {
    if let Some(name) = &site.group {
        return mission.groups.get(name).cloned();
    }
    let total: u64 = ev.children.iter().map(|c| u64::from(c.min.max(1))).sum();
    if total == 0 {
        return None;
    }
    let mut choice = sequence % total;
    let child = ev.children.iter().find(|child| {
        let weight = u64::from(child.min.max(1));
        if choice < weight {
            true
        } else {
            choice -= weight;
            false
        }
    })?;
    Some(vec![GroupChild {
        class: child.type_name.clone(),
        offset: [0.; 3],
        angle_deg: 0.,
        loot_min: child.loot_min,
        loot_max: child.loot_max,
        deloot: true,
    }])
}

struct EventSpawn<'a> {
    world: &'a mut WorldReplicationRuntime,
    terrain: Option<&'a TerrainHeightfield>,
    loot: &'a [ItemTypeEntry],
    event_counts: HashMap<String, u32>,
    changes: &'a mut EventChanges,
    now: u64,
}

impl EventSpawn<'_> {
    fn spawn(
        &mut self,
        id: u64,
        kind: DynamicEventKind,
        ev: &EventDef,
        site: &EventSite,
        pos: [f32; 3],
        members: Vec<GroupChild>,
    ) -> DynamicWorldEvent {
        let now = self.now;
        let gas = kind == DynamicEventKind::ContaminatedZone;
        let strike = gas
            && members.iter().any(|m| {
                m.class.to_ascii_lowercase().contains("dynamic")
                    || ev.name.to_ascii_lowercase().contains("artillery")
            });
        let impact_ms = now.saturating_add(if strike {
            STRIKE_WARNING_SECS * 1000
        } else {
            0
        });
        let mut event = DynamicWorldEvent {
            id,
            event_name: ev.name.clone(),
            kind,
            position: pos,
            radius_m: if gas {
                if strike {
                    DYNAMIC_GAS_RADIUS_M
                } else {
                    (ev.cleanup_radius as f32).clamp(25., 250.)
                }
            } else {
                0.
            },
            above: 25.,
            below: 10.,
            entity_net_ids: Vec::new(),
            expires: Some(impact_ms.saturating_add(u64::from(ev.lifetime.max(1)) * 1000)),
            impact_ms,
            pending_shape: None,
            cleanup: if gas { 0. } else { ev.cleanup_radius as f32 },
            restock_ms: u64::from(ev.restock) * 1000,
        };
        let yaw = site.angle_deg.to_radians();
        let (sin, cos) = yaw.sin_cos();
        for m in members {
            if strike {
                event.pending_shape = Some(m.class);
                self.changes.warnings.push(pos);
                break;
            }
            let [x, y, z] = m.offset;
            let center = [
                pos[0] + cos * x + sin * z,
                pos[1] + y,
                pos[2] - sin * x + cos * z,
            ];
            let spec = object(
                &m.class,
                center,
                yaw + m.angle_deg.to_radians(),
                if kind == DynamicEventKind::Planks {
                    EntityKind::Item
                } else {
                    EntityKind::Building
                },
            );
            let Ok(anchor) = self.world.spawn_world_object(spec, now) else {
                continue;
            };
            if event.entity_net_ids.is_empty() {
                match kind {
                    DynamicEventKind::HeliCrash => self.changes.heli_crashes.push(pos),
                    DynamicEventKind::ContaminatedZone => self.changes.contaminations.push(pos),
                    _ => {}
                }
            }
            event.entity_net_ids.push(anchor);
            if gas || m.loot_max == 0 || m.loot_max < m.loot_min {
                continue;
            }
            let usage = if kind == DynamicEventKind::PoliceCar {
                "Police"
            } else {
                "Military"
            };
            let pool: Vec<_> = self
                .loot
                .iter()
                .filter(|t| {
                    t.flags.deloot == m.deloot
                        && (t.usages.is_empty()
                            || t.usages.iter().any(|u| u.eq_ignore_ascii_case(usage)))
                })
                .collect();
            if pool.is_empty() {
                continue;
            }
            let mut seed = anchor.raw().wrapping_mul(0x9e3779b97f4a7c15);
            let count = (u64::from(m.loot_min)
                + seed % (1 + u64::from(m.loot_max) - u64::from(m.loot_min)))
            .min(256);
            for i in 0..count {
                let first = seed.wrapping_add(i) as usize % pool.len();
                let Some(item) = pool.iter().cycle().skip(first).take(pool.len()).find(|t| {
                    self.event_counts.get(&t.name).copied().unwrap_or_default() < t.nominal
                }) else {
                    break;
                };
                let angle = yaw + std::f32::consts::TAU * i as f32 / count as f32;
                let x = center[0] + angle.cos() * 3.;
                let z = center[2] + angle.sin() * 3.;
                let y = self
                    .terrain
                    .and_then(|t| t.height_at(x, z).ok())
                    .unwrap_or(center[1]);
                let spec = object(&item.name, [x, y, z], angle, EntityKind::Item);
                if let Ok(nid) = self.world.spawn_world_object(spec, now) {
                    CeLootSpawner::apply_quant_range(
                        self.world,
                        nid,
                        item.quantmin,
                        item.quantmax,
                        &mut seed,
                        now,
                    );
                    event.entity_net_ids.push(nid);
                    *self.event_counts.entry(item.name.clone()).or_default() += 1;
                    self.changes.loot.push(nid);
                }
            }
        }
        event
    }
}

fn choose_site(
    mission: &MissionEconomy,
    ev: &EventDef,
    active: &[DynamicWorldEvent],
    players: &[[f32; 3]],
    terrain: Option<&TerrainHeightfield>,
    bounds: WorldBounds,
    sequence: u64,
) -> Option<(EventSite, [f32; 3])> {
    let configured = mission.sites.get(&ev.name);
    if configured.is_none() && !mission.sites.is_empty() && ev.position == "fixed" {
        return None;
    }
    for i in 0..configured.map_or(16, Vec::len) {
        let site = if let Some(sites) = configured {
            sites[(sequence as usize + i) % sites.len()].clone()
        } else {
            let n = (sequence + 1 + i as u64) as f64
                + f64::from(ev.name.bytes().map(u32::from).sum::<u32>());
            EventSite {
                x: bounds.min_x + bounds.width() * (0.1 + 0.8 * (n * 0.618034).fract() as f32),
                z: bounds.min_z + bounds.depth() * (0.1 + 0.8 * (n * 0.414214).fract() as f32),
                ..Default::default()
            }
        };
        if !bounds.contains(site.x, site.z) {
            continue;
        }
        if let Some(name) = &site.group
            && mission.groups.get(name).is_none_or(Vec::is_empty)
        {
            continue;
        }
        let y = if let Some(tf) = terrain {
            let Ok(h) = tf.height_at(site.x, site.z) else {
                continue;
            };
            if h <= 0. && site.y.is_none_or(|y| y == -1.) {
                continue;
            }
            site.y.filter(|y| *y != -1.).unwrap_or(h)
        } else {
            site.y.filter(|y| *y != -1.).unwrap_or(0.)
        };
        let pos = [site.x, y, site.z];
        if players
            .iter()
            .any(|p| distance_sq(*p, pos) < (ev.safe_radius as f32).powi(2))
            || active
                .iter()
                .any(|e| distance_sq(e.position, pos) < (ev.distance_radius.max(1) as f32).powi(2))
        {
            continue;
        }
        return Some((site, pos));
    }
    None
}

/// Damage in spawnabletypes overrides the global normalized damage interval.
pub fn initialize_condition(
    world: &mut WorldReplicationRuntime,
    id: NetId,
    mission: &MissionEconomy,
    spawnable: &SpawnableTypesConfig,
    now: u64,
) -> Option<f32> {
    let obj = world.registry().get(id)?;
    let def = spawnable.get(&obj.shape);
    let min = def
        .and_then(|d| d.damage_min)
        .unwrap_or_else(|| mission.global("LootDamageMin", 0.))
        .clamp(0., 1.);
    let max = def
        .and_then(|d| d.damage_max)
        .unwrap_or_else(|| mission.global("LootDamageMax", min))
        .clamp(min, 1.);
    let roll = (obj.object_id.wrapping_mul(0x9e3779b97f4a7c15) >> 40) as f32 / 16777216.;
    let health = (1. - (min + roll * (max - min))).clamp(0., 1.);
    if health < 1. {
        let (level, ruined) = dayz_enforce::combat::health_level_0_to_4(health, 1.);
        world.set_entity_health(id, level, ruined, now).ok()?;
    }
    world.set_item_wetness(id, 0.);
    Some(health)
}
