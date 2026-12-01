import { useEffect, useMemo, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { PageState, type UiState } from "../shared/PageState";
import { DatabaseUsagePanel } from "./DatabaseUsagePanel";
import { DbBrowserPanel } from "./DbBrowserPanel";
import {
  catalogHeadline,
  cellText,
  columnKindLabel,
  rowCountOf,
  rowsHeadline,
  tableCaliber,
  tableOptionLabel,
  type DocxCatalog,
  type DocxRows,
  type DocxTable,
} from "./docxSchema.ts";

/**
 * 数据字典页（docx 段 117–225 第 6 章「数据表结构」）。
 *
 * 甲方按表名/列名验收时，这一页把 12 张视图、每张表的列口径与取样行摆出来：
 * 列名用 docx 原文，平台没有的数据源明确标 NULL 并写原因，不做第二套存储。
 */
export function SchemaPage() {
  const { token, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("waves.read");
  const canAudit = can("audit.read");

  const [catalog, setCatalog] = useState<DocxCatalog | null>(null);
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const [catalogLoading, setCatalogLoading] = useState(true);
  const [selectedKey, setSelectedKey] = useState("");
  // 需求⑤：数据字典保留为「字典」页签，新增实时库/历史库两个只读浏览页签。
  const [tab, setTab] = useState<"dict" | "realtime" | "history" | "usage">("dict");

  const [rows, setRows] = useState<DocxRows | null>(null);
  const [rowsError, setRowsError] = useState<string | null>(null);
  const [rowsLoading, setRowsLoading] = useState(false);

  useEffect(() => {
    if (!canRead) {
      setCatalogLoading(false);
      return;
    }
    let cancelled = false;
    setCatalogLoading(true);
    void fetchJson<DocxCatalog>("/api/v2/compat/docx-tables", authToken).then((result) => {
      if (cancelled) return;
      setCatalogLoading(false);
      if (!result.ok) {
        setCatalogError(result.failure.message || "数据表目录读取失败");
        return;
      }
      setCatalogError(null);
      setCatalog(result.data);
      setSelectedKey((current) => current || (result.data.tables[0]?.key ?? ""));
    });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken]);

  const table: DocxTable | null = useMemo(
    () => catalog?.tables.find((item) => item.key === selectedKey) ?? null,
    [catalog, selectedKey],
  );

  useEffect(() => {
    if (!canRead || !selectedKey) return;
    let cancelled = false;
    setRowsLoading(true);
    void fetchJson<DocxRows>(`/api/v2/compat/docx-tables/${encodeURIComponent(selectedKey)}/rows?limit=20`, authToken)
      .then((result) => {
        if (cancelled) return;
        setRowsLoading(false);
        if (!result.ok) {
          setRows(null);
          setRowsError(result.failure.message || "取样行读取失败");
          return;
        }
        setRowsError(null);
        setRows(result.data);
      });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken, selectedKey]);

  if (!canRead) {
    return <p className="small-label long-zh">当前账号缺少「波形只读」权限，看不到数据字典。</p>;
  }

  const catalogState: UiState = catalogLoading
    ? "loading"
    : catalogError
      ? "error"
      : !catalog || catalog.tables.length === 0
        ? "empty"
        : "real";

  const rowsState: UiState = rowsLoading ? "loading" : rowsError ? "error" : !rows ? "empty" : rows.returned === 0 ? "empty" : "real";

  return (
    <div data-region="schema.page">
      <div className="page-tabs db-browser-tabs" data-region="schema.tabs">
        <button type="button" className={tab === "dict" ? "selected" : ""} data-region="schema.tab.dict" onClick={() => setTab("dict")}>
          数据字典
        </button>
        <button type="button" className={tab === "realtime" ? "selected" : ""} data-region="schema.tab.realtime" onClick={() => setTab("realtime")}>
          实时库（最新值）
        </button>
        <button type="button" className={tab === "history" ? "selected" : ""} data-region="schema.tab.history" onClick={() => setTab("history")}>
          历史库（可分页查）
        </button>
        <button type="button" className={tab === "usage" ? "selected" : ""} data-region="schema.tab.usage" onClick={() => setTab("usage")}>
          库容与保留
        </button>
      </div>
      {tab === "realtime" ? <DbBrowserPanel kind="realtime" /> : null}
      {tab === "history" ? <DbBrowserPanel kind="history" /> : null}
      {tab === "usage" ? <DatabaseUsagePanel /> : null}
      {tab === "dict" ? (
      <PageState
        region="schema.catalog"
        state={catalogState}
        detail={catalogError ?? undefined}
        title={catalogState === "empty" ? "数据表目录为空" : undefined}
      >
        {catalog ? (
          <>
            <p className="small-label long-zh" data-region="schema.catalog.headline">
              {catalogHeadline(catalog)}
            </p>
            <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
              这一页把整套台账的列清单摆出来：每张表有哪些列、每列什么含义、单位是什么、值来自哪里；列名与列序按验收文档原文（含「预留接口1~10」），数值实时从正式表取。
              按列名核对验收、或想查某个数字落在哪一项时用它；写数据请回对应业务页面——这一页改不了任何内容，也不是另一套存储。
              `audit_log` 这一张需要「审计日志只读」权限。
            </p></details>
            <div className="filters">
              <label>
                台账
                <select value={selectedKey} onChange={(event) => setSelectedKey(event.target.value)}>
                  {catalog.tables.map((item) => (
                    <option key={item.key} value={item.key}>
                      {tableOptionLabel(item, rowCountOf(catalog, item))}
                    </option>
                  ))}
                </select>
              </label>
              <button type="button" onClick={() => setSelectedKey((current) => current || (catalog.tables[0]?.key ?? ""))}>
                刷新目录
              </button>
            </div>

            {table ? (
              <section className="panel" data-region="schema.table">
                <h3>{table.title}</h3>
                <p className="small-label long-zh" data-region="schema.table.caliber">
                  {tableCaliber(table)}
                  {canAudit || table.key !== "audit_log" ? "" : "（当前账号无审计日志权限）"}
                </p>
                <p className="small-label long-zh">数据来自：{table.origin}</p>
                <p className="small-label long-zh">统计口径：{table.caliber}</p>

                <h4>列清单</h4>
                <div className="table-scroll">
                  <table>
                    <thead>
                      <tr>
                        <th>列名（按验收文档）</th>
                        <th>类型</th>
                        <th>单位</th>
                        <th>数据来自</th>
                      </tr>
                    </thead>
                    <tbody>
                      {table.columns.map((column) => (
                        <tr key={column.name} data-empty={column.empty ? "true" : undefined}>
                          <td>{column.name}</td>
                          <td>{columnKindLabel(column.kind)}</td>
                          <td>{column.unit || "—"}</td>
                          <td className="long-zh">{column.source}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>

                <h4>取样行</h4>
                <p className="small-label long-zh" data-region="schema.rows.headline">
                  {rowsHeadline(rows, rowsError)}
                </p>
                <PageState region="schema.rows" state={rowsState} detail={rowsError ?? undefined}>
                  {rows && rows.returned > 0 ? (
                    <div className="table-scroll">
                      <table>
                        <thead>
                          <tr>
                            {table.columns.map((column) => (
                              <th key={column.name}>{column.name}</th>
                            ))}
                          </tr>
                        </thead>
                        <tbody>
                          {rows.rows.map((row, index) => (
                            <tr key={index}>
                              {table.columns.map((column) => (
                                <td key={column.name} className="mono" data-null={row[column.name] == null ? "true" : undefined}>
                                  {cellText(row[column.name])}
                                </td>
                              ))}
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  ) : null}
                </PageState>
              </section>
            ) : null}
          </>
        ) : null}
      </PageState>
      ) : null}
    </div>
  );
}
