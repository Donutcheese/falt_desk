import { useCallback, useEffect, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import { writePermissionHint } from "../shared/permissionUi.ts";

/**
 * docx 817 §4.3 数据修正：线路级环境参数（温度 / 显式波速系数）与装置级设备误差
 * （幅值增益 / 零漂）。修正只在诊断时读取，不改写已入库波形。
 */
type Correction = {
  correction_id: string;
  scope: string;
  target_id: string;
  temperature_c: number | null;
  wave_speed_factor: number | null;
  amplitude_gain: number | null;
  amplitude_offset: number | null;
  source: string;
  note: string;
  updated_at: string;
  updated_by: string;
};

type CorrectionForm = {
  scope: "line" | "device";
  targetId: string;
  temperature: string;
  factor: string;
  gain: string;
  offset: string;
  note: string;
};

const EMPTY_FORM: CorrectionForm = {
  scope: "line",
  targetId: "",
  temperature: "",
  factor: "",
  gain: "",
  offset: "",
  note: "",
};

function scopeLabel(scope: string): string {
  return scope === "device" ? "装置级" : "线路级";
}

function describe(correction: Correction): string {
  const parts: string[] = [];
  if (correction.temperature_c !== null) parts.push(`温度 ${correction.temperature_c} ℃`);
  if (correction.wave_speed_factor !== null) parts.push(`波速系数 ×${correction.wave_speed_factor}`);
  if (correction.amplitude_gain !== null) parts.push(`幅值增益 ×${correction.amplitude_gain}`);
  if (correction.amplitude_offset !== null) parts.push(`零漂 ${correction.amplitude_offset}`);
  return parts.length ? parts.join("，") : "—";
}

function optionalNumber(raw: string): number | undefined {
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  const value = Number(trimmed);
  return Number.isFinite(value) ? value : undefined;
}

export function CorrectionPanel() {
  const { token, can, pushToast, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [records, setRecords] = useState<Correction[]>([]);
  const [scopeFilter, setScopeFilter] = useState("");
  const [targetFilter, setTargetFilter] = useState("");
  const [form, setForm] = useState<CorrectionForm>(EMPTY_FORM);
  const [busy, setBusy] = useState(false);
  const [suggestion, setSuggestion] = useState("");

  const load = useCallback(async () => {
    const params = new URLSearchParams();
    if (scopeFilter) params.set("scope", scopeFilter);
    if (targetFilter.trim()) params.set("target_id", targetFilter.trim());
    const suffix = params.toString() ? `?${params.toString()}` : "";
    const result = await fetchJson<{ records: Correction[]; caliber: string }>(
      `/api/v2/corrections${suffix}`,
      authToken,
    );
    if (result.ok) setRecords(result.data.records);
    else pushToast("danger", result.failure.message);
  }, [authToken, scopeFilter, targetFilter, fetchJson, pushToast]);

  useEffect(() => {
    void load();
  }, [load]);

  function edit(correction: Correction) {
    setForm({
      scope: correction.scope === "device" ? "device" : "line",
      targetId: correction.target_id,
      temperature: correction.temperature_c === null ? "" : String(correction.temperature_c),
      factor: correction.wave_speed_factor === null ? "" : String(correction.wave_speed_factor),
      gain: correction.amplitude_gain === null ? "" : String(correction.amplitude_gain),
      offset: correction.amplitude_offset === null ? "" : String(correction.amplitude_offset),
      note: correction.note ?? "",
    });
  }

  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (!form.targetId.trim()) {
      pushToast("warning", "先填目标：线路级填线路编号（line_id），装置级填装置 ID（device_id）。");
      return;
    }
    const body: Record<string, unknown> = {
      scope: form.scope,
      target_id: form.targetId.trim(),
      note: form.note.trim(),
    };
    if (form.scope === "line") {
      const temperature = optionalNumber(form.temperature);
      const factor = optionalNumber(form.factor);
      if (temperature !== undefined) body.temperature_c = temperature;
      if (factor !== undefined) body.wave_speed_factor = factor;
      if (temperature === undefined && factor === undefined) {
        pushToast("warning", "线路级修正至少要填温度或波速系数之一。");
        return;
      }
    } else {
      const gain = optionalNumber(form.gain);
      const offset = optionalNumber(form.offset);
      if (gain !== undefined) body.amplitude_gain = gain;
      if (offset !== undefined) body.amplitude_offset = offset;
      if (gain === undefined && offset === undefined) {
        pushToast("warning", "装置级修正至少要填幅值增益或零漂之一。");
        return;
      }
    }
    setBusy(true);
    const result = await fetchJson("/api/v2/corrections", authToken, {
      method: "PUT",
      body: JSON.stringify(body),
    });
    setBusy(false);
    if (result.ok) {
      pushToast("success", "修正配置已保存，下次诊断按新配置计算。");
      setForm(EMPTY_FORM);
      void load();
    } else pushToast("danger", result.failure.message);
  }

  async function remove(correction: Correction) {
    const result = await fetchJson(`/api/v2/corrections/${correction.correction_id}`, authToken, {
      method: "DELETE",
    });
    if (result.ok) {
      pushToast("success", "修正配置已删除。");
      void load();
    } else pushToast("danger", result.failure.message);
  }

  async function askSuggestion() {
    const target = form.targetId.trim();
    if (!target) {
      pushToast("warning", "先填目标 ID，再请求修正建议。");
      return;
    }
    const result = await fetchJson<{ available: boolean; message: string }>(
      "/api/v2/corrections/suggest",
      authToken,
      { method: "POST", body: JSON.stringify({ scope: form.scope, target_id: target }) },
    );
    if (result.ok) {
      setSuggestion(result.data.message);
      pushToast(result.data.available ? "success" : "info", result.data.message);
    } else pushToast("danger", result.failure.message);
  }

  const readonly = !can("analysis.run");

  return (
    <div className="correction-panel">
      <h3>数据修正（环境参数与设备误差）</h3>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
        线路级修正作用于波速（按温度换算或直接给波速系数），装置级修正作用于样点幅值。什么时候用：现场实测温度与标定温度差得多、或装置本身有增益偏差、零漂需要补一下时，在这里填一次。这里只影响诊断计算，不改写已入库的波形，也不动原始录波文件。
      </p></details>
      {readonly ? <p className="small-label long-zh">{writePermissionHint("analysis.run")}</p> : null}

      <form className="filters" onSubmit={save}>
        <label>
          修正范围
          <select
            value={form.scope}
            onChange={(event) =>
              setForm({ ...form, scope: event.target.value === "device" ? "device" : "line" })
            }
          >
            <option value="line">线路级（环境参数）</option>
            <option value="device">装置级（设备误差）</option>
          </select>
        </label>
        <label>
          {form.scope === "device" ? "装置 ID" : "线路 ID"}
          <input
            value={form.targetId}
            onChange={(event) => setForm({ ...form, targetId: event.target.value })}
            placeholder={form.scope === "device" ? "如 dev-a" : "如 line-a"}
          />
        </label>
        {form.scope === "line" ? (
          <>
            <label>
              现场温度 ℃
              <input
                value={form.temperature}
                onChange={(event) => setForm({ ...form, temperature: event.target.value })}
                placeholder="如 35"
              />
            </label>
            <label>
              波速系数
              <input
                value={form.factor}
                onChange={(event) => setForm({ ...form, factor: event.target.value })}
                placeholder="如 1.02"
              />
            </label>
          </>
        ) : (
          <>
            <label>
              幅值增益
              <input
                value={form.gain}
                onChange={(event) => setForm({ ...form, gain: event.target.value })}
                placeholder="如 1.05"
              />
            </label>
            <label>
              幅值零漂
              <input
                value={form.offset}
                onChange={(event) => setForm({ ...form, offset: event.target.value })}
                placeholder="如 -12"
              />
            </label>
          </>
        )}
        <label>
          备注
          <input
            value={form.note}
            onChange={(event) => setForm({ ...form, note: event.target.value })}
            placeholder="如 冬季标定"
          />
        </label>
        <button type="submit" disabled={busy || readonly}>
          {busy ? "保存中…" : "保存修正配置"}
        </button>
        <button type="button" className="ghost" onClick={askSuggestion} disabled={readonly}>
          AI 修正建议
        </button>
      </form>

      <div className="filters">
        <label>
          按范围筛选
          <select value={scopeFilter} onChange={(event) => setScopeFilter(event.target.value)}>
            <option value="">全部</option>
            <option value="line">线路级</option>
            <option value="device">装置级</option>
          </select>
        </label>
        <label>
          目标 ID
          <input
            value={targetFilter}
            onChange={(event) => setTargetFilter(event.target.value)}
            placeholder="留空为全部"
          />
        </label>
        <button type="button" onClick={() => void load()}>
          查询
        </button>
      </div>

      {suggestion ? <p className="small-label long-zh">{suggestion}</p> : null}

      <div className="table-scroll">
        <table aria-label="数据修正配置">
          <thead>
            <tr>
              <th>范围</th>
              <th>目标</th>
              <th>修正量</th>
              <th>来源</th>
              <th>更新人</th>
              <th>更新时间</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            {records.map((record) => (
              <tr key={record.correction_id}>
                <td>{scopeLabel(record.scope)}</td>
                <td className="mono">{record.target_id}</td>
                <td>{describe(record)}</td>
                <td>{record.source}</td>
                <td>{record.updated_by}</td>
                <td>{record.updated_at}</td>
                <td>
                  <button type="button" className="ghost" onClick={() => edit(record)}>
                    编辑
                  </button>
                  <button
                    type="button"
                    className="ghost"
                    onClick={() => void remove(record)}
                    disabled={readonly}
                  >
                    删除
                  </button>
                </td>
              </tr>
            ))}
            {records.length === 0 ? (
              <tr>
                <td colSpan={7}>暂无修正配置。无修正时按线路参数中的波速与原始样点计算。</td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
        统一口径：温度按 0.02%/℃ 线性修正（以 20℃ 为基准），填了波速系数时以系数为准；AI 建议通道当前为预留占位，不自动写入。
      </p></details>
    </div>
  );
}
