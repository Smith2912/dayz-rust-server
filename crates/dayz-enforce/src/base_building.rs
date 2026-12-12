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
        let modulo = if self.digits_count >= 4 {
            10_000
        } else {
            1_000
        };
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

// Append-only order for the MAT1 extension of BB01.
const MATERIALS: &[&str] = &[
    "woodenlog",
    "woodenplank",
    "nail",
    "metalplate",
    "metalwire",
    "barbedwire",
    "camonet",
    "woodenstick",
    "longwoodenstick",
];

const KNOWN_PARTS: &[&str] = &[
    "base",            // 0
    "wall_base_down",  // 1
    "wall_base_up",    // 2
    "wall_wood_down",  // 3
    "wall_wood_up",    // 4
    "wall_metal_down", // 5
    "wall_metal_up",   // 6
    "wall_gate",       // 7
    "platform",        // 8
    "stairs",          // 9
    "roof",            // 10
    "barbedwire_1",    // 11
    "barbedwire_2",    // 12
    "camonet",         // 13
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

    pub fn save_payload(&self) -> Vec<u8> {
        let mut data = crate::world_storage::encode_world_base_structure_payload(
            self.sync_parts_01,
            self.sync_parts_02,
            self.sync_parts_03,
            self.gate_state,
            self.has_base,
            self.is_opened,
            self.combo_lock.as_ref().map(|l| {
                (
                    l.object_oid,
                    l.digits_count,
                    l.unlocked_combination,
                    l.is_locked,
                )
            }),
        );
        data.extend_from_slice(b"MAT1");
        for class in MATERIALS {
            data.extend_from_slice(
                &self
                    .attached_materials
                    .get(*class)
                    .copied()
                    .unwrap_or(0)
                    .to_le_bytes(),
            );
        }
        if let Some(lock) = &self.combo_lock {
            data.extend_from_slice(&lock.current_combination.to_le_bytes());
            data.push(lock.dial_index);
            data.extend_from_slice(&lock.raid_health.to_le_bytes());
        }
        data
    }

    pub fn restore_supplies(&mut self, data: &[u8]) {
        let start = if self.combo_lock.is_some() { 35 } else { 21 };
        let Some(tail) = data.get(start..).and_then(|x| x.strip_prefix(b"MAT1")) else {
            return;
        };
        if tail.len() != MATERIALS.len() * 2 + if self.combo_lock.is_some() { 9 } else { 0 } {
            return;
        }
        self.attached_materials.clear();
        for (&class, bytes) in MATERIALS.iter().zip(tail.chunks_exact(2)) {
            self.deposit(class, u16::from_le_bytes([bytes[0], bytes[1]]));
        }
        if let Some(lock) = &mut self.combo_lock {
            let b = &tail[MATERIALS.len() * 2..];
            let current = u32::from_le_bytes(b[..4].try_into().unwrap());
            let hp = f32::from_le_bytes(b[5..].try_into().unwrap());
            if current < 10u32.pow(lock.digits_count as u32)
                && b[4] < lock.digits_count
                && (0.0..=100.).contains(&hp)
            {
                lock.current_combination = current;
                lock.dial_index = b[4];
                lock.raid_health = hp;
            }
        }
    }

    pub fn is_locked(&self) -> bool {
        self.combo_lock.as_ref().is_some_and(|l| l.is_locked)
    }

    pub fn deposit(&mut self, class: &str, count: u16) -> bool {
        if count == 0 || !MATERIALS.contains(&class) {
            return false;
        }
        let current = self.attached_materials.get(class).copied().unwrap_or(0);
        let Some(total) = current.checked_add(count) else {
            return false;
        };
        self.attached_materials.insert(class.to_owned(), total);
        true
    }

    fn materials(&self, idx: usize) -> Option<&'static [(&'static str, u16)]> {
        use BaseStructureKind::*;
        Some(match (self.kind, idx) {
            (Fence, 0) => &[("woodenlog", 2)],
            (Watchtower, 0) => &[("woodenlog", 4)],
            (Flagpole, 0) => &[("woodenlog", 1)],
            (Shelter, 0) => &[("longwoodenstick", 4), ("woodenstick", 50)],
            (Fence | Watchtower, 1 | 2) => &[("woodenplank", 4), ("nail", 8)],
            (Fence | Watchtower, 3 | 4) => &[("woodenplank", 5), ("nail", 10)],
            (Fence | Watchtower, 5 | 6) => &[("metalplate", 3), ("nail", 12)],
            (Fence, 7) => &[("metalwire", 1)],
            (Fence | Watchtower, 8) => &[("woodenplank", 5), ("nail", 10)],
            (Fence | Watchtower, 9) => &[("woodenplank", 4), ("nail", 8)],
            (Watchtower, 10) => &[("metalplate", 6), ("nail", 20)],
            (Fence, 11 | 12) => &[("barbedwire", 1)],
            (Fence | Watchtower, 13) => &[("camonet", 1)],
            _ => return None,
        })
    }

    fn prerequisites(idx: usize) -> i32 {
        match idx {
            0 => 0,
            3 | 5 => 1 << 1,
            4 | 6 => 1 << 2,
            7 => (1 << 1) | (1 << 2),
            9 => 1 << 8,
            _ => 1,
        }
    }

    /// Validate dependencies and the full bill before debiting any material.
    pub fn construct(
        &mut self,
        part: &str,
        tool: &str,
        dismantle: bool,
    ) -> Result<BasePartOutcome, &'static str> {
        let idx = KNOWN_PARTS
            .iter()
            .position(|p| p.eq_ignore_ascii_case(part))
            .ok_or("unknown_part")?;
        let materials = self.materials(idx).ok_or("invalid_structure_part")?;
        if self.is_locked() || self.is_opened {
            return Err("gate_unavailable");
        }
        let correct_tool = match idx {
            0 if self.kind == BaseStructureKind::Shelter => tool.is_empty(),
            0 => matches!(tool, "shovel" | "fieldshovel" | "pickaxe" | "farminghoe"),
            7 | 11 | 12 => tool == "pliers",
            13 => tool.is_empty(),
            _ if dismantle => matches!(tool, "crowbar" | "hatchet" | "woodaxe" | "firefighteraxe"),
            _ => matches!(tool, "hammer" | "hatchet"),
        };
        if !correct_tool {
            return Err("wrong_tool");
        }
        let bit = 1 << idx;
        let built = self.sync_parts_01;
        if (built & bit != 0) != dismantle {
            return Err("part_state_mismatch");
        }
        if dismantle {
            if (0..KNOWN_PARTS.len())
                .any(|i| built & (1 << i) != 0 && Self::prerequisites(i) & bit != 0)
            {
                return Err("dependent_part");
            }
            for &(class, n) in materials {
                let qty = self.attached_materials.entry(class.into()).or_default();
                *qty = qty.saturating_add(n.div_ceil(2));
            }
            self.sync_parts_01 &= !bit;
            self.part_health[idx] = 0.;
        } else {
            let required = Self::prerequisites(idx);
            let conflict = match idx {
                3 | 4 => 1 << (idx + 2),
                5 | 6 => 1 << (idx - 2),
                _ => 0,
            };
            if built & required != required || built & conflict != 0 {
                return Err("part_dependency");
            }
            if materials
                .iter()
                .any(|&(class, n)| self.attached_materials.get(class).copied().unwrap_or(0) < n)
            {
                return Err("insufficient_materials");
            }
            for &(class, n) in materials {
                *self.attached_materials.get_mut(class).unwrap() -= n;
            }
            self.sync_parts_01 |= bit;
            self.part_health[idx] = 100.;
        }
        self.interacted_part_id = idx as i32;
        self.performed_action_id = if dismantle { 2 } else { 1 };
        self.refresh_derived_flags();
        Ok(BasePartOutcome {
            part_id: idx,
            part_name: KNOWN_PARTS[idx].into(),
            built: !dismantle,
            tool_wear: if tool.is_empty() {
                0.
            } else if dismantle {
                5.
            } else {
                4.
            },
            sync_parts_01: self.sync_parts_01,
            sync_parts_02: self.sync_parts_02,
            sync_parts_03: self.sync_parts_03,
            gate_state: self.gate_state,
        })
    }

    fn refresh_derived_flags(&mut self) {
        self.has_base = (self.sync_parts_01 & 1) != 0;
        let has_gate = (self.sync_parts_01 & (1 << 7)) != 0;
        let has_lower_or_upper =
            (self.sync_parts_01 & ((1 << 3) | (1 << 4) | (1 << 5) | (1 << 6))) != 0;
        self.gate_state = if !has_gate {
            0
        } else if has_lower_or_upper {
            2 // GATE_STATE_FULL
        } else {
            1 // GATE_STATE_PARTIAL
        };
    }

    pub fn can_toggle_gate(&self) -> bool {
        self.kind == BaseStructureKind::Fence && self.gate_state > 0 && !self.is_locked()
    }

    pub fn toggle_gate(&mut self, want_open: Option<bool>) -> Result<bool, &'static str> {
        if self.kind != BaseStructureKind::Fence || self.gate_state == 0 {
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
        if !self.can_toggle_gate() || self.is_opened {
            return;
        }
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
        for (name, n) in [
            ("woodenlog", 2),
            ("woodenplank", 13),
            ("metalwire", 1),
            ("nail", 26),
        ] {
            assert!(fence.deposit(name, n));
        }
        fence.construct("base", "shovel", false).unwrap();
        for part in ["wall_base_down", "wall_base_up"] {
            fence.construct(part, "hammer", false).unwrap();
        }
        assert_eq!(
            fence
                .construct("wall_gate", "pliers", false)
                .unwrap()
                .gate_state,
            1
        );
        assert_eq!(
            fence
                .construct("wall_wood_down", "hammer", false)
                .unwrap()
                .gate_state,
            2
        );
        fence.attach_combo_lock(501, 4, 4210);
        assert!(fence.is_locked());
        assert!(fence.toggle_gate(Some(true)).is_err());
        assert!(fence.construct("wall_gate", "pliers", true).is_err());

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

    #[test]
    fn persisted_supplies_and_partial_raid_resume_on_the_same_dial() {
        let mut st = BaseStructureState::new(1, "Fence", [0.; 3], 0.);
        st.deposit("nail", 22);
        st.gate_state = 1;
        st.attach_combo_lock(2, 3, 496);
        let lock = st.combo_lock.as_mut().unwrap();
        lock.next_dial();
        lock.dial_current_digit();
        assert!(!lock.apply_raid_damage(25.));
        let payload = st.save_payload();
        let mut resumed = BaseStructureState::new(3, "Fence", [0.; 3], 0.);
        let (oid, digits, code, locked) = crate::decode_world_base_structure_payload(&payload)
            .unwrap()
            .6
            .unwrap();
        assert!(locked);
        resumed.gate_state = 1;
        resumed.attach_combo_lock(oid, digits, code);
        resumed.restore_supplies(&payload);
        assert_eq!(resumed.attached_materials, st.attached_materials);
        assert_eq!(resumed.combo_lock, st.combo_lock);
        assert!(resumed.combo_lock.as_mut().unwrap().apply_raid_damage(75.));
        assert!(!resumed.is_locked());
    }

    #[test]
    fn construction_is_atomic_and_salvage_is_once_only() {
        let mut tower = BaseStructureState::new(1, "Watchtower", [0.; 3], 0.);
        tower.deposit("woodenlog", 4);
        tower.construct("base", "shovel", false).unwrap();
        tower.deposit("woodenplank", 4);
        let before = tower.clone();
        for name in ["bogus", "wall_gate", "wall_base_up", "base"] {
            assert!(tower.construct(name, "hammer", false).is_err());
            assert_eq!(tower, before);
        }
        tower.deposit("nail", 8);
        tower.construct("wall_base_up", "hammer", false).unwrap();
        assert!(tower.construct("base", "shovel", true).is_err());
        tower.construct("wall_base_up", "crowbar", true).unwrap();
        assert!(tower.construct("wall_base_up", "crowbar", true).is_err());
        assert_eq!(tower.attached_materials["nail"], 4);
        assert_eq!(tower.attached_materials["woodenplank"], 2);
    }
}
