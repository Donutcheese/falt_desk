import type { Clock, Visibility } from "../runtime/deps.ts";
import { systemClock, documentVisibility } from "../runtime/deps.ts";
import type { DataState, StateReason } from "../state/anchors.ts";
import { fetchV1Health } from "./client-v1.ts";
import type { SupplementHealthBody } from "./supplement-contract.ts";
import { inspectHealth, type Tone } from "../state/operational.ts";
import { readOverload, type OverloadState } from "./overload.ts";
import { readQuarantine, type QuarantineStatus } from "./quarantine.ts";
import { readRetention, type RetentionStatus } from "./retention.ts";
import { readLatency, type IngestLatency } from "./latency.ts";
import { readHa, type HaStatus } from "./ha.ts";
import { readIngestQuality, type IngestQuality } from "./ingestQuality.ts";

export const HEALTH_INTERVAL_MS = 10_000;
export const HEALTH_TIMEOUT_MS = 5_000;
export const REQUEST_TIMEOUT_MS = 15_000;
export const OFFLINE_AFTER_FAILURES = 2;

export type HealthShellState = {
  state: DataState;
  reasons: StateReason[];
  message: string;
  lastOkMs: number | null;
  /** N-02 / §14 已签 @ b22bca2：`admin_initialized === false` 时为 false；字段缺失为 undefined */
  adminInitialized?: boolean;
  tone?: Tone;
  databaseTone?: Tone;
  observedAt?: number;
  /** docx 段 231：采集端入库过载水位，缺失表示接口未返回该字段。 */
  overload?: OverloadState;
  quarantine?: QuarantineStatus;
  /** docx 段 236：历史数据冷热分离摘要，缺失表示接口未返回该字段。 */
  retention?: RetentionStatus;
  /** docx 段 237：入库延迟观测（1 秒约束），缺失表示接口未返回该字段。 */
  latency?: IngestLatency;
  /** docx 段 237：进程启动以来的秒数，用于说明 7×24 连续运行。 */
  uptimeSeconds?: number;
  /** docx 段 238：主备切换能力开关，缺失表示接口未返回该字段。 */
  ha?: HaStatus;
  /** 需求①：采集数据质量（窗口内入库波形、隔离报文与原因），缺失表示接口未返回该字段。 */
  ingest?: IngestQuality;
};

/** N-02（§14 已签 @ b22bca2）：无 HTTP 创建管理员入口，仅提示本机初始化。 */
export const ADMIN_NOT_INITIALIZED_MESSAGE = "尚未初始化管理员，请在本机执行初始化命令";

export function readAdminInitialized(body: unknown): boolean | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return undefined;
  const v = (body as SupplementHealthBody).admin_initialized;
  return typeof v === "boolean" ? v : undefined;
}

export type HealthMonitor = {
  start(): void;
  stop(): void;
  getShellState(): HealthShellState;
  subscribe(fn: (s: HealthShellState) => void): () => void;
  notifyBusinessNetworkFailure(): void;
};

export function isLegal503Body(body: unknown): body is Record<string, unknown> {
  return typeof body === "object" && body !== null && !Array.isArray(body);
}

export function formatDegradedMessage(body: Record<string, unknown>): string {
  const migration = body.migration_status;
  if (migration === "mismatch") {
    const cur = formatRevisionField(body.schema_revision);
    const need = formatRevisionField(body.expected_schema_revision);
    let base = "数据库版本不匹配，数据读写已暂停";
    if (cur && need) base += ` 当前 ${cur} · 需要 ${need}`;
    else if (cur) base += ` 当前 ${cur}`;
    else if (need) base += ` 当前 — · 需要 ${need}`;
    return base;
  }
  return "数据库不可用";
}

function formatRevisionField(v: unknown): string | null {
  if (v === null || v === undefined || v === "") return null;
  return String(v);
}

export function formatLastOk(ms: number, opts: { now: number; timeZone: string }): string {
  const fmt = (timestamp: number) => {
    const parts = new Intl.DateTimeFormat("en-CA", {
      timeZone: opts.timeZone,
      hourCycle: "h23",
      year: "numeric",
      month: "2-digit",
      day: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    }).formatToParts(timestamp);
    const pick = (type: string) => parts.find((p) => p.type === type)?.value ?? "00";
    return {
      y: pick("year"),
      m: pick("month"),
      d: pick("day"),
      h: pick("hour"),
      min: pick("minute"),
      s: pick("second"),
    };
  };
  const a = fmt(ms);
  const b = fmt(opts.now);
  const sameDay = a.y === b.y && a.m === b.m && a.d === b.d;
  const time = `${a.h}:${a.min}:${a.s}`;
  if (sameDay) return time;
  return `${a.m}-${a.d} ${time}`;
}

