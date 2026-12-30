"""SQLite standards pack builder compatible with the Rust read-only loader."""

import json
import sqlite3
from pathlib import Path

from .blake3_pure import blake3_hex
from .gate import GateError, assert_valid_content
from .registry import (
    SOURCE_FIELDS,
    canonical_json,
    derived_reviewed_sources,
)
from .tokenizer import TOKENIZER_VERSION, indexed_text_for_clause, tokenize_text

KNOWLEDGE_SCHEMA_VERSION = 1
EXTENDED_SCHEMA_VERSION = 2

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

MAPPING_FIELDS = ["rule_id", "clause_uid", "mapping_status", "note"]
APPLICABILITY_FIELDS = ["clause_uid", "key", "value"]
VALUE_FIELDS = [
    "clause_uid",
    "value_key",
    "value_text",
    "unit",
    "value_kind",
    "source_page",
    "note",
]
LINK_FIELDS = ["clause_uid", "source_id"]
REVIEWED_SOURCE_FIELDS = ["source_id", "content_fingerprint"]

CORE_SCHEMA = """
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
"""

EXTENDED_SCHEMA = """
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
"""


def _project(record, fields):
    return {field: record.get(field) for field in fields}


def _sorted_clauses(content):
    clauses = [
        _project(clause, CLAUSE_FIELDS) for clause in content.get("clauses", [])
    ]
    clauses.sort(key=lambda item: item["clause_uid"])
    return clauses


def _sorted_mappings(content):
    mappings = [
        _project(mapping, MAPPING_FIELDS)
        for mapping in content.get("mappings", [])
    ]
    mappings.sort(key=lambda item: (item["rule_id"], item["clause_uid"]))
    return mappings


def _sorted_sources(content):
    sources = [
        _project(source, SOURCE_FIELDS)
        for source in content.get("sources", [])
    ]
    sources.sort(key=lambda item: item["source_id"])
    return sources


def _sorted_applicability(content):
    items = [
        _project(item, APPLICABILITY_FIELDS)
        for item in content.get("applicability", [])
    ]
    items.sort(key=lambda item: (item["clause_uid"], item["key"], item["value"]))
    return items


def _sorted_values(content):
    items = [
        _project(item, VALUE_FIELDS) for item in content.get("values", [])
    ]
    items.sort(
        key=lambda item: (
            item["clause_uid"],
            item["value_key"],
            item["value_text"],
        )
    )
    return items


def _sorted_links(content):
    items = [
        _project(item, LINK_FIELDS)
        for item in content.get("clause_sources", [])
    ]
    items.sort(key=lambda item: (item["clause_uid"], item["source_id"]))
    return items


def _sorted_reviewed_sources(content):
    items = [
        _project(item, REVIEWED_SOURCE_FIELDS)
        for item in content.get("reviewed_sources", [])
    ]
    items.sort(key=lambda item: item["source_id"])
    return items


def legacy_content_hash(content):
    clauses = _sorted_clauses(content)
    mappings = _sorted_mappings(content)
    payload = [clauses, mappings]
    return blake3_hex(canonical_json(payload).encode("utf-8"))


def extended_content_hash(content):
    payload = [
        EXTENDED_SCHEMA_VERSION,
        _sorted_clauses(content),
        _sorted_mappings(content),
        _sorted_sources(content),
        _sorted_applicability(content),
        _sorted_values(content),
        _sorted_links(content),
        _sorted_reviewed_sources(content),
    ]
    return blake3_hex(canonical_json(payload).encode("utf-8"))


def _insert_clauses(cursor, clauses):
    for clause in clauses:
        cursor.execute(
            "INSERT INTO standard_clauses ("
            + ", ".join(CLAUSE_FIELDS)
            + ") VALUES ("
            + ", ".join(["?"] * len(CLAUSE_FIELDS))
            + ");",
            _clause_row(clause),
        )
        tokens = " ".join(tokenize_text(indexed_text_for_clause(clause)))
        cursor.execute(
            "INSERT INTO standard_clauses_fts (clause_uid, tokens) VALUES (?, ?);",
            (clause["clause_uid"], tokens),
        )


