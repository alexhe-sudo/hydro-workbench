//! Read-only standards knowledge pack with deterministic Chinese pre-tokenization.
//!
//! The pack only stores compliant metadata, summaries, clause locators and
//! source guidance. It never embeds full copyrighted standards. Missing or
//! corrupted packs degrade to `NotInstalled` / `Corrupted` and never block the
//! workspace, solver, evaluation or hard-constraint pipeline.

use hydro_domain::evaluation::{RuleBasis, RuleOutcome};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

/// Default workspace-relative knowledge pack filename.
pub const KNOWLEDGE_PACK_FILENAME: &str = "hydro-standards-v1.sqlite";
/// Schema version understood by this build.
pub const KNOWLEDGE_SCHEMA_VERSION: i64 = 1;
/// Same-version tokenizer/normalizer used by both index building and querying.
pub const TOKENIZER_VERSION: &str = "zh-pre-1";

/// Curated domain terms added on top of 2/3-gram windows so multi-character
/// terms are always indexed and queried with the same token.
const DOMAIN_TERMS: &[&str] = &[
    "充满度",
    "圆管",
    "最小设计流速",
    "自清流速",
    "最大设计流速",
    "事故供水",
    "事故工况",
    "有效供水保障率",
    "检查井",
    "溢流",
    "道路积水",
    "积水深度",
    "服务水压",
    "工作压力",
    "设计流速",
    "最小流速",
    "水质连续性",
    "连续性误差",
    "重力流",
    "污水管道",
    "给水管道",
    "排水管道",
    "表注",
    "强条",
    "强制性条文",
    "地方差异",
    "条文说明",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PackStatus {
    Ready,
    NotInstalled,
    Corrupted(String),
}

impl PackStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::NotInstalled => "NotInstalled",
            Self::Corrupted(_) => "Corrupted",
        }
    }
}

#[derive(Debug)]
pub enum KnowledgeError {
    NotInstalled,
    Corrupted(String),
    Validation(String),
    Io(io::Error),
    Sql(rusqlite::Error),
}

impl KnowledgeError {
    pub fn status(&self) -> PackStatus {
        match self {
            Self::NotInstalled => PackStatus::NotInstalled,
            Self::Corrupted(message) | Self::Validation(message) => {
                PackStatus::Corrupted(message.clone())
            }
            Self::Io(error) => PackStatus::Corrupted(error.to_string()),
            Self::Sql(error) => PackStatus::Corrupted(error.to_string()),
        }
    }
}

impl fmt::Display for KnowledgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => write!(f, "standards knowledge pack is not installed"),
            Self::Corrupted(message) => {
                write!(f, "standards knowledge pack is corrupted: {message}")
            }
            Self::Validation(message) => {
                write!(f, "standards knowledge pack content rejected: {message}")
            }
            Self::Io(error) => write!(f, "knowledge pack I/O error: {error}"),
            Self::Sql(error) => write!(f, "knowledge pack SQLite error: {error}"),
        }
    }
}

impl std::error::Error for KnowledgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sql(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for KnowledgeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for KnowledgeError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

/// Extended schema version understood by this build. Legacy schema v1 packs
/// remain readable; v2 packs add source registry, applicability, value and
/// clause-source sidecar tables covered by the content hash.
pub const KNOWLEDGE_SCHEMA_VERSION_V2: i64 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackManifest {
    pub schema_version: i64,
    pub pack_version: String,
    pub tokenizer_version: String,
    pub content_hash: String,
    pub license_notice: String,
    pub built_at: String,
}

/// One registered offline standard source. Formal citation requires explicit
/// authorization and verified evidence; quarantined sources are kept for audit
/// only and must never be linked to formally citable clauses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRegistryEntry {
    pub source_id: String,
    pub standard_code: String,
    pub edition: String,
    pub title: String,
    pub jurisdiction: String,
    pub authority: String,
    pub status: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub authorization_status: String,
    pub authorization_scope: String,
    pub evidence_status: String,
    pub evidence_hash: String,
    pub source_page: String,
    pub license_notice: String,
    pub notes: String,
}

impl SourceRegistryEntry {
    /// True only when the source carries explicit authorization scope and a
    /// verified evidence hash/locator.
    #[must_use]
    pub fn is_authorized_and_verified(&self) -> bool {
        self.authorization_status.eq_ignore_ascii_case("Authorized")
            && self.evidence_status.eq_ignore_ascii_case("Verified")
            && !self.authorization_scope.trim().is_empty()
            && !self.authority.trim().is_empty()
            && !self.evidence_hash.trim().is_empty()
            && !self.source_page.trim().is_empty()
    }

    #[must_use]
    pub fn is_synthetic_isolated(&self) -> bool {
        self.status == "Synthetic" || self.jurisdiction.eq_ignore_ascii_case("synthetic")
    }

    /// Formal sources may be Active, Superseded or PartiallySuperseded, but
    /// must still be authorized and evidence-backed.
    #[must_use]
    pub fn is_formally_citable(&self) -> bool {
        matches!(
            self.status.as_str(),
            "Active" | "Superseded" | "PartiallySuperseded"
        ) && !self.is_synthetic_isolated()
            && self.is_authorized_and_verified()
    }

    /// Formal citation additionally requires an independent manual review
    /// authorization entry binding source, license notice and fingerprint.
    #[must_use]
    pub fn is_formally_citable_with_review(
        &self,
        review: Option<&AuthorizationReviewList>,
    ) -> bool {
        self.is_formally_citable() && review.is_some_and(|list| list.authorizes(self))
    }

    #[must_use]
    pub fn is_quarantined(&self) -> bool {
        !self.is_formally_citable()
    }
}

/// One entry of the independent, manually reviewed authorization list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationReviewEntry {
    pub source_id: String,
    pub standard_code: String,
    pub edition: String,
    pub license: String,
    pub content_fingerprint: String,
}

/// Independent trusted manual review authorization list. Never derived from
/// registry self-claims; missing list or entry means formal use stays closed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationReviewList {
    #[serde(default)]
    pub authorization_version: String,
    #[serde(default)]
    pub entries: Vec<AuthorizationReviewEntry>,
}

impl AuthorizationReviewList {
    pub fn from_path(path: &Path) -> Result<Self, KnowledgeError> {
        let text = fs::read_to_string(path).map_err(|error| {
            KnowledgeError::Validation(format!("read authorization list: {error}"))
        })?;
        let list: Self = serde_json::from_str(&text).map_err(|error| {
            KnowledgeError::Validation(format!("parse authorization list: {error}"))
        })?;
        list.validate()?;
        Ok(list)
    }

