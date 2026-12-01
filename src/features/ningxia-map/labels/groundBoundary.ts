export type GroundPoint = { x: number; z: number };
/** 逐段加密并贴地；采样失败立即断开，不跨孔洞连接或回退最高点。 */
export function groundBoundary(path: GroundPoint[], heightAt: (x: number, z: number) => number, lift: number, step = 0.35): { segments: number[][]; misses: number; samples: number } {
  const segments: number[][] = [];
  let current: number[] = [];
  let misses = 0, samples = 0;
  const flush = () => { if (current.length >= 6) segments.push(current); current = []; };
  const put = (x: number, z: number) => {
    const y = heightAt(x, z);
    samples++;
    if (![x, z, y].every(Number.isFinite)) { misses++; flush(); return; }
    current.push(x, y + lift, z);
  };
  for (let i = 1; i < path.length; i++) {
    const a = path[i - 1]!, b = path[i]!;
    const count = Math.max(1, Math.ceil(Math.hypot(b.x - a.x, b.z - a.z) / step));
    for (let k = i === 1 ? 0 : 1; k <= count; k++) {
      const t = k / count;
      put(a.x + (b.x - a.x) * t, a.z + (b.z - a.z) * t);
    }
  }
  flush();
  return { segments, misses, samples };
}
