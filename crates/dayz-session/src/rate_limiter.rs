//! Zero-allocation per-session token-bucket rate limiting for Stage 5 client RPC channels.

const MICRO_PER_TOKEN: u64 = 1_000_000;

/// Guarded Stage 5 client-to-server channel categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage5Channel {
    /// `UpdateNetworkInputActions` (`eid = 9`).
    Input9,
    /// `InteractBuilding` (`eid = 100`).
    Interact100,
    /// `InventoryCommand` (`eid = 122`).
    Inventory122,
    /// `ScriptRPC` (`eid = 101`).
    ScriptRpc101,
    /// `ChatMessage` (`eid = 12`).
    Chat12,
    /// Any other Stage 5 game message `eid`.
    Other,
}

impl Stage5Channel {
    pub const COUNT: usize = 6;

    #[inline]
    pub const fn from_eid(eid: u32) -> Self {
        match eid {
            9 => Self::Input9,
            100 => Self::Interact100,
            122 => Self::Inventory122,
            101 => Self::ScriptRpc101,
            12 => Self::Chat12,
            _ => Self::Other,
        }
    }

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::Input9 => 0,
            Self::Interact100 => 1,
            Self::Inventory122 => 2,
            Self::ScriptRpc101 => 3,
            Self::Chat12 => 4,
            Self::Other => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitDecision {
    Allowed,
    Dropped,
}

impl RateLimitDecision {
    #[inline]
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// Token-bucket rate (`tokens / sec`) and maximum burst capacity for one channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelBucketConfig {
    pub rate_per_sec: u32,
    pub burst: u32,
}

impl ChannelBucketConfig {
    pub const fn new(rate_per_sec: u32, burst: u32) -> Self {
        Self { rate_per_sec, burst }
    }
}

/// Configurable rate limits across all Stage 5 client channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitPolicy {
    pub enabled: bool,
    pub input_9: ChannelBucketConfig,
    pub interact_100: ChannelBucketConfig,
    pub inventory_122: ChannelBucketConfig,
    pub script_rpc_101: ChannelBucketConfig,
    pub chat_12: ChannelBucketConfig,
    pub other: ChannelBucketConfig,
}

impl Default for RateLimitPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            input_9: ChannelBucketConfig::new(120, 24),
            interact_100: ChannelBucketConfig::new(10, 5),
            inventory_122: ChannelBucketConfig::new(20, 8),
            script_rpc_101: ChannelBucketConfig::new(20, 8),
            chat_12: ChannelBucketConfig::new(4, 4),
            other: ChannelBucketConfig::new(30, 10),
        }
    }
}

impl RateLimitPolicy {
    pub const fn disabled() -> Self {
        let mut policy = Self {
            enabled: false,
            input_9: ChannelBucketConfig::new(120, 24),
            interact_100: ChannelBucketConfig::new(10, 5),
            inventory_122: ChannelBucketConfig::new(20, 8),
            script_rpc_101: ChannelBucketConfig::new(20, 8),
            chat_12: ChannelBucketConfig::new(4, 4),
            other: ChannelBucketConfig::new(30, 10),
        };
        policy.enabled = false;
        policy
    }

