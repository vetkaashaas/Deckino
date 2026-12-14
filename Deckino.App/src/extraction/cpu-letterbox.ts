import { Platform } from 'react-native';
import type { CameraOrientation, Frame } from 'react-native-vision-camera';

import { letterboxGeometry, UNIFORM_CONTAIN_SCALE } from './letterbox';

// VisionCamera's 2-plane YUV is NV12 (Cb/U first, Cr/V second) on iOS and NV21 (V first, U second) on Android.
const TWO_PLANE_NV12 = Platform.OS === 'ios';

// Offset into the clamped float32 LUT: y + chromaDelta stays inside [-277, +534], so +384 stays inside [107, 918].
const CLAMP_F32_OFFSET = 384;

interface YuvLuts {
  yFull: Int32Array;
  rvFull: Int32Array;
  guFull: Int32Array;
  gvFull: Int32Array;
  buFull: Int32Array;
  yVid: Int32Array;
  rvVid: Int32Array;
  guVid: Int32Array;
  gvVid: Int32Array;
  buVid: Int32Array;
  clampF32: Float32Array;
}

function getYuvLuts(): YuvLuts {
  'worklet';
  const g = globalThis as typeof globalThis & { __deckinoYuvLuts?: YuvLuts };
  if (g.__deckinoYuvLuts !== undefined) {
    return g.__deckinoYuvLuts;
  }
  const yFull = new Int32Array(256);
  const rvFull = new Int32Array(256);
  const guFull = new Int32Array(256);
  const gvFull = new Int32Array(256);
  const buFull = new Int32Array(256);
  const yVid = new Int32Array(256);
  const rvVid = new Int32Array(256);
  const guVid = new Int32Array(256);
  const gvVid = new Int32Array(256);
  const buVid = new Int32Array(256);
  for (let i = 0; i < 256; i += 1) {
    const d = i - 128;
    yFull[i] = i;
    rvFull[i] = Math.round(1.402 * d);
    guFull[i] = Math.round(-0.344 * d);
    gvFull[i] = Math.round(-0.714 * d);
    buFull[i] = Math.round(1.772 * d);
    yVid[i] = Math.round(1.164 * (i - 16));
    rvVid[i] = Math.round(1.596 * d);
    guVid[i] = Math.round(-0.392 * d);
    gvVid[i] = Math.round(-0.813 * d);
    buVid[i] = Math.round(2.017 * d);
  }
  const clampF32 = new Float32Array(1024);
  for (let i = 0; i < 1024; i += 1) {
    const v = i - CLAMP_F32_OFFSET;
    clampF32[i] = v <= 0 ? 0 : v >= 255 ? 1 : v / 255;
  }
  const luts: YuvLuts = {
    yFull,
    rvFull,
    guFull,
    gvFull,
    buFull,
    yVid,
    rvVid,
    guVid,
    gvVid,
    buVid,
    clampF32,
  };
  g.__deckinoYuvLuts = luts;
  return luts;
}

function orientationDegrees(orientation: CameraOrientation): number {
  'worklet';
  switch (orientation) {
    case 'right':
      return 90;
    case 'down':
      return 180;
    case 'left':
      return 270;
    default:
      return 0;
  }
}

function orientedSize(
  width: number,
  height: number,
  orientation: CameraOrientation,
): { width: number; height: number } {
  'worklet';
  const sideways = orientation === 'left' || orientation === 'right';
  return sideways
    ? { width: height, height: width }
    : { width, height };
}

