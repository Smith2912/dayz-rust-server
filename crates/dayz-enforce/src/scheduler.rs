//! Runtime scheduler for `db/messages.xml` server broadcasts and bounded
//! structured admin/admission audit logging (`ServerMessageScheduler`, `AdminAuditLog`).

use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fmt::{self, Write as _},
};

pub const DEFAULT_ADMIN_AUDIT_CAPACITY: usize = 1024;
pub const MAX_AUDIT_FIELD_BYTES: usize = 256;
const STANDARD_DEADLINE_MILESTONE_MINS: &[u64] = &[60, 45, 30, 20, 15, 10, 5, 4, 3, 2, 1];

/// A single parsed server message rule driving [`ServerMessageScheduler`].
///
/// Mirrors DayZ `db/messages.xml` fields using seconds for `<delay>` / `<repeat>`
/// and minutes for `<deadline>` countdowns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledMessageRule {
    pub delay_secs: u64,
    pub repeat_secs: u64,
    pub deadline_mins: u64,
    pub on_connect: bool,
    pub shutdown: bool,
    pub text: String,
}

impl ScheduledMessageRule {
    /// Creates a rule using seconds for `delay_secs` / `repeat_secs` and minutes for `deadline_mins`.
    pub fn new(
        delay_secs: u64,
        repeat_secs: u64,
        deadline_mins: u64,
        on_connect: bool,
        shutdown: bool,
        text: impl Into<String>,
    ) -> Self {
        Self {
            delay_secs,
            repeat_secs,
            deadline_mins,
            on_connect,
            shutdown,
            text: text.into(),
        }
    }

    /// Convenience constructor converting XML minute-based `<delay>` and `<repeat>` into seconds.
    pub fn from_minutes(
        delay_mins: u64,
        repeat_mins: u64,
        deadline_mins: u64,
        on_connect: bool,
        shutdown: bool,
        text: impl Into<String>,
    ) -> Self {
        Self::new(
            delay_mins.saturating_mul(60),
            repeat_mins.saturating_mul(60),
            deadline_mins,
            on_connect,
            shutdown,
            text,
        )
    }

    /// Retail `DayZServer_x64.exe` `db/messages.xml` constructor: `<delay>` and `<repeat>`
    /// are converted from minutes to seconds (`* 60`), `<deadline>` stays in minutes, and
    /// `<shutdown>` only arms when `deadline_mins > 0` (`0x1408FA8F8..0x1408FA90F`).
    pub fn from_xml_minutes(
        delay_mins: u64,
        repeat_mins: u64,
        deadline_mins: u64,
        on_connect: bool,
        shutdown: bool,
        text: impl Into<String>,
    ) -> Self {
        Self::from_minutes(
            delay_mins,
            repeat_mins,
            deadline_mins,
            on_connect,
            shutdown && deadline_mins > 0,
            text,
        )
    }

    fn has_placeholders(&self) -> bool {
        self.text.contains("#name") || self.text.contains("#tmin") || self.text.contains("#port")
    }
}

/// Output broadcast or shutdown event produced by [`ServerMessageScheduler`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledBroadcast {
    pub rule_index: usize,
    pub text: String,
    pub delay_secs: u64,
    pub remaining_minutes: Option<u64>,
    pub on_connect: bool,
    pub shutdown_due: bool,
}

#[derive(Debug, Clone)]
struct RuleRuntimeState {
    next_fire_ms: Option<u64>,
    fired_once: bool,
    shutdown_triggered: bool,
    last_milestone_min: Option<u64>,
    has_placeholders: bool,
}

/// Deterministic, low-allocation runtime scheduler for server messages (`<delay>`,
/// `<repeat>`, `<onconnect>`, `<deadline>` + `#name`/`#tmin`, and one-shot `<shutdown>`).
#[derive(Debug, Clone)]
pub struct ServerMessageScheduler {
    rules: Vec<ScheduledMessageRule>,
    states: Vec<RuleRuntimeState>,
    server_port: u16,
    start_ms: Option<u64>,
    last_tick_ms: Option<u64>,
    shutdown_due: bool,
}

