import type { DecodedGeometryPayload } from "./geometryBuffers";

function getLinkPolylinePts(geom: DecodedGeometryPayload, linkIndex: number): [number, number][] {
  const a = geom.linkFrom[linkIndex];
  const b = geom.linkTo[linkIndex];
  const pts: [number, number][] = [[geom.nodeMapXY[a * 2], geom.nodeMapXY[a * 2 + 1]]];
  const offsets = geom.linkVertexOffsets;
  const vxy = geom.linkVertexMapXY;
  if (offsets && vxy && linkIndex + 1 < offsets.length) {
    const start = offsets[linkIndex];
    const end = offsets[linkIndex + 1];
    for (let vi = start; vi < end; vi++) {
      pts.push([vxy[vi * 2], vxy[vi * 2 + 1]]);
    }
  }
  pts.push([geom.nodeMapXY[b * 2], geom.nodeMapXY[b * 2 + 1]]);
  return pts;
}

export interface ScreenProjector {
  project(lonLat: [number, number]): { x: number; y: number };
  unproject(point: [number, number]): { lng: number; lat: number };
}

export interface PickHit {
  kind: "node" | "link";
  index: number;
  distancePx: number;
}

/**
 * Uniform spatial grid index built once per static geometry load.
 * Supports both straight links and multi-vertex polylines (`SEC_LINK_VERTEX_OFFSETS` /
 * `SEC_LINK_VERTEX_XY`) while always returning the original engineering link index (`0D2-P0-23`).
 */
export class SpatialPickIndex {
  private readonly cols: number;
  private readonly rows: number;
  private readonly minX: number;
  private readonly minY: number;
  private readonly invCellX: number;
  private readonly invCellY: number;
  private readonly nodeBuckets: number[][];
  private readonly linkBuckets: number[][];
  private readonly geom: DecodedGeometryPayload;

  constructor(geom: DecodedGeometryPayload, gridDim = 64) {
    this.geom = geom;
    const [[bMinX, bMinY], [bMaxX, bMaxY]] = geom.meta.bounds;
    this.minX = bMinX;
    this.minY = bMinY;
    const spanX = Math.max(bMaxX - bMinX, 1e-6);
    const spanY = Math.max(bMaxY - bMinY, 1e-6);
    this.cols = gridDim;
    this.rows = gridDim;
    this.invCellX = gridDim / spanX;
    this.invCellY = gridDim / spanY;
    const total = gridDim * gridDim;
    this.nodeBuckets = Array.from({ length: total }, () => []);
    this.linkBuckets = Array.from({ length: total }, () => []);

    const n = geom.meta.node_count;
    for (let i = 0; i < n; i++) {
      const cx = this.clampCol(Math.floor((geom.nodeMapXY[i * 2] - this.minX) * this.invCellX));
      const cy = this.clampRow(Math.floor((geom.nodeMapXY[i * 2 + 1] - this.minY) * this.invCellY));
      this.nodeBuckets[cy * this.cols + cx].push(i);
    }

    const m = geom.meta.link_count;
    const vOffsets = geom.linkVertexOffsets;
    const vXY = geom.linkVertexMapXY;
    for (let i = 0; i < m; i++) {
      const a = geom.linkFrom[i];
      const b = geom.linkTo[i];
      let loX = Math.min(geom.nodeMapXY[a * 2], geom.nodeMapXY[b * 2]);
      let hiX = Math.max(geom.nodeMapXY[a * 2], geom.nodeMapXY[b * 2]);
      let loY = Math.min(geom.nodeMapXY[a * 2 + 1], geom.nodeMapXY[b * 2 + 1]);
      let hiY = Math.max(geom.nodeMapXY[a * 2 + 1], geom.nodeMapXY[b * 2 + 1]);
      if (vOffsets && vXY) {
        const vs = vOffsets[i];
        const ve = vOffsets[i + 1];
        for (let vi = vs; vi < ve; vi++) {
          const vx = vXY[vi * 2];
          const vy = vXY[vi * 2 + 1];
          if (vx < loX) loX = vx;
          if (vx > hiX) hiX = vx;
          if (vy < loY) loY = vy;
          if (vy > hiY) hiY = vy;
        }
      }
      const c0 = this.clampCol(Math.floor((loX - this.minX) * this.invCellX));
      const c1 = this.clampCol(Math.floor((hiX - this.minX) * this.invCellX));
      const r0 = this.clampRow(Math.floor((loY - this.minY) * this.invCellY));
      const r1 = this.clampRow(Math.floor((hiY - this.minY) * this.invCellY));
      for (let r = r0; r <= r1; r++) {
        for (let c = c0; c <= c1; c++) {
          this.linkBuckets[r * this.cols + c].push(i);
        }
      }
    }
  }

