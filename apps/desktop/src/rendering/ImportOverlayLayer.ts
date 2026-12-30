/**
 * Draft-only cleaning overlay layer for MapLibre GL.
 * Strictly isolated from solved scenario results (`0D2-P0-23`, `0D2-P0-28`):
 * displays original vs cleaned geometry, repair diff vectors, and red/yellow/green issue markers.
 */

import type maplibregl from "maplibre-gl";
import type { DecodedGeometryPayload } from "./geometryBuffers";
import { getLinkMapPolyline } from "./geometryBuffers";
import type { GraphIssue, IssueSeverity } from "../types/hydrograph";

export interface DraftOverlayFeatureCollection {
  type: "FeatureCollection";
  features: Array<{
    type: "Feature";
    geometry:
      | { type: "Point"; coordinates: [number, number] }
      | { type: "LineString"; coordinates: [number, number][] };
    properties: Record<string, string | number | boolean>;
  }>;
}

export type DraftViewMode = "cleaned" | "original" | "diff";

const SOURCE_DRAFT_LINKS = "hydro-import-draft-links";
const SOURCE_DRAFT_ISSUES = "hydro-import-draft-issues";
const SOURCE_DIFF_VECTORS = "hydro-import-diff-vectors";

export class ImportOverlayLayer {
  private map: maplibregl.Map | null = null;
  private mounted = false;
  private viewMode: DraftViewMode = "cleaned";
  private draftSessionKey: string | null = null;

  attach(map: maplibregl.Map): void {
    this.map = map;
    this.ensureLayers();
  }

  detach(): void {
    if (!this.map || !this.mounted) {
      this.map = null;
      return;
    }
    const layerIds = [
      "hydro-import-draft-links-line",
      "hydro-import-diff-vectors-line",
      "hydro-import-draft-issues-circle",
    ];
    for (const id of layerIds) {
      if (this.map.getLayer(id)) this.map.removeLayer(id);
    }
    const sourceIds = [SOURCE_DRAFT_LINKS, SOURCE_DRAFT_ISSUES, SOURCE_DIFF_VECTORS];
    for (const id of sourceIds) {
      if (this.map.getSource(id)) this.map.removeSource(id);
    }
    this.mounted = false;
    this.draftSessionKey = null;
    this.map = null;
  }

  setViewMode(mode: DraftViewMode): void {
    this.viewMode = mode;
    if (!this.map || !this.mounted) return;
    if (this.map.getLayer("hydro-import-diff-vectors-line")) {
      this.map.setLayoutProperty(
        "hydro-import-diff-vectors-line",
        "visibility",
        mode === "diff" ? "visible" : "none"
      );
    }
  }

  updateDraft(
    sessionKey: string,
    geom: DecodedGeometryPayload | null,
    issues: GraphIssue[],
    selectedObjectIds: Set<string>,
    diffSegments: Array<{ from: [number, number]; to: [number, number]; kind: string }> = []
  ): void {
    this.draftSessionKey = sessionKey;
    if (!this.map) return;
    this.ensureLayers();
    if (!geom) {
      this.clearData();
      return;
    }

    const severityById = new Map<string, IssueSeverity>();
    for (const iss of issues) {
      for (const uid of iss.object_uids) {
        const prev = severityById.get(uid);
        if (!prev || severityRank(iss.severity) > severityRank(prev)) {
          severityById.set(uid, iss.severity);
        }
      }
    }

    const linkFeatures: DraftOverlayFeatureCollection["features"] = [];
    const dec = new TextDecoder("utf-8");
    const m = geom.meta.link_count;
    const maxPreviewLinks = Math.min(m, 25000);
    for (let i = 0; i < maxPreviewLinks; i++) {
      const id = dec.decode(geom.linkIdUtf8.subarray(geom.linkIdOffsets[i], geom.linkIdOffsets[i + 1]));
      const sev = severityById.get(id) ?? "green";
      const coords = getLinkMapPolyline(geom, i);
      linkFeatures.push({
        type: "Feature",
        geometry: { type: "LineString", coordinates: coords },
        properties: {
          id,
          severity: sev,
          selected: selectedObjectIds.has(id),
          is_draft: true,
        },
      });
    }

    const issueFeatures: DraftOverlayFeatureCollection["features"] = [];
    const n = geom.meta.node_count;
    for (let i = 0; i < n; i++) {
      const id = dec.decode(geom.nodeIdUtf8.subarray(geom.nodeIdOffsets[i], geom.nodeIdOffsets[i + 1]));
      const sev = severityById.get(id);
      if (!sev && !selectedObjectIds.has(id)) continue;
      issueFeatures.push({
        type: "Feature",
        geometry: {
          type: "Point",
          coordinates: [geom.nodeMapXY[i * 2], geom.nodeMapXY[i * 2 + 1]],
        },
        properties: {
          id,
          severity: sev ?? "green",
          selected: selectedObjectIds.has(id),
        },
      });
    }

    const diffFeatures: DraftOverlayFeatureCollection["features"] = diffSegments.map((seg, idx) => ({
      type: "Feature",
      geometry: { type: "LineString", coordinates: [seg.from, seg.to] },
      properties: { idx, kind: seg.kind },
    }));

    setGeoJsonData(this.map, SOURCE_DRAFT_LINKS, {
      type: "FeatureCollection",
      features: linkFeatures,
    });
    setGeoJsonData(this.map, SOURCE_DRAFT_ISSUES, {
      type: "FeatureCollection",
      features: issueFeatures,
    });
    setGeoJsonData(this.map, SOURCE_DIFF_VECTORS, {
      type: "FeatureCollection",
      features: diffFeatures,
    });
  }

