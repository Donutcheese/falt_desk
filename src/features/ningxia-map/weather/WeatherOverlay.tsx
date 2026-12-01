import type { CSSProperties } from "react";
import type { WeatherKindOrUnknown } from "../../../api/weather";
import { LOW_PERF } from "../perf.ts";
import "./weather-overlay.css";

export type WeatherOverlayProps = {
  kind: WeatherKindOrUnknown;
  /**
   * 氛围强度 0–1，默认 0.6。只影响整体透明度，不改变图层结构；
   * 传 0 时不渲染任何内容，便于在调试面板里临时关掉。
   */
  intensity?: number;
  className?: string;
};

type CssVars = CSSProperties & Record<`--wx-${string}`, string | number>;

/** 雪花用确定性参数生成，避免每次渲染跳动，也不依赖随机数。 */
const SNOWFLAKES = Array.from({ length: 54 }, (_, index) => ({
  left: (index * 53 + 7) % 98 + 1,
  top: (index * 29 + 5) % 92,
  size: 3.6 + (index % 5) * 1.1,
  delay: -(((index * 13) % 23) * 0.35),
  duration: 7 + (index % 7) * 1.2,
  drift: (index % 2 === 0 ? 1 : -1) * (8 + (index % 6) * 6),
}));

function clamp01(value: number | undefined): number {
  if (typeof value !== "number" || Number.isNaN(value)) return 0.6;
  return Math.min(1, Math.max(0, value));
}

function RainLayer() {
  return (
    <>
      <span className="nx-weather-layer__rain nx-weather-layer__rain--near" />
      <span className="nx-weather-layer__rain nx-weather-layer__rain--far" />
    </>
  );
}

function SnowLayer() {
  return (
    <span className="nx-weather-layer__snow">
      {SNOWFLAKES.map((flake, index) => (
        <span
          key={index}
          className="nx-weather-layer__snowflake"
          style={
            {
              left: `${flake.left}%`,
              top: `${flake.top}%`,
              "--wx-size": `${flake.size}px`,
              "--wx-delay": `${flake.delay}s`,
              "--wx-duration": `${flake.duration}s`,
              "--wx-drift": `${flake.drift}px`,
            } as CssVars
          }
        />
      ))}
    </span>
  );
}

function MistLayer() {
  return (
    <>
      <span className="nx-weather-layer__mist nx-weather-layer__mist--1" />
      <span className="nx-weather-layer__mist nx-weather-layer__mist--2" />
      <span className="nx-weather-layer__mist nx-weather-layer__mist--3" />
    </>
  );
}

function PartlyLayer() {
  return (
    <>
      <span className="nx-weather-layer__cloud-shadow nx-weather-layer__cloud-shadow--1" />
      <span className="nx-weather-layer__cloud-shadow nx-weather-layer__cloud-shadow--2" />
    </>
  );
}

/**
 * 地图空白处的天气氛围层：纯 CSS/SVG 动画，不读写 three.js 场景。
 *
 * 定位由使用方负责（建议放在地图容器内，`inset: 0 0 var(--nx-bottom-bar)`），
 * 自身始终 `pointer-events: none` 且对读屏隐藏，不会挡住 HUD 交互。
 */
export function WeatherOverlay({ kind, intensity, className }: WeatherOverlayProps) {
  const strength = clamp01(intensity);
  if (kind === "unknown" || strength === 0) return null;

  const classes = ["nx-weather-layer", LOW_PERF && "nx-weather-layer--static", className].filter(Boolean).join(" ");

  return (
    <div
      className={classes}
      data-kind={kind}
      style={{ "--wx-intensity": strength } as CssVars}
      aria-hidden="true"
    >
      {!LOW_PERF && kind === "clear" ? (
        <>
          <span className="nx-weather-layer__sun-glow" />
          <span className="nx-weather-layer__sun-rays" />
        </>
      ) : null}
      {!LOW_PERF && kind === "partly" ? <PartlyLayer /> : null}
      {!LOW_PERF && kind === "overcast" ? (
        <>
          <span className="nx-weather-layer__veil" />
          <span className="nx-weather-layer__veil-drift" />
        </>
      ) : null}
      {!LOW_PERF && kind === "rain" ? <RainLayer /> : null}
      {!LOW_PERF && kind === "snow" ? <SnowLayer /> : null}
      {!LOW_PERF && kind === "mist" ? <MistLayer /> : null}
      {!LOW_PERF && kind === "thunder" ? (
        <>
          <span className="nx-weather-layer__veil nx-weather-layer__veil--thunder" />
          <span className="nx-weather-layer__flash" />
        </>
      ) : null}
    </div>
  );
}
