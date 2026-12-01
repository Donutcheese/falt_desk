import { useCallback, useEffect, useMemo, useState } from "react";

import { apiBase } from "../../api.ts";
import {
  DB_PAGE_SIZE,
  DB_REALTIME_REFRESH_MS,
  dbCellText,
  dbExportPath,
  dbExportToast,
  dbKindLabel,
  dbPageCount,
  dbQuery,
  dbRealtimeHeadline,
  dbRowsHeadline,
  parseDbRows,
  parseDbTableList,
  type DbKind,
  type DbRows,
  type DbTableList,
} from "../../api/dbBrowser.ts";
import { downloadBlob } from "../../api/legacy-fetch.ts";
import { useAppSession } from "../../state/index.ts";
import { PageState, type UiState } from "../shared/PageState";
import "./db-browser.css";

type BrowsableKind = Exclude<DbKind, "params">;

/**
 * 数据浏览面板（需求⑤）：实时库 / 历史库两个只读页签共用一套分页、筛选与导出。
 *
 * - 实时库：4 张 docx 5.2 视图，默认每 5 秒重取一次（可暂停），只看最新投影，不做曲线。
 * - 历史库：分页 + 列白名单排序 + 等值/模糊筛选 + 导出 CSV（全量，最多 5000 行）。
 * 不做 SQL 控制台：列名、排序、筛选都由后端白名单校验，非法值 400 会显示在这里。
 */