  getActiveDraftKey(): string | null {
    return this.draftSessionKey;
  }

  clearData(): void {
    if (!this.map || !this.mounted) return;
    const empty: DraftOverlayFeatureCollection = { type: "FeatureCollection", features: [] };
    setGeoJsonData(this.map, SOURCE_DRAFT_LINKS, empty);
    setGeoJsonData(this.map, SOURCE_DRAFT_ISSUES, empty);
    setGeoJsonData(this.map, SOURCE_DIFF_VECTORS, empty);
  }

  private ensureLayers(): void {
    if (!this.map || this.mounted) return;
    const empty: DraftOverlayFeatureCollection = { type: "FeatureCollection", features: [] };
    if (!this.map.getSource(SOURCE_DRAFT_LINKS)) {
      this.map.addSource(SOURCE_DRAFT_LINKS, { type: "geojson", data: empty });
    }
    if (!this.map.getSource(SOURCE_DRAFT_ISSUES)) {
      this.map.addSource(SOURCE_DRAFT_ISSUES, { type: "geojson", data: empty });
    }
    if (!this.map.getSource(SOURCE_DIFF_VECTORS)) {
      this.map.addSource(SOURCE_DIFF_VECTORS, { type: "geojson", data: empty });
    }

    if (!this.map.getLayer("hydro-import-draft-links-line")) {
      this.map.addLayer({
        id: "hydro-import-draft-links-line",
        type: "line",
        source: SOURCE_DRAFT_LINKS,
        paint: {
          "line-width": ["case", ["get", "selected"], 5, 2.8],
          "line-color": [
            "match",
            ["get", "severity"],
            "red",
            "#d63638",
            "yellow",
            "#d97706",
            "#0f766e",
          ],
          "line-opacity": 0.9,
        },
      });
    }

    if (!this.map.getLayer("hydro-import-diff-vectors-line")) {
      this.map.addLayer({
        id: "hydro-import-diff-vectors-line",
        type: "line",
        source: SOURCE_DIFF_VECTORS,
        layout: {
          visibility: this.viewMode === "diff" ? "visible" : "none",
        },
        paint: {
          "line-width": 2.5,
          "line-color": "#2563eb",
          "line-dasharray": [2, 2],
        },
      });
    }

    if (!this.map.getLayer("hydro-import-draft-issues-circle")) {
      this.map.addLayer({
        id: "hydro-import-draft-issues-circle",
        type: "circle",
        source: SOURCE_DRAFT_ISSUES,
        paint: {
          "circle-radius": ["case", ["get", "selected"], 8, 5.5],
          "circle-color": [
            "match",
            ["get", "severity"],
            "red",
            "#d63638",
            "yellow",
            "#f59e0b",
            "#10b981",
          ],
          "circle-stroke-width": 2,
          "circle-stroke-color": "#ffffff",
        },
      });
    }

    this.mounted = true;
  }
}

function severityRank(sev: IssueSeverity): number {
  return sev === "red" ? 3 : sev === "yellow" ? 2 : 1;
}

function setGeoJsonData(
  map: maplibregl.Map,
  sourceId: string,
  data: DraftOverlayFeatureCollection
): void {
  const src = map.getSource(sourceId) as
    | (maplibregl.Source & { setData?: (d: DraftOverlayFeatureCollection) => void })
    | undefined;
  src?.setData?.(data);
}
