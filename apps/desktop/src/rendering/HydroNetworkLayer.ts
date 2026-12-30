import type maplibregl from "maplibre-gl";
import type { MapColorMode } from "../types/hydro";
import type { DecodedGeometryPayload } from "./geometryBuffers";
import { LINK_FLAG_CLOSED, NODE_KIND_OUTFALL, NODE_KIND_RESERVOIR, NODE_KIND_STORAGE, NODE_KIND_TANK } from "./geometryBuffers";
import { performanceProbe } from "./performanceProbe";

const COLOR_MODE_INDEX: Record<MapColorMode, number> = {
  pressure: 0,
  fill_ratio: 1,
  velocity: 2,
  diameter: 3,
};

const LINK_VS = `#version 300 es
precision highp float;

layout(location = 0) in vec2 a_corner;   // x in [0,1] along link, y in [-1,1] across width
layout(location = 1) in vec4 a_endpoints; // (p0.x, p0.y, p1.x, p1.y) in local Mercator
layout(location = 2) in vec2 a_static;    // (widthPx, flags)
layout(location = 3) in float a_metric;   // dynamic f32 metric (or NaN)
layout(location = 4) in vec4 a_state;     // (valid, selected, extreme, closed) in 0..1

uniform mat4 u_mvp;
uniform vec2 u_viewport;
uniform float u_dpr;
uniform int u_color_mode;
uniform int u_is_swmm;

out vec4 v_color;

vec3 rampFillRatio(float hd) {
  if (hd <= 0.55) return vec3(0.114, 0.604, 0.424); // #1d9a6c
  if (hd <= 0.75) return vec3(0.169, 0.494, 0.757); // #2b7ec1
  if (hd <= 0.95) return vec3(0.918, 0.486, 0.114); // #ea7c1d
  return vec3(0.839, 0.212, 0.220);                 // #d63638
}

vec3 rampVelocity(float v) {
  if (v < 0.6) return vec3(0.169, 0.494, 0.757);    // #2b7ec1
  if (v <= 1.8) return vec3(0.114, 0.604, 0.424);   // #1d9a6c
  if (v <= 2.5) return vec3(0.918, 0.486, 0.114);   // #ea7c1d
  return vec3(0.839, 0.212, 0.220);                 // #d63638
}

vec3 rampDiameter(float d) {
  if (d <= 150.0) return vec3(0.369, 0.506, 0.675); // #5e81ac
  if (d <= 300.0) return vec3(0.180, 0.478, 0.722); // #2e7ab8
  if (d <= 600.0) return vec3(0.055, 0.561, 0.541); // #0e8f8a
  if (d <= 1000.0) return vec3(0.078, 0.325, 0.533);// #145388
  return vec3(0.102, 0.184, 0.294);                 // #1a2f4b
}

void main() {
  vec4 c0 = u_mvp * vec4(a_endpoints.xy, 0.0, 1.0);
  vec4 c1 = u_mvp * vec4(a_endpoints.zw, 0.0, 1.0);
  vec2 ndc0 = c0.xy / max(abs(c0.w), 1e-6);
  vec2 ndc1 = c1.xy / max(abs(c1.w), 1e-6);
  vec2 s0 = ndc0 * u_viewport * 0.5;
  vec2 s1 = ndc1 * u_viewport * 0.5;
  vec2 dir = s1 - s0;
  float len = length(dir);
  vec2 normal = len > 1e-4 ? vec2(-dir.y, dir.x) / len : vec2(0.0, 1.0);

  float selected = a_state.y;
  float extreme = a_state.z;
  float widthPx = a_static.x + (selected > 0.5 ? 3.5 : 0.0) + (extreme > 0.5 ? 1.5 : 0.0);
  vec2 offsetPx = normal * (a_corner.y * widthPx * 0.5 * u_dpr);
  vec2 offsetNdc = (offsetPx * 2.0) / max(u_viewport, vec2(1.0));

  vec4 clip = mix(c0, c1, a_corner.x);
  gl_Position = vec4(clip.xy + offsetNdc * clip.w, clip.z, clip.w);

  bool valid = a_state.x > 0.5 && !(isnan(a_metric) || isinf(a_metric));
  bool isClosed = a_state.w > 0.5;
  vec3 col = vec3(0.541, 0.608, 0.682); // #8a9bae missing/unrun
  if (u_color_mode == 1) {
    col = valid ? rampFillRatio(a_metric) : vec3(0.541, 0.608, 0.682);
  } else if (u_color_mode == 2) {
    col = valid ? rampVelocity(a_metric) : vec3(0.541, 0.608, 0.682);
  } else if (u_color_mode == 3) {
    col = valid ? rampDiameter(a_metric) : vec3(0.541, 0.608, 0.682);
  } else {
    col = isClosed ? vec3(0.706, 0.412, 0.055) : vec3(0.294, 0.424, 0.553);
  }
  if (selected > 0.5) {
    col = mix(col, vec3(0.961, 0.620, 0.043), 0.72); // #f59e0b amber highlight
  } else if (extreme > 0.5) {
    col = mix(col, vec3(0.761, 0.212, 0.212), 0.55); // #c23636 extreme accent
  }
  v_color = vec4(col, 0.92);
}
`;

