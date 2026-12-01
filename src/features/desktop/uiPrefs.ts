/** 浏览器侧 UI 偏好（G-07 白名单：仅主题/动效/首启/提示音，不含 token/业务 ID）。 */

const KEY = "grok-ui.ui-prefs";

export type UiPrefs = {
  dark: boolean;
  motion: boolean;
  firstRunDone: boolean;
  motionMode: "full" | "transition";
  /** 一级告警提示音；浏览器自动播放策略要求先有用户手势，关掉后完全静音。 */
  alarmSound: boolean;
};

/** 默认浅色：现场主要用浅色底投影/打印，深色仅作可选第二主题。 */
const defaults: UiPrefs = { dark: false, motion: true, firstRunDone: false, motionMode: "full", alarmSound: true };

const ALLOWED: (keyof UiPrefs)[] = ["dark", "motion", "firstRunDone", "alarmSound"];

function pickWhitelist(raw: unknown): Partial<UiPrefs> {
  if (!raw || typeof raw !== "object") return {};
  const source = raw as Record<string, unknown>;
  const out: Partial<UiPrefs> = {};
  for (const key of ALLOWED) {
    if (typeof source[key] === "boolean" && key !== "motionMode") out[key] = source[key] as boolean;
  }
  if (source.motionMode === "full" || source.motionMode === "transition") out.motionMode = source.motionMode;
  return out;
}

/** 偏好结构版本；升级时把主题迁回浅色（v3 起以浅色为主，深色可选）。 */
const SCHEMA = 3;

export function readUiPrefs(): UiPrefs {
  try {
    const raw = localStorage.getItem(KEY);
    if (!raw) return { ...defaults };
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const prefs = { ...defaults, ...pickWhitelist(parsed) };
    if (parsed.schema !== SCHEMA) {
      const migrated: UiPrefs = { ...prefs, dark: false };
      localStorage.setItem(KEY, JSON.stringify({ ...migrated, schema: SCHEMA }));
      return migrated;
    }
    return prefs;
  } catch {
    return { ...defaults };
  }
}

export function writeUiPrefs(patch: Partial<UiPrefs>) {
  const safe = pickWhitelist(patch);
  const next: UiPrefs = { ...readUiPrefs(), ...safe };
  localStorage.setItem(KEY, JSON.stringify({ ...next, schema: SCHEMA }));
  return next;
}
