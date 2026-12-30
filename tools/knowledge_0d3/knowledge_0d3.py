#!/usr/bin/env python3
"""Offline standards source registry / structured import / SQLite pack CLI.

Python standard library only. Usage examples:

  python tools/knowledge_0d3/knowledge_0d3.py tokenize --text "DN 300 圆管充满度"
  python tools/knowledge_0d3/knowledge_0d3.py validate-registry \
      --registry tools/knowledge_0d3/registry/verified_sources.json
  python tools/knowledge_0d3/knowledge_0d3.py import \
      --registry tools/knowledge_0d3/registry/verified_sources.json \
      --pages tools/knowledge_0d3/fixtures/pages.tsv \
      --clauses tools/knowledge_0d3/fixtures/curated_clauses.tsv \
      --values tools/knowledge_0d3/fixtures/values.tsv \
      --applicability tools/knowledge_0d3/fixtures/applicability.tsv \
      --mappings tools/knowledge_0d3/fixtures/mappings.tsv \
      --formulas tools/knowledge_0d3/fixtures/formulas.tsv \
      --out target/tmp/d4-D/content.json --report target/tmp/d4-D/import-report.json
  python tools/knowledge_0d3/knowledge_0d3.py build \
      --content target/tmp/d4-D/content.json --out target/tmp/d4-D/pack.sqlite \
      --pack-version 2.0.0
  python tools/knowledge_0d3/knowledge_0d3.py verify --pack target/tmp/d4-D/pack.sqlite
"""

import argparse
import json
import sys
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from lib.blake3_pure import blake3_hex  # noqa: E402
from lib.gate import GateError, validate_content  # noqa: E402
from lib.importer import import_content  # noqa: E402
from lib.pack_builder import build_pack, load_content, verify_pack  # noqa: E402
from lib.registry import (  # noqa: E402
    authorization_by_id,
    load_authorization_list,
    load_registry,
    refresh_evidence_hashes,
    validate_registry,
)
from lib.tokenizer import tokenize_text  # noqa: E402

DEFAULT_LICENSE_NOTICE = (
    "仅包含合规元数据、摘要、条款定位与来源指引，不内嵌规范全文；仅供工程筛查与人工复核。"
)
DEFAULT_BUILT_AT = "2026-01-01T00:00:00Z"


def write_json(path, value):
    if path:
        target = Path(path)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(
            json.dumps(value, ensure_ascii=False, indent=2, sort_keys=False) + "\n",
            encoding="utf-8",
        )
    else:
        print(json.dumps(value, ensure_ascii=True, indent=2))


def command_tokenize(args):
    text = args.text
    if args.file:
        text = Path(args.file).read_text(encoding="utf-8-sig")
    tokens = tokenize_text(text)
    if args.hash:
        write_json(args.out, {"tokens": tokens, "blake3": blake3_hex(text.encode("utf-8"))})
    else:
        write_json(args.out, tokens)
    return 0


def command_validate_registry(args):
    registry = json.loads(Path(args.registry).read_text(encoding="utf-8"))
    authorization_map = authorization_by_id(
        load_authorization_list(args.authorization_list)
    )
    errors = validate_registry(registry, authorization_map)
    result = {
        "ok": not errors,
        "registry_version": registry.get("registry_version"),
        "source_count": len(registry.get("sources", [])),
        "errors": errors,
    }
    write_json(args.out, result)
    return 0 if not errors else 2


def command_refresh_registry(args):
    registry = json.loads(Path(args.registry).read_text(encoding="utf-8"))
    authorization_map = authorization_by_id(
        load_authorization_list(args.authorization_list)
    )
    refresh_evidence_hashes(registry)
    errors = validate_registry(registry, authorization_map)
    if errors:
        write_json(args.out, {"ok": False, "errors": errors})
        return 2
    text = json.dumps(registry, ensure_ascii=False, indent=2) + "\n"
    if args.out:
        Path(args.out).write_text(text, encoding="utf-8")
    else:
        print(text)
    return 0