impl Default for ServerMessageScheduler {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl ServerMessageScheduler {
    /// Constructs a scheduler anchored lazily on the first [`Self::tick`] call (default `#port = 2302`).
    pub fn new(rules: Vec<ScheduledMessageRule>) -> Self {
        let states = rules
            .iter()
            .map(|r| RuleRuntimeState {
                next_fire_ms: None,
                fired_once: false,
                shutdown_triggered: false,
                last_milestone_min: None,
                has_placeholders: r.has_placeholders(),
            })
            .collect();
        Self {
            rules,
            states,
            server_port: 2302,
            start_ms: None,
            last_tick_ms: None,
            shutdown_due: false,
        }
    }

    /// Constructs a scheduler anchored immediately at `start_ms`.
    pub fn with_start_ms(start_ms: u64, rules: Vec<ScheduledMessageRule>) -> Self {
        let mut scheduler = Self::new(rules);
        scheduler.anchor_at(start_ms);
        scheduler
    }

    pub fn with_server_port(mut self, port: u16) -> Self {
        self.server_port = port;
        self
    }

    pub fn set_server_port(&mut self, port: u16) {
        self.server_port = port;
    }

    pub fn server_port(&self) -> u16 {
        self.server_port
    }

    pub fn rules(&self) -> &[ScheduledMessageRule] {
        &self.rules
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Returns `true` once any `<deadline>` + `<shutdown>` rule has reached expiration.
    pub fn is_shutdown_due(&self) -> bool {
        self.shutdown_due
    }

    fn anchor_at(&mut self, start_ms: u64) {
        self.start_ms = Some(start_ms);
        self.last_tick_ms = Some(start_ms);
        for (rule, state) in self.rules.iter().zip(self.states.iter_mut()) {
            let delay_ms = rule.delay_secs.saturating_mul(1000);
            let repeat_ms = rule.repeat_secs.saturating_mul(1000);
            state.next_fire_ms = if rule.deadline_mins > 0 {
                if repeat_ms > 0 {
                    Some(start_ms.saturating_add(if delay_ms > 0 { delay_ms } else { repeat_ms }))
                } else if delay_ms > 0 {
                    Some(start_ms.saturating_add(delay_ms))
                } else {
                    Some(start_ms)
                }
            } else if rule.repeat_secs > 0 {
                Some(start_ms.saturating_add(if delay_ms > 0 { delay_ms } else { repeat_ms }))
            } else if !rule.on_connect {
                Some(start_ms.saturating_add(delay_ms))
            } else {
                None
            };
        }
    }

    /// Evaluates due scheduled broadcasts and `<deadline>`/`<shutdown>` triggers at `now_ms`.
    /// Performs zero allocations when no message is due.
    pub fn tick(&mut self, now_ms: u64, server_name: &str, out: &mut Vec<ScheduledBroadcast>) {
        if self.rules.is_empty() {
            return;
        }
        let anchor_ms = match self.start_ms {
            Some(ms) => ms,
            None => {
                self.anchor_at(now_ms);
                now_ms
            }
        };
        let effective_now = now_ms.max(self.last_tick_ms.unwrap_or(anchor_ms));
        self.last_tick_ms = Some(effective_now);

        for (idx, (rule, state)) in self.rules.iter().zip(self.states.iter_mut()).enumerate() {
            if rule.deadline_mins > 0 {
                let deadline_ms = rule.deadline_mins.saturating_mul(60_000);
                let end_ms = anchor_ms.saturating_add(deadline_ms);

                if effective_now >= end_ms {
                    if rule.shutdown && !state.shutdown_triggered {
                        state.shutdown_triggered = true;
                        self.shutdown_due = true;
                        out.push(ScheduledBroadcast {
                            rule_index: idx,
                            text: format_rule_text(
                                rule,
                                state.has_placeholders,
                                server_name,
                                self.server_port,
                                Some(0),
                            ),
                            delay_secs: rule.delay_secs,
                            remaining_minutes: Some(0),
                            on_connect: false,
                            shutdown_due: true,
                        });
                    }
                    continue;
                }

                let remaining_ms = end_ms - effective_now;
                let tmin = remaining_ms.div_ceil(60_000);
                let delay_ms = rule.delay_secs.saturating_mul(1000);
                let past_delay = effective_now >= anchor_ms.saturating_add(delay_ms);

                if rule.repeat_secs > 0 {
                    let repeat_ms = rule.repeat_secs.saturating_mul(1000);
                    if let Some(due_ms) = state.next_fire_ms
                        && effective_now >= due_ms
                    {
                        out.push(ScheduledBroadcast {
                            rule_index: idx,
                            text: format_rule_text(
                                rule,
                                state.has_placeholders,
                                server_name,
                                self.server_port,
                                Some(tmin),
                            ),
                            delay_secs: rule.delay_secs,
                            remaining_minutes: Some(tmin),
                            on_connect: false,
                            shutdown_due: false,
                        });
                        let elapsed_since_due = effective_now - due_ms;
                        let jumps = (elapsed_since_due / repeat_ms).saturating_add(1);
                        state.next_fire_ms = Some(due_ms.saturating_add(jumps.saturating_mul(repeat_ms)));
                    }
                } else if past_delay && should_emit_deadline_milestone(tmin, state) {
                    state.last_milestone_min = Some(tmin);
                    out.push(ScheduledBroadcast {
                        rule_index: idx,
                        text: format_rule_text(
                            rule,
                            state.has_placeholders,
                            server_name,
                            self.server_port,
                            Some(tmin),
                        ),
                        delay_secs: rule.delay_secs,
                        remaining_minutes: Some(tmin),
                        on_connect: false,
                        shutdown_due: false,
                    });
                }
                continue;
            }

            if rule.repeat_secs > 0 {
                let repeat_ms = rule.repeat_secs.saturating_mul(1000);
                if let Some(due_ms) = state.next_fire_ms
                    && effective_now >= due_ms
                {
                    out.push(ScheduledBroadcast {
                        rule_index: idx,
                        text: format_rule_text(
                            rule,
                            state.has_placeholders,
                            server_name,
                            self.server_port,
                            None,
                        ),
                        delay_secs: rule.delay_secs,
                        remaining_minutes: None,
                        on_connect: false,
                        shutdown_due: false,
                    });
                    let elapsed_since_due = effective_now - due_ms;
                    let jumps = (elapsed_since_due / repeat_ms).saturating_add(1);
                    state.next_fire_ms = Some(due_ms.saturating_add(jumps.saturating_mul(repeat_ms)));
                }
            } else if !rule.on_connect
                && !state.fired_once
                && let Some(due_ms) = state.next_fire_ms
                && effective_now >= due_ms
            {
                state.fired_once = true;
                out.push(ScheduledBroadcast {
                    rule_index: idx,
                    text: format_rule_text(
                        rule,
                        state.has_placeholders,
                        server_name,
                        self.server_port,
                        None,
                    ),
                    delay_secs: rule.delay_secs,
                    remaining_minutes: None,
                    on_connect: false,
                    shutdown_due: false,
                });
            }
        }
    }

    /// Emits all `<onconnect>` welcome/notice messages with expanded `#name`/`#tmin`/`#port`.
    pub fn on_player_connect(&self, server_name: &str, out: &mut Vec<ScheduledBroadcast>) {
        if self.rules.is_empty() {
            return;
        }
        let now_ms = self.last_tick_ms.or(self.start_ms).unwrap_or(0);
        let anchor_ms = self.start_ms.unwrap_or(now_ms);

        for (idx, (rule, state)) in self.rules.iter().zip(self.states.iter()).enumerate() {
            if !rule.on_connect {
                continue;
            }
            let remaining_minutes = if rule.deadline_mins > 0 {
                let end_ms = anchor_ms.saturating_add(rule.deadline_mins.saturating_mul(60_000));
                if now_ms >= end_ms {
                    Some(0)
                } else {
                    Some((end_ms - now_ms).div_ceil(60_000))
                }
            } else {
                None
            };
            out.push(ScheduledBroadcast {
                rule_index: idx,
                text: format_rule_text(
                    rule,
                    state.has_placeholders,
                    server_name,
                    self.server_port,
                    remaining_minutes,
                ),
                delay_secs: rule.delay_secs,
                remaining_minutes,
                on_connect: true,
                shutdown_due: false,
            });
        }
    }
}

fn should_emit_deadline_milestone(tmin: u64, state: &RuleRuntimeState) -> bool {
    if state.last_milestone_min == Some(tmin) {
        return false;
    }
    if state.last_milestone_min.is_none() {
        return true;
    }
    tmin <= 10 || STANDARD_DEADLINE_MILESTONE_MINS.contains(&tmin)
}

fn format_rule_text(
    rule: &ScheduledMessageRule,
    has_placeholders: bool,
    server_name: &str,
    server_port: u16,
    remaining_minutes: Option<u64>,
) -> String {
    if !has_placeholders {
        return rule.text.clone();
    }
    let mut out = String::with_capacity(rule.text.len() + server_name.len() + 8);
    expand_placeholders_with_port_into(
        &rule.text,
        server_name,
        Some(server_port),
        remaining_minutes,
        &mut out,
    );
    out
}

/// Expands `#name` and `#tmin` placeholders into `dst`.
pub fn expand_placeholders_into(
    template: &str,
    server_name: &str,
    remaining_minutes: Option<u64>,
    dst: &mut String,
) {
    expand_placeholders_with_port_into(template, server_name, None, remaining_minutes, dst);
}

/// Expands `#name`, `#tmin`, and `#port` placeholders into `dst` (matching `DayZServer_x64.exe`).
pub fn expand_placeholders_with_port_into(
    template: &str,
    server_name: &str,
    server_port: Option<u16>,
    remaining_minutes: Option<u64>,
    dst: &mut String,
) {
    let mut rest = template;
    while let Some(hash_idx) = rest.find('#') {
        dst.push_str(&rest[..hash_idx]);
        let after = &rest[hash_idx..];
        if let Some(tail) = after.strip_prefix("#name") {
            dst.push_str(server_name);
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("#tmin") {
            let mins = remaining_minutes.unwrap_or(0);
            let _ = write!(dst, "{mins}");
            rest = tail;
        } else if let Some(port) = server_port
            && let Some(tail) = after.strip_prefix("#port")
        {
            let _ = write!(dst, "{port}");
            rest = tail;
        } else {
            dst.push('#');
            rest = &after[1..];
        }
    }
    dst.push_str(rest);
}

/// Structured admin & admission event kind for audit logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminActionKind {
    Kick,
    Ban,
    AddBan,
    RemoveBan,
    Broadcast,
    Shutdown,
    ReloadBans,
    WhitelistReject,
    BanReject,
}

impl AdminActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kick => "kick",
            Self::Ban => "ban",
            Self::AddBan => "add_ban",
            Self::RemoveBan => "remove_ban",
            Self::Broadcast => "broadcast",
            Self::Shutdown => "shutdown",
            Self::ReloadBans => "reload_bans",
            Self::WhitelistReject => "whitelist_reject",
            Self::BanReject => "ban_reject",
        }
    }
}

