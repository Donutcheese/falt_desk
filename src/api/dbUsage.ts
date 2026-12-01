/** 库容与保留概览（需求① 工业级稳定性）。只读，不提供改策略的入口。 */
export const DB_USAGE_ENDPOINT = "/api/v2/system/database";

/** 口径：与后端 `DB_USAGE_CALIBER` 同义，界面上只写人话，不重复字段说明。 */
export const DB_USAGE_CALIBER =
  "行数是一张一张表实际数出来的，不是抽样估算；占用空间：MariaDB 读系统台账里的估算值（含索引），SQLite 用「页数 × 页大小」算；" +
  "「会一直变大」的只算没登记保留策略的表，登记了但停用的单独列一行。本页只读，改保留策略请到「人工复核 → 审计 → 历史数据归档（冷热保留）」。";

export const DB_USAGE_REFRESH_MS = 30_000;

export interface DatabaseTableRows {
  table: string;
  rows: number;
}

export interface DatabaseRetention {
  table_name: string;
  hot_days: number;
  enabled: boolean | number;
  updated_at?: string | null;
  updated_by?: string | null;
}

/** 登记了策略但停用的表：不用再补策略，只要把开关打开。 */
export interface DatabaseDisabledPolicy {
  table: string;
  hot_days: number;
}

export interface DatabaseUsage {
  dialect: string;
  schema_revision: string;
  table_count: number;
  total_rows: number;
  total_bytes: number | null;
  bytes_note: string;
  tables: DatabaseTableRows[];
  largest: DatabaseTableRows[];
  retention: DatabaseRetention[];
  growth_risks: DatabaseTableRows[];
  policies_disabled: DatabaseDisabledPolicy[];
  generated_at: string;
  caliber: string;
}

function rowOf(raw: unknown): DatabaseTableRows | null {
  if (typeof raw !== "object" || raw === null) return null;
  const item = raw as Record<string, unknown>;
  const table = typeof item.table === "string" ? item.table : "";
  const rows = typeof item.rows === "number" ? item.rows : Number.NaN;
  if (!table || !Number.isFinite(rows)) return null;
  return { table, rows };
}

/** 结构不全返回 null：宁可显示「没读到」，也不拿缺字段的半截数据渲染。 */
export function parseDatabaseUsage(raw: unknown): DatabaseUsage | null {
  if (typeof raw !== "object" || raw === null) return null;
  const item = raw as Record<string, unknown>;
  const tablesRaw = Array.isArray(item.tables) ? item.tables : null;
  if (!tablesRaw) return null;
  const tables = tablesRaw.map(rowOf).filter((row): row is DatabaseTableRows => row !== null);
  if (tables.length === 0) return null;
  const retention: DatabaseRetention[] = Array.isArray(item.retention)
    ? item.retention.flatMap((entry) => {
        if (typeof entry !== "object" || entry === null) return [];
        const policy = entry as Record<string, unknown>;
        const table = typeof policy.table_name === "string" ? policy.table_name : "";
        if (!table) return [];
        return [
          {
            table_name: table,
            hot_days: typeof policy.hot_days === "number" ? policy.hot_days : 0,
            enabled:
              typeof policy.enabled === "boolean"
                ? policy.enabled
                : typeof policy.enabled === "number"
                  ? policy.enabled
                  : false,
            updated_at: typeof policy.updated_at === "string" ? policy.updated_at : null,
            updated_by: typeof policy.updated_by === "string" ? policy.updated_by : null,
          },
        ];
      })
    : [];
  const largest = (Array.isArray(item.largest) ? item.largest : [])
    .map(rowOf)
    .filter((row): row is DatabaseTableRows => row !== null);
  const growthRisks = (Array.isArray(item.growth_risks) ? item.growth_risks : [])
    .map(rowOf)
    .filter((row): row is DatabaseTableRows => row !== null);
  const policiesDisabled = (Array.isArray(item.policies_disabled) ? item.policies_disabled : []).flatMap(
    (entry): DatabaseDisabledPolicy[] => {
      if (typeof entry !== "object" || entry === null) return [];
      const policy = entry as Record<string, unknown>;
      const table = typeof policy.table === "string" ? policy.table : "";
      if (!table) return [];
      return [{ table, hot_days: typeof policy.hot_days === "number" ? policy.hot_days : 0 }];
    },
  );
  const totalBytes = typeof item.total_bytes === "number" && Number.isFinite(item.total_bytes) ? item.total_bytes : null;
  return {
    dialect: typeof item.dialect === "string" ? item.dialect : "unknown",
    schema_revision: typeof item.schema_revision === "string" ? item.schema_revision : "",
    table_count: tables.length,
    total_rows: tables.reduce((sum, row) => sum + row.rows, 0),
    total_bytes: totalBytes,
    bytes_note: typeof item.bytes_note === "string" ? item.bytes_note : "",
    tables,
    largest,
    retention,
    growth_risks: growthRisks,
    policies_disabled: policiesDisabled,
    generated_at: typeof item.generated_at === "string" ? item.generated_at : "",
    caliber: typeof item.caliber === "string" ? item.caliber : DB_USAGE_CALIBER,
  };
}

