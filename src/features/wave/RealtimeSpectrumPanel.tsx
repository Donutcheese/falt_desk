import { useEffect, useMemo, useRef } from "react";

interface RealtimeSpectrumPanelProps {
  samples: Float32Array | number[] | null;
  sampleRateHz: number;
  isDark: boolean;
  title?: string;
}

/**
 * 轻量 Radix-2 FFT 幅频谱计算（纯 TypeScript，零外部重型依赖，毫秒级响应）。
 */
function computeMagnitudeSpectrum(samples: ArrayLike<number>, sampleRateHz: number) {
  const maxN = 1024;
  let n = 64;
  while (n * 2 <= Math.min(samples.length, maxN)) n *= 2;
  const re = new Float64Array(n);
  const im = new Float64Array(n);
  let mean = 0;
  for (let i = 0; i < n; i++) mean += samples[i] ?? 0;
  mean /= n;
  for (let i = 0; i < n; i++) {
    const win = 0.5 * (1 - Math.cos((2 * Math.PI * i) / (n - 1)));
    re[i] = ((samples[i] ?? 0) - mean) * win;
  }

  for (let i = 1, j = 0; i < n; i++) {
    let bit = n >> 1;
    for (; j & bit; bit >>= 1) j ^= bit;
    j ^= bit;
    if (i < j) {
      [re[i], re[j]] = [re[j], re[i]];
      [im[i], im[j]] = [im[j], im[i]];
    }
  }
  for (let len = 2; len <= n; len <<= 1) {
    const ang = (-2 * Math.PI) / len;
    const wLenRe = Math.cos(ang);
    const wLenIm = Math.sin(ang);
    for (let i = 0; i < n; i += len) {
      let wRe = 1;
      let wIm = 0;
      for (let j = 0; j < len / 2; j++) {
        const uRe = re[i + j];
        const uIm = im[i + j];
        const vRe = re[i + j + len / 2] * wRe - im[i + j + len / 2] * wIm;
        const vIm = re[i + j + len / 2] * wIm + im[i + j + len / 2] * wRe;
        re[i + j] = uRe + vRe;
        im[i + j] = uIm + vIm;
        re[i + j + len / 2] = uRe - vRe;
        im[i + j + len / 2] = uIm - vIm;
        const nextRe = wRe * wLenRe - wIm * wLenIm;
        wIm = wRe * wLenIm + wIm * wLenRe;
        wRe = nextRe;
      }
    }
  }

  const half = n >> 1;
  const mags = new Float64Array(half);
  let maxMag = 1e-9;
  let peakIdx = 1;
  for (let k = 1; k < half; k++) {
    const m = Math.hypot(re[k], im[k]) / (n / 2);
    mags[k] = m;
    if (m > maxMag) {
      maxMag = m;
      peakIdx = k;
    }
  }
  const nyquistKhz = sampleRateHz / 2000;
  const peakFreqKhz = (peakIdx / half) * nyquistKhz;
  return { mags, maxMag, peakIdx, peakFreqKhz, nyquistKhz };
}

