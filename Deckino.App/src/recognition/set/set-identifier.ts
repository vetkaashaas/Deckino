import { Tensor, type InferenceSession } from 'onnxruntime-react-native';

import { send } from '@/api/client';
import { createExtractorSession } from '@/extraction/session';
import type { NormalizedPoint } from '@/extraction/types';
import { homographyCoefficients, type RgbImage } from '@/recognition/artwork/recognition-crop';

// Matches set_identifier.py: printing.onnx takes [1, 3, 448, 320] float32 RGB in [0, 1] and outputs an L2-normalized
// 128-d embedding. Each model calibrates its softmax scale on held-out photos. Legacy versions used 30.
const CARD_WIDTH = 320;
const CARD_HEIGHT = 448;
const LEGACY_CONFIDENCE_SCALE = 30.0;
const MIN_CONFIDENCE = 0.9;

export interface SetMatch {
  printingId: string;
  confidence: number;
  score: number;
  inferMs: number;
}

export interface SetIdentifier {
  readonly modelVersion: string;
  readonly delegate: string;
  /** Ranks candidate printings for a locked card; returns null when unsure or missing references. */
  identify(image: RgbImage, corners: readonly NormalizedPoint[], printingIds: readonly string[]): Promise<SetMatch | null>;
}

/** Load a downloaded printing.onnx session. */
export async function loadSetIdentifier(modelVersion: string, modelUri: string): Promise<SetIdentifier> {
  // Runs once per locked card (not per frame), so 2 CPU threads balance latency and futex overhead cleanly.
  const { session, delegate } = await createExtractorSession(modelUri, 2);
  return {
    modelVersion,
    delegate,
    async identify(image, corners, printingIds) {
      if (corners.length !== 4 || printingIds.length < 2 || printingIds.length > 256) return null;
      const started = Date.now();
      const card = rectifyCard(image, corners);
      const [embedding, response] = await Promise.all([
        runEmbedding(session, card),
        send('POST', '/api/models/set/embeddings', {
          body: { version: modelVersion, printingIds: [...printingIds] },
        }),
      ]);
      const inferMs = Date.now() - started;
      const match = rankCandidates(embedding, response.dimension, response.embeddings, printingIds, response.confidenceScale);
      return match ? { ...match, inferMs } : null;
    },
  };
}

async function runEmbedding(session: InferenceSession, card: Float32Array): Promise<Float32Array> {
  const results = await session.run({
    card: new Tensor('float32', card, [1, 3, CARD_HEIGHT, CARD_WIDTH]),
  });
  const value = results.embedding?.data;
  return value instanceof Float32Array ? value : Float32Array.from(value as Iterable<number>);
}

/**
 * Perspective-warps the card quadrilateral into a 320x448 planar RGB float32 tensor in [0, 1], matching
 * `set_identifier.py`'s `_warp` + `TF.to_tensor` (bilinear sampling, black outside bounds).
 */
export function rectifyCard(image: RgbImage, corners: readonly NormalizedPoint[], outWidth = CARD_WIDTH, outHeight = CARD_HEIGHT): Float32Array {
  const { data, width, height } = image;
  const [a, b, c, d, e, f, g, h] = homographyCoefficients(
    [
      [0, 0],
      [outWidth - 1, 0],
      [outWidth - 1, outHeight - 1],
      [0, outHeight - 1],
    ],
    corners.map((point) => [point.x * (width - 1), point.y * (height - 1)] as const),
  );
  const srcPlane = width * height;
  const dstPlane = outWidth * outHeight;
  const out = new Float32Array(dstPlane * 3);
  const maxU = width - 1;
  const maxV = height - 1;
  const inv255 = 1 / 255;

  for (let y = 0; y < outHeight; y += 1) {
    const rowOffset = y * outWidth;
    const byc = b * y + c;
    const eyf = e * y + f;
    const hy1 = h * y + 1;
    for (let x = 0; x < outWidth; x += 1) {
      const denom = g * x + hy1;
      const u = (a * x + byc) / denom;
      const v = (d * x + eyf) / denom;
      if (u < 0 || u > maxU || v < 0 || v > maxV) continue;

      const x0 = Math.floor(u);
      const y0 = Math.floor(v);
      const x1 = x0 < maxU ? x0 + 1 : maxU;
      const y1 = y0 < maxV ? y0 + 1 : maxV;
      const fx = u - x0;
      const fy = v - y0;
      const w00 = (1 - fx) * (1 - fy);
      const w10 = fx * (1 - fy);
      const w01 = (1 - fx) * fy;
      const w11 = fx * fy;

      const i00 = y0 * width + x0;
      const i10 = y0 * width + x1;
      const i01 = y1 * width + x0;
      const i11 = y1 * width + x1;
      const dst = rowOffset + x;

      out[dst] =
        (data[i00] * w00 + data[i10] * w10 + data[i01] * w01 + data[i11] * w11) * inv255;
      out[dstPlane + dst] =
        (data[srcPlane + i00] * w00 +
          data[srcPlane + i10] * w10 +
          data[srcPlane + i01] * w01 +
          data[srcPlane + i11] * w11) *
        inv255;
      out[2 * dstPlane + dst] =
        (data[2 * srcPlane + i00] * w00 +
          data[2 * srcPlane + i10] * w10 +
          data[2 * srcPlane + i01] * w01 +
          data[2 * srcPlane + i11] * w11) *
        inv255;
    }
  }
  return out;
}

