//! Phase 0D5 project evidence application service.
//!
//! All structured project evidence is validated, reviewed and audited on the
//! server. Original document bytes are only hashed with BLAKE3 and are never
//! written to disk. Every mutation is append-only and revision-checked inside a
//! SQLite transaction; reads rebuild the domain [`ReviewQueue`] and its audit
//! chain from persisted events so restarted workspaces reproduce identical
//! views. This module never modifies models, rule sets or evaluation
//! sufficiency.

use super::{AppError, Result, WorkspaceService};
use crate::storage::StorageError;
use crate::storage::evidence::EvidenceEventRecord;
use hydro_domain::project_evidence::{
    AuditAction, DEFAULT_CONFIDENCE_THRESHOLD, EvidenceItem, EvidencePayload, EvidenceSource,
    INGEST_AUDIT_NOTE, PageTableRef, ReviewFlag, ReviewQueue, ReviewStatus, validate_iso_date,
    validate_text_chars,
};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum original document size accepted by `source_hex` (768 KiB).
pub const MAX_EVIDENCE_SOURCE_BYTES: usize = 768 * 1024;
fn current_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Converts Unix seconds to a civil UTC date (`YYYY-MM-DD`) using the
/// proleptic Gregorian calendar, matching the browser's UTC ISO date.
fn utc_date_from_unix_seconds(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

fn current_utc_date() -> String {
    utc_date_from_unix_seconds(current_unix_seconds())
}

/// Serializable project evidence view returned by all evidence methods.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceView {
    pub project_id: String,
    pub revision: u64,
    pub entries: Vec<EvidenceEntry>,
}

/// One evidence entry with its current review state, flags and fingerprint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceEntry {
    pub item: EvidenceItem,
    pub status: ReviewStatus,
    pub flags: Vec<ReviewFlag>,
    pub fingerprint: String,
}

/// Strict import request. Unknown top-level fields are rejected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceImport {
    pub project_id: String,
    pub expected_revision: u64,
    pub evidence_id: String,
    pub file_name: String,
    /// Lowercase hex encoding of the original document bytes (1..=768 KiB).
    pub source_hex: String,
    pub locator: PageTableRef,
    pub base_date: String,
    pub raw_value: String,
    pub confidence: f64,
    pub payload: EvidencePayload,
}

/// Strict review request. `decision` is exactly `confirm` or `reject`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceReview {
    pub project_id: String,
    pub expected_revision: u64,
    pub evidence_id: String,
    pub fingerprint: String,
    pub reviewer: String,
    pub reviewed_on: String,
    pub note: String,
    pub decision: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredReviewEvent {
    reviewer: String,
    reviewed_on: String,
    note: String,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::InvalidInput(message.into())
}

fn corrupt(message: impl Into<String>) -> AppError {
    AppError::Storage(StorageError::InvalidData(message.into()))
}

fn map_storage_error(error: StorageError) -> AppError {
    match error {
        StorageError::EvidenceRevisionConflict { expected, actual } => AppError::Conflict(format!(
            "project evidence revision changed from {expected} to {actual}"
        )),
        StorageError::NotFound(what) => AppError::NotFound(what),
        other => AppError::Storage(other),
    }
}

fn validate_identifier(label: &str, value: &str) -> Result<()> {
    if value.is_empty() || value.trim() != value {
        return Err(invalid(format!("{label} 不能为空或包含首尾空白")));
    }
    if value.len() > 128 {
        return Err(invalid(format!("{label} 过长（最多 128 字节）")));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid(format!("{label} 不得包含空白或控制字符")));
    }
    Ok(())
}

fn validate_file_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name != name.trim() {
        return Err(invalid("文件名不能为空或包含首尾空白"));
    }
    if name.len() > 500 {
        return Err(invalid("文件名过长（最多 500 字节）"));
    }
    if name.chars().any(char::is_control) {
        return Err(invalid("文件名不得包含控制字符"));
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(invalid("文件名不得包含路径分隔符或相对路径"));
    }
    Ok(())
}

