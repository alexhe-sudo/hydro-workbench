"""Offline standards source registry loading, hashing and authorization gates.

A registry entry's own ``authorization_status`` / ``evidence_status`` and its
self-consistency ``evidence_hash`` are *claims only*.  Formal citation and
formal pack building additionally require an independent, manually reviewed
authorization list (``--authorization-list``) that binds source identity,
license notice and the content fingerprint.  The list is never derived from
the registry; the built-in list is empty, so the built-in registry is closed
for formal use.
"""

import json
import re
from pathlib import Path

from .blake3_pure import blake3_hex

FORMAL_SOURCE_STATUSES = {"Active", "Superseded", "PartiallySuperseded"}
QUARANTINED_SOURCE_STATUSES = {
    "Quarantined",
    "PendingEvidence",
    "PendingReview",
    "PendingAuthorization",
    "Synthetic",
}

SOURCE_FIELDS = [
    "source_id",
    "standard_code",
    "edition",
    "title",
    "jurisdiction",
    "authority",
    "status",
    "effective_from",
    "effective_until",
    "authorization_status",
    "authorization_scope",
    "evidence_status",
    "evidence_hash",
    "source_page",
    "license_notice",
    "notes",
]

# Fields covered by the self-consistency evidence hash (excludes evidence_hash).
_HASHED_FIELDS = [field for field in SOURCE_FIELDS if field != "evidence_hash"]

AUTHORIZATION_ENTRY_FIELDS = [
    "source_id",
    "standard_code",
    "edition",
    "license",
    "content_fingerprint",
]

_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_HEX64_RE = re.compile(r"^[0-9a-f]{64}$")


