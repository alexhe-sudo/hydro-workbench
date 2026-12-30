//! Bounded, checksum-verified chunked time-series result reader (`results.idx` + `results.bin`)
//! and `HWR1` binary slice wire encoder/decoder.
//!
//! Uses standard `BufReader` + `Seek` + `read_exact` (zero unsafe code, zero extra crates),
//! verifies BLAKE3 digest on every chunk read, maintains a bounded decoded chunk cache
//! (default 64 MiB), and pins active runs so retention never deletes chunks mid-read.

use crate::protocol::{
    CHUNK_CODEC_RAW_LE_F32, Engine, RESULT_CHUNKS_FILENAME, RESULT_INDEX_FILENAME,
    RESULT_INDEX_SCHEMA_VERSION, ResultChunkEntry, ResultElementKind, ResultIndex,
    ResultMetricSpec, ResultSummaryArrays, hash,
};
use hydro_domain::facts::ExtremeSource;
use hydro_domain::output_plan::OutputPlan;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufReader, Error, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

pub const HWR1_MAGIC: [u8; 4] = *b"HWR1";
pub const RESULT_SLICE_SCHEMA_VERSION: u16 = 1;
pub const DEFAULT_CHUNK_CACHE_BUDGET_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_SLICE_FRAMES_PER_REQUEST: u32 = 128;
pub const MAX_SLICE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_CONCURRENT_SLICE_REQUESTS: usize = 8;

/// Bidirectional index remap between result-native element indices and HWG1 geometry indices,
/// keyed by canonical case-insensitive element ID (`element_kind + canonical_id`).
#[derive(Debug, Clone)]
pub struct ElementIdRemap {
    /// For each geometry index `g` in `0..geom_ids.len()`, yields `Some(result_idx)` or `None`.
    pub geom_to_result: Vec<Option<usize>>,
    /// For each result index `r` in `0..result_ids.len()`, yields `Some(geom_idx)` or `None`
    /// (the latter only permitted for unmodeled preserved SWMM sections such as `[OUTLETS]`/`[DIVIDERS]`).
    pub result_to_geom: Vec<Option<usize>>,
}

/// Builds a strict 1-to-1 remap from result IDs into HWG1 geometry index order.
/// Always rejects duplicate IDs on either side; rejects unmapped result IDs unless
/// `allow_extra_result_elements` is true (e.g. SWMM models preserving `[OUTLETS]`/`[DIVIDERS]`).
pub fn build_element_remap(
    kind_label: &str,
    result_ids: &[String],
    geom_ids: &[String],
    allow_extra_result_elements: bool,
) -> io::Result<ElementIdRemap> {
    let mut geom_lookup: HashMap<String, usize> = HashMap::with_capacity(geom_ids.len());
    for (g_idx, id) in geom_ids.iter().enumerate() {
        let key = id.to_ascii_uppercase();
        if geom_lookup.insert(key, g_idx).is_some() {
            return Err(invalid_data(format!(
                "duplicate geometry {kind_label} ID: {id}"
            )));
        }
    }
    let mut seen_result: HashSet<String> = HashSet::with_capacity(result_ids.len());
    let mut geom_to_result = vec![None; geom_ids.len()];
    let mut result_to_geom = Vec::with_capacity(result_ids.len());
    let mut mapped_count = 0usize;
    for (r_idx, id) in result_ids.iter().enumerate() {
        let key = id.to_ascii_uppercase();
        if !seen_result.insert(key.clone()) {
            return Err(invalid_data(format!(
                "duplicate result {kind_label} ID: {id}"
            )));
        }
        match geom_lookup.get(&key).copied() {
            Some(g_idx) => {
                geom_to_result[g_idx] = Some(r_idx);
                result_to_geom.push(Some(g_idx));
                mapped_count += 1;
            }
            None if allow_extra_result_elements => {
                result_to_geom.push(None);
            }
            None => {
                return Err(invalid_data(format!(
                    "result {kind_label} ID {id:?} does not exist in scenario geometry"
                )));
            }
        }
    }
    if !geom_ids.is_empty() && !result_ids.is_empty() && mapped_count == 0 {
        return Err(invalid_data(format!(
            "result {kind_label} IDs have zero overlap with scenario geometry"
        )));
    }
    Ok(ElementIdRemap {
        geom_to_result,
        result_to_geom,
    })
}

fn remap_optional_f64_vec(
    src: &[Option<f64>],
    geom_to_result: &[Option<usize>],
) -> Vec<Option<f64>> {
    if src.is_empty() {
        return Vec::new();
    }
    geom_to_result
        .iter()
        .map(|slot| slot.and_then(|r_idx| src.get(r_idx).copied().flatten()))
        .collect()
}

/// Reorders a `ResultSummaryArrays` from solver-native index order into HWG1 geometry index order.
pub fn remap_summary_to_geometry(
    summary: &ResultSummaryArrays,
    node_remap: &ElementIdRemap,
    link_remap: &ElementIdRemap,
) -> ResultSummaryArrays {
    ResultSummaryArrays {
        node_primary: remap_optional_f64_vec(&summary.node_primary, &node_remap.geom_to_result),
        node_secondary: remap_optional_f64_vec(&summary.node_secondary, &node_remap.geom_to_result),
        link_primary: remap_optional_f64_vec(&summary.link_primary, &link_remap.geom_to_result),
        link_secondary: remap_optional_f64_vec(&summary.link_secondary, &link_remap.geom_to_result),
        extreme_node_id: summary.extreme_node_id.clone(),
        extreme_link_id: summary.extreme_link_id.clone(),
    }
}

pub const SEC_SLICE_TIME_SECONDS: u32 = 1;
pub const SEC_SLICE_VALIDITY: u32 = 2;
pub const SEC_SLICE_VALUES_F32: u32 = 3;
const CHUNK_STREAM_BUFFER_BYTES: usize = 64 * 1024;

/// JSON response for `GET /api/v1/scenarios/:sid/runs/:rid/result-meta`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultMeta {
    pub project_id: String,
    pub scenario_id: String,
    pub run_id: String,
    pub engine: String,
    pub has_chunks: bool,
    pub model_hash: String,
    pub geometry_hash: String,
    pub output_plan: Option<OutputPlan>,
    pub report_start_seconds: i64,
    pub report_step_seconds: i64,
    pub frame_count: u32,
    pub time_seconds: Vec<i64>,
    pub time_chunk_frames: u32,
    pub spatial_chunk_elements: u32,
    pub node_count: u32,
    pub link_count: u32,
    pub metrics: Vec<ResultMetricSpec>,
    pub summary: ResultSummaryArrays,
}

/// Embedded JSON metadata inside `HWR1` wire slice response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultSliceBinaryMeta {
    pub scenario_id: String,
    pub run_id: String,
    pub metric: String,
    pub unit: String,
    pub element_kind: ResultElementKind,
    pub source: ExtremeSource,
    pub geometry_hash: String,
    pub frame_start: u32,
    pub frame_count: u32,
    pub element_start: u32,
    pub element_count: u32,
    pub covered_count: u32,
    pub applicable_count: u32,
}

/// Single time-series sample for `result-series` JSON endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesPoint {
    pub time_seconds: i64,
    pub value: Option<f64>,
}

/// JSON response for `GET /api/v1/scenarios/:sid/runs/:rid/result-series`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElementSeriesResponse {
    pub scenario_id: String,
    pub run_id: String,
    pub metric: String,
    pub unit: String,
    pub element_id: String,
    pub element_kind: ResultElementKind,
    pub source: ExtremeSource,
    pub points: Vec<SeriesPoint>,
}

/// Decoded chunk payload cached in memory: explicit validity bitmap + LE f32 value bytes.
#[derive(Debug, Clone)]
pub struct DecodedChunk {
    pub frame_start: u32,
    pub frame_count: u32,
    pub element_start: u32,
    pub element_count: u32,
    pub validity_bitmap: Vec<u8>,
    /// Raw little-endian f32 bytes, 4 bytes per cell (`frame_count * element_count` cells).
    pub values_le: Vec<u8>,
}

impl DecodedChunk {
    fn approx_bytes(&self) -> usize {
        self.validity_bitmap.len() + self.values_le.len() + 64
    }

    pub fn get(&self, local_frame: usize, local_elem: usize) -> Option<f32> {
        if local_frame >= self.frame_count as usize || local_elem >= self.element_count as usize {
            return None;
        }
        let cell = local_frame
            .checked_mul(self.element_count as usize)?
            .checked_add(local_elem)?;
        let byte_idx = cell >> 3;
        let value_off = cell.checked_mul(4)?;
        if byte_idx >= self.validity_bitmap.len() || value_off + 4 > self.values_le.len() {
            return None;
        }
        let valid = (self.validity_bitmap[byte_idx] & (1u8 << (cell & 7))) != 0;
        if valid {
            let v = f32::from_le_bytes([
                self.values_le[value_off],
                self.values_le[value_off + 1],
                self.values_le[value_off + 2],
                self.values_le[value_off + 3],
            ]);
            v.is_finite().then_some(v)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ChunkCacheKey {
    run_id: String,
    metric: String,
    frame_start: u32,
    element_start: u32,
}

#[derive(Clone)]
enum CachedChunk {
    Full(Arc<DecodedChunk>),
    Column {
        group_start: usize,
        group_width: usize,
        /// Row-major `frame_count * group_width` cells for columns
        /// `[group_start .. group_start + group_width)`.
        values: Arc<Vec<Option<f32>>>,
    },
}

impl CachedChunk {
    fn approx_bytes(&self) -> usize {
        match self {
            CachedChunk::Full(chunk) => chunk.approx_bytes(),
            CachedChunk::Column { values, .. } => {
                values.len() * std::mem::size_of::<Option<f32>>() + 64
            }
        }
    }
}

/// Returns the 8-column-aligned cache group containing `local_e` and its actual width
/// (the final group may be narrower than 8 columns).
fn column_group_bounds(local_e: usize, element_count: usize) -> (usize, usize) {
    let group_start = local_e & !7;
    let group_end = (group_start + 8).min(element_count);
    (group_start, group_end - group_start)
}

fn chunk_cache_key(run_id: &str, entry: &ResultChunkEntry) -> ChunkCacheKey {
    ChunkCacheKey {
        run_id: run_id.to_owned(),
        metric: entry.metric.clone(),
        frame_start: entry.frame_start,
        element_start: entry.element_start,
    }
}

// A typical 16 x 8192 raw chunk including validity bits occupies 528 KiB.
// Charge the larger single-point read buffer against unused cache capacity.
const SERIES_BUFFER_BYTES: usize = 544 * 1024;
const SERIES_EXTRA_BYTES: usize = SERIES_BUFFER_BYTES - CHUNK_STREAM_BUFFER_BYTES;

struct SeriesReservation<'a>(&'a Mutex<ChunkCacheInner>);

impl Drop for SeriesReservation<'_> {
    fn drop(&mut self) {
        if let Ok(mut cache) = self.0.lock() {
            cache.reserved_bytes -= SERIES_EXTRA_BYTES;
        }
    }
}

struct ChunkCacheInner {
    reserved_bytes: usize,
    budget_bytes: usize,
    used_bytes: usize,
    entries: HashMap<ChunkCacheKey, CachedChunk>,
    order: VecDeque<ChunkCacheKey>,
    index_cache: HashMap<String, (Arc<ResultIndex>, String)>,
    index_order: VecDeque<String>,
}

impl ChunkCacheInner {
    fn trim_to(&mut self, limit: usize) {
        while self.used_bytes > limit {
            let Some(key) = self.order.pop_front() else {
                break;
            };
            if let Some(chunk) = self.entries.remove(&key) {
                self.used_bytes -= chunk.approx_bytes();
            }
        }
    }
}

const REMAP_CACHE_MAX_ENTRIES: usize = 32;
const REMAP_CACHE_BUDGET_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RemapCacheKey {
    run_id: String,
    index_digest: String,
    element_kind: ResultElementKind,
    geometry_hash: String,
    allow_extra_result_elements: bool,
    result_count: usize,
    geom_count: usize,
}

struct RemapCacheInner {
    entries: HashMap<RemapCacheKey, Arc<ElementIdRemap>>,
    order: VecDeque<RemapCacheKey>,
    used_bytes: usize,
    budget_bytes: usize,
    max_entries: usize,
}

fn remap_approx_bytes(remap: &ElementIdRemap) -> usize {
    remap.geom_to_result.len() * std::mem::size_of::<Option<usize>>()
        + remap.result_to_geom.len() * std::mem::size_of::<Option<usize>>()
        + 64
}

/// Thread-safe bounded chunk store with active-reader pinning.
pub struct ResultStore {
    cache: Mutex<ChunkCacheInner>,
    remap_cache: Mutex<RemapCacheInner>,
    active_readers: Mutex<HashMap<String, usize>>,
}

/// RAII pin guard ensuring a run's chunks cannot be pruned while being read.
pub struct ActiveReaderGuard<'a> {
    store: &'a ResultStore,
    run_id: String,
}