fn is_blake3_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn decode_source_hex(hex: &str) -> Result<Vec<u8>> {
    if hex.is_empty() {
        return Err(invalid("source_hex 不能为空"));
    }
    if !hex.len().is_multiple_of(2) {
        return Err(invalid("source_hex 长度必须为偶数"));
    }
    let byte_len = hex.len() / 2;
    if byte_len == 0 || byte_len > MAX_EVIDENCE_SOURCE_BYTES {
        return Err(invalid(format!(
            "原件大小 {byte_len} 字节超出 1..={MAX_EVIDENCE_SOURCE_BYTES} 字节限制"
        )));
    }
    let bytes = hex.as_bytes();
    let mut decoded = Vec::with_capacity(byte_len);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0]).ok_or_else(|| invalid("source_hex 必须为小写十六进制编码"))?;
        let lo = hex_nibble(pair[1]).ok_or_else(|| invalid("source_hex 必须为小写十六进制编码"))?;
        decoded.push((hi << 4) | lo);
    }
    Ok(decoded)
}

fn validate_import_request(request: &EvidenceImport, today: &str) -> Result<EvidenceItem> {
    validate_identifier("项目编号", &request.project_id)?;
    validate_identifier("证据编号", &request.evidence_id)?;
    validate_file_name(&request.file_name)?;
    let bytes = decode_source_hex(&request.source_hex)?;
    request
        .locator
        .validate()
        .map_err(|error| invalid(format!("定位信息非法: {error}")))?;
    validate_iso_date(&request.base_date)
        .map_err(|error| invalid(format!("资料基准日非法: {error}")))?;
    if request.base_date.as_str() > today {
        return Err(invalid(format!(
            "资料基准日 {} 不得晚于当前 UTC 日期 {today}",
            request.base_date
        )));
    }
    if request.raw_value.len() > 8000 {
        return Err(invalid("原值文本不得超过 8000 字节"));
    }
    if request.raw_value.trim().is_empty() {
        return Err(invalid("原值文本不能为空"));
    }
    validate_text_chars("原值文本", &request.raw_value, true).map_err(invalid)?;
    if !request.confidence.is_finite() || !(0.0..=1.0).contains(&request.confidence) {
        return Err(invalid(format!(
            "置信度越域: {:?}（要求 0..=1 有限数）",
            request.confidence
        )));
    }
    request
        .payload
        .validate()
        .map_err(|error| invalid(format!("结构化资料内容非法: {error}")))?;
    let source = EvidenceSource::from_bytes(request.file_name.clone(), &bytes)
        .map_err(|error| invalid(format!("来源信息非法: {error}")))?;
    EvidenceItem::new(
        request.evidence_id.clone(),
        request.project_id.clone(),
        source,
        request.locator.clone(),
        request.base_date.clone(),
        request.raw_value.clone(),
        request.confidence,
        request.payload.clone(),
    )
    .map_err(|error| invalid(format!("证据条目非法: {error}")))
}

fn normalize_reviewer(raw: &str) -> Result<String> {
    if raw.len() > 1000 {
        return Err(invalid("复核人不得过长"));
    }
    validate_text_chars("复核人", raw, false).map_err(invalid)?;
    let reviewer = raw.trim();
    if reviewer.is_empty() || reviewer.len() > 200 {
        return Err(invalid("复核人不能为空且不得超过 200 字节"));
    }
    Ok(reviewer.to_owned())
}

fn normalize_note(raw: &str) -> Result<String> {
    if raw.len() > 4000 {
        return Err(invalid("复核说明不得超过 4000 字节"));
    }
    validate_text_chars("复核说明", raw, true).map_err(invalid)?;
    let note = raw.trim();
    if note.is_empty() {
        return Err(invalid("复核说明不能为空"));
    }
    Ok(note.to_owned())
}