function letterboxYuvToPlanarRgb(
  frame: Frame,
  inputSize: number,
): Float32Array {
  'worklet';
  const planes = frame.getPlanes();
  const yPlane = planes[0];
  const yData = new Uint8Array(yPlane.getPixelBuffer());
  const yStride = yPlane.bytesPerRow > 0 ? yPlane.bytesPerRow : frame.width;
  const isFullRange = frame.pixelFormat.indexOf('full') >= 0;

  let uData: Uint8Array;
  let vData: Uint8Array;
  let uStride: number;
  let vStride: number;
  let chromaPixelStride = 1;
  if (planes.length >= 3) {
    const uPlane = planes[1];
    const vPlane = planes[2];
    uData = new Uint8Array(uPlane.getPixelBuffer());
    vData = new Uint8Array(vPlane.getPixelBuffer());
    uStride = uPlane.bytesPerRow > 0 ? uPlane.bytesPerRow : uPlane.width;
    vStride = vPlane.bytesPerRow > 0 ? vPlane.bytesPerRow : vPlane.width;
    const chromaWidth = Math.max(1, uPlane.width);
    chromaPixelStride = Math.max(1, (uStride / chromaWidth) | 0);
  } else if (planes.length === 2) {
    const uvPlane = planes[1];
    const uvData = new Uint8Array(uvPlane.getPixelBuffer());
    uData = uvData;
    vData = uvData;
    uStride = uvPlane.bytesPerRow > 0 ? uvPlane.bytesPerRow : frame.width;
    vStride = uStride;
    chromaPixelStride = 2;
  } else {
    throw new Error('Unsupported planar YUV layout.');
  }

  const width = frame.width;
  const height = frame.height;
  const upright = orientedSize(width, height, frame.orientation);
  const geometry = letterboxGeometry(
    upright.width,
    upright.height,
    inputSize,
    UNIFORM_CONTAIN_SCALE,
  );
  const inverseRotation =
    (360 - orientationDegrees(frame.orientation)) % 360;
  const plane = inputSize * inputSize;
  const plane2 = plane * 2;
  const pixels = new Float32Array(plane * 3);
  const twoPlane = planes.length === 2;
  const left = geometry.left;
  const top = geometry.top;
  const resizedWidth = geometry.resizedWidth;
  const resizedHeight = geometry.resizedHeight;
  const mirrored = frame.isMirrored;

  const luts = getYuvLuts();
  const yTab = isFullRange ? luts.yFull : luts.yVid;
  const rvTab = isFullRange ? luts.rvFull : luts.rvVid;
  const guTab = isFullRange ? luts.guFull : luts.guVid;
  const gvTab = isFullRange ? luts.gvFull : luts.gvVid;
  const buTab = isFullRange ? luts.buFull : luts.buVid;
  const clampF32 = luts.clampF32;

  if (inverseRotation === 0 && !mirrored) {
    // Fast upright path: precompute X pixel & chroma offsets once per frame, hoist plane layout.
    const pxMap = new Int32Array(resizedWidth);
    const cxOffMap = new Int32Array(resizedWidth);
    const xScale = width / resizedWidth;
    const yScale = height / resizedHeight;
    const maxX = width - 1;
    const maxY = height - 1;
    const cStride = twoPlane ? 2 : chromaPixelStride;
    for (let dx = 0; dx < resizedWidth; dx += 1) {
      let px = ((dx + 0.5) * xScale) | 0;
      if (px > maxX) px = maxX;
      pxMap[dx] = px;
      cxOffMap[dx] = (px >> 1) * cStride;
    }

    if (twoPlane) {
      const uOff = TWO_PLANE_NV12 ? 0 : 1;
      const vOff = TWO_PLANE_NV12 ? 1 : 0;
      for (let dy = 0; dy < resizedHeight; dy += 1) {
        let py = ((dy + 0.5) * yScale) | 0;
        if (py > maxY) py = maxY;
        const yRow = py * yStride;
        const uvRow = (py >> 1) * uStride;
        let outIdx = (top + dy) * inputSize + left;
        for (let dx = 0; dx < resizedWidth; dx += 1) {
          const yv = yTab[yData[yRow + pxMap[dx]]] + CLAMP_F32_OFFSET;
          const uvIdx = uvRow + cxOffMap[dx];
          const uVal = uData[uvIdx + uOff];
          const vVal = uData[uvIdx + vOff];
          pixels[outIdx] = clampF32[yv + rvTab[vVal]];
          pixels[outIdx + plane] = clampF32[yv + guTab[uVal] + gvTab[vVal]];
          pixels[outIdx + plane2] = clampF32[yv + buTab[uVal]];
          outIdx += 1;
        }
      }
    } else {
      for (let dy = 0; dy < resizedHeight; dy += 1) {
        let py = ((dy + 0.5) * yScale) | 0;
        if (py > maxY) py = maxY;
        const yRow = py * yStride;
        const cy = py >> 1;
        const uRow = cy * uStride;
        const vRow = cy * vStride;
        let outIdx = (top + dy) * inputSize + left;
        for (let dx = 0; dx < resizedWidth; dx += 1) {
          const yv = yTab[yData[yRow + pxMap[dx]]] + CLAMP_F32_OFFSET;
          const cOff = cxOffMap[dx];
          const uVal = uData[uRow + cOff];
          const vVal = vData[vRow + cOff];
          pixels[outIdx] = clampF32[yv + rvTab[vVal]];
          pixels[outIdx + plane] = clampF32[yv + guTab[uVal] + gvTab[vVal]];
          pixels[outIdx + plane2] = clampF32[yv + buTab[uVal]];
          outIdx += 1;
        }
      }
    }
    return pixels;
  }

  const uOff = TWO_PLANE_NV12 ? 0 : 1;
  const vOff = TWO_PLANE_NV12 ? 1 : 0;
  for (let y = top; y < top + resizedHeight; y += 1) {
    for (let x = left; x < left + resizedWidth; x += 1) {
      let u = (x + 0.5 - left) / resizedWidth;
      let v = (y + 0.5 - top) / resizedHeight;
      if (inverseRotation === 90) {
        const nextU = 1 - v;
        v = u;
        u = nextU;
      } else if (inverseRotation === 180) {
        u = 1 - u;
        v = 1 - v;
      } else if (inverseRotation === 270) {
        const nextU = v;
        v = 1 - u;
        u = nextU;
      }
      if (mirrored) {
        u = 1 - u;
      }
      const px = Math.min(width - 1, Math.max(0, (u * width) | 0));
      const py = Math.min(height - 1, Math.max(0, (v * height) | 0));
      const yv = yTab[yData[py * yStride + px]] + CLAMP_F32_OFFSET;
      const cx = px >> 1;
      const cy = py >> 1;
      let uValue: number;
      let vValue: number;
      if (twoPlane) {
        const uvIndex = cy * uStride + cx * 2;
        uValue = uData[uvIndex + uOff];
        vValue = uData[uvIndex + vOff];
      } else {
        uValue = uData[cy * uStride + cx * chromaPixelStride];
        vValue = vData[cy * vStride + cx * chromaPixelStride];
      }
      const index = y * inputSize + x;
      pixels[index] = clampF32[yv + rvTab[vValue]];
      pixels[plane + index] = clampF32[yv + guTab[uValue] + gvTab[vValue]];
      pixels[plane2 + index] = clampF32[yv + buTab[uValue]];
    }
  }
  return pixels;
}