    #[inline]
    pub const fn config_for(&self, channel: Stage5Channel) -> ChannelBucketConfig {
        match channel {
            Stage5Channel::Input9 => self.input_9,
            Stage5Channel::Interact100 => self.interact_100,
            Stage5Channel::Inventory122 => self.inventory_122,
            Stage5Channel::ScriptRpc101 => self.script_rpc_101,
            Stage5Channel::Chat12 => self.chat_12,
            Stage5Channel::Other => self.other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RateLimitStats {
    allowed: [u64; Stage5Channel::COUNT],
    dropped: [u64; Stage5Channel::COUNT],
}

impl RateLimitStats {
    #[inline]
    pub const fn allowed(&self, channel: Stage5Channel) -> u64 {
        self.allowed[channel.index()]
    }

    #[inline]
    pub const fn dropped(&self, channel: Stage5Channel) -> u64 {
        self.dropped[channel.index()]
    }

    pub fn total_allowed(&self) -> u64 {
        self.allowed.iter().sum()
    }

    pub fn total_dropped(&self) -> u64 {
        self.dropped.iter().sum()
    }
}

const UNINITIALIZED_US: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TokenBucket {
    tokens_micro: u64,
    last_refill_us: u64,
}

const _: () = assert!(core::mem::size_of::<TokenBucket>() == 16);

impl TokenBucket {
    pub(crate) const fn new(cfg: ChannelBucketConfig) -> Self {
        Self {
            tokens_micro: (cfg.burst as u64).saturating_mul(MICRO_PER_TOKEN),
            last_refill_us: UNINITIALIZED_US,
        }
    }

    #[inline]
    pub(crate) fn sync_cap(&mut self, cfg: ChannelBucketConfig) {
        let cap = (cfg.burst as u64).saturating_mul(MICRO_PER_TOKEN);
        if self.tokens_micro > cap {
            self.tokens_micro = cap;
        }
    }

    #[inline]
    pub(crate) fn refill(&mut self, cfg: ChannelBucketConfig, now_us: u64) {
        let cap_micro = u64::from(cfg.burst).saturating_mul(MICRO_PER_TOKEN);
        let prev_us = self.last_refill_us;
        if prev_us == UNINITIALIZED_US {
            self.tokens_micro = cap_micro;
            self.last_refill_us = now_us.min(UNINITIALIZED_US - 1);
            return;
        }
        let elapsed_us = now_us.saturating_sub(prev_us);
        if elapsed_us > 0 {
            // 1 microsecond at R tokens/sec adds R micro-tokens (exact, zero division).
            // Since cap_micro <= u32::MAX * 1_000_000 < u64::MAX, saturating 64-bit
            // arithmetic followed by `.min(cap_micro)` is bit-exact with u128.
            let added = elapsed_us.saturating_mul(u64::from(cfg.rate_per_sec));
            self.tokens_micro = self.tokens_micro.saturating_add(added).min(cap_micro);
            self.last_refill_us = now_us.min(UNINITIALIZED_US - 1);
        }
    }

    #[inline]
    pub(crate) fn has_units(&self, units: u32) -> bool {
        let cost = u64::from(units).saturating_mul(MICRO_PER_TOKEN);
        self.tokens_micro >= cost
    }

    #[inline]
    pub(crate) fn deduct_units(&mut self, units: u32) {
        let cost = u64::from(units).saturating_mul(MICRO_PER_TOKEN);
        self.tokens_micro = self.tokens_micro.saturating_sub(cost);
    }

    #[inline]
    pub(crate) fn consume_one(&mut self, cfg: ChannelBucketConfig, now_us: u64) -> RateLimitDecision {
        self.refill(cfg, now_us);
        if self.has_units(1) {
            self.deduct_units(1);
            RateLimitDecision::Allowed
        } else {
            RateLimitDecision::Dropped
        }
    }
}

/// Fixed-storage, zero-allocation per-session Stage 5 token-bucket rate limiter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpcRateLimiter {
    policy: RateLimitPolicy,
    buckets: [TokenBucket; Stage5Channel::COUNT],
    stats: RateLimitStats,
}

impl Default for RpcRateLimiter {
    fn default() -> Self {
        Self::new(RateLimitPolicy::default())
    }
}

impl RpcRateLimiter {
    pub const fn new(policy: RateLimitPolicy) -> Self {
        Self {
            policy,
            buckets: [
                TokenBucket::new(policy.input_9),
                TokenBucket::new(policy.interact_100),
                TokenBucket::new(policy.inventory_122),
                TokenBucket::new(policy.script_rpc_101),
                TokenBucket::new(policy.chat_12),
                TokenBucket::new(policy.other),
            ],
            stats: RateLimitStats {
                allowed: [0; Stage5Channel::COUNT],
                dropped: [0; Stage5Channel::COUNT],
            },
        }
    }

    pub const fn policy(&self) -> RateLimitPolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: RateLimitPolicy) {
        self.policy = policy;
        self.buckets[0].sync_cap(policy.input_9);
        self.buckets[1].sync_cap(policy.interact_100);
        self.buckets[2].sync_cap(policy.inventory_122);
        self.buckets[3].sync_cap(policy.script_rpc_101);
        self.buckets[4].sync_cap(policy.chat_12);
        self.buckets[5].sync_cap(policy.other);
    }

    pub const fn stats(&self) -> &RateLimitStats {
        &self.stats
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.policy);
    }

    #[inline]
    pub fn check_eid(&mut self, eid: u32, now_us: u64) -> RateLimitDecision {
        self.check_channel(Stage5Channel::from_eid(eid), now_us)
    }

    #[inline]
    pub fn check_channel(&mut self, channel: Stage5Channel, now_us: u64) -> RateLimitDecision {
        let idx = channel.index();
        if !self.policy.enabled {
            self.stats.allowed[idx] = self.stats.allowed[idx].saturating_add(1);
            return RateLimitDecision::Allowed;
        }
        let cfg = self.policy.config_for(channel);
        let decision = self.buckets[idx].consume_one(cfg, now_us);
        match decision {
            RateLimitDecision::Allowed => {
                self.stats.allowed[idx] = self.stats.allowed[idx].saturating_add(1);
            }
            RateLimitDecision::Dropped => {
                self.stats.dropped[idx] = self.stats.dropped[idx].saturating_add(1);
            }
        }
        decision
    }

