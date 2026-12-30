"""Structured text/table import with page-table and formula proofreading."""

import csv
import json
import math
from pathlib import Path

from .formula import FormulaError, check_formula
from .registry import (
    is_formally_citable_source,
    is_synthetic_source,
    registry_by_id,
)

CLAUSE_FIELDS = [
    "clause_uid",
    "standard_code",
    "edition",
    "clause_no",
    "title",
    "summary",
    "explanation_summary",
    "table_note",
    "jurisdiction",
    "effective_from",
    "effective_until",
    "status",
    "superseded_by",
    "normative_mandatory",
    "source_category",
    "verification_status",
    "source_page",
    "authorization_scope",
    "authority_source",
]

VALUE_KINDS = {
    "normative_limit",
    "reference_value",
    "local_difference",
    "project_reference",
    "software_strategy",
    "table_note",
    "explanation",
}
NUMERIC_VALUE_KINDS = {
    "normative_limit",
    "reference_value",
    "local_difference",
    "project_reference",
    "software_strategy",
}
ALLOWED_MAPPING_STATUS = {
    "verified",
    "project_reference",
    "software_strategy",
    "pending_review",
}


class ImportFailure(Exception):
    pass


def _strip_comment_lines(text):
    lines = []
    for raw in text.splitlines():
        if raw.lstrip().startswith("#"):
            continue
        lines.append(raw)
    return lines


def read_table(path):
    text = Path(path).read_text(encoding="utf-8-sig")
    lines = [line for line in text.splitlines() if line.strip()]
    # Allow leading comment lines before the header.
    header_index = None
    for index, line in enumerate(lines):
        if not line.lstrip().startswith("#"):
            header_index = index
            break
    if header_index is None:
        return []
    header = lines[header_index]
    delimiter = "\t" if "\t" in header else ","
    reader = csv.reader(lines[header_index:], delimiter=delimiter)
    rows = list(reader)
    if not rows:
        return []
    columns = [column.strip() for column in rows[0]]
    records = []
    for row in rows[1:]:
        if not row or all(not cell.strip() for cell in row):
            continue
        if row[0].lstrip().startswith("#"):
            continue
        record = {}
        for index, column in enumerate(columns):
            record[column] = row[index].strip() if index < len(row) else ""
        records.append(record)
    return records


def read_structured_text(path):
    """Parse `[section]` blocks with `key: value` or `key: |` multiline values."""
    text = Path(path).read_text(encoding="utf-8-sig")
    sections = {}
    current_section = None
    current_record = None
    multiline_key = None
    multiline_lines = []

    def flush_multiline():
        nonlocal multiline_key, multiline_lines
        if multiline_key is not None and current_record is not None:
            current_record[multiline_key] = "\n".join(multiline_lines).strip()
        multiline_key = None
        multiline_lines = []

    for raw in text.splitlines():
        line = raw.rstrip("\r")
        stripped = line.strip()
        if multiline_key is not None:
            if line.startswith("  ") or line.startswith("\t"):
                multiline_lines.append(line.strip())
                continue
            flush_multiline()
        if not stripped or stripped.startswith("#"):
            continue
        if stripped.startswith("[") and stripped.endswith("]"):
            name = stripped[1:-1].strip()
            if name.startswith("/"):
                if current_record is not None and current_section is not None:
                    sections.setdefault(current_section, []).append(
                        current_record
                    )
                current_record = None
                current_section = None
            else:
                if current_record is not None and current_section is not None:
                    sections.setdefault(current_section, []).append(
                        current_record
                    )
                current_section = name
                current_record = {}
            continue
        if current_record is None or ":" not in stripped:
            raise ImportFailure(f"invalid structured text line: {raw!r}")
        key, value = stripped.split(":", 1)
        key = key.strip()
        value = value.strip()
        if value == "|":
            multiline_key = key
            multiline_lines = []
        else:
            current_record[key] = value
    if multiline_key is not None:
        flush_multiline()
    if current_record is not None and current_section is not None:
        sections.setdefault(current_section, []).append(current_record)
    return sections