export function letterboxPackedRgbToPlanarRgb(
  bytes: Uint8Array,
  width: number,
  height: number,
  bytesPerRow: number,
  pixelFormat: string,
  orientation: CameraOrientation,
  isMirrored: boolean,
  inputSize: number,
): Float32Array {
  'worklet';
  let red = 0;
  let green = 1;
  let blue = 2;
  let bytesPerPixel = 4;
  if (pixelFormat === 'rgb-bgra-8-bit') {
    red = 2;
    green = 1;
    blue = 0;
  } else if (pixelFormat === 'rgb-rgb-8-bit') {
    bytesPerPixel = 3;
  }
  const stride = bytesPerRow > 0 ? bytesPerRow : width * bytesPerPixel;
  const upright = orientedSize(width, height, orientation);
  const geometry = letterboxGeometry(
    upright.width,
    upright.height,
    inputSize,
    UNIFORM_CONTAIN_SCALE,
  );
  const inverseRotation = (360 - orientationDegrees(orientation)) % 360;
  const plane = inputSize * inputSize;
  const pixels = new Float32Array(plane * 3);
  const left = geometry.left;
  const top = geometry.top;
  const resizedWidth = geometry.resizedWidth;
  const resizedHeight = geometry.resizedHeight;

  for (let y = top; y < top + resizedHeight; y += 1) {
    for (let x = left; x < left + resizedWidth; x += 1) {
      let u = (x + 0.5 - left) / resizedWidth;
      let v = (y + 0.5 - top) / resizedHeight;
      if (inverseRotation === 90) {
        const nextU = 1 - v;
        v = u;
        u = nextU;
      } else if (inverseRotation === 180) {
        u = 1 - u;
        v = 1 - v;
      } else if (inverseRotation === 270) {
        const nextU = v;
        v = 1 - u;
        u = nextU;
      }
      if (isMirrored) {
        u = 1 - u;
      }
      const px = Math.min(width - 1, Math.max(0, (u * width) | 0));
      const py = Math.min(height - 1, Math.max(0, (v * height) | 0));
      const offset = py * stride + px * bytesPerPixel;
      const index = y * inputSize + x;
      pixels[index] = bytes[offset + red] / 255;
      pixels[plane + index] = bytes[offset + green] / 255;
      pixels[plane * 2 + index] = bytes[offset + blue] / 255;
    }
  }
  return pixels;
}