def command_import(args):
    authorization_map = authorization_by_id(
        load_authorization_list(args.authorization_list)
    )
    registry = load_registry(args.registry, authorization_map)
    if args.structured:
        from lib.importer import read_structured_text

        sections = {}
        for path in args.structured:
            data = read_structured_text(path)
            for name, records in data.items():
                sections.setdefault(name, []).extend(records)
        preloaded = {
            "pages": sections.get("pages", []) + sections.get("page", []),
            "clauses": sections.get("clauses", []) + sections.get("clause", []),
            "values": sections.get("values", []) + sections.get("value", []),
            "applicability": sections.get("applicability", []),
            "mappings": sections.get("mappings", []) + sections.get("mapping", []),
            "formulas": sections.get("formulas", []) + sections.get("formula", []),
        }
        inputs = {}
        for key in ("pages", "clauses", "values", "applicability", "mappings", "formulas"):
            for path in getattr(args, key) or []:
                inputs.setdefault(key, []).append(path)
        content, report = import_content(
            inputs,
            registry,
            preloaded=preloaded,
            authorization_map=authorization_map,
        )
    else:
        inputs = {
            "pages": args.pages or [],
            "clauses": args.clauses or [],
            "values": args.values or [],
            "applicability": args.applicability or [],
            "mappings": args.mappings or [],
            "formulas": args.formulas or [],
        }
        content, report = import_content(
            inputs, registry, authorization_map=authorization_map
        )
    errors = validate_content(
        content, require_authorization=True, authorization_map=authorization_map
    )
    report["gate_errors"] = errors
    report["ok"] = not errors and not report["quarantined"]
    write_json(args.out, content)
    write_json(args.report, report)
    if errors:
        return 2
    if args.strict and report["quarantined"]:
        return 2
    return 0


def command_build(args):
    content = load_content(args.content)
    authorization_map = authorization_by_id(
        load_authorization_list(args.authorization_list)
    )
    try:
        manifest = build_pack(
            content,
            args.out,
            args.pack_version,
            args.license_notice,
            args.built_at,
            schema_version=args.schema_version,
            authorization_map=authorization_map,
        )
    except GateError as error:
        result = {"ok": False, "errors": error.errors}
        write_json(args.report, result)
        return 2
    result = {"ok": True, "manifest": manifest}
    write_json(args.report, result)
    return 0


def command_verify(args):
    result = verify_pack(args.pack)
    write_json(args.out, result)
    return 0 if result.get("ok") else 2


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    tokenize = sub.add_parser("tokenize")
    tokenize.add_argument("--text")
    tokenize.add_argument("--file")
    tokenize.add_argument("--hash", action="store_true")
    tokenize.add_argument("--out")
    tokenize.set_defaults(func=command_tokenize)

    validate = sub.add_parser("validate-registry")
    validate.add_argument("--registry", required=True)
    validate.add_argument("--authorization-list")
    validate.add_argument("--out")
    validate.set_defaults(func=command_validate_registry)

    refresh = sub.add_parser("refresh-registry")
    refresh.add_argument("--registry", required=True)
    refresh.add_argument("--authorization-list")
    refresh.add_argument("--out")
    refresh.set_defaults(func=command_refresh_registry)

    imp = sub.add_parser("import")
    imp.add_argument("--registry", required=True)
    imp.add_argument("--authorization-list")
    imp.add_argument("--pages", action="append")
    imp.add_argument("--clauses", action="append")
    imp.add_argument("--values", action="append")
    imp.add_argument("--applicability", action="append")
    imp.add_argument("--mappings", action="append")
    imp.add_argument("--formulas", action="append")
    imp.add_argument("--structured", action="append")
    imp.add_argument("--out", required=True)
    imp.add_argument("--report")
    imp.add_argument("--strict", action="store_true")
    imp.set_defaults(func=command_import)

    build = sub.add_parser("build")
    build.add_argument("--content", required=True)
    build.add_argument("--authorization-list")
    build.add_argument("--out", required=True)
    build.add_argument("--pack-version", required=True)
    build.add_argument("--license-notice", default=DEFAULT_LICENSE_NOTICE)
    build.add_argument("--built-at", default=DEFAULT_BUILT_AT)
    build.add_argument("--schema-version", type=int, default=2)
    build.add_argument("--report")
    build.set_defaults(func=command_build)

    verify = sub.add_parser("verify")
    verify.add_argument("--pack", required=True)
    verify.add_argument("--out")
    verify.set_defaults(func=command_verify)
    return parser


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except (GateError, ValueError, OSError) as error:
        print(json.dumps({"ok": False, "error": str(error)}, ensure_ascii=True))
        return 2


if __name__ == "__main__":
    sys.exit(main())
