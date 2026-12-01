/** 与冻结原型 preview.js 的示意曲线相同，只用于视觉样稿。 */

export function drawSpecimenCharts(dark: boolean) {
  for (const [id, filtered] of [["raw-chart", false], ["filtered-chart", true]] as const) {
    const canvas = document.getElementById(id) as HTMLCanvasElement | null;
    if (!canvas) continue;
    const width = canvas.clientWidth;
    const height = canvas.clientHeight;
    if (width < 2 || height < 2) continue;
    const ratio = Math.min(window.devicePixelRatio || 1, 1.5);
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
    const ctx = canvas.getContext("2d");
    if (!ctx) continue;
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    const left = 42;
    const top = 10;
    const right = width - 15;
    const bottom = height - 25;
    ctx.strokeStyle = dark ? "#354559" : "#d1dce7";
    ctx.lineWidth = 0.6;
    for (let i = 0; i <= 10; i += 1) {
      const x = left + ((right - left) * i) / 10;
      ctx.beginPath();
      ctx.moveTo(x, top);
      ctx.lineTo(x, bottom);
      ctx.stroke();
    }
    for (let i = 0; i <= 4; i += 1) {
      const y = top + ((bottom - top) * i) / 4;
      ctx.beginPath();
      ctx.moveTo(left, y);
      ctx.lineTo(right, y);
      ctx.stroke();
    }
    ctx.fillStyle = dark ? "#b0bdcc" : "#526579";
    ctx.font = "10px Consolas";
    for (let i = 0; i <= 5; i += 1) ctx.fillText((i * 0.4).toFixed(1), left + ((right - left) * i) / 5 - 8, height - 10);
    ctx.fillText("ms", right - 12, height - 10);
    ctx.fillText("A", 8, top + 3);
    const mid = (top + bottom) / 2;
    ctx.strokeStyle = filtered ? (dark ? "#85c6b7" : "#3c8274") : (dark ? "#9bbfdf" : "#315f8b");
    ctx.lineWidth = 1.2;
    ctx.beginPath();
    for (let i = 0; i < 640; i += 1) {
      const t = (i / 639) * 2;
      const delta = t - 0.86;
      const transient = delta >= 0 ? Math.sin(delta * (filtered ? 78 : 156)) * Math.exp(-delta * 10) * (bottom - top) * 0.39 : 0;
      const noise = filtered ? 0 : Math.sin(i * 1.4) * 1.3;
      const x = left + ((right - left) * i) / 639;
      const y = mid - transient + noise;
      if (!i) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.stroke();
  }
}
