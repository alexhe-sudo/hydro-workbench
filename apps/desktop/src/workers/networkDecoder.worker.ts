import { decodeGeometryBinaryV1 } from "../rendering/geometryBuffers";
import { decodeSliceBinaryV1 } from "../rendering/resultBuffers";

type DecodeRequest =
  | { type: "geometry"; requestId: number; generation: number; buffer: ArrayBuffer }
  | { type: "slice"; generation: number; requestKey: string; buffer: ArrayBuffer };

self.onmessage = (ev: MessageEvent<DecodeRequest>) => {
  const msg = ev.data;
  const t0 = performance.now();
  try {
    if (msg.type === "geometry") {
      const payload = decodeGeometryBinaryV1(msg.buffer);
      const decodeMs = performance.now() - t0;
      const transferables: Transferable[] = [
        payload.nodeRawXY.buffer,
        payload.nodeMapXY.buffer,
        payload.nodeMercatorLocalXY.buffer,
        payload.nodeKind.buffer,
        payload.nodeValidity.buffer,
        payload.nodeElevation.buffer,
        payload.linkFrom.buffer,
        payload.linkTo.buffer,
        payload.linkKind.buffer,
        payload.linkDiameterMm.buffer,
        payload.linkLengthM.buffer,
        payload.linkFlags.buffer,
        payload.nodeIdOffsets.buffer,
        payload.nodeIdUtf8.buffer,
        payload.linkIdOffsets.buffer,
        payload.linkIdUtf8.buffer,
      ];
      if (payload.linkVertexOffsets) {
        transferables.push(payload.linkVertexOffsets.buffer);
      }
      if (payload.linkVertexMapXY) {
        transferables.push(payload.linkVertexMapXY.buffer);
      }
      if (payload.linkVertexMercatorLocalXY) {
        transferables.push(payload.linkVertexMercatorLocalXY.buffer);
      }
      (self as unknown as Worker).postMessage(
        {
          type: "geometry_ok",
          requestId: msg.requestId,
          generation: msg.generation,
          decodeMs,
          payload,
        },
        transferables
      );
      return;
    }

    if (msg.type === "slice") {
      const payload = decodeSliceBinaryV1(msg.buffer);
      const decodeMs = performance.now() - t0;
      const transferables: Transferable[] = [
        payload.timeSeconds.buffer,
        payload.validityBitmap.buffer,
        payload.values.buffer,
      ];
      (self as unknown as Worker).postMessage(
        {
          type: "slice_ok",
          generation: msg.generation,
          requestKey: msg.requestKey,
          decodeMs,
          payload,
        },
        transferables
      );
    }
  } catch (err) {
    (self as unknown as Worker).postMessage({
      type: "error",
      requestId: msg.type === "geometry" ? msg.requestId : undefined,
      generation: msg.generation,
      requestKey: msg.type === "slice" ? msg.requestKey : undefined,
      message: err instanceof Error ? err.message : String(err),
    });
  }
};