def load_input(path):
    if path is None:
        return None
    text = Path(path).read_text(encoding="utf-8-sig")
    first = ""
    for line in text.splitlines():
        if line.strip() and not line.lstrip().startswith("#"):
            first = line.strip()
            break
    if first.startswith("["):
        return ("structured", read_structured_text(path))
    return ("table", read_table(path))


def _records_for(sources, section, singular, section_aliases=()):
    if not sources:
        return []
    records = []
    for source in sources:
        kind, data = source
        if kind == "table":
            records.extend(data)
        else:
            for name in (section, singular, *section_aliases):
                records.extend(data.get(name, []))
    return records


def _parse_bool(value):
    if value is None:
        return None
    text = str(value).strip().lower()
    if text in ("", "none", "null", "unknown"):
        return None
    if text in ("true", "1", "yes", "y"):
        return True
    if text in ("false", "0", "no", "n"):
        return False
    raise ValueError(f"invalid boolean {value!r}")


def _none_if_empty(value):
    if value is None:
        return None
    text = str(value).strip()
    return text if text else None


def import_content(
    inputs, registry, report_extra=None, preloaded=None, authorization_map=None
):
    """Import structured tables/text into pack content with quarantine report.

    `inputs` maps section names (`pages`, `clauses`, `values`,
    `applicability`, `mappings`, `formulas`) to a path or list of paths.
    """
    report = {
        "quarantined": [],
        "formula_checks": [],
        "pages": {},
        "errors": [],
        "imported": {},
    }
    if report_extra:
        report.update(report_extra)
    registry_map = registry_by_id(registry)
    if authorization_map is None:
        authorization_map = {}

    def load_many(key):
        if preloaded is not None and key in preloaded:
            return []
        paths = (inputs or {}).get(key) or []
        if isinstance(paths, (str, Path)):
            paths = [paths]
        loaded = []
        for path in paths:
            if path:
                loaded.append(load_input(path))
        return loaded

    def get_records(key, singular, aliases=()):
        if preloaded is not None and key in preloaded:
            return list(preloaded[key])
        return _records_for(load_many(key), key, singular, aliases)

    # Page table: page_id -> mapping record.
    page_map = {}
    for row in get_records("pages", "page"):
        page_id = str(row.get("page_id", "")).strip()
        if not page_id:
            report["errors"].append("page row without page_id")
            continue
        if page_id in page_map:
            report["errors"].append(f"duplicate page_id {page_id}")
            continue
        page_map[page_id] = row
        report["pages"][page_id] = {
            "printed_page": row.get("printed_page", ""),
            "pdf_page": row.get("pdf_page", ""),
            "locator": row.get("locator", ""),
            "note": row.get("note", ""),
        }

    # Formulas are parsed first so a failed formula can quarantine its clause.
    bad_clause_reasons = {}
    formula_records = get_records("formulas", "formula")
    formulas_by_clause = {}
    for index, row in enumerate(formula_records):
        formula_id = str(row.get("formula_id", "")).strip() or f"formula-{index}"
        clause_uid = str(row.get("clause_uid", "")).strip()
        expression = str(row.get("expression", "")).strip()
        page_id = str(row.get("page_id", "")).strip()
        result = {
            "formula_id": formula_id,
            "clause_uid": clause_uid,
            "page_id": page_id,
            "ok": False,
        }
        if not clause_uid:
            result["reason"] = "formula row without clause_uid"
            report["formula_checks"].append(result)
            continue
        if page_id and page_id not in page_map:
            result["reason"] = f"missing page table entry {page_id}"
            report["formula_checks"].append(result)
            bad_clause_reasons.setdefault(clause_uid, []).append(result["reason"])
            continue
        try:
            expected = float(row.get("expected", ""))
            tolerance = float(row.get("tolerance", "0") or "0")
            variables = {}
            raw_variables = str(row.get("variables", "")).strip()
            if raw_variables:
                variables = json.loads(raw_variables)
                if not isinstance(variables, dict):
                    raise ValueError("variables must be a JSON object")
            check = check_formula(expression, expected, tolerance, variables)
            result.update(check)
            result["unit"] = row.get("unit", "")
            result["note"] = row.get("note", "")
            if not check["ok"]:
                result["reason"] = "formula proofreading mismatch"
                bad_clause_reasons.setdefault(clause_uid, []).append(
                    result["reason"]
                )
        except (ValueError, FormulaError, json.JSONDecodeError) as error:
            result["reason"] = f"formula proofreading failed: {error}"
            bad_clause_reasons.setdefault(clause_uid, []).append(result["reason"])
        report["formula_checks"].append(result)
        formulas_by_clause.setdefault(clause_uid, []).append(result)

    def quarantine(kind, identifier, reason, row=None):
        item = {"kind": kind, "id": identifier, "reason": reason}
        if row is not None:
            item["row"] = row
        report["quarantined"].append(item)

    clauses = []
    clause_sources = []
    seen_clause_uids = set()
    clause_rows = get_records("clauses", "clause")
    for index, row in enumerate(clause_rows):
        clause_uid = str(row.get("clause_uid", "")).strip()
        if not clause_uid:
            quarantine("clause", f"row-{index}", "missing clause_uid", row)
            continue
        if clause_uid in seen_clause_uids:
            quarantine("clause", clause_uid, "duplicate clause_uid", row)
            continue
        seen_clause_uids.add(clause_uid)
        if clause_uid in bad_clause_reasons:
            quarantine(
                "clause",
                clause_uid,
                "; ".join(bad_clause_reasons[clause_uid]),
                row,
            )
            continue
        page_id = str(row.get("page_id", "")).strip()
        if page_id and page_id not in page_map:
            quarantine(
                "clause",
                clause_uid,
                f"missing page table entry {page_id}",
                row,
            )
            continue
        missing_core = [
            field
            for field in ("standard_code", "edition", "clause_no")
            if not str(row.get(field, "")).strip()
        ]
        if missing_core:
            quarantine(
                "clause",
                clause_uid,
                "missing core fields: " + ", ".join(missing_core),
                row,
            )
            continue
        source_page = str(row.get("source_page", "")).strip()
        if not source_page and page_id:
            page = page_map[page_id]
            source_page = page.get("locator") or page.get("printed_page", "")
        try:
            normative_mandatory = _parse_bool(row.get("normative_mandatory"))
        except ValueError as error:
            quarantine("clause", clause_uid, str(error), row)
            continue
        status = str(row.get("status", "")).strip() or "Active"
        verification_status = (
            str(row.get("verification_status", "")).strip() or "PendingReview"
        )
        source_category = (
            str(row.get("source_category", "")).strip() or "StandardClause"
        )
        authorization_scope = str(
            row.get("authorization_scope", "")
        ).strip()
        authority_source = str(row.get("authority_source", "")).strip()
        if not authorization_scope or not authority_source or not source_page:
            quarantine(
                "clause",
                clause_uid,
                "missing authorization scope, authority source or source page",
                row,
            )
            continue
        jurisdiction = str(row.get("jurisdiction", "")).strip() or "National"
        if jurisdiction.lower() == "synthetic":
            quarantine(
                "clause",
                clause_uid,
                "Synthetic sample is isolated from formal content",
                row,
            )
            continue
        source_id = str(row.get("source_id", "")).strip()
        if source_category == "StandardClause" and verification_status == "Verified":
            if not source_id:
                quarantine(
                    "clause",
                    clause_uid,
                    "verified standard clause lacks registered source evidence",
                    row,
                )
                continue
            source_entry = registry_map.get(source_id)
            if source_entry is None:
                quarantine(
                    "clause",
                    clause_uid,
                    f"source {source_id} is not registered",
                    row,
                )
                continue
            if is_synthetic_source(source_entry):
                quarantine(
                    "clause",
                    clause_uid,
                    f"source {source_id} is Synthetic-isolated and cannot back formal content",
                    row,
                )
                continue
            if not is_formally_citable_source(source_entry, authorization_map):
                quarantine(
                    "clause",
                    clause_uid,
                    f"source {source_id} lacks independent manual review authorization",
                    row,
                )
                continue
            clause_sources.append(
                {"clause_uid": clause_uid, "source_id": source_id}
            )
        elif source_id:
            source_entry = registry_map.get(source_id)
            if source_entry is None:
                quarantine(
                    "clause",
                    clause_uid,
                    f"source {source_id} is not registered",
                    row,
                )
                continue
            if not is_formally_citable_source(source_entry, authorization_map):
                quarantine(
                    "clause",
                    clause_uid,
                    f"source {source_id} lacks independent manual review authorization",
                    row,
                )
                continue
            clause_sources.append(
                {"clause_uid": clause_uid, "source_id": source_id}
            )
        effective_until = _none_if_empty(row.get("effective_until"))
        superseded_by = _none_if_empty(row.get("superseded_by"))
        clause = {
            "clause_uid": clause_uid,
            "standard_code": str(row.get("standard_code", "")).strip(),
            "edition": str(row.get("edition", "")).strip(),
            "clause_no": str(row.get("clause_no", "")).strip(),
            "title": str(row.get("title", "")).strip(),
            "summary": str(row.get("summary", "")).strip(),
            "explanation_summary": str(row.get("explanation_summary", "")).strip(),
            "table_note": str(row.get("table_note", "")).strip(),
            "jurisdiction": jurisdiction,
            "effective_from": str(row.get("effective_from", "")).strip(),
            "effective_until": effective_until,
            "status": status,
            "superseded_by": superseded_by,
            "normative_mandatory": normative_mandatory,
            "source_category": source_category,
            "verification_status": verification_status,
            "source_page": source_page,
            "authorization_scope": authorization_scope,
            "authority_source": authority_source,
        }
        clauses.append(clause)

    accepted = {clause["clause_uid"] for clause in clauses}

    # Values / notes / explanations distinction table.
    values = []
    seen_values = set()
    for row in get_records("values", "value"):
        clause_uid = str(row.get("clause_uid", "")).strip()
        if clause_uid not in accepted:
            quarantine(
                "value",
                str(row.get("value_key", "")),
                f"unknown or quarantined clause {clause_uid}",
                row,
            )
            continue
        page_id = str(row.get("page_id", "")).strip()
        if page_id and page_id not in page_map:
            quarantine(
                "value",
                str(row.get("value_key", "")),
                f"missing page table entry {page_id}",
                row,
            )
            continue
        value_key = str(row.get("value_key", "")).strip()
        value_text = str(row.get("value_text", "")).strip()
        unit = str(row.get("unit", "")).strip()
        value_kind = str(row.get("value_kind", "")).strip()
        source_page = str(row.get("source_page", "")).strip()
        if not source_page and page_id:
            page = page_map[page_id]
            source_page = page.get("locator") or page.get("printed_page", "")
        if not value_key or not value_text or value_kind not in VALUE_KINDS:
            quarantine(
                "value",
                value_key or "?",
                "missing value key/text or unsupported value_kind",
                row,
            )
            continue
        if value_kind in NUMERIC_VALUE_KINDS:
            try:
                numeric = float(value_text)
                if not math.isfinite(numeric):
                    raise ValueError("non-finite")
            except ValueError:
                quarantine(
                    "value",
                    value_key,
                    f"value_kind {value_kind} requires finite numeric value_text",
                    row,
                )
                continue
            if not unit:
                quarantine(
                    "value",
                    value_key,
                    f"value_kind {value_kind} requires a unit",
                    row,
                )
                continue
        key = (clause_uid, value_key, value_text)
        if key in seen_values:
            quarantine("value", value_key, "duplicate value row", row)
            continue
        seen_values.add(key)
        values.append(
            {
                "clause_uid": clause_uid,
                "value_key": value_key,
                "value_text": value_text,
                "unit": unit,
                "value_kind": value_kind,
                "source_page": source_page,
                "note": str(row.get("note", "")).strip(),
            }
        )

    applicability = []
    seen_applicability = set()
    for row in get_records("applicability", "applicability"):
        clause_uid = str(row.get("clause_uid", "")).strip()
        key = str(row.get("key", "")).strip()
        value = str(row.get("value", "")).strip()
        if clause_uid not in accepted:
            quarantine(
                "applicability",
                key,
                f"unknown or quarantined clause {clause_uid}",
                row,
            )
            continue
        if not key or not value:
            quarantine("applicability", key or "?", "empty key/value", row)
            continue
        triple = (clause_uid, key, value)
        if triple in seen_applicability:
            continue
        seen_applicability.add(triple)
        applicability.append(
            {"clause_uid": clause_uid, "key": key, "value": value}
        )

    mappings = []
    seen_mappings = set()
    for row in get_records("mappings", "mapping"):
        rule_id = str(row.get("rule_id", "")).strip()
        clause_uid = str(row.get("clause_uid", "")).strip()
        if not rule_id or clause_uid not in accepted:
            quarantine(
                "mapping",
                rule_id or "?",
                f"unknown rule or quarantined clause {clause_uid}",
                row,
            )
            continue
        mapping_status = str(row.get("mapping_status", "")).strip() or "verified"
        if mapping_status not in ALLOWED_MAPPING_STATUS:
            quarantine(
                "mapping",
                rule_id,
                f"unsupported mapping_status {mapping_status}",
                row,
            )
            continue
        if mapping_status == "verified":
            clause_entry = next(
                (item for item in clauses if item["clause_uid"] == clause_uid),
                None,
            )
            has_reviewed_link = any(
                link["clause_uid"] == clause_uid for link in clause_sources
            )
            if (
                clause_entry is None
                or clause_entry["verification_status"] != "Verified"
                or clause_entry["source_category"] != "StandardClause"
                or not has_reviewed_link
            ):
                quarantine(
                    "mapping",
                    rule_id,
                    "verified mapping requires a reviewed formally citable standard clause",
                    row,
                )
                continue
        pair = (rule_id, clause_uid)
        if pair in seen_mappings:
            continue
        seen_mappings.add(pair)
        mappings.append(
            {
                "rule_id": rule_id,
                "clause_uid": clause_uid,
                "mapping_status": mapping_status,
                "note": str(row.get("note", "")).strip(),
            }
        )

    report["imported"] = {
        "clauses": len(clauses),
        "values": len(values),
        "applicability": len(applicability),
        "mappings": len(mappings),
        "clause_sources": len(clause_sources),
        "sources": len(registry.get("sources", [])),
    }
    reviewed_sources = [
        {
            "source_id": entry["source_id"],
            "content_fingerprint": str(entry.get("evidence_hash", "")).strip(),
        }
        for entry in registry.get("sources", [])
        if isinstance(entry, dict)
        and is_formally_citable_source(entry, authorization_map)
    ]
    reviewed_sources.sort(key=lambda item: item["source_id"])
    report["imported"]["reviewed_sources"] = len(reviewed_sources)
    content = {
        "clauses": clauses,
        "mappings": mappings,
        "sources": list(registry.get("sources", [])),
        "applicability": applicability,
        "values": values,
        "clause_sources": clause_sources,
        "reviewed_sources": reviewed_sources,
    }
    return content, report