impl Drop for ActiveReaderGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.store.active_readers.lock()
            && let Some(count) = map.get_mut(&self.run_id)
        {
            if *count <= 1 {
                map.remove(&self.run_id);
            } else {
                *count -= 1;
            }
        }
    }
}

impl ResultStore {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            cache: Mutex::new(ChunkCacheInner {
                reserved_bytes: 0,
                budget_bytes: budget_bytes.max(1024 * 1024),
                used_bytes: 0,
                entries: HashMap::new(),
                order: VecDeque::new(),
                index_cache: HashMap::new(),
                index_order: VecDeque::new(),
            }),
            remap_cache: Mutex::new(RemapCacheInner {
                entries: HashMap::new(),
                order: VecDeque::new(),
                used_bytes: 0,
                budget_bytes: REMAP_CACHE_BUDGET_BYTES,
                max_entries: REMAP_CACHE_MAX_ENTRIES,
            }),
            active_readers: Mutex::new(HashMap::new()),
        }
    }

    pub fn pin_run(&self, run_id: &str) -> ActiveReaderGuard<'_> {
        if let Ok(mut map) = self.active_readers.lock() {
            *map.entry(run_id.to_owned()).or_insert(0) += 1;
        }
        ActiveReaderGuard {
            store: self,
            run_id: run_id.to_owned(),
        }
    }

    pub fn active_run_ids(&self) -> Vec<String> {
        self.active_readers
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn cached_bytes(&self) -> usize {
        self.cache.lock().map(|c| c.used_bytes).unwrap_or(0)
    }

    pub fn budget_bytes(&self) -> usize {
        self.cache.lock().map(|c| c.budget_bytes).unwrap_or(0)
    }

    /// Loads and strictly validates `results.idx` against `results.bin` size and trusted
    /// engine + model_hash + `results.idx` BLAKE3 digest bindings.
    pub fn load_index_verified(
        &self,
        run_id: &str,
        artifact_dir: &Path,
        expected_engine: Option<Engine>,
        expected_model_hash: Option<&str>,
        expected_index_blake3: Option<&str>,
    ) -> io::Result<Arc<ResultIndex>> {
        self.load_index_verified_with_hash(
            run_id,
            artifact_dir,
            expected_engine,
            expected_model_hash,
            expected_index_blake3,
        )
        .map(|(arc, _)| arc)
    }

    fn load_index_verified_with_hash(
        &self,
        run_id: &str,
        artifact_dir: &Path,
        expected_engine: Option<Engine>,
        expected_model_hash: Option<&str>,
        expected_index_blake3: Option<&str>,
    ) -> io::Result<(Arc<ResultIndex>, String)> {
        let (arc, actual_idx_blake3) = self.load_index_with_hash(run_id, artifact_dir)?;
        if let Some(expected_hash) = expected_index_blake3
            && actual_idx_blake3 != expected_hash
        {
            return Err(invalid_data(format!(
                "results.idx blake3 {} does not match manifest result_index_blake3 {expected_hash}",
                actual_idx_blake3
            )));
        }
        if let Some(eng) = expected_engine
            && arc.engine != eng
        {
            return Err(invalid_data(format!(
                "results.idx engine {:?} does not match expected {:?}",
                arc.engine, eng
            )));
        }
        if let Some(hash_str) = expected_model_hash {
            let actual_norm = arc
                .model_hash
                .strip_prefix("blake3:")
                .unwrap_or(&arc.model_hash);
            let expected_norm = hash_str.strip_prefix("blake3:").unwrap_or(hash_str);
            if actual_norm != expected_norm {
                return Err(invalid_data(format!(
                    "results.idx model_hash {} does not match expected {hash_str}",
                    arc.model_hash
                )));
            }
        }
        Ok((arc, actual_idx_blake3))
    }

    /// Returns a validated element remap, caching it only after
    /// `build_element_remap` succeeds against the verified index + geometry.
    fn remap_for(
        &self,
        key: RemapCacheKey,
        kind_label: &str,
        result_ids: &[String],
        geom_ids: &[String],
        allow_extra_result_elements: bool,
    ) -> io::Result<Arc<ElementIdRemap>> {
        if let Ok(guard) = self.remap_cache.lock()
            && let Some(existing) = guard.entries.get(&key)
        {
            return Ok(Arc::clone(existing));
        }
        let built = Arc::new(build_element_remap(
            kind_label,
            result_ids,
            geom_ids,
            allow_extra_result_elements,
        )?);
        self.insert_remap_cache(key, Arc::clone(&built));
        Ok(built)
    }

    fn insert_remap_cache(&self, key: RemapCacheKey, remap: Arc<ElementIdRemap>) {
        let cost = remap_approx_bytes(&remap);
        if let Ok(mut guard) = self.remap_cache.lock() {
            if guard.entries.contains_key(&key) || cost > guard.budget_bytes {
                return;
            }
            while guard.entries.len() >= guard.max_entries
                || guard.used_bytes.saturating_add(cost) > guard.budget_bytes
            {
                let Some(evict) = guard.order.pop_front() else {
                    break;
                };
                if let Some(removed) = guard.entries.remove(&evict) {
                    guard.used_bytes = guard
                        .used_bytes
                        .saturating_sub(remap_approx_bytes(&removed));
                }
            }
            guard.used_bytes = guard.used_bytes.saturating_add(cost);
            guard.entries.insert(key.clone(), remap);
            guard.order.push_back(key);
        }
    }

    /// Loads and strictly validates `results.idx` against `results.bin` size.
    pub fn load_index(&self, run_id: &str, artifact_dir: &Path) -> io::Result<Arc<ResultIndex>> {
        self.load_index_with_hash(run_id, artifact_dir)
            .map(|(arc, _)| arc)
    }

    fn load_index_with_hash(
        &self,
        run_id: &str,
        artifact_dir: &Path,
    ) -> io::Result<(Arc<ResultIndex>, String)> {
        if let Ok(guard) = self.cache.lock()
            && let Some((existing, digest)) = guard.index_cache.get(run_id)
        {
            return Ok((Arc::clone(existing), digest.clone()));
        }

        let idx_path = validated_regular_file(&artifact_dir.join(RESULT_INDEX_FILENAME))?;
        let bin_path = validated_regular_file(&artifact_dir.join(RESULT_CHUNKS_FILENAME))?;
        let bin_len = fs::symlink_metadata(&bin_path)?.len();
        let idx_bytes = fs::read(&idx_path)?;
        let actual_idx_blake3 = hash(&idx_bytes);
        let index: ResultIndex = serde_json::from_slice(&idx_bytes)
            .map_err(|e| invalid_data(format!("corrupt results.idx: {e}")))?;
        validate_result_index(&index, bin_len)?;
        let arc = Arc::new(index);
        if let Ok(mut guard) = self.cache.lock()
            && !guard.index_cache.contains_key(run_id)
        {
            if guard.index_cache.len() >= 32
                && let Some(evict) = guard.index_order.pop_front()
            {
                guard.index_cache.remove(&evict);
            }
            guard.index_cache.insert(
                run_id.to_owned(),
                (Arc::clone(&arc), actual_idx_blake3.clone()),
            );
            guard.index_order.push_back(run_id.to_owned());
        }
        Ok((arc, actual_idx_blake3))
    }

    fn reserve_series_buffer(&self, allow_eviction: bool) -> Option<SeriesReservation<'_>> {
        let mut cache = self.cache.lock().ok()?;
        let reserved = cache.reserved_bytes.checked_add(SERIES_EXTRA_BYTES)?;
        let limit = cache.budget_bytes.checked_sub(reserved)?;
        if cache.used_bytes > limit {
            // Only multi-chunk scans may displace cached data. Bound both
            // concurrent reservations and the FIFO prefix a single scan may
            // evict to 1/16 of the budget (4 MiB at the default capacity).
            let cap = cache.budget_bytes / 16;
            if !allow_eviction || reserved > cap {
                return None;
            }
            // Check first so an oversized oldest entry causes a clean fallback.
            let mut reclaim = 0;
            for key in &cache.order {
                reclaim += cache.entries.get(key)?.approx_bytes();
                if reclaim > cap {
                    return None;
                }
                if reclaim >= cache.used_bytes - limit {
                    break;
                }
            }
            if reclaim < cache.used_bytes - limit {
                return None;
            }
            cache.trim_to(limit);
        }
        cache.reserved_bytes = reserved;
        Some(SeriesReservation(&self.cache))
    }

    fn insert_cache_entry(&self, key: ChunkCacheKey, entry: CachedChunk) {
        let cost = entry.approx_bytes();
        if let Ok(mut guard) = self.cache.lock() {
            let available = guard.budget_bytes - guard.reserved_bytes;
            if cost > available {
                return;
            }
            if let Some(old) = guard.entries.remove(&key) {
                guard.used_bytes = guard.used_bytes.saturating_sub(old.approx_bytes());
                // A newly decoded full chunk should not inherit the age of a
                // small column. Keep ordinary column swaps constant-time.
                let promoted = matches!(old, CachedChunk::Column { .. })
                    && matches!(entry, CachedChunk::Full(_));
                if !promoted && guard.used_bytes.saturating_add(cost) <= available {
                    guard.used_bytes += cost;
                    guard.entries.insert(key, entry);
                    return;
                }
                // Remove the old slot before trimming so promotions and
                // replacements requiring space are queued exactly once.
                guard.order.retain(|queued| queued != &key);
            }
            guard.trim_to(available - cost);
            guard.used_bytes = guard.used_bytes.saturating_add(cost);
            guard.entries.insert(key.clone(), entry);
            guard.order.push_back(key);
        }
    }

    fn lookup_cached_chunk(&self, key: &ChunkCacheKey) -> Option<CachedChunk> {
        self.cache
            .lock()
            .ok()
            .and_then(|guard| guard.entries.get(key).cloned())
    }

    /// Reads one chunk via `BufReader` + `Seek` + `read_exact`, verifies its BLAKE3 digest,
    /// and caches the decoded chunk within the bounded memory budget.
    fn load_chunk(
        &self,
        run_id: &str,
        bin_path: &Path,
        entry: &ResultChunkEntry,
    ) -> io::Result<Arc<DecodedChunk>> {
        let mut reader = None;
        self.load_chunk_cached(run_id, bin_path, entry, &mut reader)
    }

    /// Same as `load_chunk` but reuses an already-open buffered reader across chunks.
    /// Only verified, decoded chunks are inserted into the bounded cache.
    fn load_chunk_cached(
        &self,
        run_id: &str,
        bin_path: &Path,
        entry: &ResultChunkEntry,
        reader: &mut Option<BufReader<File>>,
    ) -> io::Result<Arc<DecodedChunk>> {
        let key = chunk_cache_key(run_id, entry);
        if let Some(CachedChunk::Full(hit)) = self.lookup_cached_chunk(&key) {
            return Ok(hit);
        }

        if entry.codec != CHUNK_CODEC_RAW_LE_F32 {
            return Err(invalid_data(format!(
                "unsupported chunk codec {}",
                entry.codec
            )));
        }
        let stored_len = usize::try_from(entry.stored_length)
            .map_err(|_| invalid_data("chunk stored_length exceeds usize"))?;
        let mut raw = vec![0u8; stored_len];
        if reader.is_none() {
            let file = File::open(bin_path)?;
            *reader = Some(BufReader::with_capacity(CHUNK_STREAM_BUFFER_BYTES, file));
        }
        {
            let buf_reader = reader.as_mut().expect("reader initialized");
            buf_reader.seek(SeekFrom::Start(entry.offset))?;
            buf_reader.read_exact(&mut raw)?;
        }

        let actual_hash = hash(&raw);
        if actual_hash != entry.blake3 {
            return Err(invalid_data(format!(
                "chunk checksum mismatch for {} frame={} elem={}: expected {}, got {}",
                entry.metric, entry.frame_start, entry.element_start, entry.blake3, actual_hash
            )));
        }

        let decoded = Arc::new(decode_chunk_payload(entry, &raw)?);
        self.insert_cache_entry(key, CachedChunk::Full(Arc::clone(&decoded)));
        Ok(decoded)
    }

    /// Bounds parallel chunk verification by CPU availability and a fraction of the
    /// configured cache budget so in-flight raw + decoded chunks stay bounded.
    fn slice_worker_count(&self, misses: &[&ResultChunkEntry]) -> usize {
        if misses.len() <= 1 {
            return 1;
        }
        let available = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        if available <= 1 {
            return 1;
        }
        let budget = self.budget_bytes();
        let max_stored = misses
            .iter()
            .map(|entry| entry.stored_length)
            .max()
            .unwrap_or(0) as usize;
        let per_worker = max_stored.saturating_mul(2).max(1);
        let budget_bound = (budget / per_worker).max(1);
        available.min(8).min(budget_bound).min(misses.len())
    }

    /// Reads `[frame_start .. frame_start + frame_count)` for one metric across all elements,
    /// remapping solver-native indices into HWG1 geometry index order, and encodes it into `HWR1`.
    #[allow(clippy::too_many_arguments)]
    pub fn read_slice_v1(
        &self,
        scenario_id: &str,
        run_id: &str,
        geometry_hash: &str,
        artifact_dir: &Path,
        expected_engine: Option<Engine>,
        expected_model_hash: Option<&str>,
        expected_index_blake3: Option<&str>,
        geom_node_ids: &[String],
        geom_link_ids: &[String],
        allow_extra_result_elements: bool,
        metric: &str,
        frame_start: u32,
        frame_count: u32,
    ) -> io::Result<Vec<u8>> {
        let _pin = self.pin_run(run_id);
        if frame_count == 0 || frame_count > MAX_SLICE_FRAMES_PER_REQUEST {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "result-slice count must be in 1..={MAX_SLICE_FRAMES_PER_REQUEST}, got {frame_count}"
                ),
            ));
        }
        let (index, index_digest) = self.load_index_verified_with_hash(
            run_id,
            artifact_dir,
            expected_engine,
            expected_model_hash,
            expected_index_blake3,
        )?;
        let bin_path = validated_regular_file(&artifact_dir.join(RESULT_CHUNKS_FILENAME))?;
        let total_frames = index.time_seconds.len() as u32;
        let frame_end = frame_start
            .checked_add(frame_count)
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "frame range overflow"))?;
        if frame_start >= total_frames || frame_end > total_frames {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "frame range [{frame_start}..{frame_end}) out of bounds (total_frames={total_frames})"
                ),
            ));
        }

        let spec = index
            .metrics
            .iter()
            .find(|m| m.metric == metric)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::NotFound,
                    format!("metric {metric:?} not found in run {run_id}"),
                )
            })?;

        let (result_ids, geom_ids, kind_label) = match spec.element_kind {
            ResultElementKind::Node => (&index.node_ids[..], geom_node_ids, "node"),
            ResultElementKind::Link => (&index.link_ids[..], geom_link_ids, "link"),
        };
        let remap_key = RemapCacheKey {
            run_id: run_id.to_owned(),
            index_digest,
            element_kind: spec.element_kind,
            geometry_hash: geometry_hash.to_owned(),
            allow_extra_result_elements,
            result_count: result_ids.len(),
            geom_count: geom_ids.len(),
        };
        let remap = self.remap_for(
            remap_key,
            kind_label,
            result_ids,
            geom_ids,
            allow_extra_result_elements,
        )?;

        let element_count = geom_ids.len();
        let result_elem_count = spec.element_count as usize;
        let frames_n = frame_count as usize;
        let total_cells = frames_n
            .checked_mul(element_count)
            .ok_or_else(|| invalid_data("slice cell count overflow"))?;
        let estimated_wire_bytes = total_cells
            .checked_mul(4)
            .and_then(|v| v.checked_add(total_cells.div_ceil(8)))
            .and_then(|v| v.checked_add(frames_n.saturating_mul(4)))
            .and_then(|v| v.checked_add(4096))
            .ok_or_else(|| invalid_data("slice response byte budget overflow"))?;
        if estimated_wire_bytes > MAX_SLICE_RESPONSE_BYTES {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "slice response estimate {estimated_wire_bytes} bytes exceeds limit {MAX_SLICE_RESPONSE_BYTES} bytes; request fewer frames"
                ),
            ));
        }
        let times: Vec<i32> = index.time_seconds[frame_start as usize..frame_end as usize]
            .iter()
            .map(|&t| i32::try_from(t).unwrap_or(i32::MAX))
            .collect();
        let meta = ResultSliceBinaryMeta {
            scenario_id: scenario_id.to_owned(),
            run_id: run_id.to_owned(),
            metric: spec.metric.clone(),
            unit: spec.unit.clone(),
            element_kind: spec.element_kind,
            source: spec.source,
            geometry_hash: geometry_hash.to_owned(),
            frame_start,
            frame_count,
            element_start: 0,
            element_count: u32::try_from(element_count)
                .map_err(|_| invalid_data("geometry element_count exceeds u32"))?,
            covered_count: spec.covered_count,
            applicable_count: spec.applicable_count,
        };
        let validity_len = total_cells.div_ceil(8);
        let layout = SliceWireLayout::new(&meta, times.len(), validity_len, total_cells)?;
        let mut out = layout.allocate(&times)?;
        {
            let payload = &mut out[layout.header_len..];
            let (before_values, values_and_after) = payload.split_at_mut(layout.values_offset);
            let validity = &mut before_values
                [layout.validity_offset..layout.validity_offset + layout.validity_len];
            let values_bytes = &mut values_and_after[..layout.val_len];
            fill_nan_f32_le(values_bytes);

            let mut matched: Vec<&ResultChunkEntry> = Vec::new();
            for entry in &index.chunks {
                if entry.metric != metric || entry.element_kind != spec.element_kind {
                    continue;
                }
                let c_start = entry.frame_start;
                let c_end = entry
                    .frame_start
                    .checked_add(entry.frame_count)
                    .ok_or_else(|| invalid_data("chunk frame end overflow"))?;
                let overlap_start = frame_start.max(c_start);
                let overlap_end = frame_end.min(c_end);
                if overlap_start >= overlap_end {
                    continue;
                }
                let e_start = entry.element_start as usize;
                let e_count = entry.element_count as usize;
                if e_start
                    .checked_add(e_count)
                    .is_none_or(|end| end > result_elem_count)
                {
                    return Err(invalid_data(
                        "chunk element slice exceeds metric element_count",
                    ));
                }
                matched.push(entry);
            }
            if result_elem_count > 0 && matched.is_empty() {
                return Err(invalid_data(format!(
                    "no chunks covering metric {metric} frames [{frame_start}..{frame_end})"
                )));
            }

            let mut misses: Vec<&ResultChunkEntry> = Vec::new();
            for entry in &matched {
                let key = chunk_cache_key(run_id, entry);
                match self.lookup_cached_chunk(&key) {
                    Some(CachedChunk::Full(chunk)) => {
                        scatter_chunk_into_wire(
                            &chunk,
                            entry,
                            &remap,
                            frame_start,
                            frame_end,
                            element_count,
                            validity,
                            values_bytes,
                        )?;
                    }
                    _ => misses.push(entry),
                }
            }
            if !misses.is_empty() {
                let workers = self.slice_worker_count(&misses);
                if workers <= 1 {
                    for entry in &misses {
                        let chunk = self.load_chunk(run_id, &bin_path, entry)?;
                        scatter_chunk_into_wire(
                            &chunk,
                            entry,
                            &remap,
                            frame_start,
                            frame_end,
                            element_count,
                            validity,
                            values_bytes,
                        )?;
                    }
                } else {
                    let next = AtomicUsize::new(0);
                    let abort = AtomicBool::new(false);
                    let (tx, rx) =
                        std::sync::mpsc::sync_channel::<(usize, io::Result<Arc<DecodedChunk>>)>(2);
                    let scatter_result = std::thread::scope(|scope| -> io::Result<()> {
                        for _ in 0..workers {
                            let tx = tx.clone();
                            let next = &next;
                            let abort = &abort;
                            let misses = &misses;
                            let bin_path = &bin_path;
                            scope.spawn(move || {
                                let mut reader: Option<BufReader<File>> = None;
                                loop {
                                    if abort.load(Ordering::Relaxed) {
                                        break;
                                    }
                                    let idx = next.fetch_add(1, Ordering::Relaxed);
                                    if idx >= misses.len() {
                                        break;
                                    }
                                    let entry = misses[idx];
                                    let result = self.load_chunk_cached(
                                        run_id,
                                        bin_path,
                                        entry,
                                        &mut reader,
                                    );
                                    if tx.send((idx, result)).is_err() {
                                        break;
                                    }
                                }
                            });
                        }
                        drop(tx);
                        let mut scatter_result: io::Result<()> = Ok(());
                        let mut received = 0usize;
                        while received < misses.len() {
                            match rx.recv() {
                                Ok((idx, Ok(chunk))) => {
                                    received += 1;
                                    if scatter_result.is_ok() {
                                        let entry = misses[idx];
                                        if let Err(error) = scatter_chunk_into_wire(
                                            &chunk,
                                            entry,
                                            &remap,
                                            frame_start,
                                            frame_end,
                                            element_count,
                                            validity,
                                            values_bytes,
                                        ) {
                                            scatter_result = Err(error);
                                            abort.store(true, Ordering::Relaxed);
                                        }
                                    }
                                }
                                Ok((_, Err(error))) => {
                                    received += 1;
                                    if scatter_result.is_ok() {
                                        scatter_result = Err(error);
                                    }
                                    abort.store(true, Ordering::Relaxed);
                                }
                                Err(_) => break,
                            }
                        }
                        abort.store(true, Ordering::Relaxed);
                        drop(rx);
                        scatter_result
                    });
                    scatter_result?;
                }
            }
        }
        Ok(out)
    }

    /// Reads the full time-series of one single element by reading ONLY the spatial chunks
    /// covering that element index.
    #[allow(clippy::too_many_arguments)]
    pub fn read_element_series(
        &self,
        scenario_id: &str,
        run_id: &str,
        artifact_dir: &Path,
        expected_engine: Option<Engine>,
        expected_model_hash: Option<&str>,
        expected_index_blake3: Option<&str>,
        metric: &str,
        element_id: &str,
    ) -> io::Result<ElementSeriesResponse> {
        let _pin = self.pin_run(run_id);
        let index = self.load_index_verified(
            run_id,
            artifact_dir,
            expected_engine,
            expected_model_hash,
            expected_index_blake3,
        )?;
        let bin_path = validated_regular_file(&artifact_dir.join(RESULT_CHUNKS_FILENAME))?;
        let spec = index
            .metrics
            .iter()
            .find(|m| m.metric == metric)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::NotFound,
                    format!("metric {metric:?} not found in run {run_id}"),
                )
            })?;
        let ids = match spec.element_kind {
            ResultElementKind::Node => &index.node_ids,
            ResultElementKind::Link => &index.link_ids,
        };
        let target_idx = ids
            .iter()
            .position(|id| id.eq_ignore_ascii_case(element_id))
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::NotFound,
                    format!("element {element_id:?} not found in run {run_id}"),
                )
            })?;
        let canonical_id = ids[target_idx].clone();
        let target_u32 = target_idx as u32;
        let total_frames = index.time_seconds.len();
        let mut series = vec![None; total_frames];

        let mut matching: Vec<&ResultChunkEntry> = index
            .chunks
            .iter()
            .filter(|entry| {
                entry.metric == metric
                    && entry.element_kind == spec.element_kind
                    && target_u32 >= entry.element_start
                    && target_u32 < entry.element_start.saturating_add(entry.element_count)
            })
            .collect();
        // Reading chunks in file-offset order keeps a single file handle sequential when possible.
        matching.sort_by_key(|entry| entry.offset);

        let mut reader: Option<(File, u64)> = None;
        let mut reservation = None;
        let mut scratch = Vec::new();
        for (i, entry) in matching.iter().copied().enumerate() {
            let local_e = (target_u32 - entry.element_start) as usize;
            let (group_start, group_width) =
                column_group_bounds(local_e, entry.element_count as usize);
            let key = chunk_cache_key(run_id, entry);
            match self.lookup_cached_chunk(&key) {
                Some(CachedChunk::Full(chunk)) => {
                    for local_f in 0..(entry.frame_count as usize) {
                        let global_f = (entry.frame_start as usize) + local_f;
                        if global_f < total_frames {
                            series[global_f] = chunk.get(local_f, local_e).map(f64::from);
                        }
                    }
                }
                Some(CachedChunk::Column {
                    group_start: cached_start,
                    group_width: cached_width,
                    values,
                }) if cached_start == group_start && cached_width == group_width => {
                    let column = local_e - group_start;
                    for local_f in 0..(entry.frame_count as usize) {
                        let global_f = (entry.frame_start as usize) + local_f;
                        if global_f < total_frames
                            && let Some(value) = values.get(local_f * group_width + column)
                        {
                            series[global_f] = value.map(f64::from);
                        }
                    }
                }
                _ => {
                    if reader.is_none() {
                        let file = File::open(&bin_path)?;
                        if entry.stored_length > CHUNK_STREAM_BUFFER_BYTES as u64 {
                            reservation = self.reserve_series_buffer(i + 1 < matching.len());
                        }
                        let size = if reservation.is_some() {
                            SERIES_BUFFER_BYTES
                        } else {
                            CHUNK_STREAM_BUFFER_BYTES
                        };
                        scratch.resize(size, 0);
                        reader = Some((file, 0));
                    }
                    let (file, logical_pos) = reader.as_mut().expect("reader initialized");
                    let values = stream_chunk_group_verified(
                        file,
                        logical_pos,
                        entry,
                        local_e,
                        &mut scratch,
                    )?;
                    let column = local_e - group_start;
                    for local_f in 0..(entry.frame_count as usize) {
                        let global_f = (entry.frame_start as usize) + local_f;
                        if global_f < total_frames
                            && let Some(value) = values.get(local_f * group_width + column)
                        {
                            series[global_f] = value.map(f64::from);
                        }
                    }
                    self.insert_cache_entry(
                        key,
                        CachedChunk::Column {
                            group_start,
                            group_width,
                            values: Arc::new(values),
                        },
                    );
                }
            }
        }

        drop(scratch);
        drop(reservation);
        let points = index
            .time_seconds
            .iter()
            .zip(series)
            .map(|(&time_seconds, value)| SeriesPoint {
                time_seconds,
                value,
            })
            .collect();

        Ok(ElementSeriesResponse {
            scenario_id: scenario_id.to_owned(),
            run_id: run_id.to_owned(),
            metric: spec.metric.clone(),
            unit: spec.unit.clone(),
            element_id: canonical_id,
            element_kind: spec.element_kind,
            source: spec.source,
            points,
        })
    }
}

