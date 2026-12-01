/**
 * 宁夏天气接入层（Open-Meteo，免费、无需 key、支持 CORS）。
 *
 * 设计约束（docs/design/ningxia-ui-v1.md 第 6 节）：
 * - WMO weather_code 归并成 7 类画风：clear / partly / overcast / rain / snow / mist / thunder；
 * - 请求超时 8s，失败一律降级为 null（由调用方保留上次数据、展示「暂不可用」）；
 * - 内存缓存 10 分钟，命中缓存不再发请求；同一城市的并发请求合并成一次。
 *
 * 本文件是纯 TS（不依赖 DOM 与 React），所有解析/映射/缓存逻辑都可单测。
 */

export const WEATHER_KINDS = ["clear", "partly", "overcast", "rain", "snow", "mist", "thunder"] as const;
export type WeatherKind = (typeof WEATHER_KINDS)[number];
/** 7 类之外的 WMO code（含接口缺字段）归到 unknown，由界面走占位。 */
export type WeatherKindOrUnknown = WeatherKind | "unknown";

export const WEATHER_CACHE_TTL_MS = 10 * 60_000;
export const WEATHER_TIMEOUT_MS = 8_000;

export type NingxiaCity = {
  readonly id: string;
  readonly name: string;
  readonly latitude: number;
  readonly longitude: number;
};

/** 宁夏 5 市坐标（与题面实测值一致，勿随意改动精度）。 */
export const NINGXIA_CITIES: readonly NingxiaCity[] = [
  { id: "yinchuan", name: "银川", latitude: 38.4872, longitude: 106.2309 },
  { id: "shizuishan", name: "石嘴山", latitude: 38.9841, longitude: 106.3844 },
  { id: "wuzhong", name: "吴忠", latitude: 37.9866, longitude: 106.1989 },
  { id: "guyuan", name: "固原", latitude: 36.0158, longitude: 106.2426 },
  { id: "zhongwei", name: "中卫", latitude: 37.5149, longitude: 105.1896 },
];

export const DEFAULT_CITY_ID = "yinchuan";

export function ningxiaCityOf(cityId?: string | null): NingxiaCity {
  return NINGXIA_CITIES.find((city) => city.id === cityId) ?? NINGXIA_CITIES[0];
}

/**
 * WMO weather_code → 7 类。只认 Open-Meteo 实际会返回的整数 code；
 * 其余（4–44、46–47、50–58 之外的未定义值、非整数、null）一律 unknown。
 */
const KIND_BY_WMO_CODE: Readonly<Record<number, WeatherKind>> = {
  0: "clear",
  1: "partly",
  2: "partly",
  3: "overcast",
  45: "mist",
  48: "mist",
  51: "rain",
  53: "rain",
  55: "rain",
  56: "rain",
  57: "rain",
  61: "rain",
  63: "rain",
  65: "rain",
  66: "rain",
  67: "rain",
  71: "snow",
  73: "snow",
  75: "snow",
  77: "snow",
  80: "rain",
  81: "rain",
  82: "rain",
  85: "snow",
  86: "snow",
  95: "thunder",
  96: "thunder",
  99: "thunder",
};

export function weatherKindOf(code: unknown): WeatherKindOrUnknown {
  if (typeof code !== "number" || !Number.isInteger(code)) return "unknown";
  return KIND_BY_WMO_CODE[code] ?? "unknown";
}

export type WeatherKindInfo = {
  /** 卡片上的短标签，如「阴」。 */
  label: string;
  /** 设计文档第 6 节的完整类型名，如「毛毛雨/小雨」。 */
  fullLabel: string;
  /** 画风说明（图例/tooltip 用）。 */
  scene: string;
  /** 该类型的主强调色，与 WeatherIcon / 天气氛围层共用。 */
  accent: string;
};