const LINK_FS = `#version 300 es
precision mediump float;
in vec4 v_color;
out vec4 outColor;
void main() {
  outColor = v_color;
}
`;

const NODE_VS = `#version 300 es
precision highp float;

layout(location = 0) in vec2 a_pos;      // local Mercator (x, y)
layout(location = 1) in vec2 a_static;   // (radiusPx, kind)
layout(location = 2) in float a_metric;  // dynamic f32 metric (pressure or depth)
layout(location = 3) in vec4 a_state;    // (valid, selected, extreme, flooding) in 0..1

uniform mat4 u_mvp;
uniform float u_dpr;
uniform int u_color_mode;
uniform int u_is_swmm;
uniform int u_has_results;
uniform float u_zoom_scale;

out vec4 v_fill;
out vec4 v_stroke;

vec3 rampPressure(float p) {
  if (p < 0.0) return vec3(0.839, 0.212, 0.220);   // #d63638
  if (p < 0.14) return vec3(0.918, 0.486, 0.114);  // #ea7c1d
  if (p <= 0.45) return vec3(0.114, 0.604, 0.424); // #1d9a6c
  if (p <= 0.60) return vec3(0.114, 0.455, 0.722); // #1d74b8
  return vec3(0.482, 0.247, 0.627);                // #7b3fa0
}

void main() {
  gl_Position = u_mvp * vec4(a_pos, 0.0, 1.0);
  float selected = a_state.y;
  float extreme = a_state.z;
  float flooding = a_state.w;
  float radius = a_static.x * u_zoom_scale + (selected > 0.5 ? 3.0 : 0.0) + (extreme > 0.5 || flooding > 0.5 ? 2.0 : 0.0);
  gl_PointSize = max(3.0, radius * 2.0 * u_dpr);

  int kind = int(a_static.y + 0.5);
  bool valid = a_state.x > 0.5 && !(isnan(a_metric) || isinf(a_metric));
  vec3 fill = vec3(0.173, 0.298, 0.431); // #2c4c6e default
  if (kind == ${NODE_KIND_RESERVOIR} || kind == ${NODE_KIND_TANK}) {
    fill = vec3(0.055, 0.353, 0.588); // #0e5a96
  } else if (kind == ${NODE_KIND_OUTFALL}) {
    fill = vec3(0.055, 0.561, 0.541); // #0e8f8a
  } else if (kind == ${NODE_KIND_STORAGE}) {
    fill = vec3(0.329, 0.431, 0.541); // #546e8a
  } else if (u_is_swmm == 0 && u_color_mode == 0) {
    fill = valid ? rampPressure(a_metric) : vec3(0.482, 0.561, 0.639); // #7b8fa3 missing
  } else if (u_is_swmm == 1 && flooding > 0.5) {
    fill = vec3(0.839, 0.212, 0.220); // #d63638 flooding
  } else if (u_has_results == 1) {
    fill = vec3(0.231, 0.396, 0.549); // #3b658c
  }

  vec3 stroke = vec3(1.0, 1.0, 1.0);
  if (selected > 0.5) {
    stroke = vec3(0.851, 0.467, 0.024); // #d97706
  } else if (extreme > 0.5 || flooding > 0.5) {
    stroke = vec3(0.839, 0.212, 0.220); // #d63638
  }
  v_fill = vec4(fill, 0.96);
  v_stroke = vec4(stroke, 1.0);
}
`;

