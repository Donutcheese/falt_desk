// 参数批量导入：把 CSV 文本解析成参数记录。与 UI 组件分离，便于单元测试。
export type ParamRow = Record<string, unknown>;

/** 首行为表头，能转成数字的字段自动转数字，空单元格跳过，容忍 UTF-8 BOM 与 CRLF。 */
export function parseParamCsv(text: string): ParamRow[] {
  const lines = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  if (lines.length === 0) return [];
  const header = lines[0].split(",").map((cell) => cell.trim().replace(/^\uFEFF/, ""));
  const records: ParamRow[] = [];
  for (const line of lines.slice(1)) {
    const cells = line.split(",");
    const record: ParamRow = {};
    header.forEach((column, index) => {
      const raw = (cells[index] ?? "").trim();
      if (raw === "") return;
      const numeric = Number(raw);
      record[column] = Number.isFinite(numeric) ? numeric : raw;
    });
    records.push(record);
  }
  return records;
}