export function letterboxFrameToPlanarRgb(
  frame: Frame,
  inputSize: number,
): { pixels: Float32Array; width: number; height: number } {
  'worklet';
  const upright = orientedSize(frame.width, frame.height, frame.orientation);
  if (frame.isPlanar && frame.getPlanes().length >= 2) {
    return {
      pixels: letterboxYuvToPlanarRgb(frame, inputSize),
      width: upright.width,
      height: upright.height,
    };
  }
  if (!frame.hasPixelBuffer) {
    throw new Error('Frame has no CPU-accessible pixel buffer.');
  }
  return {
    pixels: letterboxPackedRgbToPlanarRgb(
      new Uint8Array(frame.getPixelBuffer()),
      frame.width,
      frame.height,
      frame.bytesPerRow,
      frame.pixelFormat,
      frame.orientation,
      frame.isMirrored,
      inputSize,
    ),
    width: upright.width,
    height: upright.height,
  };
}

/**
 * Raw frame planes copied out of a VisionCamera Frame inside the worklet so the
 * heavy 480x640 YUV->RGB conversion can be deferred to JS and skipped whenever
 * no card is accepted or recognition is saturated.
 */
export interface RawFrameSnapshot {
  width: number;
  height: number;
  orientation: CameraOrientation;
  isMirrored: boolean;
  pixelFormat: string;
  isPlanar: boolean;
  bytesPerRow: number;
  planes: {
    data: Uint8Array;
    bytesPerRow: number;
    width: number;
  }[];
}

export function captureFrameSnapshot(frame: Frame): RawFrameSnapshot {
  'worklet';
  if (frame.isPlanar) {
    const framePlanes = frame.getPlanes();
    if (framePlanes.length >= 2) {
      const planes = framePlanes.map((plane) => ({
        data: new Uint8Array(plane.getPixelBuffer().slice(0)),
        bytesPerRow: plane.bytesPerRow,
        width: plane.width,
      }));
      return {
        width: frame.width,
        height: frame.height,
        orientation: frame.orientation,
        isMirrored: frame.isMirrored,
        pixelFormat: frame.pixelFormat,
        isPlanar: true,
        bytesPerRow: frame.bytesPerRow,
        planes,
      };
    }
  }
  if (!frame.hasPixelBuffer) {
    throw new Error('Frame has no CPU-accessible pixel buffer.');
  }
  return {
    width: frame.width,
    height: frame.height,
    orientation: frame.orientation,
    isMirrored: frame.isMirrored,
    pixelFormat: frame.pixelFormat,
    isPlanar: false,
    bytesPerRow: frame.bytesPerRow,
    planes: [
      {
        data: new Uint8Array(frame.getPixelBuffer().slice(0)),
        bytesPerRow: frame.bytesPerRow,
        width: frame.width,
      },
    ],
  };
}

/**
 * Stretch a captured frame snapshot, rotated upright, into a planar uint8 RGB
 * image of the given size. Runs on JS only after extraction accepts a card.
 */
