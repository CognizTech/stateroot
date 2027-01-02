//! Durable continuity-service ownership and explicit run/stop intent.
//!
//! This record is control evidence only. It never authorizes signalling a
//! PID or executing a recorded path. Registration and heartbeat version
//! markers remain a positive Cloud fallback, but they are not sufficient
//! proof once a legacy writer has overwritten both.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{service_heartbeat_path, service_registration_path};
use crate::safe_io;

pub const SERVICE_OWNER_FILE: &str = "continuity-service.owner.json";
pub const SERVICE_OWNER_LOCK_FILE: &str = "continuity-service.owner.lock";
pub const SCHEMA_CONTINUITY_OWNER_V1: &str = "stateroot.continuity-owner.v1";

pub const OWNER_STANDALONE: &str = "standalone";
pub const OWNER_CLOUD: &str = "cloud";
pub const OWNER_UNKNOWN: &str = "unknown";
pub const DESIRED_RUNNING: &str = "running";
pub const DESIRED_STOPPED: &str = "stopped";

#[cfg(test)]
const REGISTRATION_SCHEMA: &str = "stateroot.continuity-registration.v1";

/// Independent durable ownership + explicit run/stop intent for one profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContinuityOwnerRecord {
    pub schema_version: String,
    pub owner: String,
    pub desired_state: String,
    pub config_home: String,
    #[serde(default)]
    pub exe: String,
}

/// Honest readout used by `service status` and automatic guards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceOwnershipAssessment {
    pub owner: String,
    pub desired_state: Option<String>,
    pub status: String,
    pub source: String,
    pub recovery: String,
    pub cloud: bool,
    pub automatic_blocked: bool,
    pub desired_stopped: bool,
    pub marker_cloud: bool,
    pub durable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnerRead {
    Missing,
    Valid(ContinuityOwnerRecord),
    Invalid(String),
    WrongProfile,
}

pub fn service_owner_path(config_dir: &Path) -> PathBuf {
    config_dir.join(SERVICE_OWNER_FILE)
}

