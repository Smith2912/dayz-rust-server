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
        let mat1_len = MATERIALS.len() * 2 + if self.combo_lock.is_some() { 9 } else { 0 };
        if tail.len() < mat1_len {
            return;
        }
        let extra = &tail[mat1_len..];
        if !extra.is_empty() && !extra.starts_with(b"CT01") {
            return;
        }
        let tail = &tail[..mat1_len];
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

    pub fn extract_cargo_tail(data: &[u8], has_lock: bool) -> Option<&[u8]> {
        let start = if has_lock { 35 } else { 21 };
        let tail = data.get(start..)?.strip_prefix(b"MAT1")?;
        let mat1_len = MATERIALS.len() * 2 + if has_lock { 9 } else { 0 };
        let extra = tail.get(mat1_len..)?;
        extra.starts_with(b"CT01").then_some(extra)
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
            (Fence | Watchtower, 11 | 12) => &[("barbedwire", 1)],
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

    fn word(&self, word: u8) -> i32 {
        match word {
            0 => self.sync_parts_01,
            1 => self.sync_parts_02,
            2 => self.sync_parts_03,
            _ => 0,
        }
    }

    fn word_mut(&mut self, word: u8) -> &mut i32 {
        match word {
            0 => &mut self.sync_parts_01,
            1 => &mut self.sync_parts_02,
            _ => &mut self.sync_parts_03,
        }
    }

    fn resolve_watchtower_part(
        &self,
        low: &str,
    ) -> Result<(u8, u8, usize, &'static str, &'static [(&'static str, u16)], (u8, i32), Option<(u8, i32)>, u8), &'static str> {
        // tool_kind: 0 = shovel/dig, 1 = pliers, 2 = none, 3 = hammer/hatchet
        if let Some(rest) = low.strip_prefix("level_") {
            if self.kind != BaseStructureKind::Watchtower {
                return Err("invalid_structure_part");
            }
            let (lvl_byte, tail) = if let Some(t) = rest.strip_prefix("1_") {
                (1u8, t)
            } else if let Some(t) = rest.strip_prefix("2_") {
                (2u8, t)
            } else if let Some(t) = rest.strip_prefix("3_") {
                (3u8, t)
            } else {
                return Err("unknown_part");
            };
            match (lvl_byte, tail) {
                (1, "base") => return Ok((0, 0, 0, "level_1_base", &[("woodenlog", 4)], (0, 0), None, 0)),
                (1, "stairs") => return Ok((0, 9, 9, "level_1_stairs", &[("woodenplank", 4), ("nail", 8)], (0, 1), None, 3)),
                (1, "roof") => return Ok((0, 14, 14, "level_1_roof", &[("woodenplank", 5), ("nail", 10)], (0, 1), None, 3)),
                (1, "camonet") => return Ok((0, 13, 13, "level_1_camonet", &[("camonet", 1)], (0, 1), None, 2)),
                (1, "barbedwire_1") => return Ok((0, 11, 11, "level_1_barbedwire_1", &[("barbedwire", 1)], (0, 1), None, 1)),
                (1, "barbedwire_2") => return Ok((0, 12, 12, "level_1_barbedwire_2", &[("barbedwire", 1)], (0, 1), None, 1)),
                (2, "base") => return Ok((1, 0, 16, "level_2_base", &[("woodenlog", 4)], (0, 1), None, 3)),
                (2, "stairs") => return Ok((1, 1, 17, "level_2_stairs", &[("woodenplank", 4), ("nail", 8)], (1, 1), None, 3)),
                (2, "roof") => return Ok((1, 2, 18, "level_2_roof", &[("woodenplank", 5), ("nail", 10)], (1, 1), None, 3)),
                (2, "camonet") => return Ok((1, 3, 19, "level_2_camonet", &[("camonet", 1)], (1, 1), None, 2)),
                (3, "base") => return Ok((2, 0, 24, "level_3_base", &[("woodenlog", 4)], (1, 1), None, 3)),
                (3, "roof") => return Ok((2, 1, 25, "level_3_roof", &[("metalplate", 6), ("nail", 20)], (2, 1), None, 3)),
                (3, "camonet") => return Ok((2, 2, 26, "level_3_camonet", &[("camonet", 1)], (2, 1), None, 2)),
                _ => {}
            }
            if let Some(wall_rest) = tail.strip_prefix("wall_") {
                let (wall_idx, sub) = if let Some(s) = wall_rest.strip_prefix("1_") {
                    (1u8, s)
                } else if let Some(s) = wall_rest.strip_prefix("2_") {
                    (2u8, s)
                } else if let Some(s) = wall_rest.strip_prefix("3_") {
                    (3u8, s)
                } else {
                    (1u8, wall_rest)
                };
                if sub == "camonet" {
                    let (word, bit, pid, cname): (u8, u8, usize, &'static str) = match (lvl_byte, wall_idx) {
                        (1, 1) => (0, 13, 13, "level_1_wall_1_camonet"),
                        (1, 2) => (0, 27, 27, "level_1_wall_2_camonet"),
                        (1, 3) => (0, 28, 28, "level_1_wall_3_camonet"),
                        (2, 1) => (1, 3, 19, "level_2_wall_1_camonet"),
                        (2, 2) => (1, 22, 29, "level_2_wall_2_camonet"),
                        (2, 3) => (1, 23, 30, "level_2_wall_3_camonet"),
                        (3, 1) => (2, 2, 26, "level_3_wall_1_camonet"),
                        (3, 2) => (2, 21, 31, "level_3_wall_2_camonet"),
                        (3, 3) => (2, 22, 31, "level_3_wall_3_camonet"),
                        _ => return Err("unknown_part"),
                    };
                    let prereq_word = lvl_byte - 1;
                    return Ok((word, bit, pid, cname, &[("camonet", 1)], (prereq_word, 1), None, 2));
                }
                let (sub_idx, mats): (u8, &'static [(&'static str, u16)]) = match sub {
                    "base_down" => (0, &[("woodenplank", 4), ("nail", 8)]),
                    "base_up" => (1, &[("woodenplank", 4), ("nail", 8)]),
                    "wood_down" => (2, &[("woodenplank", 5), ("nail", 10)]),
                    "wood_up" => (3, &[("woodenplank", 5), ("nail", 10)]),
                    "metal_down" => (4, &[("metalplate", 3), ("nail", 12)]),
                    "metal_up" => (5, &[("metalplate", 3), ("nail", 12)]),
                    _ => return Err("unknown_part"),
                };
                let (word, base_bit): (u8, u8) = match (lvl_byte, wall_idx) {
                    (1, 1) => (0, 1),
                    (1, 2) => (0, 15),
                    (1, 3) => (0, 21),
                    (2, w) => (1, 4 + (w - 1) * 6),
                    (3, w) => (2, 3 + (w - 1) * 6),
                    _ => return Err("unknown_part"),
                };
                let bit = base_bit + sub_idx;
                let prereq = match sub_idx {
                    0 | 1 => (lvl_byte - 1, 1),
                    2 | 4 => (word, 1 << base_bit),
                    3 | 5 => (word, 1 << (base_bit + 1)),
                    _ => return Err("unknown_part"),
                };
                let conflict = match sub_idx {
                    2 | 3 => Some((word, 1 << (bit + 2))),
                    4 | 5 => Some((word, 1 << (bit - 2))),
                    _ => None,
                };
                let pid = (usize::from(word) * 10 + usize::from(bit)).min(31);
                let cname = match (lvl_byte, sub) {
                    (1, "base_down") => "level_1_wall_base_down",
                    (1, "base_up") => "level_1_wall_base_up",
                    (1, "wood_down") => "level_1_wall_wood_down",
                    (1, "wood_up") => "level_1_wall_wood_up",
                    (1, "metal_down") => "level_1_wall_metal_down",
                    (1, "metal_up") => "level_1_wall_metal_up",
                    (2, "base_down") => "level_2_wall_base_down",
                    (2, "base_up") => "level_2_wall_base_up",
                    (2, "wood_down") => "level_2_wall_wood_down",
                    (2, "wood_up") => "level_2_wall_wood_up",
                    (2, "metal_down") => "level_2_wall_metal_down",
                    (2, "metal_up") => "level_2_wall_metal_up",
                    (3, "base_down") => "level_3_wall_base_down",
                    (3, "base_up") => "level_3_wall_base_up",
                    (3, "wood_down") => "level_3_wall_wood_down",
                    (3, "wood_up") => "level_3_wall_wood_up",
                    (3, "metal_down") => "level_3_wall_metal_down",
                    _ => "level_3_wall_metal_up",
                };
                return Ok((word, bit, pid, cname, mats, prereq, conflict, 3));
            }
            return Err("unknown_part");
        }
        Err("unknown_part")
    }

    fn has_built_dependents(&self, word: u8, bit: u8) -> bool {
        let mask = 1 << bit;
        match word {
            0 if bit == 0 => {
                (self.sync_parts_01 & !1) != 0 || self.sync_parts_02 != 0 || self.sync_parts_03 != 0
            }
            0 => {
                if (0..KNOWN_PARTS.len())
                    .any(|i| (self.sync_parts_01 & (1 << i)) != 0 && Self::prerequisites(i) & mask != 0)
                {
                    return true;
                }
                for base_bit in [15u8, 21u8] {
                    if bit == base_bit && (self.sync_parts_01 & ((1 << (base_bit + 2)) | (1 << (base_bit + 4)))) != 0 {
                        return true;
                    }
                    if bit == base_bit + 1 && (self.sync_parts_01 & ((1 << (base_bit + 3)) | (1 << (base_bit + 5)))) != 0 {
                        return true;
                    }
                }
                false
            }
            1 if bit == 0 => (self.sync_parts_02 & !1) != 0 || self.sync_parts_03 != 0,
            1 => {
                for base_bit in [4u8, 10u8, 16u8] {
                    if bit == base_bit && (self.sync_parts_02 & ((1 << (base_bit + 2)) | (1 << (base_bit + 4)))) != 0 {
                        return true;
                    }
                    if bit == base_bit + 1 && (self.sync_parts_02 & ((1 << (base_bit + 3)) | (1 << (base_bit + 5)))) != 0 {
                        return true;
                    }
                }
                false
            }
            2 if bit == 0 => (self.sync_parts_03 & !1) != 0,
            2 => {
                for base_bit in [3u8, 9u8, 15u8] {
                    if bit == base_bit && (self.sync_parts_03 & ((1 << (base_bit + 2)) | (1 << (base_bit + 4)))) != 0 {
                        return true;
                    }
                    if bit == base_bit + 1 && (self.sync_parts_03 & ((1 << (base_bit + 3)) | (1 << (base_bit + 5)))) != 0 {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    /// Validate dependencies and the full bill before debiting any material.
    pub fn construct(
        &mut self,
        part: &str,
        tool: &str,
        dismantle: bool,
    ) -> Result<BasePartOutcome, &'static str> {
        let low = part.trim().to_ascii_lowercase();
        let (word, bit, pid, part_name, materials, prereq, conflict, tool_kind) =
            if let Some(idx) = KNOWN_PARTS.iter().position(|p| *p == low) {
                let mats = self.materials(idx).ok_or("invalid_structure_part")?;
                let req = Self::prerequisites(idx);
                let conf = match idx {
                    3 | 4 => Some((0u8, 1 << (idx + 2))),
                    5 | 6 => Some((0u8, 1 << (idx - 2))),
                    _ => None,
                };
                let tk = match idx {
                    0 if self.kind == BaseStructureKind::Shelter => 2,
                    0 => 0,
                    7 | 11 | 12 => 1,
                    13 => 2,
                    _ => 3,
                };
                (0u8, idx as u8, idx, KNOWN_PARTS[idx], mats, (0u8, req), conf, tk)
            } else {
                self.resolve_watchtower_part(&low)?
            };

        if self.is_locked() || self.is_opened {
            return Err("gate_unavailable");
        }
        let correct_tool = match tool_kind {
            0 => matches!(tool, "shovel" | "fieldshovel" | "pickaxe" | "farminghoe"),
            1 => tool == "pliers",
            2 => tool.is_empty(),
            _ if dismantle => matches!(tool, "crowbar" | "hatchet" | "woodaxe" | "firefighteraxe"),
            _ => matches!(tool, "hammer" | "hatchet"),
        };
        if !correct_tool {
            return Err("wrong_tool");
        }
        let mask = 1 << bit;
        let built = self.word(word);
        if (built & mask != 0) != dismantle {
            return Err("part_state_mismatch");
        }
        if dismantle {
            if self.has_built_dependents(word, bit) {
                return Err("dependent_part");
            }
            for &(class, n) in materials {
                let qty = self.attached_materials.entry(class.into()).or_default();
                *qty = qty.saturating_add(n.div_ceil(2));
            }
            *self.word_mut(word) &= !mask;
            self.part_health[pid.min(31)] = 0.;
        } else {
            let req_word = self.word(prereq.0);
            let conf_hit = conflict.is_some_and(|(cw, cm)| self.word(cw) & cm != 0);
            if req_word & prereq.1 != prereq.1 || conf_hit {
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
            *self.word_mut(word) |= mask;
            self.part_health[pid.min(31)] = 100.;
        }
        self.interacted_part_id = pid as i32;
        self.performed_action_id = if dismantle { 2 } else { 1 };
        self.refresh_derived_flags();
        Ok(BasePartOutcome {
            part_id: pid,
            part_name: part_name.into(),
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

    pub fn is_flag_raised(&self) -> bool {
        self.kind == BaseStructureKind::Flagpole && self.is_opened
    }

    pub fn raise_flag(&mut self) -> Result<bool, &'static str> {
        if self.kind != BaseStructureKind::Flagpole {
            return Err("not_a_flagpole");
        }
        if !self.has_base {
            return Err("flagpole_no_base");
        }
        if self.is_opened {
            return Err("flag_already_raised");
        }
        self.is_opened = true;
        self.gate_state = 1;
        self.performed_action_id = 1;
        Ok(true)
    }

    pub fn lower_flag(&mut self) -> Result<bool, &'static str> {
        if self.kind != BaseStructureKind::Flagpole {
            return Err("not_a_flagpole");
        }
        if !self.has_base {
            return Err("flagpole_no_base");
        }
        if !self.is_opened {
            return Err("flag_already_lowered");
        }
        self.is_opened = false;
        self.gate_state = 0;
        self.performed_action_id = 2;
        Ok(false)
    }

    pub fn can_fold(&self) -> bool {
        self.kind != BaseStructureKind::Tent
            && !self.has_base
            && self.sync_parts_01 == 0
            && self.sync_parts_02 == 0
            && self.sync_parts_03 == 0
            && !self.is_locked()
            && !self.is_opened
            && self.attached_materials.values().all(|&q| q == 0)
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

    #[test]
    fn watchtower_three_levels_barbed_wire_flagpole_and_mat1_cargo_tail() {
        let mut tower = BaseStructureState::new(10, "Watchtower", [100.0, 5.0, 100.0], 0.0);
        assert!(tower.can_fold());
        assert!(tower.deposit("woodenlog", 12));
        assert!(tower.deposit("woodenplank", 50));
        assert!(tower.deposit("metalplate", 12));
        assert!(tower.deposit("nail", 120));
        assert!(tower.deposit("barbedwire", 2));
        assert!(tower.deposit("camonet", 3));

        // Level 2 cannot be built before level 1 base.
        assert_eq!(
            tower.construct("level_2_base", "hammer", false).unwrap_err(),
            "part_dependency"
        );
        tower.construct("level_1_base", "shovel", false).unwrap();
        assert!(!tower.can_fold());
        tower.construct("level_1_stairs", "hammer", false).unwrap();
        tower.construct("level_1_roof", "hammer", false).unwrap();
        tower
            .construct("level_1_wall_2_base_down", "hammer", false)
            .unwrap();
        tower
            .construct("level_1_wall_2_wood_down", "hammer", false)
            .unwrap();
        tower.construct("barbedwire_1", "pliers", false).unwrap();

        // Level 2 & Level 3 construction.
        tower.construct("level_2_base", "hammer", false).unwrap();
        tower.construct("level_2_stairs", "hammer", false).unwrap();
        tower.construct("level_2_roof", "hammer", false).unwrap();
        tower
            .construct("level_2_wall_1_base_down", "hammer", false)
            .unwrap();
        tower
            .construct("level_2_wall_1_metal_down", "hammer", false)
            .unwrap();
        tower.construct("level_2_camonet", "", false).unwrap();

        tower.construct("level_3_base", "hammer", false).unwrap();
        tower
            .construct("level_3_wall_3_base_up", "hammer", false)
            .unwrap();
        tower
            .construct("level_3_wall_3_wood_up", "hammer", false)
            .unwrap();
        let roof3 = tower.construct("level_3_roof", "hammer", false).unwrap();
        assert!(roof3.sync_parts_01 != 0);
        assert!(roof3.sync_parts_02 != 0);
        assert!(roof3.sync_parts_03 != 0);

        // Dependent upper level blocks dismantling lower level base.
        assert_eq!(
            tower.construct("level_2_base", "crowbar", true).unwrap_err(),
            "dependent_part"
        );
        assert_eq!(
            tower.construct("level_1_base", "shovel", true).unwrap_err(),
            "dependent_part"
        );

        // Unmount barbed wire with pliers and verify salvage.
        tower.construct("barbedwire_1", "pliers", true).unwrap();
        assert_eq!(tower.attached_materials["barbedwire"], 2);

        // Dismantle level 3 cleanly.
        tower.construct("level_3_roof", "crowbar", true).unwrap();
        tower
            .construct("level_3_wall_3_wood_up", "crowbar", true)
            .unwrap();
        tower
            .construct("level_3_wall_3_base_up", "crowbar", true)
            .unwrap();
        tower.construct("level_3_base", "crowbar", true).unwrap();
        assert_eq!(tower.sync_parts_03, 0);

        // Flagpole raise / lower lifecycle.
        let mut flag = BaseStructureState::new(11, "TerritoryFlag", [0.0; 3], 0.0);
        assert_eq!(flag.raise_flag().unwrap_err(), "flagpole_no_base");
        flag.deposit("woodenlog", 1);
        flag.construct("base", "shovel", false).unwrap();
        assert_eq!(flag.raise_flag(), Ok(true));
        assert!(flag.is_flag_raised());
        assert_eq!(flag.lower_flag(), Ok(false));
        assert!(!flag.is_flag_raised());

        // Legacy BB01+MAT1 without cargo tail and BB01+MAT1+CT01 with cargo tail both restore supplies cleanly.
        let mut tent = BaseStructureState::new(12, "MediumTent", [5.0; 3], 0.0);
        tent.has_base = true;
        tent.deposit("camonet", 1);
        let legacy_payload = tent.save_payload();
        assert!(BaseStructureState::extract_cargo_tail(&legacy_payload, false).is_none());

        let mut tent_restored = BaseStructureState::new(12, "MediumTent", [5.0; 3], 0.0);
        tent_restored.restore_supplies(&legacy_payload);
        assert_eq!(tent_restored.attached_materials.get("camonet"), Some(&1));

        let mut payload_with_cargo = legacy_payload.clone();
        let cargo_bytes = crate::world_storage::encode_world_container_payload(
            0.1,
            None,
            &[crate::world_storage::PersistedChildItem {
                classname: "Apple".to_owned(),
                health01: 1.0,
                quantity: Some(125.0),
                wetness01: 0.0,
                is_attachment: false,
            }],
        );
        payload_with_cargo.extend_from_slice(&cargo_bytes);
        let mut tent_with_cargo = BaseStructureState::new(12, "MediumTent", [5.0; 3], 0.0);
        tent_with_cargo.restore_supplies(&payload_with_cargo);
        assert_eq!(tent_with_cargo.attached_materials.get("camonet"), Some(&1));
        let tail = BaseStructureState::extract_cargo_tail(&payload_with_cargo, false).unwrap();
        let (_, _, items) = crate::world_storage::decode_world_container_payload(tail).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].classname, "Apple");
    }
}