  private clampCol(c: number): number {
    return c < 0 ? 0 : c >= this.cols ? this.cols - 1 : c;
  }

  private clampRow(r: number): number {
    return r < 0 ? 0 : r >= this.rows ? this.rows - 1 : r;
  }

  pickPoint(
    screenX: number,
    screenY: number,
    projector: ScreenProjector,
    nodeTolerancePx = 10,
    linkTolerancePx = 8
  ): PickHit | null {
    const tol = Math.max(nodeTolerancePx, linkTolerancePx) + 2;
    const nw = projector.unproject([screenX - tol, screenY - tol]);
    const se = projector.unproject([screenX + tol, screenY + tol]);
    const minLon = Math.min(nw.lng, se.lng);
    const maxLon = Math.max(nw.lng, se.lng);
    const minLat = Math.min(nw.lat, se.lat);
    const maxLat = Math.max(nw.lat, se.lat);
    const c0 = this.clampCol(Math.floor((minLon - this.minX) * this.invCellX));
    const c1 = this.clampCol(Math.floor((maxLon - this.minX) * this.invCellX));
    const r0 = this.clampRow(Math.floor((minLat - this.minY) * this.invCellY));
    const r1 = this.clampRow(Math.floor((maxLat - this.minY) * this.invCellY));

    const mapXY = this.geom.nodeMapXY;
    let bestNode: PickHit | null = null;
    for (let r = r0; r <= r1; r++) {
      for (let c = c0; c <= c1; c++) {
        const bucket = this.nodeBuckets[r * this.cols + c];
        for (let k = 0; k < bucket.length; k++) {
          const idx = bucket[k];
          const p = projector.project([mapXY[idx * 2], mapXY[idx * 2 + 1]]);
          const dist = Math.hypot(p.x - screenX, p.y - screenY);
          if (dist <= nodeTolerancePx && (!bestNode || dist < bestNode.distancePx)) {
            bestNode = { kind: "node", index: idx, distancePx: dist };
          }
        }
      }
    }
    if (bestNode) return bestNode;

    let bestLink: PickHit | null = null;
    const visitedLinks = new Set<number>();
    for (let r = r0; r <= r1; r++) {
      for (let c = c0; c <= c1; c++) {
        const bucket = this.linkBuckets[r * this.cols + c];
        for (let k = 0; k < bucket.length; k++) {
          const idx = bucket[k];
          if (visitedLinks.has(idx)) continue;
          visitedLinks.add(idx);
          const poly = getLinkPolylinePts(this.geom, idx);
          let minDist = Number.POSITIVE_INFINITY;
          let prev = projector.project(poly[0]);
          for (let s = 1; s < poly.length; s++) {
            const cur = projector.project(poly[s]);
            const d = pointToSegmentDistance(screenX, screenY, prev.x, prev.y, cur.x, cur.y);
            if (d < minDist) minDist = d;
            prev = cur;
          }
          if (minDist <= linkTolerancePx && (!bestLink || minDist < bestLink.distancePx)) {
            bestLink = { kind: "link", index: idx, distancePx: minDist };
          }
        }
      }
    }
    return bestLink;
  }

