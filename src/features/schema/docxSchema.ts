/** docx 段 117–225 第 6 章「数据表结构」只读兼容视图的前端口径。 */

export type DocxColumnKind = "integer" | "float" | "text" | "timestamp";

export type DocxColumn = {
  name: string;
  kind: DocxColumnKind;
  unit: string | null;
  source: string;
  /** 平台无数据源的列：视图恒定 NULL。 */
  empty?: boolean;
};

export type DocxTable = {
  key: string;
  view: string;
  section: string;
  title: string;
  /** docx 原文段落区间，如 "117–137"。 */
  paragraphs: string;
  origin: string;
  caliber: string;
  read_only: boolean;
  columns: DocxColumn[];
};

export type DocxCatalog = {
  total: number;
  read_only: boolean;
  docx?: string;
  tables: DocxTable[];
  row_counts: Record<string, number>;
  caliber?: string;
};

export type DocxRows = DocxTable & {
  limit: number;
  returned: number;
  rows: Record<string, string | null>[];
};

const KIND_LABELS: Record<DocxColumnKind, string> = {
  integer: "整数",
  float: "小数",
  text: "文本",
  timestamp: "时间（年月日时分秒）",
};

export function columnKindLabel(kind: string): string {
  return KIND_LABELS[kind as DocxColumnKind] ?? kind;
}

/** 目录首行：多少张表、多少列、多少列平台没有数据源。 */
export function catalogHeadline(catalog: DocxCatalog | null): string {
  if (!catalog) return "台账目录未加载";
  const columns = catalog.tables.reduce((sum, table) => sum + table.columns.length, 0);
  const empties = catalog.tables.reduce(
    (sum, table) => sum + table.columns.filter((column) => column.empty).length,
    0,
  );
  const rows = Object.values(catalog.row_counts ?? {}).reduce((sum, count) => sum + count, 0);
  return `需求文档第 6 章列出的 ${catalog.total} 张表 · ${columns} 列 · 现有 ${rows} 行 · 其中 ${empties} 列平台没有数据源（显示 NULL，不编造）`;
}

/** 下拉选项：`5.1.1 装置通信参数表（17 列 / 0 行）`。 */
export function tableOptionLabel(table: DocxTable, rowCount: number | null): string {
  const count = typeof rowCount === "number" ? rowCount : 0;
  return `${table.section} ${table.title}（${table.columns.length} 列 / ${count} 行）`;
}

/**
 * 目录里的行数：后端 `row_counts` 的键是 docx 表名（如 `device_communications`），
 * 不是视图名；两个都认，避免页面把「1 行」显示成「0 行」。
 */
export function rowCountOf(catalog: DocxCatalog | null, table: DocxTable): number | null {
  const counts = catalog?.row_counts;
  if (!counts) return null;
  if (typeof counts[table.key] === "number") return counts[table.key];
  if (typeof counts[table.view] === "number") return counts[table.view];
  return null;
}

/** 单元格文本：NULL 与空串分开显示，别让人误以为是「查不到」。 */
export function cellText(value: string | null | undefined): string {
  if (value === null || value === undefined) return "NULL";
  if (value === "") return "（空）";
  return value;
}

/** 单表口径：列数、无数据源列数、docx 段落区间。 */
export function tableCaliber(table: DocxTable | null): string {
  if (!table) return "";
  const empties = table.columns.filter((column) => column.empty).length;
  const paragraphs = `需求文档 ${table.paragraphs || "?"} 段`;
  const gap = empties > 0 ? `，其中 ${empties} 列平台没有数据源` : "";
  return `${table.section} ${table.title}（${table.view}，${paragraphs}，${table.columns.length} 列${gap}）`;
}

/** 取样行状态：0 行不是错误，要说清「表是空的」还是「接口没成功」。 */
export function rowsHeadline(rows: DocxRows | null, failure: string | null): string {
  if (failure) return failure;
  if (!rows) return "取样行未加载";
  if (rows.returned === 0) return "这张表现在是空的（能查，只是里面没有数据）";
  return `取样 ${rows.returned} 行（上限 ${rows.limit}）`;
}
