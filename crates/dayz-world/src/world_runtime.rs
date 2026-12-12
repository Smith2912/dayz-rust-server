//! Multi-client `WorldReplicationRuntime` combining `NetIdAllocator`, `ObjectIdAllocator`,
//! `EntityRegistry`, `SpatialGrid`, per-client `ClientBubble`, and outbound Stage 5 packets.

use crate::bubble::{BubbleError, ClientBubble, DEFAULT_BUBBLE_RADIUS, SpatialGrid};
use crate::entity::{
    EntityError, EntityKind, EntityLifecycle, EntityRegistry, MIN_SERVER_STATE_FOR_CREATE,
    NetworkObject, NetworkObjectSpec,
};
use crate::net_id::NetId;
use crate::replication_wire::{
    BuildingDoorState, CreateBuildingMsg, CreateDayZCreatureMsg, CreateDayZPlayerMsg,
    CreateEntityAiMsg, CreateTransportMsg, CreateVehicleMsg, CreateWeaponMsg, DOOR_STATE_CLOSED,
    DOOR_STATE_OPEN, DeleteObjectMsg, MSG_UPDATE_DAYZ_PLAYER, MSG_UPDATE_POSITION_VEHICLE,
    ReplicationMessage, SelectPlayerMsg, UpdateBuildingMsg, UpdateDayZCreatureMsg,
    UpdateEntityAiIncrementalMsg, UpdateEntityAiMsg, UpdateInventoryItemMsg, UpdatePersonMsg,
    UpdateVehicleMsg, is_firearm_weapon_class,
};
use crate::terrain::{TerrainError, TerrainHeightfield};
use crate::wire_codec::{
    CreateLocation, CreatureAgrKind, ItemNetSyncLayout, PLAYER_UPDATE_STATE_BYTES, WireError,
    encode_attachment_create_location, encode_create_location,
    encode_dayz_player_update_state_array, encode_ground_create_location,
    encode_var_quantity_script_sync_for_layout, quat_from_matrix3, write_byte_array, write_float,
    write_matrix3, write_presence_mask_u64, write_uleb128_u32, write_uleb128_u64, write_vec3,
};
use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug)]
pub enum WorldRuntimeError {
    ClientAlreadyRegistered(u32),
    ClientNotFound(u32),
    PlayerAlreadySpawned(u32),
    Entity(EntityError),
    Bubble(BubbleError),
    Terrain(TerrainError),
    Wire(WireError),
}

impl fmt::Display for WorldRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientAlreadyRegistered(dpnid) => {
                write!(f, "client {dpnid} is already registered")
            }
            Self::ClientNotFound(dpnid) => write!(f, "client {dpnid} is not registered"),
            Self::PlayerAlreadySpawned(dpnid) => {
                write!(f, "client {dpnid} already controls a spawned player")
            }
            Self::Entity(e) => write!(f, "entity error: {e}"),
            Self::Bubble(e) => write!(f, "bubble error: {e}"),
            Self::Terrain(e) => write!(f, "terrain error: {e}"),
            Self::Wire(e) => write!(f, "wire encoding error: {e}"),
        }
    }
}

impl std::error::Error for WorldRuntimeError {}

impl From<EntityError> for WorldRuntimeError {
    fn from(value: EntityError) -> Self {
        Self::Entity(value)
    }
}

impl From<BubbleError> for WorldRuntimeError {
    fn from(value: BubbleError) -> Self {
        Self::Bubble(value)
    }
}

impl From<TerrainError> for WorldRuntimeError {
    fn from(value: TerrainError) -> Self {
        Self::Terrain(value)
    }
}