  pickBox(
    left: number,
    top: number,
    right: number,
    bottom: number,
    projector: ScreenProjector
  ): { nodeIndices: number[]; linkIndices: number[] } {
    const x0 = Math.min(left, right);
    const x1 = Math.max(left, right);
    const y0 = Math.min(top, bottom);
    const y1 = Math.max(top, bottom);

    const nw = projector.unproject([x0, y0]);
    const se = projector.unproject([x1, y1]);
    const minLon = Math.min(nw.lng, se.lng);
    const maxLon = Math.max(nw.lng, se.lng);
    const minLat = Math.min(nw.lat, se.lat);
    const maxLat = Math.max(nw.lat, se.lat);
    const c0 = this.clampCol(Math.floor((minLon - this.minX) * this.invCellX));
    const c1 = this.clampCol(Math.floor((maxLon - this.minX) * this.invCellX));
    const r0 = this.clampRow(Math.floor((minLat - this.minY) * this.invCellY));
    const r1 = this.clampRow(Math.floor((maxLat - this.minY) * this.invCellY));

    const mapXY = this.geom.nodeMapXY;
    const nodeIndices: number[] = [];
    for (let r = r0; r <= r1; r++) {
      for (let c = c0; c <= c1; c++) {
        const bucket = this.nodeBuckets[r * this.cols + c];
        for (let k = 0; k < bucket.length; k++) {
          const idx = bucket[k];
          const p = projector.project([mapXY[idx * 2], mapXY[idx * 2 + 1]]);
          if (p.x >= x0 && p.x <= x1 && p.y >= y0 && p.y <= y1) {
            nodeIndices.push(idx);
          }
        }
      }
    }

    const linkIndices: number[] = [];
    const visitedLinks = new Set<number>();
    for (let r = r0; r <= r1; r++) {
      for (let c = c0; c <= c1; c++) {
        const bucket = this.linkBuckets[r * this.cols + c];
        for (let k = 0; k < bucket.length; k++) {
          const idx = bucket[k];
          if (visitedLinks.has(idx)) continue;
          visitedLinks.add(idx);
          const poly = getLinkPolylinePts(this.geom, idx);
          let prev = projector.project(poly[0]);
          let hit = false;
          for (let s = 1; s < poly.length; s++) {
            const cur = projector.project(poly[s]);
            if (segmentIntersectsBox(prev.x, prev.y, cur.x, cur.y, x0, y0, x1, y1)) {
              hit = true;
              break;
            }
            prev = cur;
          }
          if (hit) {
            linkIndices.push(idx);
          }
        }
      }
    }

    return { nodeIndices, linkIndices };
  }
}

function pointToSegmentDistance(
  px: number,
  py: number,
  ax: number,
  ay: number,
  bx: number,
  by: number
): number {
  const dx = bx - ax;
  const dy = by - ay;
  const lenSq = dx * dx + dy * dy;
  if (lenSq <= 1e-9) return Math.hypot(px - ax, py - ay);
  const t = Math.max(0, Math.min(1, ((px - ax) * dx + (py - ay) * dy) / lenSq));
  return Math.hypot(px - (ax + t * dx), py - (ay + t * dy));
}

function segmentIntersectsBox(
  ax: number,
  ay: number,
  bx: number,
  by: number,
  x0: number,
  y0: number,
  x1: number,
  y1: number
): boolean {
  if (Math.max(ax, bx) < x0 || Math.min(ax, bx) > x1) return false;
  if (Math.max(ay, by) < y0 || Math.min(ay, by) > y1) return false;
  if (ax >= x0 && ax <= x1 && ay >= y0 && ay <= y1) return true;
  if (bx >= x0 && bx <= x1 && by >= y0 && by <= y1) return true;
  const dx = bx - ax;
  const dy = by - ay;
  let t0 = 0;
  let t1 = 1;
  const checks: [number, number][] = [
    [-dx, ax - x0],
    [dx, x1 - ax],
    [-dy, ay - y0],
    [dy, y1 - ay],
  ];
  for (const [p, q] of checks) {
    if (Math.abs(p) < 1e-9) {
      if (q < 0) return false;
    } else {
      const r = q / p;
      if (p < 0) {
        if (r > t1) return false;
        if (r > t0) t0 = r;
      } else {
        if (r < t0) return false;
        if (r < t1) t1 = r;
      }
    }
  }
  return t0 <= t1;
}
