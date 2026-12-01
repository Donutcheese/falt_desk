import { useEffect, useMemo, useRef, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import type { WaveDetail, WindowPlot } from "../shared/types";
import { indexedPoints } from "../wave/waveViewport";
import { isSyntheticWave } from "../wave/waveSource";

type Props = { waveId: string; width?: number; height?: number; onOpen?: (waveId: string) => void; showWavehead?: boolean };
// 缩略图只读请求最多并行两路，列表滚动时不同时扫描几十份录波。
let active = 0;
const queue: Array<() => void> = [];
const cache = new Map<string, WindowPlot>();
const metaCache = new Map<string, WaveDetail>();
let cacheOwner = "";
function schedule<T>(task: () => Promise<T>, signal: AbortSignal): Promise<T> {
  const pump = () => { while (active < 2 && queue.length) queue.shift()!(); };
  return new Promise((resolve, reject) => {
    queue.push(() => {
      if (signal.aborted) { reject(new DOMException("预览已取消", "AbortError")); return; }
      active++;
      void Promise.resolve().then(task).then(resolve, reject).finally(() => { active--; pump(); });
    });
    pump();
  });
}

/** 使用窗口接口的真实极值预览，保留尖峰，不生成假波形。 */
export function FaultWaveThumb({ waveId, width = 110, height = 30, onOpen, showWavehead = false }: Props) {
  const { fetchJson, token } = useAppSession();
  const container = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  const [payload, setPayload] = useState<WindowPlot | null>(null);
  const [synthetic, setSynthetic] = useState<boolean | null>(null);
  const [wavehead, setWavehead] = useState<number | null>(null);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    if (!container.current) return;
    if (typeof IntersectionObserver === "undefined") { setVisible(true); return; }
    const observer = new IntersectionObserver(entries => { if (entries.some(entry => entry.isIntersecting)) { setVisible(true); observer.disconnect(); } }, { rootMargin: "120px" });
    observer.observe(container.current);
    return () => observer.disconnect();
  }, []);
  // 先确认这条录波是不是平台演示数据：是的话不画缩略图，宁可空着也不误导。
  useEffect(() => {
    if (!visible) return;
    const authToken = token ?? "";
    if (cacheOwner !== authToken) { cacheOwner = authToken; cache.clear(); metaCache.clear(); }
    const cached = metaCache.get(waveId);
    if (cached) { setSynthetic(isSyntheticWave(cached)); setWavehead(cached.fault_sample_index ?? null); return; }
    const controller = new AbortController(); setSynthetic(null);
    void schedule(async () => {
      const result = await fetchJson<WaveDetail>(`/api/v2/waves/${encodeURIComponent(waveId)}`, authToken, { signal: controller.signal });
      if (!result.ok) throw new Error(result.failure.message || "无法读取录波信息");
      return result.data;
    }, controller.signal).then(meta => {
      if (controller.signal.aborted) return;
      if (cacheOwner === authToken) { metaCache.delete(waveId); metaCache.set(waveId, meta); while (metaCache.size > 64) metaCache.delete(metaCache.keys().next().value!); }
      setSynthetic(isSyntheticWave(meta));
      setWavehead(meta.fault_sample_index ?? null);
    }).catch(() => { if (!controller.signal.aborted) setSynthetic(false); });
    return () => controller.abort();
  }, [waveId, visible, fetchJson, token, retry]);
  useEffect(() => {
    if (!visible || synthetic !== false) return;
    const authToken = token ?? "";
    if (cacheOwner !== authToken) { cacheOwner = authToken; cache.clear(); }
    const stored = cache.get(waveId);
    if (stored && !retry) { setPayload(stored); setError(""); return; }
    const controller = new AbortController(); setPayload(null); setError("");
    void schedule(async () => {
      const result = await fetchJson<WindowPlot>(`/api/v2/waves/${encodeURIComponent(waveId)}/window?max_bins=128`, authToken, { signal: controller.signal });
      if (!result.ok) throw new Error(result.failure.status === 404 ? "关联录波不存在或已清理" : result.failure.status === 403 ? "没有查看录波的权限" : "波形预览暂不可用");
      if (!Array.isArray(result.data.bins) || !result.data.bins.length) throw new Error("该录波暂无样点");
      return result.data;
    }, controller.signal).then(data => {
      if (controller.signal.aborted) return;
      if (cacheOwner === authToken) { cache.delete(waveId); cache.set(waveId, data); while (cache.size > 64) cache.delete(cache.keys().next().value!); }
      setPayload(data);
    }).catch(reason => { if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : "波形预览暂不可用"); });
    return () => controller.abort();
  }, [waveId, visible, synthetic, fetchJson, token, retry]);
  const points = useMemo(() => indexedPoints(payload?.bins ?? []), [payload]);
  const path = useMemo(() => {
    if (!payload || !points.length) return "";
    let min = Infinity, max = -Infinity;
    for (const point of points) { min = Math.min(min, point.value); max = Math.max(max, point.value); }
    const span = Math.max(1, payload.end_sample_exclusive - payload.start_sample - 1);
    return points.map((point, index) => `${index ? "L" : "M"}${(4 + (point.index - payload.start_sample) / span * (width - 8)).toFixed(2)},${(height - 5 - (point.value - min) / (max - min || 1) * (height - 10)).toFixed(2)}`).join(" ");
  }, [points, payload, width, height]);
  const marker = showWavehead && payload && wavehead != null && wavehead >= payload.start_sample && wavehead < payload.end_sample_exclusive
    ? 4 + (wavehead - payload.start_sample) / Math.max(1, payload.end_sample_exclusive - payload.start_sample - 1) * (width - 8)
    : null;
  return <div className="fault-wave-preview" ref={container}>
    <button type="button" className="fault-wave-thumb" aria-label={`打开波形 ${waveId}`} title="点击进入该录波的波形分析" onClick={event => { event.stopPropagation(); onOpen?.(waveId); }}>
      {synthetic === null ? <span className="small-label">{visible ? "正在读取波形…" : "波形预览"}</span>
        : synthetic ? <span className="small-label">演示录波 · 不显示波形</span>
        : path ? <svg viewBox={`0 0 ${width} ${height}`} width={width} height={height} role="img" aria-label="关联录波真实波形预览"><path d={path} fill="none" stroke="currentColor" strokeWidth="1.25" vectorEffect="non-scaling-stroke" />{points.length === 1 && <circle cx="4" cy={height - 5} r="2" fill="currentColor" />}{marker != null && <line x1={marker} x2={marker} y1={0} y2={height} stroke="#E11D48" strokeDasharray="4 3" vectorEffect="non-scaling-stroke" />}</svg>
        : <span className="small-label">{error || "正在读取波形…"}</span>}
    </button>
    {showWavehead && path && <span className="small-label">{marker == null || wavehead == null ? "无已记录的算法波头" : `算法波头 #${wavehead.toLocaleString()}${payload?.sample_rate_hz ? ` · ${(wavehead * 1000 / payload.sample_rate_hz).toFixed(4)} ms` : ""}`}</span>}
    {error && synthetic === false && <button className="text-action" type="button" onClick={event => { event.stopPropagation(); setRetry(value => value + 1); }}>重试预览</button>}
  </div>;
}