fn validate_review_request(
    request: &EvidenceReview,
    today: &str,
) -> Result<(String, String, String, &'static str)> {
    validate_identifier("项目编号", &request.project_id)?;
    validate_identifier("证据编号", &request.evidence_id)?;
    if !is_blake3_hex(&request.fingerprint) {
        return Err(invalid("证据指纹必须为 64 位小写十六进制 BLAKE3 摘要"));
    }
    let reviewer = normalize_reviewer(&request.reviewer)?;
    validate_iso_date(&request.reviewed_on)
        .map_err(|error| invalid(format!("复核日期非法: {error}")))?;
    if request.reviewed_on.as_str() > today {
        return Err(invalid(format!(
            "复核日期 {} 不得晚于当前 UTC 日期 {today}",
            request.reviewed_on
        )));
    }
    let note = normalize_note(&request.note)?;
    let action = match request.decision.as_str() {
        "confirm" => "confirm",
        "reject" => "reject",
        _ => {
            return Err(invalid(format!(
                "复核决定必须为 confirm 或 reject，实际为 {:?}",
                request.decision
            )));
        }
    };
    Ok((reviewer, request.reviewed_on.clone(), note, action))
}

fn replay_project_evidence(
    project_id: &str,
    events: &[EvidenceEventRecord],
    today: &str,
) -> Result<(ReviewQueue, Vec<String>, u64)> {
    let mut queue = ReviewQueue::new(project_id, today, DEFAULT_CONFIDENCE_THRESHOLD)
        .map_err(|error| corrupt(format!("无法重建证据复核队列: {error}")))?;
    let mut ordered_ids = Vec::new();
    let mut revision = 0u64;
    for event in events {
        if event.project_id != project_id || event.revision != revision + 1 {
            return Err(corrupt("持久化证据事件的项目或修订号不连续".to_owned()));
        }
        if event.created_at <= 0 {
            return Err(corrupt("持久化证据事件时间戳非法".to_owned()));
        }
        let event_date = utc_date_from_unix_seconds(event.created_at);
        let stored_flags: Vec<ReviewFlag> = serde_json::from_str(&event.flags_json)
            .map_err(|error| corrupt(format!("持久化复核标记无法解析: {error}")))?;
        match event.action.as_str() {
            "import" => {
                let item: EvidenceItem = serde_json::from_str(&event.request_json)
                    .map_err(|error| corrupt(format!("持久化证据条目无法解析: {error}")))?;
                if item.project_id != project_id
                    || item.evidence_id != event.evidence_id
                    || !item.audit.is_empty()
                {
                    return Err(corrupt("持久化导入事件与条目内容不一致".to_owned()));
                }
                item.validate()
                    .map_err(|error| corrupt(format!("持久化证据条目非法: {error}")))?;
                if queue.item(&event.evidence_id).is_some() {
                    return Err(corrupt(format!(
                        "持久化证据编号重复: {}",
                        event.evidence_id
                    )));
                }
                queue
                    .ingest_at(item, &event_date)
                    .map_err(|error| corrupt(format!("持久化导入事件被拒绝: {error}")))?;
                let stored_item = queue
                    .item(&event.evidence_id)
                    .ok_or_else(|| corrupt("持久化导入条目缺失".to_owned()))?;
                let fingerprint = stored_item
                    .fingerprint()
                    .map_err(|error| corrupt(format!("无法计算持久化条目指纹: {error}")))?;
                if fingerprint != event.fingerprint {
                    return Err(corrupt("持久化证据指纹与条目内容不一致".to_owned()));
                }
                let current_flags = queue
                    .flags(&event.evidence_id)
                    .ok_or_else(|| corrupt("持久化条目复核标记缺失".to_owned()))?;
                if current_flags != stored_flags {
                    return Err(corrupt("持久化证据标记与重算结果不一致".to_owned()));
                }
                if stored_item.audit.len() != 1
                    || stored_item.audit[0].seq != 1
                    || stored_item.audit[0].action != AuditAction::Ingested
                    || stored_item.audit[0].actor != "system:import"
                    || stored_item.audit[0].on != event_date
                    || stored_item.audit[0].note != INGEST_AUDIT_NOTE
                    || stored_item.audit[0].fingerprint != event.fingerprint
                    || stored_item.audit[0].flags != stored_flags
                {
                    return Err(corrupt("持久化导入审计记录不一致".to_owned()));
                }
                ordered_ids.push(event.evidence_id.clone());
            }
            "confirm" | "reject" => {
                let payload: StoredReviewEvent = serde_json::from_str(&event.request_json)
                    .map_err(|error| corrupt(format!("持久化复核事件无法解析: {error}")))?;
                if payload.reviewer.trim() != payload.reviewer
                    || payload.reviewer.is_empty()
                    || payload.reviewer.len() > 200
                {
                    return Err(corrupt("持久化复核人非法".to_owned()));
                }
                validate_text_chars("复核人", &payload.reviewer, false)
                    .map_err(|error| corrupt(format!("持久化复核人非法: {error}")))?;
                validate_iso_date(&payload.reviewed_on)
                    .map_err(|error| corrupt(format!("持久化复核日期非法: {error}")))?;
                if payload.reviewed_on.as_str() > event_date.as_str() {
                    return Err(corrupt("持久化复核日期晚于事件日期".to_owned()));
                }
                if payload.note.trim() != payload.note
                    || payload.note.is_empty()
                    || payload.note.len() > 4000
                {
                    return Err(corrupt("持久化复核说明非法".to_owned()));
                }
                validate_text_chars("复核说明", &payload.note, true)
                    .map_err(|error| corrupt(format!("持久化复核说明非法: {error}")))?;
                let item = queue
                    .item(&event.evidence_id)
                    .ok_or_else(|| corrupt(format!("复核目标证据不存在: {}", event.evidence_id)))?;
                let fingerprint = item
                    .fingerprint()
                    .map_err(|error| corrupt(format!("无法计算复核目标指纹: {error}")))?;
                if fingerprint != event.fingerprint {
                    return Err(corrupt("持久化复核指纹与目标条目不一致".to_owned()));
                }
                let status = queue
                    .status(&event.evidence_id)
                    .ok_or_else(|| corrupt("复核目标证据状态缺失".to_owned()))?;
                if status != ReviewStatus::Pending {
                    return Err(corrupt("持久化复核事件针对非待复核条目".to_owned()));
                }
                let flags_before = queue
                    .flags(&event.evidence_id)
                    .ok_or_else(|| corrupt("复核目标证据标记缺失".to_owned()))?;
                if flags_before != stored_flags {
                    return Err(corrupt("持久化复核标记与重算结果不一致".to_owned()));
                }
                if event.action == "confirm" {
                    queue
                        .confirm(
                            &event.evidence_id,
                            &payload.reviewer,
                            &payload.reviewed_on,
                            &payload.note,
                        )
                        .map_err(|error| corrupt(format!("持久化确认事件被拒绝: {error}")))?;
                } else {
                    queue
                        .reject(
                            &event.evidence_id,
                            &payload.reviewer,
                            &payload.reviewed_on,
                            &payload.note,
                        )
                        .map_err(|error| corrupt(format!("持久化驳回事件被拒绝: {error}")))?;
                }
                let updated = queue
                    .item(&event.evidence_id)
                    .ok_or_else(|| corrupt("复核后证据条目缺失".to_owned()))?;
                let expected_action = if event.action == "confirm" {
                    AuditAction::Confirmed
                } else {
                    AuditAction::Rejected
                };
                if updated.audit.len() != 2 {
                    return Err(corrupt("持久化证据审计链长度异常".to_owned()));
                }
                let last = &updated.audit[1];
                if last.seq != 2
                    || last.action != expected_action
                    || last.actor != payload.reviewer
                    || last.on != payload.reviewed_on
                    || last.note != payload.note
                    || last.flags != stored_flags
                    || last.fingerprint != event.fingerprint
                {
                    return Err(corrupt("持久化复核审计记录不一致".to_owned()));
                }
            }
            other => {
                return Err(corrupt(format!("未知的持久化证据动作: {other}")));
            }
        }
        revision = event.revision;
    }
    Ok((queue, ordered_ids, revision))
}

