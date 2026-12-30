//! Standard-library deterministic spatial indexing, geometric primitives, and Union-Find
//! for HydroGraph IR topology analysis.
//!
//! Uses a uniform spatial grid + AABB filter with explicit candidate and pair work budgets
//! so dense areas or extreme coordinates never trigger O(N^2) stalls.

use crate::hydrograph::raw::Point2D;
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_MAX_CELLS_PER_ITEM: usize = 512;
pub const DEFAULT_MAX_PAIR_CHECKS: usize = 2_000_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb2D {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Aabb2D {
    #[must_use]
    pub fn from_point(p: Point2D, pad: f64) -> Self {
        Self {
            min_x: p.x - pad,
            min_y: p.y - pad,
            max_x: p.x + pad,
            max_y: p.y + pad,
        }
    }

    #[must_use]
    pub fn from_points(pts: &[Point2D], pad: f64) -> Option<Self> {
        let mut iter = pts.iter().filter(|p| p.x.is_finite() && p.y.is_finite());
        let first = *iter.next()?;
        let mut b = Self {
            min_x: first.x,
            min_y: first.y,
            max_x: first.x,
            max_y: first.y,
        };
        for p in iter {
            b.min_x = b.min_x.min(p.x);
            b.min_y = b.min_y.min(p.y);
            b.max_x = b.max_x.max(p.x);
            b.max_y = b.max_y.max(p.y);
        }
        b.min_x -= pad;
        b.min_y -= pad;
        b.max_x += pad;
        b.max_y += pad;
        Some(b)
    }

    #[must_use]
    pub fn intersects(&self, other: &Self) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
    }
}

/// Deterministic uniform spatial grid keyed by `(cell_x, cell_y)`.
#[derive(Debug, Clone)]
pub struct UniformSpatialGrid {
    cell_size: f64,
    cells: BTreeMap<(i64, i64), Vec<usize>>,
    overflow_items: Vec<usize>,
}

impl UniformSpatialGrid {
    #[must_use]
    pub fn new(cell_size: f64) -> Self {
        Self {
            cell_size: cell_size.max(0.5),
            cells: BTreeMap::new(),
            overflow_items: Vec::new(),
        }
    }

    fn cell_coord(&self, v: f64) -> i64 {
        (v / self.cell_size).floor().clamp(-1e12, 1e12) as i64
    }

    pub fn insert(&mut self, index: usize, aabb: Aabb2D) {
        let ix0 = self.cell_coord(aabb.min_x);
        let ix1 = self.cell_coord(aabb.max_x);
        let iy0 = self.cell_coord(aabb.min_y);
        let iy1 = self.cell_coord(aabb.max_y);
        let span_x = (ix1 - ix0).saturating_add(1).max(1) as u128;
        let span_y = (iy1 - iy0).saturating_add(1).max(1) as u128;
        if span_x.saturating_mul(span_y) > DEFAULT_MAX_CELLS_PER_ITEM as u128 {
            self.overflow_items.push(index);
            return;
        }
        for ix in ix0..=ix1 {
            for iy in iy0..=iy1 {
                self.cells.entry((ix, iy)).or_default().push(index);
            }
        }
    }