export function createHealthMonitor(cfg: {
  baseUrl: string;
  fetchHealth?: typeof fetchV1Health;
  fetch?: typeof fetch;
  clock?: Clock;
  visibility?: Visibility;
  timeZone?: string;
  onRecovered?: () => void;
}): HealthMonitor {
  const clock = cfg.clock ?? systemClock;
  const visibility = cfg.visibility ?? documentVisibility;
  const fetchHealth = cfg.fetchHealth ?? ((base, sig) => fetchV1Health(base, sig, cfg.fetch));
  const timeZone = cfg.timeZone ?? "UTC";

  let failureStreak = 0;
  let lastOkMs: number | null = null;
  let shell: HealthShellState = {
    state: "loading",
    reasons: [],
    message: "正在检查本机服务",
    lastOkMs,
    tone: "unknown", databaseTone: "unknown",
  };
  let intervalHandle: unknown = null;
  let stopped = true;
  let unsubscribeVisibility: (() => void) | undefined;
  let active: AbortController | null = null;
  let generation = 0;
  let recoveryCount = 0;
  const listeners = new Set<(s: HealthShellState) => void>();

  function setShell(next: HealthShellState, recovered = false) {
    shell = next;
    for (const l of listeners) l(shell);
    if (recovered) cfg.onRecovered?.();
  }

  function applySuccess(body: unknown) {
    const overload = readOverload(body);
    const quarantine = readQuarantine(body);
    const retention = readRetention(body);
    const latency = readLatency(body);
    const ha = readHa(body);
    const ingest = readIngestQuality(body);
    const uptimeSeconds =
      typeof (body as Record<string, unknown>).uptime_seconds === "number"
        ? ((body as Record<string, unknown>).uptime_seconds as number)
        : undefined;
    const inspection = inspectHealth(body);
    if (inspection.database === "error") { applyDegraded(body as Record<string, unknown>); return; }
    if (inspection.database === "unknown") {
      setShell({ ...shell, state: "failed", tone: "unknown", databaseTone: "unknown", observedAt: clock.now(), message: inspection.message });
      return;
    }
    const wasUnhealthy = shell.tone === "error" || shell.message === "连接恢复确认中";
    recoveryCount = wasUnhealthy ? recoveryCount + 1 : 0;
    failureStreak = 0;
    lastOkMs = clock.now();
    const adminInitialized = readAdminInitialized(body);
    if (adminInitialized === false) {
      setShell(
        {
          state: "real",
          reasons: ["admin_not_initialized"],
          message: ADMIN_NOT_INITIALIZED_MESSAGE,
          lastOkMs,
          adminInitialized: false,
          tone: "warning", databaseTone: "normal", observedAt: clock.now(), overload, quarantine, retention, latency, uptimeSeconds, ha, ingest,
        },
        shell.state === "offline",
      );
      return;
    }
    setShell(
      { state: "real", reasons: [], message: wasUnhealthy && recoveryCount < 2 ? "连接恢复确认中" : "服务基础检查正常", lastOkMs, adminInitialized, tone: wasUnhealthy && recoveryCount < 2 ? "warning" : "normal", databaseTone: "normal", observedAt: clock.now(), overload, quarantine, retention, latency, uptimeSeconds, ha, ingest },
      shell.state === "offline",
    );
  }

  function applyDegraded(body: Record<string, unknown>) {
    failureStreak = 0;
    recoveryCount = 0;
    const recovered = shell.state === "offline";
    setShell(
      {
        state: "failed",
        reasons: ["service_degraded"],
        message: formatDegradedMessage(body),
        lastOkMs,
        tone: "error", databaseTone: "error", observedAt: clock.now(),
      },
      recovered,
    );
  }

  function applyFailure() {
    recoveryCount = 0;
    failureStreak += 1;
    if (failureStreak >= OFFLINE_AFTER_FAILURES) {
      const msg = lastOkMs
        ? `离线 · 最后成功 ${formatLastOk(lastOkMs, { now: clock.now(), timeZone })}`
        : "离线";
      setShell({ state: "offline", reasons: ["network"], message: msg, lastOkMs, tone: "error", databaseTone: "unknown", observedAt: clock.now() });
    } else if (shell.tone !== "error") {
      setShell({ ...shell, tone: lastOkMs === null ? "unknown" : "warning", message: "连接检查失败，正在重试", databaseTone: "unknown", observedAt: clock.now() });
    }
  }

  async function tick() {
    if (stopped || active || visibility.isHidden()) return;
    const run = generation;
    const ctrl = new AbortController();
    active = ctrl;
    try {
      const { status, body } = await fetchHealth(cfg.baseUrl, ctrl.signal);
      if (stopped || run !== generation) return;
      if (status === 503 && isLegal503Body(body)) {
        applyDegraded(body);
        return;
      }
      if (status >= 200 && status < 300) {
        applySuccess(body);
        return;
      }
      applyFailure();
    } catch {
      if (!stopped && run === generation) applyFailure();
    } finally {
      if (active === ctrl) active = null;
    }
  }

  function schedule() {
    if (stopped) return;
    intervalHandle = clock.setTimeout(() => {
      void tick().finally(schedule);
    }, HEALTH_INTERVAL_MS);
  }

  return {
    start() {
      if (!stopped) return;
      stopped = false;
      generation += 1;
      void tick();
      schedule();
      unsubscribeVisibility = visibility.onChange(() => {
        if (!visibility.isHidden()) void tick();
      });
    },
    stop() {
      stopped = true;
      generation += 1;
      active?.abort(); active = null;
      unsubscribeVisibility?.(); unsubscribeVisibility = undefined;
      if (intervalHandle !== null) clock.clearTimeout(intervalHandle);
    },
    getShellState: () => shell,
    subscribe(fn) {
      listeners.add(fn);
      fn(shell);
      return () => listeners.delete(fn);
    },
    notifyBusinessNetworkFailure() {
      void tick();
    },
  };
}