const NODE_FS = `#version 300 es
precision mediump float;
in vec4 v_fill;
in vec4 v_stroke;
out vec4 outColor;
void main() {
  vec2 d = gl_PointCoord - vec2(0.5);
  float r = length(d);
  if (r > 0.5) discard;
  float edge = smoothstep(0.48, 0.50, r);
  float ring = smoothstep(0.34, 0.38, r);
  vec3 col = mix(v_fill.rgb, v_stroke.rgb, ring);
  outColor = vec4(col, (1.0 - edge) * v_fill.a);
}
`;

function diameterWidthPx(d: number): number {
  if (!Number.isFinite(d)) return 3.0;
  if (d <= 120) return 2.4;
  if (d <= 250) return 3.4;
  if (d <= 500) return 4.6;
  if (d <= 900) return 6.0;
  return 7.4;
}

function compileShader(gl: WebGL2RenderingContext, type: number, source: string): WebGLShader {
  const shader = gl.createShader(type);
  if (!shader) throw new Error("Failed to allocate WebGL shader");
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const info = gl.getShaderInfoLog(shader) ?? "unknown shader error";
    gl.deleteShader(shader);
    throw new Error(`WebGL shader compile failed: ${info}`);
  }
  return shader;
}

function createProgram(gl: WebGL2RenderingContext, vsSrc: string, fsSrc: string): WebGLProgram {
  const vs = compileShader(gl, gl.VERTEX_SHADER, vsSrc);
  const fs = compileShader(gl, gl.FRAGMENT_SHADER, fsSrc);
  const prog = gl.createProgram();
  if (!prog) throw new Error("Failed to allocate WebGL program");
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    const info = gl.getProgramInfoLog(prog) ?? "unknown link error";
    gl.deleteProgram(prog);
    throw new Error(`WebGL program link failed: ${info}`);
  }
  return prog;
}

/**
 * Computes `mvp * Translate(ox, oy, 0)` in Float64 so GPU local Float32 vertex coordinates
 * maintain full double-precision alignment even at high zoom levels.
 */
function translateMvp64(mvp: ArrayLike<number>, ox: number, oy: number, out: Float32Array): void {
  for (let i = 0; i < 12; i++) {
    out[i] = mvp[i];
  }
  for (let r = 0; r < 4; r++) {
    out[12 + r] = mvp[r] * ox + mvp[4 + r] * oy + mvp[12 + r];
  }
}

/**
 * MapLibre GL v5 Custom WebGL2 Layer separating static geometry VBOs (`STATIC_DRAW`)
 * from dynamic metric & state VBOs (`DYNAMIC_DRAW`, updated strictly via `bufferSubData`).
 */
export class HydroNetworkLayer implements maplibregl.CustomLayerInterface {
  readonly id = "hydro-network-webgl";
  readonly type = "custom" as const;
  readonly renderingMode = "2d" as const;

  private map: maplibregl.Map | null = null;
  private gl: WebGL2RenderingContext | null = null;

  private linkProgram: WebGLProgram | null = null;
  private nodeProgram: WebGLProgram | null = null;
  private linkVao: WebGLVertexArrayObject | null = null;
  private nodeVao: WebGLVertexArrayObject | null = null;

  private quadVbo: WebGLBuffer | null = null;
  private linkStaticEndpointsVbo: WebGLBuffer | null = null;
  private linkStaticStyleVbo: WebGLBuffer | null = null;
  private linkMetricVbo: WebGLBuffer | null = null;
  private linkStateVbo: WebGLBuffer | null = null;

  private nodeStaticPosVbo: WebGLBuffer | null = null;
  private nodeStaticStyleVbo: WebGLBuffer | null = null;
  private nodeMetricVbo: WebGLBuffer | null = null;
  private nodeStateVbo: WebGLBuffer | null = null;

  private geometry: DecodedGeometryPayload | null = null;
  private uploadedGeometryHash: string | null = null;
  private nodeCount = 0;
  private linkCount = 0;
  private segmentCount = 0;
  /** Maps each rendered polyline segment index back to its original engineering link index (`0D2-P0-23`). */
  private segmentToLink = new Uint32Array(0);

