//! Streaming chunk writer for `results.bin` + `results.idx` inside one worker sandbox.
//!
//! Each chunk stores a time-major window `[frame_start..frame_start+frame_count)` ×
//! `[element_start..element_start+element_count)` with an explicit validity bitmap
//! followed by 4-byte-aligned Little Endian `f32` values. Missing/unreported values
//! have their validity bit cleared (`0`) and payload set to `f32::NAN` so missing data
//! is never coerced into `0.0`.
//!
//! Publishing is atomic: chunks stream to `results.bin.tmp`, the verified index is
//! written to `results.idx.tmp`, both are flushed and closed, and only then renamed to
//! `results.bin` / `results.idx`.

use crate::Result;
use crate::protocol::{
    CHUNK_CODEC_RAW_LE_F32, Engine, RESULT_CHUNKS_FILENAME, RESULT_INDEX_FILENAME,
    RESULT_INDEX_SCHEMA_VERSION, ResultChunkEntry, ResultElementKind, ResultIndex,
    ResultMetricSpec, ResultSummaryArrays, hash,
};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

pub const DEFAULT_TIME_CHUNK_FRAMES: u32 = 16;
pub const DEFAULT_SPATIAL_CHUNK_ELEMENTS: u32 = 8192;

pub struct ChunkedResultWriter {
    bin_tmp: String,
    idx_tmp: String,
    writer: BufWriter<File>,
    offset: u64,
    chunks: Vec<ResultChunkEntry>,
    time_chunk_frames: u32,
    spatial_chunk_elements: u32,
}

impl ChunkedResultWriter {
    pub fn create(time_chunk_frames: u32, spatial_chunk_elements: u32) -> Result<Self> {
        let bin_tmp = format!("{RESULT_CHUNKS_FILENAME}.tmp");
        let idx_tmp = format!("{RESULT_INDEX_FILENAME}.tmp");
        let file = File::create_new(&bin_tmp)?;
        Ok(Self {
            bin_tmp,
            idx_tmp,
            writer: BufWriter::with_capacity(256 * 1024, file),
            offset: 0,
            chunks: Vec::new(),
            time_chunk_frames: time_chunk_frames.max(1),
            spatial_chunk_elements: spatial_chunk_elements.max(1),
        })
    }

    pub fn spatial_chunk_elements(&self) -> u32 {
        self.spatial_chunk_elements
    }

    pub fn time_chunk_frames(&self) -> u32 {
        self.time_chunk_frames
    }

    /// Writes one time-major chunk for `[frame_start .. frame_start + frame_count)` ×
    /// `[element_start .. element_start + element_count)`.
    ///
    /// `values` must have length `frame_count * element_count`. Each `Some(v)` with
    /// finite `v` sets its validity bit and stores `v as f32`; `None` or non-finite
    /// clears the validity bit and stores `f32::NAN`.
    #[allow(clippy::too_many_arguments)]
    pub fn write_chunk(
        &mut self,
        metric: &str,
        element_kind: ResultElementKind,
        frame_start: u32,
        frame_count: u32,
        element_start: u32,
        element_count: u32,
        applicable_count: u32,
        values: &[Option<f32>],
    ) -> Result<()> {
        let expected = (frame_count as usize)
            .checked_mul(element_count as usize)
            .ok_or("chunk cell count overflow")?;
        if values.len() != expected {
            return Err(format!(
                "chunk payload length mismatch for {metric}: expected {expected}, got {}",
                values.len()
            )
            .into());
        }
        let bitmap_bytes = expected.div_ceil(8);
        let aligned_bitmap_bytes = (bitmap_bytes + 3) & !3;
        let payload_len = aligned_bitmap_bytes
            .checked_add(expected.checked_mul(4).ok_or("chunk byte size overflow")?)
            .ok_or("chunk byte size overflow")?;
        let mut payload = vec![0u8; payload_len];
        let mut covered_elements = vec![false; element_count as usize];
        let mut cursor = aligned_bitmap_bytes;
        for (cell_idx, sample) in values.iter().enumerate() {
            let fval = match sample {
                Some(v) if v.is_finite() => {
                    payload[cell_idx >> 3] |= 1u8 << (cell_idx & 7);
                    if element_count > 0 {
                        covered_elements[cell_idx % (element_count as usize)] = true;
                    }
                    *v
                }
                _ => f32::NAN,
            };
            payload[cursor..cursor + 4].copy_from_slice(&fval.to_le_bytes());
            cursor += 4;
        }
        let covered_count = covered_elements.into_iter().filter(|b| *b).count() as u32;
        let digest = hash(&payload);
        self.writer.write_all(&payload)?;
        let stored_length = payload.len() as u64;
        let entry = ResultChunkEntry {
            metric: metric.to_owned(),
            element_kind,
            frame_start,
            frame_count,
            element_start,
            element_count,
            offset: self.offset,
            stored_length,
            decoded_length: stored_length,
            codec: CHUNK_CODEC_RAW_LE_F32.to_owned(),
            blake3: digest,
            covered_count,
            applicable_count,
        };
        self.offset = self
            .offset
            .checked_add(stored_length)
            .ok_or("results.bin offset overflow")?;
        self.chunks.push(entry);
        Ok(())
    }

    /// Flushes, validates, and atomically publishes `results.bin` and `results.idx`.
    /// Returns `(total_published_bytes, results_idx_blake3)`.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_and_publish(
        mut self,
        engine: Engine,
        model_hash: String,
        report_start_seconds: i64,
        report_step_seconds: i64,
        time_seconds: Vec<i64>,
        node_ids: Vec<String>,
        link_ids: Vec<String>,
        metrics: Vec<ResultMetricSpec>,
        summary: ResultSummaryArrays,
    ) -> Result<(u64, String)> {
        self.writer.flush()?;
        drop(self.writer);

        // Verify bin file length matches tracked offset.
        let bin_len = fs::metadata(&self.bin_tmp)?.len();
        if bin_len != self.offset {
            let _ = fs::remove_file(&self.bin_tmp);
            return Err("results.bin length mismatch after flush".into());
        }

        let index = ResultIndex {
            schema_version: RESULT_INDEX_SCHEMA_VERSION,
            engine,
            model_hash,
            report_start_seconds,
            report_step_seconds,
            time_seconds,
            time_chunk_frames: self.time_chunk_frames,
            spatial_chunk_elements: self.spatial_chunk_elements,
            node_ids,
            link_ids,
            metrics,
            chunks: self.chunks,
            summary,
        };

        let idx_bytes = serde_json::to_vec(&index)?;
        let idx_blake3 = hash(&idx_bytes);
        let mut idx_file = File::create_new(&self.idx_tmp)?;
        idx_file.write_all(&idx_bytes)?;
        idx_file.flush()?;
        drop(idx_file);
        let idx_len = idx_bytes.len() as u64;

        if Path::new(RESULT_CHUNKS_FILENAME).symlink_metadata().is_ok()
            || Path::new(RESULT_INDEX_FILENAME).symlink_metadata().is_ok()
        {
            let _ = fs::remove_file(&self.bin_tmp);
            let _ = fs::remove_file(&self.idx_tmp);
            return Err("result chunk destination already exists".into());
        }

        fs::rename(&self.bin_tmp, RESULT_CHUNKS_FILENAME)?;
        if let Err(error) = fs::rename(&self.idx_tmp, RESULT_INDEX_FILENAME) {
            let _ = fs::remove_file(RESULT_CHUNKS_FILENAME);
            let _ = fs::remove_file(&self.idx_tmp);
            return Err(error.into());
        }
        Ok((bin_len.saturating_add(idx_len), idx_blake3))
    }
}
