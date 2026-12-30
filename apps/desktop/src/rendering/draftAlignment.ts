import { nodeHasRawCoord, type DecodedGeometryPayload } from "./geometryBuffers";

// Draft HWG1 normalizes each snapshot independently. Recover the uniform scale
// and offset from paired engineering and display coordinates before overlaying.
export function engineeringFrame(g: DecodedGeometryPayload) {
  if (g.meta.coord_mode !== "normalized_planar") return null;
  const raw = g.nodeRawXY, map = g.nodeMapXY;
  let anchor = -1, span = 0, scale = 0;
  for (let i = 0; i < g.meta.node_count; i++) {
    if (!nodeHasRawCoord(g, i)) continue;
    if (anchor < 0) anchor = 2 * i;
    for (const axis of [0, 1]) {
      const delta = map[2 * i + axis] - map[anchor + axis];
      if (Math.abs(delta) > span) {
        span = Math.abs(delta);
        scale = (raw[2 * i + axis] - raw[anchor + axis]) / delta;
      }
    }
  }
  if (span < 1e-10 || !Number.isFinite(scale) || scale <= 0) return null;
  const x = raw[anchor] - scale * map[anchor];
  const y = raw[anchor + 1] - scale * map[anchor + 1];
  const tolerance = Math.max(1e-6, scale * 1e-9);
  for (let i = 0; i < g.meta.node_count; i++) {
    if (!nodeHasRawCoord(g, i)) continue;
    if (!(Math.abs(x + scale * map[i * 2] - raw[i * 2]) <= tolerance &&
          Math.abs(y + scale * map[i * 2 + 1] - raw[i * 2 + 1]) <= tolerance)) return null;
  }
  return { x, y, scale };
}
