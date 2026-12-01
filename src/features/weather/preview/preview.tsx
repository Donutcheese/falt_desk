import { createRoot } from "react-dom/client";
import { NINGXIA_CITIES, WEATHER_KINDS, weatherKindInfo, type DailyForecast, type WeatherKind, type WeatherKindOrUnknown, type WeatherSnapshot } from "../../../api/weather";
import { WeatherOverlay } from "../../ningxia-map/weather/WeatherOverlay";
import { WeatherCardView } from "../WeatherCard";
import "./preview.css";

/** 预览用固定时刻，保证截图里「更新 HH:mm」稳定。 */
const UPDATED_AT = new Date(2026, 10, 12, 16, 54).getTime();
const CITY = NINGXIA_CITIES[0];

const CODE_BY_KIND: Record<WeatherKindOrUnknown, number> = {
  clear: 0,
  partly: 1,
  overcast: 3,
  rain: 61,
  snow: 71,
  mist: 45,
  thunder: 95,
  unknown: 100,
};

const TEMP_BY_KIND: Record<WeatherKind, number> = {
  clear: 10.3,
  partly: 12.6,
  overcast: 8.4,
  rain: 7.1,
  snow: -2.4,
  mist: 4.8,
  thunder: 15.2,
};

const DAILY_KINDS: Record<WeatherKindOrUnknown, [WeatherKindOrUnknown, WeatherKindOrUnknown, WeatherKindOrUnknown]> = {
  clear: ["clear", "partly", "clear"],
  partly: ["partly", "overcast", "clear"],
  overcast: ["overcast", "rain", "partly"],
  rain: ["rain", "overcast", "partly"],
  snow: ["snow", "overcast", "snow"],
  mist: ["mist", "partly", "clear"],
  thunder: ["thunder", "rain", "partly"],
  unknown: ["unknown", "partly", "clear"],
};

const DATES = ["2026-11-12", "2026-11-13", "2026-11-14"];

function dailyFor(kind: WeatherKindOrUnknown, highC: number, lowC: number): DailyForecast[] {
  return DAILY_KINDS[kind].map((dayKind, index) => ({
    date: DATES[index],
    code: CODE_BY_KIND[dayKind],
    kind: dayKind,
    highC: highC + [0, -2, 1][index],
    lowC: lowC + [0, -1, -2][index],
  }));
}

function snapshotFor(kind: WeatherKind, isDay = true): WeatherSnapshot {
  const temperatureC = TEMP_BY_KIND[kind];
  return {
    city: CITY,
    kind,
    code: CODE_BY_KIND[kind],
    temperatureC,
    humidityPct: kind === "rain" ? 82 : kind === "mist" ? 91 : 41,
    windSpeedKph: kind === "thunder" ? 24.6 : 6.7,
    isDay,
    observedAt: "2026-11-12T16:45",
    updatedAt: UPDATED_AT,
    daily: dailyFor(kind, Math.round(temperatureC) + 3, Math.round(temperatureC) - 6),
  };
}

type CardCase = { key: string; caption: string; snapshot?: WeatherSnapshot | null; loading?: boolean; error?: string | null };

const CARD_CASES: CardCase[] = [
  ...WEATHER_KINDS.map((kind) => ({ key: kind, caption: `${weatherKindInfo(kind).label} ${kind} · code ${CODE_BY_KIND[kind]}`, snapshot: snapshotFor(kind) })),
  { key: "clear-night", caption: "晴（夜间变体）· isDay=false", snapshot: snapshotFor("clear", false) },
  { key: "loading", caption: "加载态 · 骨架屏", loading: true },
  { key: "error", caption: "降级态 · 请求失败", snapshot: null, error: "天气获取失败，请稍后重试" },
];

const OVERLAY_CASES = WEATHER_KINDS.map((kind) => ({
  kind,
  title: weatherKindInfo(kind).label,
  scene: weatherKindInfo(kind).scene,
}));

function CardsView() {
  return (
    <div className="preview preview--cards">
      <header className="preview__head">
        <p className="preview__eyebrow">NINGXIA WEATHER · UI PREVIEW</p>
        <h1 className="preview__title">天气卡 · 7 类天气与降级态</h1>
        <p className="preview__sub">数据形状取自 Open-Meteo 实时 + 3 日接口；图标为纯 SVG 厚描边平涂，无第三方图标库。</p>
      </header>
      <div className="preview__grid">
        {CARD_CASES.map((item) => (
          <figure className="preview__cell" key={item.key}>
            <WeatherCardView snapshot={item.snapshot ?? null} loading={item.loading} error={item.error} />
            <figcaption className="preview__caption">{item.caption}</figcaption>
          </figure>
        ))}
      </div>
    </div>
  );
}

function OverlaysView() {
  return (
    <div className="preview preview--overlays">
      <header className="preview__head">
        <p className="preview__eyebrow">NINGXIA WEATHER · MAP AMBIENCE</p>
        <h1 className="preview__title">地图天气氛围层 · 7 类</h1>
        <p className="preview__sub">纯 CSS 动画叠加在假地图底图上，模拟地图空白处的天气气氛；不触碰 three.js 场景。</p>
      </header>
      <div className="preview__overlay-grid">
        {OVERLAY_CASES.map((item) => (
          <figure className="preview__tile" key={item.kind} data-kind={item.kind}>
            <span className="preview__tile-map" aria-hidden="true" />
            <WeatherOverlay kind={item.kind} intensity={0.85} />
            <figcaption className="preview__tile-caption">
              <strong>{item.title}</strong>
              <span>{item.scene}</span>
            </figcaption>
          </figure>
        ))}
        <figure className="preview__tile preview__tile--note">
          <div className="preview__note">
            <strong>动画说明</strong>
            <p>晴=暖光晕、多云=两片云影、阴=灰蓝云幕、雨=细密雨丝、雪=飘雪、雾=柔化雾带、雷暴=云幕 + 低频闪光。</p>
            <p>系统开启「减少动态效果」时，全部动画与闪光停止。</p>
          </div>
        </figure>
      </div>
    </div>
  );
}

const view = new URLSearchParams(window.location.search).get("view") === "overlays" ? "overlays" : "cards";
const root = createRoot(document.getElementById("root")!);
root.render(view === "overlays" ? <OverlaysView /> : <CardsView />);
