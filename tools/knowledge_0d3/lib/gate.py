"""Authorization/evidence and structural gate before building a formal pack."""

import re

from .importer import NUMERIC_VALUE_KINDS, VALUE_KINDS
from .registry import (
    FORMAL_SOURCE_STATUSES,
    SOURCE_FIELDS,
    derived_reviewed_sources,
    is_authorized_and_verified,
    is_formally_citable_source,
    validate_registry,
)

_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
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


class GateError(ValueError):
    def __init__(self, errors):
        self.errors = list(errors)
        super().__init__("; ".join(self.errors))


def validate_content(content, require_authorization=True, authorization_map=None):
    errors = []
    if authorization_map is None:
        authorization_map = {}
    if not isinstance(content, dict):
        return ["content root must be an object"]
    clauses = content.get("clauses")
    mappings = content.get("mappings", [])
    sources = content.get("sources", [])
    applicability = content.get("applicability", [])
    values = content.get("values", [])
    links = content.get("clause_sources", [])
    reviewed_sources = content.get("reviewed_sources", [])
    for name, value in (
        ("clauses", clauses),
        ("mappings", mappings),
        ("sources", sources),
        ("applicability", applicability),
        ("values", values),
        ("clause_sources", links),
        ("reviewed_sources", reviewed_sources),
    ):
        if not isinstance(value, list):
            errors.append(f"{name} must be a list")
    if errors:
        return errors

    registry_errors = validate_registry(
        {"registry_version": "embedded", "sources": sources},
        authorization_map,
    )
    errors.extend(f"registry: {item}" for item in registry_errors)
    source_map = {}
    for entry in sources:
        if not isinstance(entry, dict):
            continue
        source_id = str(entry.get("source_id", "")).strip()
        if source_id:
            source_map[source_id] = entry
        if require_authorization:
            if entry.get("status") in FORMAL_SOURCE_STATUSES and not (
                is_formally_citable_source(entry, authorization_map)
            ):
                errors.append(
                    f"source {source_id}: formal source requires independent manual review authorization"
                )
    if require_authorization:
        expected_reviewed = derived_reviewed_sources(sources, authorization_map)
        if reviewed_sources != expected_reviewed:
            errors.append(
                "reviewed_sources does not match the independent authorization list"
            )

    clause_uids = set()
    clause_map = {}
    for clause in clauses:
        if not isinstance(clause, dict):
            errors.append("clause entry must be an object")
            continue
        for field in CLAUSE_FIELDS:
            if field not in clause:
                errors.append(f"clause {clause.get('clause_uid', '?')}: missing {field}")
        uid = str(clause.get("clause_uid", "")).strip()
        if not uid:
            errors.append("clause without clause_uid")
            continue
        if uid in clause_uids:
            errors.append(f"duplicate clause_uid {uid}")
            continue
        clause_uids.add(uid)
        clause_map[uid] = clause
        for field in ("standard_code", "edition", "clause_no", "source_page"):
            if not str(clause.get(field, "")).strip():
                errors.append(f"clause {uid}: {field} must not be empty")
        effective_from = str(clause.get("effective_from", ""))
        if not _DATE_RE.match(effective_from):
            errors.append(f"clause {uid}: invalid effective_from {effective_from!r}")
        until = clause.get("effective_until")
        if until is not None:
            if not _DATE_RE.match(str(until)):
                errors.append(f"clause {uid}: invalid effective_until {until!r}")
            elif str(until) <= effective_from:
                errors.append(
                    f"clause {uid}: effective_until must be after effective_from"
                )
        mandatory = clause.get("normative_mandatory")
        if mandatory is not None and not isinstance(mandatory, bool):
            errors.append(f"clause {uid}: normative_mandatory must be bool or null")
        verification = str(clause.get("verification_status", ""))
        source_category = str(clause.get("source_category", ""))
        if str(clause.get("jurisdiction", "")).strip().lower() == "synthetic":
            if verification == "Verified" or source_category == "StandardClause":
                errors.append(
                    f"clause {uid}: Synthetic sample cannot enter formal content"
                )
        if require_authorization:
            if verification == "Verified" or source_category == "StandardClause":
                if verification == "Verified":
                    if not str(clause.get("authorization_scope", "")).strip():
                        errors.append(f"clause {uid}: missing authorization_scope")
                    if not str(clause.get("authority_source", "")).strip():
                        errors.append(f"clause {uid}: missing authority_source")
            if verification == "Verified" and source_category == "StandardClause":
                linked = [
                    link
                    for link in links
                    if isinstance(link, dict)
                    and str(link.get("clause_uid", "")).strip() == uid
                ]
                if not linked:
                    errors.append(
                        f"clause {uid}: verified standard clause has no registered source evidence"
                    )
                for link in linked:
                    source_id = str(link.get("source_id", "")).strip()
                    source_entry = source_map.get(source_id)
                    if source_entry is None:
                        errors.append(
                            f"clause {uid}: linked source {source_id} is not registered"
                        )
                    elif not is_formally_citable_source(
                        source_entry, authorization_map
                    ):
                        errors.append(
                            f"clause {uid}: linked source {source_id} lacks independent manual review authorization"
                        )

    for mapping in mappings:
        if not isinstance(mapping, dict):
            errors.append("mapping entry must be an object")
            continue
        clause_uid = str(mapping.get("clause_uid", "")).strip()
        rule_id = str(mapping.get("rule_id", "")).strip()
        if not rule_id:
            errors.append("mapping without rule_id")
        if clause_uid not in clause_map:
            errors.append(f"mapping {rule_id}: unknown clause_uid {clause_uid}")
        if not str(mapping.get("mapping_status", "")).strip():
            errors.append(f"mapping {rule_id}: mapping_status must not be empty")
        if (
            require_authorization
            and str(mapping.get("mapping_status", "")).strip() == "verified"
        ):
            clause_entry = clause_map.get(clause_uid)
            linked_reviewed = any(
                isinstance(link, dict)
                and str(link.get("clause_uid", "")).strip() == clause_uid
                and str(link.get("source_id", "")).strip() in source_map
                and is_formally_citable_source(
                    source_map[str(link.get("source_id", "")).strip()],
                    authorization_map,
                )
                for link in links
            )
            if (
                clause_entry is None
                or clause_entry.get("verification_status") != "Verified"
                or clause_entry.get("source_category") != "StandardClause"
                or not linked_reviewed
            ):
                errors.append(
                    f"mapping {rule_id}: verified mapping requires a reviewed formally citable standard clause"
                )

    for link in links:
        if not isinstance(link, dict):
            errors.append("clause_source entry must be an object")
            continue
        clause_uid = str(link.get("clause_uid", "")).strip()
        source_id = str(link.get("source_id", "")).strip()
        if clause_uid not in clause_map:
            errors.append(f"clause_source: unknown clause_uid {clause_uid}")
        if source_id not in source_map:
            errors.append(f"clause_source: unknown source_id {source_id}")

    for item in applicability:
        if not isinstance(item, dict):
            errors.append("applicability entry must be an object")
            continue
        clause_uid = str(item.get("clause_uid", "")).strip()
        if clause_uid not in clause_map:
            errors.append(f"applicability: unknown clause_uid {clause_uid}")
        if not str(item.get("key", "")).strip() or not str(
            item.get("value", "")
        ).strip():
            errors.append(f"applicability for {clause_uid}: empty key/value")

    for item in values:
        if not isinstance(item, dict):
            errors.append("value entry must be an object")
            continue
        clause_uid = str(item.get("clause_uid", "")).strip()
        value_kind = str(item.get("value_kind", "")).strip()
        if clause_uid not in clause_map:
            errors.append(f"value: unknown clause_uid {clause_uid}")
        if value_kind not in VALUE_KINDS:
            errors.append(f"value: unsupported value_kind {value_kind!r}")
        if value_kind in NUMERIC_VALUE_KINDS:
            try:
                numeric = float(item.get("value_text", ""))
            except (TypeError, ValueError):
                errors.append(
                    f"value {item.get('value_key', '?')}: numeric kind requires numeric value_text"
                )
            else:
                if numeric != numeric or numeric in (float("inf"), float("-inf")):
                    errors.append(
                        f"value {item.get('value_key', '?')}: non-finite value_text"
                    )
            if not str(item.get("unit", "")).strip():
                errors.append(
                    f"value {item.get('value_key', '?')}: numeric kind requires unit"
                )
        if not str(item.get("source_page", "")).strip():
            errors.append(
                f"value {item.get('value_key', '?')}: source_page must not be empty"
            )
    return errors


def assert_valid_content(content, require_authorization=True, authorization_map=None):
    errors = validate_content(
        content,
        require_authorization=require_authorization,
        authorization_map=authorization_map,
    )
    if errors:
        raise GateError(errors)