/** 千分位分行（不依赖 locale，测试里结果稳定）。 */
export function formatRows(rows: number): string {
  const negative = rows < 0;
  const digits = String(Math.abs(Math.trunc(rows)));
  let out = "";
  for (let index = 0; index < digits.length; index += 1) {
    const rest = digits.length - index;
    out += digits[index];
    if (rest > 1 && rest % 3 === 1) out += ",";
  }
  return negative ? `-${out}` : out;
}

/** 字节数：读不到写「—」而不是 0；单位只到 GB。 */
export function formatBytes(bytes: number | null): string {
  if (bytes === null || !Number.isFinite(bytes)) return "—";
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

export function dialectLabel(dialect: string): string {
  if (dialect === "mariadb") return "MariaDB";
  if (dialect === "sqlite") return "SQLite";
  return dialect || "未知方言";
}

/** 一句话概览：方言 · N 张表 / M 行 / 库规模。 */
export function databaseUsageHeadline(usage: DatabaseUsage): string {
  return `${dialectLabel(usage.dialect)} · ${usage.table_count} 张表 / ${formatRows(usage.total_rows)} 行 / ${formatBytes(
    usage.total_bytes,
  )}`;
}

/** 行数前三名的表：给「哪张表最大」一个直接答案。 */
export function largestTablesText(usage: DatabaseUsage): string {
  if (usage.largest.length === 0) return "台账清单为空，读不到行数分布。";
  return usage.largest.map((row) => `${row.table} ${formatRows(row.rows)} 行`).join("；");
}

/** 容量风险：既没登记策略、也不是天生有界的表（只能靠补策略处理）。 */
export function growthRiskText(usage: DatabaseUsage): string {
  if (usage.growth_risks.length === 0) {
    return "没有发现无界增长点：会长大的表要么登记了保留策略，要么本身就是每次只存最新一条、不会越积越多。";
  }
  const names = usage.growth_risks.map((row) => `${row.table}（${formatRows(row.rows)} 行）`).join("、");
  return `${usage.growth_risks.length} 张表没有登记保留策略，会一直长下去：${names}。`;
}

/** 有策略但停用：不用补策略，去把开关打开就行。 */
export function disabledPolicyText(usage: DatabaseUsage): string {
  if (usage.policies_disabled.length === 0) return "没有停用的保留策略。";
  const names = usage.policies_disabled
    .map((policy) => `${policy.table}（热数据 ${policy.hot_days} 天）`)
    .join("、");
  return `${usage.policies_disabled.length} 张表登记了策略但已停用：${names}。`;
}

export function retentionLabel(enabled: boolean | number): string {
  const on = typeof enabled === "boolean" ? enabled : enabled !== 0;
  return on ? "已启用" : "已停用";
}
