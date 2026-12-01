import { useEffect, useState } from "react";
import { apiBase } from "../../api";
import type { WindowPlot } from "../shared/types";
import { detectWaveheadBSpline } from "./bsplineWavelet";

export interface RealWaveformBuffer {
  waveId: string;
  samples: Float32Array;
  sampleCount: number;
  sampleRateHz: number | null;
  dcMean: number;
  peakAbs: number;
  tkeoPeakIndex: number;
  /** 前端按仓库 B 样条小波模极大算法（BdWTF3 + locmaxwtf + 0.5·max）检出的首波头样点；检不出为 null。 */
  waveheadIndex: number | null;
  faultSampleIndex: number | null;
  reflectionSampleIndex: number | null;
  ratioU32: number | null;
}

/** 对归一化后的样点跑一遍仓库波头算法，失败（过短/无极大值）返回 null。 */
function detectWavehead(samples: Float32Array): number | null {
  if (samples.length < 64) return null;
  try {
    const r = detectWaveheadBSpline(samples);
    return r.found ? r.index : null;
  } catch {
    return null;
  }
}

const MAX_CACHE_ENTRIES = 24;
const bufferCache = new Map<string, RealWaveformBuffer>();
const inflightMap = new Map<string, Promise<RealWaveformBuffer | null>>();

function cacheKey(databaseId: string | null, waveId: string): string {
  return `${databaseId ?? "default"}::${waveId}`;
}

export function invalidateWaveBuffer(waveId?: string, databaseId?: string | null): void {
  if (!waveId) {
    bufferCache.clear();
    return;
  }
  if (databaseId !== undefined) {
    bufferCache.delete(cacheKey(databaseId, waveId));
    return;
  }
  for (const key of Array.from(bufferCache.keys())) {
    if (key.endsWith(`::${waveId}`)) bufferCache.delete(key);
  }
}

export function getCachedWaveBuffer(waveId: string, databaseId: string | null): RealWaveformBuffer | null {
  return bufferCache.get(cacheKey(databaseId, waveId)) ?? null;
}

function normalizeCodeArray(raw: ArrayLike<number>): {
  samples: Float32Array;
  dcMean: number;
  peakAbs: number;
  tkeoPeakIndex: number;
} {
  const n = raw.length;
  const samples = new Float32Array(n);
  if (n === 0) return { samples, dcMean: 0, peakAbs: 0, tkeoPeakIndex: 0 };
  let sum = 0;
  for (let i = 0; i < n; i++) sum += raw[i];
  const dcMean = sum / n;
  let peakAbs = 0;
  for (let i = 0; i < n; i++) {
    const dev = Math.abs(raw[i] - dcMean);
    if (dev > peakAbs) peakAbs = dev;
  }
  const scale = peakAbs > 1e-9 ? peakAbs : 1;
  for (let i = 0; i < n; i++) {
    const norm = (raw[i] - dcMean) / scale;
    samples[i] = norm < -1 ? -1 : norm > 1 ? 1 : norm;
  }
  let tkeoPeakIndex = 0;
  let maxTkeo = -1;
  for (let i = 2; i < n - 2; i++) {
    const x = samples[i];
    const e = Math.abs(x * x - samples[i - 1] * samples[i + 1]);
    if (e > maxTkeo) {
      maxTkeo = e;
      tkeoPeakIndex = i;
    }
  }
  return { samples, dcMean, peakAbs, tkeoPeakIndex };
}

async function fetchFallbackFromDecimatedOrWindow(
  waveId: string,
  authToken: string,
  databaseId: string | null,
): Promise<RealWaveformBuffer | null> {
  const headers: Record<string, string> = {};
  if (authToken) headers.authorization = `Bearer ${authToken}`;
  if (databaseId) headers["x-database-id"] = databaseId;

  const decResp = await fetch(
    `${apiBase()}/api/v2/waves/${encodeURIComponent(waveId)}/decimated?max_bins=8192`,
    { headers },
  );
  if (decResp.ok) {
    const json = (await decResp.json()) as {
      sample_count: number;
      step: number;
      points: number[];
      sample_rate_hz: number | null;
    };
    if (Array.isArray(json.points) && json.points.length > 0) {
      const { samples, dcMean, peakAbs, tkeoPeakIndex } = normalizeCodeArray(json.points);
      const effectiveRate =
        json.sample_rate_hz && json.step > 1 ? json.sample_rate_hz / json.step : json.sample_rate_hz;
      return {
        waveId,
        samples,
        sampleCount: samples.length,
        sampleRateHz: effectiveRate,
        dcMean,
        peakAbs,
        tkeoPeakIndex,
        waveheadIndex: detectWavehead(samples),
        faultSampleIndex: null,
        reflectionSampleIndex: null,
        ratioU32: null,
      };
    }
  }

  const winResp = await fetch(
    `${apiBase()}/api/v2/waves/${encodeURIComponent(waveId)}/window?start_sample=0&max_bins=8192`,
    { headers },
  );
  if (!winResp.ok) return null;
  const plot = (await winResp.json()) as WindowPlot;
  if (!Array.isArray(plot.bins) || plot.bins.length === 0) return null;
  const pts = plot.bins.map((b) => (Math.abs(b.max) >= Math.abs(b.min) ? b.max : b.min));
  const { samples, dcMean, peakAbs, tkeoPeakIndex } = normalizeCodeArray(pts);
  const span = Math.max(1, plot.end_sample_exclusive - plot.start_sample);
  const effectiveRate =
    plot.sample_rate_hz && span > samples.length
      ? (plot.sample_rate_hz * samples.length) / span
      : plot.sample_rate_hz;
  return {
    waveId,
    samples,
    sampleCount: samples.length,
    sampleRateHz: effectiveRate,
    dcMean,
    peakAbs,
    tkeoPeakIndex,
    waveheadIndex: detectWavehead(samples),
    faultSampleIndex: null,
    reflectionSampleIndex: null,
    ratioU32: null,
  };
}

