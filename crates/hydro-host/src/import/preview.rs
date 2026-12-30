//! Binary `HWG1` geometry preview bridge for cleaning-wizard draft sessions.

use hydro_domain::hydrograph::{CrsDefinition, TopologyGraph};

/// Encodes an import session draft [`TopologyGraph`] into an independent `HWG1` binary buffer
/// (`scenario_id = "import-draft:{session_id}:r{revision}"`) with optional polyline sections 16 & 17.
pub fn encode_draft_geometry_hwg1(
    session_id: &str,
    revision: u64,
    graph: &TopologyGraph,
    crs: &CrsDefinition,
) -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    {
        crate::network_binary::encode_topology_graph_hwg1(session_id, revision, graph, crs)
            .map_err(|e| format!("编码草稿 HWG1 二进制预览失败: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = (session_id, revision, graph, crs);
        Err("当前平台未启用 network_binary HWG1 编码模块".to_owned())
    }
}
