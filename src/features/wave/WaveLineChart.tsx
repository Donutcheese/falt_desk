type Props = {
  points: number[];
  width: number;
  height: number;
  color?: string;
  /** 画零参考线（去趋势后的滤波结果用） */
  baseline?: boolean;
  title?: string;
};

/** 真实采样点折线图：用于波形页详细波形与滤波/小波结果。 */
export function WaveLineChart({ points, width, height, color = "#315f8b", baseline = false, title }: Props) {
  if (points.length < 2) {
    return <p className="small-label">无绘图数据。</p>;
  }
  let min = Infinity;
  let max = -Infinity;
  for (const value of points) {
    if (value < min) min = value;
    if (value > max) max = value;
  }
  const span = max - min || 1;
  const pad = 4;
  const innerH = height - pad * 2;
  const stepX = width / (points.length - 1);
  const path = points
    .map((value, index) => {
      const x = index * stepX;
      const y = pad + innerH - ((value - min) / span) * innerH;
      return `${index === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(" ");
  const zeroY = pad + innerH - ((0 - min) / span) * innerH;

  return (
    <svg viewBox={`0 0 ${width} ${height}`} width="100%" height={height} role="img" aria-label={title ?? "波形折线"}>
      {baseline && zeroY >= pad && zeroY <= pad + innerH ? (
        <line x1={0} y1={zeroY} x2={width} y2={zeroY} stroke="rgba(80,100,120,.25)" strokeWidth={1} strokeDasharray="4 3" />
      ) : null}
      <path d={path} fill="none" stroke={color} strokeWidth={1.1} />
      <text x={4} y={11} fontSize={9} fill="rgba(60,80,100,.75)">
        max {max}
      </text>
      <text x={4} y={height - 3} fontSize={9} fill="rgba(60,80,100,.75)">
        min {min}
      </text>
    </svg>
  );
}