pub fn service_owner_lock_path(config_dir: &Path) -> PathBuf {
    config_dir.join(SERVICE_OWNER_LOCK_FILE)
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn profile_bound(recorded: &str, config_dir: &Path) -> bool {
    !recorded.is_empty() && paths_equal(Path::new(recorded), config_dir)
}

fn valid_owner(value: &str) -> bool {
    matches!(value, OWNER_STANDALONE | OWNER_CLOUD | OWNER_UNKNOWN)
}

fn valid_desired_state(value: &str) -> bool {
    matches!(value, DESIRED_RUNNING | DESIRED_STOPPED)
}

fn read_owner(config_dir: &Path) -> OwnerRead {
    let path = service_owner_path(config_dir);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() || meta.len() > 65536 => {
            return OwnerRead::Invalid("invalid service owner file".into())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return OwnerRead::Missing,
        Err(err) => return OwnerRead::Invalid(format!("owner record unavailable: {err}")),
        _ => {}
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return OwnerRead::Missing,
        Err(err) => return OwnerRead::Invalid(format!("owner record unreadable: {err}")),
    };
    let record: ContinuityOwnerRecord = match serde_json::from_slice(&bytes) {
        Ok(record) => record,
        Err(err) => return OwnerRead::Invalid(format!("owner record malformed: {err}")),
    };
    if record.schema_version != SCHEMA_CONTINUITY_OWNER_V1 {
        return OwnerRead::Invalid(format!(
            "owner schema {} is not {SCHEMA_CONTINUITY_OWNER_V1}",
            record.schema_version
        ));
    }
    if !valid_owner(&record.owner) {
        return OwnerRead::Invalid(format!("owner value {} is not recognized", record.owner));
    }
    if !valid_desired_state(&record.desired_state) {
        return OwnerRead::Invalid(format!(
            "desired_state {} is not recognized",
            record.desired_state
        ));
    }
    if !profile_bound(&record.config_home, config_dir) {
        return OwnerRead::WrongProfile;
    }
    OwnerRead::Valid(record)
}

pub fn read_continuity_owner(config_dir: &Path) -> Option<ContinuityOwnerRecord> {
    match read_owner(config_dir) {
        OwnerRead::Valid(record) => Some(record),
        _ => None,
    }
}

pub fn durable_cloud_owner(config_dir: &Path) -> bool {
    matches!(read_owner(config_dir), OwnerRead::Valid(record) if record.owner == OWNER_CLOUD)
}

fn cloud_recovery(displaced: bool) -> String {
    if displaced {
        "Durable Cloud ownership is displaced: registration/heartbeat no longer carry +cloud. Recover with the Cloud distribution, or migrate explicitly with `stateroot service install`.".into()
    } else {
        "Cloud-owned continuity service. Recover with the Cloud distribution, or run `stateroot service install` explicitly to migrate.".into()
    }
}

fn unknown_recovery(detail: &str) -> String {
    format!(
        "{detail} Ownership is unknown. PATH, process liveness, a stopped connector, and an unsuffixed version are not proof. Restore using the owner distribution; do not auto-repair."
    )
}

/// A registration and a heartbeat both describe observations. Even if the
/// two agree with this binary, an older writer could have displaced the
/// selected owner. Only the independent selection survives that incident.
pub fn assess_service_ownership(config_dir: &Path) -> ServiceOwnershipAssessment {
    let marker = super::cloud_marker_owned(config_dir);
    let evidence = read_owner(config_dir);
    let record = match &evidence {
        OwnerRead::Valid(record) => Some(record),
        _ => None,
    };
    let has_observations = || {
        [
            service_registration_path(config_dir),
            service_heartbeat_path(config_dir),
        ]
        .iter()
        .any(|path| path.try_exists().unwrap_or(true))
    };
    let (owner, status, source, recovery) = match &evidence {
        OwnerRead::Valid(record) if record.owner == OWNER_CLOUD => {
            let displaced = !marker && has_observations();
            (
                OWNER_CLOUD,
                if displaced { "displaced" } else { "confirmed" },
                "durable-owner-record",
                cloud_recovery(displaced),
            )
        }
        OwnerRead::WrongProfile => (
            OWNER_UNKNOWN,
            "unknown",
            "wrong-profile",
            unknown_recovery("Owner record belongs to another profile."),
        ),
        OwnerRead::Invalid(reason) => (
            OWNER_UNKNOWN,
            "unknown",
            "invalid-owner-record",
            unknown_recovery(reason),
        ),
        OwnerRead::Valid(record) if record.owner == OWNER_STANDALONE && marker => (
            OWNER_STANDALONE,
            "displaced",
            "durable-owner-record",
            "The selected standalone service conflicts with a Cloud registration or heartbeat. Check which distribution should manage this profile before migrating.".into(),
        ),
        _ if marker => (
            OWNER_CLOUD,
            "confirmed",
            "cloud-marker-fallback",
            cloud_recovery(false),
        ),
        OwnerRead::Valid(record) if record.owner == OWNER_STANDALONE => (
            OWNER_STANDALONE,
            "confirmed",
            "durable-owner-record",
            String::new(),
        ),
        OwnerRead::Valid(_) => (
            OWNER_UNKNOWN,
            "unknown",
            "durable-owner-record",
            unknown_recovery("The profile has no confirmed service owner."),
        ),
        OwnerRead::Missing if !has_observations() => {
            (OWNER_UNKNOWN, "unrecorded", "none", String::new())
        }
        OwnerRead::Missing => (
            OWNER_UNKNOWN,
            "unknown",
            "missing-evidence",
            unknown_recovery(
                "The service records do not establish who selected this installation.",
            ),
        ),
    };
    let desired_state = record.map(|record| record.desired_state.clone());
    ServiceOwnershipAssessment {
        owner: owner.into(),
        status: status.into(),
        source: source.into(),
        desired_stopped: desired_state.as_deref() == Some(DESIRED_STOPPED),
        desired_state,
        recovery,
        cloud: marker || owner == OWNER_CLOUD,
        automatic_blocked: marker || (owner != OWNER_STANDALONE && status != "unrecorded"),
        marker_cloud: marker,
        durable: record.is_some(),
    }
}

pub fn write_continuity_owner(
    config_dir: &Path,
    record: &ContinuityOwnerRecord,
) -> std::io::Result<()> {
    if record.schema_version != SCHEMA_CONTINUITY_OWNER_V1
        || !valid_owner(&record.owner)
        || !valid_desired_state(&record.desired_state)
        || !profile_bound(&record.config_home, config_dir)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to persist an unbound or invalid continuity owner record",
        ));
    }
    let value = serde_json::to_value(record)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    safe_io::atomic_replace_json(&service_owner_path(config_dir), &value)
}

pub fn remove_continuity_owner(config_dir: &Path) {
    let _ = std::fs::remove_file(service_owner_path(config_dir));
}

