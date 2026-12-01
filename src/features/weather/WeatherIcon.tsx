import { useId } from "react";
import type { WeatherKindOrUnknown } from "../../api/weather";

/** 单条闭合云形，内部不再有细分描边，保证“厚描边平涂”的干净观感。 */
const CLOUD_PATH =
  "M19.5 45 H46 C51.5 45 56 40.4 56 35 C56 29.7 51.9 25.5 46.7 25.1 C45.2 19.4 40.2 15 34 15 C27.2 15 21.4 20 20.2 26.6 C15.2 27 11 31.3 11 36.5 C11 41.2 14.8 45 19.5 45 Z";

const CLOUD_FILL = "#FFFDF7";
const CLOUD_STROKE = "#3A7498";
const SUN_FILL = "#FFC34D";
const SUN_STROKE = "#D4A017";
const RAIN_COLOR = "#1DB8C9";
const BOLT_STROKE = "#D4A017";
const MIST_COLOR = "#9FB6C2";

export type WeatherIconProps = {
  kind: WeatherKindOrUnknown;
  /** 渲染尺寸（正方形，px）。默认 72，卡片里用 64。 */
  size?: number;
  /** 夜间变体：晴/多云换成月亮；其余类型不受影响。 */
  isDay?: boolean;
  /** 有 title 时作为 img 暴露给读屏；无 title 视为装饰性图标。 */
  title?: string;
  className?: string;
};

type Point = { x: number; y: number };

function rayPoints(cx: number, cy: number, inner: number, outer: number, count = 8): Array<[Point, Point]> {
  return Array.from({ length: count }, (_, index) => {
    const angle = (Math.PI * 2 * index) / count;
    const cos = Math.cos(angle);
    const sin = Math.sin(angle);
    return [
      { x: cx + cos * inner, y: cy + sin * inner },
      { x: cx + cos * outer, y: cy + sin * outer },
    ];
  });
}

function round(value: number): number {
  return Math.round(value * 100) / 100;
}

function Sun({ cx, cy, radius, rayInner, rayOuter }: { cx: number; cy: number; radius: number; rayInner: number; rayOuter: number }) {
  return (
    <g>
      {rayPoints(cx, cy, rayInner, rayOuter).map(([from, to], index) => (
        <line
          key={index}
          x1={round(from.x)}
          y1={round(from.y)}
          x2={round(to.x)}
          y2={round(to.y)}
          stroke={SUN_FILL}
          strokeWidth={4.2}
          strokeLinecap="round"
        />
      ))}
      <circle cx={cx} cy={cy} r={radius} fill={SUN_FILL} stroke={SUN_STROKE} strokeWidth={2.6} />
    </g>
  );
}

/** 夜间晴：用 mask 挖出弯月，避免依赖背景色。 */
function Moon({ maskId }: { maskId: string }) {
  return (
    <g>
      <mask id={maskId} maskUnits="userSpaceOnUse" x="0" y="0" width="64" height="64">
        <rect width="64" height="64" fill="#000000" />
        <circle cx="31" cy="32" r="17" fill="#FFFFFF" />
        <circle cx="40" cy="25.5" r="15" fill="#000000" />
      </mask>
      <circle cx="31" cy="32" r="17" fill={SUN_FILL} stroke={SUN_STROKE} strokeWidth={2.4} mask={`url(#${maskId})`} />
      <circle cx="13.5" cy="15" r="1.7" fill={SUN_FILL} opacity={0.85} />
      <circle cx="52" cy="45" r="1.4" fill={SUN_FILL} opacity={0.7} />
    </g>
  );
}

function Cloud({ transform, fill = CLOUD_FILL, stroke = CLOUD_STROKE, strokeWidth = 3.4 }: { transform?: string; fill?: string; stroke?: string; strokeWidth?: number }) {
  return (
    <path
      d={CLOUD_PATH}
      transform={transform}
      fill={fill}
      stroke={stroke}
      strokeWidth={strokeWidth}
      strokeLinejoin="round"
      strokeLinecap="round"
    />
  );
}