export function stretchSnapshotToPlanarRgbU8(
  snapshot: RawFrameSnapshot,
  outputWidth: number,
  outputHeight: number,
): Uint8Array {
  'worklet';
  const width = snapshot.width;
  const height = snapshot.height;
  const inverseRotation = (360 - orientationDegrees(snapshot.orientation)) % 360;
  const mirrored = snapshot.isMirrored;
  const plane = outputWidth * outputHeight;
  const plane2 = plane * 2;
  // Uint8ClampedArray clamps [0, 255] in native code without JS branches; return a zero-copy Uint8Array view.
  const out = new Uint8ClampedArray(plane * 3);
  const pixels = new Uint8Array(out.buffer);
  const yuv = snapshot.isPlanar && snapshot.planes.length >= 2;
  const planes = snapshot.planes;

  if (yuv) {
    const yData = planes[0].data;
    const yStride = planes[0].bytesPerRow > 0 ? planes[0].bytesPerRow : width;
    const uvData = planes[1].data;
    const twoPlane = planes.length === 2;
    const vData = twoPlane ? uvData : planes[2].data;
    const uvStride = planes[1].bytesPerRow > 0 ? planes[1].bytesPerRow : width;
    const vStride =
      !twoPlane && planes[2].bytesPerRow > 0 ? planes[2].bytesPerRow : uvStride;
    const chromaPixelStride = twoPlane
      ? 2
      : Math.max(1, (uvStride / Math.max(1, planes[1].width)) | 0);
    const isFullRange = snapshot.pixelFormat.indexOf('full') >= 0;
    const luts = getYuvLuts();
    const yTab = isFullRange ? luts.yFull : luts.yVid;
    const rvTab = isFullRange ? luts.rvFull : luts.rvVid;
    const guTab = isFullRange ? luts.guFull : luts.guVid;
    const gvTab = isFullRange ? luts.gvFull : luts.gvVid;
    const buTab = isFullRange ? luts.buFull : luts.buVid;
    const uOff = TWO_PLANE_NV12 ? 0 : 1;
    const vOff = TWO_PLANE_NV12 ? 1 : 0;

    // 1:1 upright fast path (e.g. 480x640 VGA -> 480x640 recognition frame): process 2x2 blocks sharing 1 chroma sample.
    if (
      inverseRotation === 0 &&
      !mirrored &&
      width === outputWidth &&
      height === outputHeight &&
      (width & 1) === 0 &&
      (height & 1) === 0
    ) {
      const halfW = width >> 1;
      const halfH = height >> 1;
      if (twoPlane) {
        for (let cy = 0; cy < halfH; cy += 1) {
          const yRow0 = (cy << 1) * yStride;
          const yRow1 = yRow0 + yStride;
          const uvRow = cy * uvStride;
          let o0 = (cy << 1) * outputWidth;
          let o1 = o0 + outputWidth;
          for (let cx = 0; cx < halfW; cx += 1) {
            const uvIdx = uvRow + (cx << 1);
            const uVal = uvData[uvIdx + uOff];
            const vVal = uvData[uvIdx + vOff];
            const rd = rvTab[vVal];
            const gd = guTab[uVal] + gvTab[vVal];
            const bd = buTab[uVal];
            const x2 = cx << 1;

            const y00 = yTab[yData[yRow0 + x2]];
            out[o0] = y00 + rd;
            out[o0 + plane] = y00 + gd;
            out[o0 + plane2] = y00 + bd;

            const y01 = yTab[yData[yRow0 + x2 + 1]];
            out[o0 + 1] = y01 + rd;
            out[o0 + 1 + plane] = y01 + gd;
            out[o0 + 1 + plane2] = y01 + bd;

            const y10 = yTab[yData[yRow1 + x2]];
            out[o1] = y10 + rd;
            out[o1 + plane] = y10 + gd;
            out[o1 + plane2] = y10 + bd;

            const y11 = yTab[yData[yRow1 + x2 + 1]];
            out[o1 + 1] = y11 + rd;
            out[o1 + 1 + plane] = y11 + gd;
            out[o1 + 1 + plane2] = y11 + bd;

            o0 += 2;
            o1 += 2;
          }
        }
      } else {
        for (let cy = 0; cy < halfH; cy += 1) {
          const yRow0 = (cy << 1) * yStride;
          const yRow1 = yRow0 + yStride;
          let uIdx = cy * uvStride;
          let vIdx = cy * vStride;
          let o0 = (cy << 1) * outputWidth;
          let o1 = o0 + outputWidth;
          let x2 = 0;
          for (let cx = 0; cx < halfW; cx += 1) {
            const uVal = uvData[uIdx];
            const vVal = vData[vIdx];
            const rd = rvTab[vVal];
            const gd = guTab[uVal] + gvTab[vVal];
            const bd = buTab[uVal];

            const y00 = yTab[yData[yRow0 + x2]];
            out[o0] = y00 + rd;
            out[o0 + plane] = y00 + gd;
            out[o0 + plane2] = y00 + bd;

            const y01 = yTab[yData[yRow0 + x2 + 1]];
            out[o0 + 1] = y01 + rd;
            out[o0 + 1 + plane] = y01 + gd;
            out[o0 + 1 + plane2] = y01 + bd;

            const y10 = yTab[yData[yRow1 + x2]];
            out[o1] = y10 + rd;
            out[o1 + plane] = y10 + gd;
            out[o1 + plane2] = y10 + bd;

            const y11 = yTab[yData[yRow1 + x2 + 1]];
            out[o1 + 1] = y11 + rd;
            out[o1 + 1 + plane] = y11 + gd;
            out[o1 + 1 + plane2] = y11 + bd;

            uIdx += chromaPixelStride;
            vIdx += chromaPixelStride;
            x2 += 2;
            o0 += 2;
            o1 += 2;
          }
        }
      }
      return pixels;
    }

    // Scaled upright fast path: precompute X maps once per frame.
    if (inverseRotation === 0 && !mirrored) {
      const pxMap = new Int32Array(outputWidth);
      const cxOffMap = new Int32Array(outputWidth);
      const xScale = width / outputWidth;
      const yScale = height / outputHeight;
      const maxX = width - 1;
      const maxY = height - 1;
      for (let x = 0; x < outputWidth; x += 1) {
        let px = ((x + 0.5) * xScale) | 0;
        if (px > maxX) px = maxX;
        pxMap[x] = px;
        cxOffMap[x] = (px >> 1) * chromaPixelStride;
      }
      let outIdx = 0;
      for (let y = 0; y < outputHeight; y += 1) {
        let py = ((y + 0.5) * yScale) | 0;
        if (py > maxY) py = maxY;
        const yRow = py * yStride;
        const cy = py >> 1;
        const uRow = cy * uvStride;
        const vRow = cy * vStride;
        if (twoPlane) {
          for (let x = 0; x < outputWidth; x += 1) {
            const yv = yTab[yData[yRow + pxMap[x]]];
            const uvIdx = uRow + cxOffMap[x];
            const uVal = uvData[uvIdx + uOff];
            const vVal = uvData[uvIdx + vOff];
            out[outIdx] = yv + rvTab[vVal];
            out[outIdx + plane] = yv + guTab[uVal] + gvTab[vVal];
            out[outIdx + plane2] = yv + buTab[uVal];
            outIdx += 1;
          }
        } else {
          for (let x = 0; x < outputWidth; x += 1) {
            const yv = yTab[yData[yRow + pxMap[x]]];
            const cOff = cxOffMap[x];
            const uVal = uvData[uRow + cOff];
            const vVal = vData[vRow + cOff];
            out[outIdx] = yv + rvTab[vVal];
            out[outIdx + plane] = yv + guTab[uVal] + gvTab[vVal];
            out[outIdx + plane2] = yv + buTab[uVal];
            outIdx += 1;
          }
        }
      }
      return pixels;
    }

    // Generic rotated / mirrored YUV path.
    for (let y = 0; y < outputHeight; y += 1) {
      for (let x = 0; x < outputWidth; x += 1) {
        let u = (x + 0.5) / outputWidth;
        let v = (y + 0.5) / outputHeight;
        if (inverseRotation === 90) {
          const nextU = 1 - v;
          v = u;
          u = nextU;
        } else if (inverseRotation === 180) {
          u = 1 - u;
          v = 1 - v;
        } else if (inverseRotation === 270) {
          const nextU = v;
          v = 1 - u;
          u = nextU;
        }
        if (mirrored) {
          u = 1 - u;
        }
        const px = Math.min(width - 1, Math.max(0, (u * width) | 0));
        const py = Math.min(height - 1, Math.max(0, (v * height) | 0));
        const yv = yTab[yData[py * yStride + px]];
        const cx = px >> 1;
        const cy = py >> 1;
        let uValue: number;
        let vValue: number;
        if (twoPlane) {
          const uvIndex = cy * uvStride + cx * 2;
          uValue = uvData[uvIndex + uOff];
          vValue = uvData[uvIndex + vOff];
        } else {
          uValue = uvData[cy * uvStride + cx * chromaPixelStride];
          vValue = vData[cy * vStride + cx * chromaPixelStride];
        }
        const index = y * outputWidth + x;
        out[index] = yv + rvTab[vValue];
        out[plane + index] = yv + guTab[uValue] + gvTab[vValue];
        out[plane2 + index] = yv + buTab[uValue];
      }
    }
    return pixels;
  }

  const packed = planes[0]?.data;
  if (packed === undefined) {
    throw new Error('Frame has no CPU-accessible pixel buffer.');
  }
  const bgra = snapshot.pixelFormat === 'rgb-bgra-8-bit';
  const bytesPerPixel = snapshot.pixelFormat === 'rgb-rgb-8-bit' ? 3 : 4;
  const packedStride =
    snapshot.bytesPerRow > 0 ? snapshot.bytesPerRow : width * bytesPerPixel;
  const rOff = bgra ? 2 : 0;
  const bOff = bgra ? 0 : 2;
  for (let y = 0; y < outputHeight; y += 1) {
    for (let x = 0; x < outputWidth; x += 1) {
      let u = (x + 0.5) / outputWidth;
      let v = (y + 0.5) / outputHeight;
      if (inverseRotation === 90) {
        const nextU = 1 - v;
        v = u;
        u = nextU;
      } else if (inverseRotation === 180) {
        u = 1 - u;
        v = 1 - v;
      } else if (inverseRotation === 270) {
        const nextU = v;
        v = 1 - u;
        u = nextU;
      }
      if (mirrored) {
        u = 1 - u;
      }
      const px = Math.min(width - 1, Math.max(0, (u * width) | 0));
      const py = Math.min(height - 1, Math.max(0, (v * height) | 0));
      const offset = py * packedStride + px * bytesPerPixel;
      const index = y * outputWidth + x;
      pixels[index] = packed[offset + rOff];
      pixels[plane + index] = packed[offset + 1];
      pixels[plane2 + index] = packed[offset + bOff];
    }
  }
  return pixels;
}