/// Sequential, hashing view over a single chunk backed by a raw `File` and the
/// caller's fixed scratch buffer. Reads never prefetch past the chunk end.
struct ChunkStream<'a> {
    file: &'a mut File,
    logical_pos: &'a mut u64,
    scratch: &'a mut [u8],
    hasher: blake3::Hasher,
    stored_len: usize,
    /// Chunk offset of the next byte to deliver.
    pos: usize,
    buf_start: usize,
    buf_len: usize,
    buf_pos: usize,
}

impl<'a> ChunkStream<'a> {
    fn new(
        file: &'a mut File,
        logical_pos: &'a mut u64,
        scratch: &'a mut [u8],
        stored_len: usize,
    ) -> Self {
        Self {
            file,
            logical_pos,
            scratch,
            hasher: blake3::Hasher::new(),
            stored_len,
            pos: 0,
            buf_start: 0,
            buf_len: 0,
            buf_pos: 0,
        }
    }

    fn refill(&mut self) -> io::Result<()> {
        if self.buf_pos < self.buf_len {
            return Ok(());
        }
        let remaining = self.stored_len - self.pos;
        if remaining == 0 {
            return Err(invalid_data("chunk payload truncated during streaming"));
        }
        let take = remaining.min(self.scratch.len());
        self.file.read_exact(&mut self.scratch[..take])?;
        *self.logical_pos += take as u64;
        self.hasher.update(&self.scratch[..take]);
        self.buf_start = self.pos;
        self.buf_len = take;
        self.buf_pos = 0;
        Ok(())
    }