def _clause_row(clause):
    row = []
    for field in CLAUSE_FIELDS:
        value = clause.get(field)
        if field == "normative_mandatory" and isinstance(value, bool):
            value = 1 if value else 0
        row.append(value)
    return row


def _insert_mappings(cursor, mappings):
    for mapping in mappings:
        cursor.execute(
            "INSERT INTO rule_clause_mappings (rule_id, clause_uid, mapping_status, note) "
            "VALUES (?, ?, ?, ?);",
            (
                mapping["rule_id"],
                mapping["clause_uid"],
                mapping["mapping_status"],
                mapping["note"],
            ),
        )


def build_pack(
    content,
    out_path,
    pack_version,
    license_notice,
    built_at,
    schema_version=2,
    authorization_map=None,
):
    if schema_version not in (1, 2):
        raise GateError([f"unsupported schema_version {schema_version}"])
    if schema_version == 2:
        if authorization_map is None:
            authorization_map = {}
        assert_valid_content(
            content,
            require_authorization=True,
            authorization_map=authorization_map,
        )
        content = dict(content)
        content["reviewed_sources"] = derived_reviewed_sources(
            content.get("sources", []), authorization_map
        )
    else:
        assert_valid_content(content, require_authorization=False)
    out_path = Path(out_path)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    if out_path.exists():
        out_path.unlink()
    clauses = _sorted_clauses(content)
    mappings = _sorted_mappings(content)
    sources = _sorted_sources(content)
    applicability = _sorted_applicability(content)
    values = _sorted_values(content)
    links = _sorted_links(content)
    reviewed_sources = _sorted_reviewed_sources(content)
    if schema_version == 2:
        content_hash = extended_content_hash(content)
        schema = CORE_SCHEMA + EXTENDED_SCHEMA
    else:
        content_hash = legacy_content_hash(content)
        schema = CORE_SCHEMA
    connection = sqlite3.connect(str(out_path))
    try:
        connection.executescript(schema)
        cursor = connection.cursor()
        cursor.execute(
            "INSERT INTO pack_manifest (schema_version, pack_version, tokenizer_version, "
            "content_hash, license_notice, built_at) VALUES (?, ?, ?, ?, ?, ?);",
            (
                schema_version,
                pack_version,
                TOKENIZER_VERSION,
                content_hash,
                license_notice,
                built_at,
            ),
        )
        _insert_clauses(cursor, clauses)
        _insert_mappings(cursor, mappings)
        if schema_version == 2:
            for source in sources:
                cursor.execute(
                    "INSERT INTO source_registry ("
                    + ", ".join(SOURCE_FIELDS)
                    + ") VALUES ("
                    + ", ".join(["?"] * len(SOURCE_FIELDS))
                    + ");",
                    [source.get(field) for field in SOURCE_FIELDS],
                )
            for item in applicability:
                cursor.execute(
                    "INSERT INTO clause_applicability (clause_uid, key, value) "
                    "VALUES (?, ?, ?);",
                    (item["clause_uid"], item["key"], item["value"]),
                )
            for item in values:
                cursor.execute(
                    "INSERT INTO clause_values (clause_uid, value_key, value_text, unit, "
                    "value_kind, source_page, note) VALUES (?, ?, ?, ?, ?, ?, ?);",
                    (
                        item["clause_uid"],
                        item["value_key"],
                        item["value_text"],
                        item["unit"],
                        item["value_kind"],
                        item["source_page"],
                        item["note"],
                    ),
                )
            for item in links:
                cursor.execute(
                    "INSERT INTO clause_sources (clause_uid, source_id) VALUES (?, ?);",
                    (item["clause_uid"], item["source_id"]),
                )
            for item in reviewed_sources:
                cursor.execute(
                    "INSERT INTO reviewed_sources (source_id, content_fingerprint) "
                    "VALUES (?, ?);",
                    (item["source_id"], item["content_fingerprint"]),
                )
        connection.commit()
    finally:
        connection.close()
    return {
        "schema_version": schema_version,
        "pack_version": pack_version,
        "tokenizer_version": TOKENIZER_VERSION,
        "content_hash": content_hash,
        "license_notice": license_notice,
        "built_at": built_at,
    }