fn build_view(
    project_id: &str,
    revision: u64,
    queue: &ReviewQueue,
    ordered_ids: &[String],
) -> Result<EvidenceView> {
    let mut entries = Vec::with_capacity(ordered_ids.len());
    for evidence_id in ordered_ids {
        let item = queue
            .item(evidence_id)
            .ok_or_else(|| corrupt(format!("证据条目缺失: {evidence_id}")))?
            .clone();
        let status = queue
            .status(evidence_id)
            .ok_or_else(|| corrupt(format!("证据状态缺失: {evidence_id}")))?;
        let flags = queue
            .flags(evidence_id)
            .ok_or_else(|| corrupt(format!("证据标记缺失: {evidence_id}")))?;
        let fingerprint = item
            .fingerprint()
            .map_err(|error| corrupt(format!("无法计算证据指纹: {error}")))?;
        entries.push(EvidenceEntry {
            item,
            status,
            flags,
            fingerprint,
        });
    }
    Ok(EvidenceView {
        project_id: project_id.to_owned(),
        revision,
        entries,
    })
}

impl WorkspaceService {
    /// Lists all project evidence entries and the current evidence revision.
    pub fn list_project_evidence(&self, project_id: &str) -> Result<EvidenceView> {
        validate_identifier("项目编号", project_id)?;
        let today = current_utc_date();
        let events = {
            let store = self.lock_store()?;
            if store.get_project(project_id)?.is_none() {
                return Err(AppError::NotFound(format!("project {project_id}")));
            }
            store.list_evidence_events(project_id, None)?
        };
        let (queue, ordered_ids, revision) = replay_project_evidence(project_id, &events, &today)?;
        build_view(project_id, revision, &queue, &ordered_ids)
    }