impl fmt::Display for AdminActionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Sanitized single audit record (never stores raw RCON passwords or auth secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminAuditEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub kind: AdminActionKind,
    pub actor: String,
    pub target: Option<String>,
    pub duration_minutes: Option<u32>,
    pub detail: String,
}

impl AdminAuditEntry {
    pub fn new(
        seq: u64,
        timestamp_ms: u64,
        kind: AdminActionKind,
        actor: impl AsRef<str>,
        target: Option<&str>,
        duration_minutes: Option<u32>,
        detail: impl AsRef<str>,
    ) -> Self {
        Self {
            seq,
            timestamp_ms,
            kind,
            actor: sanitize_audit_text(actor.as_ref(), 64),
            target: target.map(|t| sanitize_audit_text(t, 96)),
            duration_minutes,
            detail: sanitize_audit_text(detail.as_ref(), MAX_AUDIT_FIELD_BYTES),
        }
    }

    pub fn to_json_line(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// Bounded ring buffer retaining the most recent [`AdminAuditEntry`] records.
#[derive(Debug, Clone)]
pub struct AdminAuditLog {
    capacity: usize,
    next_seq: u64,
    entries: VecDeque<AdminAuditEntry>,
}

impl Default for AdminAuditLog {
    fn default() -> Self {
        Self::new(DEFAULT_ADMIN_AUDIT_CAPACITY)
    }
}

impl AdminAuditLog {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            next_seq: 1,
            entries: VecDeque::with_capacity(cap.min(DEFAULT_ADMIN_AUDIT_CAPACITY)),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_recorded(&self) -> u64 {
        self.next_seq - 1
    }

    pub fn record(
        &mut self,
        timestamp_ms: u64,
        kind: AdminActionKind,
        actor: impl AsRef<str>,
        target: Option<&str>,
        duration_minutes: Option<u32>,
        detail: impl AsRef<str>,
    ) -> &AdminAuditEntry {
        if self.entries.len() >= self.capacity {
            let _ = self.entries.pop_front();
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let entry = AdminAuditEntry::new(
            seq,
            timestamp_ms,
            kind,
            actor,
            target,
            duration_minutes,
            detail,
        );
        self.entries.push_back(entry);
        self.entries.back().expect("pushed entry exists")
    }

    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &AdminAuditEntry> {
        self.entries.iter()
    }

    pub fn recent(&self, limit: usize) -> Vec<&AdminAuditEntry> {
        let count = limit.min(self.entries.len());
        let start = self.entries.len() - count;
        self.entries.range(start..).collect()
    }

    pub fn export_json_lines(&self) -> Result<String, serde_json::Error> {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&entry.to_json_line()?);
            out.push('\n');
        }
        Ok(out)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn sanitize_audit_text(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if out.len() + mapped.len_utf8() > max_bytes {
            break;
        }
        out.push(mapped);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_repeat_onconnect_deadline_and_shutdown_trigger() {
        let rules = vec![
            // Rule 0: one-shot delay 5s
            ScheduledMessageRule::new(5, 0, 0, false, false, "Delayed welcome to #name"),
            // Rule 1: repeat every 10s starting at 3s
            ScheduledMessageRule::new(3, 10, 0, false, false, "Discord check on #name"),
            // Rule 2: on_connect only
            ScheduledMessageRule::new(2, 0, 0, true, false, "Hello survivor on #name (#tmin)"),
            // Rule 3: 2-minute deadline with 30s repeat and shutdown=1
            ScheduledMessageRule::new(
                0,
                30,
                2,
                false,
                true,
                "#name restarts in #tmin min",
            ),
        ];

        let mut scheduler = ServerMessageScheduler::with_start_ms(1_000, rules);
        let mut out = Vec::new();

        // on_player_connect emits only rule 2
        scheduler.on_player_connect("RustTest", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].rule_index, 2);
        assert_eq!(out[0].delay_secs, 2);
        assert!(out[0].on_connect);
        assert_eq!(out[0].text, "Hello survivor on RustTest (0)");
        out.clear();

        // Idle tick at t = 1_500ms -> nothing due
        scheduler.tick(1_500, "RustTest", &mut out);
        assert!(out.is_empty());

        // t = 4_000ms (elapsed 3s): rule 1 fires
        scheduler.tick(4_000, "RustTest", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].rule_index, 1);
        assert_eq!(out[0].text, "Discord check on RustTest");
        out.clear();

        // t = 6_000ms (elapsed 5s): rule 0 one-shot fires
        scheduler.tick(6_000, "RustTest", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].rule_index, 0);
        assert_eq!(out[0].text, "Delayed welcome to RustTest");
        out.clear();

        // t = 31_000ms (elapsed 30s -> remaining 90s -> ceil = 2 mins): rule 3 countdown + rule 1
        scheduler.tick(31_000, "RustTest", &mut out);
        assert!(out.iter().any(|b| b.rule_index == 3
            && b.remaining_minutes == Some(2)
            && b.text == "RustTest restarts in 2 min"
            && !b.shutdown_due));
        out.clear();

        // t = 62_000ms (elapsed 61s -> remaining 59s -> ceil = 1 min): rule 3 countdown
        scheduler.tick(62_000, "RustTest", &mut out);
        assert!(out.iter().any(|b| b.rule_index == 3
            && b.remaining_minutes == Some(1)
            && b.text == "RustTest restarts in 1 min"
            && !b.shutdown_due));
        assert!(!scheduler.is_shutdown_due());
        out.clear();

        // t = 121_000ms (elapsed 120s): one-shot shutdown_due fires once
        scheduler.tick(121_000, "RustTest", &mut out);
        assert_eq!(
            out.iter().filter(|b| b.shutdown_due).count(),
            1
        );
        assert!(scheduler.is_shutdown_due());
        out.clear();

        // Subsequent ticks do not re-emit shutdown_due
        scheduler.tick(130_000, "RustTest", &mut out);
        assert!(!out.iter().any(|b| b.shutdown_due));
    }

