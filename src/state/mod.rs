use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::logging::utc_timestamp_compact;
use crate::net::integrity::hash_bytes;
use crate::spec::loader::ResolvedSpecGraph;
use crate::spec::schema::HashAlgorithm;

pub const STATE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    InProgress,
    AwaitingReboot,
    Completed,
    Failed,
}

impl RunStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::AwaitingReboot => "awaiting_reboot",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeState {
    pub schema_version: u32,
    pub spec_ref: String,
    pub spec_digest: String,
    pub started_at: String,
    pub updated_at: String,
    pub status: RunStatus,
    #[serde(default)]
    pub completed_phases: Vec<String>,
    #[serde(default)]
    pub flags: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_reboot_after: Option<String>,
}

impl UpgradeState {
    #[must_use]
    pub fn new(spec_ref: impl Into<String>, spec_digest: impl Into<String>) -> Self {
        let now = utc_timestamp_compact();
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            spec_ref: spec_ref.into(),
            spec_digest: spec_digest.into(),
            started_at: now.clone(),
            updated_at: now,
            status: RunStatus::InProgress,
            completed_phases: Vec::new(),
            flags: BTreeSet::new(),
            pending_reboot_after: None,
        }
    }

    #[must_use]
    pub fn is_phase_completed(&self, phase_id: &str) -> bool {
        self.completed_phases.iter().any(|p| p == phase_id)
    }

    pub fn mark_phase_completed(&mut self, phase_id: impl Into<String>) {
        let id = phase_id.into();
        if !self.is_phase_completed(&id) {
            self.completed_phases.push(id);
        }
        self.updated_at = utc_timestamp_compact();
    }

    pub fn set_flag(&mut self, flag: impl Into<String>) {
        self.flags.insert(flag.into());
        self.updated_at = utc_timestamp_compact();
    }

    #[must_use]
    pub fn has_flag(&self, flag: &str) -> bool {
        self.flags.contains(flag)
    }

    pub fn mark_awaiting_reboot(&mut self, phase_id: impl Into<String>) {
        self.status = RunStatus::AwaitingReboot;
        self.pending_reboot_after = Some(phase_id.into());
        self.updated_at = utc_timestamp_compact();
    }

    pub fn mark_completed(&mut self) {
        self.status = RunStatus::Completed;
        self.pending_reboot_after = None;
        self.updated_at = utc_timestamp_compact();
    }

    pub fn mark_failed(&mut self) {
        self.status = RunStatus::Failed;
        self.updated_at = utc_timestamp_compact();
    }
}

#[must_use]
pub fn default_state_path(root: &Path) -> PathBuf {
    root.join("var/lib/archupgrade/state.json")
}

pub fn compute_graph_digest(graph: &ResolvedSpecGraph) -> Result<String, AppError> {
    let raw_specs: Vec<_> = graph.specs.iter().map(|s| (&s.id, &s.raw)).collect();
    let json = serde_json::to_vec(&raw_specs)
        .map_err(|err| AppError::SpecValidation(format!("failed hashing resolved spec: {err}")))?;
    Ok(hash_bytes(&json, HashAlgorithm::Sha256))
}

#[derive(Debug, Clone)]
pub struct StateStore {
    path: PathBuf,
}

impl StateStore {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn for_root(root: &Path) -> Self {
        Self::new(default_state_path(root))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Option<UpgradeState>, AppError> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(content) => content,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(AppError::io(&self.path, err)),
        };

        let state: UpgradeState = serde_json::from_str(&text).map_err(|err| {
            AppError::Preflight(format!(
                "corrupt upgrade state file '{}': {err} (pass --fresh to reset)",
                self.path.display()
            ))
        })?;

        if state.schema_version != STATE_SCHEMA_VERSION {
            return Err(AppError::Preflight(format!(
                "unsupported state schema version {} in '{}' (pass --fresh to reset)",
                state.schema_version,
                self.path.display()
            )));
        }