    /// Returns deterministically sorted unique candidate indices overlapping `aabb`.
    #[must_use]
    pub fn query(&self, aabb: Aabb2D, max_candidates: usize) -> Vec<usize> {
        let ix0 = self.cell_coord(aabb.min_x);
        let ix1 = self.cell_coord(aabb.max_x);
        let iy0 = self.cell_coord(aabb.min_y);
        let iy1 = self.cell_coord(aabb.max_y);
        let mut found = BTreeSet::new();
        let span_x = (ix1 - ix0).saturating_add(1).max(1) as u128;
        let span_y = (iy1 - iy0).saturating_add(1).max(1) as u128;
        if span_x.saturating_mul(span_y) <= DEFAULT_MAX_CELLS_PER_ITEM as u128 {
            'outer: for ix in ix0..=ix1 {
                for iy in iy0..=iy1 {
                    if let Some(bucket) = self.cells.get(&(ix, iy)) {
                        for &idx in bucket {
                            found.insert(idx);
                            if found.len() >= max_candidates {
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
        for &idx in &self.overflow_items {
            if found.len() >= max_candidates {
                break;
            }
            found.insert(idx);
        }
        found.into_iter().collect()
    }
}

/// Exact distance from point `p` to line segment `a..b`, plus clamped parameter `t in [0, 1]`
/// and closest projected point.
#[must_use]
pub fn point_to_segment_distance(p: Point2D, a: Point2D, b: Point2D) -> (f64, f64, Point2D) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-18 {
        return ((p.x - a.x).hypot(p.y - a.y), 0.0, a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len_sq).clamp(0.0, 1.0);
    let proj = Point2D {
        x: a.x + t * dx,
        y: a.y + t * dy,
    };
    ((p.x - proj.x).hypot(p.y - proj.y), t, proj)
}

/// Exact polyline length in meters.
#[must_use]
pub fn polyline_length_m(vertices: &[Point2D]) -> f64 {
    let mut total = 0.0;
    for w in vertices.windows(2) {
        total += (w[1].x - w[0].x).hypot(w[1].y - w[0].y);
    }
    total
}

/// Distance from `p` to polyline; returns `(min_dist_m, segment_index, local_t, projected_point)`.
#[must_use]
pub fn point_to_polyline_distance(
    p: Point2D,
    vertices: &[Point2D],
) -> Option<(f64, usize, f64, Point2D)> {
    if vertices.len() < 2 {
        return None;
    }
    let mut best: Option<(f64, usize, f64, Point2D)> = None;
    for (seg_idx, w) in vertices.windows(2).enumerate() {
        let (d, t, proj) = point_to_segment_distance(p, w[0], w[1]);
        if best.is_none_or(|(bd, _, _, _)| d < bd) {
            best = Some((d, seg_idx, t, proj));
        }
    }
    best
}

/// Detects a strict interior crossing between segments `(a1, a2)` and `(b1, b2)`.
/// Returns `Some((intersection_point, ta, tb))` ONLY when both parameters lie strictly inside
/// `(eps, 1 - eps)` so normal shared-endpoint junctions are NOT flagged as crossings.
#[must_use]
pub fn proper_segment_intersection(
    a1: Point2D,
    a2: Point2D,
    b1: Point2D,
    b2: Point2D,
) -> Option<(Point2D, f64, f64)> {
    let r_x = a2.x - a1.x;
    let r_y = a2.y - a1.y;
    let s_x = b2.x - b1.x;
    let s_y = b2.y - b1.y;
    let denom = r_x * s_y - r_y * s_x;
    if denom.abs() < 1e-12 {
        return None;
    }
    let qpx = b1.x - a1.x;
    let qpy = b1.y - a1.y;
    let ta = (qpx * s_y - qpy * s_x) / denom;
    let tb = (qpx * r_y - qpy * r_x) / denom;
    const EPS: f64 = 1e-4;
    if ta > EPS && ta < 1.0 - EPS && tb > EPS && tb < 1.0 - EPS {
        Some((
            Point2D {
                x: a1.x + ta * r_x,
                y: a1.y + ta * r_y,
            },
            ta,
            tb,
        ))
    } else {
        None
    }
}

/// Deterministic Union-Find for connected-component analysis.
#[derive(Debug, Clone)]
pub struct DisjointSet {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl DisjointSet {
    #[must_use]
    pub fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    pub fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let p = self.parent[x];
            self.parent[x] = self.parent[p];
            x = p;
        }
        x
    }

    pub fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return;
        }
        if self.rank[ra] < self.rank[rb] {
            self.parent[ra] = rb;
        } else if self.rank[ra] > self.rank[rb] {
            self.parent[rb] = ra;
        } else {
            self.parent[rb] = ra;
            self.rank[ra] = self.rank[ra].saturating_add(1);
        }
    }
}