    /// Imports one structured evidence item. Original bytes are only hashed
    /// with BLAKE3 and are never persisted.
    pub fn import_project_evidence(&self, request: &EvidenceImport) -> Result<EvidenceView> {
        let now = current_unix_seconds();
        let today = utc_date_from_unix_seconds(now);
        let item = validate_import_request(request, &today)?;
        let events = {
            let store = self.lock_store()?;
            if store.get_project(&request.project_id)?.is_none() {
                return Err(AppError::NotFound(format!(
                    "project {}",
                    request.project_id
                )));
            }
            store.list_evidence_events(&request.project_id, None)?
        };
        let (mut queue, mut ordered_ids, revision) =
            replay_project_evidence(&request.project_id, &events, &today)?;
        if request.expected_revision != revision {
            return Err(AppError::Conflict(format!(
                "project evidence revision changed from {} to {revision}",
                request.expected_revision
            )));
        }
        if queue.item(&item.evidence_id).is_some() {
            return Err(AppError::Conflict(format!(
                "证据编号重复: {}",
                item.evidence_id
            )));
        }
        let request_json = serde_json::to_string(&item)?;
        queue
            .ingest_at(item.clone(), &today)
            .map_err(|error| invalid(format!("导入证据被拒绝: {error}")))?;
        let stored_item = queue
            .item(&item.evidence_id)
            .ok_or_else(|| corrupt("导入后证据条目缺失".to_owned()))?;
        let fingerprint = stored_item
            .fingerprint()
            .map_err(|error| corrupt(format!("无法计算证据指纹: {error}")))?;
        let flags = queue
            .flags(&item.evidence_id)
            .ok_or_else(|| corrupt("导入后证据标记缺失".to_owned()))?;
        let new_revision = {
            let mut store = self.lock_store()?;
            store
                .append_evidence_event(
                    &request.project_id,
                    request.expected_revision,
                    "import",
                    &item.evidence_id,
                    &request_json,
                    &fingerprint,
                    &flags,
                    now,
                )
                .map_err(map_storage_error)?
        };
        ordered_ids.push(item.evidence_id.clone());
        build_view(&request.project_id, new_revision, &queue, &ordered_ids)
    }

