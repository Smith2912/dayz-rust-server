//! Exact selected inputs for the installed alpha cohort, not a server bootstrap.
//!
//! This owner admits only three pinned files. It neither creates a mission nor
//! proves a version, signature, effective mount, client compatibility, or world.
use crate::read_bounded;
use dayz_pbo::{SharedPackageError, SharedPinnedPackage};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{fmt, fs::File, io, path::Path};

pub const BIN_BYTES: usize = 294_513;
pub const SCRIPTS_BYTES: usize = 14_451_052;
pub const MISSION_BYTES: usize = 2_788;
pub const BIN_SHA256: [u8; 32] = [
    0x10, 0x18, 0xf1, 0x71, 0x3c, 0x6f, 0xde, 0xa4, 0xbb, 0x35, 0xf9, 0xa2, 0xcd, 0xed, 0xfc, 0xe9,
    0x32, 0xf5, 0x83, 0xf1, 0x77, 0xfa, 0xcc, 0xb1, 0x8a, 0x71, 0x69, 0x48, 0xc7, 0x71, 0x81, 0x2c,
];
pub const SCRIPTS_SHA256: [u8; 32] = [
    0x36, 0xfd, 0x71, 0xc0, 0xb7, 0xae, 0x83, 0x99, 0xd9, 0x70, 0x3d, 0xb9, 0x5b, 0xcb, 0x96, 0x89,
    0xec, 0x62, 0x8a, 0x4d, 0xac, 0xf0, 0xe3, 0x94, 0x4f, 0xe3, 0x7a, 0xf3, 0xbd, 0x28, 0x32, 0x50,
];
pub const MISSION_SHA256: [u8; 32] = [
    0x73, 0x65, 0x8f, 0xca, 0x45, 0xad, 0xe1, 0xc5, 0x4d, 0x7e, 0xe7, 0x29, 0xb3, 0x1f, 0x78, 0xf3,
    0xc2, 0x7b, 0x46, 0x28, 0x2f, 0xfd, 0x3d, 0x50, 0x3d, 0x10, 0xb5, 0x24, 0xb8, 0xa2, 0x0a, 0xfb,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum InputRole {
    Bin,
    Scripts,
    Mission,
}

#[derive(Debug)]
pub enum InputCause {
    Read(io::Error),
    Length { expected: usize, actual: usize },
    DigestMismatch,
    Package(SharedPackageError),
}

#[derive(Debug)]
pub struct AlphaInputError {
    pub role: InputRole,
    pub cause: InputCause,
}
impl fmt::Display for AlphaInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: ", self.role)?;
        match &self.cause {
            InputCause::Read(e) => write!(f, "read: {e}"),
            InputCause::Length { expected, actual } => {
                write!(f, "expected {expected} bytes, got {actual}")
            }
            InputCause::DigestMismatch => write!(f, "digest mismatch"),
            InputCause::Package(e) => write!(f, "package: {e}"),
        }
    }
}
impl std::error::Error for AlphaInputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            InputCause::Read(e) => Some(e),
            InputCause::Package(e) => Some(e),
            _ => None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct InputIdentity {
    pub role: InputRole,
    pub bytes: usize,
    pub sha256: [u8; 32],
}

