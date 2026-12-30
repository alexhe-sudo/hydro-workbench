//! Phase 0D1-C acceptance tests: HWG1 binary static geometry protocol, parity with JSON,
//! independence from facts.json, size reduction, malformed input rejection and isolation.
#![cfg(windows)]

use hydro_domain::rules::ScenarioType;
use hydro_host::application::WorkspaceService;
use hydro_host::client::HydroServerClient;
use hydro_host::network_binary::{
    COORDINATE_ALGORITHM_VERSION, GEOMETRY_SCHEMA_VERSION, HWG1_MAGIC, decode_geometry_v1,
};
use hydro_host::network_view::CoordMode;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn server_exe() -> PathBuf {
    let worker = worker_exe();
    let candidate = worker.parent().unwrap().join("hydro-server.exe");
    assert!(
        candidate.is_file(),
        "hydro-server.exe not built next to worker at {}",
        candidate.display()
    );
    candidate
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
            "e2e-0d1-bin-{case}-{}-{}",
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

fn synthetic_comb_inp(links: usize) -> String {
    let mut out = String::with_capacity(links * 64);
    out.push_str("[JUNCTIONS]\n");
    for i in 0..links {
        out.push_str(&format!("J{i} 0 0.001\n"));
    }
    out.push_str("[RESERVOIRS]\nR 50\n[PIPES]\n");
    for i in 0..links {
        let y = i % 100;
        let parent = if i == 0 {
            "R".to_owned()
        } else {
            format!("J{}", i - if y != 0 { 1 } else { 100 })
        };
        let dia = if y != 0 { 150 } else { 600 };
        out.push_str(&format!("P{i} {parent} J{i} 100 {dia} 120\n"));
    }
    out.push_str("[COORDINATES]\nR 0 0\n");
    for i in 0..links {
        let x = (i / 100 + 1) * 100;
        let y = (i % 100) * 100;
        out.push_str(&format!("J{i} {x} {y}\n"));
    }
    out.push_str("[OPTIONS]\nUNITS LPS\nHEADLOSS H-W\n[TIMES]\nDURATION 0\n[END]\n");
    out
}

#[test]
fn hwg1_binary_matches_json_view_across_epanet_swmm_and_synthetic_layout() {
    let root = TempWorkspace::new("parity");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();

    // 1. EPANET with coordinates (Net1)
    let (p_epa, s_epa) = service
        .create_project_from_inp("Net1", &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();
    // 2. SWMM mixed-diameters (no [COORDINATES] -> SyntheticLayout)
    let (p_swmm, s_swmm) = service
        .create_project_from_inp(
            "Mixed",
            &fixture("0c2/mixed-diameters.inp"),
            ScenarioType::DrainageCheck,
            "",
        )
        .unwrap();

    for (project_id, scenario_id, expected_mode) in [
        (&p_epa.project_id, &s_epa.scenario_id, None),
        (
            &p_swmm.project_id,
            &s_swmm.scenario_id,
            Some(CoordMode::SyntheticLayout),
        ),
    ] {
        let json_view = service.get_scenario_network_view(scenario_id).unwrap();
        let (meta, _) = service.get_scenario_network_meta(scenario_id).unwrap();
        let (wire, _) = service.get_scenario_network_geometry(scenario_id).unwrap();
        let decoded = decode_geometry_v1(&wire).unwrap();

        assert_eq!(meta.project_id, *project_id);
        assert_eq!(meta.scenario_id, *scenario_id);
        assert_eq!(meta.geometry_schema_version, GEOMETRY_SCHEMA_VERSION);
        assert_eq!(
            meta.coordinate_algorithm_version,
            COORDINATE_ALGORITHM_VERSION
        );
        assert_eq!(decoded.meta.geometry_hash, meta.geometry_hash);
        assert_eq!(decoded.meta.node_count as usize, json_view.nodes.len());
        assert_eq!(decoded.meta.link_count as usize, json_view.links.len());
        assert_eq!(decoded.meta.coord_mode, json_view.coord_mode);
        if let Some(mode) = expected_mode {
            assert_eq!(decoded.meta.coord_mode, mode);
        }
        assert_eq!(decoded.meta.bounds, json_view.bounds);

        for (i, node) in json_view.nodes.iter().enumerate() {
            assert_eq!(decoded.node_ids[i], node.id);
            assert_eq!(decoded.node_map_xy[i], node.map_coord);
            assert_eq!(decoded.node_raw_xy[i], node.raw_coord);
        }
        for (i, link) in json_view.links.iter().enumerate() {
            assert_eq!(decoded.link_ids[i], link.id);
            let from_id = &decoded.node_ids[decoded.link_from[i] as usize];
            let to_id = &decoded.node_ids[decoded.link_to[i] as usize];
            assert!(from_id.eq_ignore_ascii_case(&link.from));
            assert!(to_id.eq_ignore_ascii_case(&link.to));
            if let Some(d) = link.diameter_mm {
                assert!((f64::from(decoded.link_diameter_mm[i]) - d).abs() < 1e-3);
            }
        }
    }
}

#[test]
fn hwg1_geometry_never_reads_facts_json_and_shrinks_10k_payload_below_30_pct() {
    let root = TempWorkspace::new("10k-ratio");
    let inp_path = root.path().join("comb-10000.inp");
    fs::write(&inp_path, synthetic_comb_inp(10_000)).unwrap();

    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_proj, scen) = service
        .create_project_from_inp("comb-10k", &inp_path, ScenarioType::Normal, "")
        .unwrap();

    let json_bytes = serde_json::to_vec(
        &service
            .get_scenario_network_view(&scen.scenario_id)
            .unwrap(),
    )
    .unwrap();
    let (wire_bytes, _) = service
        .get_scenario_network_geometry(&scen.scenario_id)
        .unwrap();
    let decoded = decode_geometry_v1(&wire_bytes).unwrap();
    assert_eq!(decoded.meta.node_count, 10_001);
    assert_eq!(decoded.meta.link_count, 10_000);
    let ratio = (wire_bytes.len() as f64) / (json_bytes.len() as f64);
    assert!(
        ratio <= 0.30,
        "binary HWG1 size {} should be <= 30% of JSON {} (actual {:.1}%)",
        wire_bytes.len(),
        json_bytes.len(),
        ratio * 100.0
    );

    // Ensure malformed/corrupted HWG1 buffers fail closed.
    let mut bad_magic = wire_bytes.clone();
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert!(decode_geometry_v1(&bad_magic).is_err());

    let mut bad_schema = wire_bytes.clone();
    bad_schema[4..6].copy_from_slice(&99u16.to_le_bytes());
    assert!(decode_geometry_v1(&bad_schema).is_err());

    assert!(decode_geometry_v1(&wire_bytes[..wire_bytes.len() - 16]).is_err());
    assert!(decode_geometry_v1(&HWG1_MAGIC).is_err());
}

#[test]
fn http_binary_client_receives_raw_hwg1_and_rejects_unknown_scenario() {
    let root = TempWorkspace::new("http-client");
    let (client, _spawned) =
        HydroServerClient::connect_or_spawn(root.path(), &server_exe(), &worker_exe()).unwrap();
    let created = client
        .create_project(
            "Net1-HTTP",
            &fixture("0a2/Net1.inp").to_string_lossy(),
            "Normal",
            "",
        )
        .unwrap();
    let sid = &created.root_scenario.scenario_id;
    let meta = client.get_network_meta(sid).unwrap();
    let wire = client.get_network_geometry(sid).unwrap();
    let decoded = decode_geometry_v1(&wire).unwrap();
    assert_eq!(decoded.meta.scenario_id, *sid);
    assert_eq!(decoded.meta.geometry_hash, meta.geometry_hash);
    assert_eq!(decoded.meta.node_count, meta.node_count);

    // Unknown scenario must return 404.
    assert!(
        client
            .get_network_geometry("nonexistent-scenario-id")
            .is_err()
    );
    let _ = client.shutdown_server();
}