def verify_pack(path):
    resolved = str(Path(path).resolve())
    if resolved.startswith("\\\\?\\"):
        resolved = resolved[4:]
    connection = sqlite3.connect(Path(resolved).as_uri() + "?mode=ro", uri=True)
    try:
        manifest = connection.execute(
            "SELECT schema_version, pack_version, tokenizer_version, content_hash, "
            "license_notice, built_at FROM pack_manifest LIMIT 1;"
        ).fetchone()
        if manifest is None:
            return {"ok": False, "error": "pack_manifest is empty"}
        schema_version, pack_version, tokenizer_version, content_hash, _, _ = manifest
        if tokenizer_version != TOKENIZER_VERSION:
            return {
                "ok": False,
                "error": f"tokenizer_version {tokenizer_version} does not match {TOKENIZER_VERSION}",
            }
        columns = ", ".join(CLAUSE_FIELDS)
        clauses = []
        for row in connection.execute(
            f"SELECT {columns} FROM standard_clauses ORDER BY clause_uid;"
        ):
            clause = dict(zip(CLAUSE_FIELDS, row))
            if clause["normative_mandatory"] is not None:
                clause["normative_mandatory"] = bool(clause["normative_mandatory"])
            clauses.append(clause)
        mappings = []
        for row in connection.execute(
            "SELECT rule_id, clause_uid, mapping_status, note "
            "FROM rule_clause_mappings ORDER BY rule_id, clause_uid;"
        ):
            mappings.append(dict(zip(MAPPING_FIELDS, row)))
        content = {
            "clauses": clauses,
            "mappings": mappings,
            "sources": [],
            "applicability": [],
            "values": [],
            "clause_sources": [],
            "reviewed_sources": [],
        }
        if schema_version == 2:
            content["sources"] = [
                dict(zip(SOURCE_FIELDS, row))
                for row in connection.execute(
                    "SELECT "
                    + ", ".join(SOURCE_FIELDS)
                    + " FROM source_registry ORDER BY source_id;"
                )
            ]
            content["applicability"] = [
                dict(zip(APPLICABILITY_FIELDS, row))
                for row in connection.execute(
                    "SELECT clause_uid, key, value FROM clause_applicability "
                    "ORDER BY clause_uid, key, value;"
                )
            ]
            content["values"] = [
                dict(zip(VALUE_FIELDS, row))
                for row in connection.execute(
                    "SELECT clause_uid, value_key, value_text, unit, value_kind, "
                    "source_page, note FROM clause_values ORDER BY clause_uid, "
                    "value_key, value_text;"
                )
            ]
            content["clause_sources"] = [
                dict(zip(LINK_FIELDS, row))
                for row in connection.execute(
                    "SELECT clause_uid, source_id FROM clause_sources "
                    "ORDER BY clause_uid, source_id;"
                )
            ]
            content["reviewed_sources"] = [
                dict(zip(REVIEWED_SOURCE_FIELDS, row))
                for row in connection.execute(
                    "SELECT source_id, content_fingerprint FROM reviewed_sources "
                    "ORDER BY source_id;"
                )
            ]
            computed = extended_content_hash(content)
        elif schema_version == 1:
            computed = legacy_content_hash(content)
        else:
            return {
                "ok": False,
                "error": f"unsupported schema_version {schema_version}",
            }
        ok = computed == content_hash
        return {
            "ok": ok,
            "schema_version": schema_version,
            "pack_version": pack_version,
            "tokenizer_version": tokenizer_version,
            "content_hash": content_hash,
            "computed_hash": computed,
            "clause_count": len(clauses),
        }
    finally:
        connection.close()


def load_content(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))