const KIND_INFO: Readonly<Record<WeatherKindOrUnknown, WeatherKindInfo>> = {
  clear: { label: "晴", fullLabel: "晴", scene: "金色太阳 + 放射光", accent: "#FFC34D" },
  partly: { label: "多云", fullLabel: "多云/少云", scene: "太阳半遮 + 两朵云", accent: "#FFC34D" },
  overcast: { label: "阴", fullLabel: "阴", scene: "厚云层、低饱和灰蓝云", accent: "#8FA8B8" },
  rain: { label: "小雨", fullLabel: "毛毛雨/小雨", scene: "斜向青蓝雨丝 + 水洼涟漪", accent: "#1DB8C9" },
  snow: { label: "雪", fullLabel: "雪", scene: "白色六角雪花 + 雪堆", accent: "#BFE3F2" },
  mist: { label: "雾", fullLabel: "雾/霾", scene: "半透明灰雾带、地平线柔化", accent: "#A7B8C2" },
  thunder: { label: "雷暴", fullLabel: "雷暴", scene: "云 + 金色闪电", accent: "#FFC34D" },
  unknown: { label: "未知", fullLabel: "未知天气", scene: "暂无天气数据", accent: "#8A958C" },
};

export function weatherKindInfo(kind: WeatherKindOrUnknown): WeatherKindInfo {
  return KIND_INFO[kind] ?? KIND_INFO.unknown;
}

export type DailyForecast = {
  /** 接口 time 里的日期，如 "2026-11-12"。 */
  date: string;
  code: number;
  kind: WeatherKindOrUnknown;
  highC: number;
  lowC: number;
};

export type WeatherSnapshot = {
  city: NingxiaCity;
  kind: WeatherKindOrUnknown;
  code: number;
  temperatureC: number;
  humidityPct: number | null;
  windSpeedKph: number | null;
  isDay: boolean;
  /** 接口返回的观测时刻（当地时间字符串，可能缺）。 */
  observedAt: string | null;
  /** 请求完成时的本地毫秒时刻，卡片「更新 HH:mm」用它。 */
  updatedAt: number;
  /** 未来 3 日趋势，最多 3 条，接口解析不出的日子直接丢弃。 */
  daily: readonly DailyForecast[];
};

