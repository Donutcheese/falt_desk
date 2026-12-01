import { useCallback, useEffect, useRef, useState } from "react";
import {
  useFormDraftString,
  useSessionFilters,
  useSessionScroll,
} from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";

type Props = { tables: string[] };

const PRIMARY_KEYS: Record<string, string> = {
  device_communications: "device_id",
  device_settings: "device_id",
  trunks: "trunk_id",
  branches: "branch_id",
  device_statuses: "device_id",
};

type LoadOptions = {
  /** 为 true 时用服务端 JSON 覆盖 formDrafts（显式「刷新」）。 */
  overwriteDrafts?: boolean;
};

function extractSavedRecord(payload: unknown, pkField: string): Record<string, unknown> | null {
  if (payload === null || typeof payload !== "object") return null;
  const record = (payload as { record?: unknown }).record;
  if (record === null || typeof record !== "object" || Array.isArray(record)) return null;
  const row = record as Record<string, unknown>;
  if (!(pkField in row)) return null;
  return row;
}

export function CompatDbTab({ tables }: Props) {
  const { token, can, pushToast, fetchJson, pageSessions } = useAppSession();
  const compatStore = pageSessions.storeFor("device-compat");
  const authToken = token ?? "";
  const [compatFilters, setCompatFilter] = useSessionFilters("device-compat", {
    tableId: tables[0] ?? "device_settings",
    selectedKey: "",
  });
  const tableId = String(compatFilters.tableId || tables[0] || "device_settings");
  const selectedKey = String(compatFilters.selectedKey);
  const [jsonDraft, setJsonDraft] = useFormDraftString("device-compat", `json.${tableId}.${selectedKey || "_new"}`, "{}");
  const [records, setRecords] = useState<Record<string, unknown>[]>([]);
  const [state, setState] = useState<"loading" | "real" | "empty" | "error">("loading");
  const [saveBusy, setSaveBusy] = useState(false);
  const listScrollRef = useRef<HTMLDivElement>(null);
  const onListScroll = useSessionScroll("device-compat", listScrollRef);
  const loadSeqRef = useRef(0);
  const readonly = tableId === "device_statuses" || tableId.startsWith("traveling_wave");

  const pk = PRIMARY_KEYS[tableId] ?? "id";

  const syncDraftsFromRows = useCallback(
    (rows: Record<string, unknown>[], nextKey: string, overwriteDrafts: boolean) => {
      const cur = compatStore.get();
      const formDrafts = { ...(cur.formDrafts ?? {}) } as Record<string, string>;
      if (nextKey) {
        const row = rows.find((r) => String(r[pk] ?? "") === nextKey);
        const draftKey = `json.${tableId}.${nextKey}`;
        if (overwriteDrafts || !(draftKey in formDrafts)) {
          formDrafts[draftKey] = JSON.stringify(row ?? {}, null, 2);
        }
      }
      compatStore.set({
        filters: { ...(cur.filters ?? {}), tableId, selectedKey: nextKey },
        formDrafts,
      });
    },
    [compatStore, pk, tableId],
  );

  const applySavedRowSnapshot = useCallback(
    (row: Record<string, unknown>) => {
      const key = String(row[pk] ?? "");
      if (!key) return;
      setRecords((prev) => {
        const idx = prev.findIndex((r) => String(r[pk] ?? "") === key);
        if (idx >= 0) {
          const next = [...prev];
          next[idx] = row;
          return next;
        }
        return [...prev, row];
      });
      const draftKey = `json.${tableId}.${key}`;
      const serialized = JSON.stringify(row, null, 2);
      const cur = compatStore.get();
      compatStore.set({
        filters: { ...(cur.filters ?? {}), tableId, selectedKey: key },
        formDrafts: { ...((cur.formDrafts ?? {}) as Record<string, string>), [draftKey]: serialized },
      });
    },
    [compatStore, pk, tableId],
  );

  const refreshRowFromServer = useCallback(
    async (rowKey: string) => {
      const seq = ++loadSeqRef.current;
      const result = await fetchJson<{ records: Record<string, unknown>[] }>(
        `/api/v1/tables/${encodeURIComponent(tableId)}/records`,
        authToken,
      );
      if (seq !== loadSeqRef.current) return;
      if (!result.ok) return;

      const rows = result.data.records;
      setRecords(rows);
      setState(rows.length ? "real" : "empty");

      const row = rows.find((r) => String(r[pk] ?? "") === rowKey);
      const cur = compatStore.get();
      const formDrafts = { ...(cur.formDrafts ?? {}) } as Record<string, string>;
      const draftKey = `json.${tableId}.${rowKey}`;
      if (row) {
        formDrafts[draftKey] = JSON.stringify(row, null, 2);
      }
      compatStore.set({
        filters: { ...(cur.filters ?? {}), tableId, selectedKey: rowKey },
        formDrafts,
      });
    },
    [authToken, compatStore, fetchJson, pk, tableId],
  );

  const load = useCallback(
    async (options: LoadOptions = {}) => {
      const overwriteDrafts = options.overwriteDrafts ?? false;
      const seq = ++loadSeqRef.current;
      setState("loading");
      const result = await fetchJson<{ records: Record<string, unknown>[] }>(
        `/api/v1/tables/${encodeURIComponent(tableId)}/records`,
        authToken,
      );
      if (seq !== loadSeqRef.current) return;
      if (result.ok) {
        const rows = result.data.records;
        setRecords(rows);
        setState(rows.length ? "real" : "empty");
        const keys = rows.map((row) => String(row[pk] ?? ""));
        const cur = compatStore.get();
        const preserved = String((cur.filters as { selectedKey?: string } | undefined)?.selectedKey ?? "");
        const nextKey = preserved && keys.includes(preserved) ? preserved : keys[0] ?? "";
        syncDraftsFromRows(rows, nextKey, overwriteDrafts);
      } else setState("error");
    },
    [tableId, authToken, pk, compatStore, fetchJson, syncDraftsFromRows],
  );

  useEffect(() => {
    void load();
  }, [load]);

  function abandonEditsForSelection() {
    if (saveBusy) return;
    if (!selectedKey) {
      pushToast("info", "请先在列表里选中一条记录，再执行这一步。");
      return;
    }
    const row = records.find((r) => String(r[pk] ?? "") === selectedKey);
    setJsonDraft(JSON.stringify(row ?? {}, null, 2));
    pushToast("info", "已放弃未保存的修改，内容恢复为台账里的最新值。");
  }

  async function createRecord(event: React.FormEvent) {
    event.preventDefault();
    if (saveBusy || !can("parameters.write") || readonly) {
      pushToast("warning", "这张表只能看不能改：该表在平台里是只读的，或当前账号没有参数写入权限。");
      return;
    }
    let body: unknown;
    try {
      body = JSON.parse(jsonDraft);
    } catch {
      pushToast("danger", "记录文本格式不对：请检查花括号、引号和逗号是否成对，改好后再试。");
      return;
    }
    setSaveBusy(true);
    try {
      const result = await fetchJson<{ record?: Record<string, unknown> }>(
        `/api/v1/tables/${encodeURIComponent(tableId)}/records`,
        authToken,
        {
          method: "POST",
          body: JSON.stringify({ record: body }),
        },
      );
      if (!result.ok) {
        pushToast("danger", result.failure.message);
        return;
      }
      pushToast("success", "已新建一条记录。");
      const saved = extractSavedRecord(result.data, pk);
      if (saved) {
        applySavedRowSnapshot(saved);
        return;
      }
      const inferredKey =
        body && typeof body === "object" && !Array.isArray(body) ? String((body as Record<string, unknown>)[pk] ?? "") : "";
      if (inferredKey) {
        await refreshRowFromServer(inferredKey);
      } else {
        await load();
      }
    } finally {
      setSaveBusy(false);
    }
  }

  async function updateRecord(event: React.FormEvent) {
    event.preventDefault();
    if (saveBusy || !selectedKey || readonly) return;
    let body: unknown;
    try {
      body = JSON.parse(jsonDraft);
    } catch {
      pushToast("danger", "记录文本格式不对：请检查花括号、引号和逗号是否成对，改好后再试。");
      return;
    }
    setSaveBusy(true);
    try {
      const result = await fetchJson<{ record?: Record<string, unknown> }>(
        `/api/v1/parameters/${encodeURIComponent(tableId)}/${encodeURIComponent(selectedKey)}`,
        authToken,
        { method: "PUT", body: JSON.stringify({ record: body }) },
      );
      if (!result.ok) {
        pushToast("danger", result.failure.message);
        return;
      }
      pushToast("success", "已保存修改。");
      const saved = extractSavedRecord(result.data, pk);
      if (saved) {
        applySavedRowSnapshot(saved);
        return;
      }
      await refreshRowFromServer(selectedKey);
    } finally {
      setSaveBusy(false);
    }
  }

  async function deleteRecord() {
    if (saveBusy || !selectedKey || readonly) return;
    if (!window.confirm(`删除「${tableId}」里键为 ${selectedKey} 的记录？删除后不能再从这里找回。`)) return;
    setSaveBusy(true);
    try {
      const result = await fetchJson(
        `/api/v1/parameters/${encodeURIComponent(tableId)}/${encodeURIComponent(selectedKey)}`,
        authToken,
        { method: "DELETE" },
      );
      if (result.ok || result.failure.status === 204) {
        pushToast("success", "已删除这条记录。");
        setCompatFilter("selectedKey", "");
        void load();
      } else pushToast("danger", result.failure.message);
    } finally {
      setSaveBusy(false);
    }
  }

  const editorDisabled = saveBusy || readonly;

  return (
    <PageState
      region="device.params"
      state={state === "loading" ? "loading" : state === "empty" ? "empty" : state === "error" ? "error" : "real"}
    >
      <div className="filters">
        <label>
          数据表（已开放修改）
          <select value={tableId} onChange={(e) => setCompatFilter("tableId", e.target.value)}>
            {tables.map((id) => (
              <option key={id} value={id}>
                {id}
              </option>
            ))}
          </select>
        </label>
        <button type="button" disabled={saveBusy} onClick={() => void load({ overwriteDrafts: true })}>
          刷新
        </button>
      </div>
      <div className="table-scroll" ref={listScrollRef} onScroll={onListScroll}>
        <table aria-label="兼容库">
          <thead>
            <tr>
              <th>记录键</th>
              <th>内容摘要</th>
            </tr>
          </thead>
          <tbody>
            {records.map((row) => {
              const key = String(row[pk] ?? "");
              return (
                <tr
                  key={key || JSON.stringify(row)}
                  className={key === selectedKey ? "selected" : ""}
                  onClick={() => {
                    if (saveBusy) return;
                    const cur = compatStore.get();
                    const draftKey = `json.${tableId}.${key}`;
                    const formDrafts = { ...(cur.formDrafts ?? {}) } as Record<string, string>;
                    if (!(draftKey in formDrafts)) {
                      formDrafts[draftKey] = JSON.stringify(row, null, 2);
                    }
                    compatStore.set({
                      filters: { ...(cur.filters ?? {}), tableId, selectedKey: key },
                      formDrafts,
                    });
                  }}
                >
                  <td className="mono">{key || "—"}</td>
                  <td className="mono">{JSON.stringify(row).slice(0, 100)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      <form className="filters" onSubmit={(e) => void createRecord(e)}>
        <label>
          记录文本（{readonly ? "只读" : "可改"}）
          <textarea
            rows={8}
            value={jsonDraft}
            onChange={(e) => setJsonDraft(e.target.value)}
            style={{ width: "100%" }}
            readOnly={editorDisabled}
            disabled={saveBusy}
          />
        </label>
        <button type="submit" className="primary" disabled={saveBusy || !can("parameters.write") || readonly}>
          新建记录
        </button>
        <button type="button" disabled={saveBusy || !selectedKey || readonly} onClick={(e) => void updateRecord(e)}>
          保存修改
        </button>
        <button type="button" disabled={saveBusy || !selectedKey || readonly} onClick={() => void deleteRecord()}>
          删除这条
        </button>
        <button type="button" disabled={saveBusy || !selectedKey || readonly} onClick={() => abandonEditsForSelection()}>
          撤销未保存的修改
        </button>
      </form>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label">
        本页是台账的兜底修改入口：日常巡检不用它，只有某条记录必须手工纠正、而业务页面没留修改口子时才来这里。上方选一张数据表，中间列出该表的记录，下方按记录文本（JSON 格式：花括号里写字段名和值）逐条改。
        本页做不到：不能自己写查询语句、不能新增字段；格式填错会直接提示且不写进台账。改完点「保存修改」；「刷新」会用台账里的最新值覆盖正在编辑的内容，「撤销未保存的修改」只恢复当前这一条。
      </p></details>
    </PageState>
  );
}