    #[test]
    fn deadline_without_repeat_emits_minute_milestones_and_rounds_up() {
        let rules = vec![ScheduledMessageRule::new(
            0,
            0,
            2,
            false,
            true,
            "#name shutdown #tmin",
        )];
        let mut scheduler = ServerMessageScheduler::with_start_ms(0, rules);
        let mut out = Vec::new();

        scheduler.tick(1, "Alpha", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].remaining_minutes, Some(2));
        assert_eq!(out[0].text, "Alpha shutdown 2");
        out.clear();

        // Still inside minute 2 (60_001ms remaining -> ceil = 2): no duplicate milestone
        scheduler.tick(59_999, "Alpha", &mut out);
        assert!(out.is_empty());

        // Crosses to <= 60_000ms remaining -> ceil = 1
        scheduler.tick(60_001, "Alpha", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].remaining_minutes, Some(1));
        assert_eq!(out[0].text, "Alpha shutdown 1");
        out.clear();

        scheduler.tick(120_000, "Alpha", &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].shutdown_due);
        assert!(scheduler.is_shutdown_due());
    }

    #[test]
    fn admin_audit_log_bounds_ring_buffer_sanitizes_control_chars_and_exports_json() {
        let mut log = AdminAuditLog::new(3);
        let kinds = [
            AdminActionKind::WhitelistReject,
            AdminActionKind::BanReject,
            AdminActionKind::Kick,
            AdminActionKind::Ban,
            AdminActionKind::AddBan,
            AdminActionKind::RemoveBan,
            AdminActionKind::Broadcast,
            AdminActionKind::ReloadBans,
            AdminActionKind::Shutdown,
        ];

        for (i, &kind) in kinds.iter().enumerate() {
            log.record(
                1000 + i as u64,
                kind,
                "rcon:127.0.0.1",
                Some("uid_target\n\rinjection"),
                Some(30),
                "reason\nline2",
            );
        }

        assert_eq!(log.capacity(), 3);
        assert_eq!(log.len(), 3);
        assert_eq!(log.total_recorded(), 9);

        let recent = log.recent(3);
        assert_eq!(recent[0].kind, AdminActionKind::Broadcast);
        assert_eq!(recent[1].kind, AdminActionKind::ReloadBans);
        assert_eq!(recent[2].kind, AdminActionKind::Shutdown);
        assert_eq!(recent[0].target.as_deref(), Some("uid_target  injection"));
        assert_eq!(recent[0].detail, "reason line2");

        let jsonl = log.export_json_lines().expect("export json lines");
        let lines: Vec<&str> = jsonl.lines().collect();
        assert_eq!(lines.len(), 3);
        let parsed: AdminAuditEntry = serde_json::from_str(lines[2]).expect("parse json entry");
        assert_eq!(parsed.kind, AdminActionKind::Shutdown);
        assert_eq!(parsed.seq, 9);
    }

    #[test]
    fn xml_minutes_conversion_and_port_placeholder_match_retail() {
        let rule = ScheduledMessageRule::from_xml_minutes(
            2,
            15,
            0,
            true,
            true, // cleared when deadline_mins == 0 per retail 0x1408FA8F8
            "Server #name on port #port",
        );
        assert_eq!(rule.delay_secs, 120);
        assert_eq!(rule.repeat_secs, 900);
        assert!(!rule.shutdown);

        let mut scheduler = ServerMessageScheduler::with_start_ms(0, vec![rule]).with_server_port(29402);
        let mut out = Vec::new();
        scheduler.on_player_connect("ChernarusProd", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "Server ChernarusProd on port 29402");
        assert_eq!(out[0].delay_secs, 120);
        out.clear();

        // First global fire occurs at delay = 120_000 ms
        scheduler.tick(119_999, "ChernarusProd", &mut out);
        assert!(out.is_empty());
        scheduler.tick(120_000, "ChernarusProd", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "Server ChernarusProd on port 29402");
    }
}
