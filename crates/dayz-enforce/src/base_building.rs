use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BaseStructureKind {
    Fence,
    Watchtower,
    Tent,
    Shelter,
    Flagpole,
}

impl BaseStructureKind {
    pub fn from_classname(classname: &str) -> Option<Self> {
        let low = classname.trim().to_ascii_lowercase();
        if low.starts_with("fence") {
            Some(Self::Fence)
        } else if low.starts_with("watchtower") {
            Some(Self::Watchtower)
        } else if low.contains("tent") {
            Some(Self::Tent)
        } else if low.contains("shelter") {
            Some(Self::Shelter)
        } else if low.contains("territoryflag") {
            Some(Self::Flagpole)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CombinationLockState {
    pub object_oid: u64,
    pub digits_count: u8,
    pub unlocked_combination: u32,
    pub current_combination: u32,
    pub dial_index: u8,
    pub is_locked: bool,
    pub raid_health: f32,
}

impl CombinationLockState {
    pub fn new(object_oid: u64, digits_count: u8, combination: u32) -> Self {
        let digits = if digits_count >= 4 { 4 } else { 3 };
        let modulo = if digits == 4 { 10_000 } else { 1_000 };
        let code = combination % modulo;
        Self {
            object_oid,
            digits_count: digits,
            unlocked_combination: code,
            current_combination: code,
            dial_index: 0,
            is_locked: false,
            raid_health: 100.0,
        }
    }

    pub fn lock(&mut self) {
        // Scramble current dial away from secret code on attach/lock.
        let modulo = if self.digits_count >= 4 { 10_000 } else { 1_000 };
        self.current_combination = (self.unlocked_combination + 1) % modulo;
        self.is_locked = true;
    }

    pub fn next_dial(&mut self) {
        self.dial_index = (self.dial_index + 1) % self.digits_count.max(1);
    }

    pub fn dial_current_digit(&mut self) -> bool {
        let pow10 = 10u32.pow(u32::from(self.dial_index));
        let cur_digit = (self.current_combination / pow10) % 10;
        let next_digit = (cur_digit + 1) % 10;
        self.current_combination =
            self.current_combination - cur_digit * pow10 + next_digit * pow10;
        if self.current_combination == self.unlocked_combination {
            self.is_locked = false;
            true
        } else {
            false
        }
    }

    pub fn apply_raid_damage(&mut self, damage: f32) -> bool {
        if !damage.is_finite() || damage <= 0.0 {
            return false;
        }
        self.raid_health = (self.raid_health - damage).max(0.0);
        if self.raid_health <= 0.0 {
            self.is_locked = false;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BasePartOutcome {
    pub part_id: usize,
    pub part_name: String,
    pub built: bool,
    pub tool_wear: f32,
    pub sync_parts_01: i32,
    pub sync_parts_02: i32,
    pub sync_parts_03: i32,
    pub gate_state: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaseStructureState {
    pub entity_oid: u64,
    pub kind: BaseStructureKind,
    pub classname: String,
    pub position: [f32; 3],
    pub yaw: f32,
    pub sync_parts_01: i32,
    pub sync_parts_02: i32,
    pub sync_parts_03: i32,
    pub interacted_part_id: i32,
    pub performed_action_id: i32,
    pub has_base: bool,
    pub is_opened: bool,
    pub gate_state: i32,
    pub part_health: [f32; 32],
    pub attached_materials: HashMap<String, u16>,
    pub combo_lock: Option<CombinationLockState>,
}

const KNOWN_PARTS: &[&str] = &[
    "base",                // 0
    "wall_base_down",      // 1
    "wall_base_up",        // 2
    "wall_wood_down",      // 3
    "wall_wood_up",        // 4
    "wall_metal_down",     // 5
    "wall_metal_up",       // 6
    "wall_gate",           // 7
    "platform",            // 8
    "stairs",              // 9
    "roof",                // 10
    "barbedwire_1",        // 11
    "barbedwire_2",        // 12
    "camonet",             // 13
];

impl BaseStructureState {
    pub fn new(entity_oid: u64, classname: &str, position: [f32; 3], yaw: f32) -> Self {
        let kind = BaseStructureKind::from_classname(classname).unwrap_or(BaseStructureKind::Fence);
        Self {
            entity_oid,
            kind,
            classname: classname.to_owned(),
            position,
            yaw,
            sync_parts_01: 0,
            sync_parts_02: 0,
            sync_parts_03: 0,
            interacted_part_id: 0,
            performed_action_id: 0,
            has_base: false,
            is_opened: false,
            gate_state: 0,
            part_health: [100.0; 32],
            attached_materials: HashMap::new(),
            combo_lock: None,
        }
    }

    pub fn is_locked(&self) -> bool {
        self.combo_lock.as_ref().is_some_and(|l| l.is_locked)
    }

    fn resolve_part_index(part_type: Option<&str>) -> (usize, String) {
        let raw = part_type.unwrap_or("wall_base_down").trim().to_ascii_lowercase();
        if let Some(pos) = KNOWN_PARTS.iter().position(|&p| p == raw) {
            return (pos, raw);
        }
        if raw.contains("gate") {
            return (7, raw);
        }
        if raw.contains("metal") && raw.contains("up") {
            return (6, raw);
        }
        if raw.contains("metal") {
            return (5, raw);
        }
        if raw.contains("wood") && raw.contains("up") {
            return (4, raw);
        }
        if raw.contains("wood") {
            return (3, raw);
        }
        if raw.contains("up") {
            return (2, raw);
        }
        if raw.contains("base") {
            return (0, raw);
        }
        (1, if raw.is_empty() { "wall_base_down".to_owned() } else { raw })
    }

    fn refresh_derived_flags(&mut self) {
        self.has_base = (self.sync_parts_01 & 1) != 0;
        let has_gate = (self.sync_parts_01 & (1 << 7)) != 0;
        let has_lower_or_upper = (self.sync_parts_01 & ((1 << 3) | (1 << 4) | (1 << 5) | (1 << 6))) != 0;
        self.gate_state = if !has_gate {
            0
        } else if has_lower_or_upper {
            2 // GATE_STATE_FULL
        } else {
            1 // GATE_STATE_PARTIAL
        };
    }

    pub fn build_part(&mut self, part_type: Option<&str>) -> BasePartOutcome {
        let (idx, part_name) = Self::resolve_part_index(part_type);
        let bit = 1i32 << (idx as u32).min(30);
        self.sync_parts_01 |= bit;
        // Base is implicitly established if building frame/wall parts.
        if idx > 0 {
            self.sync_parts_01 |= 1;
        }
        self.part_health[idx.min(31)] = 100.0;
        self.interacted_part_id = idx as i32;
        self.performed_action_id = 1;
        self.refresh_derived_flags();
        BasePartOutcome {
            part_id: idx,
            part_name,
            built: true,
            tool_wear: 4.0,
            sync_parts_01: self.sync_parts_01,
            sync_parts_02: self.sync_parts_02,
            sync_parts_03: self.sync_parts_03,
            gate_state: self.gate_state,
        }
    }

    pub fn dismantle_part(&mut self, part_type: Option<&str>) -> Result<BasePartOutcome, &'static str> {
        if self.is_locked() {
            return Err("gate_is_locked");
        }
        let (idx, part_name) = Self::resolve_part_index(part_type);
        let bit = 1i32 << (idx as u32).min(30);
        self.sync_parts_01 &= !bit;
        self.part_health[idx.min(31)] = 0.0;
        self.interacted_part_id = idx as i32;
        self.performed_action_id = 2;
        self.refresh_derived_flags();
        if self.gate_state == 0 {
            self.is_opened = false;
        }
        Ok(BasePartOutcome {
            part_id: idx,
            part_name,
            built: false,
            tool_wear: 5.0,
            sync_parts_01: self.sync_parts_01,
            sync_parts_02: self.sync_parts_02,
            sync_parts_03: self.sync_parts_03,
            gate_state: self.gate_state,
        })
    }

    pub fn can_toggle_gate(&self) -> bool {
        self.kind == BaseStructureKind::Fence && self.gate_state > 0 && !self.is_locked()
    }

    pub fn toggle_gate(&mut self, want_open: Option<bool>) -> Result<bool, &'static str> {
        if self.gate_state == 0 {
            return Err("not_a_gate");
        }
        if self.is_locked() {
            return Err("gate_is_locked");
        }
        let next = want_open.unwrap_or(!self.is_opened);
        self.is_opened = next;
        Ok(next)
    }

    pub fn attach_combo_lock(&mut self, lock_oid: u64, digits: u8, combo: u32) {
        let mut lock = CombinationLockState::new(lock_oid, digits, combo);
        lock.lock();
        self.combo_lock = Some(lock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fence_gate_and_combo_lock_build_lock_dial_unlock_and_dismantle() {
        let mut fence = BaseStructureState::new(500, "Fence", [5000.0, 10.0, 5000.0], 0.0);
        assert_eq!(fence.build_part(Some("base")).part_id, 0);
        assert_eq!(fence.build_part(Some("wall_gate")).gate_state, 1);
        assert_eq!(fence.build_part(Some("wall_wood_down")).gate_state, 2);

        fence.attach_combo_lock(501, 4, 4210);
        assert!(fence.is_locked());
        assert!(fence.toggle_gate(Some(true)).is_err());
        assert!(fence.dismantle_part(Some("wall_gate")).is_err());

        // Current combo starts at 4211 -> dial digit 0 (ones) 9 times back to 4210!
        let lock = fence.combo_lock.as_mut().unwrap();
        let mut unlocked = false;
        for _ in 0..9 {
            if lock.dial_current_digit() {
                unlocked = true;
            }
        }
        assert!(unlocked);
        assert!(!fence.is_locked());
        assert_eq!(fence.toggle_gate(Some(true)), Ok(true));
        assert!(fence.is_opened);
    }
}
