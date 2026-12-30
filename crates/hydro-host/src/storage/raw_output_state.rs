//! Derived raw-output snapshot for a scenario tree's latest run.
//!
//! The snapshot is computed from the store's actual workspace root and the
//! run's manifest/cleanup metadata; it is never persisted to SQLite or to the
//! run manifest.

use super::{RunRecord, WorkspaceStore};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

const RAW_OUTPUT_FILES: [&str; 2] = ["model.out", "model.rpt"];

/// Serialized summary of a latest run's raw output availability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawOutputSnapshot {
    /// One of `pruned`, `retained`, `missing`, `not_retained`, `unknown`.
    pub raw_output_state: String,
    /// Manifest `raw_output_preserved` value, or `null` when unavailable.
    #[serde(default)]
    pub raw_output_at_generation: Option<bool>,
}

/// Reads only the generation-time raw-output flag from the stored manifest.
pub(crate) fn raw_output_at_generation(run: &RunRecord) -> Option<bool> {
    let text = run.manifest_json.as_deref()?;
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    value.get("raw_output_preserved")?.as_bool()
}

/// Computes the raw-output snapshot for `run` against `store`'s real root.
pub fn snapshot_for_run(store: &WorkspaceStore, run: &RunRecord) -> RawOutputSnapshot {
    let at_generation = raw_output_at_generation(run);

    // A recorded cleanup timestamp wins over both the manifest and the disk:
    // the manifest keeps `raw_output_preserved=true` even after pruning.
    if run.raw_output_pruned_at.is_some() {
        return snapshot("pruned", at_generation);
    }

    let Some(at_generation) = at_generation else {
        return snapshot("unknown", None);
    };
    if !at_generation {
        return snapshot("not_retained", Some(false));
    }

    let state = match probe_current_raw_output(store, run.artifact_dir.as_deref()) {
        Probe::Retained => "retained",
        Probe::Missing => "missing",
        Probe::Unknown => "unknown",
    };
    snapshot(state, Some(true))
}

fn snapshot(state: &str, at_generation: Option<bool>) -> RawOutputSnapshot {
    RawOutputSnapshot {
        raw_output_state: state.to_owned(),
        raw_output_at_generation: at_generation,
    }
}

enum Probe {
    Retained,
    Missing,
    Unknown,
}

fn probe_current_raw_output(store: &WorkspaceStore, stored: Option<&str>) -> Probe {
    let Some(stored) = stored else {
        return Probe::Unknown;
    };
    let raw = Path::new(stored);
    if super::validate_safe_path(raw).is_err() {
        return Probe::Unknown;
    }
    let Ok(resolved) = store.resolve_workspace_path(stored) else {
        return Probe::Unknown;
    };
    let runs_dir = store.runs_dir();
    if resolved == runs_dir || !resolved.starts_with(runs_dir) {
        return Probe::Unknown;
    }

    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        store.root().join(raw)
    };
    if has_link_component(store.root(), &candidate) {
        return Probe::Unknown;
    }

    let dir_meta = match fs::symlink_metadata(&candidate) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Probe::Missing,
        Err(_) => return Probe::Unknown,
    };
    if is_link_like(&dir_meta) || !dir_meta.file_type().is_dir() {
        return Probe::Unknown;
    }

    for name in RAW_OUTPUT_FILES {
        let path = resolved.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !is_link_like(&metadata) && metadata.file_type().is_file() => {}
            Ok(_) => return Probe::Unknown,
            Err(error) if error.kind() == ErrorKind::NotFound => return Probe::Missing,
            Err(_) => return Probe::Unknown,
        }
    }
    Probe::Retained
}

fn has_link_component(root: &Path, candidate: &Path) -> bool {
    let mut probes: Vec<PathBuf> = vec![candidate.to_path_buf()];
    if let Ok(relative) = candidate.strip_prefix(root) {
        let mut prefix = root.to_path_buf();
        for component in relative.components() {
            prefix.push(component);
            probes.push(prefix.clone());
        }
    }
    probes.into_iter().any(|probe| {
        matches!(
            fs::symlink_metadata(&probe),
            Ok(metadata) if is_link_like(&metadata)
        )
    })
}

fn is_link_like(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}