    fn advance_to(&mut self, target: usize) -> io::Result<()> {
        if target < self.pos {
            return Err(invalid_data("chunk streaming non-monotonic access"));
        }
        while self.pos < target {
            self.refill()?;
            let available = self.buf_len - self.buf_pos;
            let take = available.min(target - self.pos);
            self.buf_pos += take;
            self.pos += take;
        }
        Ok(())
    }

    fn read_exact_bytes(&mut self, dst: &mut [u8]) -> io::Result<()> {
        let mut filled = 0usize;
        while filled < dst.len() {
            self.refill()?;
            let available = self.buf_len - self.buf_pos;
            let take = available.min(dst.len() - filled);
            dst[filled..filled + take]
                .copy_from_slice(&self.scratch[self.buf_pos..self.buf_pos + take]);
            self.buf_pos += take;
            self.pos += take;
            filled += take;
        }
        Ok(())
    }

    fn finish(mut self, entry: &ResultChunkEntry) -> io::Result<()> {
        self.advance_to(self.stored_len)?;
        let actual_hash = format!("blake3:{}", self.hasher.finalize());
        if actual_hash != entry.blake3 {
            return Err(invalid_data(format!(
                "chunk checksum mismatch for {} frame={} elem={}: expected {}, got {}",
                entry.metric, entry.frame_start, entry.element_start, entry.blake3, actual_hash
            )));
        }
        Ok(())
    }
}

/// Streams one chunk once in fixed-size segments, verifies its BLAKE3 digest over the
/// complete payload, and extracts the 8-column-aligned group containing `local_e`.
/// Extra staging is bounded to the output group buffer and the scratch segment.
fn stream_chunk_group_verified(
    file: &mut File,
    logical_pos: &mut u64,
    entry: &ResultChunkEntry,
    local_e: usize,
    scratch: &mut [u8],
) -> io::Result<Vec<Option<f32>>> {
    if entry.codec != CHUNK_CODEC_RAW_LE_F32 {
        return Err(invalid_data(format!(
            "unsupported chunk codec {}",
            entry.codec
        )));
    }
    let stored_len = usize::try_from(entry.stored_length)
        .map_err(|_| invalid_data("chunk stored_length exceeds usize"))?;
    let frame_count = entry.frame_count as usize;
    let element_count = entry.element_count as usize;
    let cells = frame_count
        .checked_mul(element_count)
        .ok_or_else(|| invalid_data("chunk cells overflow"))?;
    let bitmap_bytes = cells.div_ceil(8);
    let aligned_bitmap = (bitmap_bytes + 3) & !3;
    let expected_len = aligned_bitmap
        .checked_add(
            cells
                .checked_mul(4)
                .ok_or_else(|| invalid_data("chunk values size overflow"))?,
        )
        .ok_or_else(|| invalid_data("chunk total size overflow"))?;
    if stored_len != expected_len {
        return Err(invalid_data(format!(
            "chunk byte length mismatch: expected {expected_len}, got {stored_len}"
        )));
    }
    if local_e >= element_count {
        return Err(invalid_data("chunk local element index out of range"));
    }
    if scratch.is_empty() {
        return Err(invalid_data("chunk streaming scratch buffer is empty"));
    }
    let (group_start, group_width) = column_group_bounds(local_e, element_count);
    let group_cells = frame_count
        .checked_mul(group_width)
        .ok_or_else(|| invalid_data("chunk group cell count overflow"))?;
    if *logical_pos != entry.offset {
        file.seek(SeekFrom::Start(entry.offset))?;
        *logical_pos = entry.offset;
    }

    let mut values = vec![None; group_cells];
    let mut stream = ChunkStream::new(file, logical_pos, scratch, stored_len);

    // Validity bitmap phase: queried bit positions are strictly increasing, so only
    // one byte needs to be retained while segments stream past.
    let mut cached_byte_idx: Option<usize> = None;
    let mut cached_byte = 0u8;
    for f in 0..frame_count {
        let cell0 = f
            .checked_mul(element_count)
            .and_then(|v| v.checked_add(group_start))
            .ok_or_else(|| invalid_data("chunk cell index overflow"))?;
        let base = f * group_width;
        for k in 0..group_width {
            let bit_pos = cell0 + k;
            let byte_idx = bit_pos >> 3;
            if cached_byte_idx != Some(byte_idx) {
                stream.advance_to(byte_idx)?;
                let mut byte = [0u8; 1];
                stream.read_exact_bytes(&mut byte)?;
                cached_byte = byte[0];
                cached_byte_idx = Some(byte_idx);
            }
            if cached_byte & (1u8 << (bit_pos & 7)) != 0 {
                values[base + k] = Some(f32::NAN);
            }
        }
    }

    // Values phase: each frame's group occupies one contiguous byte run.
    let mut raw = [0u8; 32];
    for f in 0..frame_count {
        let cell0 = f
            .checked_mul(element_count)
            .and_then(|v| v.checked_add(group_start))
            .ok_or_else(|| invalid_data("chunk cell index overflow"))?;
        let val_offset = aligned_bitmap
            .checked_add(
                cell0
                    .checked_mul(4)
                    .ok_or_else(|| invalid_data("chunk value offset overflow"))?,
            )
            .ok_or_else(|| invalid_data("chunk value offset overflow"))?;
        stream.advance_to(val_offset)?;
        let raw_len = group_width * 4;
        stream.read_exact_bytes(&mut raw[..raw_len])?;
        let base = f * group_width;
        for k in 0..group_width {
            let idx = base + k;
            if values[idx].is_some() {
                let v = f32::from_le_bytes(raw[k * 4..k * 4 + 4].try_into().unwrap());
                values[idx] = v.is_finite().then_some(v);
            }
        }
    }

    stream.finish(entry)?;
    Ok(values)
}

/// Scatters one decoded, checksum-verified spatial chunk directly into the `HWR1`
/// output sections (validity bitmap + little-endian f32 values), resolving the
/// result -> geometry mapping once per chunk. Non-finite valid cells remain invalid.
#[allow(clippy::too_many_arguments)]
fn scatter_chunk_into_wire(
    chunk: &DecodedChunk,
    entry: &ResultChunkEntry,
    remap: &ElementIdRemap,
    frame_start: u32,
    frame_end: u32,
    element_count: usize,
    validity: &mut [u8],
    values_bytes: &mut [u8],
) -> io::Result<()> {
    const NAN_LE: [u8; 4] = f32::NAN.to_le_bytes();
    let c_start = entry.frame_start;
    let e_start = entry.element_start as usize;
    let e_count = entry.element_count as usize;
    let chunk_cells = (entry.frame_count as usize)
        .checked_mul(e_count)
        .ok_or_else(|| invalid_data("chunk cell count overflow"))?;
    if chunk.values_le.len() != chunk_cells * 4
        || chunk.validity_bitmap.len() != chunk_cells.div_ceil(8)
    {
        return Err(invalid_data("decoded chunk layout mismatch"));
    }
    let mut mapped: Vec<(usize, usize)> = Vec::with_capacity(e_count);
    for local_e in 0..e_count {
        let result_idx = e_start + local_e;
        let Some(&geom_opt) = remap.result_to_geom.get(result_idx) else {
            return Err(invalid_data("result element index out of remap range"));
        };
        if let Some(geom_idx) = geom_opt {
            if geom_idx >= element_count {
                return Err(invalid_data("remap geometry index out of range"));
            }
            mapped.push((local_e, geom_idx));
        }
    }
    let overlap_start = frame_start.max(c_start);
    let overlap_end = frame_end.min(c_start + entry.frame_count);
    let identity = mapped.len() == e_count
        && mapped
            .iter()
            .enumerate()
            .all(|(local_e, &(src_e, geom_idx))| src_e == local_e && geom_idx == e_start + local_e);
    if identity {
        for f in overlap_start..overlap_end {
            let src_f = (f - c_start) as usize;
            let dst_f = (f - frame_start) as usize;
            let src_row = src_f * e_count;
            let dst_row = dst_f * element_count;
            let src_byte = src_row * 4;
            let dst_byte = (dst_row + e_start) * 4;
            values_bytes[dst_byte..dst_byte + e_count * 4]
                .copy_from_slice(&chunk.values_le[src_byte..src_byte + e_count * 4]);
            let mut group_start = 0usize;
            while group_start < e_count {
                let group_len = (e_count - group_start).min(8);
                let group_mask: u8 = if group_len == 8 {
                    0xff
                } else {
                    ((1u16 << group_len) - 1) as u8
                };
                let bit_start = src_row + group_start;
                let src_byte_idx = bit_start >> 3;
                let src_shift = (bit_start & 7) as u32;
                let mut raw_bits = u16::from(chunk.validity_bitmap[src_byte_idx]) >> src_shift;
                if src_shift != 0 {
                    let next = chunk
                        .validity_bitmap
                        .get(src_byte_idx + 1)
                        .copied()
                        .unwrap_or(0);
                    raw_bits |= u16::from(next) << (8 - src_shift);
                }
                let mut mask = (raw_bits as u8) & group_mask;
                let mut bits = mask;
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    let cell = src_row + group_start + b;
                    let off = cell * 4;
                    let b2 = chunk.values_le[off + 2];
                    let b3 = chunk.values_le[off + 3];
                    if (b3 & 0x7f) == 0x7f && (b2 & 0x80) != 0 {
                        mask &= !(1u8 << b);
                    }
                    bits &= bits - 1;
                }
                if mask != 0 {
                    let out_bit = dst_row + e_start + group_start;
                    let out_byte = out_bit >> 3;
                    let out_shift = (out_bit & 7) as u32;
                    let wide = u16::from(mask) << out_shift;
                    validity[out_byte] |= (wide & 0xff) as u8;
                    if out_shift != 0 && out_byte + 1 < validity.len() {
                        validity[out_byte + 1] |= (wide >> 8) as u8;
                    }
                }
                let mut invalid = (!mask) & group_mask;
                while invalid != 0 {
                    let b = invalid.trailing_zeros() as usize;
                    let out_cell = dst_row + e_start + group_start + b;
                    let off = out_cell * 4;
                    values_bytes[off] = NAN_LE[0];
                    values_bytes[off + 1] = NAN_LE[1];
                    values_bytes[off + 2] = NAN_LE[2];
                    values_bytes[off + 3] = NAN_LE[3];
                    invalid &= invalid - 1;
                }
                group_start += 8;
            }
        }
        return Ok(());
    }
    for f in overlap_start..overlap_end {
        let src_f = (f - c_start) as usize;
        let dst_f = (f - frame_start) as usize;
        let src_row = src_f * e_count;
        let dst_row = dst_f * element_count;
        for &(local_e, geom_idx) in &mapped {
            let cell = src_row + local_e;
            if chunk.validity_bitmap[cell >> 3] & (1u8 << (cell & 7)) != 0 {
                let src_off = cell * 4;
                let raw = [
                    chunk.values_le[src_off],
                    chunk.values_le[src_off + 1],
                    chunk.values_le[src_off + 2],
                    chunk.values_le[src_off + 3],
                ];
                if u32::from_le_bytes(raw) & 0x7f80_0000 != 0x7f80_0000 {
                    let out_cell = dst_row + geom_idx;
                    validity[out_cell >> 3] |= 1u8 << (out_cell & 7);
                    let off = out_cell * 4;
                    values_bytes[off] = raw[0];
                    values_bytes[off + 1] = raw[1];
                    values_bytes[off + 2] = raw[2];
                    values_bytes[off + 3] = raw[3];
                }
            }
        }
    }
    Ok(())
}

