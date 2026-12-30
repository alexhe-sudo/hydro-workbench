//! Layered HydroGraph IR (Phase 0D2) — Zero-I/O domain contract for multi-source
//! engineering network cleaning, coordinate transformation, topology diagnostics,
//! semi-automatic repair, object remapping, and deterministic EPANET/SWMM export.

pub mod crs;
pub mod diagnostics;
pub mod epanet_export;
pub mod export;
pub mod identity;
pub mod lineage;
pub mod raw;
pub mod repair;
pub mod semantic;
pub mod source;
pub mod spatial;
pub mod swmm_export;
pub mod topology;

pub use crs::*;
pub use diagnostics::*;
pub use export::*;
pub use identity::*;
pub use lineage::*;
pub use raw::*;
pub use repair::*;
pub use semantic::*;
pub use source::*;
pub use spatial::*;
pub use topology::*;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const HYDROGRAPH_SCHEMA_VERSION: u32 = 1;

/// Versioned immutable snapshot header binding all four HydroGraph IR layers via deterministic BLAKE3 hashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HydroGraphSnapshot {
    pub schema_version: u32,
    pub snapshot_id: SnapshotId,
    pub parent_snapshot_id: Option<SnapshotId>,
    pub source_set_hash: String,
    pub mapping_hash: String,
    pub crs_hash: String,
    pub graph_hash: String,
    pub revision: u64,
}

impl HydroGraphSnapshot {
    /// Deterministically computes all component hashes and derives a stable [`SnapshotId`].
    pub fn from_layers(
        parent_snapshot_id: Option<SnapshotId>,
        sources: &[SourceSnapshotMeta],
        mapping: &ImportMappingConfig,
        crs: &CrsDefinition,
        graph: &TopologyGraph,
        revision: u64,
    ) -> crate::Result<Self> {
        let mut sorted_sources = sources.to_vec();
        sorted_sources.sort_by(|a, b| {
            a.source_id
                .cmp(&b.source_id)
                .then(a.content_blake3.cmp(&b.content_blake3))
        });
        let source_set_hash = canonical_json_hash(&sorted_sources)?;
        let mapping_hash = canonical_json_hash(mapping)?;
        let crs_hash = canonical_json_hash(crs)?;
        let graph_hash = canonical_json_hash(graph)?;

        let mut hasher = blake3::Hasher::new();
        hasher.update(b"hydrograph-snapshot-v1\0");
        hasher.update(&HYDROGRAPH_SCHEMA_VERSION.to_le_bytes());
        hasher.update(source_set_hash.as_bytes());
        hasher.update(mapping_hash.as_bytes());
        hasher.update(crs_hash.as_bytes());
        hasher.update(graph_hash.as_bytes());
        hasher.update(&revision.to_le_bytes());
        if let Some(parent) = &parent_snapshot_id {
            hasher.update(parent.as_str().as_bytes());
        }
        let hex = hasher.finalize().to_hex();
        let snapshot_id = SnapshotId::new(format!("hgs-{}", &hex[..16]));

        Ok(Self {
            schema_version: HYDROGRAPH_SCHEMA_VERSION,
            snapshot_id,
            parent_snapshot_id,
            source_set_hash,
            mapping_hash,
            crs_hash,
            graph_hash,
            revision,
        })
    }
}