export function DbBrowserPanel({ kind }: { kind: BrowsableKind }) {
  const { token, fetchJson, can, pushToast } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("waves.read");
  const isRealtime = kind === "realtime";

  const [list, setList] = useState<DbTableList | null>(null);
  const [listError, setListError] = useState<string | null>(null);
  const [listLoading, setListLoading] = useState(true);

  const [selectedKey, setSelectedKey] = useState("");
  const [rows, setRows] = useState<DbRows | null>(null);
  const [rowsError, setRowsError] = useState<string | null>(null);
  const [rowsLoading, setRowsLoading] = useState(false);
  const [offset, setOffset] = useState(0);
  const [tick, setTick] = useState(0);
  const [live, setLive] = useState(isRealtime);
  const [exporting, setExporting] = useState(false);

  const [filterColumn, setFilterColumn] = useState("");
  const [filterValue, setFilterValue] = useState("");
  const [filterMode, setFilterMode] = useState<"contains" | "equals">("contains");
  const [applied, setApplied] = useState<{ column: string; value: string; mode: "contains" | "equals" } | null>(null);
  const [orderBy, setOrderBy] = useState("");
  const [descending, setDescending] = useState(false);

  useEffect(() => {
    if (!canRead) {
      setListLoading(false);
      return;
    }
    let cancelled = false;
    setListLoading(true);
    void fetchJson<unknown>(`/api/v2/db/tables?kind=${kind}`, authToken).then((result) => {
      if (cancelled) return;
      setListLoading(false);
      if (!result.ok) {
        setListError(result.failure.message || "可查台账目录读取失败");
        return;
      }
      const parsed = parseDbTableList(result.data);
      if (!parsed) {
        setListError("平台返回的台账目录格式不对，本页先不显示；点「刷新」重试，仍不行请联系平台维护人员。");
        return;
      }
      setListError(null);
      setList(parsed);
      // 默认落在第一张有数据的表：实时库里前三张常常是 0 行，进来就该看到真实投影。
      const preferred = parsed.tables.find((table) => table.row_count > 0) ?? parsed.tables[0];
      setSelectedKey((current) => current || (preferred?.key ?? ""));
    });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken, kind]);

  useEffect(() => {
    if (!isRealtime || !live) return;
    const timer = window.setInterval(() => setTick((value) => value + 1), DB_REALTIME_REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [isRealtime, live]);

  useEffect(() => {
    if (!canRead || !selectedKey) return;
    let cancelled = false;
    setRowsLoading(true);
    const query = dbQuery({
      offset,
      pageSize: DB_PAGE_SIZE,
      orderBy: orderBy || undefined,
      descending,
      filterColumn: applied?.column,
      filterValue: applied?.value,
      filterMode: applied?.mode,
    });
    void fetchJson<unknown>(`/api/v2/db/tables/${encodeURIComponent(selectedKey)}/rows?${query}`, authToken).then((result) => {
      if (cancelled) return;
      setRowsLoading(false);
      if (!result.ok) {
        setRows(null);
        setRowsError(result.failure.message || "记录读取失败");
        return;
      }
      const parsed = parseDbRows(result.data);
      if (!parsed) {
        setRows(null);
        setRowsError("平台返回的记录格式不对，本页先不显示；点「刷新」重试，仍不行请联系平台维护人员。");
        return;
      }
      setRowsError(null);
      setRows(parsed);
    });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken, selectedKey, offset, orderBy, descending, applied, tick]);

  const tables = list?.tables ?? [];
  const selected = useMemo(() => tables.find((table) => table.key === selectedKey) ?? null, [tables, selectedKey]);
  const columns = rows?.columns ?? [];
  const pages = rows ? dbPageCount(rows.total, rows.limit || DB_PAGE_SIZE) : 1;
  const currentPage = Math.floor(offset / DB_PAGE_SIZE) + 1;

  const selectTable = useCallback((key: string) => {
    setSelectedKey(key);
    setOffset(0);
    setApplied(null);
    setFilterColumn("");
    setFilterValue("");
    setOrderBy("");
  }, []);

  const applyFilter = useCallback(() => {
    if (!filterColumn || !filterValue.trim()) {
      setApplied(null);
      setOffset(0);
      return;
    }
    setApplied({ column: filterColumn, value: filterValue.trim(), mode: filterMode });
    setOffset(0);
  }, [filterColumn, filterValue, filterMode]);

  const clearFilter = useCallback(() => {
    setFilterColumn("");
    setFilterValue("");
    setApplied(null);
    setOrderBy("");
    setDescending(false);
    setOffset(0);
  }, []);

  const exportCsv = useCallback(async () => {
    if (!selectedKey) return;
    setExporting(true);
    try {
      const path = dbExportPath(selectedKey, {
        orderBy: orderBy || undefined,
        descending,
        filterColumn: applied?.column,
        filterValue: applied?.value,
        filterMode: applied?.mode,
      });
      const response = await fetch(`${apiBase()}${path}`, {
        headers: authToken ? { Authorization: `Bearer ${authToken}` } : {},
      });
      if (!response.ok) {
        pushToast("danger", `导出失败：${response.status} ${response.statusText || ""}`.trim());
        return;
      }
      const blob = await response.blob();
      downloadBlob(blob, `${rows?.view ?? `tb_${selectedKey}`}.csv`);
      pushToast("success", dbExportToast(rows, selectedKey));
    } catch (error) {
      pushToast("danger", `导出失败：${error instanceof Error ? error.message : String(error)}`);
    } finally {
      setExporting(false);
    }
  }, [selectedKey, orderBy, descending, applied, authToken, pushToast, rows]);

  if (!canRead) {
    return <p className="small-label long-zh">当前账号缺少「波形只读」权限，看不到数据浏览。</p>;
  }

  const listState: UiState = listLoading ? "loading" : listError ? "error" : tables.length === 0 ? "empty" : "real";
  const rowsState: UiState = rowsLoading && !rows ? "loading" : rowsError ? "error" : !rows || rows.returned === 0 ? "empty" : "real";

  return (
    <div data-region={`db.${kind}`}>
      <PageState
        region={`db.${kind}.tables`}
        state={listState}
        refreshing={listLoading && Boolean(list)}
        detail={listError ?? undefined}
        title={listState === "empty" ? "这一类还没有可查的表" : undefined}
      >
        {list ? (
          <>
            <p className="small-label long-zh" data-region={`db.${kind}.headline`}>
              {isRealtime ? dbRealtimeHeadline(tables) : dbHistoryHeadline(list)}
            </p>
            <p className="small-label long-zh">{list.caliber}</p>

            {isRealtime ? (
              <div className="db-cards" data-region="db.realtime.cards">
                {tables.map((table) => (
                  <button
                    key={table.key}
                    type="button"
                    className={`db-card${table.key === selectedKey ? " selected" : ""}`}
                    data-region={`db.card.${table.key}`}
                    onClick={() => selectTable(table.key)}
                  >
                    <span className="db-card-title">{table.title}</span>
                    <span className="db-card-view mono">{table.view}</span>
                    <strong>{table.row_count}</strong>
                    <span className="db-card-note">
                      验收文档 §{table.section} · {table.column_count} 列
                    </span>
                  </button>
                ))}
              </div>
            ) : (
              <div className="filters">
                <label>
                  台账
                  <select value={selectedKey} onChange={(event) => selectTable(event.target.value)}>
                    {tables.map((table) => (
                      <option key={table.key} value={table.key}>
                        {table.title}（{table.view} · {table.row_count} 行）
                      </option>
                    ))}
                  </select>
                </label>
                {isRealtime ? null : (
                  <button type="button" onClick={() => setTick((value) => value + 1)}>
                    刷新当前页
                  </button>
                )}
              </div>
            )}

            {isRealtime ? (
              <div className="filters">
                <label>
                  实时刷新
                  <select value={live ? "on" : "off"} onChange={(event) => setLive(event.target.value === "on")}>
                    <option value="on">{DB_REALTIME_REFRESH_MS / 1000} 秒自动刷新</option>
                    <option value="off">已暂停</option>
                  </select>
                </label>
                <button type="button" onClick={() => setTick((value) => value + 1)}>
                  立即刷新
                </button>
                <span className="small-label">
                  刷新时间：{rows?.generated_at || list.generated_at || "—"}
                </span>
              </div>
            ) : null}

            <div className="filters db-filters" data-region="db.filters">
              <label>
                排序列
                <select value={orderBy} onChange={(event) => { setOrderBy(event.target.value); setOffset(0); }}>
                  <option value="">默认顺序</option>
                  {columns.map((column) => (
                    <option key={column.name} value={column.name}>
                      {column.name}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                排序方向
                <select value={descending ? "desc" : "asc"} onChange={(event) => { setDescending(event.target.value === "desc"); setOffset(0); }}>
                  <option value="asc">升序</option>
                  <option value="desc">降序</option>
                </select>
              </label>
              <label>
                按哪一项筛
                <select value={filterColumn} onChange={(event) => setFilterColumn(event.target.value)}>
                  <option value="">不筛选</option>
                  {columns.map((column) => (
                    <option key={column.name} value={column.name}>
                      {column.name}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                筛什么值
                <input
                  value={filterValue}
                  placeholder="按文本比较"
                  onChange={(event) => setFilterValue(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") applyFilter();
                  }}
                />
              </label>
              <label>
                怎么匹配
                <select value={filterMode} onChange={(event) => setFilterMode(event.target.value === "equals" ? "equals" : "contains")}>
                  <option value="contains">包含</option>
                  <option value="equals">精确</option>
                </select>
              </label>
              <button type="button" data-region="db.filter.apply" onClick={applyFilter}>
                查询
              </button>
              <button type="button" data-region="db.filter.clear" onClick={clearFilter}>
                清空条件
              </button>
              <button type="button" data-region="db.export" disabled={exporting || !selectedKey} onClick={() => void exportCsv()}>
                {exporting ? "导出中…" : "导出表格文件（CSV，全部记录）"}
              </button>
            </div>

            <p className="small-label long-zh" data-region="db.rows.headline">
              {dbRowsHeadline(rows, rowsError)}
              {selected ? ` · ${dbKindLabel(selected.kind)}` : ""}
            </p>

            <PageState
              region="db.rows"
              state={rowsState}
              refreshing={rowsLoading && Boolean(rows)}
              detail={rowsError ?? undefined}
              title={rowsState === "empty" ? "这一页没有记录" : undefined}
            >
              {rows && rows.returned > 0 ? (
                <div className="table-scroll">
                  <table data-region="db.rows.table">
                    <thead>
                      <tr>
                        {columns.map((column) => (
                          <th key={column.name} title={column.source || undefined}>
                            {column.name}
                            {column.unit ? <span className="db-unit">（{column.unit}）</span> : null}
                          </th>
                        ))}
                      </tr>
                    </thead>
                    <tbody>
                      {rows.rows.map((row, index) => (
                        <tr key={`${rows.offset + index}`}>
                          {columns.map((column) => {
                            const value = row[column.name] ?? null;
                            return (
                              <td key={column.name} className="mono" data-null={value == null ? "true" : undefined}>
                                {dbCellText(value)}
                              </td>
                            );
                          })}
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              ) : null}
            </PageState>

            <div className="filters" data-region="db.pager">
              <button type="button" disabled={offset === 0 || rowsLoading} onClick={() => setOffset(Math.max(0, offset - DB_PAGE_SIZE))}>
                上一页
              </button>
              <button type="button" disabled={currentPage >= pages || rowsLoading} onClick={() => setOffset(offset + DB_PAGE_SIZE)}>
                下一页
              </button>
              <span className="small-label">
                第 {currentPage} / {pages} 页 · 共 {rows?.total ?? 0} 行 · 每页 {DB_PAGE_SIZE} 行
              </span>
            </div>
          </>
        ) : null}
      </PageState>
    </div>
  );
}

/** 历史库抬头：说明分页与筛选是服务端做，不是前端切片。 */
function dbHistoryHeadline(list: DbTableList): string {
  const total = list.tables.reduce((sum, table) => sum + table.row_count, 0);
  return `历史库共 ${list.tables.length} 张表：合计 ${total} 行；翻页、排序和筛选都由平台按条件直接查，不是只在本页已有的几条里挑。`;
}