fn fill_nan_f32_le(dst: &mut [u8]) {
    let nan = f32::NAN.to_le_bytes();
    let mut block = [0u8; 1024];
    for slot in block.as_chunks_mut::<4>().0 {
        slot.copy_from_slice(&nan);
    }
    let mut offset = 0usize;
    while offset < dst.len() {
        let take = (dst.len() - offset).min(block.len());
        dst[offset..offset + take].copy_from_slice(&block[..take]);
        offset += take;
    }
}

struct SliceWireLayout {
    meta_bytes: Vec<u8>,
    meta_len: u32,
    meta_block_len: usize,
    header_len: usize,
    time_offset: usize,
    validity_offset: usize,
    values_offset: usize,
    time_len: usize,
    validity_len: usize,
    val_len: usize,
    payload_len: usize,
    total_len: usize,
}

impl SliceWireLayout {
    fn new(
        meta: &ResultSliceBinaryMeta,
        time_count: usize,
        validity_len: usize,
        value_count: usize,
    ) -> io::Result<Self> {
        let meta_bytes =
            serde_json::to_vec(meta).map_err(|e| invalid_data(format!("slice meta json: {e}")))?;
        let meta_len =
            u32::try_from(meta_bytes.len()).map_err(|_| invalid_data("slice meta exceeds u32"))?;
        let meta_block_len = align8(4 + meta_bytes.len());
        let header_len = align8(24 + meta_block_len + 3 * 24);
        u32::try_from(header_len).map_err(|_| invalid_data("slice header exceeds u32"))?;
        let time_len = time_count
            .checked_mul(4)
            .ok_or_else(|| invalid_data("slice time section overflow"))?;
        let val_len = value_count
            .checked_mul(4)
            .ok_or_else(|| invalid_data("slice values section overflow"))?;
        let time_offset = 0usize;
        let validity_offset = align8(time_len);
        let values_offset = align8(
            validity_offset
                .checked_add(validity_len)
                .ok_or_else(|| invalid_data("slice validity offset overflow"))?,
        );
        let payload_len = align8(
            values_offset
                .checked_add(val_len)
                .ok_or_else(|| invalid_data("slice payload length overflow"))?,
        );
        let total_len = header_len
            .checked_add(payload_len)
            .ok_or_else(|| invalid_data("slice total length overflow"))?;
        Ok(Self {
            meta_bytes,
            meta_len,
            meta_block_len,
            header_len,
            time_offset,
            validity_offset,
            values_offset,
            time_len,
            validity_len,
            val_len,
            payload_len,
            total_len,
        })
    }

    /// Allocates the final wire buffer, writes the header/meta/directory and the
    /// time section. Validity/values sections start zeroed for the caller to fill.
    fn allocate(&self, time_seconds: &[i32]) -> io::Result<Vec<u8>> {
        let header_len_u32 =
            u32::try_from(self.header_len).map_err(|_| invalid_data("slice header exceeds u32"))?;
        let mut out = vec![0u8; self.total_len];
        out[0..4].copy_from_slice(&HWR1_MAGIC);
        out[4..6].copy_from_slice(&RESULT_SLICE_SCHEMA_VERSION.to_le_bytes());
        out[6..8].copy_from_slice(&0u16.to_le_bytes());
        out[8..12].copy_from_slice(&header_len_u32.to_le_bytes());
        out[12..16].copy_from_slice(&3u32.to_le_bytes());
        out[16..24].copy_from_slice(&(self.payload_len as u64).to_le_bytes());
        out[24..28].copy_from_slice(&self.meta_len.to_le_bytes());
        out[28..28 + self.meta_bytes.len()].copy_from_slice(&self.meta_bytes);

        let descriptors: [(u32, u32, usize, usize); 3] = [
            (SEC_SLICE_TIME_SECONDS, 4, self.time_offset, self.time_len),
            (
                SEC_SLICE_VALIDITY,
                1,
                self.validity_offset,
                self.validity_len,
            ),
            (SEC_SLICE_VALUES_F32, 4, self.values_offset, self.val_len),
        ];
        let dir_start = 24 + self.meta_block_len;
        for (idx, (id, elem_size, offset, byte_len)) in descriptors.iter().enumerate() {
            let base = dir_start + idx * 24;
            out[base..base + 4].copy_from_slice(&id.to_le_bytes());
            out[base + 4..base + 8].copy_from_slice(&elem_size.to_le_bytes());
            out[base + 8..base + 16].copy_from_slice(&(*offset as u64).to_le_bytes());
            out[base + 16..base + 24].copy_from_slice(&(*byte_len as u64).to_le_bytes());
        }

        let time_start = self.header_len + self.time_offset;
        let time_dst = &mut out[time_start..time_start + self.time_len];
        for (slot, &t) in time_dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(time_seconds.iter())
        {
            slot.copy_from_slice(&t.to_le_bytes());
        }
        Ok(out)
    }
}

pub fn encode_slice_v1(
    meta: &ResultSliceBinaryMeta,
    time_seconds: &[i32],
    validity_bitmap: &[u8],
    values: &[f32],
) -> io::Result<Vec<u8>> {
    let layout = SliceWireLayout::new(
        meta,
        time_seconds.len(),
        validity_bitmap.len(),
        values.len(),
    )?;
    let mut out = layout.allocate(time_seconds)?;
    let payload = &mut out[layout.header_len..];
    payload[layout.validity_offset..layout.validity_offset + layout.validity_len]
        .copy_from_slice(validity_bitmap);
    let values_dst = &mut payload[layout.values_offset..layout.values_offset + layout.val_len];
    for (slot, &v) in values_dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(values.iter())
    {
        slot.copy_from_slice(&v.to_le_bytes());
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct DecodedSliceV1 {
    pub meta: ResultSliceBinaryMeta,
    pub time_seconds: Vec<i32>,
    pub validity_bitmap: Vec<u8>,
    pub values: Vec<f32>,
}

impl DecodedSliceV1 {
    pub fn get(&self, local_frame: usize, element: usize) -> Option<f32> {
        let cell = local_frame * (self.meta.element_count as usize) + element;
        let valid = (self.validity_bitmap[cell >> 3] & (1u8 << (cell & 7))) != 0;
        if valid {
            let v = self.values[cell];
            v.is_finite().then_some(v)
        } else {
            None
        }
    }
}

pub fn decode_slice_v1(bytes: &[u8]) -> io::Result<DecodedSliceV1> {
    if bytes.len() < 24 || bytes[0..4] != HWR1_MAGIC {
        return Err(invalid_data("invalid HWR1 header"));
    }
    let schema_version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if schema_version != RESULT_SLICE_SCHEMA_VERSION {
        return Err(invalid_data(format!(
            "unsupported HWR1 schema_version {schema_version}"
        )));
    }
    let header_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let section_count = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let payload_len = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    if header_len < 28 || !header_len.is_multiple_of(8) || header_len > bytes.len() {
        return Err(invalid_data("invalid HWR1 header_len"));
    }
    if (header_len as u64)
        .checked_add(payload_len)
        .is_none_or(|t| t != bytes.len() as u64)
    {
        return Err(invalid_data("HWR1 payload_len mismatch"));
    }
    let meta_len = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
    let meta_end = 28usize
        .checked_add(meta_len)
        .ok_or_else(|| invalid_data("HWR1 meta_len overflow"))?;
    if meta_end > header_len {
        return Err(invalid_data("HWR1 meta past header_len"));
    }
    let meta: ResultSliceBinaryMeta = serde_json::from_slice(&bytes[28..meta_end])
        .map_err(|e| invalid_data(format!("invalid HWR1 meta: {e}")))?;

    let dir_start = 24 + align8(4 + meta_len);
    let dir_end = dir_start
        .checked_add(
            section_count
                .checked_mul(24)
                .ok_or_else(|| invalid_data("HWR1 dir overflow"))?,
        )
        .ok_or_else(|| invalid_data("HWR1 dir end overflow"))?;
    if dir_end > header_len {
        return Err(invalid_data("HWR1 dir past header_len"));
    }
    let payload = &bytes[header_len..];
    let mut sections: HashMap<u32, &[u8]> = HashMap::with_capacity(section_count);
    for idx in 0..section_count {
        let base = dir_start + idx * 24;
        let id = u32::from_le_bytes(bytes[base..base + 4].try_into().unwrap());
        let elem_size = u32::from_le_bytes(bytes[base + 4..base + 8].try_into().unwrap());
        let offset = u64::from_le_bytes(bytes[base + 8..base + 16].try_into().unwrap());
        let byte_len = u64::from_le_bytes(bytes[base + 16..base + 24].try_into().unwrap());
        if elem_size == 0
            || !offset.is_multiple_of(8)
            || !byte_len.is_multiple_of(u64::from(elem_size))
        {
            return Err(invalid_data("HWR1 section alignment error"));
        }
        let end = offset
            .checked_add(byte_len)
            .ok_or_else(|| invalid_data("HWR1 section end overflow"))?;
        if end > payload.len() as u64 {
            return Err(invalid_data("HWR1 section out of bounds"));
        }
        sections.insert(id, &payload[offset as usize..end as usize]);
    }
    let time_bytes = *sections
        .get(&SEC_SLICE_TIME_SECONDS)
        .ok_or_else(|| invalid_data("missing time section"))?;
    let validity_bitmap = sections
        .get(&SEC_SLICE_VALIDITY)
        .ok_or_else(|| invalid_data("missing validity section"))?
        .to_vec();
    let val_bytes = *sections
        .get(&SEC_SLICE_VALUES_F32)
        .ok_or_else(|| invalid_data("missing values section"))?;

    let frames = meta.frame_count as usize;
    let cells = frames
        .checked_mul(meta.element_count as usize)
        .ok_or_else(|| invalid_data("HWR1 cells overflow"))?;
    if time_bytes.len() != frames * 4
        || validity_bitmap.len() != cells.div_ceil(8)
        || val_bytes.len() != cells * 4
    {
        return Err(invalid_data("HWR1 section byte count mismatch"));
    }
    let time_seconds = time_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| i32::from_le_bytes(c))
        .collect();
    let values = val_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| f32::from_le_bytes(c))
        .collect();
    Ok(DecodedSliceV1 {
        meta,
        time_seconds,
        validity_bitmap,
        values,
    })
}

/// Strictly validates `results.idx`, `results.bin` size, chunk coverage, and EVERY chunk's
/// BLAKE3 checksum + decoded layout so corrupted same-length payloads can never pass.
pub fn validate_chunk_artifacts(artifact_dir: &Path) -> io::Result<()> {
    let idx_path = validated_regular_file(&artifact_dir.join(RESULT_INDEX_FILENAME))?;
    let bin_path = validated_regular_file(&artifact_dir.join(RESULT_CHUNKS_FILENAME))?;
    let bin_len = fs::symlink_metadata(&bin_path)?.len();
    let idx_bytes = fs::read(&idx_path)?;
    let index: ResultIndex = serde_json::from_slice(&idx_bytes)
        .map_err(|e| invalid_data(format!("corrupt results.idx: {e}")))?;
    validate_result_index(&index, bin_len)?;
    verify_all_chunk_payloads(&index, &bin_path)
}

/// Full pre-reuse validation binding `results.idx` + `results.bin` to the trusted run manifest,
/// engine, model fingerprint, geometry object sets, and every chunk's BLAKE3 digest.
#[allow(clippy::too_many_arguments)]
pub fn validate_chunk_artifacts_strict(
    artifact_dir: &Path,
    expected_engine: Engine,
    expected_model_hash: &str,
    expected_index_blake3: Option<&str>,
    geom_node_ids: &[String],
    geom_link_ids: &[String],
    allow_extra_result_elements: bool,
) -> io::Result<ResultIndex> {
    let idx_path = validated_regular_file(&artifact_dir.join(RESULT_INDEX_FILENAME))?;
    let bin_path = validated_regular_file(&artifact_dir.join(RESULT_CHUNKS_FILENAME))?;
    let bin_len = fs::symlink_metadata(&bin_path)?.len();
    let idx_bytes = fs::read(&idx_path)?;
    if let Some(expected_hash) = expected_index_blake3 {
        let actual_idx_blake3 = hash(&idx_bytes);
        if actual_idx_blake3 != expected_hash {
            return Err(invalid_data(format!(
                "results.idx blake3 {} does not match manifest result_index_blake3 {expected_hash}",
                actual_idx_blake3
            )));
        }
    }
    let index: ResultIndex = serde_json::from_slice(&idx_bytes)
        .map_err(|e| invalid_data(format!("corrupt results.idx: {e}")))?;
    validate_result_index(&index, bin_len)?;
    if index.engine != expected_engine {
        return Err(invalid_data(format!(
            "results.idx engine {:?} does not match expected {:?}",
            index.engine, expected_engine
        )));
    }
    let actual_norm = index
        .model_hash
        .strip_prefix("blake3:")
        .unwrap_or(&index.model_hash);
    let expected_norm = expected_model_hash
        .strip_prefix("blake3:")
        .unwrap_or(expected_model_hash);
    if actual_norm != expected_norm {
        return Err(invalid_data(format!(
            "results.idx model_hash {} does not match expected {expected_model_hash}",
            index.model_hash
        )));
    }
    build_element_remap(
        "node",
        &index.node_ids,
        geom_node_ids,
        allow_extra_result_elements,
    )?;
    build_element_remap(
        "link",
        &index.link_ids,
        geom_link_ids,
        allow_extra_result_elements,
    )?;
    verify_all_chunk_payloads(&index, &bin_path)?;
    Ok(index)
}

