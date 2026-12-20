use super::*;
use crate::wire_codec::{
    AnimalUpdateState, INFECTED_CMD_CRAWL, INFECTED_CMD_VAULT, InfectedAnimCommand,
};

impl CreatureAgent {
    /// Send once on entry and once to any observer who joins during the motion.
    pub fn infected_motion(&self) -> Option<InfectedAnimCommand> {
        if !self.alive || self.kind != CreatureKind::Infected {
            return None;
        }
        if self.crawling {
            return Some(InfectedAnimCommand {
                command_id: INFECTED_CMD_CRAWL,
                int_param: 0,
                float_param: 1.0,
            });
        }
        if let Some(vault) = self.vault.as_deref() {
            return Some(InfectedAnimCommand {
                command_id: INFECTED_CMD_VAULT,
                int_param: vault.vault_type(),
                float_param: 0.0,
            });
        }
        None
    }

    /// Map achieved velocity into each graph's speed range. The species-specific
    /// variable indices are handled by the wire codec.
    pub fn animal_update_state(&self, lod_override: Option<u8>) -> AnimalUpdateState {
        let max = if self.kind == CreatureKind::Bear {
            9.0
        } else {
            5.0
        };
        let speed = if self.anim_speed() == 0. {
            0.
        } else {
            let desired = (self.velocity[0] * self.velocity[0] + self.velocity[2] * self.velocity[2]).sqrt();
            let achieved = self.actual_speed_mps.unwrap_or(desired).min(desired);
            max * (achieved / self.kind.chase_speed()).clamp(0., 1.)
        };
        let alert_level = match self.brain {
            AiBrainState::Idle | AiBrainState::Dead | AiBrainState::Wander => 0,
            AiBrainState::Alert => 1,
            AiBrainState::Chase => 2,
            AiBrainState::Flee => 3,
            AiBrainState::Attack => 4,
        };
        let health = self.health / self.max_health;
        AnimalUpdateState {
            lod_override,
            speed,
            turn_deg: if self.alive && self.last_turn_delta_deg.abs() > 0.5 {
                self.last_turn_delta_deg
            } else {
                0.
            },
            alert_level: Some(alert_level),
            injury_level: Some(if health <= 0.3 {
                2
            } else if health <= 0.65 {
                1
            } else {
                0
            }),
            ..Default::default()
        }
    }
}
