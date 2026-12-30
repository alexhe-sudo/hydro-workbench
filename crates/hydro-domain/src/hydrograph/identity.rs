//! Stable object identity primitives for HydroGraph IR.
//!
//! Strictly separates three identity namespaces:
//! - [`SourceEntityId`]: points to one raw entity/record in one frozen source version.
//! - [`ObjectUid`]: persistent engineering object identity inside a project (never derived solely from engine ID).
//! - [`EngineElementId`]: EPANET / SWMM exported element identifier.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! id_newtype {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(
            Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            #[must_use]
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id_newtype!(
    SourceEntityId,
    "Raw entity identifier within one frozen source snapshot."
);
id_newtype!(
    ObjectUid,
    "Persistent engineering object UID independent of engine element ID."
);
id_newtype!(
    EngineElementId,
    "Exported EPANET/SWMM element identifier (case-insensitive in solvers)."
);
id_newtype!(SnapshotId, "Immutable HydroGraph IR snapshot identifier.");
id_newtype!(IssueId, "Deterministic diagnostic issue identifier.");
id_newtype!(RemapId, "Object remapping record identifier.");

/// Derives a deterministic [`ObjectUid`] from immutable provenance + object role + structural seed.
///
/// Explicitly requires `source_fingerprint` and `structural_seed` (e.g. source locator + geometry
/// digest) so renaming or reusing an engine ID can NEVER silently collide with an unrelated object.
#[must_use]
pub fn derive_object_uid(
    kind_tag: &str,
    source_fingerprint: &str,
    structural_seed: &str,
    salt: &str,
) -> ObjectUid {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"hydrograph-uid-v1\0");
    hasher.update(kind_tag.as_bytes());
    hasher.update(b"\0");
    hasher.update(source_fingerprint.as_bytes());
    hasher.update(b"\0");
    hasher.update(structural_seed.as_bytes());
    hasher.update(b"\0");
    hasher.update(salt.as_bytes());
    let hex = hasher.finalize().to_hex();
    ObjectUid(format!("uid-{kind_tag}-{}", &hex[..16]))
}

/// Computes a deterministic BLAKE3 hex digest with `blake3:` prefix over canonical JSON.
pub fn canonical_json_hash<T: Serialize>(value: &T) -> crate::Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|e| format!("canonical json error: {e}"))?;
    Ok(format!("blake3:{}", blake3::hash(&bytes).to_hex()))
}