/**
 * 加载单条真实录波的归一化 Float32Array：
 * - 首选 GET /api/v2/waves/:id/f32 二进制流零拷贝视图（75k 点 ~300 KB < 2 ms）；
 * - 若连接尚未重启升级路由的旧服务进程，自动降级读取真实 /decimated，绝不合成假波形。
 */
export async function fetchRealWaveformBuffer(
  waveId: string,
  authToken: string,
  databaseId: string | null,
): Promise<RealWaveformBuffer | null> {
  if (!waveId || !authToken) return null;
  const key = cacheKey(databaseId, waveId);
  const cached = bufferCache.get(key);
  if (cached) {
    bufferCache.delete(key);
    bufferCache.set(key, cached);
    return cached;
  }
  const existing = inflightMap.get(key);
  if (existing) return existing;

  const task = (async (): Promise<RealWaveformBuffer | null> => {
    try {
      const headers: Record<string, string> = {
        authorization: `Bearer ${authToken}`,
      };
      if (databaseId) headers["x-database-id"] = databaseId;

      const resp = await fetch(`${apiBase()}/api/v2/waves/${encodeURIComponent(waveId)}/f32`, {
        headers,
      });

      if (resp.status === 404) {
        const text = await resp.clone().text().catch(() => "");
        if (!text.includes("not_found")) {
          const fb = await fetchFallbackFromDecimatedOrWindow(waveId, authToken, databaseId);
          if (fb) {
            if (bufferCache.size >= MAX_CACHE_ENTRIES) {
              const oldest = bufferCache.keys().next().value;
              if (oldest) bufferCache.delete(oldest);
            }
            bufferCache.set(key, fb);
          }
          return fb;
        }
        return null;
      }

      if (!resp.ok) return null;

      const rawBuf = await resp.arrayBuffer();
      if (rawBuf.byteLength < 4 || rawBuf.byteLength % 4 !== 0) return null;
      const samples = new Float32Array(rawBuf);

      const numHeader = (name: string): number | null => {
        const raw = resp.headers.get(name);
        if (raw == null || raw === "") return null;
        const parsed = Number(raw);
        return Number.isFinite(parsed) ? parsed : null;
      };

      const item: RealWaveformBuffer = {
        waveId,
        samples,
        sampleCount: numHeader("x-wave-sample-count") ?? samples.length,
        sampleRateHz: numHeader("x-wave-sample-rate-hz"),
        dcMean: numHeader("x-wave-dc-mean") ?? 0,
        peakAbs: numHeader("x-wave-peak-abs") ?? 1,
        tkeoPeakIndex: numHeader("x-wave-tkeo-peak-index") ?? 0,
        waveheadIndex: numHeader("x-wave-fault-sample-index") == null ? detectWavehead(samples) : null,
        faultSampleIndex: numHeader("x-wave-fault-sample-index"),
        reflectionSampleIndex: numHeader("x-wave-reflection-sample-index"),
        ratioU32: numHeader("x-wave-ratio-u32"),
      };

      if (bufferCache.size >= MAX_CACHE_ENTRIES) {
        const oldest = bufferCache.keys().next().value;
        if (oldest) bufferCache.delete(oldest);
      }
      bufferCache.set(key, item);
      return item;
    } catch {
      return null;
    } finally {
      inflightMap.delete(key);
    }
  })();

  inflightMap.set(key, task);
  return task;
}

export function useRealWaveformBuffer(
  waveId: string | null | undefined,
  authToken: string,
  databaseId: string | null,
  refreshVersion = 0,
): {
  buffer: RealWaveformBuffer | null;
  loading: boolean;
} {
  const [state, setState] = useState<{
    key: string;
    buffer: RealWaveformBuffer | null;
    loading: boolean;
  }>(() => {
    const initKey = waveId ? `${cacheKey(databaseId, waveId)}#${refreshVersion}` : "";
    const hit = waveId ? getCachedWaveBuffer(waveId, databaseId) : null;
    return { key: initKey, buffer: hit, loading: Boolean(waveId && authToken && !hit) };
  });

  useEffect(() => {
    if (!waveId || !authToken) {
      setState({ key: "", buffer: null, loading: false });
      return;
    }
    const targetKey = `${cacheKey(databaseId, waveId)}#${refreshVersion}`;
    const hit = getCachedWaveBuffer(waveId, databaseId);
    if (hit) {
      setState({ key: targetKey, buffer: hit, loading: false });
      return;
    }
    let cancelled = false;
    setState((prev) => ({ key: targetKey, buffer: prev.key === targetKey ? prev.buffer : null, loading: true }));
    void fetchRealWaveformBuffer(waveId, authToken, databaseId).then((res) => {
      if (!cancelled) {
        setState({ key: targetKey, buffer: res, loading: false });
      }
    });
    return () => {
      cancelled = true;
    };
  }, [waveId, authToken, databaseId, refreshVersion]);

  return { buffer: state.buffer, loading: state.loading };
}
