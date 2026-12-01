import { useCallback, useEffect, useMemo, useState } from "react";
import {
  DEFAULT_CITY_ID,
  fetchCityWeather,
  fetchNingxiaWeather,
  formatWeatherUpdatedAt,
  ningxiaCityOf,
  readWeatherCache,
  weatherKindInfo,
  type NingxiaCity,
  type WeatherKindOrUnknown,
  type WeatherSnapshot,
} from "../../api/weather";

/** 天气卡取数结果；字段命名贴合卡片展示，避免组件再解析快照。 */
export type UseNingxiaWeatherResult = {
  /** 7 类天气（含 unknown），直接喂给 WeatherIcon / WeatherOverlay。 */
  kind: WeatherKindOrUnknown;
  kindLabel: string;
  /** 取整后的摄氏温度；无数据时为 null。 */
  temperatureC: number | null;
  city: NingxiaCity;
  daily: WeatherSnapshot["daily"];
  updatedAt: number | null;
  /** 「更新 HH:mm」/「尚未更新」。 */
  updatedLabel: string;
  snapshot: WeatherSnapshot | null;
  /** 只有“手上完全没有可展示数据”时才为 true；命中 10 分钟缓存不会闪骨架屏。 */
  loading: boolean;
  error: string | null;
  /** 跳过缓存强制刷新，卡片可挂刷新按钮。 */
  refresh: () => void;
};

const WEATHER_ERROR_MESSAGE = "天气获取失败，请稍后重试";

/**
 * 宁夏某市天气 hook。
 *
 * 取数口径：先读 10 分钟内存缓存保证首屏立即有内容，再请求 Open-Meteo；
 * 请求失败返回 null，此时保留上一次成功快照（若存在），只把 error 暴露给卡片做弱提示。
 * 组件卸载或 cityId 切换时中止请求，避免过期响应回填。
 *
 * 任意城市（省会）版本：地区库切到别的省份时，首页天气卡与地图天气层按该省省会取数。
 */
export function useCityWeather(place: NingxiaCity): UseNingxiaWeatherResult {
  const city = place;
  const [snapshot, setSnapshot] = useState<WeatherSnapshot | null>(() => readWeatherCache(city.id, Date.now()));
  const [loading, setLoading] = useState(() => readWeatherCache(city.id, Date.now()) === null);
  const [error, setError] = useState<string | null>(null);
  const [refreshToken, setRefreshToken] = useState(0);

  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();
    const cached = readWeatherCache(city.id, Date.now());
    if (cached) {
      setSnapshot(cached);
      setLoading(false);
    } else {
      setSnapshot(null);
      setLoading(true);
    }
    setError(null);
    // 首次挂载走缓存；手动 refresh 才强制穿透缓存。
    const force = refreshToken > 0;
    void fetchCityWeather(city, { signal: controller.signal, force }).then((next) => {
      if (cancelled) return;
      if (next) {
        setSnapshot(next);
        setError(null);
      } else if (!controller.signal.aborted) {
        setError(WEATHER_ERROR_MESSAGE);
      }
      setLoading(false);
    });
    return () => {
      cancelled = true;
      controller.abort();
    };
    // 依赖原始坐标而不是对象引用：省会对象每次渲染都可能是新实例，避免无谓重取。
  }, [city.id, city.latitude, city.longitude, refreshToken]);

  const refresh = useCallback(() => {
    setRefreshToken((token) => token + 1);
  }, []);

  const kind = snapshot?.kind ?? "unknown";
  const kindInfo = weatherKindInfo(kind);
  const updatedAt = snapshot?.updatedAt ?? null;

  return {
    kind,
    kindLabel: kindInfo.label,
    temperatureC: snapshot ? Math.round(snapshot.temperatureC) : null,
    city,
    daily: snapshot?.daily ?? [],
    updatedAt,
    updatedLabel: formatWeatherUpdatedAt(updatedAt),
    snapshot,
    loading,
    error,
    refresh,
  };
}

/** 宁夏某市天气：`useCityWeather` 的宁夏特化。 */
export function useNingxiaWeather(cityId: string = DEFAULT_CITY_ID): UseNingxiaWeatherResult {
  const city = useMemo(() => ningxiaCityOf(cityId), [cityId]);
  return useCityWeather(city);
}