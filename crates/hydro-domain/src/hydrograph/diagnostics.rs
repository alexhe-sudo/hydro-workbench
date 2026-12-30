//! Diagnostic issue contracts for HydroGraph IR rule engine (Red / Yellow / Green).
//!
//! Strictly distinguishes cleaning rule checks from hydraulic solvability and national standard
//! engineering compliance (Green ONLY means cleaning rule passed, NEVER engineering compliance!).

use crate::hydrograph::identity::{IssueId, ObjectUid};
use crate::hydrograph::repair::RepairAction;
use crate::hydrograph::source::SourceRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    /// Blocking defect: must be resolved before formal export/commit.
    Red,
    /// Ambiguity, suspect parameter, or limited provenance: requires confirmation or acceptance note.
    Yellow,
    /// Cleaning check passed (NOT engineering compliance!).
    Green,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphIssue {
    pub issue_id: IssueId,
    pub rule_id: String,
    pub severity: IssueSeverity,
    #[serde(default)]
    pub object_uids: Vec<ObjectUid>,
    #[serde(default)]
    pub sources: Vec<SourceRef>,
    pub message: String,
    #[serde(default)]
    pub proposed_repairs: Vec<RepairAction>,
    pub blocking: bool,
    #[serde(default)]
    pub accepted_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiagnosticsCounts {
    pub red: u64,
    pub yellow: u64,
    pub green: u64,
    pub blocking: u64,
}

impl DiagnosticsCounts {
    #[must_use]
    pub fn from_issues(issues: &[GraphIssue]) -> Self {
        let mut c = Self::default();
        for i in issues {
            match i.severity {
                IssueSeverity::Red => c.red += 1,
                IssueSeverity::Yellow => c.yellow += 1,
                IssueSeverity::Green => c.green += 1,
            }
            if i.blocking {
                c.blocking += 1;
            }
        }
        c
    }
}