impl From<WireError> for WorldRuntimeError {
    fn from(value: WireError) -> Self {
        Self::Wire(value)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSpawnRequest {
    pub full_name: String,
    pub face: String,
    pub position: [f32; 3],
    pub yaw_radians: f32,
    pub stance: i32,
    pub snap_to_terrain: bool,
}

impl Default for PlayerSpawnRequest {
    fn default() -> Self {
        Self {
            full_name: "Survivor".to_owned(),
            face: "SurvivorM_Mirek".to_owned(),
            position: [6500.0, 0.0, 2400.0],
            yaw_radians: 0.0,
            stance: 0,
            snap_to_terrain: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnedPlayerResult {
    pub net_id: NetId,
    pub object_id: u64,
    pub position: [f32; 3],
    pub create_player_packet: Vec<u8>,
    pub select_player_packet: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClientOutboundBatch {
    pub dpnid: u32,
    pub refreshed: bool,
    pub entered: Vec<NetId>,
    pub left: Vec<NetId>,
    pub reliable_packets: Vec<Vec<u8>>,
    pub unreliable_packets: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct ClientReplicationState {
    dpnid: u32,
    bubble: ClientBubble,
    player_net_id: Option<NetId>,
    player_object_id: Option<u64>,
    dirty_entities_seen: HashMap<NetId, u64>,
    replication_ready: bool,
}

#[derive(Debug, Clone)]
struct PlayerProfile {
    dpnid: u32,
    full_name: String,
    face: String,
    heading: f32,
    stance: i32,
}

#[derive(Debug, Clone, Copy)]
struct DirtyEntitySlice {
    net_id: NetId,
    revision: u64,
    unreliable_offset: usize,
    unreliable_len: usize,
    reliable_offset: usize,
    reliable_len: usize,
}

/// Replicated `m_VarQuantity` state for an `EntityKind::Item` tracked in [`WorldReplicationRuntime`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemQuantityState {
    pub quantity: f32,
    pub quantity_init: f32,
    pub quantity_min: f32,
    pub quantity_max: f32,
    pub has_food_stage: bool,
    pub layout: ItemNetSyncLayout,
}

impl ItemQuantityState {
    pub const fn new(
        quantity_init: f32,
        quantity_min: f32,
        quantity_max: f32,
        has_food_stage: bool,
    ) -> Self {
        let layout = if has_food_stage {
            ItemNetSyncLayout::EdibleFoodStage
        } else {
            ItemNetSyncLayout::EdibleNoFoodStage
        };
        Self {
            quantity: quantity_init,
            quantity_init,
            quantity_min,
            quantity_max,
            has_food_stage,
            layout,
        }
    }

    pub const fn with_layout(
        quantity_init: f32,
        quantity_min: f32,
        quantity_max: f32,
        layout: ItemNetSyncLayout,
    ) -> Self {
        Self {
            quantity: quantity_init,
            quantity_init,
            quantity_min,
            quantity_max,
            has_food_stage: matches!(layout, ItemNetSyncLayout::EdibleFoodStage),
            layout,
        }
    }

    #[inline]
    pub fn is_non_default(&self) -> bool {
        (self.quantity - self.quantity_init).abs() > 0.05
    }

    #[inline]
    pub fn encode_script_sync(&self) -> Vec<u8> {
        encode_var_quantity_script_sync_for_layout(
            self.quantity,
            self.quantity_min,
            self.quantity_max,
            self.layout,
        )
    }
}

/// Retail DayZ `1.30.164423` `CfgVehicles` `varQuantity*` & `Edible_Base::HasFoodStage` defaults.
pub fn default_item_quantity_for_classname(classname: &str) -> Option<ItemQuantityState> {
    let low = classname.trim().to_ascii_lowercase();
    if low.is_empty() {
        return None;
    }
    if low == "apple" {
        return Some(ItemQuantityState::with_layout(
            125.0,
            0.0,
            125.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "pear" {
        return Some(ItemQuantityState::with_layout(
            150.0,
            0.0,
            150.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "plum" {
        return Some(ItemQuantityState::with_layout(
            75.0,
            0.0,
            75.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "tomato" || low == "greenbellpepper" || low.contains("mushroom") {
        return Some(ItemQuantityState::with_layout(
            100.0,
            0.0,
            100.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "zucchini" || low == "potato" {
        return Some(ItemQuantityState::with_layout(
            150.0,
            0.0,
            150.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low == "pumpkin" || low == "slicedpumpkin" {
        return Some(ItemQuantityState::with_layout(
            200.0,
            0.0,
            200.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if low.ends_with("steakmeat")
        || low.ends_with("filletmeat")
        || low == "chickenbreastmeat"
        || low == "harelegmeat"
        || low == "lard"
    {
        return Some(ItemQuantityState::with_layout(
            250.0,
            0.0,
            250.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    if matches!(low.as_str(), "carp" | "mackerel" | "sardines" | "smallguts" | "guts") {
        return Some(ItemQuantityState::with_layout(
            200.0,
            0.0,
            200.0,
            ItemNetSyncLayout::EdibleFoodStage,
        ));
    }
    // Unopened food cans have `HasQuantity() == false` in retail `gear_food.pbo`.
    if matches!(
        low.as_str(),
        "tacticalbaconcan_opened"
            | "bakedbeanscan_opened"
            | "peachescan_opened"
            | "spaghettican_opened"
            | "unknownfoodcan_opened"
    ) {
        return Some(ItemQuantityState::with_layout(
            400.0,
            0.0,
            400.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "sardinescan_opened" {
        return Some(ItemQuantityState::with_layout(
            100.0,
            0.0,
            100.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "tunacan_opened" {
        return Some(ItemQuantityState::with_layout(
            250.0,
            0.0,
            250.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if matches!(
        low.as_str(),
        "pate_opened"
            | "lunchmeat_opened"
            | "brisketspread_opened"
            | "pajka_opened"
            | "dogfoodcan_opened"
            | "catfoodcan_opened"
            | "porkcan_opened"
            | "crabcan_opened"
            | "halvacan_opened"
            | "sarmacan_opened"
            | "powderedmilk"
    ) {
        return Some(ItemQuantityState::with_layout(
            200.0,
            0.0,
            200.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if matches!(low.as_str(), "marmalade" | "honey") {
        return Some(ItemQuantityState::with_layout(
            500.0,
            0.0,
            500.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if matches!(low.as_str(), "crackers" | "chips" | "saltysticks")
        || low.starts_with("zagorky")
    {
        return Some(ItemQuantityState::with_layout(
            100.0,
            0.0,
            100.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low.starts_with("sodacan_") {
        return Some(ItemQuantityState::with_layout(
            330.0,
            0.0,
            330.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if low == "rice" {
        return Some(ItemQuantityState::with_layout(
            1000.0,
            0.0,
            1000.0,
            ItemNetSyncLayout::EdibleNoFoodStage,
        ));
    }
    if matches!(low.as_str(), "canistergasoline" | "gasolinecanister" | "canisteroil" | "motoroil") {
        let ml = if low.contains("oil") { 1000.0 } else { 20_000.0 };
        return Some(ItemQuantityState::with_layout(ml, 0.0, ml, ItemNetSyncLayout::BottleBase));
    }
    if matches!(low.as_str(), "waterbottle" | "canteen") {
        return Some(ItemQuantityState::with_layout(
            1000.0,
            0.0,
            1000.0,
            ItemNetSyncLayout::BottleBase,
        ));
    }
    if low == "pot" {
        return Some(ItemQuantityState::with_layout(
            2000.0,
            0.0,
            2000.0,
            ItemNetSyncLayout::BottleBase,
        ));
    }
    // Individual gathered pieces start at one. Larger stacks come from
    // combining, crafting, or an explicit CE quantity.
    let stack_max = match low.as_str() {
        "woodenstick" | "firewood" | "metalplate" | "stone" => 10.,
        "woodenplank" | "bone" | "smallstone" => 20.,
        "nail" => 99.,
        "burlapstrip" => 10.,
        "netting" => 4.,
        "tomatoseeds" | "pepperseeds" | "pumpkinseeds" | "zucchiniseeds" => 20.,
        _ => 0.,
    };
    if stack_max > 0. {
        return Some(ItemQuantityState::with_layout(1., 0., stack_max, ItemNetSyncLayout::InventoryBase));
    }
    if low == "bandagedressing" {
        return Some(ItemQuantityState::with_layout(
            4.0,
            0.0,
            4.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "rag" {
        return Some(ItemQuantityState::with_layout(
            6.0,
            0.0,
            6.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "canistergasoline" {
        return Some(ItemQuantityState::with_layout(
            20_000.0,
            0.0,
            20_000.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "disinfectantalcohol" {
        return Some(ItemQuantityState::with_layout(
            200.0,
            0.0,
            200.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if matches!(low.as_str(), "disinfectantspray" | "bloodbagfull") {
        return Some(ItemQuantityState::with_layout(
            500.0,
            0.0,
            500.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if matches!(
        low.as_str(),
        "charcoaltablets" | "painkillertablets" | "tetracyclineantibiotics"
    ) {
        return Some(ItemQuantityState::with_layout(
            12.0,
            0.0,
            12.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "vitaminbottle" {
        return Some(ItemQuantityState::with_layout(
            50.0,
            0.0,
            50.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if low == "purificationtablets" {
        return Some(ItemQuantityState::with_layout(
            10.0,
            0.0,
            10.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    if matches!(
        low.as_str(),
        "matchbox" | "ducttape" | "sewingkit" | "leathersewingkit" | "weaponcleaningkit" | "whetstone"
    ) {
        return Some(ItemQuantityState::with_layout(
            100.0,
            0.0,
            100.0,
            ItemNetSyncLayout::InventoryBase,
        ));
    }
    None
}

/// Multi-client Stage 5 world replication coordinator (`EntityRegistry` + `SpatialGrid` + `ClientBubble`).
#[derive(Debug, Clone)]
pub struct WorldReplicationRuntime {
    server_state: u32,
    bubble_radius: f32,
    registry: EntityRegistry,
    grid: SpatialGrid,
    terrain: Option<TerrainHeightfield>,
    client_slots: Vec<ClientReplicationState>,
    client_index: HashMap<u32, usize>,
    player_profiles: HashMap<NetId, PlayerProfile>,
    building_doors: HashMap<NetId, Vec<BuildingDoorState>>,
    item_locations: HashMap<NetId, CreateLocation>,
    item_quantities: HashMap<NetId, ItemQuantityState>,
    item_wetness: HashMap<NetId, f32>,
    sheltered_loot: HashSet<NetId>,
    dirty_entities: Vec<NetId>,
    dirty_queued: HashSet<NetId>,
    dirty_transform: HashSet<NetId>,
    dirty_health: HashSet<NetId>,
    dirty_slices: Vec<DirtyEntitySlice>,
    wire_slab: Vec<u8>,
    pending_purge: Vec<NetId>,
    just_created_scratch: HashSet<NetId>,
    input_timestamp: u32,
}

impl Default for WorldReplicationRuntime {
    fn default() -> Self {
        Self::new(MIN_SERVER_STATE_FOR_CREATE, DEFAULT_BUBBLE_RADIUS)
            .expect("default world runtime parameters are valid")
    }
}

impl WorldReplicationRuntime {
    pub fn new(server_state: u32, bubble_radius: f32) -> Result<Self, WorldRuntimeError> {
        let grid = SpatialGrid::new(bubble_radius)?;
        Ok(Self {
            server_state,
            bubble_radius,
            registry: EntityRegistry::new(),
            grid,
            terrain: None,
            client_slots: Vec::new(),
            client_index: HashMap::new(),
            player_profiles: HashMap::new(),
            building_doors: HashMap::new(),
            item_locations: HashMap::new(),
            item_quantities: HashMap::new(),
            item_wetness: HashMap::new(),
            sheltered_loot: HashSet::new(),
            dirty_entities: Vec::new(),
            dirty_queued: HashSet::new(),
            dirty_transform: HashSet::new(),
            dirty_health: HashSet::new(),
            dirty_slices: Vec::new(),
            wire_slab: Vec::new(),
            pending_purge: Vec::new(),
            just_created_scratch: HashSet::new(),
            input_timestamp: 1,
        })
    }

    #[inline]
    fn client(&self, dpnid: u32) -> Option<&ClientReplicationState> {
        self.client_index
            .get(&dpnid)
            .and_then(|&idx| self.client_slots.get(idx))
    }

    #[inline]
    fn client_mut(&mut self, dpnid: u32) -> Option<&mut ClientReplicationState> {
        self.client_index
            .get(&dpnid)
            .copied()
            .and_then(|idx| self.client_slots.get_mut(idx))
    }

    #[inline]
    fn mark_dirty(&mut self, net_id: NetId) {
        if self.dirty_queued.insert(net_id) {
            self.dirty_entities.push(net_id);
        }
    }

    pub fn with_terrain(mut self, terrain: TerrainHeightfield) -> Self {
        self.terrain = Some(terrain);
        self
    }

    pub fn server_state(&self) -> u32 {
        self.server_state
    }

    pub fn set_server_state(&mut self, state: u32) {
        self.server_state = state;
    }

    pub fn terrain(&self) -> Option<&TerrainHeightfield> {
        self.terrain.as_ref()
    }

    pub fn registry(&self) -> &EntityRegistry {
        &self.registry
    }

    pub fn spatial_grid(&self) -> &SpatialGrid {
        &self.grid
    }

    pub fn client_count(&self) -> usize {
        self.client_slots.len()
    }

    pub fn pending_dirty_count(&self) -> usize {
        self.dirty_entities.len()
    }

    pub fn pending_purge_count(&self) -> usize {
        self.pending_purge.len()
    }

    pub fn player_profile_count(&self) -> usize {
        self.player_profiles.len()
    }

    pub fn max_client_dirty_seen_count(&self) -> usize {
        self.client_slots
            .iter()
            .map(|c| c.dirty_entities_seen.len())
            .max()
            .unwrap_or(0)
    }

    /// Purge `Deleted` tombstones from [`EntityRegistry`] once no active [`ClientBubble`] tracks them.
    pub fn purge_unreferenced_deleted(&mut self) -> usize {
        if self.pending_purge.is_empty() {
            return 0;
        }
        let client_slots = &self.client_slots;
        let registry = &mut self.registry;
        let mut purged = 0usize;
        self.pending_purge.retain(|&net_id| {
            let still_tracked = client_slots
                .iter()
                .any(|c| c.bubble.tracks_object(net_id));
            if still_tracked {
                true
            } else {
                if registry.purge_deleted(net_id).is_some() {
                    purged += 1;
                }
                false
            }
        });
        purged
    }

    fn prepare_dirty_wire_slab(&mut self) -> Result<(), WorldRuntimeError> {
        self.wire_slab.clear();
        self.dirty_slices.clear();
        for &net_id in &self.dirty_entities {
            let Some(obj) = self.registry.get(net_id) else {
                continue;
            };
            if !obj.is_active() {
                continue;
            }
            let health_dirty = self.dirty_health.contains(&net_id);
            let transform_dirty = self.dirty_transform.contains(&net_id) || !health_dirty;

            let mut unreliable_offset = 0usize;
            let mut unreliable_len = 0usize;
            if transform_dirty {
                unreliable_offset = self.wire_slab.len();
                encode_update_for_object_into(
                    obj,
                    self.player_profiles.get(&net_id),
                    &mut self.wire_slab,
                )?;
                unreliable_len = self.wire_slab.len() - unreliable_offset;
            }

            let mut reliable_offset = 0usize;
            let mut reliable_len = 0usize;
            if health_dirty {
                reliable_offset = self.wire_slab.len();
                encode_health_update_into(
                    obj,
                    self.player_profiles.get(&net_id),
                    &mut self.wire_slab,
                )?;
                reliable_len = self.wire_slab.len() - reliable_offset;
            }

            if unreliable_len > 0 || reliable_len > 0 {
                self.dirty_slices.push(DirtyEntitySlice {
                    net_id,
                    revision: obj.revision,
                    unreliable_offset,
                    unreliable_len,
                    reliable_offset,
                    reliable_len,
                });
            }
        }
        Ok(())
    }

    #[inline]
    fn finish_replication_tick(&mut self, batches: &mut [ClientOutboundBatch]) {
        batches.sort_unstable_by_key(|b| b.dpnid);
        self.dirty_entities.clear();
        self.dirty_queued.clear();
        self.dirty_transform.clear();
        self.dirty_health.clear();
        self.dirty_slices.clear();
        self.purge_unreferenced_deleted();
    }

    pub fn client_bubble(&self, dpnid: u32) -> Option<&ClientBubble> {
        self.client(dpnid).map(|c| &c.bubble)
    }

    pub fn register_client(&mut self, dpnid: u32) -> Result<(), WorldRuntimeError> {
        if self.client_index.contains_key(&dpnid) {
            return Err(WorldRuntimeError::ClientAlreadyRegistered(dpnid));
        }
        let bubble = ClientBubble::new(dpnid, self.bubble_radius)?;
        let idx = self.client_slots.len();
        self.client_slots.push(ClientReplicationState {
            dpnid,
            bubble,
            player_net_id: None,
            player_object_id: None,
            dirty_entities_seen: HashMap::new(),
            replication_ready: true,
        });
        self.client_index.insert(dpnid, idx);
        Ok(())
    }

    /// Gate per-client bubble evaluation & packet emission (e.g., hold at `false` during
    /// `ClientState 8` until the client reaches Stage 7 `ClientState 10`).
    pub fn set_client_replication_ready(&mut self, dpnid: u32, ready: bool) {
        if let Some(client) = self.client_mut(dpnid) {
            client.replication_ready = ready;
        }
    }

    /// Unregister a client and despawn its controlled player entity if present.
    pub fn unregister_client(&mut self, dpnid: u32) -> Result<Option<NetId>, WorldRuntimeError> {
        let removed_net_id = self.despawn_player(dpnid)?.map(|(id, _)| id);
        if let Some(idx) = self.client_index.remove(&dpnid) {
            self.client_slots.swap_remove(idx);
            if let Some(moved) = self.client_slots.get(idx) {
                self.client_index.insert(moved.dpnid, idx);
            }
        }
        if self.client_slots.is_empty() {
            self.dirty_entities.clear();
            self.dirty_queued.clear();
            self.dirty_transform.clear();
            self.dirty_health.clear();
        }
        self.purge_unreferenced_deleted();
        Ok(removed_net_id)
    }

    /// Spawn a non-player world entity (vehicle, item, static object) and index it spatially.
    pub fn spawn_world_object(
        &mut self,
        spec: NetworkObjectSpec,
        now_ms: u64,
    ) -> Result<NetId, WorldRuntimeError> {
        let is_item = spec.kind == EntityKind::Item;
        let default_qty = if is_item {
            default_item_quantity_for_classname(&spec.shape)
        } else {
            None
        };
        let obj = self.registry.create_object(self.server_state, spec, now_ms)?;
        let net_id = obj.net_id;
        let pos = obj.position;
        if let Some(q) = default_qty {
            self.item_quantities.insert(net_id, q);
        }
        self.grid.upsert(net_id, pos)?;
        Ok(net_id)
    }

    /// Spawn a client's `DayZPlayer` entity, bind `SelectPlayer`, and emit initial spawn packets.
    pub fn spawn_player(
        &mut self,
        dpnid: u32,
        req: PlayerSpawnRequest,
        now_ms: u64,
    ) -> Result<SpawnedPlayerResult, WorldRuntimeError> {
        let client = self
            .client(dpnid)
            .ok_or(WorldRuntimeError::ClientNotFound(dpnid))?;
        if client.player_net_id.is_some() {
            return Err(WorldRuntimeError::PlayerAlreadySpawned(dpnid));
        }

        let mut pos = req.position;
        if req.snap_to_terrain
            && let Some(tf) = &self.terrain
        {
            pos[1] = tf.height_at(pos[0], pos[2])?;
        }
        let (sin_y, cos_y) = req.yaw_radians.sin_cos();
        let orientation = [cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y];

        let obj = self.registry.create_object(
            self.server_state,
            NetworkObjectSpec {
                kind: EntityKind::DayZPlayer,
                shape: req.face.clone(),
                position: pos,
                orientation,
                scale: 1.0,
                parent_net_id: None,
                local: true,
                initial_flags: 0,
            },
            now_ms,
        )?;
        let net_id = obj.net_id;
        let object_id = obj.object_id;
        self.registry.bind_owner(object_id, dpnid)?;
        self.grid.upsert(net_id, pos)?;

        let mut create_player = CreateDayZPlayerMsg::minimal_spawn(
            object_id,
            pos,
            orientation,
            req.face.clone(),
        );
        if !req.full_name.is_empty() {
            create_player.full_name = Some(req.full_name.clone());
        }
        create_player.face = Some(req.face.clone());

        let create_msg = ReplicationMessage::CreateDayZPlayer(create_player);
        let select_msg = ReplicationMessage::SelectPlayer(SelectPlayerMsg { id: object_id });
        let create_player_packet = create_msg.encode_framed()?;
        let select_player_packet = select_msg.encode_framed()?;

        self.player_profiles.insert(
            net_id,
            PlayerProfile {
                dpnid,
                full_name: req.full_name,
                face: req.face,
                heading: req.yaw_radians,
                stance: req.stance,
            },
        );
        let client_mut = self
            .client_mut(dpnid)
            .expect("client verified above");
        client_mut.player_net_id = Some(net_id);
        client_mut.player_object_id = Some(object_id);
        client_mut.bubble.set_controlled_object(Some(net_id));

        Ok(SpawnedPlayerResult {
            net_id,
            object_id,
            position: pos,
            create_player_packet,
            select_player_packet,
        })
    }

    /// Despawn a client's controlled player entity and emit a `DeleteObject(32)` wire packet.
    pub fn despawn_player(
        &mut self,
        dpnid: u32,
    ) -> Result<Option<(NetId, Vec<u8>)>, WorldRuntimeError> {
        let client = self
            .client_mut(dpnid)
            .ok_or(WorldRuntimeError::ClientNotFound(dpnid))?;
        let Some(net_id) = client.player_net_id.take() else {
            return Ok(None);
        };
        let object_id = client.player_object_id.take().unwrap_or(0);
        client.bubble.set_controlled_object(None);

        let mut descendants = Vec::new();
        let mut queue = std::collections::VecDeque::from([net_id]);
        while let Some(cur) = queue.pop_front() {
            for &child in self.registry.children_of(cur) {
                descendants.push(child);
                queue.push_back(child);
            }
        }
        for child_net_id in descendants {
            self.player_profiles.remove(&child_net_id);
            self.building_doors.remove(&child_net_id);
            self.item_locations.remove(&child_net_id);
            self.item_quantities.remove(&child_net_id);
            self.item_wetness.remove(&child_net_id);
            self.dirty_transform.remove(&child_net_id);
            self.dirty_health.remove(&child_net_id);
            let _ = self.registry.delete_by_net_id(self.server_state, child_net_id);
            self.grid.remove(child_net_id);
            self.pending_purge.push(child_net_id);
        }

        self.player_profiles.remove(&net_id);
        self.dirty_transform.remove(&net_id);
        self.dirty_health.remove(&net_id);
        self.registry.delete_by_net_id(self.server_state, net_id)?;
        self.grid.remove(net_id);
        self.pending_purge.push(net_id);
        let pkt = ReplicationMessage::DeleteObject(DeleteObjectMsg { id: object_id })
            .encode_framed()?;
        Ok(Some((net_id, pkt)))
    }

    /// Remove the current contents of a discarded CE object before deleting its root.
    /// Items already transferred to another parent are outside this tree.
    pub fn despawn_loot_tree(&mut self, root: NetId, removed: &mut Vec<NetId>) {
        let children = self.collect_children_bfs(root, self.registry.active_count());
        for id in children.into_iter().rev().chain([root]) {
            if let Ok(Some(_)) = self.despawn_world_object(id) {
                removed.push(id);
            }
        }
    }

    pub fn item_wetness(&self, id: NetId) -> f32 {
        self.item_wetness.get(&id).copied().unwrap_or_default()
    }

    pub fn set_item_wetness(&mut self, id: NetId, value: f32) {
        if value.is_finite() && self.registry.get(id).is_some_and(|o| o.is_active()) {
            self.item_wetness.insert(id, value.clamp(0.0, 1.0));
        }
    }

    pub(crate) fn shelter_loot(&mut self, id: NetId) {
        self.sheltered_loot.insert(id);
    }

    /// Rain wets exposed objects. Sheltered objects dry at the survival simulation rate.
    pub fn weather_ground_items(&mut self, rain: f32, elapsed_secs: f32) {
        self.weather_ground_items_with_updates(rain, elapsed_secs, |_, _| {});
    }

    /// Report changed values during the weather pass so storage can update only affected items.
    pub fn weather_ground_items_with_updates(
        &mut self,
        rain: f32,
        elapsed_secs: f32,
        mut changed: impl FnMut(NetId, f32),
    ) {
        if !rain.is_finite() || !elapsed_secs.is_finite() || elapsed_secs <= 0.0 {
            return;
        }
        let rain = rain.clamp(0.0, 1.0);
        for (id, wet) in &mut self.item_wetness {
            if let Some(obj) = self.registry.get(*id)
                && obj.is_active()
                && obj.parent_net_id.is_none()
            {
                let rate = if rain > 0.0 && !self.sheltered_loot.contains(id) {
                    rain * 0.025
                } else {
                    -0.004
                };
                let next = (*wet + rate * elapsed_secs).clamp(0.0, 1.0);
                if next != *wet {
                    *wet = next;
                    changed(*id, next);
                }
            }
        }
    }

    /// Despawn a non-player world entity (creature, vehicle, item), removing it from `SpatialGrid`
    /// and scheduling tombstone purge once surviving client bubbles stop tracking it.
    pub fn despawn_world_object(
        &mut self,
        net_id: NetId,
    ) -> Result<Option<Vec<u8>>, WorldRuntimeError> {
        let Some(obj) = self.registry.get(net_id) else {
            return Ok(None);
        };
        if obj.lifecycle == EntityLifecycle::Deleted {
            return Ok(None);
        }
        let object_id = obj.object_id;
        self.player_profiles.remove(&net_id);
        self.building_doors.remove(&net_id);
        self.item_locations.remove(&net_id);
        self.item_quantities.remove(&net_id);
        self.item_wetness.remove(&net_id);
        self.sheltered_loot.remove(&net_id);
        self.dirty_transform.remove(&net_id);
        self.dirty_health.remove(&net_id);
        self.registry.delete_by_net_id(self.server_state, net_id)?;
        self.grid.remove(net_id);
        self.pending_purge.push(net_id);
        self.purge_unreferenced_deleted();
        let pkt = ReplicationMessage::DeleteObject(DeleteObjectMsg { id: object_id })
            .encode_framed()?;
        Ok(Some(pkt))
    }

    /// Spawn a static `EntityKind::Building` with initial `doorStates` and return `(net_id, CreateBuilding(98))`.
    pub fn spawn_building(
        &mut self,
        position: [f32; 3],
        orientation: [f32; 9],
        shape: impl Into<String>,
        doors: Vec<BuildingDoorState>,
        now_ms: u64,
    ) -> Result<(NetId, Vec<u8>), WorldRuntimeError> {
        let shape_str = shape.into();
        let obj = self.registry.create_object(
            self.server_state,
            NetworkObjectSpec {
                kind: EntityKind::Building,
                shape: shape_str.clone(),
                position,
                orientation,
                scale: 1.0,
                parent_net_id: None,
                local: false,
                initial_flags: 0,
            },
            now_ms,
        )?;
        let net_id = obj.net_id;
        let object_id = obj.object_id;
        self.grid.upsert(net_id, position)?;
        let pkt = ReplicationMessage::CreateBuilding(CreateBuildingMsg::with_door_states(
            object_id,
            position,
            orientation,
            shape_str,
            &doors,
        ))
        .encode_framed()?;
        self.building_doors.insert(net_id, doors);
        Ok((net_id, pkt))
    }

    /// Register or overwrite an entity's initial `EntityAI::createLocation`.
    pub fn set_item_location(&mut self, net_id: NetId, location: CreateLocation) {
        self.item_locations.insert(net_id, location);
    }

    /// Inspect tracked `EntityAI::createLocation` for an item entity.
    pub fn item_location(&self, net_id: NetId) -> Option<&CreateLocation> {
        self.item_locations.get(&net_id)
    }

    /// Collects all direct and nested active child `NetId`s under `root` in BFS parent-first order.
    pub fn collect_children_bfs(&self, root: NetId, max_items: usize) -> Vec<NetId> {
        let mut out = Vec::new();
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(root);
        while let Some(parent) = queue.pop_front() {
            for &child in self.registry.children_of(parent) {
                if out.len() >= max_items {
                    return out;
                }
                if self.registry.get(child).is_some_and(NetworkObject::is_active)
                    && !out.contains(&child)
                {
                    out.push(child);
                    queue.push_back(child);
                }
            }
        }
        out
    }

    /// Inspect tracked `m_VarQuantity` state for an item entity.
    pub fn item_quantity(&self, net_id: NetId) -> Option<ItemQuantityState> {
        self.item_quantities.get(&net_id).copied()
    }

    /// Register or override tracked `m_VarQuantity` bounds for an item entity.
    pub fn register_item_quantity(&mut self, net_id: NetId, state: ItemQuantityState) {
        self.item_quantities.insert(net_id, state);
    }

    /// Set an item's `m_VarQuantity` (clamped to `[quantity_min, quantity_max]`), advancing its
    /// revision and returning a framed `UpdateEntityAIIncremental(46)` packet when tracked.
    pub fn set_item_quantity(
        &mut self,
        net_id: NetId,
        quantity: f32,
        now_ms: u64,
    ) -> Result<Option<Vec<u8>>, WorldRuntimeError> {
        let obj = self
            .registry
            .get(net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        if !obj.is_active() {
            return Err(WorldRuntimeError::Entity(EntityError::ObjectDeletedOrPending));
        }
        let object_id = obj.object_id;
        let Some(q) = self.item_quantities.get_mut(&net_id) else {
            return Ok(None);
        };
        let safe_qty = if quantity.is_finite() {
            quantity.clamp(q.quantity_min, q.quantity_max)
        } else {
            q.quantity_min
        };
        q.quantity = safe_qty;
        let sync_bytes = q.encode_script_sync();
        if let Some(obj_mut) = self.registry.get_mut(net_id) {
            obj_mut.last_update_ms = now_ms;
        }
        self.registry.bump_revision(net_id);
        let pkt = ReplicationMessage::UpdateEntityAiIncremental(
            UpdateEntityAiIncrementalMsg::script_sync(object_id, sync_bytes),
        )
        .encode_framed()?;
        Ok(Some(pkt))
    }

    /// Consume `delta` units from an item's `m_VarQuantity`, returning `(remaining_qty, update_pkt)`.
    pub fn consume_item_quantity(
        &mut self,
        net_id: NetId,
        delta: f32,
        now_ms: u64,
    ) -> Result<(f32, Option<Vec<u8>>), WorldRuntimeError> {
        let Some(cur) = self.item_quantities.get(&net_id).copied() else {
            return Ok((0.0, None));
        };
        let safe_delta = if delta.is_finite() && delta > 0.0 {
            delta
        } else {
            0.0
        };
        let next_qty = (cur.quantity - safe_delta).clamp(cur.quantity_min, cur.quantity_max);
        let pkt = self.set_item_quantity(net_id, next_qty, now_ms)?;
        Ok((next_qty, pkt))
    }

    /// Borrow stored door states for a registered building entity.
    pub fn building_doors(&self, building_net_id: NetId) -> Option<&[BuildingDoorState]> {
        self.building_doors.get(&building_net_id).map(Vec::as_slice)
    }

    /// Update a building door's open/closed state (`1 = open`, `2 = closed`) if unlocked,
    /// returning a framed `UpdateBuilding(99)` packet carrying updated `doorStates`.
    pub fn set_building_door_state(
        &mut self,
        building_net_id: NetId,
        door_idx: usize,
        open: bool,
        now_ms: u64,
    ) -> Result<Vec<u8>, WorldRuntimeError> {
        let obj = self
            .registry
            .get(building_net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        if !obj.is_active() {
            return Err(WorldRuntimeError::Entity(EntityError::ObjectDeletedOrPending));
        }
        let object_id = obj.object_id;
        let doors = self
            .building_doors
            .get_mut(&building_net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        let door = doors
            .get_mut(door_idx)
            .ok_or(WorldRuntimeError::Wire(WireError::InvalidCount(door_idx)))?;
        if open && door.locked {
            return Err(WorldRuntimeError::Wire(WireError::UnsupportedFormat(door_idx as u8)));
        }
        door.state = if open {
            DOOR_STATE_OPEN
        } else {
            DOOR_STATE_CLOSED
        };
        let pkt = ReplicationMessage::UpdateBuilding(UpdateBuildingMsg::door_states_update(
            object_id, doors,
        ))
        .encode_framed()?;
        if let Some(obj_mut) = self.registry.get_mut(building_net_id) {
            obj_mut.last_update_ms = now_ms;
        }
        self.registry.bump_revision(building_net_id);
        Ok(pkt)
    }

    /// Move an item between inventory locations (`Ground`, `Hands`, `Cargo`, `Attachment`, `ProxyCargo`),
    /// updating `EntityRegistry` parentage, `SpatialGrid`, and returning an `UpdateVehicle(36)` hierarchy packet.
    pub fn move_inventory_item(
        &mut self,
        item_net_id: NetId,
        new_location: CreateLocation,
        now_ms: u64,
    ) -> Result<Vec<u8>, WorldRuntimeError> {
        let object_id = self
            .registry
            .get(item_net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?
            .object_id;

        let (parent_wire_id, hier_pivot, target_pos) = match new_location {
            CreateLocation::Ground { position, .. } => (0u64, -1i32, position),
            CreateLocation::Attachment {
                parent_net_id,
                slot_id,
            } => {
                let p = self
                    .registry
                    .get_by_object_id(parent_net_id)
                    .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
                (p.object_id, slot_id, p.position)
            }
            CreateLocation::Hands { parent_net_id } => {
                let p = self
                    .registry
                    .get_by_object_id(parent_net_id)
                    .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
                (p.object_id, -1, p.position)
            }
            CreateLocation::Cargo {
                parent_net_id,
                cargo_idx,
                ..
            }
            | CreateLocation::ProxyCargo {
                parent_net_id,
                cargo_idx,
                ..
            } => {
                let p = self
                    .registry
                    .get_by_object_id(parent_net_id)
                    .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
                (p.object_id, i32::from(cargo_idx), p.position)
            }
        };

        let new_parent = if parent_wire_id == 0 {
            None
        } else {
            self.registry
                .get_by_object_id(parent_wire_id)
                .map(|p| p.net_id)
        };
        self.registry.set_parent(item_net_id, new_parent, now_ms)?;
        self.sheltered_loot.remove(&item_net_id);
        self.registry
            .update_transform(item_net_id, target_pos, None, now_ms)?;
        self.grid.upsert(item_net_id, target_pos)?;
        if new_parent.is_none() {
            // Player-created inventory items may have no prior ground weather state.
            self.item_wetness.entry(item_net_id).or_default();
        }
        self.item_locations.insert(item_net_id, new_location);
        self.mark_dirty(item_net_id);

        let pkt = ReplicationMessage::UpdateInventoryItem(UpdateInventoryItemMsg {
            vehicle: UpdateVehicleMsg {
                object_id,
                entity_hier_parent: Some(parent_wire_id),
                entity_hier_pivot: Some(hier_pivot),
                entity_hier_position_only: Some(false),
                ..Default::default()
            },
            ..Default::default()
        })
        .encode_framed()?;
        Ok(pkt)
    }

    /// Encode `UpdatePerson(51)` setting `remotePlayer` (`1` for remote observers, `0` for owner).
    pub fn encode_remote_player_flag(
        &self,
        player_net_id: NetId,
        is_remote: bool,
    ) -> Result<Vec<u8>, WorldRuntimeError> {
        let obj = self
            .registry
            .get(player_net_id)
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        Ok(
            ReplicationMessage::UpdatePerson(UpdatePersonMsg::remote_player(
                obj.object_id,
                is_remote,
            ))
            .encode_framed()?,
        )
    }

    /// Update an entity's authoritative transform and re-index it in the spatial grid.
    pub fn update_entity_transform(
        &mut self,
        net_id: NetId,
        position: [f32; 3],
        orientation: Option<[f32; 9]>,
        now_ms: u64,
    ) -> Result<(), WorldRuntimeError> {
        self.registry
            .update_transform(net_id, position, orientation, now_ms)?;
        self.grid.upsert(net_id, position)?;
        // Attached parts and trunk contents follow the vehicle through spatial
        // bubbles. Clients already position these from their parent hierarchy.
        if self.registry.get(net_id).is_some_and(|o| o.kind == EntityKind::Vehicle) {
            for child in self.collect_children_bfs(net_id, self.registry.active_count()) {
                self.registry.update_transform(child, position, None, now_ms)?;
                self.grid.upsert(child, position)?;
            }
        }
        self.dirty_transform.insert(net_id);
        self.mark_dirty(net_id);
        Ok(())
    }

    /// Update an entity's health state (`0..=4`) and destruction flag, queuing a reliable delta
    /// (`UpdateDayZCreature(56)` for creatures, `UpdateVehicle(36)` for other entities).
    pub fn set_entity_health(
        &mut self,
        net_id: NetId,
        global_health_level: i32,
        is_destroyed: bool,
        now_ms: u64,
    ) -> Result<(), WorldRuntimeError> {
        self.registry
            .set_health_state(net_id, global_health_level, is_destroyed, now_ms)?;
        self.dirty_health.insert(net_id);
        self.mark_dirty(net_id);
        Ok(())
    }

    /// Mark an entity destroyed (`global_health_level = 4`, `is_destroyed = true`) and queue a
    /// reliable health/death replication delta for all observing peers.
    pub fn mark_entity_destroyed(
        &mut self,
        net_id: NetId,
        now_ms: u64,
    ) -> Result<(), WorldRuntimeError> {
        self.set_entity_health(net_id, 4, true, now_ms)
    }

    /// Update a client player's state (`heading`, `stance`, `position`, `orientation`).
    pub fn update_player_state(
        &mut self,
        dpnid: u32,
        position: [f32; 3],
        heading: f32,
        stance: i32,
        now_ms: u64,
    ) -> Result<NetId, WorldRuntimeError> {
        let client = self
            .client(dpnid)
            .ok_or(WorldRuntimeError::ClientNotFound(dpnid))?;
        let net_id = client
            .player_net_id
            .ok_or(WorldRuntimeError::Entity(EntityError::NotFound))?;
        if let Some(profile) = self.player_profiles.get_mut(&net_id) {
            profile.heading = heading;
            profile.stance = stance;
        }
        let (sin_y, cos_y) = heading.sin_cos();
        let orientation = [cos_y, 0.0, -sin_y, 0.0, 1.0, 0.0, sin_y, 0.0, cos_y];
        self.registry
            .update_transform(net_id, position, Some(orientation), now_ms)?;
        self.grid.upsert(net_id, position)?;
        self.dirty_transform.insert(net_id);
        self.mark_dirty(net_id);
        Ok(net_id)
    }

    /// Advance one replication tick into a caller-reused batch buffer (`0` outer `Vec` reallocations).
    pub fn tick_replication_into(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        batches: &mut Vec<ClientOutboundBatch>,
    ) -> Result<(), WorldRuntimeError> {
        self.input_timestamp = self.input_timestamp.wrapping_add(1).max(1);
        let input_ts = self.input_timestamp;
        self.prepare_dirty_wire_slab()?;

        batches.clear();
        if batches.capacity() < self.client_slots.len() {
            batches.reserve(self.client_slots.len() - batches.capacity());
        }
        let registry = &self.registry;
        let grid = &self.grid;
        let player_profiles = &self.player_profiles;
        let building_doors = &self.building_doors;
        let item_locations = &self.item_locations;
        let item_quantities = &self.item_quantities;
        let dirty_slices = self.dirty_slices.as_slice();
        let wire_slab = self.wire_slab.as_slice();
        let just_created = &mut self.just_created_scratch;

        for client in &mut self.client_slots {
            batches.push(process_single_client(
                client,
                now_secs,
                force_refresh,
                input_ts,
                registry,
                grid,
                player_profiles,
                building_doors,
                item_locations,
                item_quantities,
                dirty_slices,
                wire_slab,
                just_created,
            )?);
        }

        self.finish_replication_tick(batches);
        Ok(())
    }

    /// Advance one replication tick across all registered clients, evaluating each client's
    /// `NetworkBubble`, flushing up to `1/5` deferred `BubbleEnter` creations, emitting
    /// `BubbleLeave` `DeleteObject(32)` packets, and emitting delta updates for dirty entities.
    pub fn tick_replication(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
    ) -> Result<Vec<ClientOutboundBatch>, WorldRuntimeError> {
        let mut batches = Vec::with_capacity(self.client_slots.len());
        self.tick_replication_into(now_secs, force_refresh, &mut batches)?;
        Ok(batches)
    }

    /// Multi-core counterpart to [`Self::tick_replication_into`] reusing caller-provided `batches`.
    pub fn tick_replication_parallel_into(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
        batches: &mut Vec<ClientOutboundBatch>,
    ) -> Result<(), WorldRuntimeError> {
        let n_clients = self.client_slots.len();
        let workers = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .min(n_clients);
        if n_clients < 16 || workers <= 1 {
            return self.tick_replication_into(now_secs, force_refresh, batches);
        }

        self.input_timestamp = self.input_timestamp.wrapping_add(1).max(1);
        let input_ts = self.input_timestamp;
        self.prepare_dirty_wire_slab()?;
        let chunk_size = n_clients.div_ceil(workers);
        let registry = &self.registry;
        let grid = &self.grid;
        let player_profiles = &self.player_profiles;
        let building_doors = &self.building_doors;
        let item_locations = &self.item_locations;
        let item_quantities = &self.item_quantities;
        let dirty_slices = self.dirty_slices.as_slice();
        let wire_slab = self.wire_slab.as_slice();

        let chunk_results: Vec<Result<Vec<ClientOutboundBatch>, WorldRuntimeError>> =
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(workers);
                for chunk in self.client_slots.chunks_mut(chunk_size) {
                    handles.push(s.spawn(move || {
                        let mut local_batches = Vec::with_capacity(chunk.len());
                        let mut just_created = HashSet::with_capacity(32);
                        for client in chunk {
                            local_batches.push(process_single_client(
                                client,
                                now_secs,
                                force_refresh,
                                input_ts,
                                registry,
                                grid,
                                player_profiles,
                                building_doors,
                                item_locations,
                                item_quantities,
                                dirty_slices,
                                wire_slab,
                                &mut just_created,
                            )?);
                        }
                        Ok(local_batches)
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| h.join().expect("replication worker panicked"))
                    .collect()
            });

        batches.clear();
        if batches.capacity() < n_clients {
            batches.reserve(n_clients - batches.capacity());
        }
        for res in chunk_results {
            batches.extend(res?);
        }
        self.finish_replication_tick(batches);
        Ok(())
    }

    /// Multi-core counterpart to [`Self::tick_replication`] using `std::thread::scope` over
    /// disjoint client partitions when `client_count >= 16`. Produces byte-for-byte identical
    /// `dpnid`-sorted [`ClientOutboundBatch`] output to sequential [`Self::tick_replication`].
    pub fn tick_replication_parallel(
        &mut self,
        now_secs: f64,
        force_refresh: bool,
    ) -> Result<Vec<ClientOutboundBatch>, WorldRuntimeError> {
        let mut batches = Vec::with_capacity(self.client_slots.len());
        self.tick_replication_parallel_into(now_secs, force_refresh, &mut batches)?;
        Ok(batches)
    }
}

#[allow(clippy::too_many_arguments)]
fn process_single_client(
    client: &mut ClientReplicationState,
    now_secs: f64,
    force_refresh: bool,
    input_ts: u32,
    registry: &EntityRegistry,
    grid: &SpatialGrid,
    player_profiles: &HashMap<NetId, PlayerProfile>,
    building_doors: &HashMap<NetId, Vec<BuildingDoorState>>,
    item_locations: &HashMap<NetId, CreateLocation>,
    item_quantities: &HashMap<NetId, ItemQuantityState>,
    dirty_slices: &[DirtyEntitySlice],
    wire_slab: &[u8],
    just_created_scratch: &mut HashSet<NetId>,
) -> Result<ClientOutboundBatch, WorldRuntimeError> {
    if !client.replication_ready {
        return Ok(ClientOutboundBatch {
            dpnid: client.dpnid,
            ..Default::default()
        });
    }

    let center = client
        .player_net_id
        .and_then(|id| registry.get(id))
        .map(|obj| obj.position)
        .unwrap_or_else(|| client.bubble.center());

    let tick = client
        .bubble
        .tick_sync(center, now_secs, registry, Some(grid), force_refresh)?;

    let mut reliable_packets = Vec::with_capacity(tick.deferred_flushed.len() + tick.left.len());
    let mut unreliable_packets = Vec::new();
    just_created_scratch.clear();

    for item in &tick.deferred_flushed {
        if let Some(obj) = registry.get(item.net_id)
            && obj.is_active()
            && Some(item.net_id) != client.player_net_id
        {
            let parent_object_id = obj
                .parent_net_id
                .and_then(|pid| registry.get(pid))
                .map(|p| p.object_id);
            let pkt = encode_create_for_object(
                obj,
                parent_object_id,
                player_profiles.get(&obj.net_id),
                building_doors.get(&obj.net_id).map(Vec::as_slice),
                item_locations.get(&obj.net_id),
                item_quantities.get(&obj.net_id),
                input_ts,
            )?;
            reliable_packets.push(pkt);
            // Health dirtied before a peer entered the bubble would otherwise be lost.
            if obj.kind == EntityKind::Item && (obj.global_health_level != 0 || obj.is_destroyed) {
                let mut health = Vec::new();
                encode_health_update_into(obj, None, &mut health)?;
                reliable_packets.push(health);
            }
            if obj.kind == EntityKind::DayZCreature {
                let lod_pkt = ReplicationMessage::UpdateDayZCreature(
                    UpdateDayZCreatureMsg::health_and_lod_update(
                        obj.object_id,
                        obj.is_destroyed,
                        obj.global_health_level,
                        None,
                        Some(0),
                    ),
                )
                .encode_framed()?;
                reliable_packets.push(lod_pkt);
            }
            client.dirty_entities_seen.insert(obj.net_id, obj.revision);
            just_created_scratch.insert(obj.net_id);
        }
    }

    for &left_id in &tick.left {
        // A deferred Create may have been cancelled by this refresh. Only
        // delete objects whose Create actually left the deferred queue.
        if client.dirty_entities_seen.remove(&left_id).is_some()
            && let Some(obj) = registry.get(left_id)
        {
            let pkt = ReplicationMessage::DeleteObject(DeleteObjectMsg { id: obj.object_id })
                .encode_framed()?;
            reliable_packets.push(pkt);
        }
    }

    // Emit pre-encoded dirty deltas in one hash lookup per slice (0 redundant encodes across peers).
    for slice in dirty_slices {
        if Some(slice.net_id) == client.player_net_id || just_created_scratch.contains(&slice.net_id) {
            continue;
        }
        let Some(prev_rev) = client.dirty_entities_seen.get_mut(&slice.net_id) else {
            continue;
        };
        if *prev_rev >= slice.revision {
            continue;
        }
        *prev_rev = slice.revision;
        if slice.unreliable_len > 0 {
            unreliable_packets.push(
                wire_slab[slice.unreliable_offset..slice.unreliable_offset + slice.unreliable_len]
                    .to_vec(),
            );
        }
        if slice.reliable_len > 0 {
            reliable_packets.push(
                wire_slab[slice.reliable_offset..slice.reliable_offset + slice.reliable_len]
                    .to_vec(),
            );
        }
    }

    Ok(ClientOutboundBatch {
        dpnid: client.dpnid,
        refreshed: tick.refreshed,
        entered: tick.entered,
        left: tick.left,
        reliable_packets,
        unreliable_packets,
    })
}

fn encode_create_for_object(
    obj: &NetworkObject,
    parent_object_id: Option<u64>,
    player_profile: Option<&PlayerProfile>,
    building_doors: Option<&[BuildingDoorState]>,
    item_location: Option<&CreateLocation>,
    item_quantity: Option<&ItemQuantityState>,
    _input_ts: u32,
) -> Result<Vec<u8>, WireError> {
    match obj.kind {
        EntityKind::DayZPlayer => {
            let (full_name, face) = match player_profile {
                Some(p) => (p.full_name.as_str(), p.face.as_str()),
                None => (obj.shape.as_str(), obj.shape.as_str()),
            };
            let mut msg = CreateDayZPlayerMsg::minimal_spawn(
                obj.object_id,
                obj.position,
                obj.orientation,
                face,
            );
            if !full_name.is_empty() {
                msg.full_name = Some(full_name.to_owned());
            }
            if !face.is_empty() {
                msg.face = Some(face.to_owned());
            }
            ReplicationMessage::CreateDayZPlayer(msg).encode_framed()
        }
        EntityKind::DayZCreature => {
            let mut msg = CreateDayZCreatureMsg::minimal_spawn(
                obj.object_id,
                infer_creature_agr_kind(&obj.shape),
                obj.position,
                obj.orientation,
                obj.shape.clone(),
            );
            if obj.is_destroyed {
                msg.vehicle.is_destroyed = Some(true);
            }
            ReplicationMessage::CreateDayZCreature(msg).encode_framed()
        }
        EntityKind::Building => {
            let doors = building_doors.unwrap_or(&[]);
            let mut msg = CreateBuildingMsg::with_door_states(
                obj.object_id,
                obj.position,
                obj.orientation,
                obj.shape.clone(),
                doors,
            );
            if doors.is_empty() {
                msg.door_states = Some(vec![0u8; 8]);
            }
            ReplicationMessage::CreateBuilding(msg).encode_framed()
        }
        EntityKind::Item | EntityKind::StaticObject => {
            let create_location = if let Some(loc) = item_location {
                Some(encode_create_location(loc))
            } else if let Some(parent_oid) = parent_object_id {
                Some(encode_attachment_create_location(parent_oid, 0))
            } else {
                Some(encode_ground_create_location(
                    obj.position,
                    quat_from_matrix3(&obj.orientation),
                ))
            };
            let vehicle = CreateVehicleMsg {
                object_id: obj.object_id,
                is_static_creation: Some(false),
                is_destroyed: Some(obj.is_destroyed),
                is_custom_primary: Some(false),
                creation_position: Some(obj.position),
                creation_orientation: Some(obj.orientation),
                creation_scale: Some(obj.scale),
                list: Some(0),
                entity_type: Some(obj.shape.clone()),
                shape: Some(String::new()),
                create_location,
                ..Default::default()
            };
            let script_sync = item_quantity
                .filter(|q| q.is_non_default())
                .map(ItemQuantityState::encode_script_sync);
            if is_firearm_weapon_class(&obj.shape) {
                ReplicationMessage::CreateWeapon(CreateWeaponMsg {
                    vehicle,
                    script_synchronization: script_sync,
                    current_muzzle: Some(0),
                    muzzles: Some(vec![CreateWeaponMsg::default_empty_muzzle()]),
                    fsm_state: Some(CreateWeaponMsg::default_fsm_state()),
                })
                .encode_framed()
            } else {
                ReplicationMessage::CreateEntityAi(CreateEntityAiMsg {
                    vehicle,
                    script_synchronization: script_sync,
                })
                .encode_framed()
            }
        }
        EntityKind::Vehicle => {
            let create_location = if let Some(loc) = item_location {
                Some(encode_create_location(loc))
            } else if let Some(parent_oid) = parent_object_id {
                Some(encode_attachment_create_location(parent_oid, 0))
            } else {
                Some(encode_ground_create_location(
                    obj.position,
                    quat_from_matrix3(&obj.orientation),
                ))
            };
            let vehicle = CreateVehicleMsg {
                object_id: obj.object_id,
                is_static_creation: Some(false),
                is_destroyed: Some(obj.is_destroyed),
                is_custom_primary: Some(false),
                creation_position: Some(obj.position),
                creation_orientation: Some(obj.orientation),
                creation_scale: Some(obj.scale),
                list: Some(0),
                entity_type: Some(obj.shape.clone()),
                shape: Some(String::new()),
                create_location,
                ..Default::default()
            };
            if is_boat_vehicle_class(&obj.shape) {
                ReplicationMessage::CreateBoat(CreateTransportMsg::from_vehicle(vehicle))
                    .encode_framed()
            } else if is_car_vehicle_class(&obj.shape) {
                ReplicationMessage::CreateCar(CreateTransportMsg::from_vehicle(vehicle))
                    .encode_framed()
            } else {
                ReplicationMessage::CreateVehicle(vehicle).encode_framed()
            }
        }
    }
}

fn encode_update_for_object_into(
    obj: &NetworkObject,
    _player_profile: Option<&PlayerProfile>,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    match obj.kind {
        EntityKind::DayZPlayer => {
            // UpdateDayZPlayer(53): ULEB128(53) + 1B mask (bits 0..1) + ULEB128(object_id) + 51B ([49u16_le][49B]) state + empty inputForRemotes.
            // `DayZ_x64.exe!0x140AFC06E -> 0x140995EC0(r8b=0)` reads `[u16_le chunk_len][chunk_len bytes]`
            // for `Human::updateState`, and `0x140AFC076` skips `OnInputForRemote` when `len == 0`.
            let quat = quat_from_matrix3(&obj.orientation);
            let state = encode_dayz_player_update_state_array(obj.position, quat);
            let mut chunked_state = [0u8; 2 + PLAYER_UPDATE_STATE_BYTES];
            chunked_state[..2].copy_from_slice(&(state.len() as u16).to_le_bytes());
            chunked_state[2..].copy_from_slice(&state);
            write_uleb128_u32(buf, MSG_UPDATE_DAYZ_PLAYER);
            write_presence_mask_u64(buf, 0b11, 2);
            write_uleb128_u64(buf, obj.object_id);
            write_byte_array(buf, &chunked_state);
            write_byte_array(buf, &[]);
            Ok(())
        }
        // `DayZCreature::TransferMsg` (`DayZ_x64.exe!0x140b7179f`) explicitly rejects `op = 1`
        // (`UpdatePositionVehicle(37)`); creatures are driven via `UpdateDayZCreatureAIIncremental(58)`.
        EntityKind::DayZCreature => Ok(()),
        // Parented items (hands/cargo/attachment) are positioned relative to their parent via
        // `SJ_INVENTORY(5)` / `UpdateInventoryItem` and must not emit stray world-space updates.
        EntityKind::Item if obj.parent_net_id.is_some() => Ok(()),
        _ => {
            // UpdatePositionVehicle(37): ULEB128(37) + 1B mask (0b1111) + ULEB128(object_id) + deltaT/pos/mat3/flags.
            write_uleb128_u32(buf, MSG_UPDATE_POSITION_VEHICLE);
            write_presence_mask_u64(buf, 0x0F, 4);
            write_uleb128_u64(buf, obj.object_id);
            write_float(buf, 0.05, 4)?;
            write_vec3(buf, obj.position, 0)?;
            write_matrix3(buf, obj.orientation, 12)?;
            write_uleb128_u32(buf, 1);
            Ok(())
        }
    }
}

#[inline]
pub fn is_car_vehicle_class(classname: &str) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    low.starts_with("offroadhatchback")
        || low.starts_with("civiliansedan")
        || low.starts_with("hatchback_02")
        || low.starts_with("sedan_02")
        || low.starts_with("offroad_02")
        || low.starts_with("truck_01")
        || low.starts_with("motorbike_")
        || low == "carscript"
}

#[inline]
pub fn is_boat_vehicle_class(classname: &str) -> bool {
    let low = classname.trim().to_ascii_lowercase();
    low.starts_with("boat_") || low == "boatscript"
}

#[inline]
fn infer_creature_agr_kind(shape: &str) -> CreatureAgrKind {
    if shape.contains("CanisLupus") {
        CreatureAgrKind::Wolf
    } else if shape.contains("Ursus") {
        CreatureAgrKind::Bear
    } else if shape.contains("Cervus")
        || shape.contains("Capreolus")
        || shape.contains("Rangifer")
        || shape.contains("SusScrofa")
        || shape.contains("SusDomesticus")
        || shape.contains("BosTaurus")
        || shape.contains("CapraHircus")
        || shape.contains("OvisAries")
    {
        CreatureAgrKind::Herbivore
    } else if shape.contains("Lepus") || shape.contains("Gallus") || shape.contains("Vulpes") {
        CreatureAgrKind::AmbientLife
    } else {
        CreatureAgrKind::Infected
    }
}

fn encode_health_update_into(
    obj: &NetworkObject,
    player_profile: Option<&PlayerProfile>,
    buf: &mut Vec<u8>,
) -> Result<(), WireError> {
    let health = UpdateVehicleMsg::health_update(
        obj.object_id,
        obj.is_destroyed,
        obj.global_health_level,
        None,
    );
    match obj.kind {
        EntityKind::DayZCreature => ReplicationMessage::UpdateDayZCreature(
            UpdateDayZCreatureMsg::health_and_lod_update(
                obj.object_id,
                obj.is_destroyed,
                obj.global_health_level,
                None,
                Some(0),
            ),
        )
        .encode_framed_into(buf),
        EntityKind::DayZPlayer => ReplicationMessage::UpdatePerson(UpdatePersonMsg {
            vehicle: health,
            remote_player: player_profile.map(|p| p.dpnid as i32),
            ..Default::default()
        })
        .encode_framed_into(buf),
        EntityKind::Building => ReplicationMessage::UpdateBuilding(UpdateBuildingMsg {
            vehicle: health,
            door_states: Some(vec![0u8; 8]),
            ..Default::default()
        })
        .encode_framed_into(buf),
        EntityKind::Item => ReplicationMessage::UpdateInventoryItem(UpdateInventoryItemMsg {
            vehicle: health,
            ..Default::default()
        })
        .encode_framed_into(buf),
        EntityKind::StaticObject => ReplicationMessage::UpdateEntityAi(UpdateEntityAiMsg {
            vehicle: health,
            ..Default::default()
        })
        .encode_framed_into(buf),
        EntityKind::Vehicle => ReplicationMessage::UpdateVehicle(health).encode_framed_into(buf),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replication_wire::decode_message_packet;

    fn decode_framed(pkt: &[u8]) -> Result<ReplicationMessage, WireError> {
        let mut msgs = decode_message_packet(pkt)?;
        msgs.pop().ok_or(WireError::Truncated)
    }

    fn setup_runtime() -> WorldReplicationRuntime {
        let mut rt = WorldReplicationRuntime::new(7, 200.0).expect("runtime");
        rt.register_client(1).expect("client");
        rt.spawn_player(
            1,
            PlayerSpawnRequest {
                full_name: "Survivor".to_owned(),
                face: "SurvivorM_Mirek".to_owned(),
                position: [1000.0, 10.0, 1000.0],
                yaw_radians: 0.0,
                stance: 0,
                snap_to_terrain: false,
            },
            50,
        )
        .expect("spawn_player");
        rt.set_client_replication_ready(1, true);
        rt
    }

    #[test]
    fn firearm_spawns_with_valid_weapon_fsm_and_empty_muzzle() {
        let mut rt = setup_runtime();
        let _m4 = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "M4A1".to_owned(),
                    position: [1002.0, 10.0, 1002.0],
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                100,
            )
            .expect("spawn M4A1");
        let mut reliable = Vec::new();
        for step in 0..8 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .expect("tick");
            reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        let create_pkt = reliable
            .iter()
            .find_map(|p| match decode_framed(p).ok()? {
                ReplicationMessage::CreateWeapon(w) => Some(w),
                _ => None,
            })
            .expect("CreateWeapon message");
        assert_eq!(create_pkt.current_muzzle, Some(0));
        assert_eq!(
            create_pkt.muzzles.as_deref(),
            Some(&[vec![0x00, 0x00]][..]),
            "2-byte WeaponMuzzleCreate (currentMode=0, ammo=0)"
        );
        assert_eq!(
            create_pkt.fsm_state.as_deref(),
            Some(&[0x00u8][..]),
            "valid ParamsWriter WeaponFSM initial state"
        );
    }

    #[test]
    fn creature_transform_update_does_not_emit_update_position_vehicle() {
        let mut rt = setup_runtime();
        let zed = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::DayZCreature,
                    shape: "ZmbM_PatrolNormal_Autumn".to_owned(),
                    position: [1010.0, 10.0, 1010.0],
                    orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                    scale: 1.0,
                    parent_net_id: None,
                    local: false,
                    initial_flags: 0,
                },
                100,
            )
            .expect("spawn zed");
        let mut initial_reliable = Vec::new();
        for step in 0..8 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .expect("tick");
            initial_reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        assert!(initial_reliable.iter().any(|p| {
            matches!(
                decode_framed(p),
                Ok(ReplicationMessage::CreateDayZCreature(_))
            )
        }));
        assert!(initial_reliable.iter().any(|p| {
            matches!(
                decode_framed(p),
                Ok(ReplicationMessage::UpdateDayZCreature(_))
            )
        }));

        rt.update_entity_transform(zed, [1011.0, 10.0, 1010.0], None, 150)
            .expect("transform");
        let step2 = rt.tick_replication(1.50, false).expect("tick 2");
        assert!(
            step2[0].unreliable_packets.is_empty(),
            "DayZCreature must not emit UpdatePositionVehicle(37)"
        );
    }

    #[test]
    fn leaving_before_deferred_create_does_not_send_a_phantom_delete() {
        let mut rt = setup_runtime();
        let mut items = Vec::new();
        for _ in 0..12 {
            items.push(rt.spawn_world_object(NetworkObjectSpec {
                kind: EntityKind::Item,
                shape: "Apple".into(),
                position: [1001.0, 10.0, 1000.0],
                ..Default::default()
            }, 0).unwrap());
        }
        rt.tick_replication(0.0, true).unwrap();
        let pending = *items.iter().find(|&&id| !rt.client_bubble(1).unwrap().is_entity_created(id)).unwrap();
        let oid = rt.registry().get(pending).unwrap().object_id;
        rt.update_entity_transform(pending, [2000.0, 10.0, 1000.0], None, 1).unwrap();
        let tick = rt.tick_replication(0.1, true).unwrap();
        assert!(tick[0].left.contains(&pending));
        assert!(!tick[0].reliable_packets.iter().any(|pkt| {
            matches!(decode_framed(pkt), Ok(ReplicationMessage::DeleteObject(m)) if m.id == oid)
        }));
    }

    #[test]
    fn damaged_loot_replicates_health_after_entering_a_new_bubble() {
        let mut rt = setup_runtime();
        let id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Apple".into(),
                    position: [2000.0, 10.0, 1000.0],
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        rt.set_entity_health(id, 2, false, 0).unwrap();
        rt.tick_replication(1.0, true).unwrap();
        assert_eq!(rt.pending_dirty_count(), 0);
        rt.update_entity_transform(id, [1001.0, 10.0, 1000.0], None, 1100)
            .unwrap();
        let mut messages = Vec::new();
        for step in 0..8 {
            let batch = rt
                .tick_replication(1.1 + f64::from(step) * 0.05, step == 0)
                .unwrap();
            messages.extend(
                batch[0]
                    .reliable_packets
                    .iter()
                    .map(|p| decode_framed(p).unwrap()),
            );
        }
        let oid = rt.registry().get(id).unwrap().object_id;
        let create = messages
            .iter()
            .position(|msg| {
                matches!(msg,
            ReplicationMessage::CreateEntityAi(m) if m.vehicle.object_id == oid)
            })
            .unwrap();
        assert!(
            matches!(&messages[create + 1], ReplicationMessage::UpdateInventoryItem(m)
            if m.vehicle.global_health_level == Some(2) && m.vehicle.object_id == oid)
        );
    }

    #[test]
    fn apple_quantity_tracking_emits_msg_46_create_sync_and_delete_32() {
        let mut rt = setup_runtime();
        let apple_id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Apple".to_owned(),
                    position: [1001.0, 10.0, 1001.0],
                    ..Default::default()
                },
                100,
            )
            .unwrap();
        let q = rt.item_quantity(apple_id).expect("apple quantity initialized");
        assert_eq!(q.quantity, 125.0);
        assert_eq!(q.quantity_min, 0.0);
        assert_eq!(q.quantity_max, 125.0);
        assert!(q.has_food_stage);

        let (rem, upd_pkt) = rt.consume_item_quantity(apple_id, 50.0, 110).unwrap();
        assert_eq!(rem, 75.0);
        let pkt = upd_pkt.expect("UpdateEntityAIIncremental(46) packet");
        match decode_framed(&pkt).unwrap() {
            ReplicationMessage::UpdateEntityAiIncremental(m) => {
                let sync = m.script_synchronization.expect("scriptSynchronization");
                assert_eq!(
                    crate::wire_codec::decode_var_quantity_script_sync(&sync, 0.0, 125.0, true)
                        .unwrap(),
                    Some(75.0)
                );
            }
            other => panic!("unexpected msg: {other:?}"),
        }

        // Entering a client bubble after consumption attaches scriptSynchronization on CreateEntityAI(44).
        let mut reliable = Vec::new();
        for step in 0..5 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .unwrap();
            reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        let create_apple = reliable
            .iter()
            .find_map(|p| match decode_framed(p).ok()? {
                ReplicationMessage::CreateEntityAi(m)
                    if m.vehicle.entity_type.as_deref() == Some("Apple") =>
                {
                    Some(m)
                }
                _ => None,
            })
            .expect("CreateEntityAi for Apple");
        let sync = create_apple
            .script_synchronization
            .expect("non-default quantity included on CreateEntityAI(44)");
        assert_eq!(
            crate::wire_codec::decode_var_quantity_script_sync(&sync, 0.0, 125.0, true).unwrap(),
            Some(75.0)
        );

        let del_pkt = rt.despawn_world_object(apple_id).unwrap().expect("DeleteObject(32)");
        assert!(matches!(
            decode_framed(&del_pkt),
            Ok(ReplicationMessage::DeleteObject(_))
        ));
        assert!(rt.item_quantity(apple_id).is_none());

        // Verify per-class retail quantity defaults & unopened can exclusion
        assert_eq!(
            default_item_quantity_for_classname("Pear").map(|s| (s.quantity, s.layout)),
            Some((150.0, ItemNetSyncLayout::EdibleFoodStage))
        );
        assert_eq!(
            default_item_quantity_for_classname("SardinesCan_Opened").map(|s| (s.quantity, s.layout)),
            Some((100.0, ItemNetSyncLayout::EdibleNoFoodStage))
        );
        assert_eq!(
            default_item_quantity_for_classname("TunaCan_Opened").map(|s| (s.quantity, s.layout)),
            Some((250.0, ItemNetSyncLayout::EdibleNoFoodStage))
        );
        assert_eq!(
            default_item_quantity_for_classname("WaterBottle").map(|s| (s.quantity, s.layout)),
            Some((1000.0, ItemNetSyncLayout::BottleBase))
        );
        assert_eq!(
            default_item_quantity_for_classname("BandageDressing").map(|s| (s.quantity, s.layout)),
            Some((4.0, ItemNetSyncLayout::InventoryBase))
        );
        for unopened in [
            "TunaCan",
            "BakedBeansCan",
            "PeachesCan",
            "TacticalBaconCan",
            "SardinesCan",
            "SpaghettiCan",
            "UnknownFoodCan",
            "Pate",
            "Lunchmeat",
        ] {
            assert_eq!(
                default_item_quantity_for_classname(unopened),
                None,
                "unopened {unopened} has HasQuantity() == false"
            );
        }
    }

    #[test]
    fn move_inventory_item_into_hands_does_not_emit_update_position_vehicle() {
        let mut rt = setup_runtime();
        let player_net_id = rt.client(1).unwrap().player_net_id.unwrap();
        let player_oid = rt.registry.get(player_net_id).unwrap().object_id;
        let apple_id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Item,
                    shape: "Apple".to_owned(),
                    position: [1001.0, 10.0, 1001.0],
                    ..Default::default()
                },
                100,
            )
            .unwrap();
        let apple_oid = rt.registry.get(apple_id).unwrap().object_id;
        for step in 0..8 {
            let _ = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .unwrap();
        }

        let _ = rt
            .move_inventory_item(
                apple_id,
                CreateLocation::Hands {
                    parent_net_id: player_oid,
                },
                1100,
            )
            .unwrap();

        let batches = rt.tick_replication(1.45, false).unwrap();
        let all_pkts = batches[0]
            .reliable_packets
            .iter()
            .chain(batches[0].unreliable_packets.iter());
        for raw in all_pkts {
            if let Ok(ReplicationMessage::UpdatePositionVehicle(m)) = decode_framed(raw) {
                assert_ne!(
                    m.object_id, apple_oid,
                    "parented item in hands must not emit UpdatePositionVehicle(37)"
                );
            }
        }
    }

    #[test]
    fn building_create_and_health_update_carry_non_empty_door_states() {
        let mut rt = setup_runtime();
        let bldg_id = rt
            .spawn_world_object(
                NetworkObjectSpec {
                    kind: EntityKind::Building,
                    shape: "Land_House_1W01".to_owned(),
                    position: [1005.0, 10.0, 1005.0],
                    ..Default::default()
                },
                100,
            )
            .unwrap();
        let bldg_oid = rt.registry.get(bldg_id).unwrap().object_id;

        let mut reliable = Vec::new();
        for step in 0..8 {
            let batches = rt
                .tick_replication(1.0 + f64::from(step) * 0.05, step == 0)
                .unwrap();
            reliable.extend(batches[0].reliable_packets.iter().cloned());
        }
        let create_bldg = reliable
            .iter()
            .find_map(|p| match decode_framed(p).ok()? {
                ReplicationMessage::CreateBuilding(m) if m.vehicle.object_id == bldg_oid => Some(m),
                _ => None,
            })
            .expect("CreateBuilding(98)");
        assert!(
            create_bldg.door_states.as_deref().is_some_and(|ds| !ds.is_empty()),
            "CreateBuilding(98) must always carry non-empty door_states"
        );
        let obj = rt.registry.get(bldg_id).unwrap();
        let mut health_pkt = Vec::new();
        encode_health_update_into(obj, None, &mut health_pkt).unwrap();
        let update_bldg = match decode_framed(&health_pkt).expect("UpdateBuilding(99)") {
            ReplicationMessage::UpdateBuilding(m) => m,
            other => panic!("expected UpdateBuilding(99), got {other:?}"),
        };
        assert_eq!(update_bldg.vehicle.object_id, bldg_oid);
        assert!(
            update_bldg.door_states.as_deref().is_some_and(|ds| !ds.is_empty()),
            "UpdateBuilding(99) must always carry non-empty door_states"
        );
    }

    #[test]
    fn opened_food_cans_have_edible_no_food_stage_quantity_and_unopened_do_not() {
        for unopened in ["BrisketSpread", "Pajka", "BakedBeansCan", "UnknownFoodCan"] {
            assert_eq!(
                default_item_quantity_for_classname(unopened),
                None,
                "unopened {unopened} must have HasQuantity() == false"
            );
        }
        for (opened, expected_max) in [
            ("BrisketSpread_Opened", 200.0),
            ("Pajka_Opened", 200.0),
            ("BakedBeansCan_Opened", 400.0),
            ("SardinesCan_Opened", 100.0),
            ("TunaCan_Opened", 250.0),
            ("UnknownFoodCan_Opened", 400.0),
        ] {
            let q = default_item_quantity_for_classname(opened)
                .unwrap_or_else(|| panic!("expected quantity for {opened}"));
            assert_eq!(q.layout, ItemNetSyncLayout::EdibleNoFoodStage);
            assert!((q.quantity_max - expected_max).abs() < 1e-6);
            assert!((q.quantity - expected_max).abs() < 1e-6);
        }
    }
}