  // Pre-allocated CPU shadow buffers for zero-allocation `bufferSubData` updates
  private nodeMetricCpu = new Float32Array(0);
  private nodeStateCpu = new Uint8Array(0);
  private linkMetricCpu = new Float32Array(0);
  private linkStateCpu = new Uint8Array(0);
  private segMetricCpu = new Float32Array(0);
  private segStateCpu = new Uint8Array(0);

  private colorMode: MapColorMode = "pressure";
  private isSwmm = false;
  private hasResults = false;
  private readonly localMvp = new Float32Array(16);

  private staticDirty = false;
  private nodeDynamicDirty = false;
  private linkDynamicDirty = false;
  private pendingNewMetricFrame = false;

  onAdd(map: maplibregl.Map, gl: WebGLRenderingContext | WebGL2RenderingContext): void {
    this.map = map;
    if (!(gl instanceof WebGL2RenderingContext)) {
      console.warn("HydroNetworkLayer requires WebGL2RenderingContext");
      return;
    }
    this.gl = gl;
    this.initResources(gl);
    if (this.geometry) {
      this.staticDirty = true;
      this.uploadStaticIfNeeded();
    }
  }

  onRemove(_map: maplibregl.Map, gl: WebGLRenderingContext | WebGL2RenderingContext): void {
    if (gl instanceof WebGL2RenderingContext) {
      this.releaseResources(gl);
    }
    this.gl = null;
    this.map = null;
  }

  handleContextRestored(gl: WebGLRenderingContext | WebGL2RenderingContext): void {
    if (!(gl instanceof WebGL2RenderingContext)) return;
    this.gl = gl;
    this.initResources(gl);
    this.uploadedGeometryHash = null;
    if (this.geometry) {
      this.staticDirty = true;
      this.nodeDynamicDirty = true;
      this.linkDynamicDirty = true;
      this.map?.triggerRepaint();
    }
  }

  private initResources(gl: WebGL2RenderingContext): void {
    this.linkProgram = createProgram(gl, LINK_VS, LINK_FS);
    this.nodeProgram = createProgram(gl, NODE_VS, NODE_FS);

    this.quadVbo = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, this.quadVbo);
    gl.bufferData(
      gl.ARRAY_BUFFER,
      new Float32Array([0, -1, 1, -1, 0, 1, 0, 1, 1, -1, 1, 1]),
      gl.STATIC_DRAW
    );

    this.linkStaticEndpointsVbo = gl.createBuffer();
    this.linkStaticStyleVbo = gl.createBuffer();
    this.linkMetricVbo = gl.createBuffer();
    this.linkStateVbo = gl.createBuffer();