fn verify_all_chunk_payloads(index: &ResultIndex, bin_path: &Path) -> io::Result<()> {
    let file = File::open(bin_path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut raw = Vec::new();
    for entry in &index.chunks {
        let stored_len = usize::try_from(entry.stored_length)
            .map_err(|_| invalid_data("chunk stored_length exceeds usize"))?;
        raw.resize(stored_len, 0);
        reader.seek(SeekFrom::Start(entry.offset))?;
        reader.read_exact(&mut raw)?;
        let actual_hash = hash(&raw);
        if actual_hash != entry.blake3 {
            return Err(invalid_data(format!(
                "chunk checksum mismatch for {} frame={} elem={}: expected {}, got {}",
                entry.metric, entry.frame_start, entry.element_start, entry.blake3, actual_hash
            )));
        }
        decode_chunk_payload(entry, &raw)?;
    }
    Ok(())
}

pub fn validate_result_index(index: &ResultIndex, bin_len: u64) -> io::Result<()> {
    if index.schema_version != RESULT_INDEX_SCHEMA_VERSION {
        return Err(invalid_data(format!(
            "unsupported results.idx schema_version {}",
            index.schema_version
        )));
    }
    if index.time_chunk_frames == 0 || index.spatial_chunk_elements == 0 {
        return Err(invalid_data("invalid chunk dimensions in results.idx"));
    }
    for pair in index.time_seconds.windows(2) {
        if pair[1] < pair[0] {
            return Err(invalid_data("non-monotonic time_seconds in results.idx"));
        }
    }
    let mut seen_nodes: HashSet<String> = HashSet::with_capacity(index.node_ids.len());
    for id in &index.node_ids {
        if !seen_nodes.insert(id.to_ascii_uppercase()) {
            return Err(invalid_data(format!(
                "duplicate node_id {id:?} in results.idx"
            )));
        }
    }
    let mut seen_links: HashSet<String> = HashSet::with_capacity(index.link_ids.len());
    for id in &index.link_ids {
        if !seen_links.insert(id.to_ascii_uppercase()) {
            return Err(invalid_data(format!(
                "duplicate link_id {id:?} in results.idx"
            )));
        }
    }
    let total_frames = index.time_seconds.len() as u32;
    let node_count = index.node_ids.len() as u32;
    let link_count = index.link_ids.len() as u32;
    if !index.summary.node_primary.is_empty()
        && index.summary.node_primary.len() != index.node_ids.len()
    {
        return Err(invalid_data("summary.node_primary length mismatch"));
    }
    if !index.summary.node_secondary.is_empty()
        && index.summary.node_secondary.len() != index.node_ids.len()
    {
        return Err(invalid_data("summary.node_secondary length mismatch"));
    }
    if !index.summary.link_primary.is_empty()
        && index.summary.link_primary.len() != index.link_ids.len()
    {
        return Err(invalid_data("summary.link_primary length mismatch"));
    }
    if !index.summary.link_secondary.is_empty()
        && index.summary.link_secondary.len() != index.link_ids.len()
    {
        return Err(invalid_data("summary.link_secondary length mismatch"));
    }
    let mut metric_kinds: HashMap<&str, (ResultElementKind, u32)> =
        HashMap::with_capacity(index.metrics.len());
    for spec in &index.metrics {
        if spec.metric.is_empty() {
            return Err(invalid_data("empty metric name in results.idx"));
        }
        let expected_elems = match spec.element_kind {
            ResultElementKind::Node => node_count,
            ResultElementKind::Link => link_count,
        };
        if spec.element_count != expected_elems {
            return Err(invalid_data(format!(
                "metric {} element_count {} disagrees with model count {expected_elems}",
                spec.metric, spec.element_count
            )));
        }
        if spec.covered_count > expected_elems || spec.applicable_count > expected_elems {
            return Err(invalid_data(format!(
                "metric {} coverage/applicable exceeds model count {expected_elems}",
                spec.metric
            )));
        }
        if metric_kinds
            .insert(spec.metric.as_str(), (spec.element_kind, expected_elems))
            .is_some()
        {
            return Err(invalid_data(format!(
                "duplicate metric spec {} in results.idx",
                spec.metric
            )));
        }
    }
    let mut by_metric: HashMap<&str, Vec<&ResultChunkEntry>> =
        HashMap::with_capacity(index.metrics.len());
    for chunk in &index.chunks {
        let Some(&(expected_kind, max_elems)) = metric_kinds.get(chunk.metric.as_str()) else {
            return Err(invalid_data(format!(
                "chunk references unknown metric {}",
                chunk.metric
            )));
        };
        if chunk.element_kind != expected_kind {
            return Err(invalid_data(format!(
                "chunk element_kind mismatch for metric {}",
                chunk.metric
            )));
        }
        if chunk.codec != CHUNK_CODEC_RAW_LE_F32 {
            return Err(invalid_data(format!(
                "unsupported chunk codec {} in results.idx",
                chunk.codec
            )));
        }
        if chunk.frame_count == 0 || chunk.element_count == 0 {
            return Err(invalid_data("empty chunk dimensions in results.idx"));
        }
        let f_end = chunk
            .frame_start
            .checked_add(chunk.frame_count)
            .ok_or_else(|| invalid_data("chunk frame range overflow"))?;
        if f_end > total_frames {
            return Err(invalid_data("chunk frame range exceeds time_seconds"));
        }
        let e_end = chunk
            .element_start
            .checked_add(chunk.element_count)
            .ok_or_else(|| invalid_data("chunk element range overflow"))?;
        if e_end > max_elems {
            return Err(invalid_data("chunk element range exceeds model count"));
        }
        let cells = u64::from(chunk.frame_count)
            .checked_mul(u64::from(chunk.element_count))
            .ok_or_else(|| invalid_data("chunk cell count overflow"))?;
        let bitmap_bytes = cells.div_ceil(8);
        let aligned_bitmap = (bitmap_bytes + 3) & !3;
        let expected_stored = aligned_bitmap
            .checked_add(
                cells
                    .checked_mul(4)
                    .ok_or_else(|| invalid_data("chunk payload size overflow"))?,
            )
            .ok_or_else(|| invalid_data("chunk stored_length overflow"))?;
        if chunk.stored_length != expected_stored {
            return Err(invalid_data(format!(
                "chunk stored_length {} does not match expected {expected_stored}",
                chunk.stored_length
            )));
        }
        if chunk.decoded_length != expected_stored {
            return Err(invalid_data(format!(
                "chunk decoded_length {} does not match expected {expected_stored}",
                chunk.decoded_length
            )));
        }
        let byte_end = chunk
            .offset
            .checked_add(chunk.stored_length)
            .ok_or_else(|| invalid_data("chunk offset overflow"))?;
        if byte_end > bin_len {
            return Err(invalid_data("chunk exceeds results.bin length"));
        }
        by_metric
            .entry(chunk.metric.as_str())
            .or_default()
            .push(chunk);
    }

    // Verify every metric with non-zero frames and elements has exact, duplicate-free,
    // non-overlapping, hole-free rectangular coverage over [0..total_frames) x [0..expected_elems).
    for spec in &index.metrics {
        let entries = by_metric.get_mut(spec.metric.as_str());
        if total_frames == 0 || spec.element_count == 0 {
            if entries.is_some_and(|list| !list.is_empty()) {
                return Err(invalid_data(format!(
                    "unexpected chunks for zero-sized metric {}",
                    spec.metric
                )));
            }
            continue;
        }
        let Some(entries) = entries else {
            return Err(invalid_data(format!(
                "missing chunks for metric {} (frames={total_frames}, elements={})",
                spec.metric, spec.element_count
            )));
        };
        entries.sort_by_key(|c| {
            (
                c.frame_start,
                c.element_start,
                c.frame_count,
                c.element_count,
            )
        });
        let mut idx_pos = 0usize;
        let mut expected_frame_start = 0u32;
        while idx_pos < entries.len() {
            let band_start = entries[idx_pos].frame_start;
            let band_count = entries[idx_pos].frame_count;
            if band_start != expected_frame_start {
                return Err(invalid_data(format!(
                    "metric {} frame coverage gap or overlap: expected frame_start={expected_frame_start}, got {band_start}",
                    spec.metric
                )));
            }
            let mut expected_elem_start = 0u32;
            while idx_pos < entries.len() && entries[idx_pos].frame_start == band_start {
                let c = entries[idx_pos];
                if c.frame_count != band_count {
                    return Err(invalid_data(format!(
                        "metric {} inconsistent frame_count at frame_start={band_start}: expected {band_count}, got {}",
                        spec.metric, c.frame_count
                    )));
                }
                if c.element_start != expected_elem_start {
                    return Err(invalid_data(format!(
                        "metric {} element coverage gap/overlap/duplicate at frame_start={band_start}: expected element_start={expected_elem_start}, got {}",
                        spec.metric, c.element_start
                    )));
                }
                expected_elem_start = expected_elem_start
                    .checked_add(c.element_count)
                    .ok_or_else(|| invalid_data("element coverage sum overflow"))?;
                idx_pos += 1;
            }
            if expected_elem_start != spec.element_count {
                return Err(invalid_data(format!(
                    "metric {} incomplete element coverage at frame_start={band_start}: covered {expected_elem_start}/{}",
                    spec.metric, spec.element_count
                )));
            }
            expected_frame_start = expected_frame_start
                .checked_add(band_count)
                .ok_or_else(|| invalid_data("frame coverage sum overflow"))?;
        }
        if expected_frame_start != total_frames {
            return Err(invalid_data(format!(
                "metric {} incomplete frame coverage: covered {expected_frame_start}/{total_frames}",
                spec.metric
            )));
        }
    }
    Ok(())
}

fn decode_chunk_payload(entry: &ResultChunkEntry, raw: &[u8]) -> io::Result<DecodedChunk> {
    let cells = (entry.frame_count as usize)
        .checked_mul(entry.element_count as usize)
        .ok_or_else(|| invalid_data("chunk cells overflow"))?;
    let bitmap_bytes = cells.div_ceil(8);
    let aligned_bitmap = (bitmap_bytes + 3) & !3;
    let expected_len = aligned_bitmap
        .checked_add(
            cells
                .checked_mul(4)
                .ok_or_else(|| invalid_data("chunk values size overflow"))?,
        )
        .ok_or_else(|| invalid_data("chunk total size overflow"))?;
    if raw.len() != expected_len {
        return Err(invalid_data(format!(
            "chunk byte length mismatch: expected {expected_len}, got {}",
            raw.len()
        )));
    }
    let validity_bitmap = raw[..bitmap_bytes].to_vec();
    let values_le = raw[aligned_bitmap..].to_vec();
    Ok(DecodedChunk {
        frame_start: entry.frame_start,
        frame_count: entry.frame_count,
        element_start: entry.element_start,
        element_count: entry.element_count,
        validity_bitmap,
        values_le,
    })
}

pub fn engine_label(engine: Engine) -> &'static str {
    match engine {
        Engine::Epanet => "epanet",
        Engine::Swmm => "swmm",
    }
}

fn validated_regular_file(path: &Path) -> io::Result<PathBuf> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(invalid_data(format!(
            "refusing symlink result file: {}",
            path.display()
        )));
    }
    #[cfg(windows)]
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid_data(format!(
            "refusing reparse point result file: {}",
            path.display()
        )));
    }
    if !meta.file_type().is_file() {
        return Err(invalid_data(format!(
            "expected regular result file: {}",
            path.display()
        )));
    }
    Ok(path.to_path_buf())
}

const fn align8(n: usize) -> usize {
    (n + 7) & !7
}

fn invalid_data(msg: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, msg.into())
}

#[cfg(test)]
mod cache_order_tests {
    use super::*;

    fn test_key(i: u32) -> ChunkCacheKey {
        ChunkCacheKey {
            run_id: "mix".into(),
            metric: "pressure_mpa".into(),
            frame_start: i,
            element_start: 0,
        }
    }

    fn test_column(bytes: usize) -> CachedChunk {
        let len = (bytes - 64) / std::mem::size_of::<Option<f32>>();
        let value = CachedChunk::Column {
            group_start: 0,
            group_width: 8,
            values: Arc::new(vec![None; len]),
        };
        assert_eq!(value.approx_bytes(), bytes);
        value
    }

