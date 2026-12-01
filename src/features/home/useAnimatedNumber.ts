import { useEffect, useRef, useState } from "react";

/** 是否要求减少动效（系统辅助功能）。 */
function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/**
 * 数值滚动：目标值变化时在 duration 内缓出到新值，用于首页 KPI 的「数字跳一下」。
 * 目标值缺失（未登录/接口失败）时返回 null，交给调用方显示占位。
 */
export function useAnimatedNumber(target: number | null | undefined, duration = 640): number | null {
  const [value, setValue] = useState<number | null>(typeof target === "number" && Number.isFinite(target) ? target : null);
  const fromRef = useRef<number | null>(typeof target === "number" && Number.isFinite(target) ? target : null);
  const frameRef = useRef<number | null>(null);

  useEffect(() => {
    if (typeof target !== "number" || !Number.isFinite(target)) {
      fromRef.current = null;
      setValue(null);
      return;
    }
    const from = fromRef.current;
    if (from === null || from === target || prefersReducedMotion()) {
      fromRef.current = target;
      setValue(target);
      return;
    }
    const start = performance.now();
    const step = (now: number) => {
      const progress = Math.min(1, (now - start) / duration);
      const eased = 1 - Math.pow(1 - progress, 3);
      setValue(from + (target - from) * eased);
      if (progress < 1) {
        frameRef.current = window.requestAnimationFrame(step);
        return;
      }
      fromRef.current = target;
      setValue(target);
    };
    frameRef.current = window.requestAnimationFrame(step);
    return () => {
      if (frameRef.current !== null) window.cancelAnimationFrame(frameRef.current);
      frameRef.current = null;
      fromRef.current = target;
    };
  }, [target, duration]);

  return value;
}

/** 百分比数值的展示：保留整数，缺值给占位符。 */
export function formatPercent(value: number | null): string {
  return value === null ? "—" : String(Math.round(value));
}