export function RealtimeSpectrumPanel({
  samples,
  sampleRateHz,
  isDark,
  title = "实时频域分析 (FFT 幅频响应)",
}: RealtimeSpectrumPanelProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const spectrum = useMemo(() => {
    if (!samples || samples.length < 32) return null;
    return computeMagnitudeSpectrum(samples, sampleRateHz > 0 ? sampleRateHz : 1_000_000);
  }, [samples, sampleRateHz]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas || !spectrum) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = canvas.clientWidth || 640;
    const h = canvas.clientHeight || 220;
    canvas.width = Math.round(w * dpr);
    canvas.height = Math.round(h * dpr);
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    const padL = 44;
    const padR = 16;
    const padT = 18;
    const padB = 26;
    const plotW = Math.max(40, w - padL - padR);
    const plotH = Math.max(40, h - padT - padB);

    ctx.fillStyle = isDark ? "#071122" : "#F8FBFF";
    ctx.fillRect(0, 0, w, h);

    // 网格线
    ctx.strokeStyle = isDark ? "#182B49" : "#E2EAF5";
    ctx.lineWidth = 1;
    for (let g = 0; g <= 4; g++) {
      const y = padT + (plotH * g) / 4;
      ctx.beginPath();
      ctx.moveTo(padL, y);
      ctx.lineTo(padL + plotW, y);
      ctx.stroke();
    }

    // 幅频填充曲线
    const { mags, maxMag, peakIdx, peakFreqKhz, nyquistKhz } = spectrum;
    ctx.beginPath();
    ctx.moveTo(padL, padT + plotH);
    for (let k = 1; k < mags.length; k++) {
      const x = padL + (k / (mags.length - 1)) * plotW;
      const y = padT + plotH - (mags[k] / maxMag) * plotH * 0.9;
      ctx.lineTo(x, y);
    }
    ctx.lineTo(padL + plotW, padT + plotH);
    ctx.closePath();
    const grad = ctx.createLinearGradient(0, padT, 0, padT + plotH);
    grad.addColorStop(0, isDark ? "rgba(56,189,248,0.45)" : "rgba(22,93,255,0.32)");
    grad.addColorStop(1, "rgba(22,93,255,0.02)");
    ctx.fillStyle = grad;
    ctx.fill();

    ctx.beginPath();
    for (let k = 1; k < mags.length; k++) {
      const x = padL + (k / (mags.length - 1)) * plotW;
      const y = padT + plotH - (mags[k] / maxMag) * plotH * 0.9;
      if (k === 1) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.strokeStyle = isDark ? "#38BDF8" : "#165DFF";
    ctx.lineWidth = 1.6;
    ctx.stroke();

    // 主峰标注
    const px = padL + (peakIdx / (mags.length - 1)) * plotW;
    const py = padT + plotH - (mags[peakIdx] / maxMag) * plotH * 0.9;
    ctx.fillStyle = "#EF4444";
    ctx.beginPath();
    ctx.arc(px, py, 3.5, 0, Math.PI * 2);
    ctx.fill();
    ctx.font = "600 11px Consolas, monospace";
    ctx.fillStyle = isDark ? "#FDA4AF" : "#DC2626";
    ctx.fillText(`主峰 ${peakFreqKhz.toFixed(1)} kHz`, Math.min(px + 8, w - 115), Math.max(py - 4, 14));

    // 横轴频率刻度
    ctx.fillStyle = isDark ? "#8CA5CA" : "#5E708B";
    ctx.font = "10.5px Consolas, monospace";
    for (let t = 0; t <= 4; t++) {
      const f = (nyquistKhz * t) / 4;
      const x = padL + (plotW * t) / 4;
      ctx.fillText(`${f.toFixed(0)}kHz`, Math.max(padL, x - 16), h - 8);
    }
  }, [spectrum, isDark]);

  return (
    <div className="w-full h-full flex flex-col bg-[#F8FBFF] dark:bg-[#071122] rounded-lg overflow-hidden">
      <div className="shrink-0 flex items-center justify-between px-3 py-1.5 border-b border-[#E2EAF5] dark:border-[#1D3050] text-[11px]">
        <span className="font-semibold text-[#0B192E] dark:text-[#E6EEFC]">{title}</span>
        <span className="font-mono-num text-[#5E708B] dark:text-[#8CA5CA]">
          {spectrum
            ? `Nyquist ${spectrum.nyquistKhz.toFixed(0)} kHz · 主频 ${spectrum.peakFreqKhz.toFixed(1)} kHz`
            : "等待真实录波采样数据"}
        </span>
      </div>
      <div className="flex-1 min-h-0 relative">
        {spectrum ? (
          <canvas ref={canvasRef} className="w-full h-full block" />
        ) : (
          <div className="w-full h-full flex items-center justify-center text-xs text-[#677B99]">
            请选择包含真实采样点的录波查看频域分析
          </div>
        )}
      </div>
    </div>
  );
}
