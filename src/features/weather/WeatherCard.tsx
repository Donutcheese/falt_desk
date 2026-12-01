import { useMemo, type CSSProperties } from "react";
import {
  DEFAULT_CITY_ID,
  dailyTrendBars,
  formatWeatherUpdatedAt,
  ningxiaCityOf,
  provinceCity,
  weatherKindInfo,
  type NingxiaCity,
  type WeatherKindOrUnknown,
  type WeatherSnapshot,
} from "../../api/weather";
import { WeatherIcon } from "./WeatherIcon";
import { useCityWeather } from "./useNingxiaWeather";
import { useCurrentRegion } from "../shared/useCurrentRegion.ts";
import "./weather.css";

export type WeatherCardViewProps = {
  /** 快照为空且 loading=false 时展示降级态。 */
  snapshot?: WeatherSnapshot | null;
  city?: NingxiaCity;
  loading?: boolean;
  error?: string | null;
  className?: string;
};

function joinClassNames(...names: Array<string | false | null | undefined>): string {
  return names.filter(Boolean).join(" ");
}

type TrendProps = { snapshot: WeatherSnapshot };

/** 3 日趋势微缩条：每天一根竖条表示低温→高温区间，槽位标签为今日/明日/后天。 */
function TrendBars({ snapshot }: TrendProps) {
  const bars = dailyTrendBars(snapshot.daily);
  if (bars.length === 0) {
    return <div className="nx-weather-trend nx-weather-trend--empty">未来三日暂无数据</div>;
  }
  return (
    <div className="nx-weather-trend" aria-label="未来三日气温趋势">
      {bars.map((bar) => {
        const label = `${bar.slotLabel} ${weatherKindInfo(bar.kind).label} ${Math.round(bar.lowC)}° ~ ${Math.round(bar.highC)}°`;
        return (
          <div key={bar.date} className="nx-weather-trend__col" title={label}>
            <span className="nx-weather-trend__track" aria-hidden="true">
              <span
                className="nx-weather-trend__range"
                style={{
                  bottom: `${bar.lowPct}%`,
                  height: `${Math.max(bar.highPct - bar.lowPct, 6)}%`,
                  background: weatherKindInfo(bar.kind).accent,
                }}
              />
            </span>
            <span className="nx-weather-trend__slot">{bar.slotLabel}</span>
          </div>
        );
      })}
    </div>
  );
}

function ConditionChip({ kind }: { kind: WeatherKindOrUnknown }) {
  const info = weatherKindInfo(kind);
  return (
    <span className="nx-weather-card__chip" style={{ "--wx-accent": info.accent } as CSSProperties}>
      <span className="nx-weather-card__chip-dot" aria-hidden="true" />
      {info.label}
    </span>
  );
}

function WeatherMeta({ snapshot }: TrendProps) {
  const parts: string[] = [];
  if (snapshot.humidityPct !== null) parts.push(`湿度 ${Math.round(snapshot.humidityPct)}%`);
  if (snapshot.windSpeedKph !== null) parts.push(`风速 ${Math.round(snapshot.windSpeedKph)} km/h`);
  return <span className="nx-weather-card__meta">{parts.join(" · ")}</span>;
}

/**
 * 纯展示层：预览页/截图可以直接注入合成快照，不触发网络。
 * 数据通过 `WeatherCard` 容器 + `useNingxiaWeather` 注入。
 */
export function WeatherCardView({ snapshot = null, city = ningxiaCityOf(DEFAULT_CITY_ID), loading = false, error = null, className }: WeatherCardViewProps) {
  const state = loading ? "loading" : snapshot ? "ready" : "error";
  const kind = snapshot?.kind ?? "unknown";
  const accent = weatherKindInfo(kind).accent;

  return (
    <section
      className={joinClassNames("nx-weather-card", className)}
      style={{ "--wx-accent": accent } as CSSProperties}
      data-kind={kind}
      data-state={state}
      aria-label={`${city.name}天气`}
      aria-busy={loading || undefined}
    >
      <header className="nx-weather-card__head">
        <h4 className="nx-weather-card__city">{city.name}</h4>
        {loading ? (
          <span className="nx-weather-card__chip nx-weather-skeleton">天气</span>
        ) : snapshot ? (
          <ConditionChip kind={kind} />
        ) : (
          <span className="nx-weather-card__chip nx-weather-card__chip--muted">天气</span>
        )}
      </header>

      {loading ? (
        <div className="nx-weather-card__body" aria-hidden="true">
          <span className="nx-weather-skeleton nx-weather-skeleton--icon" />
          <span className="nx-weather-skeleton nx-weather-skeleton--temp" />
          <span className="nx-weather-skeleton nx-weather-skeleton--trend" />
        </div>
      ) : snapshot ? (
        <div className="nx-weather-card__body">
          <WeatherIcon
            kind={kind}
            isDay={snapshot.isDay}
            size={62}
            className="nx-weather-card__icon"
            title={`${city.name}${weatherKindInfo(kind).label}`}
          />
          <div className="nx-weather-card__temp">
            <span className="nx-weather-card__temp-num">{Math.round(snapshot.temperatureC)}</span>
            <span className="nx-weather-card__temp-unit">°C</span>
          </div>
          <TrendBars snapshot={snapshot} />
        </div>
      ) : (
        <div className="nx-weather-card__body nx-weather-card__body--error">
          <WeatherIcon kind="unknown" size={56} className="nx-weather-card__icon" />
          <div className="nx-weather-card__temp">
            <span className="nx-weather-card__temp-num nx-weather-card__temp-num--muted">—</span>
            <span className="nx-weather-card__temp-unit">°C</span>
          </div>
          <p className="nx-weather-card__error">{error ?? "天气暂不可用"}</p>
        </div>
      )}

      <footer className="nx-weather-card__foot">
        {snapshot ? <WeatherMeta snapshot={snapshot} /> : <span className="nx-weather-card__meta">{loading ? "正在获取气象数据" : "稍后自动重试"}</span>}
        <span className="nx-weather-card__updated">{formatWeatherUpdatedAt(snapshot?.updatedAt ?? null)}</span>
      </footer>
    </section>
  );
}

export type WeatherCardProps = {
  cityId?: string;
  className?: string;
};

/**
 * 首页 HUD 天气卡：自带取数、缓存与降级，尺寸对齐右列 KPI 卡。
 *
 * 地区库切到哪个省，天气就跟到哪个省的省会（默认宁夏银川）。
 */
export function WeatherCard({ cityId, className }: WeatherCardProps) {
  const { province } = useCurrentRegion();
  const place = useMemo(() => {
    if (cityId) return ningxiaCityOf(cityId);
    return province ? provinceCity(province) : ningxiaCityOf(DEFAULT_CITY_ID);
  }, [cityId, province]);
  const weather = useCityWeather(place);
  return (
    <WeatherCardView
      snapshot={weather.snapshot}
      city={weather.city}
      loading={weather.loading}
      error={weather.error}
      className={joinClassNames("nx-weather-card--hud", className)}
    />
  );
}