/** 雨：云上移，三条短斜雨丝落在下方。 */
function RainIcon() {
  return (
    <g>
      <Cloud transform="translate(0 -7)" />
      <g stroke={RAIN_COLOR} strokeWidth={4} strokeLinecap="round">
        <line x1={21} y1={46} x2={17.5} y2={57} />
        <line x1={32} y1={46} x2={28.5} y2={57} />
        <line x1={43} y1={46} x2={39.5} y2={57} />
      </g>
    </g>
  );
}

/** 雪：云下方三片雪花，白色平涂 + #BFE3F2 偏移阴影。 */
function SnowIcon() {
  const flakes = [
    { cx: 20, cy: 50 },
    { cx: 32, cy: 55 },
    { cx: 44, cy: 49 },
  ];
  return (
    <g>
      <Cloud transform="translate(0 -7)" />
      {flakes.map((flake) => (
        <g key={`${flake.cx}-${flake.cy}`}>
          <circle cx={flake.cx} cy={flake.cy + 1.8} r={3.6} fill="#BFE3F2" />
          <circle cx={flake.cx} cy={flake.cy} r={3.6} fill="#FFFFFF" stroke="#BFE3F2" strokeWidth={2.2} />
        </g>
      ))}
    </g>
  );
}

/** 雾：云下三条圆头雾带。 */
function MistIcon() {
  return (
    <g>
      <Cloud transform="translate(0 -9)" />
      <g stroke={MIST_COLOR} strokeWidth={4} strokeLinecap="round" fill="none">
        <path d="M13 44 C19 40.5 25 47.5 31 44 C37 40.5 43 47.5 49 44" />
        <path d="M18 52 C23 49 27 55 32 52 C37 49 41 55 46 52" />
        <path d="M21 60 C25 57.5 29 62 33 60 C37 57.5 41 62 45 60" />
      </g>
    </g>
  );
}

/** 雷暴：云 + 金色闪电。 */
function ThunderIcon() {
  return (
    <g>
      <Cloud transform="translate(0 -7)" />
      <polygon
        points="35,28 25,42 32,42 28,56 44,38 36,38 40,28"
        fill={SUN_FILL}
        stroke={BOLT_STROKE}
        strokeWidth={2.6}
        strokeLinejoin="round"
      />
    </g>
  );
}

export function WeatherIcon({ kind, size = 72, isDay = true, title, className }: WeatherIconProps) {
  const maskId = `wx-moon-${useId().replace(/[^a-zA-Z0-9_-]/g, "")}`;
  const labelled = Boolean(title);

  let artwork: JSX.Element;
  switch (kind) {
    case "clear":
      artwork = isDay ? <Sun cx={32} cy={32} radius={12.5} rayInner={17.5} rayOuter={23.5} /> : <Moon maskId={maskId} />;
      break;
    case "partly":
      artwork = (
        <g>
          {isDay ? (
            <Sun cx={43} cy={21} radius={10} rayInner={14} rayOuter={18.5} />
          ) : (
            <Moon maskId={maskId} />
          )}
          <Cloud transform="translate(-3 6)" />
        </g>
      );
      break;
    case "overcast":
      artwork = (
        <g>
          <Cloud transform="translate(12 -12) scale(0.74)" fill="#DCE7EF" stroke="#7FA6BE" strokeWidth={3.2} />
          <Cloud transform="translate(0 5)" />
        </g>
      );
      break;
    case "rain":
      artwork = <RainIcon />;
      break;
    case "snow":
      artwork = <SnowIcon />;
      break;
    case "mist":
      artwork = <MistIcon />;
      break;
    case "thunder":
      artwork = <ThunderIcon />;
      break;
    default:
      artwork = (
        <g>
          <Cloud fill="#F4EFE6" stroke="#8A958C" strokeWidth={3.2} />
          <text x={33.5} y={39} textAnchor="middle" fontSize={23} fontWeight={700} fill="#55635A">
            ?
          </text>
        </g>
      );
      break;
  }

  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox="0 0 64 64"
      role={labelled ? "img" : undefined}
      aria-label={title}
      aria-hidden={labelled ? undefined : true}
      focusable="false"
    >
      {title ? <title>{title}</title> : null}
      {artwork}
    </svg>
  );
}