    #[test]
    fn promoted_chunk_survives_the_next_fifo_eviction() {
        const Q: usize = 256 * 1024;
        let store = ResultStore::new(4 * Q);
        store.insert_cache_entry(test_key(0), test_column(1024));
        store.insert_cache_entry(test_key(1), test_column(Q));
        store.insert_cache_entry(test_key(0), test_column(2048));
        assert_eq!(
            store.cache.lock().unwrap().order.front(),
            Some(&test_key(0))
        );

        // Promotion fits without eviction. The next insertion only needs one victim.
        let full = CachedChunk::Full(Arc::new(DecodedChunk {
            frame_start: 0,
            frame_count: 16,
            element_start: 0,
            element_count: 4096,
            validity_bitmap: vec![0xff; 8192],
            values_le: vec![0; Q],
        }));
        let expected = full.approx_bytes() + 2 * Q;
        store.insert_cache_entry(test_key(0), full);
        assert_eq!(store.cache.lock().unwrap().entries.len(), 2);
        store.insert_cache_entry(test_key(2), test_column(2 * Q));
        let cache = store.cache.lock().unwrap();
        assert_eq!(cache.order, [test_key(0), test_key(2)]);
        assert!(matches!(
            cache.entries.get(&test_key(0)),
            Some(CachedChunk::Full(_))
        ));
        assert_eq!(cache.used_bytes, expected);
    }

    #[test]
    fn concurrent_promotions_keep_fifo_and_budget_consistent() {
        let store = ResultStore::new(1024 * 1024);
        let start = std::sync::Barrier::new(4);
        let column = test_column(8192);
        std::thread::scope(|scope| {
            for tid in 0..4 {
                let (store, start, column) = (&store, &start, &column);
                scope.spawn(move || {
                    let full = CachedChunk::Full(Arc::new(DecodedChunk {
                        frame_start: tid,
                        frame_count: 16,
                        element_start: 0,
                        element_count: 4096,
                        validity_bitmap: vec![0xff; 8192],
                        values_le: vec![0; 262144],
                    }));
                    let held = store.reserve_series_buffer(true);
                    start.wait();
                    for i in 0..64 {
                        store.insert_cache_entry(test_key((tid + i) % 4), column.clone());
                        store.insert_cache_entry(test_key(tid), full.clone());
                        let cache = store.cache.lock().unwrap();
                        let keys: HashSet<_> = cache.order.iter().collect();
                        assert_eq!(keys.len(), cache.order.len());
                        assert_eq!(keys.len(), cache.entries.len());
                        let used: usize =
                            keys.iter().map(|k| cache.entries[*k].approx_bytes()).sum();
                        assert_eq!(used, cache.used_bytes);
                        assert!(used + cache.reserved_bytes <= cache.budget_bytes);
                    }
                    drop(held);
                });
            }
        });
        assert_eq!(store.cache.lock().unwrap().reserved_bytes, 0);
    }

    #[test]
    fn full_cache_only_reclaims_a_bounded_fifo_prefix_for_series() {
        const MIB: usize = 1024 * 1024;
        let store = ResultStore::new(16 * MIB);
        for i in 0..64 {
            store.insert_cache_entry(test_key(i), test_column(MIB / 4));
        }
        assert!(store.reserve_series_buffer(false).is_none());
        assert_eq!(store.cached_bytes(), 16 * MIB);
        let first = store.reserve_series_buffer(true).unwrap();
        assert_eq!(store.cached_bytes(), 16 * MIB - MIB / 2);
        assert!(store.lookup_cached_chunk(&test_key(1)).is_none());
        assert!(store.lookup_cached_chunk(&test_key(2)).is_some());
        let second = store.reserve_series_buffer(true).unwrap();
        assert!(store.reserve_series_buffer(true).is_none());
        assert_eq!(store.cached_bytes(), 15 * MIB);
        drop((first, second));
        assert_eq!(store.cache.lock().unwrap().reserved_bytes, 0);

        // Do not partially evict if the next FIFO entry exceeds the reclaim cap.
        let large = ResultStore::new(16 * MIB);
        large.insert_cache_entry(test_key(0), test_column(MIB / 4));
        large.insert_cache_entry(test_key(1), test_column(2 * MIB));
        large.insert_cache_entry(test_key(2), test_column(14 * MIB - MIB / 4));
        assert!(large.reserve_series_buffer(true).is_none());
        assert_eq!(large.cached_bytes(), 16 * MIB);
        assert!(large.lookup_cached_chunk(&test_key(0)).is_some());
    }

    #[test]
    fn concurrent_series_reservations_and_replacements_preserve_accounting() {
        let store = ResultStore::new(16 * 1024 * 1024);
        let column = test_column(256 * 1024);
        let small = test_column(64 * 1024);
        for i in 0..64 {
            store.insert_cache_entry(test_key(i), column.clone());
        }
        let start = std::sync::Barrier::new(6);
        std::thread::scope(|scope| {
            for tid in 0..6 {
                let (store, start, column, small) = (&store, &start, &column, &small);
                scope.spawn(move || {
                    start.wait();
                    for i in 0..128 {
                        let _held = store.reserve_series_buffer(true);
                        let item = if (i + tid) % 5 == 0 { small } else { column };
                        store.insert_cache_entry(test_key((i * 17 + tid) % 96), item.clone());
                        let cache = store.cache.lock().unwrap();
                        assert!(cache.used_bytes + cache.reserved_bytes <= cache.budget_bytes);
                        assert_eq!(cache.reserved_bytes % SERIES_EXTRA_BYTES, 0);
                        assert_eq!(cache.entries.len(), cache.order.len());
                        let keys: std::collections::HashSet<_> = cache.order.iter().collect();
                        assert_eq!(keys.len(), cache.order.len());
                        let total: usize = cache
                            .order
                            .iter()
                            .map(|k| cache.entries[k].approx_bytes())
                            .sum();
                        assert_eq!(total, cache.used_bytes);
                    }
                });
            }
        });
        assert_eq!(store.cache.lock().unwrap().reserved_bytes, 0);
    }

    #[test]
    fn series_buffers_share_cache_headroom_and_release_it_on_drop() {
        let store = ResultStore::new(1024 * 1024);
        let first = store.reserve_series_buffer(true).unwrap();
        let second = store.reserve_series_buffer(true).unwrap();
        assert!(store.reserve_series_buffer(true).is_none());

        let key = |frame_start| ChunkCacheKey {
            run_id: "run".into(),
            metric: "pressure_mpa".into(),
            frame_start,
            element_start: 0,
        };
        let column = |len| CachedChunk::Column {
            group_start: 0,
            group_width: 8,
            values: Arc::new(vec![None; len]),
        };
        // Two reservations leave 64 KiB. A replacement too large to fit
        // must not displace the existing value. A second 40 KiB entry evicts it.
        store.insert_cache_entry(key(0), column(5120));
        store.insert_cache_entry(key(0), column(8192));
        assert_eq!(store.cached_bytes(), column(5120).approx_bytes());
        store.insert_cache_entry(key(16), column(5120));
        assert!(store.lookup_cached_chunk(&key(0)).is_none());
        assert!(store.cached_bytes() + 2 * SERIES_EXTRA_BYTES <= store.budget_bytes());
        drop(second);
        assert!(store.reserve_series_buffer(true).is_some());
        drop(first);
        assert_eq!(store.cache.lock().unwrap().reserved_bytes, 0);
        store.insert_cache_entry(key(16), column(81920));
        assert!(store.reserve_series_buffer(true).is_none());
    }

    #[test]
    fn replacing_columns_keeps_one_fifo_slot_per_chunk() {
        let store = ResultStore::new(1024 * 1024);
        let key = |frame_start| ChunkCacheKey {
            run_id: "run".into(),
            metric: "pressure_mpa".into(),
            frame_start,
            element_start: 0,
        };
        let column = |group_start, len| CachedChunk::Column {
            group_start,
            group_width: 8,
            values: Arc::new(vec![Some(1.0); len]),
        };
        for i in 0..100 {
            for frame in [0, 16] {
                store.insert_cache_entry(key(frame), column(i % 2, 16));
            }
        }
        {
            let cache = store.cache.lock().unwrap();
            assert_eq!(cache.order.len(), 2);
            assert_eq!(cache.entries.len(), 2);
            assert_eq!(cache.used_bytes, 2 * column(0, 16).approx_bytes());
        }
        // Growing a replacement may require evicting the other chunk.
        let len = (store.budget_bytes() - 64) / std::mem::size_of::<Option<f32>>();
        store.insert_cache_entry(key(0), column(1, len));
        let cache = store.cache.lock().unwrap();
        assert_eq!(cache.order.len(), 1);
        assert_eq!(cache.order.front(), Some(&key(0)));
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.entries.contains_key(&key(0)));
        assert_eq!(cache.used_bytes, cache.budget_bytes);
    }
}

