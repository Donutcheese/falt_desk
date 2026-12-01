import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useSessionFilters } from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";
import { writePermissionHint } from "../shared/permissionUi.ts";
import { apiBase, downloadBlob } from "../../api/index.ts";
import { parseParamCsv, type ParamRow } from "./paramCsv.ts";

type ParamVersion = {
  version: number;
  action: string;
  snapshot: ParamRow;
  actor: string;
  created_at: string;
};

type ImportSummary = {
  dry_run: boolean;
  total: number;
  created: number;
  updated: number;
};

const PARAM_TABLE = "device_settings";
const PARAM_KEY_FIELD = "device_id";

/** UI-11：参数库 desired（写入值）与 statuses 表 applied（回读）分列；v2 提供版本留痕、回滚与批量导入导出。 */
export function DeviceParamsPanel() {
  const { token, health, can, pushToast, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [desired, setDesired] = useState<ParamRow[]>([]);
  const [applied, setApplied] = useState<ParamRow[]>([]);
  const [state, setState] = useState<"loading" | "real" | "empty">("loading");
  const [paramFilters, setParamFilter] = useSessionFilters("device-params", { deviceId: "", ratio: "1" });
  const deviceId = paramFilters.deviceId;
  const ratio = paramFilters.ratio;
  const [busy, setBusy] = useState(false);
  const [versions, setVersions] = useState<ParamVersion[]>([]);
  const [versionKey, setVersionKey] = useState("");
  const [importSummary, setImportSummary] = useState<ImportSummary | null>(null);
  const [dryRun, setDryRun] = useState(true);
  const importInput = useRef<HTMLInputElement | null>(null);

  const load = useCallback(async () => {
    setState("loading");
    const settings = await fetchJson<{ records: ParamRow[] }>(`/api/v2/parameters/${PARAM_TABLE}?limit=200`, authToken);
    const statuses = await fetchJson<{ records: ParamRow[] }>("/api/v1/parameters/device_statuses", authToken);
    if (settings.ok) setDesired(settings.data.records);
    if (statuses.ok) setApplied(statuses.data.records);
    setState(settings.ok && settings.data.records.length ? "real" : "empty");
  }, [token]);

  useEffect(() => {
    void load();
  }, [load]);

  const merged = useMemo(() => {
    const statusByDevice = new Map<string, ParamRow>();
    for (const row of applied) {
      const id = String(row.device_id ?? "");
      if (id) statusByDevice.set(id, row);
    }
    return desired.map((row) => {
      const id = String(row.device_id ?? "");
      return { desired: row, applied: statusByDevice.get(id) ?? null };
    });
  }, [desired, applied]);

  async function updateExisting(key: string, record: ParamRow) {
    const result = await fetchJson(`/api/v2/parameters/${PARAM_TABLE}/${encodeURIComponent(key)}`, authToken, {
      method: "PUT",
      body: JSON.stringify({ record }),
    });
    if (result.ok) {
      pushToast("success", "定值已下发到参数库，并留了一个新版本。");
      void load();
    } else pushToast("danger", result.failure.message);
  }

  async function saveSettings(event: React.FormEvent) {
    event.preventDefault();
    if (!can("parameters.write")) {
      pushToast("warning", writePermissionHint("parameters.write"));
      return;
    }
    setBusy(true);
    const result = await fetchJson(`/api/v2/parameters/${PARAM_TABLE}/${encodeURIComponent(deviceId)}`, authToken, {
      method: "PUT",
      body: JSON.stringify({ record: { [PARAM_KEY_FIELD]: deviceId, ratio: Number(ratio) } }),
    });
    setBusy(false);
    if (result.ok) {
      pushToast("success", "定值已记进参数库（这里记的是「要下发」的值）；装置实际是否照此执行，要等装置回读后看「装置回读的定值」那一列。");
      void load();
    } else pushToast("danger", result.failure.message);
  }

  async function loadVersions(key: string) {
    if (!key) {
      pushToast("warning", "先填要查版本的装置 ID（device_id）。");
      return;
    }
    const result = await fetchJson<{ versions: ParamVersion[] }>(
      `/api/v2/parameters/${PARAM_TABLE}/${encodeURIComponent(key)}/versions`,
      authToken,
    );
    if (result.ok) {
      setVersions(result.data.versions);
      if (result.data.versions.length === 0) pushToast("info", "这台装置还没有改过定值，没有历史版本。");
    } else pushToast("danger", result.failure.message);
  }

  async function rollback(key: string, version: number) {
    if (!can("parameters.write")) {
      pushToast("warning", writePermissionHint("parameters.write"));
      return;
    }
    setBusy(true);
    const result = await fetchJson(
      `/api/v2/parameters/${PARAM_TABLE}/${encodeURIComponent(key)}/rollback`,
      authToken,
      { method: "POST", body: JSON.stringify({ version }) },
    );
    setBusy(false);
    if (result.ok) {
      pushToast("success", `已回滚到第 ${version} 版，并留了一条「回滚」记录。`);
      void load();
      void loadVersions(key);
    } else pushToast("danger", result.failure.message);
  }

  async function exportParams() {
    const response = await fetch(`${apiBase}/api/v2/parameters/${PARAM_TABLE}?format=csv`, {
      headers: { authorization: `Bearer ${authToken}` },
    });
    if (!response.ok) {
      pushToast("danger", `导出失败（平台返回 ${response.status}），请稍后重试。`);
      return;
    }
    downloadBlob(await response.blob(), `${PARAM_TABLE}.csv`);
    pushToast("success", "定值已导出成表格文件（CSV）。");
  }

  async function importParams() {
    if (!can("parameters.write")) {
      pushToast("warning", writePermissionHint("parameters.write"));
      return;
    }
    const file = importInput.current?.files?.[0];
    if (!file) {
      pushToast("warning", "先选择一个定值文件（逗号分隔的表格 CSV，或纯文本的数据文件 JSON）。");
      return;
    }
    const text = await file.text();
    let records: ParamRow[] = [];
    if (file.name.toLowerCase().endsWith(".json")) {
      const parsed = JSON.parse(text) as { records?: ParamRow[] } | ParamRow[];
      records = Array.isArray(parsed) ? parsed : (parsed.records ?? []);
    } else {
      records = parseParamCsv(text);
    }
    const payload = {
      dry_run: dryRun,
      records: records
        .filter((record) => record[PARAM_KEY_FIELD] !== undefined)
        .map((record) => ({ record_key: String(record[PARAM_KEY_FIELD]), record })),
    };
    if (payload.records.length === 0) {
      pushToast("warning", `文件里没有可导入的定值：每一行都要有 ${PARAM_KEY_FIELD}（装置 ID）这一列。`);
      return;
    }
    setBusy(true);
    const result = await fetchJson<ImportSummary>(`/api/v2/parameters/${PARAM_TABLE}`, authToken, {
      method: "POST",
      body: JSON.stringify(payload),
    });
    setBusy(false);
    if (result.ok) {
      setImportSummary(result.data);
      pushToast(
        "success",
        result.data.dry_run
          ? `校验通过：会新增 ${result.data.created} 条、更新 ${result.data.updated} 条定值（本次没有真的写入）。`
          : `导入完成：新增 ${result.data.created} 条、更新 ${result.data.updated} 条定值。`,
      );
      if (!result.data.dry_run) void load();
    } else pushToast("danger", result.failure.message);
  }

  return (
    <PageState region="device.params" state={state === "loading" ? "loading" : state === "empty" ? "empty" : "real"}>
      {!can("parameters.write") ? <p className="small-label">{writePermissionHint("parameters.write")}</p> : null}
      <form className="filters" onSubmit={(e) => void saveSettings(e)}>
        <label>
          装置 ID（要下发的值）
          <input value={deviceId} onChange={(e) => setParamFilter("deviceId", e.target.value)} required />
        </label>
        <label>
          变比（ratio）
          <input value={ratio} onChange={(e) => setParamFilter("ratio", e.target.value)} />
        </label>
        <button type="submit" className="primary" disabled={busy || !health.online || !can("parameters.write")}>
          {busy ? "写入中…" : "保存定值到参数库"}
        </button>
      </form>
      <div className="table-scroll">
        <table className="param-table" aria-label="要下发的定值与装置回读的定值">
          <thead>
            <tr>
              <th>装置 ID</th>
              <th>要下发的定值</th>
              <th>装置回读的定值</th>
              <th>版本 / 回滚</th>
            </tr>
          </thead>
          <tbody>
            {merged.map((row) => (
              <tr key={String(row.desired.device_id)}>
                <td className="mono">{String(row.desired.device_id ?? "—")}</td>
                <td className="mono">{JSON.stringify(row.desired)}</td>
                <td className="mono">{row.applied ? JSON.stringify(row.applied) : "—（装置还没回读）"}</td>
                <td>
                  <button
                    type="button"
                    onClick={() => {
                      const key = String(row.desired.device_id ?? "");
                      setVersionKey(key);
                      void loadVersions(key);
                    }}
                  >
                    查看版本
                  </button>
                </td>
              </tr>
            ))}
            {merged.length === 0 ? (
              <tr>
                <td colSpan={4}>参数库里还没有定值记录。</td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      {merged[0] ? (
        <button
          type="button"
          onClick={() => void updateExisting(String(merged[0].desired.device_id), { ...merged[0].desired, ratio: Number(ratio) })}
        >
          把当前变比保存到第一行
        </button>
      ) : null}

      <section className="param-library">
        <h3>参数版本、回滚与批量导入导出</h3>
        <details className="operator-help"><summary>操作说明</summary><p className="small-label">
          定值每改一次就留一个版本：下面按版本倒序列出，点「回滚到此版本」会把那一版的内容写回参数库，并另外留一条「回滚」记录，方便事后对账。
          整批导入（表格文件 CSV 或数据文件 JSON）先整批校验：任意一条不合格，整批都不写入，不会只导一半。
        </p></details>
        <div className="filters">
          <label>
            装置 ID（device_id）
            <input value={versionKey} onChange={(e) => setVersionKey(e.target.value)} placeholder="如 dev-a" />
          </label>
          <button type="button" onClick={() => void loadVersions(versionKey)} disabled={!health.online}>
            查询历史版本
          </button>
          <button type="button" onClick={() => void exportParams()} disabled={!health.online}>
            导出 CSV
          </button>
        </div>
        {versions.length > 0 ? (
          <div className="table-scroll">
            <table aria-label="参数历史版本">
              <thead>
                <tr>
                  <th>版本</th>
                  <th>动作</th>
                  <th>操作人</th>
                  <th>时间</th>
                  <th>快照</th>
                  <th>操作</th>
                </tr>
              </thead>
              <tbody>
                {versions.map((item) => (
                  <tr key={item.version}>
                    <td className="mono">v{item.version}</td>
                    <td>
                      <span className="badge info">{item.action}</span>
                    </td>
                    <td>{item.actor || "—"}</td>
                    <td className="mono">{item.created_at}</td>
                    <td className="mono alarm-detail-cell">{JSON.stringify(item.snapshot)}</td>
                    <td>
                      <button
                        type="button"
                        disabled={busy || !can("parameters.write")}
                        onClick={() => void rollback(versionKey, item.version)}
                      >
                        回滚到此版本
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
        <div className="filters">
          <label>
            定值文件（CSV 表格 / JSON 数据文件）
            <input ref={importInput} type="file" accept=".csv,.json" />
          </label>
          <label className="inline-check">
            <input type="checkbox" checked={dryRun} onChange={(e) => setDryRun(e.target.checked)} />
            只校验，先不写入
          </label>
          <button type="button" className="primary" onClick={() => void importParams()} disabled={busy || !can("parameters.write")}>
            {busy ? "处理中…" : dryRun ? "校验文件" : "批量导入"}
          </button>
        </div>
        {importSummary ? (
          <p className="small-label">
            {importSummary.dry_run ? "校验结果" : "导入结果"}：共 {importSummary.total} 条，新增 {importSummary.created} 条、
            更新 {importSummary.updated} 条。
          </p>
        ) : null}
      </section>

      <details className="operator-help"><summary>操作说明</summary><p className="small-label">平台提示保存成功，只说明定值已记进参数库，不代表装置已经照此执行；最右列「装置回读的定值」是装置自己回读上来的，不是当场确认的回执。</p></details>
    </PageState>
  );
}

