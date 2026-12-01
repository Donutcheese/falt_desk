/** 一级告警的全局提示：SSE `alarm.changed` 驱动重拉 + 首次出现时提示音 + 应用内横幅。
 *  只读取告警，不提供处置动作；处置仍在「故障记录 → 告警中心」。
 *  - 声音：Web Audio 合成，需要用户手势解锁；开关持久化在 uiPrefs.alarmSound。
 *  - 去重：同一条告警在一个页面生命周期内只响一次，除非它被处置后重新进入未结案。
 *  - 闪烁：尊重 uiPrefs.motion 与 `prefers-reduced-motion`，两者任一关闭都不闪。 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import { subscribeStreamItems, subscribeStreamResync } from "../../state/events-bus.ts";
import { readUiPrefs, writeUiPrefs } from "../desktop/uiPrefs";
import { createCriticalChime, type CriticalChime } from "./criticalChime.ts";
import { alertDigest, pickOpenCritical, unseenAlarmIds, type AlarmLike, type CriticalAlarm } from "./criticalAlerts.ts";

const QUERY = "limit=50&level=critical&active=true&hide_silenced=true";
const DEBOUNCE_MS = 400;

export type CriticalAlertState = {
  alarms: CriticalAlarm[];
  /** 当前要显示的横幅告警（已排除「本次会话不再提示」的条目）。 */
  banner: CriticalAlarm | null;
  /** 会话中实时推送新到达的一级紧急告警弹窗对象（初始为 null，不阻塞启动）。 */
  modalAlarm: CriticalAlarm | null;
  digest: string;
  soundEnabled: boolean;
  flashing: boolean;
  toggleSound: () => void;
  dismiss: (id: number) => void;
  closeModal: () => void;
  openModal: (alarm: CriticalAlarm) => void;
  reload: () => void;
};

export function useCriticalAlerts(): CriticalAlertState {
  const { token, can, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const readable = can("alarms.read");
  const [alarms, setAlarms] = useState<CriticalAlarm[]>([]);
  const [dismissed, setDismissed] = useState<number[]>([]);
  const [modalAlarm, setModalAlarm] = useState<CriticalAlarm | null>(null);
  const [soundEnabled, setSoundEnabled] = useState(() => readUiPrefs().alarmSound);
  const [reducedMotion, setReducedMotion] = useState(() => prefersReducedMotion());
  const [motionPref, setMotionPref] = useState(() => readUiPrefs().motion);
  const seenRef = useRef<Set<number>>(new Set());
  const initializedRef = useRef(false);
  const chimeRef = useRef<CriticalChime | null>(null);
  if (chimeRef.current === null) chimeRef.current = createCriticalChime();

  // 首次用户手势后解锁音频，避免被自动播放策略拦截。
  useEffect(() => {
    const unlock = () => chimeRef.current?.unlock();
    window.addEventListener("pointerdown", unlock, { once: true });
    window.addEventListener("keydown", unlock, { once: true });
    return () => {
      window.removeEventListener("pointerdown", unlock);
      window.removeEventListener("keydown", unlock);
    };
  }, []);

  useEffect(() => {
    const media = typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)")
      : null;
    if (!media) return;
    const onChange = () => setReducedMotion(media.matches);
    setReducedMotion(media.matches);
    media.addEventListener?.("change", onChange);
    return () => media.removeEventListener?.("change", onChange);
  }, []);

  const load = useCallback(async () => {
    if (!readable) return;
    const result = await fetchJson<{ records: AlarmLike[] }>(`/api/v2/alarms?${QUERY}`, authToken);
    if (!result.ok) return;
    const next = pickOpenCritical(result.data.records ?? []);
    setAlarms(next);
    // 提示音与 L1 强弹窗只在「会话启动后实时新出现」的告警上触发，避免首次进系统阻塞操作。
    const fresh = unseenAlarmIds(seenRef.current, next);
    const wasInitialized = initializedRef.current;
    initializedRef.current = true;
    if (fresh.length === 0) return;
    for (const id of fresh) seenRef.current.add(id);
    if (wasInitialized) {
      const latestFresh = next.find((a) => fresh.includes(a.id)) ?? null;
      if (latestFresh) setModalAlarm(latestFresh);
      if (readUiPrefs().alarmSound) chimeRef.current?.play();
    }
  }, [authToken, fetchJson, readable]);

  useEffect(() => {
    void load();
  }, [load]);

  // alarm.changed 由规则/诊断/人工处置写入；去抖后重拉，避免事件风暴。
  useEffect(() => {
    let timer: number | null = null;
    const schedule = () => {
      if (timer !== null) return;
      timer = window.setTimeout(() => {
        timer = null;
        void load();
      }, DEBOUNCE_MS);
    };
    const offItems = subscribeStreamItems((item) => {
      if ("type" in item && item.type === "alarm.changed") schedule();
    });
    const offResync = subscribeStreamResync(schedule);
    return () => {
      offItems();
      offResync();
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [load]);

  // 别处改了偏好（设置面板）时同步开关状态。
  useEffect(() => {
    const onStorage = () => {
      const prefs = readUiPrefs();
      setSoundEnabled(prefs.alarmSound);
      setMotionPref(prefs.motion);
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  const toggleSound = useCallback(() => {
    const next = !readUiPrefs().alarmSound;
    writeUiPrefs({ alarmSound: next });
    setSoundEnabled(next);
    if (next) chimeRef.current?.play();
  }, []);

  const dismiss = useCallback((id: number) => {
    setDismissed((previous) => (previous.includes(id) ? previous : [...previous, id]));
  }, []);

  const banner = useMemo(
    () => alarms.find((alarm) => !dismissed.includes(alarm.id)) ?? null,
    [alarms, dismissed],
  );

  return {
    alarms,
    banner,
    modalAlarm,
    digest: useMemo(() => alertDigest(alarms), [alarms]),
    soundEnabled,
    flashing: motionPref && !reducedMotion,
    toggleSound,
    dismiss,
    closeModal: useCallback(() => setModalAlarm(null), []),
    openModal: useCallback((alarm: CriticalAlarm) => setModalAlarm(alarm), []),
    reload: useCallback(() => { void load(); }, [load]),
  };
}

function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}
