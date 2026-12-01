/**
 * 数据浏览（用户新增需求⑤「把数据库搬进 UI」）：
 * 只读表目录与分页行的纯函数口径，与后端 `crates/api/src/db_browser.rs` 同源。
 *
 * 这里只做类型收窄与文案拼装，不发请求——请求在页面里走会话层的 fetchJson，
 * 便于单测覆盖解析与分页/筛选参数的拼装。
 */

/** 表目录口径：只读视图，不是第二套存储。 */
export const DB_BROWSER_CALIBER =
  "只读浏览：表来自 docx 第 6 章 12 张兼容视图，行是物理表的投影，写入仍走业务接口；不提供任意 SQL。";

/** 分页口径：total 是筛选后行数，导出上限与行数无关地由服务端保护。 */
export const DB_ROWS_CALIBER =
  "total 是筛选后的总行数；导出 CSV 最多 5000 行、UTF-8 带 BOM（Excel 直接打开不乱码），导出不按当前页。";

/** 每页行数；与后端默认 50 不同，界面上小页更易读。 */
export const DB_PAGE_SIZE = 20;

/** 实时库自动刷新周期（毫秒）。 */
export const DB_REALTIME_REFRESH_MS = 5000;

export type DbKind = "params" | "realtime" | "history";

export type DbTableSummary = {
  key: string;
  view: string;
  section: string;
  title: string;
  kind: DbKind;
  row_count: number;
  column_count: number;
  read_only: boolean;
};

export type DbTableList = {
  tables: DbTableSummary[];
  total: number;
  read_only: boolean;
  generated_at: string;
  caliber: string;
};

export type DbColumn = {
  name: string;
  kind?: string;
  unit?: string;
  source?: string;
  empty?: boolean;
};

export type DbRows = {
  key: string;
  view: string;
  section: string;
  title: string;
  kind: DbKind;
  total: number;
  offset: number;
  limit: number;
  returned: number;
  columns: DbColumn[];
  rows: Record<string, string | null>[];
  read_only: boolean;
  generated_at: string;
  caliber: string;
};

export type DbQuery = {
  offset?: number;
  pageSize?: number;
  orderBy?: string;
  descending?: boolean;
  filterColumn?: string;
  filterValue?: string;
  filterMode?: "contains" | "equals";
  export?: boolean;
};

const KINDS: DbKind[] = ["params", "realtime", "history"];

function asKind(value: unknown): DbKind | null {
  return typeof value === "string" && (KINDS as string[]).includes(value) ? (value as DbKind) : null;
}

function asString(value: unknown, fallback = ""): string {
  return typeof value === "string" ? value : fallback;
}