export function buildWeatherUrl(city: NingxiaCity): string {
  const params = new URLSearchParams({
    latitude: String(city.latitude),
    longitude: String(city.longitude),
    current: "temperature_2m,relative_humidity_2m,weather_code,wind_speed_10m,is_day",
    daily: "weather_code,temperature_2m_max,temperature_2m_min",
    forecast_days: "3",
    timezone: "Asia/Shanghai",
  });
  return `https://api.open-meteo.com/v1/forecast?${params.toString()}`;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function optionalString(value: unknown): string | null {
  return typeof value === "string" && value.length > 0 ? value : null;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseDaily(daily: unknown): DailyForecast[] {
  if (!isRecord(daily)) return [];
  const times = daily.time;
  const codes = daily.weather_code;
  const highs = daily.temperature_2m_max;
  const lows = daily.temperature_2m_min;
  if (!Array.isArray(times) || !Array.isArray(codes) || !Array.isArray(highs) || !Array.isArray(lows)) return [];
  const length = Math.min(times.length, codes.length, highs.length, lows.length, 3);
  const result: DailyForecast[] = [];
  for (let index = 0; index < length; index += 1) {
    const date = times[index];
    const code = codes[index];
    const highC = finiteNumber(highs[index]);
    const lowC = finiteNumber(lows[index]);
    if (typeof date !== "string" || date.length === 0) continue;
    if (typeof code !== "number" || !Number.isInteger(code)) continue;
    if (highC === null || lowC === null) continue;
    result.push({ date, code, kind: weatherKindOf(code), highC, lowC });
  }
  return result;
}

/**
 * 解析 Open-Meteo forecast 响应。结构不完整（尤其实时温度/天气码）时返回 null，
 * 让上层走降级；只有每日趋势残缺时容忍——实时信息仍然可展示。
 */
export function parseOpenMeteoForecast(payload: unknown, city: NingxiaCity, updatedAt: number): WeatherSnapshot | null {
  if (!isRecord(payload)) return null;
  const current = payload.current;
  if (!isRecord(current)) return null;
  const temperatureC = finiteNumber(current.temperature_2m);
  const code = current.weather_code;
  if (temperatureC === null || typeof code !== "number" || !Number.isInteger(code)) return null;
  const humidity = finiteNumber(current.relative_humidity_2m);
  const wind = finiteNumber(current.wind_speed_10m);
  return {
    city,
    kind: weatherKindOf(code),
    code,
    temperatureC,
    humidityPct: humidity,
    windSpeedKph: wind,
    isDay: current.is_day !== 0,
    observedAt: optionalString(current.time),
    updatedAt,
    daily: parseDaily(payload.daily),
  };
}

// ---------------------------------------------------------------------------
// 内存缓存：只按城市缓存；命中条件 = 现在 − 写入时刻 ≤ ttl。
// ---------------------------------------------------------------------------

type CacheEntry = { snapshot: WeatherSnapshot; storedAt: number };

const cache = new Map<string, CacheEntry>();

export function resetWeatherCache(): void {
  cache.clear();
  inFlight.clear();
}

/** 命中新鲜缓存则返回快照，否则 null（与 React 无关，便于单测注入 now）。 */
export function readWeatherCache(cityId: string | undefined, now: number, ttlMs = WEATHER_CACHE_TTL_MS): WeatherSnapshot | null {
  const entry = cache.get(ningxiaCityOf(cityId).id);
  if (!entry) return null;
  if (!Number.isFinite(now) || now < entry.storedAt) return null;
  return now - entry.storedAt <= ttlMs ? entry.snapshot : null;
}

export function writeWeatherCache(snapshot: WeatherSnapshot, now: number): void {
  cache.set(snapshot.city.id, { snapshot, storedAt: now });
}

/** 只读缓存长度，测试与排障用。 */
export function weatherCacheSize(): number {
  return cache.size;
}

type WeatherFetchLike = (url: string, init?: { signal?: AbortSignal }) => Promise<{
  ok: boolean;
  status: number;
  json: () => Promise<unknown>;
}>;

export type FetchNingxiaWeatherOptions = {
  /** 注入时钟（单测用），默认 Date.now。 */
  now?: () => number;
  /** 注入 fetch（单测用），默认全局 fetch。 */
  fetchImpl?: WeatherFetchLike;
  timeoutMs?: number;
  ttlMs?: number;
  /** true 时跳过缓存读，仍会写缓存（手动刷新/定时刷新用）。 */
  force?: boolean;
  /** 外部取消信号（组件卸载）。 */
  signal?: AbortSignal;
};

const inFlight = new Map<string, Promise<WeatherSnapshot | null>>();

async function requestWeather(
  city: NingxiaCity,
  options: FetchNingxiaWeatherOptions,
): Promise<WeatherSnapshot | null> {
  const now = options.now ?? Date.now;
  const timeoutMs = options.timeoutMs ?? WEATHER_TIMEOUT_MS;
  const fetchImpl = options.fetchImpl ?? (globalThis.fetch as WeatherFetchLike | undefined);
  if (!fetchImpl) return null;
  if (options.signal?.aborted) return null;
  const controller = new AbortController();
  const onAbort = () => controller.abort();
  options.signal?.addEventListener("abort", onAbort, { once: true });
  // 超时用显式 handle，确保成功后立刻清掉定时器，否则单测/进程会被悬挂的 timer 拖住。
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      controller.abort();
      reject(new Error("weather request timeout"));
    }, timeoutMs);
  });
  try {
    const response = await Promise.race([fetchImpl(buildWeatherUrl(city), { signal: controller.signal }), timeout]);
    if (!response.ok) return null;
    const payload: unknown = await response.json();
    const updatedAt = now();
    const snapshot = parseOpenMeteoForecast(payload, city, updatedAt);
    if (!snapshot) return null;
    writeWeatherCache(snapshot, updatedAt);
    return snapshot;
  } catch {
    return null;
  } finally {
    if (timer !== undefined) clearTimeout(timer);
    options.signal?.removeEventListener("abort", onAbort);
  }
}

