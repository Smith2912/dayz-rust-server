//! Stateful per-client `.423` PBO verification session state machine.
//!
//! Integrates `<server_root>/keys` `.bikey` allowlist loading, timed challenges,
//! `SegmentedData` (`eid=74..76` and raw `0x0D0369AA`/`0x0DAA0369`/`0x03690DAA`)
//! reassembly, `DataSignatureAsk(77)`/`Answer(78)`, `FileSignatureAsk(87)`/`Answer(88)`,
//! `HackedData(79)`, and fail-closed timeout + `.423` `0x70..=0x86` rejection verdicts.

use crate::{
    bisign::{BikeyAllowlist, BisignError},
    catalog::{PboCatalog, PboScanConfig, PboScanError, bohemia_crc32, eq_pbo_name},
    verify::{
        PboVerdictStatus, PboVerificationEngine, PboVerificationOutcome, PboVerificationPolicy,
        SignatureVerificationLevel, map_retail_verdict_word,
    },
    wire::{
        CompressionType, PBO_CHANNEL_CHALLENGE, PBO_CHANNEL_MANIFEST, PBO_CHANNEL_VERDICT,
        PboManifestMessage, PboVerdictMessage, SegmentedDataError, SegmentedDataReceiver,
        SegmentedWireMessage,
    },
    wire_structured::{
        DataSignatureAnswerMessage, DataSignatureAskMessage, FileSignatureAnswerMessage,
        FileSignatureAskMessage, StructuredPboMessage,
    },
};
use std::{
    fmt,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

/// `.423` PBO verification rejection / kick codes (`0x1408BE460..BEB78`, `SPEC_STAGE4.md` §3).
pub const PBO_REJECT_INVALID_CONTEXT: u32 = 0x70;
pub const PBO_REJECT_MISSING_PBO: u32 = 0x75;
pub const PBO_REJECT_HASH_MISMATCH: u32 = 0x76;
pub const PBO_REJECT_UNEXPECTED_PBO: u32 = 0x77;
pub const PBO_REJECT_UNTRUSTED_KEY: u32 = 0x78;
pub const PBO_REJECT_INVALID_SIGNATURE: u32 = 0x79;
pub const PBO_REJECT_CORRUPTED_DATA: u32 = 0x7A;
pub const PBO_REJECT_HACKED_DATA: u32 = 0x7B;
pub const PBO_REJECT_GPROJ_MISMATCH: u32 = 0x7C;
pub const PBO_REJECT_DUPLICATE_ENTRY: u32 = 0x7D;
pub const PBO_REJECT_TIMEOUT: u32 = 0x80;
pub const PBO_REJECT_PROTOCOL_VIOLATION: u32 = 0x86;

pub const DEFAULT_CHALLENGE_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_ASK_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_MAX_KEYS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SigVerMode {
    Disabled = 0,
    HashOnly = 1,
    AllowlistedBisign = 2,
    #[default]
    Strict = 3,
}

impl SigVerMode {
    /// Maps DayZ `verifySignatures` (`0 | 1 | 2`) onto `SigVerMode`.
    pub fn from_verify_signatures(value: u32) -> Result<Self, PboSessionVerifierError> {
        match value {
            0 => Ok(Self::Disabled),
            1 => Ok(Self::AllowlistedBisign),
            2 => Ok(Self::Strict),
            other => Err(PboSessionVerifierError::InvalidVerifySignaturesMode(other)),
        }
    }

    pub fn signature_level(self) -> SignatureVerificationLevel {
        match self {
            Self::Disabled | Self::HashOnly => SignatureVerificationLevel::HashOnly,
            Self::AllowlistedBisign => SignatureVerificationLevel::AllowlistedBisign,
            Self::Strict => SignatureVerificationLevel::Strict,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChallengeFraming {
    #[default]
    StructuredEnfusion,
    RawMagic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PboSessionVerifierError {
    InvalidVerifySignaturesMode(u32),
    AlreadyStarted,
    InvalidStateForAsk,
    CatalogScan(PboScanError),
    KeysScan(BisignError),
    EncodeError(SegmentedDataError),
}

impl fmt::Display for PboSessionVerifierError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidVerifySignaturesMode(v) => {
                write!(f, "unsupported verifySignatures mode {v} (expected 0..=2)")
            }
            Self::AlreadyStarted => f.write_str("PBO session verifier already started"),
            Self::InvalidStateForAsk => {
                f.write_str("cannot issue signature ask in current verifier state")
            }
            Self::CatalogScan(e) => write!(f, "PBO catalog scan failed: {e}"),
            Self::KeysScan(e) => write!(f, "PBO keys scan failed: {e}"),
            Self::EncodeError(e) => write!(f, "PBO wire encode failed: {e}"),
        }
    }
}

impl std::error::Error for PboSessionVerifierError {}

impl From<PboScanError> for PboSessionVerifierError {
    fn from(err: PboScanError) -> Self {
        Self::CatalogScan(err)
    }
}

impl From<BisignError> for PboSessionVerifierError {
    fn from(err: BisignError) -> Self {
        Self::KeysScan(err)
    }
}

impl From<SegmentedDataError> for PboSessionVerifierError {
    fn from(err: SegmentedDataError) -> Self {
        Self::EncodeError(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboSessionVerifierConfig {
    pub mode: SigVerMode,
    pub framing: ChallengeFraming,
    pub challenge_timeout_ms: u64,
    pub ask_timeout_ms: u64,
    pub expected_gproj_hash: Option<u32>,
    pub require_client_gproj_hash: bool,
    pub min_bisign_version: u32,
    pub require_server_bisign_match: bool,
    pub verify_rsa_signatures: bool,
    pub max_keys: usize,
    pub enforce_transfer_id: bool,
    pub scan_config: PboScanConfig,
}

impl Default for PboSessionVerifierConfig {
    fn default() -> Self {
        Self {
            mode: SigVerMode::Strict,
            framing: ChallengeFraming::StructuredEnfusion,
            challenge_timeout_ms: DEFAULT_CHALLENGE_TIMEOUT_MS,
            ask_timeout_ms: DEFAULT_ASK_TIMEOUT_MS,
            expected_gproj_hash: None,
            require_client_gproj_hash: true,
            min_bisign_version: 2,
            require_server_bisign_match: false,
            verify_rsa_signatures: true,
            max_keys: DEFAULT_MAX_KEYS,
            enforce_transfer_id: false,
            scan_config: PboScanConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PboSessionState {
    Idle,
    AwaitingManifest {
        started_at_ms: u64,
        deadline_ms: u64,
        transfer_id: u32,
    },
    AwaitingDataSignature {
        index: i32,
        expected_name: String,
        started_at_ms: u64,
        deadline_ms: u64,
    },
    AwaitingFileSignature {
        file: String,
        started_at_ms: u64,
        deadline_ms: u64,
    },
    Approved,
    Rejected {
        code: u32,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PboSessionVerdict {
    Approved {
        verified_count: usize,
    },
    Rejected {
        code: u32,
        reason: String,
        outcome: Option<PboVerificationOutcome>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PboVerifierStep {
    pub outbound_frames: Vec<Vec<u8>>,
    pub state: PboSessionState,
    pub verdict: Option<PboSessionVerdict>,
}

/// Loads `<server_root>/keys` `.bikey` files into a deterministic [`BikeyAllowlist`].
pub fn load_server_keys_allowlist(
    server_root: &Path,
    max_keys: usize,
) -> Result<BikeyAllowlist, BisignError> {
    let keys_dir = server_root.join("keys");
    BikeyAllowlist::scan_directory(&keys_dir, max_keys)
}

/// Maps a [`PboVerificationOutcome`] failure status to a `.423` `0x70..=0x86` rejection code.
pub fn map_outcome_reject_code(outcome: &PboVerificationOutcome) -> u32 {
    match outcome.status {
        PboVerdictStatus::Approved => 0,
        PboVerdictStatus::MissingRequiredPbo => PBO_REJECT_MISSING_PBO,
        PboVerdictStatus::HashMismatch => PBO_REJECT_HASH_MISMATCH,
        PboVerdictStatus::UnauthorizedExtraPbo => PBO_REJECT_UNEXPECTED_PBO,
        PboVerdictStatus::GprojHashMismatch => PBO_REJECT_GPROJ_MISMATCH,
        PboVerdictStatus::DuplicateClientEntry => PBO_REJECT_DUPLICATE_ENTRY,
        PboVerdictStatus::MalformedManifest => PBO_REJECT_CORRUPTED_DATA,
        PboVerdictStatus::SignatureInvalidOrUntrusted => {
            if outcome
                .mismatches
                .iter()
                .any(|m| m.kind == crate::verify::PboMismatchKind::UntrustedBikey)
            {
                PBO_REJECT_UNTRUSTED_KEY
            } else {
                PBO_REJECT_INVALID_SIGNATURE
            }
        }
    }
}

/// Stateful per-client `.423` PBO verification session engine.
#[derive(Debug)]
pub struct PboSessionVerifier {
    engine: PboVerificationEngine,
    config: PboSessionVerifierConfig,
    state: PboSessionState,
    verdict: Option<PboSessionVerdict>,
    rx: SegmentedDataReceiver,
    next_transfer_id: u32,
}

impl PboSessionVerifier {
    pub fn new(engine: PboVerificationEngine, config: PboSessionVerifierConfig) -> Self {
        Self {
            engine,
            config,
            state: PboSessionState::Idle,
            verdict: None,
            rx: SegmentedDataReceiver::new(),
            next_transfer_id: 1,
        }
    }

    fn from_catalog_and_keys(
        catalog: PboCatalog,
        allowed_bikeys: BikeyAllowlist,
        config: PboSessionVerifierConfig,
    ) -> Self {
        let policy = PboVerificationPolicy {
            signature_level: config.mode.signature_level(),
            expected_gproj_hash: config.expected_gproj_hash,
            require_client_gproj_hash: config.require_client_gproj_hash,
            min_bisign_version: config.min_bisign_version,
            require_server_bisign_match: config.require_server_bisign_match,
            verify_rsa_signatures: config.verify_rsa_signatures,
            allowed_bikeys,
            ..PboVerificationPolicy::default()
        };
        Self::new(PboVerificationEngine::new(catalog, policy), config)
    }

    /// Scans `<server_root>/{dta,addons,bliss}` and `<server_root>/keys` (when signature
    /// verification requires keys) to construct a fail-closed per-session verifier.
    ///
    /// Automatically computes `expected_gproj_hash = Some(bohemia_crc32(dayz.gproj))` when
    /// `config.expected_gproj_hash` is `None` and `<server_root>/dayz.gproj` exists.
    pub fn from_server_root(
        server_root: &Path,
        config: PboSessionVerifierConfig,
    ) -> Result<Self, PboSessionVerifierError> {
        let config = resolve_server_root_gproj(server_root, config)?;
        let catalog = PboCatalog::scan_server_root(server_root, &config.scan_config)?;
        let allowed_bikeys = match config.mode {
            SigVerMode::Disabled | SigVerMode::HashOnly => {
                if server_root.join("keys").is_dir() {
                    load_server_keys_allowlist(server_root, config.max_keys)?
                } else {
                    BikeyAllowlist::new()
                }
            }
            SigVerMode::AllowlistedBisign | SigVerMode::Strict => {
                load_server_keys_allowlist(server_root, config.max_keys)?
            }
        };

        Ok(Self::from_catalog_and_keys(catalog, allowed_bikeys, config))
    }

    /// Scans `<server_root>`, `-mod=`, and `-serverMod=` directories together with their
    /// `.bikey` folders to construct a fail-closed mod-aware per-session verifier.
    ///
    /// Automatically computes `expected_gproj_hash = Some(bohemia_crc32(dayz.gproj))` when
    /// `config.expected_gproj_hash` is `None` and `<server_root>/dayz.gproj` exists.
    pub fn from_server_root_with_mods(
        server_root: &Path,
        client_mods: &[PathBuf],
        server_mods: &[PathBuf],
        config: PboSessionVerifierConfig,
    ) -> Result<Self, PboSessionVerifierError> {
        let config = resolve_server_root_gproj(server_root, config)?;
        let scan = PboCatalog::scan_server_root_with_mods_config(
            server_root,
            client_mods,
            server_mods,
            &config.scan_config,
            config.max_keys,
            true,
        )?;
        Ok(Self::from_catalog_and_keys(scan.catalog, scan.bikeys, config))
    }

    pub fn engine(&self) -> &PboVerificationEngine {
        &self.engine
    }

    pub fn config(&self) -> &PboSessionVerifierConfig {
        &self.config
    }

    pub fn state(&self) -> &PboSessionState {
        &self.state
    }

    pub fn verdict(&self) -> Option<&PboSessionVerdict> {
        self.verdict.as_ref()
    }

    pub fn is_approved(&self) -> bool {
        matches!(self.state, PboSessionState::Approved)
    }

    pub fn is_rejected(&self) -> bool {
        matches!(self.state, PboSessionState::Rejected { .. })
    }

    pub fn is_terminal(&self) -> bool {
        self.is_approved() || self.is_rejected()
    }

    fn alloc_transfer_id(&mut self) -> u32 {
        let id = self.next_transfer_id;
        self.next_transfer_id = self.next_transfer_id.wrapping_add(1).max(1);
        id
    }

    /// Initiates verification for one client session, emitting Channel `0` challenge frames
    /// (or failing closed with `0x70` if the server catalog is empty when verification is enabled).
    pub fn start(
        &mut self,
        player_id: u32,
        now_ms: u64,
    ) -> Result<PboVerifierStep, PboSessionVerifierError> {
        if !matches!(self.state, PboSessionState::Idle) {
            return Err(PboSessionVerifierError::AlreadyStarted);
        }
        if self.config.mode == SigVerMode::Disabled {
            self.state = PboSessionState::Approved;
            let verdict = PboSessionVerdict::Approved {
                verified_count: self.engine.catalog().len(),
            };
            self.verdict = Some(verdict.clone());
            return Ok(PboVerifierStep {
                outbound_frames: Vec::new(),
                state: self.state.clone(),
                verdict: Some(verdict),
            });
        }
        if self.engine.catalog().is_empty() {
            return Ok(self.fail_closed(
                PBO_REJECT_INVALID_CONTEXT,
                "server PBO catalog is empty",
                None,
            ));
        }

        let ch0_id = self.alloc_transfer_id();
        let phase_a_id = self.alloc_transfer_id();
        let outbound_frames = match self.config.framing {
            ChallengeFraming::StructuredEnfusion => {
                let mut frames = self
                    .engine
                    .encode_challenge_structured_frames(ch0_id, player_id)?;
                frames.extend(
                    self.engine
                        .encode_challenge_mods_structured_frames(phase_a_id)?,
                );
                frames
            }
            ChallengeFraming::RawMagic => {
                let mut frames = self.engine.encode_challenge_frames(ch0_id, player_id)?;
                frames.extend(self.engine.encode_challenge_mods_frames(phase_a_id)?);
                frames
            }
        };
        let deadline_ms = now_ms.saturating_add(self.config.challenge_timeout_ms);
        self.state = PboSessionState::AwaitingManifest {
            started_at_ms: now_ms,
            deadline_ms,
            transfer_id: phase_a_id,
        };
        Ok(PboVerifierStep {
            outbound_frames,
            state: self.state.clone(),
            verdict: None,
        })
    }

    /// Issues an outbound `eid=77` (`DataSignatureAsk`) probe for catalog entry `index`.
    pub fn issue_data_signature_ask(
        &mut self,
        index: i32,
        level: u32,
        now_ms: u64,
    ) -> Result<PboVerifierStep, PboSessionVerifierError> {
        if self.is_rejected() || matches!(self.state, PboSessionState::Idle) {
            return Err(PboSessionVerifierError::InvalidStateForAsk);
        }
        let Ok(idx) = usize::try_from(index) else {
            return Ok(self.fail_closed(
                PBO_REJECT_INVALID_CONTEXT,
                format!("negative DataSignatureAsk index {index}"),
                None,
            ));
        };
        let Some(entry) = self.engine.catalog().entries().get(idx) else {
            return Ok(self.fail_closed(
                PBO_REJECT_INVALID_CONTEXT,
                format!("DataSignatureAsk index {index} out of catalog bounds"),
                None,
            ));
        };
        let frame = DataSignatureAskMessage { index, level }
            .encode()
            .map_err(|_| PboSessionVerifierError::EncodeError(SegmentedDataError::InvalidMagic))?;
        self.state = PboSessionState::AwaitingDataSignature {
            index,
            expected_name: entry.name.clone(),
            started_at_ms: now_ms,
            deadline_ms: now_ms.saturating_add(self.config.ask_timeout_ms),
        };
        Ok(PboVerifierStep {
            outbound_frames: vec![frame],
            state: self.state.clone(),
            verdict: None,
        })
    }

    /// Issues an outbound `eid=87` (`FileSignatureAsk`) probe for a catalog file.
    pub fn issue_file_signature_ask(
        &mut self,
        file: &str,
        level: u32,
        now_ms: u64,
    ) -> Result<PboVerifierStep, PboSessionVerifierError> {
        if self.is_rejected() || matches!(self.state, PboSessionState::Idle) {
            return Err(PboSessionVerifierError::InvalidStateForAsk);
        }
        if self.engine.catalog().get_by_name_or_virtual_path(file).is_none() {
            return Ok(self.fail_closed(
                PBO_REJECT_MISSING_PBO,
                format!("FileSignatureAsk target '{file}' not in server catalog"),
                None,
            ));
        }
        let frame = FileSignatureAskMessage {
            file: file.to_owned(),
            level,
        }
        .encode()
        .map_err(|_| PboSessionVerifierError::EncodeError(SegmentedDataError::InvalidMagic))?;
        self.state = PboSessionState::AwaitingFileSignature {
            file: file.to_owned(),
            started_at_ms: now_ms,
            deadline_ms: now_ms.saturating_add(self.config.ask_timeout_ms),
        };
        Ok(PboVerifierStep {
            outbound_frames: vec![frame],
            state: self.state.clone(),
            verdict: None,
        })
    }

    /// Checks whether the active challenge or signature-ask timer has expired; fails closed with `0x80`.
    pub fn poll_timeout(&mut self, now_ms: u64) -> Option<PboVerifierStep> {
        let deadline = match self.state {
            PboSessionState::AwaitingManifest { deadline_ms, .. }
            | PboSessionState::AwaitingDataSignature { deadline_ms, .. }
            | PboSessionState::AwaitingFileSignature { deadline_ms, .. } => deadline_ms,
            _ => return None,
        };
        if now_ms < deadline {
            return None;
        }
        Some(self.fail_closed(
            PBO_REJECT_TIMEOUT,
            format!("PBO verification timed out at {now_ms}ms (deadline {deadline}ms)"),
            None,
        ))
    }

    /// Consumes one inbound raw-magic (`0x0D0369AA`/`0x0DAA0369`/`0x03690DAA`) or structured
    /// Enfusion (`eid=74..79, 87, 88`) PBO verification frame and advances state fail-closed.
    pub fn on_inbound_frame(&mut self, payload: &[u8], now_ms: u64) -> PboVerifierStep {
        if let Some(timeout_step) = self.poll_timeout(now_ms) {
            return timeout_step;
        }

        // Try structured Enfusion first if payload isn't a raw magic frame.
        if !looks_like_raw_segmented_magic(payload) {
            match StructuredPboMessage::decode(payload) {
                Ok(msg) => return self.on_structured_message(&msg, now_ms),
                Err(err) => {
                    return self.fail_closed(
                        PBO_REJECT_CORRUPTED_DATA,
                        format!("malformed structured PBO message: {err}"),
                        None,
                    );
                }
            }
        }

        self.on_raw_segmented_frame(payload, now_ms)
    }

    pub fn on_raw_segmented_frame(&mut self, payload: &[u8], now_ms: u64) -> PboVerifierStep {
        if let Some(timeout_step) = self.poll_timeout(now_ms) {
            return timeout_step;
        }
        if self.is_terminal() {
            return self.current_step();
        }
        let msg = match SegmentedWireMessage::decode_payload(payload) {
            Ok(m) => m,
            Err(err) => {
                return self.fail_closed(
                    PBO_REJECT_CORRUPTED_DATA,
                    format!("malformed raw SegmentedData frame: {err}"),
                    None,
                );
            }
        };
        self.process_segmented_wire_message(msg)
    }

    pub fn on_structured_message(
        &mut self,
        msg: &StructuredPboMessage,
        now_ms: u64,
    ) -> PboVerifierStep {
        if let Some(timeout_step) = self.poll_timeout(now_ms) {
            return timeout_step;
        }
        // Anti-cheat HackedData(79) is fail-closed even after prior approval.
        if let StructuredPboMessage::HackedData(hacked) = msg {
            let outcome = self.engine.evaluate_structured_message(msg);
            return self.fail_closed(
                PBO_REJECT_HACKED_DATA,
                format!(
                    "client reported HackedData(eid=79, type={}) for {}",
                    hacked.hack_type, hacked.filename
                ),
                Some(outcome),
            );
        }
        if self.is_terminal() {
            return self.current_step();
        }

        match msg {
            StructuredPboMessage::CompressedData(_)
            | StructuredPboMessage::CompressedDataSegment(_)
            | StructuredPboMessage::CompressedDataEnd(_) => {
                let wire_msg = match msg.to_segmented_wire_message() {
                    Ok(Some(m)) => m,
                    Ok(None) => {
                        return self.fail_closed(
                            PBO_REJECT_PROTOCOL_VIOLATION,
                            "unexpected non-segmented PBO message",
                            None,
                        );
                    }
                    Err(err) => {
                        return self.fail_closed(
                            PBO_REJECT_CORRUPTED_DATA,
                            format!("invalid structured SegmentedData message: {err}"),
                            None,
                        );
                    }
                };
                self.process_segmented_wire_message(wire_msg)
            }
            StructuredPboMessage::DataSignatureAnswer(answer) => {
                self.handle_data_signature_answer(answer)
            }
            StructuredPboMessage::FileSignatureAnswer(answer) => {
                self.handle_file_signature_answer(answer)
            }
            other => self.fail_closed(
                PBO_REJECT_PROTOCOL_VIOLATION,
                format!("unexpected inbound PBO message eid={}", other.eid()),
                None,
            ),
        }
    }

    fn process_segmented_wire_message(&mut self, msg: SegmentedWireMessage<'_>) -> PboVerifierStep {
        let expected_transfer_id = match self.state {
            PboSessionState::AwaitingManifest { transfer_id, .. } => transfer_id,
            _ => {
                return self.fail_closed(
                    PBO_REJECT_PROTOCOL_VIOLATION,
                    "received SegmentedData manifest outside AwaitingManifest state",
                    None,
                );
            }
        };
        let completed = match self
            .rx
            .feed(msg)
            .and_then(|opt| opt.map(crate::wire::CompletedSegmentedTransfer::into_decompressed).transpose())
        {
            Ok(Some(done)) => done,
            Ok(None) => return self.current_step(),
            Err(err) => {
                return self.fail_closed(
                    PBO_REJECT_CORRUPTED_DATA,
                    format!("SegmentedData reassembly/decompression failed: {err}"),
                    None,
                );
            }
        };
        match completed.channel_id {
            PBO_CHANNEL_CHALLENGE => {
                // Retail `.423` clients may echo or ack Channel 0 Challenge frames; ignore cleanly.
                self.current_step()
            }
            PBO_CHANNEL_MANIFEST => {
                if (completed.user_arg as i32) < 0 {
                    return self.fail_closed(
                        PBO_REJECT_PROTOCOL_VIOLATION,
                        format!(
                            "Channel 1 Phase B manifest carried negative user_arg {:#010x}",
                            completed.user_arg
                        ),
                        None,
                    );
                }
                if self.config.enforce_transfer_id && completed.transfer_id != expected_transfer_id {
                    return self.fail_closed(
                        PBO_REJECT_PROTOCOL_VIOLATION,
                        format!(
                            "Channel 1 Phase B transfer_id mismatch: expected {expected_transfer_id}, got {}",
                            completed.transfer_id
                        ),
                        None,
                    );
                }
                let manifest = match PboManifestMessage::decode(&completed.payload) {
                    Ok(m) => m,
                    Err(err) => {
                        return self.fail_closed(
                            PBO_REJECT_CORRUPTED_DATA,
                            format!("malformed Channel 1 manifest payload: {err}"),
                            None,
                        );
                    }
                };
                if manifest.entries.is_empty() && completed.user_arg != 0 {
                    return self.fail_closed(
                        PBO_REJECT_PROTOCOL_VIOLATION,
                        format!(
                            "Channel 1 Phase B user_arg {} mismatches empty entry list",
                            completed.user_arg
                        ),
                        None,
                    );
                }
                if !manifest.entries.is_empty()
                    && completed.user_arg != 0
                    && completed.user_arg as usize != manifest.entries.len()
                {
                    return self.fail_closed(
                        PBO_REJECT_PROTOCOL_VIOLATION,
                        format!(
                            "Channel 1 Phase B user_arg {} mismatches entry count {}",
                            completed.user_arg,
                            manifest.entries.len()
                        ),
                        None,
                    );
                }
                let outcome = self.engine.evaluate_phase_b_manifest(&manifest);
                self.apply_outcome(outcome)
            }
            PBO_CHANNEL_VERDICT => {
                if (completed.user_arg as i32) >= 0 {
                    return self.fail_closed(
                        PBO_REJECT_PROTOCOL_VIOLATION,
                        format!(
                            "Channel 2 Verdict from client carried non-negative user_arg {:#010x}",
                            completed.user_arg
                        ),
                        None,
                    );
                }
                let verdict_msg = match PboVerdictMessage::decode(&completed.payload) {
                    Ok(v) => v,
                    Err(err) => {
                        return self.fail_closed(
                            PBO_REJECT_CORRUPTED_DATA,
                            format!("malformed Channel 2 verdict payload: {err}"),
                            None,
                        );
                    }
                };
                let status_word = ((!completed.user_arg) >> 16) as u16;
                let code = map_retail_verdict_word(status_word);
                let detail = String::from_utf8_lossy(&verdict_msg.detail);
                self.fail_closed(
                    code,
                    format!(
                        "client reported Channel 2 verdict word={status_word} gproj={:#010x}: {detail}",
                        verdict_msg.gproj_hash
                    ),
                    None,
                )
            }
            other => self.fail_closed(
                PBO_REJECT_PROTOCOL_VIOLATION,
                format!("unexpected PBO SegmentedData channel {other}"),
                None,
            ),
        }
    }

    fn handle_data_signature_answer(
        &mut self,
        answer: &DataSignatureAnswerMessage,
    ) -> PboVerifierStep {
        let PboSessionState::AwaitingDataSignature {
            index,
            expected_name,
            ..
        } = &self.state
        else {
            return self.fail_closed(
                PBO_REJECT_PROTOCOL_VIOLATION,
                "unexpected DataSignatureAnswer(78) outside AwaitingDataSignature state",
                None,
            );
        };
        if answer.index != *index || !eq_pbo_name(&answer.filename, expected_name) {
            return self.fail_closed(
                PBO_REJECT_PROTOCOL_VIOLATION,
                format!(
                    "DataSignatureAnswer mismatch: expected index={index} '{expected_name}', got index={} '{}'",
                    answer.index, answer.filename
                ),
                None,
            );
        }
        let outcome = self.engine.evaluate_data_signature_answer(answer);
        self.apply_outcome(outcome)
    }

    fn handle_file_signature_answer(
        &mut self,
        answer: &FileSignatureAnswerMessage,
    ) -> PboVerifierStep {
        let PboSessionState::AwaitingFileSignature { file, .. } = &self.state else {
            return self.fail_closed(
                PBO_REJECT_PROTOCOL_VIOLATION,
                "unexpected FileSignatureAnswer(88) outside AwaitingFileSignature state",
                None,
            );
        };
        if !eq_pbo_name(&answer.file_name, file) {
            return self.fail_closed(
                PBO_REJECT_PROTOCOL_VIOLATION,
                format!(
                    "FileSignatureAnswer mismatch: expected '{file}', got '{}'",
                    answer.file_name
                ),
                None,
            );
        }
        let outcome = self.engine.evaluate_file_signature_answer(answer);
        self.apply_outcome(outcome)
    }

    fn apply_outcome(&mut self, outcome: PboVerificationOutcome) -> PboVerifierStep {
        if outcome.approved {
            self.state = PboSessionState::Approved;
            let verdict = PboSessionVerdict::Approved {
                verified_count: outcome.verified_count,
            };
            self.verdict = Some(verdict.clone());
            // Retail `.423` (`CLI 0x14096CD87`): NEVER emit Channel 2 Verdict on approval, because
            // retail clients treat `!(user_arg)` on Ch2 as a disconnect kick.
            return PboVerifierStep {
                outbound_frames: Vec::new(),
                state: self.state.clone(),
                verdict: Some(verdict),
            };
        }

        let code = map_outcome_reject_code(&outcome);
        let reason = outcome.detail.clone();
        self.fail_closed(code, reason, Some(outcome))
    }

    fn fail_closed(
        &mut self,
        code: u32,
        reason: impl Into<String>,
        outcome: Option<PboVerificationOutcome>,
    ) -> PboVerifierStep {
        let reason = reason.into();
        self.state = PboSessionState::Rejected {
            code,
            reason: reason.clone(),
        };
        let mut outbound_frames = Vec::new();
        if let Some(ref outcome) = outcome {
            let s2c_id = self.alloc_transfer_id();
            let verdict_id = self.alloc_transfer_id();
            match self.config.framing {
                ChallengeFraming::StructuredEnfusion => {
                    if let Ok(frames) = outcome.encode_server_manifest_structured_frames(s2c_id) {
                        outbound_frames.extend(frames);
                    }
                    if let Ok(frames) =
                        outcome.encode_verdict_structured_frames(verdict_id, outcome.gproj_hash)
                    {
                        outbound_frames.extend(frames);
                    }
                }
                ChallengeFraming::RawMagic => {
                    if let Ok(frames) = outcome.encode_server_manifest_frames(s2c_id) {
                        outbound_frames.extend(frames);
                    }
                    if let Ok(frames) = outcome.encode_verdict_frames(verdict_id, outcome.gproj_hash)
                    {
                        outbound_frames.extend(frames);
                    }
                }
            }
        } else {
            let synth = PboVerificationOutcome {
                approved: false,
                status: PboVerdictStatus::MalformedManifest,
                values: vec![code],
                detail: reason.clone(),
                mismatches: Vec::new(),
                verified_count: 0,
                missing_count: 0,
                unauthorized_count: 0,
                gproj_hash: None,
            };
            let verdict_id = self.alloc_transfer_id();
            let verdict_msg = PboVerdictMessage {
                values: vec![code],
                gproj_hash: self.engine.policy().expected_gproj_hash.unwrap_or(0),
                detail: reason.as_bytes().to_vec(),
            };
            let encoded = match self.config.framing {
                ChallengeFraming::StructuredEnfusion => {
                    let payload = verdict_msg.encode().unwrap_or_default();
                    let len = u32::try_from(payload.len()).unwrap_or(1).max(1);
                    crate::wire_structured::encode_structured_segmented_outbound(
                        verdict_id,
                        crate::wire::PBO_CHANNEL_VERDICT,
                        synth.verdict_user_arg(),
                        len,
                        CompressionType::Raw,
                        &payload,
                    )
                }
                ChallengeFraming::RawMagic => {
                    verdict_msg.encode_segmented_raw(verdict_id, synth.verdict_user_arg())
                }
            };
            if let Ok(frames) = encoded {
                outbound_frames.extend(frames);
            }
        }

        let verdict = PboSessionVerdict::Rejected {
            code,
            reason,
            outcome,
        };
        self.verdict = Some(verdict.clone());
        PboVerifierStep {
            outbound_frames,
            state: self.state.clone(),
            verdict: Some(verdict),
        }
    }

    fn current_step(&self) -> PboVerifierStep {
        PboVerifierStep {
            outbound_frames: Vec::new(),
            state: self.state.clone(),
            verdict: self.verdict.clone(),
        }
    }
}

fn resolve_server_root_gproj(
    server_root: &Path,
    mut config: PboSessionVerifierConfig,
) -> Result<PboSessionVerifierConfig, PboSessionVerifierError> {
    if config.expected_gproj_hash.is_some() {
        return Ok(config);
    }
    let gproj_path = server_root.join("dayz.gproj");
    let meta = if config.scan_config.follow_symlinks {
        fs::metadata(&gproj_path)
    } else {
        fs::symlink_metadata(&gproj_path)
    };
    let Ok(meta) = meta else {
        return Ok(config);
    };
    if !meta.file_type().is_file() || meta.len() > 1024 * 1024 {
        return Ok(config);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    File::open(&gproj_path)
        .and_then(|mut f| f.read_to_end(&mut bytes))
        .map_err(|e| PboScanError::Io(e.to_string()))?;
    config.expected_gproj_hash = Some(bohemia_crc32(&bytes));
    Ok(config)
}

fn looks_like_raw_segmented_magic(payload: &[u8]) -> bool {
    if payload.len() < 4 {
        return false;
    }
    let magic = u32::from_le_bytes(payload[..4].try_into().unwrap());
    matches!(
        magic,
        crate::wire::MAGIC_COMPRESSED_DATA
            | crate::wire::MAGIC_COMPRESSED_DATA_SEGMENT
            | crate::wire::MAGIC_COMPRESSED_DATA_END
    )
}