    /// Confirms or rejects one pending evidence item. Fingerprints prevent
    /// stale reviews and each item can be reviewed only once.
    pub fn review_project_evidence(&self, request: &EvidenceReview) -> Result<EvidenceView> {
        let now = current_unix_seconds();
        let today = utc_date_from_unix_seconds(now);
        let (reviewer, reviewed_on, note, action) = validate_review_request(request, &today)?;
        let events = {
            let store = self.lock_store()?;
            if store.get_project(&request.project_id)?.is_none() {
                return Err(AppError::NotFound(format!(
                    "project {}",
                    request.project_id
                )));
            }
            store.list_evidence_events(&request.project_id, None)?
        };
        let (mut queue, ordered_ids, revision) =
            replay_project_evidence(&request.project_id, &events, &today)?;
        if request.expected_revision != revision {
            return Err(AppError::Conflict(format!(
                "project evidence revision changed from {} to {revision}",
                request.expected_revision
            )));
        }
        let item = queue
            .item(&request.evidence_id)
            .ok_or_else(|| AppError::NotFound(format!("evidence {}", request.evidence_id)))?;
        let status = queue
            .status(&request.evidence_id)
            .ok_or_else(|| AppError::NotFound(format!("evidence {}", request.evidence_id)))?;
        if status != ReviewStatus::Pending {
            return Err(AppError::Conflict(format!(
                "证据 {} 当前状态为 {status:?}，不可重复复核",
                request.evidence_id
            )));
        }
        let fingerprint = item
            .fingerprint()
            .map_err(|error| corrupt(format!("无法计算证据指纹: {error}")))?;
        if fingerprint != request.fingerprint {
            return Err(AppError::Conflict(format!(
                "证据 {} 指纹已过期或不匹配",
                request.evidence_id
            )));
        }
        if reviewed_on < item.base_date {
            return Err(invalid(format!(
                "复核日期 {reviewed_on} 早于资料基准日 {}",
                item.base_date
            )));
        }
        let flags = queue
            .flags(&request.evidence_id)
            .ok_or_else(|| corrupt("复核目标证据标记缺失".to_owned()))?;
        match action {
            "confirm" => {
                queue
                    .confirm(&request.evidence_id, &reviewer, &reviewed_on, &note)
                    .map_err(|error| invalid(format!("确认证据被拒绝: {error}")))?;
            }
            "reject" => {
                queue
                    .reject(&request.evidence_id, &reviewer, &reviewed_on, &note)
                    .map_err(|error| invalid(format!("驳回证据被拒绝: {error}")))?;
            }
            _ => unreachable!(),
        }
        let request_json = serde_json::to_string(&StoredReviewEvent {
            reviewer,
            reviewed_on,
            note,
        })?;
        let new_revision = {
            let mut store = self.lock_store()?;
            store
                .append_evidence_event(
                    &request.project_id,
                    request.expected_revision,
                    action,
                    &request.evidence_id,
                    &request_json,
                    &fingerprint,
                    &flags,
                    now,
                )
                .map_err(map_storage_error)?
        };
        build_view(&request.project_id, new_revision, &queue, &ordered_ids)
    }

    /// Returns the evidence snapshot frozen when `run_id` was created, or
    /// `None` when the run predates snapshots. The store lock is released
    /// before the view is rebuilt/returned.
    pub fn project_evidence_for_run(
        &self,
        project_id: &str,
        run_id: &str,
    ) -> Result<Option<EvidenceView>> {
        validate_identifier("项目编号", project_id)?;
        validate_identifier("运行编号", run_id)?;
        let (events, revision) = {
            let store = self.lock_store()?;
            if store.get_project(project_id)?.is_none() {
                return Err(AppError::NotFound(format!("project {project_id}")));
            }
            let Some(revision) = store
                .evidence_snapshot_for_run(project_id, run_id)
                .map_err(map_storage_error)?
            else {
                return Ok(None);
            };
            let events = store.list_evidence_events(project_id, Some(revision))?;
            (events, revision)
        };
        let today = current_utc_date();
        let (queue, ordered_ids, replayed_revision) =
            replay_project_evidence(project_id, &events, &today)?;
        if replayed_revision != revision {
            return Err(corrupt(format!(
                "运行证据快照修订号 {revision} 与重放结果 {replayed_revision} 不一致"
            )));
        }
        let view = build_view(project_id, revision, &queue, &ordered_ids)?;
        Ok(Some(view))
    }
}
