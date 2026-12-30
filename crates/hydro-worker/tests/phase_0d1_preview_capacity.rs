//! Phase 0D1-B acceptance tests: bounded FIFO preview binding capacity (4096),
//! protected Gateway approval preservation, TTL expiry, explicit revocation,
//! constraint revision isolation and fail-closed capacity exhaustion.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::patch::{ElementSelector, PatchOperation, PatchPlan};
use hydro_domain::rules::ScenarioType;
use hydro_host::application::{MAX_PREVIEW_BINDINGS, WorkspaceService};
use hydro_host::constraints::{ConstraintField, ObjectType, ProjectConstraint};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(relative: &str) -> PathBuf {
    repo_root().join("fixtures").join(relative)
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = worker_exe().parent().unwrap().join(format!(
            "e2e-0d1-prev-{case}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tiny_plan() -> PatchPlan {
    PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["10".into()]),
            series: "K9".into(),
            step: 1,
            use_inner_diameter: false,
            update_roughness: false,
        }],
    }
}

#[test]
fn fifo_eviction_at_4095_4096_4097_and_8192_preserves_recent_and_protected_tokens() {
    let root = TempWorkspace::new("fifo-4096");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_proj, scen) = service
        .create_project_from_inp("Net1", &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let plan = tiny_plan();

    let preview_one = || {
        service
            .preview_scenario_patch(&scen.scenario_id, &plan, &catalog, None, &price_book)
            .unwrap()
    };

    // Issue 4096 previews; protect #1 (simulating active Gateway approval proposal).
    let first = preview_one();
    let protected_token = first.preview.preview_token.clone().unwrap();
    assert!(
        service.protect_preview_token(&protected_token, Instant::now() + Duration::from_secs(900))
    );

    let second = preview_one();
    let mut last = second.clone();
    for _ in 2..MAX_PREVIEW_BINDINGS {
        last = preview_one();
    }
    assert_eq!(service.preview_binding_count(), MAX_PREVIEW_BINDINGS);

    // 4097th preview: must NOT clear all 4096! Must preserve protected #1 and recent #4096,
    // while evicting oldest unprotected #2.
    let p4097 = preview_one();
    assert_eq!(service.preview_binding_count(), MAX_PREVIEW_BINDINGS);

    // #2 was evicted -> branching with #2 must fail closed.
    assert!(
        service
            .branch_scenario(
                &scen.scenario_id,
                "evicted-second",
                ScenarioType::Normal,
                &plan,
                &second.preview,
                &catalog,
                "",
            )
            .is_err()
    );

    // Push up to 8192 total previews: protected #1 MUST still survive!
    for _ in (MAX_PREVIEW_BINDINGS + 1)..8192 {
        last = preview_one();
    }
    assert_eq!(service.preview_binding_count(), MAX_PREVIEW_BINDINGS);

    // Protected #1 still branches cleanly!
    service
        .branch_scenario(
            &scen.scenario_id,
            "protected-first",
            ScenarioType::Normal,
            &plan,
            &first.preview,
            &catalog,
            "",
        )
        .unwrap();
    // Recent #8192 also branches cleanly!
    service
        .branch_scenario(
            &scen.scenario_id,
            "recent-8192",
            ScenarioType::Normal,
            &plan,
            &last.preview,
            &catalog,
            "",
        )
        .unwrap();
    // #4097 was evicted by the second wave (8192 - 4096 = 4096) -> fails closed.
    assert!(
        service
            .branch_scenario(
                &scen.scenario_id,
                "evicted-4097",
                ScenarioType::Normal,
                &plan,
                &p4097.preview,
                &catalog,
                "",
            )
            .is_err()
    );
}

#[test]
fn exhausted_protected_capacity_ttl_revocation_and_revision_isolation_fail_closed() {
    let root = TempWorkspace::new("exhausted-and-rev");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (proj, scen) = service
        .create_project_from_inp("Net1", &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();
    let (_proj2, scen2) = service
        .create_project_from_inp("Net1-B", &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let plan = tiny_plan();

    // 1. Capacity exhaustion when ALL entries are protected -> explicit Conflict error.
    service.set_preview_binding_capacity(3);
    let mut protected = Vec::new();
    for _ in 0..3 {
        let p = service
            .preview_scenario_patch(&scen.scenario_id, &plan, &catalog, None, &price_book)
            .unwrap();
        let tok = p.preview.preview_token.clone().unwrap();
        assert!(service.protect_preview_token(&tok, Instant::now() + Duration::from_secs(300)));
        protected.push((tok, p));
    }
    let err = service
        .preview_scenario_patch(&scen.scenario_id, &plan, &catalog, None, &price_book)
        .unwrap_err();
    assert!(
        err.to_string().contains("exhausted"),
        "expected capacity exhaustion error, got: {err}"
    );

    // 2. Explicit revocation frees slot and invalidates revoked token.
    service.revoke_preview_token(&protected[0].0);
    assert!(
        service
            .branch_scenario(
                &scen.scenario_id,
                "revoked",
                ScenarioType::Normal,
                &plan,
                &protected[0].1.preview,
                &catalog,
                "",
            )
            .is_err()
    );

    // 3. TTL expiry frees slot and invalidates expired token.
    service.set_preview_binding_capacity(16);
    service.set_preview_binding_ttl(Duration::from_millis(20));
    let short_lived = service
        .preview_scenario_patch(&scen.scenario_id, &plan, &catalog, None, &price_book)
        .unwrap();
    std::thread::sleep(Duration::from_millis(40));
    assert!(
        service
            .branch_scenario(
                &scen.scenario_id,
                "expired",
                ScenarioType::Normal,
                &plan,
                &short_lived.preview,
                &catalog,
                "",
            )
            .is_err()
    );

    // 4. Cross-scenario token misuse fails closed.
    service.set_preview_binding_ttl(Duration::from_secs(300));
    let fresh = service
        .preview_scenario_patch(&scen.scenario_id, &plan, &catalog, None, &price_book)
        .unwrap();
    assert!(
        service
            .branch_scenario(
                &scen2.scenario_id,
                "cross-scenario",
                ScenarioType::Normal,
                &plan,
                &fresh.preview,
                &catalog,
                "",
            )
            .is_err()
    );

    // 5. Constraint revision bump + re-preview of the SAME plan never refreshes old token.
    service
        .confirm_constraint(
            &proj.project_id,
            ProjectConstraint {
                constraint_id: "hc-0d1".into(),
                project_id: proj.project_id.clone(),
                model_version: proj.base_doc_hash.clone(),
                scenario_ids: vec![scen.scenario_id.clone()],
                object_type: ObjectType::Pipe,
                object_ids: vec!["11".into()],
                fields: vec![ConstraintField::Diameter],
                expires_at: 2_000_000_000,
            },
        )
        .unwrap();
    let repreview = service
        .preview_scenario_patch(&scen.scenario_id, &plan, &catalog, None, &price_book)
        .unwrap();
    assert_eq!(repreview.constraint_revision, 1);
    assert_eq!(fresh.constraint_revision, 0);
    // Old token at rev 0 MUST still fail closed even after re-previewing same plan at rev 1.
    assert!(
        service
            .branch_scenario(
                &scen.scenario_id,
                "stale-rev-0",
                ScenarioType::Normal,
                &plan,
                &fresh.preview,
                &catalog,
                "",
            )
            .is_err()
    );
}