    pub fn validate(&self) -> Result<(), KnowledgeError> {
        let mut errors = Vec::new();
        if self.authorization_version.trim().is_empty() {
            errors.push("authorization_version must not be empty".to_owned());
        }
        let mut seen = HashSet::new();
        for entry in &self.entries {
            let source_id = entry.source_id.trim();
            if source_id.is_empty() {
                errors.push("authorization entry requires source_id".to_owned());
            } else if !seen.insert(source_id) {
                errors.push(format!("duplicate authorization source_id {source_id}"));
            }
            for (label, value) in [
                ("standard_code", &entry.standard_code),
                ("edition", &entry.edition),
                ("license", &entry.license),
            ] {
                if value.trim().is_empty() {
                    errors.push(format!(
                        "authorization entry {source_id}: {label} must not be empty"
                    ));
                }
            }
            if !is_hex64(&entry.content_fingerprint) {
                errors.push(format!(
                    "authorization entry {source_id}: content_fingerprint must be 64 lowercase hex chars"
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(KnowledgeError::Validation(errors.join("; ")))
        }
    }

    #[must_use]
    pub fn authorizes(&self, source: &SourceRegistryEntry) -> bool {
        let source_id = source.source_id.trim();
        if source_id.is_empty() {
            return false;
        }
        self.entries.iter().any(|entry| {
            entry.source_id.trim() == source_id
                && entry.standard_code.trim() == source.standard_code.trim()
                && entry.edition.trim() == source.edition.trim()
                && !entry.license.trim().is_empty()
                && entry.license.trim() == source.license_notice.trim()
                && is_hex64(&entry.content_fingerprint)
                && entry.content_fingerprint == source.evidence_hash
        })
    }
}

/// Review-bound source fingerprint stored inside a v2 pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedSource {
    pub source_id: String,
    pub content_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClauseApplicability {
    pub clause_uid: String,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClauseValueRecord {
    pub clause_uid: String,
    pub value_key: String,
    pub value_text: String,
    pub unit: String,
    pub value_kind: String,
    pub source_page: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClauseSourceLink {
    pub clause_uid: String,
    pub source_id: String,
}

/// Optional scope filter used by [`StandardKnowledgePack::search_scoped`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandardsScopeFilter {
    #[serde(default)]
    pub jurisdiction: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub discipline: Option<String>,
    #[serde(default)]
    pub scenario_type: Option<String>,
    #[serde(default)]
    pub as_of_date: Option<String>,
    #[serde(default)]
    pub include_superseded: bool,
}

/// A clause is formally citable only when its verification/authorization
/// evidence is present. Pending or blank records stay out of formal search.
#[must_use]
pub fn is_formally_citable(clause: &StandardClauseRecord) -> bool {
    matches!(
        clause.verification_status.as_str(),
        "Verified" | "ProjectSpecific" | "EngineeringStrategy"
    ) && !clause.authorization_scope.trim().is_empty()
        && !clause.authority_source.trim().is_empty()
        && !clause.source_page.trim().is_empty()
}

/// Complete content for an extended (schema v2) standards pack.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtendedPackContent {
    #[serde(default)]
    pub clauses: Vec<StandardClauseRecord>,
    #[serde(default)]
    pub mappings: Vec<RuleClauseMapping>,
    #[serde(default)]
    pub sources: Vec<SourceRegistryEntry>,
    #[serde(default)]
    pub applicability: Vec<ClauseApplicability>,
    #[serde(default)]
    pub values: Vec<ClauseValueRecord>,
    #[serde(default)]
    pub clause_sources: Vec<ClauseSourceLink>,
    #[serde(default)]
    pub reviewed_sources: Vec<ReviewedSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtendedPackOptions {
    pub pack_version: String,
    pub license_notice: String,
    pub built_at: String,
    /// When true (default), formal clauses/sources missing authorization or
    /// verified evidence are rejected instead of being silently published.
    pub require_authorization: bool,
}

impl Default for ExtendedPackOptions {
    fn default() -> Self {
        Self {
            pack_version: "2.0.0".into(),
            license_notice:
                "仅包含合规元数据、摘要、条款定位与来源指引，不内嵌规范全文；仅供工程筛查与人工复核。"
                    .into(),
            built_at: "2026-01-01T00:00:00Z".into(),
            require_authorization: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandardClauseRecord {
    pub clause_uid: String,
    pub standard_code: String,
    pub edition: String,
    pub clause_no: String,
    pub title: String,
    pub summary: String,
    pub explanation_summary: String,
    pub table_note: String,
    pub jurisdiction: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub status: String,
    pub superseded_by: Option<String>,
    pub normative_mandatory: Option<bool>,
    pub source_category: String,
    pub verification_status: String,
    pub source_page: String,
    pub authorization_scope: String,
    pub authority_source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleClauseMapping {
    pub rule_id: String,
    pub clause_uid: String,
    pub mapping_status: String,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub enum StandardsSearchMode {
    #[default]
    ProjectContext,
    Current,
    Historical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StandardsSearchRequest {
    #[serde(default)]
    pub query_text: Option<String>,
    #[serde(default)]
    pub standard_code: Option<String>,
    #[serde(default)]
    pub clause_no: Option<String>,
    #[serde(default)]
    pub mandatory_only: bool,
    #[serde(default)]
    pub as_of_date: Option<String>,
    #[serde(default)]
    pub jurisdiction: Option<String>,
    #[serde(default)]
    pub mode: StandardsSearchMode,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

fn default_search_limit() -> usize {
    20
}

impl Default for StandardsSearchRequest {
    fn default() -> Self {
        Self {
            query_text: None,
            standard_code: None,
            clause_no: None,
            mandatory_only: false,
            as_of_date: None,
            jurisdiction: None,
            mode: StandardsSearchMode::ProjectContext,
            limit: default_search_limit(),
        }
    }
}

/// Resolution status for one historical run rule evidence lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceStatus {
    Verified,
    PendingReview,
    NoMatch,
    PackNotInstalled,
    PackCorrupted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRuleEvidence {
    pub project_id: String,
    pub run_id: String,
    pub rule_id: String,
    pub status: EvidenceStatus,
    /// Frozen at run time; never rewritten when the knowledge pack changes.
    pub frozen_outcome: Option<RuleOutcome>,
    pub frozen_basis: Option<RuleBasis>,
    pub matched_clauses: Vec<StandardClauseRecord>,
    pub version_diff_warning: Option<String>,
    pub untrusted_data: bool,
    pub message: Option<String>,
}

/// Search hit with all returned text marked as untrusted data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandardsSearchHit {
    #[serde(flatten)]
    pub clause: StandardClauseRecord,
    pub untrusted_data: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandardsSearchResponse {
    pub pack_status: PackStatus,
    pub pack_version: Option<String>,
    pub tokenizer_version: String,
    pub total: usize,
    pub results: Vec<StandardsSearchHit>,
    pub untrusted_data: bool,
    pub message: Option<String>,
}

/// Normalizes full-width/superscript symbols and joins spaced unit prefixes.
pub fn normalize_units(input: &str) -> String {
    let lowered: String = input
        .chars()
        .map(|ch| match ch {
            '³' => '3',
            '²' => '2',
            '／' => '/',
            '　' => ' ',
            _ => ch,
        })
        .collect::<String>()
        .to_lowercase();
    let chars: Vec<char> = lowered.chars().collect();
    let mut out = String::with_capacity(lowered.len());
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == 'd' && index + 1 < chars.len() && chars[index + 1] == 'n' {
            out.push('d');
            out.push('n');
            index += 2;
            while index < chars.len() && chars[index] == ' ' {
                index += 1;
            }
            continue;
        }
        if ch == ' ' {
            let previous = out.chars().last();
            let next = chars[index + 1..].iter().find(|c| **c != ' ');
            if previous == Some('/') || next == Some(&'/') {
                index += 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

fn is_ascii_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '-' | '_' | '%' | '+')
}

fn normalize_ascii_token(raw: &str) -> Option<String> {
    let lowered = raw.to_lowercase();
    if let Some(rest) = lowered.strip_prefix("dn") {
        let rest = rest.strip_suffix("mm").unwrap_or(rest);
        if !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()) {
            return Some(format!("dn{rest}"));
        }
    }
    let cleaned: String = lowered
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Deterministic same-version Chinese pre-tokenizer: domain terms, CJK 2/3-gram
/// sliding windows and normalized unit/symbol tokens.
pub fn tokenize_text(input: &str) -> Vec<String> {
    let normalized = normalize_units(input);
    let mut tokens = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |token: String| {
        if !token.is_empty() && seen.insert(token.clone()) {
            tokens.push(token);
        }
    };

    let chars: Vec<char> = normalized.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if is_cjk(ch) {
            let start = index;
            while index < chars.len() && is_cjk(chars[index]) {
                index += 1;
            }
            let run: Vec<char> = chars[start..index].to_vec();
            for &single in &run {
                push(single.to_string());
            }
            for window in run.windows(2) {
                push(window.iter().collect());
            }
            for window in run.windows(3) {
                push(window.iter().collect());
            }
        } else if is_ascii_token_char(ch) {
            let start = index;
            while index < chars.len() && is_ascii_token_char(chars[index]) {
                index += 1;
            }
            let raw: String = chars[start..index].iter().collect();
            if let Some(token) = normalize_ascii_token(&raw) {
                push(token);
            }
        } else {
            index += 1;
        }
    }

    for term in DOMAIN_TERMS {
        if normalized.contains(term) {
            push((*term).to_owned());
        }
    }
    tokens
}

fn fts_query_for(query: &str) -> Option<String> {
    let tokens = tokenize_text(query);
    if tokens.is_empty() {
        return None;
    }
    let terms: Vec<String> = tokens
        .iter()
        .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
        .collect();
    Some(terms.join(" AND "))
}

fn content_hash(clauses: &[StandardClauseRecord], mappings: &[RuleClauseMapping]) -> String {
    let mut clauses = clauses.to_vec();
    clauses.sort_by(|left, right| left.clause_uid.cmp(&right.clause_uid));
    let mut mappings = mappings.to_vec();
    mappings.sort_by(|left, right| {
        (left.rule_id.as_str(), left.clause_uid.as_str())
            .cmp(&(right.rule_id.as_str(), right.clause_uid.as_str()))
    });
    let bytes = serde_json::to_vec(&(clauses, mappings)).unwrap_or_default();
    blake3::hash(&bytes).to_hex().to_string()
}

const PACK_SCHEMA: &str = r#"
CREATE TABLE pack_manifest (
    schema_version INTEGER NOT NULL,
    pack_version TEXT NOT NULL,
    tokenizer_version TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    license_notice TEXT NOT NULL,
    built_at TEXT NOT NULL
);
CREATE TABLE standard_clauses (
    clause_uid TEXT PRIMARY KEY,
    standard_code TEXT NOT NULL,
    edition TEXT NOT NULL,
    clause_no TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    explanation_summary TEXT NOT NULL,
    table_note TEXT NOT NULL,
    jurisdiction TEXT NOT NULL,
    effective_from TEXT NOT NULL,
    effective_until TEXT NULL,
    status TEXT NOT NULL,
    superseded_by TEXT NULL,
    normative_mandatory INTEGER NULL,
    source_category TEXT NOT NULL,
    verification_status TEXT NOT NULL,
    source_page TEXT NOT NULL,
    authorization_scope TEXT NOT NULL,
    authority_source TEXT NOT NULL
);
CREATE INDEX idx_standard_clauses_code ON standard_clauses(standard_code, clause_no);
CREATE TABLE rule_clause_mappings (
    rule_id TEXT NOT NULL,
    clause_uid TEXT NOT NULL,
    mapping_status TEXT NOT NULL,
    note TEXT NOT NULL,
    PRIMARY KEY (rule_id, clause_uid)
);
CREATE VIRTUAL TABLE standard_clauses_fts USING fts5(
    clause_uid UNINDEXED,
    tokens,
    tokenize = 'unicode61'
);
"#;

const CLAUSE_COLUMNS: &str = "clause_uid, standard_code, edition, clause_no, title, summary, \
    explanation_summary, table_note, jurisdiction, effective_from, effective_until, status, \
    superseded_by, normative_mandatory, source_category, verification_status, source_page, \
    authorization_scope, authority_source";

fn clause_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StandardClauseRecord> {
    Ok(StandardClauseRecord {
        clause_uid: row.get(0)?,
        standard_code: row.get(1)?,
        edition: row.get(2)?,
        clause_no: row.get(3)?,
        title: row.get(4)?,
        summary: row.get(5)?,
        explanation_summary: row.get(6)?,
        table_note: row.get(7)?,
        jurisdiction: row.get(8)?,
        effective_from: row.get(9)?,
        effective_until: row.get(10)?,
        status: row.get(11)?,
        superseded_by: row.get(12)?,
        normative_mandatory: row.get::<_, Option<i64>>(13)?.map(|value| value != 0),
        source_category: row.get(14)?,
        verification_status: row.get(15)?,
        source_page: row.get(16)?,
        authorization_scope: row.get(17)?,
        authority_source: row.get(18)?,
    })
}

fn collect_clauses(
    rows: impl Iterator<Item = rusqlite::Result<StandardClauseRecord>>,
) -> Result<Vec<StandardClauseRecord>, KnowledgeError> {
    let mut clauses = Vec::new();
    for row in rows {
        clauses.push(row?);
    }
    Ok(clauses)
}

fn collect_mappings(
    rows: impl Iterator<Item = rusqlite::Result<RuleClauseMapping>>,
) -> Result<Vec<RuleClauseMapping>, KnowledgeError> {
    let mut mappings = Vec::new();
    for row in rows {
        mappings.push(row?);
    }
    Ok(mappings)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, KnowledgeError> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1;",
            params![name],
            |row| row.get(0),
        )
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    Ok(count > 0)
}

fn read_sources(conn: &Connection) -> Result<Vec<SourceRegistryEntry>, KnowledgeError> {
    let mut statement = conn
        .prepare(
            "SELECT source_id, standard_code, edition, title, jurisdiction, authority, status, \
             effective_from, effective_until, authorization_status, authorization_scope, \
             evidence_status, evidence_hash, source_page, license_notice, notes \
             FROM source_registry ORDER BY source_id;",
        )
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let rows = statement
        .query_map([], |row| {
            Ok(SourceRegistryEntry {
                source_id: row.get(0)?,
                standard_code: row.get(1)?,
                edition: row.get(2)?,
                title: row.get(3)?,
                jurisdiction: row.get(4)?,
                authority: row.get(5)?,
                status: row.get(6)?,
                effective_from: row.get(7)?,
                effective_until: row.get(8)?,
                authorization_status: row.get(9)?,
                authorization_scope: row.get(10)?,
                evidence_status: row.get(11)?,
                evidence_hash: row.get(12)?,
                source_page: row.get(13)?,
                license_notice: row.get(14)?,
                notes: row.get(15)?,
            })
        })
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
    }
    Ok(items)
}

fn read_applicability(conn: &Connection) -> Result<Vec<ClauseApplicability>, KnowledgeError> {
    let mut statement = conn
        .prepare(
            "SELECT clause_uid, key, value FROM clause_applicability \
             ORDER BY clause_uid, key, value;",
        )
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let rows = statement
        .query_map([], |row| {
            Ok(ClauseApplicability {
                clause_uid: row.get(0)?,
                key: row.get(1)?,
                value: row.get(2)?,
            })
        })
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
    }
    Ok(items)
}

fn read_values(conn: &Connection) -> Result<Vec<ClauseValueRecord>, KnowledgeError> {
    let mut statement = conn
        .prepare(
            "SELECT clause_uid, value_key, value_text, unit, value_kind, source_page, note \
             FROM clause_values ORDER BY clause_uid, value_key, value_text;",
        )
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let rows = statement
        .query_map([], |row| {
            Ok(ClauseValueRecord {
                clause_uid: row.get(0)?,
                value_key: row.get(1)?,
                value_text: row.get(2)?,
                unit: row.get(3)?,
                value_kind: row.get(4)?,
                source_page: row.get(5)?,
                note: row.get(6)?,
            })
        })
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
    }
    Ok(items)
}

fn read_clause_sources(conn: &Connection) -> Result<Vec<ClauseSourceLink>, KnowledgeError> {
    let mut statement = conn
        .prepare("SELECT clause_uid, source_id FROM clause_sources ORDER BY clause_uid, source_id;")
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let rows = statement
        .query_map([], |row| {
            Ok(ClauseSourceLink {
                clause_uid: row.get(0)?,
                source_id: row.get(1)?,
            })
        })
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
    }
    Ok(items)
}

fn read_reviewed_sources(conn: &Connection) -> Result<Vec<ReviewedSource>, KnowledgeError> {
    let mut statement = conn
        .prepare("SELECT source_id, content_fingerprint FROM reviewed_sources ORDER BY source_id;")
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let rows = statement
        .query_map([], |row| {
            Ok(ReviewedSource {
                source_id: row.get(0)?,
                content_fingerprint: row.get(1)?,
            })
        })
        .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
    let mut items = Vec::new();
    for row in rows {
        items.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
    }
    Ok(items)
}

fn derived_reviewed_sources(
    sources: &[SourceRegistryEntry],
    review: Option<&AuthorizationReviewList>,
) -> Vec<ReviewedSource> {
    let mut items: Vec<ReviewedSource> = sources
        .iter()
        .filter(|source| source.is_formally_citable_with_review(review))
        .map(|source| ReviewedSource {
            source_id: source.source_id.clone(),
            content_fingerprint: source.evidence_hash.clone(),
        })
        .collect();
    items.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    items
}

fn extended_content_hash(content: &ExtendedPackContent) -> String {
    let mut clauses = content.clauses.clone();
    clauses.sort_by(|left, right| left.clause_uid.cmp(&right.clause_uid));
    let mut mappings = content.mappings.clone();
    mappings.sort_by(|left, right| {
        (left.rule_id.as_str(), left.clause_uid.as_str())
            .cmp(&(right.rule_id.as_str(), right.clause_uid.as_str()))
    });
    let mut sources = content.sources.clone();
    sources.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    let mut applicability = content.applicability.clone();
    applicability.sort_by(|left, right| {
        (
            left.clause_uid.as_str(),
            left.key.as_str(),
            left.value.as_str(),
        )
            .cmp(&(
                right.clause_uid.as_str(),
                right.key.as_str(),
                right.value.as_str(),
            ))
    });
    let mut values = content.values.clone();
    values.sort_by(|left, right| {
        (
            left.clause_uid.as_str(),
            left.value_key.as_str(),
            left.value_text.as_str(),
        )
            .cmp(&(
                right.clause_uid.as_str(),
                right.value_key.as_str(),
                right.value_text.as_str(),
            ))
    });
    let mut links = content.clause_sources.clone();
    links.sort_by(|left, right| {
        (left.clause_uid.as_str(), left.source_id.as_str())
            .cmp(&(right.clause_uid.as_str(), right.source_id.as_str()))
    });
    let mut reviewed_sources = content.reviewed_sources.clone();
    reviewed_sources.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    let payload = (
        KNOWLEDGE_SCHEMA_VERSION_V2,
        clauses,
        mappings,
        sources,
        applicability,
        values,
        links,
        reviewed_sources,
    );
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    blake3::hash(&bytes).to_hex().to_string()
}

/// A validated read-only standards knowledge pack.
pub struct StandardKnowledgePack {
    conn: Connection,
    manifest: PackManifest,
    has_extended: bool,
}

impl StandardKnowledgePack {
    /// Opens the pack strictly read-only and validates schema, tokenizer and
    /// BLAKE3 content hash before exposing any data.
    pub fn open_read_only(path: &Path) -> Result<Self, KnowledgeError> {
        if !path.exists() {
            return Err(KnowledgeError::NotInstalled);
        }
        if !path.is_file() {
            return Err(KnowledgeError::Corrupted(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| {
            KnowledgeError::Corrupted(format!("cannot open {} read-only: {error}", path.display()))
        })?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, KnowledgeError> {
        let manifest = conn
            .query_row(
                "SELECT schema_version, pack_version, tokenizer_version, content_hash, \
                 license_notice, built_at FROM pack_manifest LIMIT 1;",
                [],
                |row| {
                    Ok(PackManifest {
                        schema_version: row.get(0)?,
                        pack_version: row.get(1)?,
                        tokenizer_version: row.get(2)?,
                        content_hash: row.get(3)?,
                        license_notice: row.get(4)?,
                        built_at: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(|error| KnowledgeError::Corrupted(format!("invalid manifest: {error}")))?
            .ok_or_else(|| KnowledgeError::Corrupted("pack_manifest is empty".into()))?;
        if manifest.schema_version != KNOWLEDGE_SCHEMA_VERSION
            && manifest.schema_version != KNOWLEDGE_SCHEMA_VERSION_V2
        {
            return Err(KnowledgeError::Corrupted(format!(
                "unsupported schema_version {}, expected {} or {}",
                manifest.schema_version, KNOWLEDGE_SCHEMA_VERSION, KNOWLEDGE_SCHEMA_VERSION_V2
            )));
        }
        if manifest.tokenizer_version != TOKENIZER_VERSION {
            return Err(KnowledgeError::Corrupted(format!(
                "tokenizer_version {} does not match {}",
                manifest.tokenizer_version, TOKENIZER_VERSION
            )));
        }
        if manifest.pack_version.trim().is_empty() {
            return Err(KnowledgeError::Corrupted(
                "pack_version must not be empty".into(),
            ));
        }
        let clauses = {
            let sql = format!("SELECT {CLAUSE_COLUMNS} FROM standard_clauses ORDER BY clause_uid;");
            let mut statement = conn
                .prepare(&sql)
                .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
            let rows = statement
                .query_map([], clause_from_row)
                .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
            collect_clauses(rows).map_err(|error| KnowledgeError::Corrupted(error.to_string()))?
        };
        let mappings = {
            let mut statement = conn
                .prepare(
                    "SELECT rule_id, clause_uid, mapping_status, note
                     FROM rule_clause_mappings ORDER BY rule_id, clause_uid;",
                )
                .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
            let rows = statement
                .query_map([], |row| {
                    Ok(RuleClauseMapping {
                        rule_id: row.get(0)?,
                        clause_uid: row.get(1)?,
                        mapping_status: row.get(2)?,
                        note: row.get(3)?,
                    })
                })
                .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
            collect_mappings(rows).map_err(|error| KnowledgeError::Corrupted(error.to_string()))?
        };
        let mut has_extended = false;
        let actual = if manifest.schema_version == KNOWLEDGE_SCHEMA_VERSION_V2 {
            for table in [
                "source_registry",
                "clause_applicability",
                "clause_values",
                "clause_sources",
                "reviewed_sources",
            ] {
                if !table_exists(&conn, table)? {
                    return Err(KnowledgeError::Corrupted(format!(
                        "schema v2 pack is missing required table {table}"
                    )));
                }
            }
            has_extended = true;
            let sources = read_sources(&conn)?;
            let applicability = read_applicability(&conn)?;
            let values = read_values(&conn)?;
            let links = read_clause_sources(&conn)?;
            let reviewed_sources = read_reviewed_sources(&conn)?;
            let content = ExtendedPackContent {
                clauses: clauses.clone(),
                mappings: mappings.clone(),
                sources,
                applicability,
                values,
                clause_sources: links,
                reviewed_sources,
            };
            extended_content_hash(&content)
        } else {
            content_hash(&clauses, &mappings)
        };
        if actual != manifest.content_hash {
            return Err(KnowledgeError::Corrupted(format!(
                "content_hash mismatch: manifest {}, computed {actual}",
                manifest.content_hash
            )));
        }
        Ok(Self {
            conn,
            manifest,
            has_extended,
        })
    }

    #[must_use]
    pub fn manifest(&self) -> &PackManifest {
        &self.manifest
    }

    #[must_use]
    pub fn status(&self) -> PackStatus {
        PackStatus::Ready
    }

    /// Returns all registered sources (including quarantined ones) for audit.
    pub fn sources(&self) -> Result<Vec<SourceRegistryEntry>, KnowledgeError> {
        if !self.has_extended {
            return Ok(Vec::new());
        }
        read_sources(&self.conn)
    }

    /// Returns only formally authorized and evidence-backed sources bound to
    /// the independent manual review list stored in the pack.
    pub fn formal_sources(&self) -> Result<Vec<SourceRegistryEntry>, KnowledgeError> {
        let reviewed = if self.has_extended {
            read_reviewed_sources(&self.conn)?
        } else {
            Vec::new()
        };
        Ok(self
            .sources()?
            .into_iter()
            .filter(|source| {
                source.is_formally_citable()
                    && reviewed.iter().any(|item| {
                        item.source_id == source.source_id
                            && item.content_fingerprint == source.evidence_hash
                    })
            })
            .collect())
    }

    pub fn source_by_id(
        &self,
        source_id: &str,
    ) -> Result<Option<SourceRegistryEntry>, KnowledgeError> {
        if !self.has_extended {
            return Ok(None);
        }
        let mut statement = self
            .conn
            .prepare(
                "SELECT source_id, standard_code, edition, title, jurisdiction, authority, \
                 status, effective_from, effective_until, authorization_status, \
                 authorization_scope, evidence_status, evidence_hash, source_page, \
                 license_notice, notes FROM source_registry WHERE source_id = ?1;",
            )
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let entry = statement
            .query_row([source_id], |row| {
                Ok(SourceRegistryEntry {
                    source_id: row.get(0)?,
                    standard_code: row.get(1)?,
                    edition: row.get(2)?,
                    title: row.get(3)?,
                    jurisdiction: row.get(4)?,
                    authority: row.get(5)?,
                    status: row.get(6)?,
                    effective_from: row.get(7)?,
                    effective_until: row.get(8)?,
                    authorization_status: row.get(9)?,
                    authorization_scope: row.get(10)?,
                    evidence_status: row.get(11)?,
                    evidence_hash: row.get(12)?,
                    source_page: row.get(13)?,
                    license_notice: row.get(14)?,
                    notes: row.get(15)?,
                })
            })
            .optional()
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        Ok(entry)
    }

    pub fn clause_applicability(
        &self,
        clause_uid: &str,
    ) -> Result<Vec<ClauseApplicability>, KnowledgeError> {
        if !self.has_extended {
            return Ok(Vec::new());
        }
        let mut statement = self
            .conn
            .prepare(
                "SELECT clause_uid, key, value FROM clause_applicability \
                 WHERE clause_uid = ?1 ORDER BY key, value;",
            )
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let rows = statement
            .query_map([clause_uid], |row| {
                Ok(ClauseApplicability {
                    clause_uid: row.get(0)?,
                    key: row.get(1)?,
                    value: row.get(2)?,
                })
            })
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
        }
        Ok(items)
    }

    pub fn clause_values(
        &self,
        clause_uid: &str,
    ) -> Result<Vec<ClauseValueRecord>, KnowledgeError> {
        if !self.has_extended {
            return Ok(Vec::new());
        }
        let mut statement = self
            .conn
            .prepare(
                "SELECT clause_uid, value_key, value_text, unit, value_kind, source_page, note \
                 FROM clause_values WHERE clause_uid = ?1 \
                 ORDER BY value_key, value_text;",
            )
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let rows = statement
            .query_map([clause_uid], |row| {
                Ok(ClauseValueRecord {
                    clause_uid: row.get(0)?,
                    value_key: row.get(1)?,
                    value_text: row.get(2)?,
                    unit: row.get(3)?,
                    value_kind: row.get(4)?,
                    source_page: row.get(5)?,
                    note: row.get(6)?,
                })
            })
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
        }
        Ok(items)
    }

    pub fn clause_sources(
        &self,
        clause_uid: &str,
    ) -> Result<Vec<ClauseSourceLink>, KnowledgeError> {
        if !self.has_extended {
            return Ok(Vec::new());
        }
        let mut statement = self
            .conn
            .prepare(
                "SELECT clause_uid, source_id FROM clause_sources \
                 WHERE clause_uid = ?1 ORDER BY source_id;",
            )
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let rows = statement
            .query_map([clause_uid], |row| {
                Ok(ClauseSourceLink {
                    clause_uid: row.get(0)?,
                    source_id: row.get(1)?,
                })
            })
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
        }
        Ok(items)
    }

    /// Exact clause lookup followed by FTS5 lexical search, applying every
    /// filter before sorting and truncation. Only formally citable clauses are
    /// returned; pending or missing-authorization records are excluded.
    pub fn search(
        &self,
        request: &StandardsSearchRequest,
    ) -> Result<StandardsSearchResponse, KnowledgeError> {
        self.search_internal(request, None)
    }

    /// Scope-aware search extending jurisdiction with registered applicability
    /// keys (`region`, `discipline`, `scenario_type`) and optional superseded
    /// visibility. Legacy schema v1 packs return no scope matches when a scope
    /// filter is requested because they carry no applicability metadata.
    pub fn search_scoped(
        &self,
        request: &StandardsSearchRequest,
        scope: &StandardsScopeFilter,
    ) -> Result<StandardsSearchResponse, KnowledgeError> {
        self.search_internal(request, Some(scope))
    }

    pub fn search_with_scope(
        &self,
        request: &StandardsSearchRequest,
        scope: &StandardsScopeFilter,
    ) -> Result<StandardsSearchResponse, KnowledgeError> {
        self.search_scoped(request, scope)
    }

    fn search_internal(
        &self,
        request: &StandardsSearchRequest,
        scope: Option<&StandardsScopeFilter>,
    ) -> Result<StandardsSearchResponse, KnowledgeError> {
        let limit = request.limit.clamp(1, 100);
        let clause_no = request
            .clause_no
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let mut results = if let Some(clause_no) = clause_no {
            let exact = self.query_clauses(request, Some(clause_no), None, limit, scope)?;
            if exact.is_empty() {
                match request.query_text.as_deref().and_then(fts_query_for) {
                    Some(match_query) => {
                        self.query_clauses(request, None, Some(&match_query), limit, scope)?
                    }
                    None => Vec::new(),
                }
            } else {
                exact
            }
        } else if let Some(match_query) = request.query_text.as_deref().and_then(fts_query_for) {
            self.query_clauses(request, None, Some(&match_query), limit, scope)?
        } else {
            self.query_clauses(request, None, None, limit, scope)?
        };

        results.truncate(limit);
        let total = results.len();
        let hits = results
            .into_iter()
            .map(|clause| StandardsSearchHit {
                clause,
                untrusted_data: true,
            })
            .collect();
        Ok(StandardsSearchResponse {
            pack_status: PackStatus::Ready,
            pack_version: Some(self.manifest.pack_version.clone()),
            tokenizer_version: TOKENIZER_VERSION.to_owned(),
            total,
            results: hits,
            untrusted_data: true,
            message: None,
        })
    }

    fn query_clauses(
        &self,
        request: &StandardsSearchRequest,
        exact_clause: Option<&str>,
        fts_match: Option<&str>,
        limit: usize,
        scope: Option<&StandardsScopeFilter>,
    ) -> Result<Vec<StandardClauseRecord>, KnowledgeError> {
        let mut sql = format!(
            "SELECT {} FROM standard_clauses c",
            CLAUSE_COLUMNS
                .split(',')
                .map(|column| format!("c.{}", column.trim()))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut conditions: Vec<String> = Vec::new();
        let mut values: Vec<String> = Vec::new();
        // Formal citation gate: pending-review or missing authorization/evidence
        // clauses never appear in formal search results.
        conditions.push(
            "c.verification_status IN ('Verified','ProjectSpecific','EngineeringStrategy')"
                .to_owned(),
        );
        conditions.push("TRIM(c.authorization_scope) <> ''".to_owned());
        conditions.push("TRIM(c.authority_source) <> ''".to_owned());
        conditions.push("TRIM(c.source_page) <> ''".to_owned());
        if self.has_extended {
            // v2 formal gate: standard clauses need a reviewed source link
            // bound into the pack; unreviewed/forged samples never surface.
            conditions.push(
                "((c.source_category IN ('ProjectReference','SoftwareStrategy') \
                  AND c.verification_status IN ('ProjectSpecific','EngineeringStrategy') \
                  AND LOWER(c.jurisdiction) <> 'synthetic') \
                 OR (c.verification_status = 'Verified' \
                  AND c.source_category = 'StandardClause' \
                  AND LOWER(c.jurisdiction) <> 'synthetic' \
                  AND EXISTS (SELECT 1 FROM clause_sources cs \
                    JOIN source_registry s ON s.source_id = cs.source_id \
                    JOIN reviewed_sources r ON r.source_id = s.source_id \
                      AND r.content_fingerprint = s.evidence_hash \
                    WHERE cs.clause_uid = c.clause_uid \
                      AND s.status IN ('Active','Superseded','PartiallySuperseded') \
                      AND LOWER(s.jurisdiction) <> 'synthetic' \
                      AND LOWER(s.authorization_status) = 'authorized' \
                      AND LOWER(s.evidence_status) = 'verified' \
                      AND TRIM(s.authorization_scope) <> '' \
                      AND TRIM(s.authority) <> '' \
                      AND TRIM(s.evidence_hash) <> '' \
                      AND TRIM(s.source_page) <> '')))"
                    .to_owned(),
            );
        }
        if let Some(fts_match) = fts_match {
            conditions.push(
                "c.clause_uid IN (SELECT clause_uid FROM standard_clauses_fts WHERE standard_clauses_fts MATCH ?)".to_owned(),
            );
            values.push(fts_match.to_owned());
        }
        if let Some(clause_no) = exact_clause {
            conditions.push("c.clause_no = ?".to_owned());
            values.push(clause_no.to_owned());
        }
        if let Some(code) = request
            .standard_code
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            // Exact standard code or family prefix (e.g. "GB 50014" matches all
            // registered editions of that standard).
            let mut escaped = String::new();
            for ch in code.chars() {
                if matches!(ch, '%' | '_' | '\\') {
                    escaped.push('\\');
                }
                escaped.push(ch);
            }
            let pattern = format!("{escaped}-%");
            conditions.push(
                "(LOWER(c.standard_code) = LOWER(?) OR LOWER(c.standard_code) LIKE LOWER(?) ESCAPE '\\')"
                    .to_owned(),
            );
            values.push(code.to_owned());
            values.push(pattern);
        }
        if request.mandatory_only {
            conditions.push("c.normative_mandatory = 1".to_owned());
        }
        let scope_jurisdiction = scope
            .and_then(|scope| scope.jurisdiction.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let scope_region = scope
            .and_then(|scope| scope.region.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let effective_jurisdiction = request
            .jurisdiction
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or(scope_jurisdiction);
        if let Some(jurisdiction) = effective_jurisdiction {
            if self.has_extended {
                conditions.push(
                    "(LOWER(c.jurisdiction) = LOWER(?) OR EXISTS (SELECT 1 FROM clause_applicability a WHERE a.clause_uid = c.clause_uid AND LOWER(a.key) IN ('region','jurisdiction','local') AND LOWER(a.value) = LOWER(?)))"
                        .to_owned(),
                );
                values.push(jurisdiction.to_owned());
                values.push(jurisdiction.to_owned());
            } else {
                conditions.push("LOWER(c.jurisdiction) = LOWER(?)".to_owned());
                values.push(jurisdiction.to_owned());
            }
        }
        if let Some(region) = scope_region {
            if self.has_extended {
                conditions.push(
                    "EXISTS (SELECT 1 FROM clause_applicability a WHERE a.clause_uid = c.clause_uid AND LOWER(a.key) IN ('region','jurisdiction','local') AND LOWER(a.value) = LOWER(?))"
                        .to_owned(),
                );
                values.push(region.to_owned());
            } else {
                conditions.push("0 = 1".to_owned());
            }
        }
        for (keys, value) in [
            (
                vec!["discipline"],
                scope.and_then(|s| s.discipline.as_deref()),
            ),
            (
                vec!["scenario_type", "scenario"],
                scope.and_then(|s| s.scenario_type.as_deref()),
            ),
        ] {
            let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
                continue;
            };
            if self.has_extended {
                let key_list = keys
                    .iter()
                    .map(|key| format!("'{key}'"))
                    .collect::<Vec<_>>()
                    .join(",");
                conditions.push(format!(
                    "EXISTS (SELECT 1 FROM clause_applicability a WHERE a.clause_uid = c.clause_uid AND LOWER(a.key) IN ({key_list}) AND LOWER(a.value) = LOWER(?))"
                ));
                values.push(value.to_owned());
            } else {
                conditions.push("0 = 1".to_owned());
            }
        }
        let default_date = (request.mode != StandardsSearchMode::Historical)
            .then(crate::application::current_baseline_date);
        let include_superseded = scope.is_some_and(|scope| scope.include_superseded);
        if default_date.is_some() && !include_superseded {
            conditions.push("c.status = 'Active'".to_owned());
        }
        if request.mode == StandardsSearchMode::ProjectContext
            && effective_jurisdiction.is_none()
            && scope_region.is_none()
        {
            conditions.push("c.jurisdiction IN ('National','Project')".to_owned());
        }
        let effective_as_of = scope
            .and_then(|scope| scope.as_of_date.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                request
                    .as_of_date
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
            .or(default_date);
        if let Some(as_of) = effective_as_of {
            conditions.push("c.effective_from <= ?".to_owned());
            values.push(as_of.clone());
            conditions.push("(c.effective_until IS NULL OR c.effective_until > ?)".to_owned());
            values.push(as_of);
        }
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY c.standard_code ASC, c.clause_no ASC, c.clause_uid ASC LIMIT ?");
        values.push(limit.to_string());

        let mut statement = self
            .conn
            .prepare(&sql)
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let rows = statement
            .query_map(params_from_iter(values.iter()), clause_from_row)
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        collect_clauses(rows).map_err(|error| KnowledgeError::Corrupted(error.to_string()))
    }

    /// Returns mapped clauses and mapping metadata for one rule id.
    pub fn mappings_for_rule(
        &self,
        rule_id: &str,
    ) -> Result<Vec<(StandardClauseRecord, RuleClauseMapping)>, KnowledgeError> {
        let formal_filter = if self.has_extended {
            " AND ((c.source_category IN ('ProjectReference','SoftwareStrategy') \
                AND c.verification_status IN ('ProjectSpecific','EngineeringStrategy') \
                AND LOWER(c.jurisdiction) <> 'synthetic') \
               OR (c.verification_status = 'Verified' \
                AND c.source_category = 'StandardClause' \
                AND LOWER(c.jurisdiction) <> 'synthetic' \
                AND EXISTS (SELECT 1 FROM clause_sources cs \
                  JOIN source_registry s ON s.source_id = cs.source_id \
                  JOIN reviewed_sources r ON r.source_id = s.source_id \
                    AND r.content_fingerprint = s.evidence_hash \
                  WHERE cs.clause_uid = c.clause_uid \
                    AND s.status IN ('Active','Superseded','PartiallySuperseded') \
                    AND LOWER(s.jurisdiction) <> 'synthetic' \
                    AND LOWER(s.authorization_status) = 'authorized' \
                    AND LOWER(s.evidence_status) = 'verified' \
                    AND TRIM(s.authorization_scope) <> '' \
                    AND TRIM(s.authority) <> '' \
                    AND TRIM(s.evidence_hash) <> '' \
                    AND TRIM(s.source_page) <> '')))"
        } else {
            ""
        };
        let sql = format!(
            "SELECT {} , m.rule_id, m.clause_uid, m.mapping_status, m.note
             FROM rule_clause_mappings m
             JOIN standard_clauses c ON c.clause_uid = m.clause_uid
             WHERE m.rule_id = ?1{formal_filter}
             ORDER BY m.clause_uid ASC;",
            CLAUSE_COLUMNS
                .split(',')
                .map(|column| format!("c.{}", column.trim()))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut statement = self
            .conn
            .prepare(&sql)
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let rows = statement
            .query_map([rule_id], |row| {
                let clause = clause_from_row(row)?;
                let mapping = RuleClauseMapping {
                    rule_id: row.get(19)?,
                    clause_uid: row.get(20)?,
                    mapping_status: row.get(21)?,
                    note: row.get(22)?,
                };
                Ok((clause, mapping))
            })
            .map_err(|error| KnowledgeError::Corrupted(error.to_string()))?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row.map_err(|error| KnowledgeError::Corrupted(error.to_string()))?);
        }
        Ok(results)
    }
}

/// Options for building the offline sample standards pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplePackOptions {
    pub pack_version: String,
    /// Marks GB 50014-2021 §5.2.4 as superseded and adds the 2026 replacement,
    /// used to test pack upgrades and historical run evidence warnings.
    pub repeal_gb50014_2021_5_2_4: bool,
}

impl Default for SamplePackOptions {
    fn default() -> Self {
        Self {
            pack_version: "1.0.0".into(),
            repeal_gb50014_2021_5_2_4: false,
        }
    }
}

fn sample_clauses(repeal: bool) -> Vec<StandardClauseRecord> {
    let mut clauses = vec![
        StandardClauseRecord {
            clause_uid: "GB55026-2022-7.2.7".into(),
            standard_code: "GB 55026-2022".into(),
            edition: "2022".into(),
            clause_no: "7.2.7".into(),
            title: "事故工况有效供水保障率".into(),
            summary: "事故工况下城镇给水系统有效供水保障率不应低于 70%，有效用户供水量应扣除 emitter 流量。".into(),
            explanation_summary: "事故基准水量分母与有效供水量口径需人工复核。".into(),
            table_note: String::new(),
            jurisdiction: "National".into(),
            effective_from: "2022-10-01".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: Some(true),
            source_category: "StandardClause".into(),
            verification_status: "Verified".into(),
            source_page: "§7.2.7".into(),
            authorization_scope: "公开条文定位与摘要（非全文）".into(),
            authority_source: "GB 55026-2022 发布公告及 §7.2.7 条文".into(),
        },
        StandardClauseRecord {
            clause_uid: "GB50014-2021-5.2.4".into(),
            standard_code: "GB 50014-2021".into(),
            edition: "2021".into(),
            clause_no: "5.2.4".into(),
            title: "污水管道最大设计充满度".into(),
            summary: "重力流污水圆管最大设计充满度按管径分档：DN200~DN300 为 0.55，DN350~DN450 为 0.65，DN500~DN900 为 0.70，DN1000 及以上为 0.75。".into(),
            explanation_summary: "表列充满度 h/D 适用于重力流污水圆管，设计条件需人工复核。".into(),
            table_note: "表注：最大设计充满度适用于重力流污水圆管，需核对管径口径与表注适用条件。".into(),
            jurisdiction: "National".into(),
            effective_from: "2021-10-01".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: Some(false),
            source_category: "StandardClause".into(),
            verification_status: "Verified".into(),
            source_page: "表 5.2.4".into(),
            authorization_scope: "公开条文定位与摘要（非全文）".into(),
            authority_source: "GB 50014-2021 §5.2.4；住建部 2021 年发布公告强制性条文清单（5.2.4 非强制性条文）".into(),
        },
        StandardClauseRecord {
            clause_uid: "GB50014-2021-5.2.7".into(),
            standard_code: "GB 50014-2021".into(),
            edition: "2021".into(),
            clause_no: "5.2.7".into(),
            title: "排水管道最小设计流速".into(),
            summary: "污水管道在设计充满度下的最小设计流速宜为 0.60 m/s，雨水及合流管另行复核。".into(),
            explanation_summary: "缺测保持 Unknown，禁止以最大或瞬时低流速代入。".into(),
            table_note: String::new(),
            jurisdiction: "National".into(),
            effective_from: "2021-10-01".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: Some(false),
            source_category: "StandardClause".into(),
            verification_status: "Verified".into(),
            source_page: "§5.2.7".into(),
            authorization_scope: "公开条文定位与摘要（非全文）".into(),
            authority_source: "GB 50014-2021 §5.2.7；住建部 2021 年发布公告强制性条文清单（5.2.7 非强制性条文）".into(),
        },
        StandardClauseRecord {
            clause_uid: "GB50014-2006-5.2.4".into(),
            standard_code: "GB 50014-2006".into(),
            edition: "2006".into(),
            clause_no: "5.2.4".into(),
            title: "污水管道最大设计充满度（旧版）".into(),
            summary: "旧版污水圆管最大设计充满度，已被 GB 50014-2021 §5.2.4 替代。".into(),
            explanation_summary: "已废止旧版条目，仅用于历史查询与版本差异提示。".into(),
            table_note: "旧版表注。".into(),
            jurisdiction: "National".into(),
            effective_from: "2006-09-01".into(),
            effective_until: Some("2021-10-01".into()),
            status: "Superseded".into(),
            superseded_by: Some("GB 50014-2021 5.2.4".into()),
            normative_mandatory: Some(false),
            source_category: "StandardClause".into(),
            verification_status: "Verified".into(),
            source_page: "旧版表 5.2.4".into(),
            authorization_scope: "公开条文定位与摘要（非全文）".into(),
            authority_source: "GB 50014-2006（已被 GB 50014-2021 替代）".into(),
        },
        StandardClauseRecord {
            clause_uid: "DB31-T-2023-5.2.4".into(),
            standard_code: "DB31/T 2023".into(),
            edition: "2023".into(),
            clause_no: "5.2.4".into(),
            title: "地方排水管道充满度差异条目".into(),
            summary: "地方差异条目：上海地区污水圆管充满度在特定条件下从严执行，具体以地方标准正文为准。".into(),
            explanation_summary: "地方差异仅作适用条件提示，不替代国家标准。".into(),
            table_note: "地方表注：按地方标准执行。".into(),
            jurisdiction: "Local".into(),
            effective_from: "2023-01-01".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: Some(false),
            source_category: "StandardClause".into(),
            verification_status: "Verified".into(),
            source_page: "地方标准表 5.2.4".into(),
            authorization_scope: "地方标准元数据与摘要".into(),
            authority_source: "DB31/T 2023（地方差异元数据）".into(),
        },
        StandardClauseRecord {
            clause_uid: "PROJECT-REF-01".into(),
            standard_code: "项目参考".into(),
            edition: "project".into(),
            clause_no: "REF-01".into(),
            title: "给水系统最小服务水压（项目参考）".into(),
            summary: "0.14 MPa 为项目参考值，需确认接管要求、建筑层数和供水条件；原误引 GB 50013 §7.1.6 / §7.2.6 已隔离。".into(),
            explanation_summary: "GB 50013-2018 实施日为 2019-08-01；GB 55026 §7.2.5 不能单独推出 0.14 MPa。".into(),
            table_note: String::new(),
            jurisdiction: "Project".into(),
            effective_from: "2026-12-23".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: None,
            source_category: "ProjectReference".into(),
            verification_status: "ProjectSpecific".into(),
            source_page: "项目参考".into(),
            authorization_scope: "项目内部参考元数据".into(),
            authority_source: "0.1.0 独立审校隔离原误引条文".into(),
        },
        StandardClauseRecord {
            clause_uid: "PROJECT-REF-02".into(),
            standard_code: "项目参考".into(),
            edition: "project".into(),
            clause_no: "REF-02".into(),
            title: "给水管网最大工作压力（项目参考）".into(),
            summary: "0.60 MPa 为项目参考值，需复核管材公称压力与实际工况；原误引 GB 50013 §7.1.6 / §7.2.6 已隔离。".into(),
            explanation_summary: "GB 50013-2018 实施日为 2019-08-01；GB 55026 §7.2.5 不能单独推出 0.60 MPa。".into(),
            table_note: String::new(),
            jurisdiction: "Project".into(),
            effective_from: "2026-12-23".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: None,
            source_category: "ProjectReference".into(),
            verification_status: "ProjectSpecific".into(),
            source_page: "项目参考".into(),
            authorization_scope: "项目内部参考元数据".into(),
            authority_source: "0.1.0 独立审校隔离原误引条文".into(),
        },
        StandardClauseRecord {
            clause_uid: "PROJECT-REF-03".into(),
            standard_code: "项目参考".into(),
            edition: "project".into(),
            clause_no: "REF-03".into(),
            title: "给水管道最大设计流速（项目参考）".into(),
            summary: "2.5 m/s 为常规给水项目参考值，消防等特殊工况另行复核；原误引 GB 50013 §7.1.6 / §7.2.6 已隔离。".into(),
            explanation_summary: "GB 50013-2018 实施日为 2019-08-01；GB 55026 §7.2.5 不能单独推出 2.5 m/s。".into(),
            table_note: String::new(),
            jurisdiction: "Project".into(),
            effective_from: "2026-12-23".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: None,
            source_category: "ProjectReference".into(),
            verification_status: "ProjectSpecific".into(),
            source_page: "项目参考".into(),
            authorization_scope: "项目内部参考元数据".into(),
            authority_source: "0.1.0 独立审校隔离原误引条文".into(),
        },
        StandardClauseRecord {
            clause_uid: "PROJECT-REF-04".into(),
            standard_code: "项目参考".into(),
            edition: "project".into(),
            clause_no: "REF-04".into(),
            title: "排水管道最大设计流速（项目参考）".into(),
            summary: "5.0 m/s 仅作非金属管道筛查参考；原误引 GB 50014 §5.2.9（讨论压力流）已隔离，非金属管对应 §5.2.5。".into(),
            explanation_summary: "需核实材质与试验条件。".into(),
            table_note: String::new(),
            jurisdiction: "Project".into(),
            effective_from: "2026-12-23".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: None,
            source_category: "ProjectReference".into(),
            verification_status: "ProjectSpecific".into(),
            source_page: "项目参考".into(),
            authorization_scope: "项目内部参考元数据".into(),
            authority_source: "0.1.0 独立审校隔离原误引条文".into(),
        },
        StandardClauseRecord {
            clause_uid: "PROJECT-REF-05".into(),
            standard_code: "项目参考".into(),
            edition: "project".into(),
            clause_no: "REF-05".into(),
            title: "设计暴雨下一维管网检查井不溢流（项目参考）".into(),
            summary: "设计暴雨下一维节点筛查不能认定地表无积水；原误引 GB 55027 §4.1.4/4.1.6 已隔离。".into(),
            explanation_summary: "保留一维管网能力边界。".into(),
            table_note: String::new(),
            jurisdiction: "Project".into(),
            effective_from: "2026-12-23".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: None,
            source_category: "ProjectReference".into(),
            verification_status: "ProjectSpecific".into(),
            source_page: "项目参考".into(),
            authorization_scope: "项目内部参考元数据".into(),
            authority_source: "0.1.0 独立审校隔离原误引条文".into(),
        },
        StandardClauseRecord {
            clause_uid: "PROJECT-REF-06".into(),
            standard_code: "项目参考".into(),
            edition: "project".into(),
            clause_no: "REF-06".into(),
            title: "道路积水深度限值（项目参考）".into(),
            summary: "0.15 m 仅作参考，需二维地表耦合与地形数据；原误引 GB 55027 §4.1.4/4.1.6 已隔离，待回查 §3.4 及重现期/车道/退水时间。".into(),
            explanation_summary: "保留一维管网能力边界。".into(),
            table_note: String::new(),
            jurisdiction: "Project".into(),
            effective_from: "2026-12-23".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: None,
            source_category: "ProjectReference".into(),
            verification_status: "ProjectSpecific".into(),
            source_page: "项目参考".into(),
            authorization_scope: "项目内部参考元数据".into(),
            authority_source: "0.1.0 独立审校隔离原误引条文".into(),
        },
        StandardClauseRecord {
            clause_uid: "SWMM-STRATEGY-01".into(),
            standard_code: "SWMM 工程默认策略".into(),
            edition: "software".into(),
            clause_no: "STRATEGY-01".into(),
            title: "水质连续性误差参考区间（软件策略）".into(),
            summary: "启用水质模块时水质连续性误差参考区间为 ±5%，属软件策略，非国家强制规范条文。".into(),
            explanation_summary: "排除在国标强条查询之外。".into(),
            table_note: String::new(),
            jurisdiction: "Project".into(),
            effective_from: "2026-01-01".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: None,
            source_category: "SoftwareStrategy".into(),
            verification_status: "EngineeringStrategy".into(),
            source_page: "软件策略".into(),
            authorization_scope: "软件策略元数据".into(),
            authority_source: "SWMM 工程默认策略（软件阈值）".into(),
        },
        StandardClauseRecord {
            clause_uid: "NEGATIVE-BLANK".into(),
            standard_code: "TEST-BLANK".into(),
            edition: "test".into(),
            clause_no: "0.0.0".into(),
            title: String::new(),
            summary: String::new(),
            explanation_summary: String::new(),
            table_note: String::new(),
            jurisdiction: "National".into(),
            effective_from: "2000-01-01".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: None,
            source_category: "StandardClause".into(),
            verification_status: "PendingReview".into(),
            source_page: String::new(),
            authorization_scope: String::new(),
            authority_source: "负样本空白区".into(),
        },
    ];
    if repeal {
        if let Some(previous) = clauses
            .iter_mut()
            .find(|clause| clause.clause_uid == "GB50014-2021-5.2.4")
        {
            previous.status = "Superseded".into();
            previous.effective_until = Some("2026-06-01".into());
            previous.superseded_by = Some("GB 50014-2026 5.2.4".into());
        }
        clauses.push(StandardClauseRecord {
            clause_uid: "GB50014-2026-5.2.4".into(),
            standard_code: "GB 50014-2026".into(),
            edition: "2026".into(),
            clause_no: "5.2.4".into(),
            title: "污水管道最大设计充满度（新版）".into(),
            summary: "新版污水圆管最大设计充满度按管径分档，表列充满度 h/D 仍需核对表注。".into(),
            explanation_summary: "新版条文替代 GB 50014-2021 §5.2.4。".into(),
            table_note: "新版表注：按新版标准核对管径分档。".into(),
            jurisdiction: "National".into(),
            effective_from: "2026-06-01".into(),
            effective_until: None,
            status: "Active".into(),
            superseded_by: None,
            normative_mandatory: Some(false),
            source_category: "StandardClause".into(),
            verification_status: "Verified".into(),
            source_page: "新版表 5.2.4".into(),
            authorization_scope: "公开条文定位与摘要（非全文）".into(),
            authority_source: "GB 50014-2026 §5.2.4（升级样本）".into(),
        });
    }
    clauses
}

fn sample_mappings(repeal: bool) -> Vec<RuleClauseMapping> {
    let sewer_clause = if repeal {
        "GB50014-2026-5.2.4"
    } else {
        "GB50014-2021-5.2.4"
    };
    let mut mappings = vec![
        (
            "water.accident_supply_ratio",
            "GB55026-2022-7.2.7",
            "verified",
            "GB 55026-2022 §7.2.7 强制性条文。",
        ),
        (
            "drainage.sewer_fill_dn200_300",
            sewer_clause,
            "verified",
            "GB 50014 §5.2.4 非强制性条文，限重力流污水圆管。",
        ),
        (
            "drainage.sewer_fill_dn350_450",
            sewer_clause,
            "verified",
            "GB 50014 §5.2.4 非强制性条文，限重力流污水圆管。",
        ),
        (
            "drainage.sewer_fill_dn500_900",
            sewer_clause,
            "verified",
            "GB 50014 §5.2.4 非强制性条文，限重力流污水圆管。",
        ),
        (
            "drainage.sewer_fill_dn1000_plus",
            sewer_clause,
            "verified",
            "GB 50014 §5.2.4 非强制性条文，限重力流污水圆管。",
        ),
        (
            "drainage.min_self_cleansing_velocity",
            "GB50014-2021-5.2.7",
            "verified",
            "GB 50014-2021 §5.2.7 非强制性条文。",
        ),
        (
            "water.min_service_pressure",
            "PROJECT-REF-01",
            "project_reference",
            "项目参考值，非规范强条。",
        ),
        (
            "water.max_working_pressure",
            "PROJECT-REF-02",
            "project_reference",
            "项目参考值，非规范强条。",
        ),
        (
            "water.pipe_max_velocity",
            "PROJECT-REF-03",
            "project_reference",
            "项目参考值，非规范强条。",
        ),
        (
            "drainage.max_scour_velocity",
            "PROJECT-REF-04",
            "project_reference",
            "项目参考值，非规范强条。",
        ),
        (
            "drainage.node_flooding_zero",
            "PROJECT-REF-05",
            "project_reference",
            "项目参考值，非规范强条。",
        ),
        (
            "drainage.road_ponding_depth",
            "PROJECT-REF-06",
            "project_reference",
            "项目参考值，非规范强条。",
        ),
        (
            "water_quality.continuity_applicable",
            "SWMM-STRATEGY-01",
            "software_strategy",
            "软件策略，排除在国标强条查询之外。",
        ),
    ]
    .into_iter()
    .map(
        |(rule_id, clause_uid, mapping_status, note)| RuleClauseMapping {
            rule_id: rule_id.to_owned(),
            clause_uid: clause_uid.to_owned(),
            mapping_status: mapping_status.to_owned(),
            note: note.to_owned(),
        },
    )
    .collect::<Vec<_>>();
    mappings.sort_by(|left, right| {
        (left.rule_id.as_str(), left.clause_uid.as_str())
            .cmp(&(right.rule_id.as_str(), right.clause_uid.as_str()))
    });
    mappings
}

/// Builds the offline sample standards pack with the default version.
pub fn build_sample_standards_pack(path: &Path) -> Result<PackManifest, KnowledgeError> {
    build_sample_standards_pack_with_options(path, SamplePackOptions::default())
}

/// Builds the offline sample standards pack with a custom version and optional
/// clause repeal for upgrade/replay tests.
pub fn build_sample_standards_pack_with_options(
    path: &Path,
    options: SamplePackOptions,
) -> Result<PackManifest, KnowledgeError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        fs::remove_file(path)?;
    }
    let clauses = sample_clauses(options.repeal_gb50014_2021_5_2_4);
    let mappings = sample_mappings(options.repeal_gb50014_2021_5_2_4);
    let manifest = PackManifest {
        schema_version: KNOWLEDGE_SCHEMA_VERSION,
        pack_version: options.pack_version,
        tokenizer_version: TOKENIZER_VERSION.to_owned(),
        content_hash: content_hash(&clauses, &mappings),
        license_notice:
            "仅包含合规元数据、摘要、条款定位与来源指引，不内嵌规范全文；仅供工程筛查与人工复核。"
                .to_owned(),
        built_at: "2026-01-01T00:00:00Z".to_owned(),
    };
    let mut conn = Connection::open(path)?;
    conn.execute_batch(PACK_SCHEMA)?;
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO pack_manifest (
            schema_version, pack_version, tokenizer_version, content_hash, license_notice, built_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
        params![
            manifest.schema_version,
            manifest.pack_version,
            manifest.tokenizer_version,
            manifest.content_hash,
            manifest.license_notice,
            manifest.built_at,
        ],
    )?;
    for clause in &clauses {
        tx.execute(
            "INSERT INTO standard_clauses (
                clause_uid, standard_code, edition, clause_no, title, summary,
                explanation_summary, table_note, jurisdiction, effective_from,
                effective_until, status, superseded_by, normative_mandatory,
                source_category, verification_status, source_page, authorization_scope,
                authority_source
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19);",
            params![
                clause.clause_uid,
                clause.standard_code,
                clause.edition,
                clause.clause_no,
                clause.title,
                clause.summary,
                clause.explanation_summary,
                clause.table_note,
                clause.jurisdiction,
                clause.effective_from,
                clause.effective_until,
                clause.status,
                clause.superseded_by,
                clause.normative_mandatory.map(i64::from),
                clause.source_category,
                clause.verification_status,
                clause.source_page,
                clause.authorization_scope,
                clause.authority_source,
            ],
        )?;
        let indexed_text = format!(
            "{} {} {} {} {} {}",
            clause.standard_code,
            clause.clause_no,
            clause.title,
            clause.summary,
            clause.explanation_summary,
            clause.table_note
        );
        let tokens = tokenize_text(&indexed_text).join(" ");
        tx.execute(
            "INSERT INTO standard_clauses_fts (clause_uid, tokens) VALUES (?1, ?2);",
            params![clause.clause_uid, tokens],
        )?;
    }
    for mapping in &mappings {
        tx.execute(
            "INSERT INTO rule_clause_mappings (rule_id, clause_uid, mapping_status, note)
             VALUES (?1, ?2, ?3, ?4);",
            params![
                mapping.rule_id,
                mapping.clause_uid,
                mapping.mapping_status,
                mapping.note,
            ],
        )?;
    }
    tx.commit()?;
    Ok(manifest)
}

const EXTENDED_PACK_SCHEMA: &str = r#"
CREATE TABLE source_registry (
    source_id TEXT PRIMARY KEY,
    standard_code TEXT NOT NULL,
    edition TEXT NOT NULL,
    title TEXT NOT NULL,
    jurisdiction TEXT NOT NULL,
    authority TEXT NOT NULL,
    status TEXT NOT NULL,
    effective_from TEXT NOT NULL,
    effective_until TEXT NULL,
    authorization_status TEXT NOT NULL,
    authorization_scope TEXT NOT NULL,
    evidence_status TEXT NOT NULL,
    evidence_hash TEXT NOT NULL,
    source_page TEXT NOT NULL,
    license_notice TEXT NOT NULL,
    notes TEXT NOT NULL
);
CREATE TABLE clause_applicability (
    clause_uid TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (clause_uid, key, value)
);
CREATE TABLE clause_values (
    clause_uid TEXT NOT NULL,
    value_key TEXT NOT NULL,
    value_text TEXT NOT NULL,
    unit TEXT NOT NULL,
    value_kind TEXT NOT NULL,
    source_page TEXT NOT NULL,
    note TEXT NOT NULL,
    PRIMARY KEY (clause_uid, value_key, value_text)
);
CREATE TABLE clause_sources (
    clause_uid TEXT NOT NULL,
    source_id TEXT NOT NULL,
    PRIMARY KEY (clause_uid, source_id)
);
CREATE TABLE reviewed_sources (
    source_id TEXT PRIMARY KEY,
    content_fingerprint TEXT NOT NULL
);
CREATE INDEX idx_clause_values_clause ON clause_values(clause_uid, value_key);
CREATE INDEX idx_clause_applicability_clause ON clause_applicability(clause_uid, key);
"#;

fn is_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Validates structural integrity plus the authorization/evidence gate. The
/// legacy two-argument form is closed for formal sources because no independent
/// manual review list is supplied; use [`validate_extended_content_with_review`]
/// for reviewed content.
pub fn validate_extended_content(
    content: &ExtendedPackContent,
    require_authorization: bool,
) -> Result<(), KnowledgeError> {
    validate_extended_content_with_review(content, require_authorization, None)
}

/// Validates structural integrity plus the independent manual review gate.
pub fn validate_extended_content_with_review(
    content: &ExtendedPackContent,
    require_authorization: bool,
    review: Option<&AuthorizationReviewList>,
) -> Result<(), KnowledgeError> {
    if let Some(list) = review {
        list.validate()?;
    }
    let mut errors: Vec<String> = Vec::new();
    let mut clause_ids = HashSet::new();
    for clause in &content.clauses {
        if clause.clause_uid.trim().is_empty() {
            errors.push("clause without clause_uid".into());
            continue;
        }
        if !clause_ids.insert(clause.clause_uid.as_str()) {
            errors.push(format!("duplicate clause_uid {}", clause.clause_uid));
        }
        for (label, value) in [
            ("standard_code", &clause.standard_code),
            ("edition", &clause.edition),
            ("clause_no", &clause.clause_no),
            ("source_page", &clause.source_page),
        ] {
            if value.trim().is_empty() {
                errors.push(format!(
                    "clause {}: {label} must not be empty",
                    clause.clause_uid
                ));
            }
        }
        if let Some(until) = &clause.effective_until
            && until.as_str() <= clause.effective_from.as_str()
        {
            errors.push(format!(
                "clause {}: effective_until must be after effective_from",
                clause.clause_uid
            ));
        }
        if require_authorization
            && clause.verification_status == "Verified"
            && (clause.authorization_scope.trim().is_empty()
                || clause.authority_source.trim().is_empty()
                || clause.source_page.trim().is_empty())
        {
            errors.push(format!(
                "clause {}: verified clause lacks authorization scope, authority source or source page",
                clause.clause_uid
            ));
        }
        if require_authorization
            && clause.jurisdiction.eq_ignore_ascii_case("synthetic")
            && (clause.verification_status == "Verified"
                || clause.source_category == "StandardClause")
        {
            errors.push(format!(
                "clause {}: Synthetic sample cannot enter formal content",
                clause.clause_uid
            ));
        }
    }
    let mut source_map = std::collections::HashMap::new();
    for source in &content.sources {
        if source.source_id.trim().is_empty() {
            errors.push("source without source_id".into());
            continue;
        }
        if source_map
            .insert(source.source_id.as_str(), source)
            .is_some()
        {
            errors.push(format!("duplicate source_id {}", source.source_id));
        }
        let formal_status = matches!(
            source.status.as_str(),
            "Active" | "Superseded" | "PartiallySuperseded"
        );
        if require_authorization && formal_status {
            if source.is_synthetic_isolated() {
                errors.push(format!(
                    "source {}: Synthetic sample cannot be a formal source",
                    source.source_id
                ));
            }
            if !source.is_authorized_and_verified() {
                errors.push(format!(
                    "source {}: formal source lacks authorization or verified evidence",
                    source.source_id
                ));
            }
            if !is_hex64(&source.evidence_hash) {
                errors.push(format!(
                    "source {}: evidence_hash must be 64 lowercase hex chars",
                    source.source_id
                ));
            }
            if !review.is_some_and(|list| list.authorizes(source)) {
                errors.push(format!(
                    "source {}: formal source lacks independent manual review authorization",
                    source.source_id
                ));
            }
        }
    }
    if require_authorization {
        let expected_reviewed = derived_reviewed_sources(&content.sources, review);
        if content.reviewed_sources != expected_reviewed {
            errors
                .push("reviewed_sources does not match the independent authorization list".into());
        }
    }
    let mut mapping_pairs = HashSet::new();
    for mapping in &content.mappings {
        if !clause_ids.contains(mapping.clause_uid.as_str()) {
            errors.push(format!(
                "mapping {}: unknown clause_uid {}",
                mapping.rule_id, mapping.clause_uid
            ));
        }
        if mapping.rule_id.trim().is_empty() || mapping.mapping_status.trim().is_empty() {
            errors.push("mapping requires rule_id and mapping_status".into());
        }
        if !mapping_pairs.insert((mapping.rule_id.as_str(), mapping.clause_uid.as_str())) {
            errors.push(format!(
                "duplicate mapping ({}, {})",
                mapping.rule_id, mapping.clause_uid
            ));
        }
    }
    let mut linked_by_clause: std::collections::HashMap<&str, Vec<&str>> =
        std::collections::HashMap::new();
    for link in &content.clause_sources {
        if !clause_ids.contains(link.clause_uid.as_str()) {
            errors.push(format!(
                "clause_source: unknown clause_uid {}",
                link.clause_uid
            ));
        }
        let Some(source) = source_map.get(link.source_id.as_str()) else {
            errors.push(format!(
                "clause_source: unknown source_id {}",
                link.source_id
            ));
            continue;
        };
        linked_by_clause
            .entry(link.clause_uid.as_str())
            .or_default()
            .push(link.source_id.as_str());
        if require_authorization && !source.is_formally_citable_with_review(review) {
            errors.push(format!(
                "clause {}: linked source {} lacks independent manual review authorization",
                link.clause_uid, link.source_id
            ));
        }
    }
    if require_authorization {
        for clause in &content.clauses {
            if clause.verification_status == "Verified"
                && clause.source_category == "StandardClause"
            {
                let links = linked_by_clause
                    .get(clause.clause_uid.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if links.is_empty() {
                    errors.push(format!(
                        "clause {}: verified standard clause has no registered source evidence",
                        clause.clause_uid
                    ));
                }
            }
        }
        for mapping in &content.mappings {
            if mapping.mapping_status != "verified" {
                continue;
            }
            let clause = content
                .clauses
                .iter()
                .find(|clause| clause.clause_uid == mapping.clause_uid);
            let has_reviewed_link = content.clause_sources.iter().any(|link| {
                link.clause_uid == mapping.clause_uid
                    && source_map
                        .get(link.source_id.as_str())
                        .is_some_and(|source| source.is_formally_citable_with_review(review))
            });
            let formal_clause = clause.is_some_and(|clause| {
                clause.verification_status == "Verified"
                    && clause.source_category == "StandardClause"
            });
            if !formal_clause || !has_reviewed_link {
                errors.push(format!(
                    "mapping {}: verified mapping requires a reviewed formally citable standard clause",
                    mapping.rule_id
                ));
            }
        }
    }
    for item in &content.applicability {
        if !clause_ids.contains(item.clause_uid.as_str()) {
            errors.push(format!(
                "applicability: unknown clause_uid {}",
                item.clause_uid
            ));
        }
        if item.key.trim().is_empty() || item.value.trim().is_empty() {
            errors.push(format!(
                "applicability for {}: empty key or value",
                item.clause_uid
            ));
        }
    }
    let mut value_keys = HashSet::new();
    for item in &content.values {
        if !clause_ids.contains(item.clause_uid.as_str()) {
            errors.push(format!("value: unknown clause_uid {}", item.clause_uid));
        }
        if !value_keys.insert((
            item.clause_uid.as_str(),
            item.value_key.as_str(),
            item.value_text.as_str(),
        )) {
            errors.push(format!(
                "duplicate value ({}, {}, {})",
                item.clause_uid, item.value_key, item.value_text
            ));
        }
        if !matches!(
            item.value_kind.as_str(),
            "normative_limit"
                | "reference_value"
                | "local_difference"
                | "project_reference"
                | "software_strategy"
                | "table_note"
                | "explanation"
        ) {
            errors.push(format!(
                "value {}: unsupported value_kind {}",
                item.value_key, item.value_kind
            ));
        }
        if item.source_page.trim().is_empty() {
            errors.push(format!(
                "value {}: source_page must not be empty",
                item.value_key
            ));
        }
        if matches!(
            item.value_kind.as_str(),
            "normative_limit"
                | "reference_value"
                | "local_difference"
                | "project_reference"
                | "software_strategy"
        ) {
            match item.value_text.parse::<f64>() {
                Ok(number) if number.is_finite() => {}
                _ => errors.push(format!(
                    "value {}: numeric value_kind requires finite value_text",
                    item.value_key
                )),
            }
            if item.unit.trim().is_empty() {
                errors.push(format!(
                    "value {}: numeric value_kind requires unit",
                    item.value_key
                ));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(KnowledgeError::Validation(errors.join("; ")))
    }
}

/// Builds an extended schema v2 pack with source registry, applicability,
/// clause values and authorization/evidence validation. Closed for formal
/// sources because no independent manual review list is supplied.
pub fn build_extended_standards_pack(
    path: &Path,
    content: &ExtendedPackContent,
    options: &ExtendedPackOptions,
) -> Result<PackManifest, KnowledgeError> {
    build_extended_standards_pack_with_review(path, content, options, None)
}

/// Builds an extended schema v2 pack bound to an independent manual review
/// authorization list. Review-bound source fingerprints are derived from the
/// list and stored in the pack for read-only search enforcement.
pub fn build_extended_standards_pack_with_review(
    path: &Path,
    content: &ExtendedPackContent,
    options: &ExtendedPackOptions,
    review: Option<&AuthorizationReviewList>,
) -> Result<PackManifest, KnowledgeError> {
    let mut normalized = content.clone();
    normalized.reviewed_sources = derived_reviewed_sources(&content.sources, review);
    let content = &normalized;
    validate_extended_content_with_review(content, options.require_authorization, review)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        fs::remove_file(path)?;
    }
    let manifest = PackManifest {
        schema_version: KNOWLEDGE_SCHEMA_VERSION_V2,
        pack_version: options.pack_version.clone(),
        tokenizer_version: TOKENIZER_VERSION.to_owned(),
        content_hash: extended_content_hash(content),
        license_notice: options.license_notice.clone(),
        built_at: options.built_at.clone(),
    };
    let mut conn = Connection::open(path)?;
    conn.execute_batch(PACK_SCHEMA)?;
    conn.execute_batch(EXTENDED_PACK_SCHEMA)?;
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO pack_manifest (
            schema_version, pack_version, tokenizer_version, content_hash, license_notice, built_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
        params![
            manifest.schema_version,
            manifest.pack_version,
            manifest.tokenizer_version,
            manifest.content_hash,
            manifest.license_notice,
            manifest.built_at,
        ],
    )?;
    for clause in &content.clauses {
        tx.execute(
            "INSERT INTO standard_clauses (
                clause_uid, standard_code, edition, clause_no, title, summary,
                explanation_summary, table_note, jurisdiction, effective_from,
                effective_until, status, superseded_by, normative_mandatory,
                source_category, verification_status, source_page, authorization_scope,
                authority_source
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19);",
            params![
                clause.clause_uid,
                clause.standard_code,
                clause.edition,
                clause.clause_no,
                clause.title,
                clause.summary,
                clause.explanation_summary,
                clause.table_note,
                clause.jurisdiction,
                clause.effective_from,
                clause.effective_until,
                clause.status,
                clause.superseded_by,
                clause.normative_mandatory.map(i64::from),
                clause.source_category,
                clause.verification_status,
                clause.source_page,
                clause.authorization_scope,
                clause.authority_source,
            ],
        )?;
        let indexed_text = format!(
            "{} {} {} {} {} {}",
            clause.standard_code,
            clause.clause_no,
            clause.title,
            clause.summary,
            clause.explanation_summary,
            clause.table_note
        );
        let tokens = tokenize_text(&indexed_text).join(" ");
        tx.execute(
            "INSERT INTO standard_clauses_fts (clause_uid, tokens) VALUES (?1, ?2);",
            params![clause.clause_uid, tokens],
        )?;
    }
    for mapping in &content.mappings {
        tx.execute(
            "INSERT INTO rule_clause_mappings (rule_id, clause_uid, mapping_status, note)
             VALUES (?1, ?2, ?3, ?4);",
            params![
                mapping.rule_id,
                mapping.clause_uid,
                mapping.mapping_status,
                mapping.note,
            ],
        )?;
    }
    for source in &content.sources {
        tx.execute(
            "INSERT INTO source_registry (
                source_id, standard_code, edition, title, jurisdiction, authority, status,
                effective_from, effective_until, authorization_status, authorization_scope,
                evidence_status, evidence_hash, source_page, license_notice, notes
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16);",
            params![
                source.source_id,
                source.standard_code,
                source.edition,
                source.title,
                source.jurisdiction,
                source.authority,
                source.status,
                source.effective_from,
                source.effective_until,
                source.authorization_status,
                source.authorization_scope,
                source.evidence_status,
                source.evidence_hash,
                source.source_page,
                source.license_notice,
                source.notes,
            ],
        )?;
    }
    for item in &content.applicability {
        tx.execute(
            "INSERT INTO clause_applicability (clause_uid, key, value) VALUES (?1, ?2, ?3);",
            params![item.clause_uid, item.key, item.value],
        )?;
    }
    for item in &content.values {
        tx.execute(
            "INSERT INTO clause_values (
                clause_uid, value_key, value_text, unit, value_kind, source_page, note
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
            params![
                item.clause_uid,
                item.value_key,
                item.value_text,
                item.unit,
                item.value_kind,
                item.source_page,
                item.note,
            ],
        )?;
    }
    for link in &content.clause_sources {
        tx.execute(
            "INSERT INTO clause_sources (clause_uid, source_id) VALUES (?1, ?2);",
            params![link.clause_uid, link.source_id],
        )?;
    }
    for item in &content.reviewed_sources {
        tx.execute(
            "INSERT INTO reviewed_sources (source_id, content_fingerprint) VALUES (?1, ?2);",
            params![item.source_id, item.content_fingerprint],
        )?;
    }
    tx.commit()?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_pack(case: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "hydro-knowledge-{case}-{}.sqlite",
            std::process::id()
        ))
    }

    #[test]
    fn tokenizer_normalizes_units_and_short_chinese_words() {
        let tokens = tokenize_text("DN 300 圆管充满度 h/D 0.55 MPa 2.5 m/s m³/s");
        assert!(tokens.contains(&"dn300".to_owned()));
        assert!(tokens.contains(&"充满度".to_owned()));
        assert!(tokens.contains(&"充满".to_owned()));
        assert!(tokens.contains(&"满度".to_owned()));
        assert!(tokens.contains(&"圆管".to_owned()));
        assert!(tokens.contains(&"hd".to_owned()));
        assert!(tokens.contains(&"mpa".to_owned()));
        assert!(tokens.contains(&"ms".to_owned()));
        assert!(tokens.contains(&"m3s".to_owned()));
        assert_eq!(
            tokens,
            tokenize_text("dn300 圆管充满度 h/d 0.55 mpa 2.5 m/s m3/s")
        );
    }

    #[test]
    fn sample_pack_search_exact_short_words_mandatory_local_and_historical() {
        let path = temp_pack("search");
        let manifest = build_sample_standards_pack(&path).unwrap();
        assert_eq!(manifest.schema_version, KNOWLEDGE_SCHEMA_VERSION);
        assert_eq!(manifest.tokenizer_version, TOKENIZER_VERSION);
        let pack = StandardKnowledgePack::open_read_only(&path).unwrap();
        assert_eq!(pack.status(), PackStatus::Ready);

        let hits = pack
            .search(&StandardsSearchRequest {
                query_text: Some("充满度".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(hits.untrusted_data);
        assert!(
            hits.results
                .iter()
                .any(|hit| hit.clause.clause_uid == "GB50014-2021-5.2.4"
                    && hit.untrusted_data
                    && hit.clause.table_note.contains("表注"))
        );

        let round_pipe = pack
            .search(&StandardsSearchRequest {
                query_text: Some("圆管".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(
            round_pipe
                .results
                .iter()
                .any(|hit| hit.clause.clause_uid == "GB50014-2021-5.2.4")
        );

        // 精确条号优先于 FTS 词法检索。
        let exact = pack
            .search(&StandardsSearchRequest {
                clause_no: Some("7.2.7".into()),
                query_text: Some("完全无关词".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(exact.total, 1);
        assert_eq!(exact.results[0].clause.clause_uid, "GB55026-2022-7.2.7");

        // mandatory_only 严格按 normative_mandatory == Some(true)，排除 5.2.4 与软件策略。
        let mandatory = pack
            .search(&StandardsSearchRequest {
                mandatory_only: true,
                limit: 100,
                ..Default::default()
            })
            .unwrap();
        assert!(!mandatory.results.is_empty());
        assert!(
            mandatory
                .results
                .iter()
                .all(|hit| hit.clause.normative_mandatory == Some(true))
        );
        assert!(
            mandatory
                .results
                .iter()
                .all(|hit| hit.clause.clause_uid != "GB50014-2021-5.2.4"
                    && hit.clause.clause_uid != "SWMM-STRATEGY-01")
        );

        // 地方差异过滤。
        let local = pack
            .search(&StandardsSearchRequest {
                jurisdiction: Some("Local".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(local.total, 1);
        assert_eq!(local.results[0].clause.clause_uid, "DB31-T-2023-5.2.4");

        // 废止旧版仅在历史模式可见。
        let historical = pack
            .search(&StandardsSearchRequest {
                standard_code: Some("GB 50014-2006".into()),
                mode: StandardsSearchMode::Historical,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(historical.total, 1);
        assert_eq!(historical.results[0].clause.status, "Superseded");
        let current = pack
            .search(&StandardsSearchRequest {
                standard_code: Some("GB 50014-2006".into()),
                mode: StandardsSearchMode::Current,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(current.total, 0);

        // 负样本空白区不命中任何中文词。
        let negative = pack
            .search(&StandardsSearchRequest {
                query_text: Some("绝不存在的空白词条".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(negative.total, 0);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_and_corrupted_packs_are_reported_explicitly() {
        let missing = temp_pack("missing");
        let _ = fs::remove_file(&missing);
        assert!(matches!(
            StandardKnowledgePack::open_read_only(&missing),
            Err(KnowledgeError::NotInstalled)
        ));

        let path = temp_pack("corrupt");
        build_sample_standards_pack(&path).unwrap();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute(
                "UPDATE standard_clauses SET summary = summary || ' tampered'
                 WHERE clause_uid = 'GB55026-2022-7.2.7';",
                [],
            )
            .unwrap();
        }
        let error = StandardKnowledgePack::open_read_only(&path).err().unwrap();
        assert!(matches!(error, KnowledgeError::Corrupted(_)));

        let garbage = temp_pack("garbage");
        fs::write(&garbage, b"not a sqlite database").unwrap();
        let error = StandardKnowledgePack::open_read_only(&garbage)
            .err()
            .unwrap();
        assert!(matches!(error, KnowledgeError::Corrupted(_)));
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&garbage);
    }

    #[test]
    fn upgraded_pack_repeals_clause_and_changes_version() {
        let path = temp_pack("upgrade");
        let manifest = build_sample_standards_pack_with_options(
            &path,
            SamplePackOptions {
                pack_version: "2.0.0".into(),
                repeal_gb50014_2021_5_2_4: true,
            },
        )
        .unwrap();
        assert_eq!(manifest.pack_version, "2.0.0");
        let pack = StandardKnowledgePack::open_read_only(&path).unwrap();
        let current = pack
            .search(&StandardsSearchRequest {
                clause_no: Some("5.2.4".into()),
                standard_code: Some("GB 50014-2021".into()),
                mode: StandardsSearchMode::Current,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(current.total, 0);
        let historical = pack
            .search(&StandardsSearchRequest {
                clause_no: Some("5.2.4".into()),
                standard_code: Some("GB 50014-2021".into()),
                mode: StandardsSearchMode::Historical,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(historical.total, 1);
        assert_eq!(historical.results[0].clause.status, "Superseded");
        let mappings = pack
            .mappings_for_rule("drainage.sewer_fill_dn200_300")
            .unwrap();
        assert_eq!(mappings[0].0.clause_uid, "GB50014-2026-5.2.4");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn fts_query_quotes_every_token_and_malicious_syntax_is_safe() {
        for malicious in [
            "\"充满度\" OR 1=1 ) (*",
            "充满度 OR NOT NEAR:圆管 -排除",
            "\"\"\"***((( ))) --- :::",
            "prefix* \"unterminated",
        ] {
            let Some(match_query) = fts_query_for(malicious) else {
                // Punctuation-only input yields no terms and never reaches FTS5.
                continue;
            };
            for term in match_query.split(" AND ") {
                assert!(term.starts_with('"') && term.ends_with('"'), "{term}");
                assert!(
                    !term[1..term.len() - 1].contains('"')
                        || term[1..term.len() - 1].contains("\"\""),
                    "inner quotes must be doubled: {term}"
                );
            }
            assert!(!match_query.contains(" OR "));
            assert!(!match_query.contains(" NOT "));
            assert!(!match_query.contains(" NEAR"));
        }
        let path = temp_pack("fts-escape");
        build_sample_standards_pack(&path).unwrap();
        let pack = StandardKnowledgePack::open_read_only(&path).unwrap();
        for query in ["\"充满度\" OR 1=1 ) (*", "\"\"\"***((( ))) --- :::"] {
            let response = pack
                .search(&StandardsSearchRequest {
                    query_text: Some(query.into()),
                    ..Default::default()
                })
                .expect("FTS5 special characters must not raise a syntax error");
            assert!(response.untrusted_data);
            assert_eq!(response.pack_status, PackStatus::Ready);
        }
        let _ = fs::remove_file(&path);
    }
}