pub fn new_owner_record(
    config_dir: &Path,
    owner: &str,
    desired_state: &str,
    exe: &Path,
) -> ContinuityOwnerRecord {
    ContinuityOwnerRecord {
        schema_version: SCHEMA_CONTINUITY_OWNER_V1.into(),
        owner: owner.into(),
        desired_state: desired_state.into(),
        config_home: config_dir.display().to_string(),
        exe: exe.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_store::now_rfc3339;

    fn write_json(path: &Path, value: serde_json::Value) {
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    fn write_overwritten_markers(home: &Path, exe: &str) {
        write_json(
            &service_registration_path(home),
            serde_json::json!({
                "schema_version": REGISTRATION_SCHEMA,
                "kind": "detached",
                "installed_at": now_rfc3339(),
                "exe": exe,
                "config_home": home.display().to_string(),
                "build_version": "0.3.0-dev.366",
            }),
        );
        write_json(
            &service_heartbeat_path(home),
            serde_json::json!({
                "schema_version": "stateroot.continuity-heartbeat.v1",
                "pid": 0,
                "beat_at": "2020-01-01T00:00:00Z",
                "version": "0.3.0-dev.366",
                "exe": exe,
                "config_home": home.display().to_string(),
            }),
        );
    }

    #[test]
    fn durable_cloud_owner_survives_overwritten_registration_and_heartbeat() {
        let home = tempfile::tempdir().unwrap();
        write_overwritten_markers(home.path(), "/cloud/bin/stateroot");
        assert!(!super::super::service_cloud_owned(home.path()));

        let record = new_owner_record(
            home.path(),
            OWNER_CLOUD,
            DESIRED_RUNNING,
            Path::new("/cloud/bin/stateroot"),
        );
        write_continuity_owner(home.path(), &record).unwrap();

        assert!(super::super::service_cloud_owned(home.path()));
        let assessment = assess_service_ownership(home.path());
        assert_eq!(assessment.owner, OWNER_CLOUD);
        assert_eq!(assessment.status, "displaced");
        assert!(assessment.automatic_blocked);
        assert!(assessment.recovery.contains("Cloud distribution"));
        assert!(
            std::fs::read_to_string(service_registration_path(home.path()))
                .unwrap()
                .contains("0.3.0-dev.366")
        );
    }

    #[test]
    fn missing_or_wrong_profile_owner_record_stays_unknown() {
        let home = tempfile::tempdir().unwrap();
        write_overwritten_markers(home.path(), "/legacy/stateroot");
        let missing = assess_service_ownership(home.path());
        assert_eq!(missing.status, "unknown");
        assert!(missing.automatic_blocked);
        assert!(!super::super::service_cloud_owned(home.path()));

        let record = ContinuityOwnerRecord {
            schema_version: SCHEMA_CONTINUITY_OWNER_V1.into(),
            owner: OWNER_CLOUD.into(),
            desired_state: DESIRED_RUNNING.into(),
            config_home: "/other/profile".into(),
            exe: "/cloud/bin/stateroot".into(),
        };
        std::fs::write(
            service_owner_path(home.path()),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let wrong = assess_service_ownership(home.path());
        assert_eq!(wrong.status, "unknown");
        assert_eq!(wrong.source, "wrong-profile");
        assert!(wrong.automatic_blocked);
        assert!(!durable_cloud_owner(home.path()));
    }

    #[test]
    fn cloud_marker_remains_positive_fallback_and_empty_profile_is_unrecorded() {
        let home = tempfile::tempdir().unwrap();
        let empty = assess_service_ownership(home.path());
        assert_eq!(empty.status, "unrecorded");
        assert!(!empty.automatic_blocked);

        write_json(
            &service_registration_path(home.path()),
            serde_json::json!({
                "schema_version": REGISTRATION_SCHEMA,
                "kind": "detached",
                "installed_at": now_rfc3339(),
                "exe": "/cloud/bin/stateroot",
                "config_home": home.path().display().to_string(),
                "build_version": "0.1.10-dev.25+cloud",
            }),
        );
        let marked = assess_service_ownership(home.path());
        assert!(marked.cloud);
        assert!(marked.automatic_blocked);
        assert_eq!(marked.source, "cloud-marker-fallback");
        let request = new_owner_record(
            home.path(),
            OWNER_STANDALONE,
            DESIRED_STOPPED,
            Path::new("/bin/standalone"),
        );
        write_continuity_owner(home.path(), &request).unwrap();
        let displaced = assess_service_ownership(home.path());
        assert_eq!(displaced.owner, OWNER_STANDALONE);
        assert_eq!(displaced.status, "displaced");
        assert!(displaced.automatic_blocked && displaced.desired_stopped);
    }
}