#[cfg(test)]
mod element_series_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(case: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydro-result-store-{case}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn expected_value(f: usize, e: usize) -> Option<f32> {
        if (f + e).is_multiple_of(7) || (f * 3 + e).is_multiple_of(11) {
            None
        } else {
            Some(f as f32 * 1000.0 + e as f32 * 0.5 + 1.0)
        }
    }

    fn build_chunk_payload(frame_count: u32, element_count: u32) -> (Vec<u8>, ResultChunkEntry) {
        let cells = frame_count as usize * element_count as usize;
        let bitmap_bytes = cells.div_ceil(8);
        let aligned_bitmap = (bitmap_bytes + 3) & !3;
        let mut payload = vec![0u8; aligned_bitmap + cells * 4];
        for f in 0..frame_count as usize {
            for e in 0..element_count as usize {
                let cell = f * element_count as usize + e;
                let off = aligned_bitmap + cell * 4;
                if (f + e) % 7 == 0 {
                    payload[off..off + 4].copy_from_slice(&f32::NAN.to_le_bytes());
                } else if (f * 3 + e) % 11 == 0 {
                    payload[cell >> 3] |= 1u8 << (cell & 7);
                    payload[off..off + 4].copy_from_slice(&f32::NAN.to_le_bytes());
                } else {
                    payload[cell >> 3] |= 1u8 << (cell & 7);
                    let v = f as f32 * 1000.0 + e as f32 * 0.5 + 1.0;
                    payload[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        let digest = hash(&payload);
        let entry = ResultChunkEntry {
            metric: "pressure_mpa".to_owned(),
            element_kind: ResultElementKind::Node,
            frame_start: 0,
            frame_count,
            element_start: 0,
            element_count,
            offset: 0,
            stored_length: payload.len() as u64,
            decoded_length: payload.len() as u64,
            codec: CHUNK_CODEC_RAW_LE_F32.to_owned(),
            blake3: digest,
            covered_count: element_count,
            applicable_count: element_count,
        };
        (payload, entry)
    }

    #[test]
    fn full_size_group_reads_stop_at_chunk_end_and_reject_damaged_tails() {
        const SIZES: [usize; 3] = [64 * 1024, 256 * 1024, 544 * 1024];
        let (mut payload, entry) = build_chunk_payload(16, 8192);
        let full = decode_chunk_payload(&entry, &payload).unwrap();
        let dir = TestDir::new("full-size-group");
        let bin = dir.0.join("chunk.bin");
        let read = |local_e: usize, size: usize| {
            let mut file = File::open(&bin).unwrap();
            let mut pos = 0;
            let mut scratch = vec![0u8; size];
            let group =
                stream_chunk_group_verified(&mut file, &mut pos, &entry, local_e, &mut scratch)?;
            assert_eq!(pos, entry.stored_length);
            assert_eq!(file.stream_position().unwrap(), pos);
            Ok::<_, io::Error>(group)
        };

        // A buffer larger than the chunk must leave the next chunk untouched.
        fs::write(&bin, [&payload[..], b"next chunk"].concat()).unwrap();
        for size in SIZES {
            for local_e in [0, 4099, 8191] {
                let group = read(local_e, size).unwrap();
                let start = local_e / 8 * 8;
                assert_eq!(group.len(), 16 * 8);
                for (i, value) in group.into_iter().enumerate() {
                    let (f, e) = (i / 8, start + i % 8);
                    assert_eq!(value, full.get(f, e));
                    assert_eq!(value, expected_value(f, e), "size={size} f={f} e={e}");
                }
            }
        }

        // Column 8191 is outside the requested group, but still covered by the digest.
        *payload.last_mut().unwrap() ^= 1;
        fs::write(&bin, &payload).unwrap();
        for size in SIZES {
            let err = read(0, size).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidData);
            assert!(err.to_string().contains("checksum mismatch"), "{err}");
        }
        payload.pop();
        fs::write(&bin, &payload).unwrap();
        for size in SIZES {
            assert_eq!(read(0, size).unwrap_err().kind(), ErrorKind::UnexpectedEof);
        }
    }

    #[test]
    fn stream_group_matches_expected_values_across_buffer_boundaries() {
        let frames = 7usize;
        let element_count = 19usize;
        let (payload, entry) = build_chunk_payload(frames as u32, element_count as u32);
        let dir = TestDir::new("cross");
        let bin = dir.0.join("chunk.bin");
        fs::write(&bin, &payload).unwrap();

        for scratch_len in [1usize, 2, 3, 5, 7, 13, CHUNK_STREAM_BUFFER_BYTES] {
            for local_e in [0usize, 3, 7, 8, 9, 15, 16, 18] {
                let mut file = File::open(&bin).unwrap();
                let mut logical_pos = 0u64;
                let mut scratch = vec![0u8; scratch_len];
                let values = stream_chunk_group_verified(
                    &mut file,
                    &mut logical_pos,
                    &entry,
                    local_e,
                    &mut scratch,
                )
                .unwrap();
                let (group_start, group_width) = column_group_bounds(local_e, element_count);
                assert_eq!(values.len(), frames * group_width);
                assert_eq!(logical_pos, payload.len() as u64);
                for f in 0..frames {
                    for k in 0..group_width {
                        let e = group_start + k;
                        assert_eq!(
                            values[f * group_width + k],
                            expected_value(f, e),
                            "scratch={scratch_len} f={f} e={e}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn last_group_uses_actual_width_and_is_charged_by_actual_length() {
        let frames = 5usize;
        let element_count = 19usize;
        let (payload, entry) = build_chunk_payload(frames as u32, element_count as u32);
        let dir = TestDir::new("last-group");
        let bin = dir.0.join("chunk.bin");
        fs::write(&bin, &payload).unwrap();

        for local_e in [16usize, 17, 18] {
            let (group_start, group_width) = column_group_bounds(local_e, element_count);
            assert_eq!((group_start, group_width), (16, 3));
            let mut file = File::open(&bin).unwrap();
            let mut logical_pos = 0u64;
            let mut scratch = vec![0u8; CHUNK_STREAM_BUFFER_BYTES];
            let values = stream_chunk_group_verified(
                &mut file,
                &mut logical_pos,
                &entry,
                local_e,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(values.len(), frames * 3);
            for f in 0..frames {
                for k in 0..3 {
                    assert_eq!(values[f * 3 + k], expected_value(f, group_start + k));
                }
            }
            let cached = CachedChunk::Column {
                group_start,
                group_width,
                values: Arc::new(values),
            };
            assert_eq!(
                cached.approx_bytes(),
                frames * 3 * std::mem::size_of::<Option<f32>>() + 64
            );
        }
    }

    #[test]
    fn stream_group_preserves_missing_and_non_finite_cells() {
        let (payload, entry) = build_chunk_payload(4, 9);
        let dir = TestDir::new("missing");
        let bin = dir.0.join("chunk.bin");
        fs::write(&bin, &payload).unwrap();

        // f=0,e=7 is missing (invalid bit); f=1,e=8 has a set validity bit with NaN.
        let valid_nan_cell = 9 + 8;
        assert_ne!(
            payload[valid_nan_cell >> 3] & (1u8 << (valid_nan_cell & 7)),
            0
        );
        let missing_cell = 7;
        assert_eq!(payload[missing_cell >> 3] & (1u8 << (missing_cell & 7)), 0);

        let mut file = File::open(&bin).unwrap();
        let mut logical_pos = 0u64;
        let mut scratch = vec![0u8; CHUNK_STREAM_BUFFER_BYTES];
        let last =
            stream_chunk_group_verified(&mut file, &mut logical_pos, &entry, 8, &mut scratch)
                .unwrap();
        assert_eq!(last[0], Some(0.5 * 8.0 + 1.0));
        assert_eq!(last[1], None, "valid NaN must map to missing");
        assert_eq!(last[2], expected_value(2, 8));
        assert_eq!(last[3], expected_value(3, 8));

        let mut file = File::open(&bin).unwrap();
        let mut logical_pos = 0u64;
        let first =
            stream_chunk_group_verified(&mut file, &mut logical_pos, &entry, 0, &mut scratch)
                .unwrap();
        assert_eq!(first[0], None, "invalid bitmap bit must map to missing");
        assert_eq!(first[1], expected_value(0, 1));
        assert_eq!(first[7], None);
        assert_eq!(first[8], expected_value(1, 0));
    }

    #[test]
    fn stream_group_rejects_corruption_in_non_target_columns() {
        let frames = 4usize;
        let element_count = 24usize;
        let (payload, entry) = build_chunk_payload(frames as u32, element_count as u32);
        let dir = TestDir::new("corrupt");
        let bin = dir.0.join("chunk.bin");

        // Corrupt a value byte of element 15, which is outside the target group 0..8.
        let mut corrupted_value = payload.clone();
        let cells = frames * element_count;
        let aligned_bitmap = (cells.div_ceil(8) + 3) & !3;
        let non_target_value = aligned_bitmap + (element_count + 15) * 4;
        corrupted_value[non_target_value] ^= 0x01;
        fs::write(&bin, &corrupted_value).unwrap();
        let mut file = File::open(&bin).unwrap();
        let mut logical_pos = 0u64;
        let mut scratch = vec![0u8; CHUNK_STREAM_BUFFER_BYTES];
        let err = stream_chunk_group_verified(&mut file, &mut logical_pos, &entry, 2, &mut scratch)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
        assert!(err.to_string().contains("checksum mismatch"), "{err}");

        // Corrupt a bitmap byte that only affects a non-target column.
        let mut corrupted_bitmap = payload.clone();
        corrupted_bitmap[0] ^= 0x01;
        fs::write(&bin, &corrupted_bitmap).unwrap();
        let mut file = File::open(&bin).unwrap();
        let mut logical_pos = 0u64;
        let err = stream_chunk_group_verified(&mut file, &mut logical_pos, &entry, 2, &mut scratch)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
        assert!(err.to_string().contains("checksum mismatch"), "{err}");
    }

    #[test]
    fn read_element_series_reuses_group_cache_and_prefers_full() {
        check_series_cache(4, 19);
        check_series_cache(16, 8195);
    }

    fn write_test_index(dir: &Path, entry: &ResultChunkEntry) -> Vec<String> {
        let frames = entry.frame_count;
        let element_count = entry.element_count;
        let index = ResultIndex {
            schema_version: RESULT_INDEX_SCHEMA_VERSION,
            engine: Engine::Epanet,
            model_hash: "blake3:test".to_owned(),
            report_start_seconds: 0,
            report_step_seconds: 3600,
            time_seconds: (0..frames).map(|f| i64::from(f) * 3600).collect(),
            time_chunk_frames: frames,
            spatial_chunk_elements: element_count,
            node_ids: (0..element_count).map(|i| format!("N{i}")).collect(),
            link_ids: Vec::new(),
            metrics: vec![ResultMetricSpec {
                metric: "pressure_mpa".to_owned(),
                unit: "MPa".to_owned(),
                element_kind: ResultElementKind::Node,
                source: ExtremeSource::InternalStepPeak,
                element_count,
                covered_count: element_count,
                applicable_count: element_count,
            }],
            chunks: vec![entry.clone()],
            summary: ResultSummaryArrays::default(),
        };
        let idx_bytes = serde_json::to_vec(&index).unwrap();
        fs::write(dir.join(RESULT_INDEX_FILENAME), &idx_bytes).unwrap();
        index.node_ids
    }

    #[test]
    fn same_store_keeps_interleaved_run_slices_and_series_isolated() {
        const BIAS: f32 = 1_000_000.0;
        let store = ResultStore::new(8 * 1024 * 1024);
        let a = TestDir::new("run-a");
        let b = TestDir::new("run-b");
        let (mut payload, mut entry) = build_chunk_payload(8, 19);
        let ids = write_test_index(&a.0, &entry);
        fs::write(a.0.join(RESULT_CHUNKS_FILENAME), &payload).unwrap();
        // Change every finite value without changing the bitmap, IDs or time grid.
        let values_start = payload.len() - 8 * 19 * 4;
        for cell in payload[values_start..].as_chunks_mut::<4>().0 {
            let value = f32::from_le_bytes(*cell);
            if value.is_finite() {
                cell.copy_from_slice(&(value + BIAS).to_le_bytes());
            }
        }
        entry.blake3 = hash(&payload);
        write_test_index(&b.0, &entry);
        fs::write(b.0.join(RESULT_CHUNKS_FILENAME), payload).unwrap();

        let series = |run: &str, dir: &TestDir, bias: f32, e: usize| {
            let result = store
                .read_element_series(
                    "scenario",
                    run,
                    &dir.0,
                    None,
                    None,
                    None,
                    "pressure_mpa",
                    &ids[e],
                )
                .unwrap();
            assert_eq!(result.run_id, run);
            assert_eq!(result.element_id, ids[e]);
            assert_eq!(result.points.len(), 8);
            for (f, point) in result.points.iter().enumerate() {
                assert_eq!(point.time_seconds, f as i64 * 3600);
                assert_eq!(
                    point.value,
                    expected_value(f, e).map(|v| f64::from(v + bias))
                );
            }
        };
        let slice = |run: &str, dir: &TestDir, bias: f32| {
            let bytes = store
                .read_slice_v1(
                    "scenario",
                    run,
                    "geom",
                    &dir.0,
                    None,
                    None,
                    None,
                    &ids,
                    &[],
                    false,
                    "pressure_mpa",
                    2,
                    6,
                )
                .unwrap();
            let decoded = decode_slice_v1(&bytes).unwrap();
            assert_eq!(decoded.meta.run_id, run);
            assert_eq!(decoded.meta.frame_start, 2);
            assert_eq!(decoded.meta.frame_count, 6);
            assert_eq!(decoded.meta.element_count, 19);
            for f in 2..8 {
                assert_eq!(decoded.time_seconds[f - 2], f as i32 * 3600);
                for e in 0..19 {
                    assert_eq!(
                        decoded.get(f - 2, e),
                        expected_value(f, e).map(|v| v + bias)
                    );
                }
            }
        };
        series("a", &a, 0.0, 5);
        series("b", &b, BIAS, 5);
        series("a", &a, 0.0, 5);
        slice("b", &b, BIAS);
        series("a", &a, 0.0, 18);
        slice("a", &a, 0.0);
        slice("b", &b, BIAS);
        series("b", &b, BIAS, 18);
        series("a", &a, 0.0, 18);
    }

    fn check_series_cache(frames: u32, element_count: u32) {
        let tail = element_count as usize - 2;
        let tail_id = format!("N{tail}");
        let (payload, entry) = build_chunk_payload(frames, element_count);
        let dir = TestDir::new("series-cache");
        let bin_path = dir.0.join(RESULT_CHUNKS_FILENAME);
        fs::write(&bin_path, &payload).unwrap();
        write_test_index(&dir.0, &entry);

        let store = ResultStore::new(8 * 1024 * 1024);
        let read = |element_id: &str| {
            store
                .read_element_series(
                    "scenario",
                    "run",
                    &dir.0,
                    None,
                    None,
                    None,
                    "pressure_mpa",
                    element_id,
                )
                .unwrap()
        };
        let assert_series = |response: &ElementSeriesResponse, e: usize| {
            assert_eq!(response.points.len(), frames as usize);
            for (f, point) in response.points.iter().enumerate() {
                assert_eq!(point.time_seconds, f as i64 * 3600);
                assert_eq!(point.value, expected_value(f, e).map(f64::from));
            }
        };

        let n5 = read("N5");
        assert_eq!(store.cache.lock().unwrap().reserved_bytes, 0);
        assert_series(&n5, 5);
        assert_eq!(
            store.cached_bytes(),
            frames as usize * 8 * std::mem::size_of::<Option<f32>>() + 64
        );

        let mut corrupted = payload.clone();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0xff;
        fs::write(&bin_path, &corrupted).unwrap();

        // Cached column group is reused without touching the (now corrupt) file.
        assert_eq!(read("N5"), n5);
        let n2 = read("N2");
        assert_series(&n2, 2);

        // A different group misses and must read and reject the corrupt file.
        assert!(
            store
                .read_element_series(
                    "scenario",
                    "run",
                    &dir.0,
                    None,
                    None,
                    None,
                    "pressure_mpa",
                    &tail_id,
                )
                .is_err()
        );

        assert_eq!(store.cache.lock().unwrap().reserved_bytes, 0);
        fs::write(&bin_path, &payload).unwrap();
        let last_series = read(&tail_id);
        assert_series(&last_series, tail);
        assert_eq!(
            store.cached_bytes(),
            frames as usize * 3 * std::mem::size_of::<Option<f32>>() + 64
        );

        // Loading the full chunk replaces the column entry; full stays preferred.
        let full = store.load_chunk("run", &bin_path, &entry).unwrap();
        assert_eq!(store.cached_bytes(), full.approx_bytes());
        {
            let cache = store.cache.lock().unwrap();
            let key = chunk_cache_key("run", &entry);
            assert!(matches!(
                cache.entries.get(&key),
                Some(CachedChunk::Full(_))
            ));
        }
        fs::write(&bin_path, &corrupted).unwrap();
        assert_eq!(read("N5"), n5);
        assert_eq!(read(&tail_id), last_series);
    }
}
