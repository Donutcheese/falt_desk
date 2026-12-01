import { useCallback, useEffect, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import { writePermissionHint } from "../shared/permissionUi.ts";
import { parseTowerCsv, type TowerDraft } from "./towerCsv.ts";

/**
 * docx 817 §4.3 段 88：故障杆塔与故障区间定位。
 * 台账按线路整线覆盖写入；诊断出「距 A 端」后由服务端换算区间并落库。
 */
type TowerRecord = {
  tower_no: number;
  name: string;
  distance_km: number;
  updated_at?: string;
};

type TowerLedger = {
  line_id: string;
  line_length_km: number | null;
  total: number;
  towers: TowerRecord[];
  caliber: string;
};

type SpanLocation = {
  line_id: string;
  from_tower: number | null;
  from_name: string;
  from_distance_km: number | null;
  to_tower: number | null;
  to_name: string;
  to_distance_km: number | null;
  offset_km: number;
  span_km: number;
  label: string;
};

export function TowerPanel() {
  const { token, can, pushToast, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [lineId, setLineId] = useState("");
  const [lineLength, setLineLength] = useState("");
  const [csv, setCsv] = useState("");
  const [ledger, setLedger] = useState<TowerLedger | null>(null);
  const [issues, setIssues] = useState<string[]>([]);
  const [spanDistance, setSpanDistance] = useState("");
  const [span, setSpan] = useState<SpanLocation | null>(null);
  const [busy, setBusy] = useState(false);

  const readonly = !can("parameters.write");

  const load = useCallback(
    async (target: string) => {
      if (!target.trim()) return;
      const result = await fetchJson<TowerLedger>(
        `/api/v2/lines/${encodeURIComponent(target.trim())}/towers`,
        authToken,
      );
      if (result.ok) setLedger(result.data);
      else {
        setLedger(null);
        pushToast("danger", result.failure.message);
      }
    },
    [authToken, fetchJson, pushToast],
  );

  useEffect(() => {
    void load(lineId);
  }, [lineId, load]);

  async function save() {
    const target = lineId.trim();
    if (!target) {
      pushToast("warning", "请先填写线路 ID。");
      return;
    }
    const parsed = parseTowerCsv(csv);
    setIssues(parsed.issues);
    if (parsed.issues.length > 0) {
      pushToast("warning", `台账有 ${parsed.issues.length} 处问题，未提交。`);
      return;
    }
    if (parsed.towers.length < 2) {
      pushToast("warning", "台账至少需要 2 基杆塔。");
      return;
    }
    const length = Number(lineLength.trim());
    const body: Record<string, unknown> = { towers: parsed.towers };
    if (Number.isFinite(length) && length > 0) body.line_length_km = length;
    setBusy(true);
    const result = await fetchJson<TowerLedger>(
      `/api/v2/lines/${encodeURIComponent(target)}/towers`,
      authToken,
      { method: "PUT", body: JSON.stringify(body) },
    );
    setBusy(false);
    if (result.ok) {
      setLedger(result.data);
      pushToast("success", `杆塔台账已保存：${result.data.total} 基。`);
    } else pushToast("danger", result.failure.message);
  }

  async function removeTower(towerNo: number) {
    const target = lineId.trim();
    if (!target) return;
    const result = await fetchJson(
      `/api/v2/lines/${encodeURIComponent(target)}/towers/${towerNo}`,
      authToken,
      { method: "DELETE" },
    );
    if (result.ok) {
      pushToast("success", `杆塔 ${towerNo} 已删除。`);
      void load(target);
    } else pushToast("danger", result.failure.message);
  }

  async function lookupSpan() {
    const target = lineId.trim();
    const distance = Number(spanDistance.trim());
    if (!target) {
      pushToast("warning", "请先填写线路 ID。");
      return;
    }
    if (!Number.isFinite(distance) || distance < 0) {
      pushToast("warning", "请输入非负的距 A 端距离（km）。");
      return;
    }
    const result = await fetchJson<{ span: SpanLocation; caliber: string }>(
      `/api/v2/lines/${encodeURIComponent(target)}/span?distance_km=${distance}`,
      authToken,
    );
    if (result.ok) setSpan(result.data.span);
    else {
      setSpan(null);
      pushToast("danger", result.failure.message);
    }
  }

  function describeTower(row: TowerRecord): string {
    return row.name ? `${row.tower_no}#（${row.name}）` : `${row.tower_no}#`;
  }

  const towers: TowerDraft[] | TowerRecord[] = ledger?.towers ?? [];

  return (
    <div className="correction-panel tower-panel">
      <h3>杆塔台账与故障区间</h3>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
        按线路维护整线杆塔台账（距 A 端 km 严格递增）。诊断给出「距 A 端」后换算成相邻两基之间的区间与区间内偏移，并随故障记录落库。
      </p></details>
      {readonly ? <p className="small-label long-zh">{writePermissionHint("parameters.write")}</p> : null}

      <div className="filters">
        <label>
          线路 ID
          <input
            value={lineId}
            onChange={(event) => {
              setLineId(event.target.value);
              setSpan(null);
            }}
            placeholder="如 line-a"
          />
        </label>
        <label>
          线路长度 km
          <input
            value={lineLength}
            onChange={(event) => setLineLength(event.target.value)}
            placeholder="如 100（可空）"
          />
        </label>
        <button type="button" onClick={() => void load(lineId)}>
          读取台账
        </button>
      </div>

      <div className="tower-import">
        <span className="small-label">批量导入（每行：杆塔号,名称,距A端km）</span>
        <textarea
          value={csv}
          onChange={(event) => setCsv(event.target.value)}
          rows={5}
          placeholder={"杆塔号,名称,距A端km\n1,固原变1#,0\n2,2#,20.5\n3,3#,40"}
        />
      </div>
      <div className="filters">
        <button type="button" onClick={() => void save()} disabled={busy || readonly}>
          {busy ? "保存中…" : "覆盖保存台账"}
        </button>
        <button type="button" className="ghost" onClick={() => void load(lineId)}>
          刷新
        </button>
      </div>
      {issues.length > 0 ? (
        <ul className="small-label long-zh">
          {issues.map((issue) => (
            <li key={issue}>{issue}</li>
          ))}
        </ul>
      ) : null}

      <div className="table-scroll">
        <table aria-label="杆塔台账">
          <thead>
            <tr>
              <th>杆塔号</th>
              <th>名称</th>
              <th>距 A 端 km</th>
              <th>更新时间</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {towers.map((row) => (
              <tr key={row.tower_no}>
                <td>{row.tower_no}#</td>
                <td>{row.name || "—"}</td>
                <td>{row.distance_km}</td>
                <td>{("updated_at" in row ? row.updated_at : "") || "—"}</td>
                <td>
                  <button
                    type="button"
                    className="ghost"
                    disabled={readonly}
                    onClick={() => void removeTower(row.tower_no)}
                  >
                    删除
                  </button>
                </td>
              </tr>
            ))}
            {towers.length === 0 ? (
              <tr>
                <td colSpan={5}>该线路暂无杆塔台账。没有台账时诊断仍给距离，但不给杆塔区间。</td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>

      <div className="filters">
        <label>
          距 A 端 km
          <input
            value={spanDistance}
            onChange={(event) => setSpanDistance(event.target.value)}
            placeholder="如 32.5"
          />
        </label>
        <button type="button" onClick={() => void lookupSpan()}>
          换算故障区间
        </button>
      </div>
      {span ? (
        <p className="small-label long-zh">
          区间 {span.label}，自 {span.from_name || `${span.from_tower ?? 0}#`} 起偏移 {span.offset_km} km（区间长{" "}
          {span.span_km} km）。
        </p>
      ) : null}
      <p className="small-label long-zh">
        {ledger?.caliber ??
          "台账口径：距 A 端以 A 端变电站为 0；越过末塔的落点标注为「末塔之后」，不做外推。"}
      </p>
    </div>
  );
}