#[derive(Debug, Serialize)]
pub struct AlphaInputsReport {
    pub profile: &'static str,
    pub target_build: &'static str,
    pub scope: &'static str,
    pub inputs: [InputIdentity; 3],
    pub server_ready: bool,
    pub unresolved: [&'static str; 4],
}

/// Owns the same bytes whose identities were checked, without constructing a world.
#[derive(Debug)]
pub struct AlphaInputs {
    bin: SharedPinnedPackage,
    scripts: SharedPinnedPackage,
    mission: Vec<u8>,
    report: AlphaInputsReport,
}

fn check_length(role: InputRole, bytes: &[u8], expected: usize) -> Result<(), AlphaInputError> {
    if bytes.len() != expected {
        return Err(AlphaInputError {
            role,
            cause: InputCause::Length {
                expected,
                actual: bytes.len(),
            },
        });
    }
    Ok(())
}

fn check_digest(
    role: InputRole,
    bytes: &[u8],
    expected: &[u8; 32],
) -> Result<[u8; 32], AlphaInputError> {
    let actual: [u8; 32] = Sha256::digest(bytes).into();
    if &actual != expected {
        return Err(AlphaInputError {
            role,
            cause: InputCause::DigestMismatch,
        });
    }
    Ok(actual)
}

impl AlphaInputs {
    /// Exact size and digest checks precede PBO parsing for all three actual buffers.
    pub fn from_bytes(
        bin: Vec<u8>,
        scripts: Vec<u8>,
        mission: Vec<u8>,
    ) -> Result<Self, AlphaInputError> {
        check_length(InputRole::Bin, &bin, BIN_BYTES)?;
        check_length(InputRole::Scripts, &scripts, SCRIPTS_BYTES)?;
        check_length(InputRole::Mission, &mission, MISSION_BYTES)?;
        let bin_digest = check_digest(InputRole::Bin, &bin, &BIN_SHA256)?;
        let scripts_digest = check_digest(InputRole::Scripts, &scripts, &SCRIPTS_SHA256)?;
        let mission_digest = check_digest(InputRole::Mission, &mission, &MISSION_SHA256)?;
        let bin = SharedPinnedPackage::from_bytes(bin, &[BIN_SHA256]).map_err(|cause| {
            AlphaInputError {
                role: InputRole::Bin,
                cause: InputCause::Package(cause),
            }
        })?;
        let scripts =
            SharedPinnedPackage::from_bytes(scripts, &[SCRIPTS_SHA256]).map_err(|cause| {
                AlphaInputError {
                    role: InputRole::Scripts,
                    cause: InputCause::Package(cause),
                }
            })?;
        let report = AlphaInputsReport {
            profile: "alpha-selected-inputs-164446-v1",
            target_build: "1.30.164446.90",
            scope: "selected bin, scripts and mission bytes only",
            inputs: [
                InputIdentity {
                    role: InputRole::Bin,
                    bytes: bin.package().bytes_len(),
                    sha256: bin_digest,
                },
                InputIdentity {
                    role: InputRole::Scripts,
                    bytes: scripts.package().bytes_len(),
                    sha256: scripts_digest,
                },
                InputIdentity {
                    role: InputRole::Mission,
                    bytes: mission.len(),
                    sha256: mission_digest,
                },
            ],
            server_ready: false,
            unresolved: [
                "content closure and effective mounts",
                "mission and host behavior",
                "world and collision",
                "network and client acceptance",
            ],
        };
        Ok(Self {
            bin,
            scripts,
            mission,
            report,
        })
    }

    /// Opens each explicit path and reads at most its exact expected length plus one.
    pub fn load_files(bin: &Path, scripts: &Path, mission: &Path) -> Result<Self, AlphaInputError> {
        fn load(path: &Path, role: InputRole, limit: usize) -> Result<Vec<u8>, AlphaInputError> {
            let file = File::open(path).map_err(|cause| AlphaInputError {
                role,
                cause: InputCause::Read(cause),
            })?;
            read_bounded(file, limit).map_err(|cause| AlphaInputError {
                role,
                cause: InputCause::Read(cause),
            })
        }
        Self::from_bytes(
            load(bin, InputRole::Bin, BIN_BYTES)?,
            load(scripts, InputRole::Scripts, SCRIPTS_BYTES)?,
            load(mission, InputRole::Mission, MISSION_BYTES)?,
        )
    }