/**
 * Stretch the frame, rotated upright, into a planar uint8 RGB image of the given
 * size. The CPU fallback for the recognition frame the GPU resizer normally makes;
 * nearest-neighbour, like the letterbox above.
 */
export function stretchFrameToPlanarRgbU8(
  frame: Frame,
  outputWidth: number,
  outputHeight: number,
): Uint8Array {
  'worklet';
  return stretchSnapshotToPlanarRgbU8(captureFrameSnapshot(frame), outputWidth, outputHeight);
}

export function orientedFrameSize(
  width: number,
  height: number,
  orientation: CameraOrientation,
): { width: number; height: number } {
  'worklet';
  return orientedSize(width, height, orientation);
}

/** Map a point in the upright (EXIF-style) image into the raw frame buffer. */
export function uprightToBufferUv(
  nx: number,
  ny: number,
  orientation: CameraOrientation,
  isMirrored: boolean,
): { u: number; v: number } {
  'worklet';
  let u = nx;
  let v = ny;
  const inverseRotation = (360 - orientationDegrees(orientation)) % 360;
  if (inverseRotation === 90) {
    const nextU = 1 - v;
    v = u;
    u = nextU;
  } else if (inverseRotation === 180) {
    u = 1 - u;
    v = 1 - v;
  } else if (inverseRotation === 270) {
    const nextU = v;
    v = 1 - u;
    u = nextU;
  }
  if (isMirrored) {
    u = 1 - u;
  }
  return { u, v };
}