    /// Classifies and rate-limits a raw Stage 5 payload by inspecting its leading ULEB128 `eid`.
    pub fn check_raw_stage5_payload(&mut self, payload: &[u8], now_us: u64) -> RateLimitDecision {
        let eid = decode_leading_uleb128(payload).unwrap_or(0);
        self.check_eid(eid, now_us)
    }
}

#[inline]
fn decode_leading_uleb128(bytes: &[u8]) -> Option<u32> {
    let mut result = 0u32;
    let mut shift = 0u32;
    for &byte in bytes.iter().take(5) {
        if shift >= 28 && (byte & 0xF0) != 0 {
            return None;
        }
        result |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixty_hz_input_stream_passes_with_zero_drops_while_flood_is_capped() {
        let mut limiter = RpcRateLimiter::default();
        // 5 seconds at 60 Hz (16,667 us step) = 300 legitimate Input9 frames -> 0 dropped.
        for tick in 0..300u64 {
            let now_us = tick * 16_667;
            assert_eq!(limiter.check_eid(9, now_us), RateLimitDecision::Allowed);
        }
        assert_eq!(limiter.stats().allowed(Stage5Channel::Input9), 300);
        assert_eq!(limiter.stats().dropped(Stage5Channel::Input9), 0);

        // Malicious instant flood at same timestamp drains remaining burst (<24) then drops all excess.
        let mut burst_allowed = 0u64;
        let mut flood_dropped = 0u64;
        for _ in 0..1_000 {
            match limiter.check_eid(9, 300 * 16_667) {
                RateLimitDecision::Allowed => burst_allowed += 1,
                RateLimitDecision::Dropped => flood_dropped += 1,
            }
        }
        assert!(burst_allowed <= 24);
        assert_eq!(burst_allowed + flood_dropped, 1_000);
        assert!(flood_dropped >= 976);
    }

    #[test]
    fn interact_inventory_script_rpc_and_chat_are_isolated_per_bucket() {
        let mut limiter = RpcRateLimiter::default();
        let t0 = 1_000_000_u64;

        // Exhaust Chat12 burst (4) at t0 -> 5th drops, but Interact100/Inventory122/ScriptRpc101 still pass.
        for _ in 0..4 {
            assert_eq!(limiter.check_eid(12, t0), RateLimitDecision::Allowed);
        }
        assert_eq!(limiter.check_eid(12, t0), RateLimitDecision::Dropped);
        assert_eq!(limiter.check_eid(100, t0), RateLimitDecision::Allowed);
        assert_eq!(limiter.check_eid(122, t0), RateLimitDecision::Allowed);
        assert_eq!(limiter.check_eid(101, t0), RateLimitDecision::Allowed);

        // After 500 ms (500_000 us), Chat12 at 4/s refills 2 tokens.
        assert_eq!(limiter.check_eid(12, t0 + 500_000), RateLimitDecision::Allowed);
        assert_eq!(limiter.check_eid(12, t0 + 500_000), RateLimitDecision::Allowed);
        assert_eq!(limiter.check_eid(12, t0 + 500_000), RateLimitDecision::Dropped);

        assert_eq!(limiter.stats().allowed(Stage5Channel::Chat12), 6);
        assert_eq!(limiter.stats().dropped(Stage5Channel::Chat12), 2);
        assert_eq!(limiter.stats().total_allowed(), 9);
        assert_eq!(limiter.stats().total_dropped(), 2);
    }

    #[test]
    fn disabled_policy_and_raw_payload_helper_behave_cleanly() {
        let mut limiter = RpcRateLimiter::new(RateLimitPolicy::disabled());
        for _ in 0..500 {
            assert_eq!(
                limiter.check_raw_stage5_payload(&[0x64, 0x01, 0x02], 10_000),
                RateLimitDecision::Allowed
            );
        }
        assert_eq!(limiter.stats().dropped(Stage5Channel::Interact100), 0);
        assert_eq!(limiter.stats().allowed(Stage5Channel::Interact100), 500);

        limiter.set_policy(RateLimitPolicy::default());
        limiter.reset();
        assert_eq!(limiter.stats().total_allowed(), 0);
        // eid = 122 (0x7A)
        assert_eq!(
            limiter.check_raw_stage5_payload(&[0x7A, 0x00], 5_000),
            RateLimitDecision::Allowed
        );
        assert_eq!(limiter.stats().allowed(Stage5Channel::Inventory122), 1);
    }
}
