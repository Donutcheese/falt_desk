/** 高度缓存与交互拾取分开。采样次数有上限，卸载后代次失效。 */

export const HEIGHT_SAMPLE_CAP = 64;

export type HeightCache = {
  readonly generation: number;
  readonly size: number;
  put(key: string, height: number): void;
  get(key: string): number | undefined;
  drop(): void;
};

export function clampSampleCount(requested: number): number {
  if (!Number.isFinite(requested) || requested <= 0) return 0;
  return Math.min(HEIGHT_SAMPLE_CAP, Math.floor(requested));
}

export function createHeightCache(generation: number): HeightCache {
  const values = new Map<string, number>();
  let open = true;
  return {
    generation,
    get size() {
      return values.size;
    },
    put(key, height) {
      if (!open || !Number.isFinite(height)) return;
      if (!values.has(key) && values.size >= HEIGHT_SAMPLE_CAP) return;
      values.set(key, height);
    },
    get(key) {
      return values.get(key);
    },
    drop() {
      open = false;
      values.clear();
    },
  };
}
