//! Phase 0D3/0D4 knowledge acceptance tests: closed built-in registry/fixtures,
//! independent manual review authorization, Python/Rust pack compatibility,
//! Rust readback/search, scope and historical retrieval, partial repeal,
//! notes/explanations/effectivity/value distinction, authorization gate and
//! fault degradation.
#![cfg(windows)]

use hydro_host::knowledge::{
    AuthorizationReviewEntry, AuthorizationReviewList, ClauseSourceLink, ExtendedPackContent,
    ExtendedPackOptions, KNOWLEDGE_SCHEMA_VERSION, KNOWLEDGE_SCHEMA_VERSION_V2, KnowledgeError,
    PackStatus, RuleClauseMapping, SamplePackOptions, SourceRegistryEntry, StandardClauseRecord,
    StandardKnowledgePack, StandardsScopeFilter, StandardsSearchMode, StandardsSearchRequest,
    TOKENIZER_VERSION, build_extended_standards_pack, build_extended_standards_pack_with_review,
    build_sample_standards_pack, build_sample_standards_pack_with_options, is_formally_citable,
    tokenize_text, validate_extended_content, validate_extended_content_with_review,
};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn tool_dir() -> PathBuf {
    repo_root().join("tools/knowledge_0d3")
}

fn synthetic_dir() -> PathBuf {
    tool_dir().join("fixtures/synthetic")
}

