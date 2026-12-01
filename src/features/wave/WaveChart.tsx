import type { WindowBin } from "../shared/types";

type Props = {
  bins: WindowBin[];
  width: number;
  height: number;
};

/** 包络 min/max 竖线绘制，保留尖峰；不将桶号当作样点 index。 */
export function WaveChart({ bins, width, height }: Props) {
  if (bins.length === 0) {
    return <p className="small-label">无绘图数据。</p>;
  }
  const maxAbs = Math.max(1, ...bins.flatMap((b) => [Math.abs(b.min), Math.abs(b.max)]));
  const mid = height / 2;
  const span = bins.length <= 1 ? width : width / (bins.length - 1);

  const segments = bins.map((bin, i) => {
    const x = i * span;
    const yMin = mid - (bin.min / maxAbs) * (mid - 6);
    const yMax = mid - (bin.max / maxAbs) * (mid - 6);
    return `<line x1="${x.toFixed(1)}" y1="${yMin.toFixed(1)}" x2="${x.toFixed(1)}" y2="${yMax.toFixed(1)}" stroke="#315f8b" stroke-width="1.2" />`;
  });

  return (
    <svg viewBox={`0 0 ${width} ${height}`} role="img" aria-label="波形包络">
      <line x1={0} y1={mid} x2={width} y2={mid} stroke="rgba(80,100,120,.25)" strokeWidth="1" />
      <g dangerouslySetInnerHTML={{ __html: segments.join("") }} />
    </svg>
  );
}
