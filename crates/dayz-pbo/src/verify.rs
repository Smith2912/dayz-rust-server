//! Deterministic `.423` server-side PBO verification policy evaluator and
//! Channel `0` / `1` / `2` protocol engine.

use crate::{
    bisign::{BikeyAllowlist, BikeyMetadata, BisignMetadata},
    catalog::{
        PBO_SHA1_LEN, PboCatalog, decode_sha1_bytes, deterministic_entry_id, eq_pbo_name,
        is_ebo_filename, is_safe_pbo_component, is_safe_relative_pbo_path, normalize_pbo_name,
        with_normalized_pbo_name,
    },
    fast_hash::{FxBuildHasher, FxHashSet},
    wire::{
        CompressionType, MAX_PBO_ENTRY_COUNT, PBO_CHANNEL_CHALLENGE, PBO_CHANNEL_MANIFEST,
        PBO_CHANNEL_VERDICT, PboChallengeEntry, PboChallengeMessage, PboChallengeModsMessage,
        PboChannelKind, PboManifestEntry, PboManifestMessage, PboModHashBucket, PboPayloadError,
        PboVerdictMessage, SegmentedDataError, SegmentedDataReceiver, SegmentedWireMessage,
    },
    wire_structured::{
        DataSignatureAnswerMessage, FileSignatureAnswerMessage, StructuredPboMessage,
        encode_structured_segmented_outbound,
    },
};
use sha1::{Digest, Sha1};
use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
};

#[derive(Clone, Copy)]
struct NormNameKey<'a>(&'a str);

impl PartialEq for NormNameKey<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        eq_pbo_name(self.0, other.0)
    }
}
impl Eq for NormNameKey<'_> {}

impl Hash for NormNameKey<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        for b in self.0.bytes() {
            let nb = if b == b'\\' {
                b'/'
            } else {
                b.to_ascii_lowercase()
            };
            state.write_u8(nb);
        }
        state.write_u8(0xFF);
    }
}

#[derive(Clone, Copy)]
struct NormPairKey<'a>(&'a str, &'a str);

impl PartialEq for NormPairKey<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        eq_pbo_name(self.0, other.0) && eq_pbo_name(self.1, other.1)
    }
}
impl Eq for NormPairKey<'_> {}

impl Hash for NormPairKey<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        NormNameKey(self.0).hash(state);
        NormNameKey(self.1).hash(state);
    }
}