        Ok(Some(state))
    }

    pub fn save_atomic(&self, state: &UpgradeState) -> Result<(), AppError> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|err| AppError::io(parent, err))?;
            }
        }

        let payload = serde_json::to_vec_pretty(state)
            .map_err(|err| AppError::Preflight(format!("failed serializing state: {err}")))?;

        let tmp_path = temp_state_path(&self.path);
        let mut file: File = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|err| AppError::io(&tmp_path, err))?;

        file.write_all(&payload).map_err(|err| AppError::io(&tmp_path, err))?;
        file.write_all(b"\n").map_err(|err| AppError::io(&tmp_path, err))?;
        file.sync_all().map_err(|err| AppError::io(&tmp_path, err))?;
        drop(file);

        std::fs::rename(&tmp_path, &self.path).map_err(|err| AppError::io(&self.path, err))?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), AppError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(AppError::io(&self.path, err)),
        }
    }

    pub fn prepare_run(
        &self,
        spec_ref: &str,
        spec_digest: &str,
        fresh: bool,
        resume_explicit: bool,
    ) -> Result<UpgradeState, AppError> {
        if fresh {
            self.clear()?;
            return Ok(UpgradeState::new(spec_ref, spec_digest));
        }

        let Some(mut existing) = self.load()? else {
            return Ok(UpgradeState::new(spec_ref, spec_digest));
        };

        let resumable = matches!(
            existing.status,
            RunStatus::InProgress | RunStatus::AwaitingReboot | RunStatus::Failed
        );

        if !resumable {
            if resume_explicit {
                return Err(AppError::Preflight(
                    "no interrupted upgrade run to resume (last run completed)".to_owned(),
                ));
            }
            return Ok(UpgradeState::new(spec_ref, spec_digest));
        }

        if existing.spec_digest != spec_digest {
            return Err(AppError::Preflight(format!(
                "existing unfinished run in '{}' used a different specification digest; pass --fresh to start over",
                self.path.display()
            )));
        }

        existing.status = RunStatus::InProgress;
        existing.pending_reboot_after = None;
        existing.updated_at = utc_timestamp_compact();
        Ok(existing)
    }
}

#[must_use]
pub fn format_status_human(state: Option<&UpgradeState>, state_path: &Path) -> String {
    let Some(state) = state else {
        return format!("Status: idle (no upgrade state recorded at {})\n", state_path.display());
    };

    let mut out = String::new();
    out.push_str(&format!("Status: {}\n", state.status.as_str()));
    out.push_str(&format!("Spec: {}\n", state.spec_ref));
    out.push_str(&format!("Digest: {}\n", state.spec_digest));
    out.push_str(&format!("Started: {}\n", state.started_at));
    out.push_str(&format!("Updated: {}\n", state.updated_at));
    if state.completed_phases.is_empty() {
        out.push_str("Completed phases (0): none\n");
    } else {
        out.push_str(&format!(
            "Completed phases ({}): {}\n",
            state.completed_phases.len(),
            state.completed_phases.join(", ")
        ));
    }
    if state.flags.is_empty() {
        out.push_str("Flags (0): none\n");
    } else {
        let flags: Vec<&str> = state.flags.iter().map(String::as_str).collect();
        out.push_str(&format!("Flags ({}): {}\n", flags.len(), flags.join(", ")));
    }
    if let Some(phase) = &state.pending_reboot_after {
        out.push_str(&format!("Pending reboot after: {phase}\n"));
    }
    out
}

pub fn format_status_json(state: Option<&UpgradeState>) -> Result<String, AppError> {
    match state {
        Some(state) => serde_json::to_string_pretty(state)
            .map_err(|err| AppError::Preflight(format!("failed serializing status: {err}"))),
        None => Ok("{\n  \"status\": \"idle\"\n}".to_owned()),
    }
}

fn temp_state_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".tmp.{}", std::process::id()));
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::error::EXIT_PREFLIGHT;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("archupgrade-state-{label}-{}-{id}", std::process::id());
            if let Some(home) = std::env::var_os("HOME") {
                let dir = PathBuf::from(home).join("tmp").join(&name);
                if std::fs::create_dir_all(&dir).is_ok() {
                    return Self(dir);
                }
            }
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp").join(&name);
            std::fs::create_dir_all(&dir).expect("create fallback dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn saves_loads_resumes_and_preserves_flags_across_reboot() {
        let dir = TempDir::new("resume");
        let store = StateStore::for_root(&dir.0);
        assert!(store.load().expect("missing state returns None").is_none());

        let mut state = store
            .prepare_run("arch.yml", "digest-1", false, false)
            .expect("initial state");
        state.set_flag("reinstall_fatx");
        state.mark_phase_completed("main::prep");
        state.mark_awaiting_reboot("main::prep");
        store.save_atomic(&state).expect("atomic save succeeds");

        let resumed = store
            .prepare_run("arch.yml", "digest-1", false, true)
            .expect("resume matches digest");
        assert_eq!(resumed.status, RunStatus::InProgress);
        assert!(resumed.is_phase_completed("main::prep"));
        assert!(resumed.has_flag("reinstall_fatx"));
        assert!(resumed.pending_reboot_after.is_none());
    }

    #[test]
    fn rejects_digest_mismatch_unless_fresh_is_passed() {
        let dir = TempDir::new("mismatch");
        let store = StateStore::for_root(&dir.0);

        let mut state = UpgradeState::new("arch.yml", "old-digest");
        state.mark_phase_completed("main::p1");
        store.save_atomic(&state).expect("save succeeds");

        let err = store
            .prepare_run("arch.yml", "new-digest", false, false)
            .expect_err("digest mismatch must fail");
        assert_eq!(err.exit_code(), EXIT_PREFLIGHT);

        let fresh = store
            .prepare_run("arch.yml", "new-digest", true, false)
            .expect("fresh resets state");
        assert!(fresh.completed_phases.is_empty());
        assert_eq!(fresh.spec_digest, "new-digest");
    }
}
