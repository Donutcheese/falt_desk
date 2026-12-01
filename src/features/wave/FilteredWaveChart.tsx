import { useMemo, useState } from "react";
import { PrecisionWaveChart } from "./PrecisionWaveChart";
import { filteredWindow } from "./filteredWindow.ts";
import { MAX_EXACT_POINTS } from "./exactWindow";

export function FilteredWaveChart({ samples, rate }: { samples: number[]; rate: number | null }) {
  const [window, setWindow] = useState<[number, number]>([0, Math.min(samples.length, MAX_EXACT_POINTS)]);
  const [a, setA] = useState(0);
  const [b, setB] = useState(Math.max(0, Math.min(samples.length - 1, 1)));
  const plot = useMemo(() => filteredWindow(samples, rate, ...window), [samples, rate, window]);
  // 全局导航按桶保留最值，主窗口始终逐点绘制。
  const overview = useMemo(() => {
    const stride = Math.max(1, Math.ceil(samples.length / 512));
    const bins = [];
    for (let start = 0; start < samples.length; start += stride) {
      const end = Math.min(samples.length, start + stride);
      let min = samples[start], max = min, minIndex = start, maxIndex = start;
      for (let i = start + 1; i < end; i++) { if (samples[i] < min) { min = samples[i]; minIndex = i; } if (samples[i] > max) { max = samples[i]; maxIndex = i; } }
      bins.push({ start_index: start, end_index_exclusive: end, min, max, min_index: minIndex, max_index: maxIndex });
    }
    return { start_sample: 0, end_sample_exclusive: samples.length, sample_rate_hz: rate, unit: "滤波值", mode: "envelope", bins };
  }, [samples, rate]);
  if (!samples.length) return <p className="small-label">滤波任务没有返回样点。</p>;
  return <><p className="small-label">完整录波滤波 · {samples.length.toLocaleString()} 点 · 独立窗口与卡尺 · 横轴为原始录波样点编号</p><PrecisionWaveChart plot={plot} overview={overview} total={samples.length} rate={rate} a={a} b={b} aValue={samples[a] ?? null} bValue={samples[b] ?? null} onWindow={(start, end) => setWindow([start, Math.min(end, start + MAX_EXACT_POINTS)])} onCaliper={(which, index) => which === "A" ? setA(index) : setB(index)} /></>;
}