    pub fn bin(&self) -> &SharedPinnedPackage {
        &self.bin
    }
    pub fn scripts(&self) -> &SharedPinnedPackage {
        &self.scripts
    }
    pub fn mission(&self) -> &[u8] {
        &self.mission
    }
    pub fn report(&self) -> &AlphaInputsReport {
        &self.report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_role_rejects_short_and_oversized_inputs() {
        for (role, size) in [
            (InputRole::Bin, BIN_BYTES),
            (InputRole::Scripts, SCRIPTS_BYTES),
            (InputRole::Mission, MISSION_BYTES),
        ] {
            for actual in [0, size - 1, size + 1] {
                let error = check_length(role, &vec![0; actual], size).unwrap_err();
                assert_eq!(error.role, role);
                assert!(
                    matches!(error.cause, InputCause::Length { expected, actual: found } if expected == size && found == actual)
                );
            }
        }
    }

    #[test]
    fn constructor_rejects_each_length_before_hash_or_parse() {
        let error = AlphaInputs::from_bytes(vec![], vec![], vec![]).unwrap_err();
        assert_eq!(error.role, InputRole::Bin);
        let error = AlphaInputs::from_bytes(vec![0; BIN_BYTES], vec![], vec![]).unwrap_err();
        assert_eq!(error.role, InputRole::Scripts);
        let error = AlphaInputs::from_bytes(vec![0; BIN_BYTES], vec![0; SCRIPTS_BYTES], vec![])
            .unwrap_err();
        assert_eq!(error.role, InputRole::Mission);
        assert!(matches!(error.cause, InputCause::Length { .. }));
    }

    #[test]
    fn digest_checks_actual_bytes_and_preserves_role() {
        let bytes = b"input";
        let expected: [u8; 32] = Sha256::digest(bytes).into();
        assert_eq!(
            check_digest(InputRole::Mission, bytes, &expected).unwrap(),
            expected
        );
        let error = check_digest(InputRole::Mission, b"inpuu", &expected).unwrap_err();
        assert_eq!(error.role, InputRole::Mission);
        assert!(matches!(error.cause, InputCause::DigestMismatch));
    }

    #[test]
    fn bounded_reader_rejects_one_extra_byte() {
        assert_eq!(read_bounded(&b"abc"[..], 3).unwrap(), b"abc");
        assert_eq!(
            read_bounded(&b"abcd"[..], 3).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    /// Explicit opt-in: absence of the installed cohort is a failure, never a skip.
    #[test]
    #[ignore = "requires exact installed 164446 cohort via DAYZ_ALPHA_SERVER_ROOT"]
    fn installed_cohort_owner_tamper_and_old_bin_rejection() {
        let root =
            std::env::var_os("DAYZ_ALPHA_SERVER_ROOT").expect("DAYZ_ALPHA_SERVER_ROOT is required");
        let root = Path::new(&root);
        let bin_path = root.join("dta/bin.pbo");
        let scripts_path = root.join("dta/scripts.pbo");
        let mission_path = root.join("mpmissions/dayzOffline.chernarusplus/init.c");
        let admitted = AlphaInputs::load_files(&bin_path, &scripts_path, &mission_path)
            .expect("exact cohort admission");
        assert_eq!(admitted.bin().actual_sha256(), BIN_SHA256);
        assert_eq!(admitted.scripts().actual_sha256(), SCRIPTS_SHA256);
        assert_eq!(admitted.mission().len(), MISSION_BYTES);
        assert!(!admitted.report().server_ready);
        let serialized = serde_json::to_value(admitted.report()).unwrap();
        assert_eq!(serialized["server_ready"], false);
        assert_eq!(serialized["target_build"], "1.30.164446.90");
        assert_eq!(admitted.report().inputs[2].sha256, MISSION_SHA256);
        let scripts_clone = admitted.scripts().clone();
        assert!(scripts_clone.shares_storage_with(admitted.scripts()));
        let bin = std::fs::read(&bin_path).unwrap();
        let scripts = std::fs::read(&scripts_path).unwrap();
        let mission = std::fs::read(&mission_path).unwrap();
        let owned_mission = mission.clone();
        let mission_ptr = owned_mission.as_ptr();
        let second = AlphaInputs::from_bytes(bin.clone(), scripts.clone(), owned_mission).unwrap();
        assert_eq!(second.mission().as_ptr(), mission_ptr);
        assert_ne!(second.mission().as_ptr(), admitted.mission().as_ptr());
        let mut bad = mission.clone();
        bad[0] ^= 1;
        let error = AlphaInputs::from_bytes(bin.clone(), scripts.clone(), bad).unwrap_err();
        assert_eq!(error.role, InputRole::Mission);
        assert!(matches!(error.cause, InputCause::DigestMismatch));
        let mut bad = bin.clone();
        bad[0] ^= 1;
        let error = AlphaInputs::from_bytes(bad, scripts.clone(), mission.clone()).unwrap_err();
        assert_eq!(error.role, InputRole::Bin);
        assert!(matches!(error.cause, InputCause::DigestMismatch));
        let mut bad = scripts.clone();
        bad[0] ^= 1;
        let error = AlphaInputs::from_bytes(bin, bad, mission.clone()).unwrap_err();
        assert_eq!(error.role, InputRole::Scripts);
        assert!(matches!(error.cause, InputCause::DigestMismatch));
        let old = std::env::var_os("DAYZ_OLD_BIN_PBO")
            .map(std::fs::read)
            .transpose()
            .expect("read DAYZ_OLD_BIN_PBO")
            .unwrap_or_else(|| b"synthetic-legacy-bin-pbo".to_vec());
        let error = AlphaInputs::from_bytes(old, scripts, mission).unwrap_err();
        assert_eq!(error.role, InputRole::Bin);
        assert!(matches!(error.cause, InputCause::DigestMismatch));
        drop(admitted);
        assert_eq!(scripts_clone.actual_sha256(), SCRIPTS_SHA256);
        assert!(
            !scripts_clone
                .package()
                .stored_member("config.bin")
                .unwrap()
                .is_empty()
        );
    }
}