/**
 * 拉取宁夏某市实时 + 3 日天气。
 *
 * 降级策略：超时（默认 8s）、网络错误、HTTP 非 2xx、响应结构不可信 → 一律返回 null；
 * 10 分钟内的缓存命中直接返回缓存，不发请求；同城并发请求合并为一次。
 */
export async function fetchNingxiaWeather(
  cityId?: string,
  options: FetchNingxiaWeatherOptions = {},
): Promise<WeatherSnapshot | null> {
  return fetchCityWeather(ningxiaCityOf(cityId), options);
}

/** 任意城市（省会用）取天气，缓存与并发合并按 city.id 区分。 */
export async function fetchCityWeather(
  city: NingxiaCity,
  options: FetchNingxiaWeatherOptions = {},
): Promise<WeatherSnapshot | null> {
  const now = options.now ?? Date.now;
  const ttlMs = options.ttlMs ?? WEATHER_CACHE_TTL_MS;
  if (!options.force) {
    const cached = readWeatherCache(city.id, now(), ttlMs);
    if (cached) return cached;
  }
  const pending = inFlight.get(city.id);
  if (pending && !options.force) return pending;
  const task = requestWeather(city, options).finally(() => {
    inFlight.delete(city.id);
  });
  inFlight.set(city.id, task);
  return task;
}

/** 省份 → 城市坐标（省会），用于按地区库省份取天气。 */
export function provinceCity(province: { code: string; capital: string; latitude: number; longitude: number }): NingxiaCity {
  return { id: province.code, name: province.capital, latitude: province.latitude, longitude: province.longitude };
}


// ---------------------------------------------------------------------------
// 展示用纯函数：卡片右下的「更新 HH:mm」与 3 日趋势微缩条。
// ---------------------------------------------------------------------------

function pad2(value: number): string {
  return value < 10 ? `0${value}` : String(value);
}

/** 本地时刻 →「更新 HH:mm」；时间不可用时返回「尚未更新」。 */
export function formatWeatherUpdatedAt(updatedAt: number | null | undefined): string {
  if (typeof updatedAt !== "number" || !Number.isFinite(updatedAt)) return "尚未更新";
  const date = new Date(updatedAt);
  return `更新 ${pad2(date.getHours())}:${pad2(date.getMinutes())}`;
}

export type DailyTrendBar = {
  date: string;
  kind: WeatherKindOrUnknown;
  highC: number;
  lowC: number;
  /** 在 3 日总温区里的相对位置（0–100），用于微缩条上/下沿。 */
  highPct: number;
  lowPct: number;
  /** 「今日 / 明日 / 后天」。 */
  slotLabel: string;
};

const DAY_SLOT_LABELS = ["今日", "明日", "后天"] as const;

export function dailyTrendBars(daily: readonly DailyForecast[]): DailyTrendBar[] {
  if (daily.length === 0) return [];
  const highs = daily.map((day) => day.highC);
  const lows = daily.map((day) => day.lowC);
  const max = Math.max(...highs);
  const min = Math.min(...lows);
  const span = max - min;
  const toPct = (value: number) => (span <= 0 ? 50 : ((value - min) / span) * 100);
  return daily.map((day, index) => ({
    date: day.date,
    kind: day.kind,
    highC: day.highC,
    lowC: day.lowC,
    highPct: toPct(day.highC),
    lowPct: toPct(day.lowC),
    slotLabel: DAY_SLOT_LABELS[index] ?? `第${index + 1}日`,
  }));
}