pub const DEFAULT_MAX_MANIFEST_ENTRIES: usize = 4_096;
pub const MAX_VERDICT_DETAIL_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignatureVerificationLevel {
    /// Validate PBO SHA-1 hashes against the server catalog/allowlist without requiring `.bisign`.
    HashOnly = 0,
    /// Require valid `.bisign` signed by an allowlisted `.bikey` (or catalog key if no allowlist).
    AllowlistedBisign = 1,
    /// DayZ `verifySignatures=2`: require matching PBO SHA-1, valid `.bisign`, and trusted key/signature.
    #[default]
    Strict = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum PboVerdictStatus {
    Approved = 0,
    MissingRequiredPbo = 1,
    HashMismatch = 2,
    SignatureInvalidOrUntrusted = 3,
    UnauthorizedExtraPbo = 4,
    MalformedManifest = 5,
    GprojHashMismatch = 6,
    DuplicateClientEntry = 7,
}

/// Maps a retail `.423` Channel `2` inverted high-word `(!(user_arg) >> 16)` (`0..=11`)
/// to a `PBO_REJECT_*` reason code matching `DayZServer_x64.exe` `0x1408BEB78`.
pub const fn map_retail_verdict_word(word: u16) -> u32 {
    match word {
        0 => 0x71,
        1 => 0x72,
        2 => 0x73,
        3 => 0x74,
        4 => 0x75,
        5 => 0x76,
        6 => 0x77,
        7 => 0x7B,
        8 => 0x7C,
        9 => 0x7D,
        10 => 0x7F,
        11 => 0x86,
        _ => 0x71,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PboMismatchKind {
    MissingFromClient,
    HashMismatch,
    MissingSignature,
    InvalidSignatureFormat,
    BisignVersionTooLow,
    UntrustedBikey,
    SignatureBytesMismatch,
    UnauthorizedClientPbo,
    DuplicateClientEntry,
    InvalidEntryName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboMismatchRecord {
    pub entry_id: u64,
    pub name: String,
    pub path: String,
    pub kind: PboMismatchKind,
    pub client_hash: Vec<u8>,
    pub expected_hash: Option<[u8; PBO_SHA1_LEN]>,
}

/// Explicit allowlist entry for an optional client-side PBO not present in the server catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedPboSpec {
    pub canonical_name: String,
    pub allowed_sha1s: Vec<[u8; PBO_SHA1_LEN]>,
}

impl AllowedPboSpec {
    pub fn new(name: &str, allowed_sha1s: Vec<[u8; PBO_SHA1_LEN]>) -> Self {
        Self {
            canonical_name: normalize_pbo_name(name),
            allowed_sha1s,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboVerificationPolicy {
    pub signature_level: SignatureVerificationLevel,
    pub require_all_server_pbos: bool,
    pub allow_extra_client_pbos: bool,
    pub require_client_gproj_hash: bool,
    pub expected_gproj_hash: Option<u32>,
    pub min_bisign_version: u32,
    pub require_server_bisign_match: bool,
    pub verify_rsa_signatures: bool,
    pub allowed_bikeys: BikeyAllowlist,
    pub allowed_extra_pbos: Vec<AllowedPboSpec>,
    pub max_manifest_entries: usize,
}

impl Default for PboVerificationPolicy {
    fn default() -> Self {
        Self {
            signature_level: SignatureVerificationLevel::Strict,
            require_all_server_pbos: true,
            allow_extra_client_pbos: false,
            require_client_gproj_hash: true,
            expected_gproj_hash: None,
            min_bisign_version: 2,
            require_server_bisign_match: false,
            verify_rsa_signatures: true,
            allowed_bikeys: BikeyAllowlist::new(),
            allowed_extra_pbos: Vec::new(),
            max_manifest_entries: DEFAULT_MAX_MANIFEST_ENTRIES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboVerificationOutcome {
    pub approved: bool,
    pub status: PboVerdictStatus,
    pub values: Vec<u32>,
    pub detail: String,
    pub mismatches: Vec<PboMismatchRecord>,
    pub verified_count: usize,
    pub missing_count: usize,
    pub unauthorized_count: usize,
    pub gproj_hash: Option<u32>,
}

impl PboVerificationOutcome {
    /// Computes the `.423` Channel `2` `SegmentedData` `user_arg` matching `0x1408BF3E5..0x1408BF3F4`.
    pub fn verdict_user_arg(&self) -> u32 {
        let hi = ((self.status as u32) & 0xFFFF) << 16;
        let lo = (self.mismatches.len() as u32) & 0xFFFF;
        !(hi | lo)
    }

    /// Builds a Channel `1` `ManifestServerToClient` (`gproj_hash: None`) report listing
    /// missing or mismatched PBO entries.
    pub fn to_server_manifest_message(&self) -> PboManifestMessage {
        let entries = self
            .mismatches
            .iter()
            .map(|m| PboManifestEntry {
                entry_id: m.entry_id,
                name: m.name.as_bytes().to_vec(),
                path: m.path.as_bytes().to_vec(),
                signature: Vec::new(),
                hash: m
                    .expected_hash
                    .map(|h| h.to_vec())
                    .unwrap_or_else(|| m.client_hash.clone()),
            })
            .collect();
        PboManifestMessage {
            entries,
            gproj_hash: None,
        }
    }

    /// Builds a Channel `2` `Verdict` message matching retail `0x1408BAB20` wire layout.
    pub fn to_verdict_message(&self, gproj_hash: Option<u32>) -> PboVerdictMessage {
        PboVerdictMessage {
            values: self.values.clone(),
            gproj_hash: gproj_hash.or(self.gproj_hash).unwrap_or(0),
            detail: self.detail.as_bytes().to_vec(),
        }
    }

    pub fn encode_server_manifest_frames(
        &self,
        transfer_id: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let msg = self.to_server_manifest_message();
        let user_arg = u32::try_from(self.mismatches.len()).unwrap_or(u32::MAX);
        msg.encode_segmented_raw(transfer_id, user_arg)
    }

    /// Encodes Channel `2` `Verdict` into `SegmentedData` (`0x0D0369AA` / `0x0DAA0369` / `0x03690DAA`) frames.
    pub fn encode_verdict_frames(
        &self,
        transfer_id: u32,
        gproj_hash: Option<u32>,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let msg = self.to_verdict_message(gproj_hash);
        msg.encode_segmented_raw(transfer_id, self.verdict_user_arg())
    }

    /// Encodes Channel `1` `ManifestServerToClient` (`gproj_hash: None`) using structured
    /// Enfusion `eid=76` (`<= 462B`) or `eid=74` + `eid=75` (`> 462B`) framing.
    pub fn encode_server_manifest_structured_frames(
        &self,
        transfer_id: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let payload = self
            .to_server_manifest_message()
            .encode()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let uncompressed_len =
            u32::try_from(payload.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        let user_arg = u32::try_from(self.mismatches.len()).unwrap_or(u32::MAX);
        encode_structured_segmented_outbound(
            transfer_id,
            PBO_CHANNEL_MANIFEST,
            user_arg,
            uncompressed_len,
            CompressionType::Raw,
            &payload,
        )
    }

    /// Encodes Channel `2` `Verdict` using structured Enfusion `eid=76` (`<= 462B`) or
    /// `eid=74` + `eid=75` (`> 462B`) framing.
    pub fn encode_verdict_structured_frames(
        &self,
        transfer_id: u32,
        gproj_hash: Option<u32>,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let payload = self
            .to_verdict_message(gproj_hash)
            .encode()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let uncompressed_len =
            u32::try_from(payload.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        encode_structured_segmented_outbound(
            transfer_id,
            PBO_CHANNEL_VERDICT,
            self.verdict_user_arg(),
            uncompressed_len,
            CompressionType::Raw,
            &payload,
        )
    }
}

/// Deterministic `.423` server-side PBO verification protocol engine.
#[derive(Debug, Clone)]
pub struct PboVerificationEngine {
    catalog: PboCatalog,
    policy: PboVerificationPolicy,
}

impl PboVerificationEngine {
    pub fn new(catalog: PboCatalog, policy: PboVerificationPolicy) -> Self {
        Self { catalog, policy }
    }

    pub fn catalog(&self) -> &PboCatalog {
        &self.catalog
    }

    pub fn policy(&self) -> &PboVerificationPolicy {
        &self.policy
    }

    /// Encodes the Channel `0` (`Challenge`) inner payload.
    ///
    /// Matches retail `SRV 0x1408BAA00`: when signature verification is active and
    /// `allowed_bikeys` is non-empty, emits `(key_name, Win32 PUBLICKEYBLOB key_blob bytes)`
    /// for each allowlisted `.bikey`. Falls back to catalog PBO entries in `HashOnly` / keyless mode.
    pub fn build_challenge(&self) -> Result<PboChallengeMessage, PboPayloadError> {
        if self.policy.signature_level != SignatureVerificationLevel::HashOnly
            && !self.policy.allowed_bikeys.is_empty()
        {
            let mut keys: Vec<&BikeyMetadata> = self.policy.allowed_bikeys.iter().collect();
            keys.sort_by(|a, b| {
                a.key_name
                    .bytes()
                    .map(|x| x.to_ascii_lowercase())
                    .cmp(b.key_name.bytes().map(|x| x.to_ascii_lowercase()))
                    .then_with(|| a.raw_sha256.cmp(&b.raw_sha256))
            });
            let entries: Vec<PboChallengeEntry> = keys
                .into_iter()
                .map(|key| PboChallengeEntry {
                    name: key.key_name.as_bytes().to_vec(),
                    hash: key.key_blob().to_vec(),
                })
                .collect();
            if entries.len() > MAX_PBO_ENTRY_COUNT {
                return Err(PboPayloadError::EntryCountExceeded);
            }
            return Ok(PboChallengeMessage { entries });
        }
        self.catalog.to_challenge_message()
    }

    /// Encodes the Channel `0` (`Challenge`) payload into `SegmentedData` (`0x0D0369AA` / `0x0DAA0369` / `0x03690DAA`) frames.
    ///
    /// Retail `SRV 0x1408BFEB0` sets `user_arg` to the entry count.
    pub fn encode_challenge_frames(
        &self,
        transfer_id: u32,
        _player_id: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let challenge = self
            .build_challenge()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let user_arg = u32::try_from(challenge.entries.len())
            .map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        challenge.encode_segmented_raw(transfer_id, user_arg)
    }

    /// Builds the Channel `1` Phase A (`SRV -> CLI`) per-mod `hash37` token buckets and
    /// `.gproj` CRC32 hash (`0x1408BF850` / `0x1408BA7A0`).
    ///
    /// Excludes `-serverMod=` server-only PBOs and places all vanilla `dta/`, `addons/`,
    /// `bliss/`, `sakhal/addons/` PBOs into the `mod_id = -1` bucket.
    pub fn build_challenge_mods(&self) -> Result<PboChallengeModsMessage, PboPayloadError> {
        let mut buckets: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
        for entry in self.catalog.entries() {
            if self.catalog.is_entry_server_only(entry) {
                continue;
            }
            buckets
                .entry(entry.mod_id)
                .or_default()
                .push(entry.prefix_hash37);
        }
        let mods = buckets
            .into_iter()
            .map(|(mod_id, pbo_hashes)| PboModHashBucket { mod_id, pbo_hashes })
            .collect();
        Ok(PboChallengeModsMessage {
            mods,
            gproj_hash: self.policy.expected_gproj_hash.unwrap_or(0),
        })
    }

    /// Encodes the Channel `1` Phase A (`PboChallengeModsMessage`) into raw magic `SegmentedData` frames.
    pub fn encode_challenge_mods_frames(
        &self,
        transfer_id: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        self.build_challenge_mods()
            .map_err(SegmentedDataError::InvalidPboPayload)?
            .encode_segmented_raw(transfer_id)
    }

    /// Encodes the Channel `1` Phase A (`PboChallengeModsMessage`) using structured Enfusion
    /// `eid=76` (`<= 462B`) or `eid=74` + `eid=75` (`> 462B`) framing.
    pub fn encode_challenge_mods_structured_frames(
        &self,
        transfer_id: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let msg = self
            .build_challenge_mods()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let user_arg =
            u32::try_from(msg.mods.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        let payload = msg
            .encode()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let uncompressed_len =
            u32::try_from(payload.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        encode_structured_segmented_outbound(
            transfer_id,
            PBO_CHANNEL_MANIFEST,
            user_arg,
            uncompressed_len,
            CompressionType::Raw,
            &payload,
        )
    }

    fn check_manifest_preamble(&self, manifest: &PboManifestMessage) -> Option<PboVerificationOutcome> {
        let max_entries = self.policy.max_manifest_entries.min(MAX_PBO_ENTRY_COUNT);
        if manifest.entries.len() > max_entries {
            return Some(rejected_outcome(
                PboVerdictStatus::MalformedManifest,
                Vec::new(),
                0,
                0,
                0,
                manifest.gproj_hash,
                format!(
                    "manifest entry count {} exceeds limit {max_entries}",
                    manifest.entries.len()
                ),
            ));
        }

        if let Some(expected_gproj) = self.policy.expected_gproj_hash {
            if manifest.gproj_hash != Some(expected_gproj) {
                return Some(rejected_outcome(
                    PboVerdictStatus::GprojHashMismatch,
                    Vec::new(),
                    0,
                    0,
                    0,
                    manifest.gproj_hash,
                    format!(
                        "gproj_hash mismatch: expected {expected_gproj:#010x}, got {:?}",
                        manifest.gproj_hash
                    ),
                ));
            }
        } else if self.policy.require_client_gproj_hash && manifest.gproj_hash.is_none() {
            return Some(rejected_outcome(
                PboVerdictStatus::GprojHashMismatch,
                Vec::new(),
                0,
                0,
                0,
                None,
                "missing client gproj_hash on Channel 1 manifest".to_owned(),
            ));
        }
        None
    }

    fn lookup_catalog_entry(&self, raw_name: &str) -> Option<&crate::catalog::PboCatalogEntry> {
        if let Some(entry) =
            with_normalized_pbo_name(raw_name, |canon| self.catalog.get_by_name(canon))
        {
            return Some(entry);
        }
        let lower = raw_name.to_ascii_lowercase();
        if !lower.ends_with(".pbo") && !lower.ends_with(".ebo") {
            let norm = normalize_pbo_name(raw_name);
            let pbo_name = format!("{norm}.pbo");
            if let Some(entry) = self.catalog.get_by_name(&pbo_name) {
                return Some(entry);
            }
            let ebo_name = format!("{norm}.ebo");
            return self.catalog.get_by_name(&ebo_name);
        }
        None
    }

    /// Evaluates a retail `.423` Channel `1` Phase B manifest (`CLI 0x14096DCE0` / `SRV 0x1408BF610`),
    /// falling back to [`Self::evaluate_manifest`] when entries carry legacy 20B/40B SHA-1 hashes.
    ///
    /// Retail fields per entry: `f0` = version (`entry_id`), `f1` = `bank_prefix` (`name`),
    /// `f2` = `.bisign` `key_name` (`path`), `f3` = 20B `hash3` (`signature`), `f4` = client `full_path` (`hash`).
    pub fn evaluate_phase_b_manifest(&self, manifest: &PboManifestMessage) -> PboVerificationOutcome {
        if let Some(rej) = self.check_manifest_preamble(manifest) {
            return rej;
        }
        if self.policy.signature_level != SignatureVerificationLevel::HashOnly
            && self.policy.allowed_bikeys.is_empty()
        {
            let mismatch = PboMismatchRecord {
                entry_id: 0,
                name: "<server-keys>".to_owned(),
                path: "keys/".to_owned(),
                kind: PboMismatchKind::UntrustedBikey,
                client_hash: Vec::new(),
                expected_hash: None,
            };
            return rejected_outcome(
                PboVerdictStatus::SignatureInvalidOrUntrusted,
                vec![mismatch],
                0,
                0,
                0,
                manifest.gproj_hash,
                "signature verification enabled but server has no allowlisted .bikey keys"
                    .to_owned(),
            );
        }
        if manifest.entries.is_empty() {
            let verified_count = self.catalog.len();
            return PboVerificationOutcome {
                approved: true,
                status: PboVerdictStatus::Approved,
                values: vec![verified_count as u32],
                detail: "ok".to_owned(),
                mismatches: Vec::new(),
                verified_count,
                missing_count: 0,
                unauthorized_count: 0,
                gproj_hash: manifest.gproj_hash,
            };
        }
        if manifest
            .entries
            .iter()
            .all(|entry| decode_sha1_bytes(&entry.hash).is_some())
        {
            return self.evaluate_manifest(manifest);
        }

        let mut mismatches = Vec::new();
        let mut seen_entries =
            FxHashSet::with_capacity_and_hasher(manifest.entries.len(), FxBuildHasher::default());
        let mut verified_count = 0usize;
        let mut unauthorized_count = 0usize;
        let catalog_entries = self.catalog.entries();

        for entry in &manifest.entries {
            let Ok(raw_bank_prefix) = std::str::from_utf8(entry.bank_prefix()) else {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: String::from_utf8_lossy(entry.bank_prefix()).into_owned(),
                    path: String::from_utf8_lossy(entry.client_full_path()).into_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: entry.hash3_or_blob().to_vec(),
                    expected_hash: None,
                });
                continue;
            };
            let Ok(raw_key_name) = std::str::from_utf8(entry.key_name()) else {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_bank_prefix.to_owned(),
                    path: String::from_utf8_lossy(entry.client_full_path()).into_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: entry.hash3_or_blob().to_vec(),
                    expected_hash: None,
                });
                continue;
            };
            let Ok(raw_full_path) = std::str::from_utf8(entry.client_full_path()) else {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_bank_prefix.to_owned(),
                    path: String::from_utf8_lossy(entry.client_full_path()).into_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: entry.hash3_or_blob().to_vec(),
                    expected_hash: None,
                });
                continue;
            };

            if raw_bank_prefix.is_empty()
                || raw_bank_prefix.len() > 1024
                || raw_bank_prefix.contains('\0')
                || raw_key_name.len() > 256
                || raw_key_name.contains('\0')
                || raw_full_path.len() > 4096
                || raw_full_path.contains('\0')
            {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_bank_prefix.to_owned(),
                    path: raw_full_path.to_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: entry.hash3_or_blob().to_vec(),
                    expected_hash: None,
                });
                continue;
            }

            let matched_indices = self.catalog.get_all_indices_by_bank_prefix(raw_bank_prefix);
            let fallback_entry = if matched_indices.is_empty() {
                self.lookup_catalog_entry(raw_bank_prefix).or_else(|| {
                    raw_full_path
                        .rsplit(['/', '\\'])
                        .next()
                        .filter(|s| !s.is_empty())
                        .and_then(|base| self.lookup_catalog_entry(base))
                })
            } else {
                None
            };
            if matched_indices.is_empty() && fallback_entry.is_none() {
                let extra_match = self.policy.allowed_extra_pbos.iter().find(|spec| {
                    eq_pbo_name(&spec.canonical_name, raw_bank_prefix)
                        || raw_full_path
                            .rsplit(['/', '\\'])
                            .next()
                            .filter(|s| !s.is_empty())
                            .is_some_and(|base| eq_pbo_name(&spec.canonical_name, base))
                });
                if let Some(extra_spec) = extra_match {
                    let f3 = entry.hash3_or_blob();
                    if f3.len() == PBO_SHA1_LEN
                        && !extra_spec.allowed_sha1s.is_empty()
                        && !extra_spec
                            .allowed_sha1s
                            .iter()
                            .any(|expected| constant_time_eq_20(f3, expected))
                    {
                        mismatches.push(PboMismatchRecord {
                            entry_id: entry.entry_id,
                            name: raw_bank_prefix.to_owned(),
                            path: raw_full_path.to_owned(),
                            kind: PboMismatchKind::HashMismatch,
                            client_hash: f3.to_vec(),
                            expected_hash: extra_spec.allowed_sha1s.first().copied(),
                        });
                        continue;
                    }
                    verified_count += 1;
                    continue;
                }
                if self.policy.allow_extra_client_pbos
                    || self.policy.signature_level == SignatureVerificationLevel::HashOnly
                {
                    continue;
                }
                unauthorized_count += 1;
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_bank_prefix.to_owned(),
                    path: raw_full_path.to_owned(),
                    kind: PboMismatchKind::UnauthorizedClientPbo,
                    client_hash: entry.hash3_or_blob().to_vec(),
                    expected_hash: None,
                });
                continue;
            }

            let first_client_candidate = if let Some(fb) = fallback_entry {
                (!self.catalog.is_entry_server_only(fb)).then_some(fb)
            } else {
                matched_indices
                    .iter()
                    .map(|&idx| &catalog_entries[idx])
                    .find(|c| !self.catalog.is_entry_server_only(c))
            };
            let Some(first_candidate) = first_client_candidate else {
                unauthorized_count += 1;
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_bank_prefix.to_owned(),
                    path: raw_full_path.to_owned(),
                    kind: PboMismatchKind::UnauthorizedClientPbo,
                    client_hash: entry.hash3_or_blob().to_vec(),
                    expected_hash: None,
                });
                continue;
            };

            if !seen_entries.insert(NormPairKey(raw_bank_prefix, raw_full_path)) {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_bank_prefix.to_owned(),
                    path: raw_full_path.to_owned(),
                    kind: PboMismatchKind::DuplicateClientEntry,
                    client_hash: entry.hash3_or_blob().to_vec(),
                    expected_hash: first_candidate.hash3,
                });
                continue;
            }

            // Retail `SRV 0x1408BF6BF` skips `f2` (`raw_key_name` carries client build/version
            // metadata when `forceSamePBOVersion` is disabled); validate `f3` (`hash3`) directly.
            let f3 = entry.hash3_or_blob();
            let candidate_matches_hash3 = |c: &crate::catalog::PboCatalogEntry| match c.hash3 {
                Some(expected) => constant_time_eq_20(f3, &expected),
                // Only encrypted `.ebo` catalogs legitimately lack `hash3`.
                None => is_ebo_filename(&c.name),
            };
            let hash3_ok = f3.len() == PBO_SHA1_LEN
                && if let Some(fb) = fallback_entry {
                    candidate_matches_hash3(fb)
                } else {
                    matched_indices.iter().any(|&idx| {
                        let c = &catalog_entries[idx];
                        !self.catalog.is_entry_server_only(c) && candidate_matches_hash3(c)
                    })
                };
            if !hash3_ok {
                let path_diag = if raw_key_name.is_empty() {
                    raw_full_path.to_owned()
                } else {
                    format!("{raw_full_path} (f2={raw_key_name})")
                };
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_bank_prefix.to_owned(),
                    path: path_diag,
                    kind: PboMismatchKind::HashMismatch,
                    client_hash: f3.to_vec(),
                    expected_hash: first_candidate.hash3,
                });
                continue;
            }

            verified_count += 1;
        }

        if mismatches.is_empty() {
            let approved_count = self.catalog.len().max(verified_count);
            return PboVerificationOutcome {
                approved: true,
                status: PboVerdictStatus::Approved,
                values: vec![approved_count as u32],
                detail: "ok".to_owned(),
                mismatches,
                verified_count: approved_count,
                missing_count: 0,
                unauthorized_count: 0,
                gproj_hash: manifest.gproj_hash,
            };
        }

        let status = classify_primary_status(&mismatches);
        let detail = format_mismatch_detail(&mismatches, verified_count, 0, unauthorized_count);
        rejected_outcome(
            status,
            mismatches,
            verified_count,
            0,
            unauthorized_count,
            manifest.gproj_hash,
            detail,
        )
    }

    /// Evaluates a decoded Channel `1` `ManifestClientToServer` payload deterministically.
    pub fn evaluate_manifest(&self, manifest: &PboManifestMessage) -> PboVerificationOutcome {
        if let Some(rej) = self.check_manifest_preamble(manifest) {
            return rej;
        }

        let mut mismatches = Vec::new();
        let mut seen_pbos =
            FxHashSet::with_capacity_and_hasher(manifest.entries.len(), FxBuildHasher::default());
        let mut verified_count = 0usize;
        let mut unauthorized_count = 0usize;

        for entry in &manifest.entries {
            let Ok(raw_name) = std::str::from_utf8(&entry.name) else {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: String::from_utf8_lossy(&entry.name).into_owned(),
                    path: String::from_utf8_lossy(&entry.path).into_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: entry.hash.clone(),
                    expected_hash: None,
                });
                continue;
            };
            let Ok(raw_path) = std::str::from_utf8(&entry.path) else {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_name.to_owned(),
                    path: String::from_utf8_lossy(&entry.path).into_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: entry.hash.clone(),
                    expected_hash: None,
                });
                continue;
            };

            if !is_safe_pbo_component(raw_name)
                || (!raw_path.is_empty() && !is_safe_relative_pbo_path(raw_path))
            {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_name.to_owned(),
                    path: raw_path.to_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: entry.hash.clone(),
                    expected_hash: None,
                });
                continue;
            }

            if !seen_pbos.insert(NormNameKey(raw_name)) {
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_name.to_owned(),
                    path: raw_path.to_owned(),
                    kind: PboMismatchKind::DuplicateClientEntry,
                    client_hash: entry.hash.clone(),
                    expected_hash: None,
                });
                continue;
            }

            let Some(client_sha1) = decode_sha1_bytes(&entry.hash) else {
                let expected = with_normalized_pbo_name(raw_name, |canonical| {
                    self.catalog
                        .get_by_canonical_name(canonical)
                        .map(|e| e.footer_sha1)
                });
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_name.to_owned(),
                    path: raw_path.to_owned(),
                    kind: PboMismatchKind::HashMismatch,
                    client_hash: entry.hash.clone(),
                    expected_hash: expected,
                });
                continue;
            };

            let catalog_match = with_normalized_pbo_name(raw_name, |canonical| {
                self.catalog.get_by_canonical_name(canonical)
            });
            if let Some(server_entry) = catalog_match {
                if client_sha1 != server_entry.footer_sha1 {
                    mismatches.push(PboMismatchRecord {
                        entry_id: entry.entry_id,
                        name: raw_name.to_owned(),
                        path: raw_path.to_owned(),
                        kind: PboMismatchKind::HashMismatch,
                        client_hash: entry.hash.clone(),
                        expected_hash: Some(server_entry.footer_sha1),
                    });
                    continue;
                }
                if let Some(sig_err) = self.evaluate_signature(
                    &entry.signature,
                    &client_sha1,
                    Some(&server_entry.bisigns),
                ) {
                    mismatches.push(PboMismatchRecord {
                        entry_id: entry.entry_id,
                        name: raw_name.to_owned(),
                        path: raw_path.to_owned(),
                        kind: sig_err,
                        client_hash: entry.hash.clone(),
                        expected_hash: Some(server_entry.footer_sha1),
                    });
                    continue;
                }
                verified_count += 1;
            } else if let Some(extra_spec) = self
                .policy
                .allowed_extra_pbos
                .iter()
                .find(|spec| eq_pbo_name(&spec.canonical_name, raw_name))
            {
                if !extra_spec.allowed_sha1s.contains(&client_sha1) {
                    mismatches.push(PboMismatchRecord {
                        entry_id: entry.entry_id,
                        name: raw_name.to_owned(),
                        path: raw_path.to_owned(),
                        kind: PboMismatchKind::HashMismatch,
                        client_hash: entry.hash.clone(),
                        expected_hash: extra_spec.allowed_sha1s.first().copied(),
                    });
                    continue;
                }
                if let Some(sig_err) =
                    self.evaluate_signature(&entry.signature, &client_sha1, None)
                {
                    mismatches.push(PboMismatchRecord {
                        entry_id: entry.entry_id,
                        name: raw_name.to_owned(),
                        path: raw_path.to_owned(),
                        kind: sig_err,
                        client_hash: entry.hash.clone(),
                        expected_hash: extra_spec.allowed_sha1s.first().copied(),
                    });
                    continue;
                }
                verified_count += 1;
            } else if self.policy.allow_extra_client_pbos {
                if let Some(sig_err) =
                    self.evaluate_signature(&entry.signature, &client_sha1, None)
                {
                    mismatches.push(PboMismatchRecord {
                        entry_id: entry.entry_id,
                        name: raw_name.to_owned(),
                        path: raw_path.to_owned(),
                        kind: sig_err,
                        client_hash: entry.hash.clone(),
                        expected_hash: None,
                    });
                    continue;
                }
                verified_count += 1;
            } else {
                unauthorized_count += 1;
                mismatches.push(PboMismatchRecord {
                    entry_id: entry.entry_id,
                    name: raw_name.to_owned(),
                    path: raw_path.to_owned(),
                    kind: PboMismatchKind::UnauthorizedClientPbo,
                    client_hash: entry.hash.clone(),
                    expected_hash: None,
                });
            }
        }

        let mut missing_count = 0usize;
        if self.policy.require_all_server_pbos {
            for server_entry in self.catalog.entries() {
                if !self.catalog.is_server_only(&server_entry.canonical_name)
                    && !seen_pbos.contains(&NormNameKey(&server_entry.canonical_name))
                {
                    missing_count += 1;
                    mismatches.push(PboMismatchRecord {
                        entry_id: deterministic_entry_id(&server_entry.canonical_name),
                        name: server_entry.name.clone(),
                        path: server_entry.relative_path.clone(),
                        kind: PboMismatchKind::MissingFromClient,
                        client_hash: Vec::new(),
                        expected_hash: Some(server_entry.footer_sha1),
                    });
                }
            }
        }

        if mismatches.is_empty() {
            return PboVerificationOutcome {
                approved: true,
                status: PboVerdictStatus::Approved,
                values: vec![verified_count as u32],
                detail: "ok".to_owned(),
                mismatches,
                verified_count,
                missing_count: 0,
                unauthorized_count: 0,
                gproj_hash: manifest.gproj_hash,
            };
        }

        let status = classify_primary_status(&mismatches);
        let detail = format_mismatch_detail(&mismatches, verified_count, missing_count, unauthorized_count);
        rejected_outcome(
            status,
            mismatches,
            verified_count,
            missing_count,
            unauthorized_count,
            manifest.gproj_hash,
            detail,
        )
    }

    pub fn evaluate_manifest_bytes(
        &self,
        payload: &[u8],
    ) -> Result<PboVerificationOutcome, PboPayloadError> {
        let manifest = PboManifestMessage::decode(payload)?;
        Ok(self.evaluate_manifest(&manifest))
    }

    /// Reassembles Channel `1` `SegmentedData` frames (`CompressionType::Raw`) and evaluates the manifest.
    pub fn evaluate_manifest_frames(
        &self,
        frames: &[&[u8]],
    ) -> Result<PboVerificationOutcome, SegmentedDataError> {
        let mut rx = SegmentedDataReceiver::new();
        let mut completed = None;
        for frame in frames {
            let msg = SegmentedWireMessage::decode_payload(frame)?;
            if let Some(done) = rx.feed(msg)? {
                completed = Some(done);
            }
        }
        let Some(done) = completed else {
            return Err(SegmentedDataError::IncompleteTransfer);
        };
        self.finish_reassembled_manifest(done)
    }

    /// Encodes the Channel `0` (`Challenge`) payload using structured Enfusion `eid=76` (`<= 462B`)
    /// or `eid=74` + `eid=75` (`> 462B`) framing.
    ///
    /// Retail `SRV 0x1408BFEB0` sets `user_arg` to the PBO entry count.
    pub fn encode_challenge_structured_frames(
        &self,
        transfer_id: u32,
        _player_id: u32,
    ) -> Result<Vec<Vec<u8>>, SegmentedDataError> {
        let challenge = self
            .build_challenge()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let user_arg = u32::try_from(challenge.entries.len())
            .map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        let payload = challenge
            .encode()
            .map_err(SegmentedDataError::InvalidPboPayload)?;
        let uncompressed_len =
            u32::try_from(payload.len()).map_err(|_| SegmentedDataError::TransferLimitExceeded)?;
        encode_structured_segmented_outbound(
            transfer_id,
            PBO_CHANNEL_CHALLENGE,
            user_arg,
            uncompressed_len,
            CompressionType::Raw,
            &payload,
        )
    }

    /// Reassembles Channel `1` structured Enfusion `eid=74/75/76` frames (`CompressionType::Raw`)
    /// and evaluates the manifest fail-closed.
    pub fn evaluate_structured_frames(
        &self,
        frames: &[&[u8]],
    ) -> Result<PboVerificationOutcome, SegmentedDataError> {
        let mut rx = SegmentedDataReceiver::new();
        let mut completed = None;
        for frame in frames {
            let structured = StructuredPboMessage::decode(frame)
                .map_err(|_| SegmentedDataError::InvalidMagic)?;
            let Some(msg) = structured.to_segmented_wire_message()? else {
                return Err(SegmentedDataError::InvalidMagic);
            };
            if let Some(done) = rx.feed(msg)? {
                completed = Some(done);
            }
        }
        let Some(done) = completed else {
            return Err(SegmentedDataError::IncompleteTransfer);
        };
        self.finish_reassembled_manifest(done)
    }

    fn finish_reassembled_manifest(
        &self,
        done: crate::wire::CompletedSegmentedTransfer,
    ) -> Result<PboVerificationOutcome, SegmentedDataError> {
        if done.channel_id != PBO_CHANNEL_MANIFEST {
            return Err(SegmentedDataError::ChannelOutOfRange);
        }
        let done = done.into_decompressed()?;
        if done.pbo_channel != Some(PboChannelKind::ManifestClientToServer)
            && self.policy.require_client_gproj_hash
        {
            return Ok(rejected_outcome(
                PboVerdictStatus::GprojHashMismatch,
                Vec::new(),
                0,
                0,
                0,
                None,
                "expected Channel 1 ManifestClientToServer with gproj_hash".to_owned(),
            ));
        }
        self.evaluate_manifest_bytes(&done.payload)
            .map_err(SegmentedDataError::InvalidPboPayload)
    }

    /// Fail-closed helper evaluating a reassembled Channel `1` payload without panicking.
    pub fn evaluate_channel_payload(&self, channel_id: u32, payload: &[u8]) -> PboVerificationOutcome {
        if channel_id != PBO_CHANNEL_MANIFEST {
            return rejected_outcome(
                PboVerdictStatus::MalformedManifest,
                Vec::new(),
                0,
                0,
                0,
                None,
                format!("unexpected PBO verification channel_id {channel_id}"),
            );
        }
        match self.evaluate_manifest_bytes(payload) {
            Ok(outcome) => outcome,
            Err(err) => rejected_outcome(
                PboVerdictStatus::MalformedManifest,
                Vec::new(),
                0,
                0,
                0,
                None,
                format!("malformed Channel 1 manifest payload: {err}"),
            ),
        }
    }

    /// Fail-closed evaluation of `eid = 78` (`DataSignatureAnswerMessage`).
    pub fn evaluate_data_signature_answer(
        &self,
        answer: &DataSignatureAnswerMessage,
    ) -> PboVerificationOutcome {
        self.evaluate_single_answer_fields(
            answer.index as i64 as u64,
            &answer.filename,
            &answer.key_name,
            &answer.key_content,
            &answer.signature,
            &answer.hash,
            answer.version,
            answer.level,
        )
    }

    /// Fail-closed evaluation of `eid = 88` (`FileSignatureAnswerMessage`).
    pub fn evaluate_file_signature_answer(
        &self,
        answer: &FileSignatureAnswerMessage,
    ) -> PboVerificationOutcome {
        self.evaluate_single_answer_fields(
            answer.index as i64 as u64,
            &answer.file_name,
            &answer.key_name,
            &answer.key_content,
            &answer.signature,
            &answer.data_to_hash,
            answer.version,
            answer.level,
        )
    }

    /// Fail-closed evaluator for decoded structured Enfusion PBO messages (`eid=78`, `eid=79`, `eid=88`).
    pub fn evaluate_structured_message(&self, msg: &StructuredPboMessage) -> PboVerificationOutcome {
        match msg {
            StructuredPboMessage::DataSignatureAnswer(answer) => {
                self.evaluate_data_signature_answer(answer)
            }
            StructuredPboMessage::FileSignatureAnswer(answer) => {
                self.evaluate_file_signature_answer(answer)
            }
            StructuredPboMessage::HackedData(hacked) => {
                let mismatch = PboMismatchRecord {
                    entry_id: deterministic_entry_id(&normalize_pbo_name(&hacked.filename)),
                    name: hacked.filename.clone(),
                    path: hacked.filename.clone(),
                    kind: PboMismatchKind::InvalidSignatureFormat,
                    client_hash: Vec::new(),
                    expected_hash: None,
                };
                rejected_outcome(
                    PboVerdictStatus::SignatureInvalidOrUntrusted,
                    vec![mismatch],
                    0,
                    0,
                    0,
                    None,
                    format!(
                        "client reported HackedData(eid=79, type={}) for {}",
                        hacked.hack_type, hacked.filename
                    ),
                )
            }
            other => rejected_outcome(
                PboVerdictStatus::MalformedManifest,
                Vec::new(),
                0,
                0,
                0,
                None,
                format!(
                    "unexpected structured PBO message eid={} for server policy evaluation",
                    other.eid()
                ),
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_single_answer_fields(
        &self,
        entry_id: u64,
        raw_name: &str,
        key_name: &str,
        key_content: &[u8],
        signature: &[u8],
        hash_bytes: &[u8],
        version: u32,
        level: u32,
    ) -> PboVerificationOutcome {
        if !is_safe_relative_pbo_path(raw_name) {
            return rejected_outcome(
                PboVerdictStatus::MalformedManifest,
                vec![PboMismatchRecord {
                    entry_id,
                    name: raw_name.to_owned(),
                    path: raw_name.to_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: hash_bytes.to_vec(),
                    expected_hash: None,
                }],
                0,
                0,
                0,
                None,
                format!("unsafe PBO file name '{raw_name}'"),
            );
        }

        let Some((client_sha1, suffix_opt)) = extract_answer_sha1_and_suffix(version, hash_bytes)
        else {
            let expected = self
                .catalog
                .get_by_name_or_virtual_path(raw_name)
                .map(|e| e.footer_sha1);
            return rejected_outcome(
                PboVerdictStatus::HashMismatch,
                vec![PboMismatchRecord {
                    entry_id,
                    name: raw_name.to_owned(),
                    path: raw_name.to_owned(),
                    kind: PboMismatchKind::HashMismatch,
                    client_hash: hash_bytes.to_vec(),
                    expected_hash: expected,
                }],
                0,
                0,
                0,
                None,
                format!("invalid SHA-1 hash length for '{raw_name}'"),
            );
        };
        if let Some(suffix) = suffix_opt
            && (suffix.is_empty()
                || std::str::from_utf8(suffix)
                    .map(|s| {
                        let trimmed = s.trim_end_matches(['/', '\\']);
                        trimmed.is_empty() || !is_safe_relative_pbo_path(trimmed)
                    })
                    .unwrap_or(true))
        {
            let expected = self
                .catalog
                .get_by_name_or_virtual_path(raw_name)
                .map(|e| e.footer_sha1);
            return rejected_outcome(
                PboVerdictStatus::MalformedManifest,
                vec![PboMismatchRecord {
                    entry_id,
                    name: raw_name.to_owned(),
                    path: raw_name.to_owned(),
                    kind: PboMismatchKind::InvalidEntryName,
                    client_hash: hash_bytes.to_vec(),
                    expected_hash: expected,
                }],
                0,
                0,
                0,
                None,
                format!("unsafe relative suffix path in signature answer for '{raw_name}'"),
            );
        }

        let (expected_sha1, server_bisigns) =
            if let Some(entry) = self.catalog.get_by_name_or_virtual_path(raw_name) {
            (Some(entry.footer_sha1), Some(entry.bisigns.as_slice()))
        } else if let Some(extra) = with_normalized_pbo_name(raw_name, |canonical| {
            self.policy
                .allowed_extra_pbos
                .iter()
                .find(|spec| spec.canonical_name == canonical)
        }) {
            if suffix_opt.is_none() && level == 0 && !extra.allowed_sha1s.contains(&client_sha1) {
                return rejected_outcome(
                    PboVerdictStatus::HashMismatch,
                    vec![PboMismatchRecord {
                        entry_id,
                        name: raw_name.to_owned(),
                        path: raw_name.to_owned(),
                        kind: PboMismatchKind::HashMismatch,
                        client_hash: hash_bytes.to_vec(),
                        expected_hash: extra.allowed_sha1s.first().copied(),
                    }],
                    0,
                    0,
                    0,
                    None,
                    format!("hash mismatch for allowlisted PBO '{raw_name}'"),
                );
            }
            (Some(client_sha1), None)
        } else if self.policy.allow_extra_client_pbos {
            (None, None)
        } else {
            return rejected_outcome(
                PboVerdictStatus::UnauthorizedExtraPbo,
                vec![PboMismatchRecord {
                    entry_id,
                    name: raw_name.to_owned(),
                    path: raw_name.to_owned(),
                    kind: PboMismatchKind::UnauthorizedClientPbo,
                    client_hash: hash_bytes.to_vec(),
                    expected_hash: None,
                }],
                0,
                0,
                1,
                None,
                format!("unauthorized PBO '{raw_name}'"),
            );
        };

        let require_footer_sha1_match =
            level == 0 || (suffix_opt.is_none() && !self.policy.verify_rsa_signatures);
        if require_footer_sha1_match
            && let Some(expected) = expected_sha1
            && client_sha1 != expected
        {
            return rejected_outcome(
                PboVerdictStatus::HashMismatch,
                vec![PboMismatchRecord {
                    entry_id,
                    name: raw_name.to_owned(),
                    path: raw_name.to_owned(),
                    kind: PboMismatchKind::HashMismatch,
                    client_hash: hash_bytes.to_vec(),
                    expected_hash: Some(expected),
                }],
                0,
                0,
                0,
                None,
                format!("hash mismatch for '{raw_name}'"),
            );
        }

        let rsa_digest: [u8; PBO_SHA1_LEN] = if version >= 2 && suffix_opt.is_some() {
            Sha1::digest(hash_bytes).into()
        } else {
            client_sha1
        };

        if let Some(sig_err) = self.evaluate_separated_signature(
            key_name,
            key_content,
            signature,
            &rsa_digest,
            version,
            level,
            server_bisigns,
        ) {
            return rejected_outcome(
                PboVerdictStatus::SignatureInvalidOrUntrusted,
                vec![PboMismatchRecord {
                    entry_id,
                    name: raw_name.to_owned(),
                    path: raw_name.to_owned(),
                    kind: sig_err,
                    client_hash: hash_bytes.to_vec(),
                    expected_hash: expected_sha1,
                }],
                0,
                0,
                0,
                None,
                format!("signature check failed ({sig_err:?}) for '{raw_name}'"),
            );
        }

        PboVerificationOutcome {
            approved: true,
            status: PboVerdictStatus::Approved,
            values: vec![1],
            detail: "ok".to_owned(),
            mismatches: Vec::new(),
            verified_count: 1,
            missing_count: 0,
            unauthorized_count: 0,
            gproj_hash: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_separated_signature(
        &self,
        key_name: &str,
        key_content: &[u8],
        signature: &[u8],
        client_sha1: &[u8; PBO_SHA1_LEN],
        version: u32,
        level: u32,
        server_bisigns: Option<&[BisignMetadata]>,
    ) -> Option<PboMismatchKind> {
        if self.policy.signature_level == SignatureVerificationLevel::HashOnly {
            return None;
        }
        if signature.is_empty() {
            return Some(PboMismatchKind::MissingSignature);
        }
        if let Ok(parsed_bisign) = BisignMetadata::parse(signature) {
            return self.evaluate_signature_meta(
                &parsed_bisign,
                client_sha1,
                level,
                server_bisigns,
            );
        }
        if version < self.policy.min_bisign_version {
            return Some(PboMismatchKind::BisignVersionTooLow);
        }
        if key_content.is_empty() {
            return Some(PboMismatchKind::InvalidSignatureFormat);
        }
        let parsed_bikey = match BikeyMetadata::parse(key_content) {
            Ok(bikey) => bikey,
            Err(_) if !key_name.is_empty() => {
                let mut wrapped = Vec::with_capacity(key_name.len() + 5 + key_content.len());
                wrapped.extend_from_slice(key_name.as_bytes());
                wrapped.push(0);
                let Ok(len_u32) = u32::try_from(key_content.len()) else {
                    return Some(PboMismatchKind::InvalidSignatureFormat);
                };
                wrapped.extend_from_slice(&len_u32.to_le_bytes());
                wrapped.extend_from_slice(key_content);
                match BikeyMetadata::parse(&wrapped) {
                    Ok(bikey) => bikey,
                    Err(_) => return Some(PboMismatchKind::InvalidSignatureFormat),
                }
            }
            Err(_) => return Some(PboMismatchKind::InvalidSignatureFormat),
        };
        if !key_name.is_empty() && !parsed_bikey.key_name.eq_ignore_ascii_case(key_name) {
            return Some(PboMismatchKind::InvalidSignatureFormat);
        }
        let has_bikey_allowlist = !self.policy.allowed_bikeys.is_empty();
        if has_bikey_allowlist && !self.policy.allowed_bikeys.contains_sha256(&parsed_bikey.raw_sha256)
        {
            return Some(PboMismatchKind::UntrustedBikey);
        }
        if !has_bikey_allowlist {
            let Some(catalog_sigs) = server_bisigns else {
                return Some(PboMismatchKind::UntrustedBikey);
            };
            if !catalog_sigs
                .iter()
                .any(|s| s.bikey_sha256 == parsed_bikey.raw_sha256)
            {
                return Some(PboMismatchKind::UntrustedBikey);
            }
        }
        if self.policy.verify_rsa_signatures
            && !parsed_bikey.verify_pkcs1_sha1(signature, client_sha1)
        {
            return Some(PboMismatchKind::SignatureBytesMismatch);
        }
        None
    }

    fn evaluate_signature(
        &self,
        sig_bytes: &[u8],
        client_sha1: &[u8; PBO_SHA1_LEN],
        server_bisigns: Option<&[BisignMetadata]>,
    ) -> Option<PboMismatchKind> {
        if self.policy.signature_level == SignatureVerificationLevel::HashOnly {
            return None;
        }
        if sig_bytes.is_empty() {
            return Some(PboMismatchKind::MissingSignature);
        }
        let Ok(client_sig) = BisignMetadata::parse(sig_bytes) else {
            return Some(PboMismatchKind::InvalidSignatureFormat);
        };
        // Manifest verification supplies the PBO footer SHA-1, which `.bisign` v1/v2/v3 signs in `sig1`.
        self.evaluate_signature_meta(&client_sig, client_sha1, 0, server_bisigns)
    }

    fn evaluate_signature_meta(
        &self,
        client_sig: &BisignMetadata,
        signed_sha1: &[u8; PBO_SHA1_LEN],
        level: u32,
        server_bisigns: Option<&[BisignMetadata]>,
    ) -> Option<PboMismatchKind> {
        if self.policy.signature_level == SignatureVerificationLevel::HashOnly {
            return None;
        }
        if client_sig.version < self.policy.min_bisign_version {
            return Some(PboMismatchKind::BisignVersionTooLow);
        }

        let has_bikey_allowlist = !self.policy.allowed_bikeys.is_empty();
        if has_bikey_allowlist && !self.policy.allowed_bikeys.contains_bisign(client_sig) {
            return Some(PboMismatchKind::UntrustedBikey);
        }

        match self.policy.signature_level {
            SignatureVerificationLevel::HashOnly => return None,
            SignatureVerificationLevel::AllowlistedBisign => {
                if !has_bikey_allowlist {
                    let Some(catalog_sigs) = server_bisigns else {
                        return Some(PboMismatchKind::UntrustedBikey);
                    };
                    if !catalog_sigs
                        .iter()
                        .any(|s| s.bikey_sha256 == client_sig.bikey_sha256)
                    {
                        return Some(PboMismatchKind::UntrustedBikey);
                    }
                }
            }
            SignatureVerificationLevel::Strict => {
                if let Some(catalog_sigs) = server_bisigns {
                    if !has_bikey_allowlist && catalog_sigs.is_empty() {
                        return Some(PboMismatchKind::UntrustedBikey);
                    }
                    if (self.policy.require_server_bisign_match || !has_bikey_allowlist)
                        && !catalog_sigs
                            .iter()
                            .any(|s| s.raw_sha256 == client_sig.raw_sha256)
                    {
                        return Some(PboMismatchKind::SignatureBytesMismatch);
                    }
                } else if !has_bikey_allowlist {
                    return Some(PboMismatchKind::UntrustedBikey);
                }
            }
        }

        if self.policy.verify_rsa_signatures {
            let key_blob = self
                .policy
                .allowed_bikeys
                .get_by_sha256(&client_sig.bikey_sha256)
                .map(BikeyMetadata::key_blob)
                .unwrap_or_else(|| client_sig.key_blob());
            let sig_slice = if level == 0 {
                client_sig.sig1()
            } else {
                client_sig.signature_for_level(level)
            };
            if !crate::rsa::verify_rsa1_pkcs1_sha1(key_blob, sig_slice, signed_sha1) {
                return Some(PboMismatchKind::SignatureBytesMismatch);
            }
        }
        None
    }
}

fn extract_answer_sha1_and_suffix(
    version: u32,
    hash_bytes: &[u8],
) -> Option<([u8; PBO_SHA1_LEN], Option<&[u8]>)> {
    if hash_bytes.len() == PBO_SHA1_LEN || hash_bytes.len() == PBO_SHA1_LEN * 2 {
        return decode_sha1_bytes(hash_bytes).map(|sha| (sha, None));
    }
    if version == 1 && hash_bytes.len() > 20 {
        let sha = hash_bytes[..20].try_into().ok()?;
        return Some((sha, Some(&hash_bytes[20..])));
    }
    if version >= 2 && hash_bytes.len() > 40 {
        let sha = hash_bytes[..20].try_into().ok()?;
        return Some((sha, Some(&hash_bytes[40..])));
    }
    None
}

fn rejected_outcome(
    status: PboVerdictStatus,
    mismatches: Vec<PboMismatchRecord>,
    verified_count: usize,
    missing_count: usize,
    unauthorized_count: usize,
    gproj_hash: Option<u32>,
    detail: String,
) -> PboVerificationOutcome {
    let values = vec![
        status as u32,
        mismatches.len() as u32,
        missing_count as u32,
        unauthorized_count as u32,
    ];
    PboVerificationOutcome {
        approved: false,
        status,
        values,
        detail: truncate_utf8_bounded(detail, MAX_VERDICT_DETAIL_BYTES),
        mismatches,
        verified_count,
        missing_count,
        unauthorized_count,
        gproj_hash,
    }
}

fn classify_primary_status(mismatches: &[PboMismatchRecord]) -> PboVerdictStatus {
    let mut has_missing = false;
    let mut has_hash = false;
    let mut has_sig = false;
    let mut has_unauth = false;
    let mut has_dup = false;
    let mut has_invalid = false;
    for m in mismatches {
        match m.kind {
            PboMismatchKind::InvalidEntryName => has_invalid = true,
            PboMismatchKind::DuplicateClientEntry => has_dup = true,
            PboMismatchKind::HashMismatch => has_hash = true,
            PboMismatchKind::MissingSignature
            | PboMismatchKind::InvalidSignatureFormat
            | PboMismatchKind::BisignVersionTooLow
            | PboMismatchKind::UntrustedBikey
            | PboMismatchKind::SignatureBytesMismatch => has_sig = true,
            PboMismatchKind::UnauthorizedClientPbo => has_unauth = true,
            PboMismatchKind::MissingFromClient => has_missing = true,
        }
    }
    if has_invalid {
        PboVerdictStatus::MalformedManifest
    } else if has_dup {
        PboVerdictStatus::DuplicateClientEntry
    } else if has_hash {
        PboVerdictStatus::HashMismatch
    } else if has_sig {
        PboVerdictStatus::SignatureInvalidOrUntrusted
    } else if has_unauth {
        PboVerdictStatus::UnauthorizedExtraPbo
    } else if has_missing {
        PboVerdictStatus::MissingRequiredPbo
    } else {
        PboVerdictStatus::MalformedManifest
    }
}

fn format_mismatch_detail(
    mismatches: &[PboMismatchRecord],
    verified_count: usize,
    missing_count: usize,
    unauthorized_count: usize,
) -> String {
    let sample: Vec<String> = mismatches
        .iter()
        .take(4)
        .map(|m| format!("{}:{:?}", m.name, m.kind))
        .collect();
    let suffix = if mismatches.len() > 4 { ", ..." } else { "" };
    format!(
        "verified={verified_count} mismatches={} missing={missing_count} unauthorized={unauthorized_count} [{} {suffix}]",
        mismatches.len(),
        sample.join(", ")
    )
}

fn constant_time_eq_20(a: &[u8], b: &[u8; PBO_SHA1_LEN]) -> bool {
    if a.len() != PBO_SHA1_LEN {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn truncate_utf8_bounded(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    s.truncate(idx);
    s
}