def canonical_json(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def source_basis_hash(entry):
    payload = {field: entry.get(field) for field in _HASHED_FIELDS}
    return blake3_hex(canonical_json(payload).encode("utf-8"))


def empty_authorization_list():
    return {"authorization_version": "0d4-1", "entries": []}


def validate_authorization_list(authorization_list):
    errors = []
    if not isinstance(authorization_list, dict):
        return ["authorization list root must be a JSON object"]
    version = authorization_list.get("authorization_version")
    if not isinstance(version, str) or not version.strip():
        errors.append("authorization_version must be a non-empty string")
    entries = authorization_list.get("entries")
    if not isinstance(entries, list):
        errors.append("entries must be a list")
        return errors
    seen = set()
    for index, entry in enumerate(entries):
        prefix = f"entries[{index}]"
        if not isinstance(entry, dict):
            errors.append(f"{prefix}: must be an object")
            continue
        for field in AUTHORIZATION_ENTRY_FIELDS:
            value = entry.get(field)
            if not isinstance(value, str) or not value.strip():
                errors.append(f"{prefix}: missing or empty field {field}")
        source_id = str(entry.get("source_id", "")).strip()
        if source_id:
            if source_id in seen:
                errors.append(f"{prefix}: duplicate source_id {source_id}")
            seen.add(source_id)
        fingerprint = str(entry.get("content_fingerprint", ""))
        if fingerprint and not _HEX64_RE.match(fingerprint):
            errors.append(
                f"{prefix}: content_fingerprint must be 64 lowercase hex chars"
            )
    return errors


def load_authorization_list(path):
    if path is None:
        return empty_authorization_list()
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    errors = validate_authorization_list(data)
    if errors:
        raise ValueError("; ".join(errors))
    return data


def authorization_by_id(authorization_list):
    if not authorization_list:
        return {}
    return {
        str(entry.get("source_id", "")).strip(): entry
        for entry in authorization_list.get("entries", [])
        if isinstance(entry, dict)
    }


def has_self_declared_authorization(entry):
    return (
        str(entry.get("authorization_status", "")).lower() == "authorized"
        and str(entry.get("evidence_status", "")).lower() == "verified"
        and bool(str(entry.get("authorization_scope", "")).strip())
        and bool(str(entry.get("authority", "")).strip())
        and bool(str(entry.get("evidence_hash", "")).strip())
        and bool(str(entry.get("source_page", "")).strip())
    )


def is_review_authorized(entry, authorization_map):
    """True only when an independent review entry matches source, license
    notice and content fingerprint exactly."""
    if not authorization_map:
        return False
    source_id = str(entry.get("source_id", "")).strip()
    review = authorization_map.get(source_id)
    if review is None:
        return False
    return (
        str(entry.get("standard_code", "")).strip()
        == str(review.get("standard_code", "")).strip()
        and str(entry.get("edition", "")).strip()
        == str(review.get("edition", "")).strip()
        and str(entry.get("license_notice", "")).strip()
        == str(review.get("license", "")).strip()
        and bool(str(review.get("license", "")).strip())
        and str(entry.get("evidence_hash", "")).strip()
        == str(review.get("content_fingerprint", "")).strip()
        and bool(str(review.get("content_fingerprint", "")).strip())
    )


def is_authorized_and_verified(entry, authorization_map=None):
    return has_self_declared_authorization(entry) and is_review_authorized(
        entry, authorization_map
    )


def is_synthetic_source(entry):
    """Built-in Synthetic-isolated samples are never formally citable, even
    with a forged self-declared authorization or a review-list entry."""
    return (
        str(entry.get("status", "")).strip() == "Synthetic"
        or str(entry.get("jurisdiction", "")).strip().lower() == "synthetic"
    )


def is_formally_citable_source(entry, authorization_map=None):
    return (
        entry.get("status") in FORMAL_SOURCE_STATUSES
        and not is_synthetic_source(entry)
        and is_authorized_and_verified(entry, authorization_map)
    )


def is_quarantined_source(entry, authorization_map=None):
    return entry.get("status") in QUARANTINED_SOURCE_STATUSES or not (
        is_formally_citable_source(entry, authorization_map)
    )


def _validate_date(label, value, errors):
    if not isinstance(value, str) or not _DATE_RE.match(value):
        errors.append(f"{label}: invalid ISO date {value!r}")
        return False
    year, month, day = (int(part) for part in value.split("-"))
    if year <= 0 or not 1 <= month <= 12 or not 1 <= day <= 31:
        errors.append(f"{label}: date out of range {value!r}")
        return False
    return True


def validate_registry(registry, authorization_map=None):
    errors = []
    if not isinstance(registry, dict):
        return ["registry root must be a JSON object"]
    version = registry.get("registry_version")
    if not isinstance(version, str) or not version.strip():
        errors.append("registry_version must be a non-empty string")
    sources = registry.get("sources")
    if not isinstance(sources, list):
        errors.append("sources must be a list")
        return errors
    seen = set()
    for index, entry in enumerate(sources):
        prefix = f"sources[{index}]"
        if not isinstance(entry, dict):
            errors.append(f"{prefix}: must be an object")
            continue
        for field in SOURCE_FIELDS:
            if field not in entry:
                errors.append(f"{prefix}: missing field {field}")
        source_id = str(entry.get("source_id", "")).strip()
        if not source_id:
            errors.append(f"{prefix}: source_id must not be empty")
        elif source_id in seen:
            errors.append(f"{prefix}: duplicate source_id {source_id}")
        else:
            seen.add(source_id)
        if not str(entry.get("standard_code", "")).strip():
            errors.append(f"{prefix}: standard_code must not be empty")
        if not str(entry.get("edition", "")).strip():
            errors.append(f"{prefix}: edition must not be empty")
        _validate_date(
            f"{prefix}.effective_from", entry.get("effective_from"), errors
        )
        until = entry.get("effective_until")
        if until is not None:
            if _validate_date(
                f"{prefix}.effective_until", until, errors
            ) and until <= str(entry.get("effective_from", "")):
                errors.append(
                    f"{prefix}: effective_until must be after effective_from"
                )
        status = entry.get("status")
        if (
            status not in FORMAL_SOURCE_STATUSES
            and status not in QUARANTINED_SOURCE_STATUSES
        ):
            errors.append(f"{prefix}: unknown status {status!r}")
        if status in FORMAL_SOURCE_STATUSES:
            if is_synthetic_source(entry):
                errors.append(
                    f"{prefix}: synthetic source {source_id} cannot be formal"
                )
            elif not is_authorized_and_verified(entry, authorization_map):
                errors.append(
                    f"{prefix}: formal source {source_id} lacks self-consistent "
                    "authorization fields or independent manual review authorization"
                )
        evidence_hash = str(entry.get("evidence_hash", ""))
        if evidence_hash:
            if not _HEX64_RE.match(evidence_hash):
                errors.append(
                    f"{prefix}: evidence_hash must be 64 lowercase hex chars"
                )
            elif evidence_hash != source_basis_hash(entry):
                errors.append(
                    f"{prefix}: evidence_hash does not match canonical source basis"
                )
        if not str(entry.get("license_notice", "")).strip():
            errors.append(f"{prefix}: license_notice must not be empty")
    return errors


def load_registry(path, authorization_map=None):
    registry = json.loads(Path(path).read_text(encoding="utf-8"))
    errors = validate_registry(registry, authorization_map)
    if errors:
        raise ValueError("; ".join(errors))
    return registry


def registry_by_id(registry):
    return {
        entry["source_id"]: entry for entry in registry.get("sources", [])
    }


def refresh_evidence_hashes(registry):
    for entry in registry.get("sources", []):
        entry["evidence_hash"] = source_basis_hash(entry)
    return registry


def derived_reviewed_sources(sources, authorization_map):
    """Review-bound source fingerprints derived only from the independent
    authorization list, never from content or registry self-claims."""
    items = [
        {
            "source_id": str(entry.get("source_id", "")).strip(),
            "content_fingerprint": str(entry.get("evidence_hash", "")).strip(),
        }
        for entry in sources
        if isinstance(entry, dict)
        and is_formally_citable_source(entry, authorization_map)
    ]
    items.sort(key=lambda item: item["source_id"])
    return items