function asNumber(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

/** 分组中文名；未知分组原样返回，方便后端扩展时界面不崩。 */
export function dbKindLabel(kind: DbKind | string): string {
  if (kind === "params") return "参数库";
  if (kind === "realtime") return "实时库";
  if (kind === "history") return "历史库";
  return String(kind);
}

/** 解析 /api/v2/db/tables；结构不对返回 null，由页面显示错误态。 */
export function parseDbTableList(raw: unknown): DbTableList | null {
  if (!raw || typeof raw !== "object") return null;
  const body = raw as Record<string, unknown>;
  if (!Array.isArray(body.tables)) return null;
  const tables: DbTableSummary[] = [];
  for (const item of body.tables) {
    if (!item || typeof item !== "object") continue;
    const row = item as Record<string, unknown>;
    const key = asString(row.key);
    const kind = asKind(row.kind);
    if (!key || !kind) continue;
    tables.push({
      key,
      view: asString(row.view, `tb_${key}`),
      section: asString(row.section),
      title: asString(row.title, key),
      kind,
      row_count: asNumber(row.row_count),
      column_count: asNumber(row.column_count),
      read_only: row.read_only !== false,
    });
  }
  return {
    tables,
    total: asNumber(body.total, tables.length),
    read_only: body.read_only !== false,
    generated_at: asString(body.generated_at),
    caliber: asString(body.caliber, DB_BROWSER_CALIBER),
  };
}

/** 解析 /api/v2/db/tables/{key}/rows；columns 缺失时用行里的键兜底。 */
export function parseDbRows(raw: unknown): DbRows | null {
  if (!raw || typeof raw !== "object") return null;
  const body = raw as Record<string, unknown>;
  const key = asString(body.key);
  if (!key) return null;
  const rows: Record<string, string | null>[] = [];
  if (Array.isArray(body.rows)) {
    for (const item of body.rows) {
      if (!item || typeof item !== "object") continue;
      const row: Record<string, string | null> = {};
      for (const [column, value] of Object.entries(item as Record<string, unknown>)) {
        row[column] = value == null ? null : String(value);
      }
      rows.push(row);
    }
  }
  let columns: DbColumn[] = [];
  if (Array.isArray(body.columns)) {
    columns = body.columns
      .filter((item): item is Record<string, unknown> => Boolean(item) && typeof item === "object")
      .map((item) => ({
        name: asString(item.name),
        kind: asString(item.kind) || undefined,
        unit: asString(item.unit) || undefined,
        source: asString(item.source) || undefined,
        empty: item.empty === true,
      }))
      .filter((column) => column.name);
  }
  if (columns.length === 0 && rows.length > 0) {
    columns = Object.keys(rows[0]).map((name) => ({ name }));
  }
  return {
    key,
    view: asString(body.view, `tb_${key}`),
    section: asString(body.section),
    title: asString(body.title, key),
    kind: asKind(body.kind) ?? "history",
    total: asNumber(body.total, rows.length),
    offset: asNumber(body.offset),
    limit: asNumber(body.limit, DB_PAGE_SIZE),
    returned: asNumber(body.returned, rows.length),
    columns,
    rows,
    read_only: body.read_only !== false,
    generated_at: asString(body.generated_at),
    caliber: asString(body.caliber, DB_ROWS_CALIBER),
  };
}

/** 总页数（至少 1 页，空表显示「第 1 / 1 页」）。 */
export function dbPageCount(total: number, pageSize = DB_PAGE_SIZE): number {
  const size = pageSize > 0 ? pageSize : DB_PAGE_SIZE;
  if (total <= 0) return 1;
  return Math.ceil(total / size);
}

/** 拼查询串：空值不出现，避免把「未筛选」写成空字符串条件。 */
export function dbQuery(query: DbQuery): string {
  const params = new URLSearchParams();
  const offset = Math.max(0, query.offset ?? 0);
  params.set("offset", String(offset));
  params.set("limit", String(query.pageSize ?? DB_PAGE_SIZE));
  if (query.orderBy) {
    params.set("order_by", query.orderBy);
    params.set("direction", query.descending ? "desc" : "asc");
  }
  if (query.filterColumn && query.filterValue) {
    params.set("filter_column", query.filterColumn);
    params.set("filter_value", query.filterValue);
    params.set("filter_mode", query.filterMode ?? "contains");
  }
  if (query.export) params.set("export", "1");
  return params.toString();
}

/** 导出用的相对路径（走 apiBase() 前缀，带 export=1）。 */
export function dbExportPath(key: string, query: DbQuery): string {
  return `/api/v2/db/tables/${encodeURIComponent(key)}/rows?${dbQuery({ ...query, export: true, offset: 0 })}`;
}

/** 行区抬头：先说清「第几页/共几行/是否筛选」，再让用户看表。 */
export function dbRowsHeadline(rows: DbRows | null, error?: string | null): string {
  if (error) return error;
  if (!rows) return "正在读取视图行…";
  const pages = dbPageCount(rows.total, rows.limit || DB_PAGE_SIZE);
  const current = Math.floor(rows.offset / Math.max(1, rows.limit || DB_PAGE_SIZE)) + 1;
  const scope = rows.total === 0 ? "筛选后 0 行" : `共 ${rows.total} 行 · 第 ${current} / ${pages} 页`;
  const hint = rows.total === 0 ? "清空筛选条件或换一张表。" : `本页 ${rows.returned} 行。`;
  return `${rows.view}（docx ${rows.section || "—"}）${scope}：${hint}`;
}

/** 实时库抬头：4 张表中的行数与最后更新时间，说明「实时」是视图即时投影。 */
export function dbRealtimeHeadline(tables: DbTableSummary[]): string {
  if (tables.length === 0) return "实时库还没有可浏览的表。";
  const parts = tables.map((table) => `${table.title} ${table.row_count} 行`);
  return `实时库 ${tables.length} 张（docx 5.2）：${parts.join("；")}。页面每 ${DB_REALTIME_REFRESH_MS / 1000} 秒自动刷新视图行。`;
}

/** 单元格文本：NULL 显式写「—」，避免和空字符串混淆。 */
export function dbCellText(value: string | null | undefined): string {
  if (value == null) return "—";
  return value === "" ? "（空）" : value;
}

/** 导出成功提示：带上表名与口径，不谎称「按页导出」。 */
export function dbExportToast(rows: DbRows | null, key: string): string {
  const view = rows?.view ?? `tb_${key}`;
  return `已导出 ${view}.csv（全量筛选结果，最多 5000 行，带 BOM）。`;
}
