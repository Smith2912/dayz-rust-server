//! Controlled, source-pinned initial MessageManager receiver containers.
use super::{
    construction::{ConstructionError, ConstructionPolicy},
    *,
};

const MESSAGE_HASH: [u8; 32] = [
    0x82, 0x45, 0xf0, 0x2e, 0x04, 0x17, 0xfb, 0x51, 0xbb, 0xaa, 0x50, 0x5e, 0x35, 0xb2, 0xca, 0x0d,
    0x48, 0x11, 0x14, 0x5b, 0xe4, 0xcb, 0xd6, 0x06, 0x76, 0x6f, 0xe6, 0xe0, 0x66, 0xc6, 0x3c, 0x19,
];
const CONSTANTS_HASH: [u8; 32] = [
    0x2d, 0x59, 0xd1, 0x02, 0x2f, 0xa2, 0x87, 0x45, 0xa2, 0x04, 0x35, 0x85, 0x1e, 0xff, 0x09, 0x08,
    0x22, 0xf8, 0xc4, 0x12, 0xb6, 0x1f, 0x44, 0x01, 0xff, 0xaa, 0xbd, 0x5b, 0x13, 0x5f, 0x11, 0xc0,
];
const CHANNELS: usize = 100;

/// Logical limits; neither allocator overhead nor process RSS are bounded.
#[derive(Debug, Clone, Copy)]
pub struct MessageLimits {
    pub max_phase_objects: usize,
    pub max_channels: usize,
}

// No receiver can be constructed or subscribed by this partial API.
#[derive(Debug)]
struct Receiver;

#[derive(Debug)]
pub struct MessageManager {
    source_type: Rc<PluginType>,
    channels_used: i32,
    channels: Vec<Vec<Receiver>>,
}
impl MessageManager {
    pub fn source_type(&self) -> &PluginType {
        &self.source_type
    }
    pub fn channels_used(&self) -> i32 {
        self.channels_used
    }
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }
    pub fn channel_receiver_count(&self, index: usize) -> Option<usize> {
        self.channels.get(index).map(Vec::len)
    }
}
impl PartialManager {
    pub fn message_manager(&self) -> Option<&MessageManager> {
        match self.plugins.get("PluginMessageManager") {
            Some(PluginObject::MessageManager(v)) => Some(v),
            _ => None,
        }
    }
}

impl PartialSession<'_, '_> {
    /// Retain the next source-selected object once, after three exact preceding
    /// objects. No native callback, subscribe, broadcast or hook is executed.
    pub fn construct_message_manager_once(
        &mut self,
        _policy: ConstructionPolicy,
        limits: MessageLimits,
    ) -> Result<&MessageManager, ConstructionError> {
        if self.message_manager_attempted {
            return Err(ConstructionError::AlreadyAttempted);
        }
        self.message_manager_attempted = true;
        if !self.sequence_completed || self.lifecycle.is_none() {
            return Err(ConstructionError::Prerequisite);
        }
        if limits.max_phase_objects > 64 || limits.max_channels > 4096 {
            return Err(ConstructionError::InvalidLimits);
        }
        let manager = self
            .global
            .as_ref()
            .ok_or(ConstructionError::Prerequisite)?;
        match (
            self.phase_objects.as_slice(),
            manager.plugins.get("PluginHorticulture"),
            manager.plugins.get("PluginRepairing"),
            manager.plugins.get("PluginPlayerStatus"),
        ) {
            (
                [
                    PluginObject::Horticulture(a),
                    PluginObject::Repairing(b),
                    PluginObject::PlayerStatus(c),
                ],
                Some(PluginObject::Horticulture(x)),
                Some(PluginObject::Repairing(y)),
                Some(PluginObject::PlayerStatus(z)),
            ) if Rc::ptr_eq(a, x) && Rc::ptr_eq(b, y) && Rc::ptr_eq(c, z) => {}
            _ => return Err(ConstructionError::Prerequisite),
        }
        let ty = manager
            .registry
            .get(3)
            .ok_or(ConstructionError::WrongType)?;
        if ty.name != "PluginMessageManager"
            || ty.source_chain.len() != 2
            || ty.source_chain[0] != MissionSpan::new(MissionOrigin::PackageMember(2766), 194..242)
            || ty.source_chain[1].origin != MissionOrigin::PackageMember(2718)
            || manager.plugins.contains_key(&ty.name)
        {
            return Err(ConstructionError::WrongType);
        }
        let package = self.plan.source().shared_package().package();
        for (idx, hash) in [(2766, MESSAGE_HASH), (109, CONSTANTS_HASH)] {
            let raw = package
                .stored_member_at(idx)
                .map_err(|_| ConstructionError::SourceMismatch)?;
            if <[u8; 32]>::from(Sha256::digest(raw)) != hash {
                return Err(ConstructionError::SourceMismatch);
            }
        }
        if self.phase_objects.len() >= limits.max_phase_objects || limits.max_channels < CHANNELS {
            return Err(ConstructionError::Capacity);
        }
        let ty = Rc::clone(ty);
        let mut channels = Vec::new();
        channels
            .try_reserve_exact(CHANNELS)
            .map_err(|_| ConstructionError::Allocation)?;
        for _ in 0..CHANNELS {
            channels.push(Vec::new());
        }
        self.phase_objects
            .try_reserve(1)
            .map_err(|_| ConstructionError::Allocation)?;
        let object = Rc::new(MessageManager {
            source_type: ty,
            channels_used: 0,
            channels,
        });
        let manager = self
            .global
            .as_mut()
            .ok_or(ConstructionError::Prerequisite)?;
        manager.plugins.insert(
            "PluginMessageManager".into(),
            PluginObject::MessageManager(Rc::clone(&object)),
        );
        self.phase_objects
            .push(PluginObject::MessageManager(object));
        self.sequence_next = Some(MissionSpan::new(
            MissionOrigin::PackageMember(2778),
            4907..4959,
        ));
        Ok(manager
            .message_manager()
            .expect("controlled object just inserted"))
    }
}