function rankCandidates(
  query: Float32Array,
  dimension: number,
  references: readonly { printingId: string; faceIndex: number; vector: string }[],
  printingIds: readonly string[],
  confidenceScale = LEGACY_CONFIDENCE_SCALE,
): { printingId: string; confidence: number; score: number } | null {
  if (dimension <= 0 || query.length !== dimension) return null;
  if (!Number.isFinite(confidenceScale) || confidenceScale <= 0 || confidenceScale > 30) return null;
  const bestByPrinting = new Map<string, number>();
  for (const ref of references) {
    const id = ref.printingId.toLowerCase();
    const score = dotFloat16Base64(query, ref.vector, dimension);
    if (score === null) continue;
    const prev = bestByPrinting.get(id);
    if (prev === undefined || score > prev) bestByPrinting.set(id, score);
  }
  // Every candidate printing must have a reference: a ranking missing some printings would be falsely sure of the rest.
  const scored: { printingId: string; score: number }[] = [];
  for (const rawId of printingIds) {
    const score = bestByPrinting.get(rawId.toLowerCase());
    if (score === undefined) return null;
    scored.push({ printingId: rawId, score });
  }
  if (scored.length < 2) return null;

  scored.sort((a, b) => b.score - a.score);
  const top = scored[0];
  let expSum = 0;
  for (const item of scored) {
    expSum += Math.exp((item.score - top.score) * confidenceScale);
  }
  const confidence = 1 / expSum;
  if (!Number.isFinite(confidence) || confidence < MIN_CONFIDENCE) return null;
  return { printingId: top.printingId, confidence, score: top.score };
}

const B64_LOOKUP = (() => {
  const table = new Int16Array(128).fill(-1);
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  for (let i = 0; i < chars.length; i += 1) table[chars.charCodeAt(i)] = i;
  return table;
})();

function decodeBase64(input: string): Uint8Array | null {
  const len = input.length;
  if (len === 0 || len % 4 !== 0) return null;
  let pad = 0;
  if (input.charCodeAt(len - 1) === 61) pad += 1;
  if (input.charCodeAt(len - 2) === 61) pad += 1;
  const out = new Uint8Array((len / 4) * 3 - pad);
  let pos = 0;
  for (let i = 0; i < len; i += 4) {
    const a = B64_LOOKUP[input.charCodeAt(i)];
    const b = B64_LOOKUP[input.charCodeAt(i + 1)];
    const c = input.charCodeAt(i + 2) === 61 ? 0 : B64_LOOKUP[input.charCodeAt(i + 2)];
    const d = input.charCodeAt(i + 3) === 61 ? 0 : B64_LOOKUP[input.charCodeAt(i + 3)];
    if (a < 0 || b < 0 || c < 0 || d < 0) return null;
    const triple = (a << 18) | (b << 12) | (c << 6) | d;
    out[pos++] = (triple >> 16) & 0xff;
    if (pos < out.length) out[pos++] = (triple >> 8) & 0xff;
    if (pos < out.length) out[pos++] = triple & 0xff;
  }
  return out;
}

function float16ToFloat32(bits: number): number {
  const sign = (bits & 0x8000) !== 0 ? -1 : 1;
  const exponent = (bits >> 10) & 0x1f;
  const fraction = bits & 0x3ff;
  if (exponent === 0) return sign * 2 ** -14 * (fraction / 1024);
  if (exponent === 0x1f) return fraction === 0 ? sign * Infinity : NaN;
  return sign * 2 ** (exponent - 15) * (1 + fraction / 1024);
}

function dotFloat16Base64(query: Float32Array, vectorBase64: string, dimension: number): number | null {
  const bytes = decodeBase64(vectorBase64);
  if (bytes === null || bytes.length !== dimension * 2) return null;
  let sum = 0;
  for (let i = 0; i < dimension; i += 1) {
    const bits = bytes[i * 2] | (bytes[i * 2 + 1] << 8);
    sum += query[i] * float16ToFloat32(bits);
  }
  return Number.isFinite(sum) ? sum : null;
}