fn case_dir(case: &str) -> PathBuf {
    let dir = repo_root()
        .join("target/tmp/d4-D2/phase_0d3_knowledge")
        .join(format!("{case}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn python(args: &[&str]) -> Output {
    let mut command = Command::new("python");
    command
        .arg(tool_dir().join("knowledge_0d3.py"))
        .args(args)
        .current_dir(repo_root())
        .env("PYTHONUTF8", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONIOENCODING", "utf-8");
    command.output().expect("run python knowledge_0d3 tool")
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn build_python_pack_with_auth(
    content: &Path,
    out: &Path,
    version: &str,
    authorization_list: Option<&Path>,
) -> Value {
    let report = out.with_extension("build-report.json");
    let mut args = vec![
        "build".to_owned(),
        "--content".to_owned(),
        path_str(content),
        "--out".to_owned(),
        path_str(out),
        "--pack-version".to_owned(),
        version.to_owned(),
        "--report".to_owned(),
        path_str(&report),
    ];
    if let Some(list) = authorization_list {
        args.push("--authorization-list".to_owned());
        args.push(path_str(list));
    }
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = python(&borrowed);
    assert!(
        output.status.success(),
        "build failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report_value: Value = serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(report_value["ok"], true);
    let verify = python(&["verify", "--pack", &path_str(out)]);
    assert!(
        verify.status.success(),
        "verify failed: {}",
        String::from_utf8_lossy(&verify.stdout)
    );
    report_value["manifest"].clone()
}

fn import_synthetic(dir: &Path) -> (PathBuf, PathBuf) {
    let fixtures = synthetic_dir();
    let content = dir.join("synthetic-content.json");
    let report = dir.join("synthetic-report.json");
    let output = python(&[
        "import",
        "--registry",
        &path_str(&fixtures.join("synthetic_registry.json")),
        "--authorization-list",
        &path_str(&fixtures.join("synthetic_authorization.json")),
        "--pages",
        &path_str(&fixtures.join("synthetic_pages.tsv")),
        "--clauses",
        &path_str(&fixtures.join("synthetic_clauses.tsv")),
        "--values",
        &path_str(&fixtures.join("synthetic_values.tsv")),
        "--applicability",
        &path_str(&fixtures.join("synthetic_applicability.tsv")),
        "--mappings",
        &path_str(&fixtures.join("synthetic_mappings.tsv")),
        "--formulas",
        &path_str(&fixtures.join("synthetic_formulas.tsv")),
        "--out",
        &path_str(&content),
        "--report",
        &path_str(&report),
        "--strict",
    ]);
    assert!(
        output.status.success(),
        "synthetic import failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report_value: Value = serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(report_value["ok"], true);
    assert_eq!(report_value["quarantined"].as_array().unwrap().len(), 0);
    assert_eq!(report_value["imported"]["clauses"], 4);
    assert_eq!(report_value["imported"]["reviewed_sources"], 3);
    assert_eq!(report_value["formula_checks"].as_array().unwrap().len(), 1);
    assert_eq!(report_value["formula_checks"][0]["ok"], true);
    (content, report)
}

#[test]
fn python_tokenizer_matches_rust_exactly() {
    let dir = case_dir("tokenizer");
    let samples = [
        "DN 300 圆管充满度 h/D 0.55 MPa 2.5 m/s m³/s",
        "dn300 圆管充满度 h/d 0.55 mpa 2.5 m/s m3/s",
        "GB 50014-2021 表注：最大设计充满度 h／D　DN 300mm",
        "事故工况有效供水保障率 70% 强条 条文说明 地方差异",
        "雨水管 m²/s 10 m³/s 检查井溢流 道路积水深度 0.15 m",
        "A_B-c+d%e/f.g 123 DN1000mm dn 400 mm",
    ];
    for (index, sample) in samples.iter().enumerate() {
        let input = dir.join(format!("sample-{index}.txt"));
        fs::write(&input, sample).unwrap();
        let output = python(&["tokenize", "--file", &path_str(&input)]);
        assert!(output.status.success());
        let python_tokens: Vec<String> =
            serde_json::from_slice(&output.stdout).expect("token json");
        let rust_tokens = tokenize_text(sample);
        assert_eq!(
            python_tokens, rust_tokens,
            "tokenizer mismatch for sample {index}: {sample}"
        );
    }
}

#[test]
fn default_registry_and_fixtures_are_closed_and_forged_claims_stay_quarantined() {
    let dir = case_dir("default-closed");
    let registry = tool_dir().join("registry/verified_sources.json");
    let default_auth = tool_dir().join("registry/manual_review_authorization.json");
    let fixtures = tool_dir().join("fixtures");

    // Default registry validates only because every entry is quarantined or
    // pending; the independent review list is empty.
    let validated = python(&[
        "validate-registry",
        "--registry",
        &path_str(&registry),
        "--authorization-list",
        &path_str(&default_auth),
    ]);
    assert!(
        validated.status.success(),
        "default registry must validate as all-closed: {}",
        String::from_utf8_lossy(&validated.stdout)
    );
    let registry_value: Value =
        serde_json::from_str(&fs::read_to_string(&registry).unwrap()).unwrap();
    let sources = registry_value["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 6);
    for source in sources {
        assert!(
            !matches!(
                source["status"].as_str(),
                Some("Active" | "Superseded" | "PartiallySuperseded")
            ),
            "default registry must not contain formal sources: {source}"
        );
        assert_eq!(source["authorization_status"], "Missing");
        assert_eq!(source["evidence_status"], "Missing");
        assert_eq!(source["evidence_hash"], "");
    }
    let by_id = |id: &str| {
        sources
            .iter()
            .find(|source| source["source_id"] == id)
            .unwrap()
    };
    assert_eq!(by_id("GB55026-2022")["status"], "PendingReview");
    assert!(
        by_id("GB55026-2022")["title"]
            .as_str()
            .unwrap()
            .contains("待人工核定")
    );
    assert_eq!(by_id("GB50014-2006")["status"], "Synthetic");
    assert_eq!(by_id("GB50014-2006")["jurisdiction"], "Synthetic");
    assert_eq!(by_id("DB31-T-2023")["status"], "Synthetic");
    assert_eq!(by_id("DB31-T-2023")["jurisdiction"], "Synthetic");
    assert_eq!(by_id("GB50013-2018")["status"], "Quarantined");
    assert_eq!(by_id("GB55027-2022")["status"], "Quarantined");

    // Default fixtures import closed: every clause is quarantined and no
    // formal clause, value, applicability, mapping or link enters content.
    let content_path = dir.join("default-content.json");
    let report_path = dir.join("default-report.json");
    let imported = python(&[
        "import",
        "--registry",
        &path_str(&registry),
        "--authorization-list",
        &path_str(&default_auth),
        "--pages",
        &path_str(&fixtures.join("pages.tsv")),
        "--clauses",
        &path_str(&fixtures.join("curated_clauses.tsv")),
        "--values",
        &path_str(&fixtures.join("values.tsv")),
        "--applicability",
        &path_str(&fixtures.join("applicability.tsv")),
        "--mappings",
        &path_str(&fixtures.join("mappings.tsv")),
        "--formulas",
        &path_str(&fixtures.join("formulas.tsv")),
        "--out",
        &path_str(&content_path),
        "--report",
        &path_str(&report_path),
        "--strict",
    ]);
    assert_eq!(
        imported.status.code(),
        Some(2),
        "closed default import must fail strict gate"
    );
    let report: Value = serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["ok"], false);
    assert!(!report["quarantined"].as_array().unwrap().is_empty());
    let content_value: Value =
        serde_json::from_str(&fs::read_to_string(&content_path).unwrap()).unwrap();
    for key in [
        "clauses",
        "mappings",
        "applicability",
        "values",
        "clause_sources",
        "reviewed_sources",
    ] {
        assert_eq!(
            content_value[key].as_array().unwrap().len(),
            0,
            "default content {key} must be empty"
        );
    }

    // Building the default closed content yields a readable pack with zero
    // formally citable sources, zero hits and zero rule mappings.
    let pack_path = dir.join("default.sqlite");
    let manifest =
        build_python_pack_with_auth(&content_path, &pack_path, "2.0.0", Some(&default_auth));
    assert_eq!(manifest["schema_version"], KNOWLEDGE_SCHEMA_VERSION_V2);
    let pack = StandardKnowledgePack::open_read_only(&pack_path).expect("open default pack");
    assert_eq!(pack.status(), PackStatus::Ready);
    assert_eq!(pack.sources().unwrap().len(), 6);
    assert!(pack.formal_sources().unwrap().is_empty());
    for source in pack.sources().unwrap() {
        assert!(source.is_quarantined(), "{}", source.source_id);
        assert!(!source.is_formally_citable());
    }
    let db31 = pack.source_by_id("DB31-T-2023").unwrap().unwrap();
    assert!(db31.is_synthetic_isolated());
    assert_eq!(db31.status, "Synthetic");
    assert_eq!(
        pack.search(&StandardsSearchRequest::default())
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        pack.search(&StandardsSearchRequest {
            mandatory_only: true,
            ..Default::default()
        })
        .unwrap()
        .total,
        0
    );
    for rule_id in [
        "water.accident_supply_ratio",
        "drainage.sewer_fill_dn200_300",
        "drainage.min_self_cleansing_velocity",
    ] {
        assert!(
            pack.mappings_for_rule(rule_id).unwrap().is_empty(),
            "default pack must not map rule {rule_id}"
        );
    }
    assert!(pack.clause_values("GB50014-2021-5.2.4").unwrap().is_empty());
    assert!(
        pack.clause_sources("GB50014-2021-5.2.4")
            .unwrap()
            .is_empty()
    );

    // Forged built-in registry: self-filled Authorized/Verified plus a
    // recomputed metadata evidence_hash is still rejected without an
    // independent manual review authorization entry.
    let forge_script = dir.join("forge_registry.py");
    fs::write(
        &forge_script,
        r#"import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from lib.registry import source_basis_hash
src = Path(sys.argv[2])
dst = Path(sys.argv[3])
data = json.loads(src.read_text(encoding="utf-8"))
for entry in data["sources"]:
    if entry["source_id"] == "GB55026-2022":
        entry["status"] = "Active"
        entry["authorization_status"] = "Authorized"
        entry["authorization_scope"] = "forged scope"
        entry["evidence_status"] = "Verified"
        entry["source_page"] = "§7.2.7"
        entry["authority"] = "forged authority"
        entry["evidence_hash"] = source_basis_hash(entry)
dst.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
"#,
    )
    .unwrap();
    let forged_registry = dir.join("forged_registry.json");
    let forge = Command::new("python")
        .arg(&forge_script)
        .arg(tool_dir())
        .arg(&registry)
        .arg(&forged_registry)
        .output()
        .expect("run forge script");
    assert!(
        forge.status.success(),
        "forge script failed: {}",
        String::from_utf8_lossy(&forge.stderr)
    );
    let forged_validate = python(&[
        "validate-registry",
        "--registry",
        &path_str(&forged_registry),
        "--authorization-list",
        &path_str(&default_auth),
    ]);
    assert_eq!(forged_validate.status.code(), Some(2));
    let forged_validate_out = String::from_utf8_lossy(&forged_validate.stdout);
    assert!(
        forged_validate_out.contains("independent manual review"),
        "{forged_validate_out}"
    );
    // Import also fails closed at registry validation before any content is
    // produced for a forged self-declared formal source.
    let forged_content = dir.join("forged-content.json");
    let forged_report = dir.join("forged-report.json");
    let forged_import = python(&[
        "import",
        "--registry",
        &path_str(&forged_registry),
        "--authorization-list",
        &path_str(&default_auth),
        "--pages",
        &path_str(&fixtures.join("pages.tsv")),
        "--clauses",
        &path_str(&fixtures.join("curated_clauses.tsv")),
        "--out",
        &path_str(&forged_content),
        "--report",
        &path_str(&forged_report),
    ]);
    assert_eq!(forged_import.status.code(), Some(2));
    let forged_import_out = String::from_utf8_lossy(&forged_import.stdout);
    assert!(
        forged_import_out.contains("independent manual review"),
        "{forged_import_out}"
    );
    assert!(
        !forged_content.exists(),
        "forged registry must fail before writing formal content"
    );

    // Content-only build gate also rejects a forged self-declared formal
    // source with a 64-hex metadata hash but no review-bound entry.
    let mut forged_content_value = content_value.clone();
    for source in forged_content_value["sources"].as_array_mut().unwrap() {
        if source["source_id"] == "GB55026-2022" {
            source["status"] = Value::String("Active".into());
            source["authorization_status"] = Value::String("Authorized".into());
            source["authorization_scope"] = Value::String("forged scope".into());
            source["evidence_status"] = Value::String("Verified".into());
            source["source_page"] = Value::String("§7.2.7".into());
            source["authority"] = Value::String("forged authority".into());
            source["evidence_hash"] = Value::String("a".repeat(64));
        }
    }
    let forged_content_path = dir.join("forged-content.json");
    fs::write(
        &forged_content_path,
        serde_json::to_string_pretty(&forged_content_value).unwrap(),
    )
    .unwrap();
    let forged_build_report = dir.join("forged-build-report.json");
    let forged_build = python(&[
        "build",
        "--content",
        &path_str(&forged_content_path),
        "--authorization-list",
        &path_str(&default_auth),
        "--out",
        &path_str(&dir.join("forged.sqlite")),
        "--pack-version",
        "forged",
        "--report",
        &path_str(&forged_build_report),
    ]);
    assert_eq!(forged_build.status.code(), Some(2));
    let forged_build_value: Value =
        serde_json::from_str(&fs::read_to_string(&forged_build_report).unwrap()).unwrap();
    assert_eq!(forged_build_value["ok"], false);
    let forged_errors = forged_build_value["errors"].to_string();
    assert!(
        forged_errors.contains("independent manual review"),
        "{forged_errors}"
    );
}

#[test]
fn synthetic_pack_readback_scope_history_partial_repeal_notes_values_and_gate() {
    let dir = case_dir("synthetic");
    let fixtures = synthetic_dir();
    let auth_path = fixtures.join("synthetic_authorization.json");
    let (content_path, _report) = import_synthetic(&dir);
    let pack_path = dir.join("synthetic.sqlite");
    let manifest =
        build_python_pack_with_auth(&content_path, &pack_path, "2.0.0", Some(&auth_path));
    assert_eq!(manifest["schema_version"], KNOWLEDGE_SCHEMA_VERSION_V2);
    assert_eq!(manifest["tokenizer_version"], TOKENIZER_VERSION);

    let pack = StandardKnowledgePack::open_read_only(&pack_path).expect("open python pack");
    assert_eq!(pack.status(), PackStatus::Ready);
    assert_eq!(pack.manifest().schema_version, KNOWLEDGE_SCHEMA_VERSION_V2);
    assert_eq!(pack.manifest().pack_version, "2.0.0");

    // Reviewed synthetic sources are formally citable; Synthetic-isolated
    // source is never formally citable even though listed in the test list.
    let sources = pack.sources().unwrap();
    assert_eq!(sources.len(), 4);
    let formal = pack.formal_sources().unwrap();
    let formal_ids: Vec<&str> = formal.iter().map(|s| s.source_id.as_str()).collect();
    assert!(formal_ids.contains(&"SYN-TEST-001"));
    assert!(formal_ids.contains(&"SYN-TEST-002"));
    assert!(formal_ids.contains(&"SYN-TEST-003"));
    assert!(!formal_ids.contains(&"SYN-ISOLATED-001"));
    let isolated = pack.source_by_id("SYN-ISOLATED-001").unwrap().unwrap();
    assert!(isolated.is_synthetic_isolated());
    assert!(isolated.is_quarantined());
    assert!(!isolated.is_formally_citable());

    // Partial repeal: current hides PartiallySuperseded; historical shows both.
    let current = pack
        .search(&StandardsSearchRequest {
            clause_no: Some("1.1".into()),
            standard_code: Some("SYN-TEST".into()),
            mode: StandardsSearchMode::Current,
            ..Default::default()
        })
        .unwrap();
    let current_uids: Vec<&str> = current
        .results
        .iter()
        .map(|hit| hit.clause.clause_uid.as_str())
        .collect();
    assert_eq!(current_uids, vec!["SYN-PARTIAL-NEW"]);
    let historical = pack
        .search(&StandardsSearchRequest {
            clause_no: Some("1.1".into()),
            standard_code: Some("SYN-TEST".into()),
            mode: StandardsSearchMode::Historical,
            ..Default::default()
        })
        .unwrap();
    let historical_uids: Vec<&str> = historical
        .results
        .iter()
        .map(|hit| hit.clause.clause_uid.as_str())
        .collect();
    assert!(historical_uids.contains(&"SYN-PARTIAL-OLD"));
    assert!(historical_uids.contains(&"SYN-PARTIAL-NEW"));
    let old_hit = historical
        .results
        .iter()
        .find(|hit| hit.clause.clause_uid == "SYN-PARTIAL-OLD")
        .unwrap();
    assert_eq!(old_hit.clause.status, "PartiallySuperseded");
    assert_eq!(
        old_hit.clause.superseded_by.as_deref(),
        Some("SYN-TEST-002 1.1")
    );
    let as_of_2023 = pack
        .search(&StandardsSearchRequest {
            clause_no: Some("1.1".into()),
            standard_code: Some("SYN-TEST".into()),
            mode: StandardsSearchMode::Historical,
            as_of_date: Some("2023-01-01".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(as_of_2023.total, 1);
    assert_eq!(as_of_2023.results[0].clause.clause_uid, "SYN-PARTIAL-OLD");

    // Local difference: opt-in by jurisdiction/region, hidden by default.
    let local = pack
        .search(&StandardsSearchRequest {
            jurisdiction: Some("Local".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(local.total, 1);
    assert_eq!(local.results[0].clause.clause_uid, "SYN-LOCAL-003");
    let local_default = pack.search(&StandardsSearchRequest::default()).unwrap();
    assert!(
        !local_default
            .results
            .iter()
            .any(|hit| hit.clause.clause_uid == "SYN-LOCAL-003"),
        "ProjectContext default must keep local differences opt-in"
    );
    for region in ["上海", "Shanghai"] {
        let scoped = pack
            .search_scoped(
                &StandardsSearchRequest {
                    query_text: Some("合成地方".into()),
                    ..Default::default()
                },
                &StandardsScopeFilter {
                    region: Some(region.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            scoped
                .results
                .iter()
                .any(|hit| hit.clause.clause_uid == "SYN-LOCAL-003"),
            "region {region} should match synthetic local difference"
        );
    }
    let drainage = pack
        .search_scoped(
            &StandardsSearchRequest {
                clause_no: Some("2.1".into()),
                ..Default::default()
            },
            &StandardsScopeFilter {
                discipline: Some("Drainage".into()),
                scenario_type: Some("DrainageCheck".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(drainage.total, 1);
    assert_eq!(drainage.results[0].clause.clause_uid, "SYN-NOTES-VALUES");

    // Notes/explanations/effectivity/value distinction on synthetic clause.
    let notes = pack
        .search(&StandardsSearchRequest {
            clause_no: Some("2.1".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(notes.total, 1);
    let clause = &notes.results[0].clause;
    assert!(is_formally_citable(clause));
    assert!(clause.table_note.contains("合成表注"));
    assert!(clause.explanation_summary.contains("合成条文说明"));
    assert!(clause.summary.contains("合成测试数据"));
    assert_eq!(clause.normative_mandatory, Some(false));
    assert_eq!(clause.status, "Active");
    let values = pack.clause_values("SYN-NOTES-VALUES").unwrap();
    assert_eq!(values.len(), 3);
    assert!(
        values
            .iter()
            .any(|v| v.value_kind == "normative_limit" && v.value_text == "0.75")
    );
    assert!(
        values
            .iter()
            .any(|v| v.value_kind == "table_note" && v.value_text.contains("表注"))
    );
    assert!(
        values
            .iter()
            .any(|v| v.value_kind == "explanation" && v.value_text.contains("条文说明"))
    );
    let local_values = pack.clause_values("SYN-LOCAL-003").unwrap();
    assert!(
        local_values
            .iter()
            .any(|v| v.value_kind == "local_difference" && v.value_text == "0.55")
    );
    let mandatory = pack
        .search(&StandardsSearchRequest {
            mandatory_only: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        mandatory.total, 0,
        "synthetic non-mandatory values are not 强条"
    );
    let applicability = pack.clause_applicability("SYN-LOCAL-003").unwrap();
    assert!(
        applicability
            .iter()
            .any(|item| item.key == "region" && item.value == "上海")
    );
    let links = pack.clause_sources("SYN-NOTES-VALUES").unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].source_id, "SYN-TEST-002");
    let mappings = pack.mappings_for_rule("synthetic.notes_values").unwrap();
    assert_eq!(mappings.len(), 1);
    assert_eq!(mappings[0].0.clause_uid, "SYN-NOTES-VALUES");

    // Rust builder with the independent review list agrees on content hash.
    let content: ExtendedPackContent =
        serde_json::from_str(&fs::read_to_string(&content_path).unwrap()).unwrap();
    let review = AuthorizationReviewList::from_path(&auth_path).unwrap();
    validate_extended_content_with_review(&content, true, Some(&review)).unwrap();
    let rust_pack_path = dir.join("synthetic-rust.sqlite");
    let rust_manifest = build_extended_standards_pack_with_review(
        &rust_pack_path,
        &content,
        &ExtendedPackOptions::default(),
        Some(&review),
    )
    .unwrap();
    assert_eq!(rust_manifest.schema_version, KNOWLEDGE_SCHEMA_VERSION_V2);
    assert_eq!(
        rust_manifest.content_hash,
        pack.manifest().content_hash,
        "Python and Rust builders must agree on canonical content hash"
    );
    let rust_pack = StandardKnowledgePack::open_read_only(&rust_pack_path).unwrap();
    assert_eq!(rust_pack.formal_sources().unwrap().len(), 3);
    assert_eq!(
        rust_pack.clause_values("SYN-NOTES-VALUES").unwrap().len(),
        3
    );

    // Structured text block import with page table + formula proofreading.
    let structured_content = dir.join("structured-content.json");
    let structured_report = dir.join("structured-report.json");
    let structured = python(&[
        "import",
        "--registry",
        &path_str(&fixtures.join("synthetic_registry.json")),
        "--authorization-list",
        &path_str(&auth_path),
        "--structured",
        &path_str(&fixtures.join("synthetic_structured.txt")),
        "--out",
        &path_str(&structured_content),
        "--report",
        &path_str(&structured_report),
        "--strict",
    ]);
    assert!(
        structured.status.success(),
        "structured import failed: stdout={} stderr={}",
        String::from_utf8_lossy(&structured.stdout),
        String::from_utf8_lossy(&structured.stderr)
    );
    let structured_report_value: Value =
        serde_json::from_str(&fs::read_to_string(&structured_report).unwrap()).unwrap();
    assert_eq!(structured_report_value["ok"], true);
    assert_eq!(structured_report_value["imported"]["clauses"], 1);
    assert_eq!(structured_report_value["formula_checks"][0]["ok"], true);
    let structured_pack_path = dir.join("structured.sqlite");
    build_python_pack_with_auth(
        &structured_content,
        &structured_pack_path,
        "structured-1",
        Some(&auth_path),
    );
    let structured_pack = StandardKnowledgePack::open_read_only(&structured_pack_path).unwrap();
    let structured_hit = structured_pack
        .search(&StandardsSearchRequest {
            clause_no: Some("3.1".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(structured_hit.total, 1);
    assert_eq!(
        structured_hit.results[0].clause.clause_uid,
        "SYN-STRUCT-001"
    );

    // Negative isolated synthetic import: missing auth, missing evidence,
    // bad formula, missing page and Synthetic-isolated source are quarantined.
    let negative_content = dir.join("negative-content.json");
    let negative_report = dir.join("negative-report.json");
    let negative = python(&[
        "import",
        "--registry",
        &path_str(&fixtures.join("synthetic_registry.json")),
        "--authorization-list",
        &path_str(&auth_path),
        "--pages",
        &path_str(&fixtures.join("synthetic_pages.tsv")),
        "--clauses",
        &path_str(&fixtures.join("synthetic_negative_clauses.tsv")),
        "--formulas",
        &path_str(&fixtures.join("synthetic_negative_formulas.tsv")),
        "--out",
        &path_str(&negative_content),
        "--report",
        &path_str(&negative_report),
        "--strict",
    ]);
    assert_eq!(
        negative.status.code(),
        Some(2),
        "strict negative import must fail the gate"
    );
    let negative_report_value: Value =
        serde_json::from_str(&fs::read_to_string(&negative_report).unwrap()).unwrap();
    assert_eq!(negative_report_value["ok"], false);
    let quarantined = negative_report_value["quarantined"].as_array().unwrap();
    let ids: Vec<&str> = quarantined
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"SYN-MISSING-AUTH"));
    assert!(ids.contains(&"SYN-MISSING-EVIDENCE"));
    assert!(ids.contains(&"SYN-BAD-FORMULA"));
    assert!(ids.contains(&"SYN-BAD-PAGE"));
    assert!(ids.contains(&"SYN-SYNTHETIC-ISOLATED"));
    let reasons: String = quarantined
        .iter()
        .map(|item| item["reason"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        reasons.contains("authorization") || reasons.contains("authority"),
        "{reasons}"
    );
    assert!(
        reasons.contains("source") || reasons.contains("evidence"),
        "{reasons}"
    );
    assert!(reasons.contains("formula"), "{reasons}");
    assert!(reasons.contains("page table"), "{reasons}");
    assert!(reasons.contains("Synthetic"), "{reasons}");
    let negative_content_value: Value =
        serde_json::from_str(&fs::read_to_string(&negative_content).unwrap()).unwrap();
    assert_eq!(
        negative_content_value["clauses"].as_array().unwrap().len(),
        0,
        "quarantined clauses must not enter formal content"
    );
    let formula_checks = negative_report_value["formula_checks"].as_array().unwrap();
    assert!(formula_checks.iter().any(|check| check["ok"] == false));

    // Independent authorization list is mandatory: without it the synthetic
    // registry (self-filled Authorized/Verified + self-consistent hash) fails.
    let no_auth_validate = python(&[
        "validate-registry",
        "--registry",
        &path_str(&fixtures.join("synthetic_registry.json")),
    ]);
    assert_eq!(no_auth_validate.status.code(), Some(2));
    let no_auth_import = python(&[
        "import",
        "--registry",
        &path_str(&fixtures.join("synthetic_registry.json")),
        "--pages",
        &path_str(&fixtures.join("synthetic_pages.tsv")),
        "--clauses",
        &path_str(&fixtures.join("synthetic_clauses.tsv")),
        "--out",
        &path_str(&dir.join("no-auth-content.json")),
        "--report",
        &path_str(&dir.join("no-auth-report.json")),
    ]);
    assert_eq!(no_auth_import.status.code(), Some(2));

    // License and fingerprint mismatches in the review list are rejected.
    let auth_value: Value = serde_json::from_str(&fs::read_to_string(&auth_path).unwrap()).unwrap();
    for (label, field, replacement) in [
        ("license", "license", "forged license"),
        (
            "fingerprint",
            "content_fingerprint",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ),
    ] {
        let mut tampered = auth_value.clone();
        let entry = tampered["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["source_id"] == "SYN-TEST-002")
            .unwrap();
        entry[field] = Value::String(replacement.into());
        let tampered_path = dir.join(format!("tampered-{label}.json"));
        fs::write(
            &tampered_path,
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();
        let tampered_validate = python(&[
            "validate-registry",
            "--registry",
            &path_str(&fixtures.join("synthetic_registry.json")),
            "--authorization-list",
            &path_str(&tampered_path),
        ]);
        assert_eq!(
            tampered_validate.status.code(),
            Some(2),
            "tampered {label} must be rejected"
        );
    }
}

#[test]
fn rust_extended_builder_gate_forged_samples_legacy_compat_and_fault_degradation() {
    let dir = case_dir("fault");

    // Legacy v1 sample pack remains readable with existing search behavior.
    let legacy_path = dir.join("legacy-v1.sqlite");
    let legacy_manifest = build_sample_standards_pack(&legacy_path).unwrap();
    assert_eq!(legacy_manifest.schema_version, KNOWLEDGE_SCHEMA_VERSION);
    let legacy = StandardKnowledgePack::open_read_only(&legacy_path).unwrap();
    assert_eq!(legacy.manifest().schema_version, KNOWLEDGE_SCHEMA_VERSION);
    assert!(legacy.sources().unwrap().is_empty());
    assert!(
        legacy
            .clause_values("GB50014-2021-5.2.4")
            .unwrap()
            .is_empty()
    );
    let legacy_mandatory = legacy
        .search(&StandardsSearchRequest {
            mandatory_only: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(legacy_mandatory.total, 1);
    assert_eq!(
        legacy_mandatory.results[0].clause.clause_uid,
        "GB55026-2022-7.2.7"
    );
    let legacy_local = legacy
        .search(&StandardsSearchRequest {
            jurisdiction: Some("Local".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(legacy_local.total, 1);
    let legacy_historical = legacy
        .search(&StandardsSearchRequest {
            standard_code: Some("GB 50014-2006".into()),
            mode: StandardsSearchMode::Historical,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(legacy_historical.total, 1);
    // Scope filters on legacy packs carry no applicability metadata.
    let legacy_scoped = legacy
        .search_scoped(
            &StandardsSearchRequest::default(),
            &StandardsScopeFilter {
                discipline: Some("Drainage".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(legacy_scoped.total, 0);

    // Upgraded sample pack still works with v1 schema and partial repeal options.
    let upgraded_path = dir.join("legacy-v2.sqlite");
    build_sample_standards_pack_with_options(
        &upgraded_path,
        SamplePackOptions {
            pack_version: "2.0.0".into(),
            repeal_gb50014_2021_5_2_4: true,
        },
    )
    .unwrap();
    let upgraded = StandardKnowledgePack::open_read_only(&upgraded_path).unwrap();
    let old_current = upgraded
        .search(&StandardsSearchRequest {
            clause_no: Some("5.2.4".into()),
            standard_code: Some("GB 50014-2021".into()),
            mode: StandardsSearchMode::Current,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(old_current.total, 0);

    // Authorization gate: verified clause missing authorization is rejected.
    let mut clause = legacy_historical.results[0].clause.clone();
    clause.clause_uid = "MISSING-AUTH".into();
    clause.standard_code = "SYN-MISSING-AUTH".into();
    clause.status = "Active".into();
    clause.effective_until = None;
    clause.superseded_by = None;
    clause.authorization_scope.clear();
    let bad_content = ExtendedPackContent {
        clauses: vec![clause.clone()],
        ..Default::default()
    };
    let error = validate_extended_content(&bad_content, true).unwrap_err();
    assert!(matches!(error, KnowledgeError::Validation(_)));
    let bad_path = dir.join("bad.sqlite");
    assert!(matches!(
        build_extended_standards_pack(&bad_path, &bad_content, &ExtendedPackOptions::default()),
        Err(KnowledgeError::Validation(_))
    ));

    // Even if a pack is built without the authoring gate, formal search still
    // filters out clauses missing authorization scope.
    let permissive_path = dir.join("permissive.sqlite");
    let permissive = build_extended_standards_pack(
        &permissive_path,
        &bad_content,
        &ExtendedPackOptions {
            require_authorization: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(permissive.schema_version, KNOWLEDGE_SCHEMA_VERSION_V2);
    let permissive_pack = StandardKnowledgePack::open_read_only(&permissive_path).unwrap();
    let hidden = permissive_pack
        .search(&StandardsSearchRequest::default())
        .unwrap();
    assert_eq!(
        hidden.total, 0,
        "missing authorization clause must not be formally cited"
    );
    assert!(permissive_pack.sources().unwrap().is_empty());

    // Forged program content: self-filled Authorized/Verified source with a
    // self-consistent 64-hex hash and a linked Verified clause is rejected by
    // the v2 gate without an independent review list.
    let forged_source = SourceRegistryEntry {
        source_id: "FORGED-001".into(),
        standard_code: "FORGED-001".into(),
        edition: "forged".into(),
        title: "伪造样例".into(),
        jurisdiction: "Project".into(),
        authority: "self declared authority".into(),
        status: "Active".into(),
        effective_from: "2024-01-01".into(),
        effective_until: None,
        authorization_status: "Authorized".into(),
        authorization_scope: "self declared scope".into(),
        evidence_status: "Verified".into(),
        evidence_hash: "a".repeat(64),
        source_page: "SYN-P1".into(),
        license_notice: "forged license".into(),
        notes: "forged sample".into(),
    };
    let forged_clause = StandardClauseRecord {
        clause_uid: "FORGED-CLAUSE".into(),
        standard_code: "FORGED-001".into(),
        edition: "forged".into(),
        clause_no: "1.1".into(),
        title: "伪造正式样例条款".into(),
        summary: "伪造程序内置样例不得成为正式可执行引用。".into(),
        explanation_summary: String::new(),
        table_note: String::new(),
        jurisdiction: "Project".into(),
        effective_from: "2024-01-01".into(),
        effective_until: None,
        status: "Active".into(),
        superseded_by: None,
        normative_mandatory: Some(false),
        source_category: "StandardClause".into(),
        verification_status: "Verified".into(),
        source_page: "SYN-P1".into(),
        authorization_scope: "self declared scope".into(),
        authority_source: "self declared authority".into(),
    };
    let forged_content = ExtendedPackContent {
        clauses: vec![forged_clause],
        mappings: vec![RuleClauseMapping {
            rule_id: "forged.rule".into(),
            clause_uid: "FORGED-CLAUSE".into(),
            mapping_status: "verified".into(),
            note: "forged mapping".into(),
        }],
        sources: vec![forged_source.clone()],
        clause_sources: vec![ClauseSourceLink {
            clause_uid: "FORGED-CLAUSE".into(),
            source_id: "FORGED-001".into(),
        }],
        ..Default::default()
    };
    let forged_error = validate_extended_content(&forged_content, true).unwrap_err();
    let message = forged_error.to_string();
    assert!(
        message.contains("independent manual review"),
        "unexpected error: {message}"
    );
    assert!(matches!(
        build_extended_standards_pack(
            &dir.join("forged-gate.sqlite"),
            &forged_content,
            &ExtendedPackOptions::default()
        ),
        Err(KnowledgeError::Validation(_))
    ));

    // Even when built permissively, forged content has no reviewed_sources
    // binding, so formal search and rule mapping cannot expose it.
    let forged_permissive_path = dir.join("forged-permissive.sqlite");
    build_extended_standards_pack(
        &forged_permissive_path,
        &forged_content,
        &ExtendedPackOptions {
            require_authorization: false,
            ..Default::default()
        },
    )
    .unwrap();
    let forged_pack = StandardKnowledgePack::open_read_only(&forged_permissive_path).unwrap();
    assert!(forged_pack.formal_sources().unwrap().is_empty());
    assert_eq!(
        forged_pack
            .search(&StandardsSearchRequest::default())
            .unwrap()
            .total,
        0,
        "forged unreviewed sample must not be formally searchable"
    );
    assert!(
        forged_pack
            .mappings_for_rule("forged.rule")
            .unwrap()
            .is_empty(),
        "forged unreviewed sample must not be formally mapped"
    );

    // A review entry with a mismatched license or fingerprint is rejected.
    let mut wrong_review = AuthorizationReviewList {
        authorization_version: "test".into(),
        entries: vec![AuthorizationReviewEntry {
            source_id: forged_source.source_id.clone(),
            standard_code: forged_source.standard_code.clone(),
            edition: forged_source.edition.clone(),
            license: "wrong license".into(),
            content_fingerprint: forged_source.evidence_hash.clone(),
        }],
    };
    let mut forged_with_review = forged_content.clone();
    forged_with_review.reviewed_sources = vec![hydro_host::knowledge::ReviewedSource {
        source_id: forged_source.source_id.clone(),
        content_fingerprint: forged_source.evidence_hash.clone(),
    }];
    assert!(matches!(
        validate_extended_content_with_review(&forged_with_review, true, Some(&wrong_review)),
        Err(KnowledgeError::Validation(_))
    ));
    wrong_review.entries[0].license = forged_source.license_notice.clone();
    wrong_review.entries[0].content_fingerprint = "b".repeat(64);
    assert!(matches!(
        validate_extended_content_with_review(&forged_with_review, true, Some(&wrong_review)),
        Err(KnowledgeError::Validation(_))
    ));
    // With a matching independent review entry the same content is accepted.
    wrong_review.entries[0].content_fingerprint = forged_source.evidence_hash.clone();
    validate_extended_content_with_review(&forged_with_review, true, Some(&wrong_review)).unwrap();
    let reviewed_path = dir.join("forged-reviewed.sqlite");
    build_extended_standards_pack_with_review(
        &reviewed_path,
        &forged_content,
        &ExtendedPackOptions::default(),
        Some(&wrong_review),
    )
    .unwrap();
    let reviewed_pack = StandardKnowledgePack::open_read_only(&reviewed_path).unwrap();
    assert_eq!(
        reviewed_pack
            .search(&StandardsSearchRequest::default())
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        reviewed_pack
            .mappings_for_rule("forged.rule")
            .unwrap()
            .len(),
        1
    );

    // Missing / garbage / tampered packs degrade explicitly.
    let missing = dir.join("does-not-exist.sqlite");
    assert!(matches!(
        StandardKnowledgePack::open_read_only(&missing),
        Err(KnowledgeError::NotInstalled)
    ));
    let garbage = dir.join("garbage.sqlite");
    fs::write(&garbage, b"not a sqlite pack").unwrap();
    assert!(matches!(
        StandardKnowledgePack::open_read_only(&garbage),
        Err(KnowledgeError::Corrupted(_))
    ));

    // Tampering with a sidecar value must break the extended content hash.
    let fixtures = synthetic_dir();
    let auth_path = fixtures.join("synthetic_authorization.json");
    let (content_path, _) = import_synthetic(&dir);
    let pack_path = dir.join("synthetic-fault.sqlite");
    build_python_pack_with_auth(&content_path, &pack_path, "2.0.0", Some(&auth_path));
    let tampered_path = dir.join("tampered.sqlite");
    fs::copy(&pack_path, &tampered_path).unwrap();
    {
        let conn = rusqlite::Connection::open(&tampered_path).unwrap();
        conn.execute(
            "UPDATE clause_values SET note = note || ' tampered' WHERE clause_uid = 'SYN-NOTES-VALUES';",
            [],
        )
        .unwrap();
    }
    let error = StandardKnowledgePack::open_read_only(&tampered_path)
        .err()
        .expect("tampered sidecar must fail hash");
    assert!(matches!(error, KnowledgeError::Corrupted(_)));
    // Tampering with a source registry record is also detected.
    let tampered_source_path = dir.join("tampered-source.sqlite");
    fs::copy(&pack_path, &tampered_source_path).unwrap();
    {
        let conn = rusqlite::Connection::open(&tampered_source_path).unwrap();
        conn.execute(
            "UPDATE source_registry SET authorization_scope = 'forged' WHERE source_id = 'SYN-ISOLATED-001';",
            [],
        )
        .unwrap();
    }
    assert!(matches!(
        StandardKnowledgePack::open_read_only(&tampered_source_path),
        Err(KnowledgeError::Corrupted(_))
    ));
    // Tampering with reviewed_sources is detected too.
    let tampered_review_path = dir.join("tampered-review.sqlite");
    fs::copy(&pack_path, &tampered_review_path).unwrap();
    {
        let conn = rusqlite::Connection::open(&tampered_review_path).unwrap();
        conn.execute(
            "UPDATE reviewed_sources SET content_fingerprint = '0000000000000000000000000000000000000000000000000000000000000000' WHERE source_id = 'SYN-TEST-002';",
            [],
        )
        .unwrap();
    }
    assert!(matches!(
        StandardKnowledgePack::open_read_only(&tampered_review_path),
        Err(KnowledgeError::Corrupted(_))
    ));
    // Tokenizer/version mismatch degrades explicitly.
    let tokenizer_path = dir.join("tokenizer-mismatch.sqlite");
    fs::copy(&pack_path, &tokenizer_path).unwrap();
    {
        let conn = rusqlite::Connection::open(&tokenizer_path).unwrap();
        conn.execute(
            "UPDATE pack_manifest SET tokenizer_version = 'zh-pre-0';",
            [],
        )
        .unwrap();
    }
    assert!(matches!(
        StandardKnowledgePack::open_read_only(&tokenizer_path),
        Err(KnowledgeError::Corrupted(_))
    ));

    // A pending-review clause in a pack is excluded from formal search.
    let mut pending = clause;
    pending.clause_uid = "PENDING-REVIEW".into();
    pending.verification_status = "PendingReview".into();
    pending.authorization_scope = "公开条文定位与摘要（非全文）".into();
    pending.source_page = "§1".into();
    let pending_content = ExtendedPackContent {
        clauses: vec![pending],
        ..Default::default()
    };
    let pending_path = dir.join("pending.sqlite");
    build_extended_standards_pack(
        &pending_path,
        &pending_content,
        &ExtendedPackOptions {
            require_authorization: false,
            ..Default::default()
        },
    )
    .unwrap();
    let pending_pack = StandardKnowledgePack::open_read_only(&pending_path).unwrap();
    assert_eq!(
        pending_pack
            .search(&StandardsSearchRequest::default())
            .unwrap()
            .total,
        0
    );
}