    this.linkVao = gl.createVertexArray();
    gl.bindVertexArray(this.linkVao);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.quadVbo);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    gl.vertexAttribDivisor(0, 0);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.linkStaticEndpointsVbo);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 4, gl.FLOAT, false, 0, 0);
    gl.vertexAttribDivisor(1, 1);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.linkStaticStyleVbo);
    gl.enableVertexAttribArray(2);
    gl.vertexAttribPointer(2, 2, gl.FLOAT, false, 0, 0);
    gl.vertexAttribDivisor(2, 1);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.linkMetricVbo);
    gl.enableVertexAttribArray(3);
    gl.vertexAttribPointer(3, 1, gl.FLOAT, false, 0, 0);
    gl.vertexAttribDivisor(3, 1);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.linkStateVbo);
    gl.enableVertexAttribArray(4);
    gl.vertexAttribPointer(4, 4, gl.UNSIGNED_BYTE, true, 0, 0);
    gl.vertexAttribDivisor(4, 1);

    this.nodeStaticPosVbo = gl.createBuffer();
    this.nodeStaticStyleVbo = gl.createBuffer();
    this.nodeMetricVbo = gl.createBuffer();
    this.nodeStateVbo = gl.createBuffer();

    this.nodeVao = gl.createVertexArray();
    gl.bindVertexArray(this.nodeVao);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeStaticPosVbo);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeStaticStyleVbo);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 2, gl.FLOAT, false, 0, 0);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeMetricVbo);
    gl.enableVertexAttribArray(2);
    gl.vertexAttribPointer(2, 1, gl.FLOAT, false, 0, 0);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeStateVbo);
    gl.enableVertexAttribArray(3);
    gl.vertexAttribPointer(3, 4, gl.UNSIGNED_BYTE, true, 0, 0);

    gl.bindVertexArray(null);
    gl.bindBuffer(gl.ARRAY_BUFFER, null);
  }

  private releaseResources(gl: WebGL2RenderingContext): void {
    const bufs = [
      this.quadVbo,
      this.linkStaticEndpointsVbo,
      this.linkStaticStyleVbo,
      this.linkMetricVbo,
      this.linkStateVbo,
      this.nodeStaticPosVbo,
      this.nodeStaticStyleVbo,
      this.nodeMetricVbo,
      this.nodeStateVbo,
    ];
    for (const b of bufs) {
      if (b) gl.deleteBuffer(b);
    }
    if (this.linkVao) gl.deleteVertexArray(this.linkVao);
    if (this.nodeVao) gl.deleteVertexArray(this.nodeVao);
    if (this.linkProgram) gl.deleteProgram(this.linkProgram);
    if (this.nodeProgram) gl.deleteProgram(this.nodeProgram);
    this.linkProgram = null;
    this.nodeProgram = null;
    this.linkVao = null;
    this.nodeVao = null;
    this.uploadedGeometryHash = null;
  }

  /**
   * Updates static GPU buffers ONLY when `geometry_hash` changes.
   */
  setGeometry(geom: DecodedGeometryPayload | null): void {
    if (!geom) {
      this.geometry = null;
      this.uploadedGeometryHash = null;
      this.nodeCount = 0;
      this.linkCount = 0;
      this.segmentCount = 0;
      this.segmentToLink = new Uint32Array(0);
      this.map?.triggerRepaint();
      return;
    }
    this.geometry = geom;
    this.isSwmm = geom.meta.engine === "swmm";
    if (this.uploadedGeometryHash === geom.meta.geometry_hash) {
      return;
    }
    this.nodeCount = geom.meta.node_count;
    this.linkCount = geom.meta.link_count;
    const vOff = geom.linkVertexOffsets;
    let totalSegs = 0;
    for (let i = 0; i < this.linkCount; i++) {
      const extra = vOff ? vOff[i + 1] - vOff[i] : 0;
      totalSegs += extra + 1;
    }
    this.segmentCount = totalSegs;
    this.segmentToLink = new Uint32Array(totalSegs);
    let segCursor = 0;
    for (let i = 0; i < this.linkCount; i++) {
      const segsForLink = (vOff ? vOff[i + 1] - vOff[i] : 0) + 1;
      for (let s = 0; s < segsForLink; s++) {
        this.segmentToLink[segCursor++] = i;
      }
    }
    this.nodeMetricCpu = new Float32Array(this.nodeCount);
    this.nodeMetricCpu.fill(Number.NaN);
    this.nodeStateCpu = new Uint8Array(this.nodeCount * 4);
    this.linkMetricCpu = new Float32Array(this.linkCount);
    this.linkMetricCpu.fill(Number.NaN);
    this.linkStateCpu = new Uint8Array(this.linkCount * 4);
    this.segMetricCpu = new Float32Array(this.segmentCount);
    this.segMetricCpu.fill(Number.NaN);
    this.segStateCpu = new Uint8Array(this.segmentCount * 4);
    // Preserve static closed-pipe flag in state channel 3
    for (let i = 0; i < this.linkCount; i++) {
      this.linkStateCpu[i * 4 + 3] = (geom.linkFlags[i] & LINK_FLAG_CLOSED) !== 0 ? 255 : 0;
    }
    this.syncSegmentDynamicFromLinks();
    this.staticDirty = true;
    this.nodeDynamicDirty = true;
    this.linkDynamicDirty = true;
    this.map?.triggerRepaint();
  }

  setColorMode(mode: MapColorMode, hasResults: boolean): void {
    this.colorMode = mode;
    this.hasResults = hasResults;
    if (mode === "diameter" && this.geometry) {
      for (let i = 0; i < this.linkCount; i++) {
        const d = this.geometry.linkDiameterMm[i];
        this.linkMetricCpu[i] = d;
        this.linkStateCpu[i * 4] = Number.isFinite(d) ? 255 : 0;
      }
      this.linkDynamicDirty = true;
    }
    this.map?.triggerRepaint();
  }

  /**
   * Dynamic update of node metric values + validity bitmap (uses `bufferSubData`, zero static rebuild).
   */
  updateNodeMetric(
    values: Float32Array,
    validFlags: Uint8Array,
    isNewMetricFrame = true,
    floodingFlags?: Uint8Array
  ): void {
    const n = Math.min(this.nodeCount, values.length, validFlags.length);
    this.nodeMetricCpu.set(values.subarray(0, n), 0);
    for (let i = 0; i < n; i++) {
      this.nodeStateCpu[i * 4] = validFlags[i] ? 255 : 0;
      if (floodingFlags && i < floodingFlags.length) {
        this.nodeStateCpu[i * 4 + 3] = floodingFlags[i] ? 255 : 0;
      }
    }
    this.nodeDynamicDirty = true;
    if (isNewMetricFrame) this.pendingNewMetricFrame = true;
    this.map?.triggerRepaint();
  }

  /**
   * Dynamic update of link metric values + validity bitmap (uses `bufferSubData`, zero static rebuild).
   */
  updateLinkMetric(values: Float32Array, validFlags: Uint8Array, isNewMetricFrame = true): void {
    const m = Math.min(this.linkCount, values.length, validFlags.length);
    this.linkMetricCpu.set(values.subarray(0, m), 0);
    for (let i = 0; i < m; i++) {
      this.linkStateCpu[i * 4] = validFlags[i] ? 255 : 0;
    }
    this.linkDynamicDirty = true;
    if (isNewMetricFrame) this.pendingNewMetricFrame = true;
    this.map?.triggerRepaint();
  }

  /**
   * Dynamic selection & extreme highlight update (uses `bufferSubData` ONLY).
   */
  updateHighlights(
    selectedNodeIndices: Iterable<number>,
    selectedLinkIndices: Iterable<number>,
    extremeNodeIndex: number | null,
    extremeLinkIndex: number | null
  ): void {
    for (let i = 0; i < this.nodeCount; i++) {
      this.nodeStateCpu[i * 4 + 1] = 0;
      this.nodeStateCpu[i * 4 + 2] = 0;
    }
    for (const idx of selectedNodeIndices) {
      if (idx >= 0 && idx < this.nodeCount) this.nodeStateCpu[idx * 4 + 1] = 255;
    }
    if (extremeNodeIndex !== null && extremeNodeIndex >= 0 && extremeNodeIndex < this.nodeCount) {
      this.nodeStateCpu[extremeNodeIndex * 4 + 2] = 255;
    }

    for (let i = 0; i < this.linkCount; i++) {
      this.linkStateCpu[i * 4 + 1] = 0;
      this.linkStateCpu[i * 4 + 2] = 0;
    }
    for (const idx of selectedLinkIndices) {
      if (idx >= 0 && idx < this.linkCount) this.linkStateCpu[idx * 4 + 1] = 255;
    }
    if (extremeLinkIndex !== null && extremeLinkIndex >= 0 && extremeLinkIndex < this.linkCount) {
      this.linkStateCpu[extremeLinkIndex * 4 + 2] = 255;
    }

    this.nodeDynamicDirty = true;
    this.linkDynamicDirty = true;
    this.map?.triggerRepaint();
  }

  private syncSegmentDynamicFromLinks(): void {
    for (let s = 0; s < this.segmentCount; s++) {
      const li = this.segmentToLink[s];
      this.segMetricCpu[s] = this.linkMetricCpu[li];
      const sb = s * 4;
      const lb = li * 4;
      this.segStateCpu[sb] = this.linkStateCpu[lb];
      this.segStateCpu[sb + 1] = this.linkStateCpu[lb + 1];
      this.segStateCpu[sb + 2] = this.linkStateCpu[lb + 2];
      this.segStateCpu[sb + 3] = this.linkStateCpu[lb + 3];
    }
  }

  private uploadStaticIfNeeded(): void {
    const gl = this.gl;
    const geom = this.geometry;
    if (!gl || !geom || !this.staticDirty) return;
    const t0 = performance.now();

    const n = geom.meta.node_count;
    const m = geom.meta.link_count;
    const localXY = geom.nodeMercatorLocalXY;
    const vOff = geom.linkVertexOffsets;
    const vLocalXY = geom.linkVertexMercatorLocalXY;

    const endpoints = new Float32Array(this.segmentCount * 4);
    const linkStyle = new Float32Array(this.segmentCount * 2);
    let segIdx = 0;
    for (let i = 0; i < m; i++) {
      const a = geom.linkFrom[i];
      const b = geom.linkTo[i];
      const wPx = diameterWidthPx(geom.linkDiameterMm[i]);
      const flags = geom.linkFlags[i];
      let prevX = localXY[a * 2];
      let prevY = localXY[a * 2 + 1];
      if (vOff && vLocalXY) {
        const vs = vOff[i];
        const ve = vOff[i + 1];
        for (let vi = vs; vi < ve; vi++) {
          const vx = vLocalXY[vi * 2];
          const vy = vLocalXY[vi * 2 + 1];
          endpoints[segIdx * 4] = prevX;
          endpoints[segIdx * 4 + 1] = prevY;
          endpoints[segIdx * 4 + 2] = vx;
          endpoints[segIdx * 4 + 3] = vy;
          linkStyle[segIdx * 2] = wPx;
          linkStyle[segIdx * 2 + 1] = flags;
          segIdx++;
          prevX = vx;
          prevY = vy;
        }
      }
      endpoints[segIdx * 4] = prevX;
      endpoints[segIdx * 4 + 1] = prevY;
      endpoints[segIdx * 4 + 2] = localXY[b * 2];
      endpoints[segIdx * 4 + 3] = localXY[b * 2 + 1];
      linkStyle[segIdx * 2] = wPx;
      linkStyle[segIdx * 2 + 1] = flags;
      segIdx++;
    }

    const nodeStyle = new Float32Array(n * 2);
    for (let i = 0; i < n; i++) {
      const k = geom.nodeKind[i];
      const radius =
        k === NODE_KIND_RESERVOIR || k === NODE_KIND_TANK
          ? 7.5
          : k === NODE_KIND_OUTFALL || k === NODE_KIND_STORAGE
            ? 7.0
            : 4.8;
      nodeStyle[i * 2] = radius;
      nodeStyle[i * 2 + 1] = k;
    }

    this.syncSegmentDynamicFromLinks();

    gl.bindBuffer(gl.ARRAY_BUFFER, this.linkStaticEndpointsVbo);
    gl.bufferData(gl.ARRAY_BUFFER, endpoints, gl.STATIC_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.linkStaticStyleVbo);
    gl.bufferData(gl.ARRAY_BUFFER, linkStyle, gl.STATIC_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.linkMetricVbo);
    gl.bufferData(gl.ARRAY_BUFFER, this.segMetricCpu, gl.DYNAMIC_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.linkStateVbo);
    gl.bufferData(gl.ARRAY_BUFFER, this.segStateCpu, gl.DYNAMIC_DRAW);

    gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeStaticPosVbo);
    gl.bufferData(gl.ARRAY_BUFFER, localXY, gl.STATIC_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeStaticStyleVbo);
    gl.bufferData(gl.ARRAY_BUFFER, nodeStyle, gl.STATIC_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeMetricVbo);
    gl.bufferData(gl.ARRAY_BUFFER, this.nodeMetricCpu, gl.DYNAMIC_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeStateVbo);
    gl.bufferData(gl.ARRAY_BUFFER, this.nodeStateCpu, gl.DYNAMIC_DRAW);

    gl.bindBuffer(gl.ARRAY_BUFFER, null);

    const allocatedBytes =
      endpoints.byteLength +
      linkStyle.byteLength +
      this.segMetricCpu.byteLength +
      this.segStateCpu.byteLength +
      localXY.byteLength +
      nodeStyle.byteLength +
      this.nodeMetricCpu.byteLength +
      this.nodeStateCpu.byteLength +
      48;

    this.uploadedGeometryHash = geom.meta.geometry_hash;
    this.staticDirty = false;
    this.nodeDynamicDirty = false;
    this.linkDynamicDirty = false;
    performanceProbe.recordStaticGpuUpload(performance.now() - t0, allocatedBytes);
  }

  private uploadDynamicIfNeeded(): void {
    const gl = this.gl;
    if (!gl || (!this.nodeDynamicDirty && !this.linkDynamicDirty)) return;
    const t0 = performance.now();
    if (this.linkDynamicDirty && this.segmentCount > 0) {
      this.syncSegmentDynamicFromLinks();
      gl.bindBuffer(gl.ARRAY_BUFFER, this.linkMetricVbo);
      gl.bufferSubData(gl.ARRAY_BUFFER, 0, this.segMetricCpu);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.linkStateVbo);
      gl.bufferSubData(gl.ARRAY_BUFFER, 0, this.segStateCpu);
      this.linkDynamicDirty = false;
    }
    if (this.nodeDynamicDirty && this.nodeCount > 0) {
      gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeMetricVbo);
      gl.bufferSubData(gl.ARRAY_BUFFER, 0, this.nodeMetricCpu);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.nodeStateVbo);
      gl.bufferSubData(gl.ARRAY_BUFFER, 0, this.nodeStateCpu);
      this.nodeDynamicDirty = false;
    }
    gl.bindBuffer(gl.ARRAY_BUFFER, null);
    performanceProbe.recordDynamicGpuUpload(performance.now() - t0, this.pendingNewMetricFrame);
    this.pendingNewMetricFrame = false;
  }

  render(
    gl: WebGLRenderingContext | WebGL2RenderingContext,
    options: maplibregl.CustomRenderMethodInput
  ): void {
    if (!(gl instanceof WebGL2RenderingContext) || !this.geometry || !this.linkProgram || !this.nodeProgram) {
      return;
    }
    this.uploadStaticIfNeeded();
    this.uploadDynamicIfNeeded();

    const mvp =
      (options.defaultProjectionData as { mainMatrix?: ArrayLike<number> } | undefined)?.mainMatrix ??
      options.modelViewProjectionMatrix;
    const [ox, oy] = this.geometry.mercatorOrigin;
    translateMvp64(mvp, ox, oy, this.localMvp);

    const dpr = typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1;
    const vpW = gl.drawingBufferWidth;
    const vpH = gl.drawingBufferHeight;
    const colorModeIdx = COLOR_MODE_INDEX[this.colorMode] ?? 0;

    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.disable(gl.DEPTH_TEST);

    // 1. Draw instanced link segments (polylines expanded with original link mapping)
    if (this.segmentCount > 0) {
      gl.useProgram(this.linkProgram);
      gl.bindVertexArray(this.linkVao);
      gl.uniformMatrix4fv(gl.getUniformLocation(this.linkProgram, "u_mvp"), false, this.localMvp);
      gl.uniform2f(gl.getUniformLocation(this.linkProgram, "u_viewport"), vpW, vpH);
      gl.uniform1f(gl.getUniformLocation(this.linkProgram, "u_dpr"), dpr);
      gl.uniform1i(gl.getUniformLocation(this.linkProgram, "u_color_mode"), colorModeIdx);
      gl.uniform1i(gl.getUniformLocation(this.linkProgram, "u_is_swmm"), this.isSwmm ? 1 : 0);
      gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, this.segmentCount);
    }

    // 2. Draw nodes
    if (this.nodeCount > 0) {
      const zoom = this.map?.getZoom() ?? 11;
      const zoomScale = Math.max(0.45, Math.min(1.25, (zoom - 6) * 0.14));
      gl.useProgram(this.nodeProgram);
      gl.bindVertexArray(this.nodeVao);
      gl.uniformMatrix4fv(gl.getUniformLocation(this.nodeProgram, "u_mvp"), false, this.localMvp);
      gl.uniform1f(gl.getUniformLocation(this.nodeProgram, "u_dpr"), dpr);
      gl.uniform1i(gl.getUniformLocation(this.nodeProgram, "u_color_mode"), colorModeIdx);
      gl.uniform1i(gl.getUniformLocation(this.nodeProgram, "u_is_swmm"), this.isSwmm ? 1 : 0);
      gl.uniform1i(gl.getUniformLocation(this.nodeProgram, "u_has_results"), this.hasResults ? 1 : 0);
      gl.uniform1f(gl.getUniformLocation(this.nodeProgram, "u_zoom_scale"), zoomScale);
      gl.drawArrays(gl.POINTS, 0, this.nodeCount);
    }

    gl.bindVertexArray(null);
    performanceProbe.recordRenderedFrame();
  }
}
