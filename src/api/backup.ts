/** docx 段 242「数据库定期自动备份」：定时备份配置、备份校验与保留清理的类型与文案。 */

export type BackupRun = {
  job_id: string;
  status: string;
  created_at: string;
  request?: { trigger?: string; subject?: string; retain?: number } | null;
  result?: {
    backup_id?: string;
    digest?: string;
    verified?: boolean;
    removed?: number;
    code?: string;
    message?: string;
  } | null;
};

export type BackupSchedule = {
  enabled: boolean;
  interval_seconds: number;
  retain: number;
  caliber: string;
  recent_runs: BackupRun[];
  recent_total: number;
};

export type BackupVerify = {
  id: string;
  path: string;
  created_at: string;
  exists: boolean;
  size_bytes: number | null;
  digest_expected: string;
  digest_actual: string | null;
  ok: boolean;
  reason: string | null;
  checked_at: string;
};

export type BackupPrune = {
  keep: number;
  scanned: number;
  retained: number;
  removed: number;
  items: { id: string; path: string; created_at: string; file_removed: boolean }[];
  caliber: string;
};

/** 间隔文案：0 表示关闭；不足一分钟按秒显示，避免「0 分钟」这种误导写法。 */
export function intervalLabel(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "已关闭";
  if (seconds >= 86_400) {
    const days = seconds / 86_400;
    return `${days >= 10 ? days.toFixed(0) : days.toFixed(1).replace(/\.0$/, "")} 天`;
  }
  if (seconds >= 3_600) {
    const hours = seconds / 3_600;
    return `${hours >= 10 ? hours.toFixed(0) : hours.toFixed(1).replace(/\.0$/, "")} 小时`;
  }
  if (seconds >= 60) return `${Math.round(seconds / 60)} 分钟`;
  return `${Math.round(seconds)} 秒`;
}

/** 定时备份总览一句话：说明开没开、间隔多久、留几份。 */
export function scheduleHeadline(schedule: BackupSchedule): string {
  if (!schedule.enabled) {
    return `定时备份已关闭：只能手动创建备份，保留最近 ${schedule.retain} 份。`;
  }
  return `定时备份已开启：每 ${intervalLabel(schedule.interval_seconds)} 备份一次，保留最近 ${schedule.retain} 份，备份后自动校验 digest。`;
}

export type VerifyTone = "normal" | "warning" | "error" | "unknown";

/** 校验结论：区分「文件缺失」与「digest 不一致」，两种处置方式不同。 */
export function verifyLabel(report: BackupVerify | null): {
  text: string;
  tone: VerifyTone;
} {
  if (!report) return { text: "尚未校验", tone: "unknown" };
  if (report.ok) {
    const size = report.size_bytes ? `${(report.size_bytes / 1024 / 1024).toFixed(1)} MB` : "大小未知";
    return { text: `校验通过 · ${size}`, tone: "normal" };
  }
  if (report.reason === "missing") {
    return { text: "备份文件缺失：磁盘上已找不到该备份", tone: "error" };
  }
  return { text: "校验不通过：文件 digest 与登记值不一致", tone: "error" };
}

/** 清理结论。 */
export function pruneHeadline(result: BackupPrune): string {
  if (result.removed === 0) {
    return `没有需要清理的备份：共 ${result.scanned} 份，保留 ${result.retained} 份。`;
  }
  return `按保留 ${result.keep} 份清理：删除 ${result.removed} 份旧备份，保留 ${result.retained} 份。`;
}

export type BackupDrillTable = {
  table: string;
  expected: number;
  restored: number;
  ok: boolean;
};

export type BackupDrill = {
  ok: boolean;
  backup_id: string | null;
  tables: BackupDrillTable[];
  table_count: number;
  expected_rows: number;
  restored_rows: number;
  mismatches: string[];
  duration_ms: number;
  reason: string | null;
  detail: string;
  caliber: string;
};

/**
 * 恢复演练结论：通过就报「几张表、几行、多久」，没备份/摘要不一致/恢复失败分别说清原因。
 * 后台只写临时副本，所以这里不提「已还原」，避免误导。
 */
export function drillHeadline(report: BackupDrill): { text: string; tone: VerifyTone } {
  if (report.ok) {
    return {
      text: `演练通过 · ${report.table_count} 张表 / ${report.restored_rows} 行 · 耗时 ${report.duration_ms} ms`,
      tone: "normal",
    };
  }
  if (!report.backup_id) {
    return {
      text: `没能演练：${report.reason ?? "台账里还没有备份"}`,
      tone: "warning",
    };
  }
  return { text: `演练未通过：${report.reason ?? "原因未知"}`, tone: "error" };
}

/** 备份任务来源：定时任务与手动创建要能分辨。 */
export function runTriggerLabel(run: BackupRun): string {
  const trigger = run.request?.trigger;
  if (trigger === "schedule") return "定时任务";
  if (run.request?.subject) return "手动创建";
  return "手动创建";
}
