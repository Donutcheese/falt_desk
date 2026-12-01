import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { ArrowRightLeft, CheckCircle2, Cpu, Link2, RotateCcw, Save, ShieldAlert } from "lucide-react";
import { useAppSession } from "../../state";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { readableLineName } from "../shared/displayNames";
import { useCurrentRegion } from "../shared/useCurrentRegion.ts";
import {
  buildAssociationPayload,
  buildLedgerBranches,
  classifyDeviceStatus,
  matchStationOption,
  summarizeLinePhasePairing,
  type PhaseCode,
  type RecordRow,
} from "./deviceAssociationModel.ts";
import "./device-association.css";

const text = (value: unknown) => (typeof value === "string" || typeof value === "number" ? String(value) : "");
const PHASES: readonly PhaseCode[] = ["A", "B", "C"];

const STATUS_META = {
  registered: { label: "已登记 · 编辑更新" },
  observed_unregistered: { label: "已上报 · 待关联" },
  pre_register: { label: "未上报 · 允许预登记" },
} as const;

const SOURCE_LABEL = {
  branch: "来自支路台账",
  region_ledger: "来自地区台账",
  ningxia_ledger: "来自宁夏台账",
  missing: "台账缺站号，请补充",
} as const;

export function DeviceAssociation({ edit }: { edit: boolean }) {
  const { token, fetchJson, can, health } = useAppSession();
  const databaseId = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const { region, province } = useCurrentRegion();
  const useNingxiaLedger = province?.code === "ningxia" && (!databaseId || region?.database_id === databaseId);

  const [devices, setDevices] = useState<RecordRow[]>([]);
  const [observed, setObserved] = useState<string[]>([]);
  const [lines, setLines] = useState<RecordRow[]>([]);
  const [id, setId] = useState("");
  const [lineId, setLineId] = useState("");
  const [stationKey, setStationKey] = useState("");
  const [phase, setPhase] = useState<PhaseCode>("A");
  const [message, setMessage] = useState("");
  const [messageKind, setMessageKind] = useState<"info" | "ok" | "err">("info");
  const [busy, setBusy] = useState(false);

  const branches = useMemo(
    () => buildLedgerBranches(lines, devices, useNingxiaLedger),
    [lines, devices, useNingxiaLedger],
  );
  const branch = useMemo(() => branches.find((row) => row.branch_id === lineId), [branches, lineId]);
  const selectedStation = useMemo(
    () => matchStationOption(branch, stationKey),
    [branch, stationKey],
  );
  const statusKind = useMemo(
    () => classifyDeviceStatus(id, devices, observed),
    [id, devices, observed],
  );
  const suggestionIds = useMemo(
    () => [...new Set([...observed, ...devices.map((row) => text(row.device_id)).filter(Boolean)])],
    [observed, devices],
  );
  const pairing = useMemo(
    () =>
      summarizeLinePhasePairing(
        branch,
        phase,
        devices,
        id.trim() && selectedStation ? { deviceId: id.trim(), endpoint: selectedStation.endpoint } : null,
      ),
    [branch, phase, devices, id, selectedStation],
  );

  // 切换地区库时严格清空本地输入状态，保持地区隔离
  useEffect(() => {
    setId("");
    setLineId("");
    setStationKey("");
    setPhase("A");
    setMessage("");
    setMessageKind("info");
  }, [databaseId]);

  useEffect(() => {
    if (!token || !can("parameters.read")) return;
    const controller = new AbortController();
    async function load() {
      const [d, l, live] = await Promise.all([
        fetchJson<{ records: RecordRow[] }>("/api/v1/parameters/device_communications?limit=1000", token ?? "", {
          signal: controller.signal,
        }),
        fetchJson<{ records: RecordRow[] }>("/api/v1/parameters/branches?limit=1000", token ?? "", {
          signal: controller.signal,
        }),
        fetchJson<{ records: RecordRow[] }>("/api/v2/devices/overview?limit=1000", token ?? "", {
          signal: controller.signal,
        }),
      ]);
      if (controller.signal.aborted) return;
      if (d.ok) setDevices(d.data.records);
      if (l.ok) setLines(l.data.records);
      if (live.ok) {
        setObserved(
          live.data.records
            .filter((row) => row.last_seen_at)
            .map((row) => text(row.device_id))
            .filter(Boolean),
        );
      }
      if (!d.ok || !l.ok) {
        setMessage("无法读取当前地区的设备或线路台账。");
        setMessageKind("err");
      }
    }
    void load();
    return () => controller.abort();
  }, [token, fetchJson, can, databaseId]);

  function fillFromExisting(row: RecordRow) {
    const devId = text(row.device_id);
    const nextLineId = text(row.line_id);
    const nextBranch = branches.find((b) => b.branch_id === nextLineId);
    const matched = matchStationOption(nextBranch, "", text(row.endpoint), text(row.station_name));
    setId(devId);
    setLineId(nextLineId);
    setStationKey(matched?.key ?? "");
    const nextPhase = text(row.phase);
    setPhase(nextPhase === "B" || nextPhase === "C" ? nextPhase : "A");
    setMessage("");
  }

  function handleIdInput(rawValue: string) {
    setId(rawValue);
    const existing = devices.find((row) => text(row.device_id) === rawValue.trim());
    if (existing) {
      const nextLineId = text(existing.line_id);
      const nextBranch = branches.find((b) => b.branch_id === nextLineId);
      const matched = matchStationOption(nextBranch, "", text(existing.endpoint), text(existing.station_name));
      if (nextLineId) setLineId(nextLineId);
      if (matched) setStationKey(matched.key);
      const nextPhase = text(existing.phase);
      if (nextPhase === "A" || nextPhase === "B" || nextPhase === "C") setPhase(nextPhase);
    }
  }

  function handleLineChange(nextLineId: string) {
    setLineId(nextLineId);
    const nextBranch = branches.find((b) => b.branch_id === nextLineId);
    const firstStation = nextBranch?.stations[0] ?? null;
    setStationKey(firstStation?.key ?? "");
  }

  function resetForm() {
    setId("");
    setLineId("");
    setStationKey("");
    setPhase("A");
    setMessage("");
    setMessageKind("info");
  }

  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (busy || !can("parameters.write")) return;

    const precheck = buildAssociationPayload({
      deviceId: id,
      branch,
      station: selectedStation,
      phase,
    });
    if (!precheck.ok) {
      setMessage(precheck.reason);
      setMessageKind("err");
      return;
    }

    setBusy(true);
    try {
      const deviceId = precheck.deviceId;
      const path = `/api/v2/parameters/device_communications/${encodeURIComponent(deviceId)}`;
      const current = await fetchJson<{ records: RecordRow[]; version: number }>(
        `/api/v1/parameters/device_communications?record_key=${encodeURIComponent(deviceId)}`,
        token ?? "",
      );
      if (!current.ok || !Number.isInteger(current.data.version)) {
        setMessage("无法核对设备记录版本，未保存。");
        setMessageKind("err");
        return;
      }

      const built = buildAssociationPayload({
        priorRecord: current.data.records[0] ?? null,
        deviceId,
        branch,
        station: selectedStation,
        phase,
      });
      if (!built.ok) {
        setMessage(built.reason);
        setMessageKind("err");
        return;
      }

      const result = await fetchJson<{ record: RecordRow }>(path, token ?? "", {
        method: "PUT",
        body: JSON.stringify({ record: built.record, expected_version: current.data.version }),
      });
      if (result.ok) {
        setDevices((previous) => [
          ...previous.filter((row) => text(row.device_id) !== deviceId),
          result.data.record,
        ]);
        setMessage(
          statusKind === "pre_register"
            ? `已预登记未上报设备 ${deviceId}（${selectedStation?.stationName} · ${selectedStation?.endpointLabel} · 站号 ${built.record.station_no} · ${phase}相）。`
            : `设备 ${deviceId} 关联已保存并更新至当前地区库。`,
        );
        setMessageKind("ok");
      } else {
        setMessage(result.failure.message);
        setMessageKind("err");
      }
    } finally {
      setBusy(false);
    }
  }

  if (!can("parameters.read")) {
    return (
      <section className="panel">
        <p role="alert">当前账户没有设备台账读取权限（需要 `parameters.read`）。</p>
      </section>
    );
  }

  const canWrite = can("parameters.write");
  const needsManualStationNo = Boolean(selectedStation && selectedStation.stationNo === null);
  const canSubmit =
    !busy &&
    health.online &&
    canWrite &&
    id.trim().length > 0 &&
    Boolean(branch) &&
    Boolean(selectedStation) &&
    !needsManualStationNo;

  return (
    <section className="panel dev-assoc-panel">
      <div className="dev-assoc-head">
        <h3>
          {edit ? <Link2 size={17} /> : <Cpu size={17} />}
          {edit ? "设备关联（支持未上报设备预登记）" : "设备配置台账"}
        </h3>
        <div className="dev-assoc-scope">
          <span>当前地区：{region?.name ?? (databaseId || "默认库")}</span>
          <span>·</span>
          <span>已登记 {devices.length} 台</span>
          <span>·</span>
          <span>在线上报 {observed.length} 台</span>
        </div>
      </div>

      {edit && (
        <form className="dev-assoc-card" onSubmit={(event) => void save(event)}>
          <div className="dev-assoc-steps">
            <label className="dev-assoc-field">
              <span className="dev-assoc-field-label">
                <span className="dev-step-num">1</span>设备 ID（手动输入或选择）
              </span>
              <input
                type="text"
                list="dev-assoc-id-suggestions"
                placeholder="输入设备 ID，如 DEV-NM-M-A"
                value={id}
                onChange={(event) => handleIdInput(event.target.value)}
                required
              />
              <datalist id="dev-assoc-id-suggestions">
                {suggestionIds.map((value) => (
                  <option key={value} value={value} />
                ))}
              </datalist>
            </label>

            <label className="dev-assoc-field">
              <span className="dev-assoc-field-label">
                <span className="dev-step-num">2</span>所属线路
              </span>
              <select value={lineId} onChange={(event) => handleLineChange(event.target.value)} required>
                <option value="">请选择线路</option>
                {branches.map((row) => (
                  <option key={row.branch_id} value={row.branch_id}>
                    {row.label}
                  </option>
                ))}
              </select>
            </label>

            <label className="dev-assoc-field">
              <span className="dev-assoc-field-label">
                <span className="dev-step-num">3</span>安装场站（按台账推导端点与站号）
              </span>
              <select
                value={selectedStation?.key ?? ""}
                onChange={(event) => {
                  setStationKey(event.target.value);
                }}
                disabled={!branch || !branch.stations.length}
                required
              >
                {!branch ? (
                  <option value="">请先选择线路</option>
                ) : branch.stations.length === 0 ? (
                  <option value="">该线路暂无台账场站</option>
                ) : (
                  branch.stations.map((opt) => (
                    <option key={opt.key} value={opt.key}>
                      {opt.stationName}（{opt.endpointLabel}）
                    </option>
                  ))
                )}
              </select>
            </label>

            <div className="dev-assoc-field">
              <span className="dev-assoc-field-label">
                <span className="dev-step-num">4</span>监测相位
              </span>
              <div className="dev-phase-group" role="radiogroup" aria-label="监测相位">
                {PHASES.map((value) => (
                  <button
                    key={value}
                    type="button"
                    role="radio"
                    aria-checked={phase === value}
                    className={`dev-phase-btn ${phase === value ? "active" : ""}`}
                    onClick={() => setPhase(value)}
                  >
                    {value} 相
                  </button>
                ))}
              </div>
            </div>
          </div>

          <div className="dev-derived-strip" aria-live="polite">
            <div className="dev-derived-items">
              <span className={`dev-status-pill ${statusKind}`}>
                {STATUS_META[statusKind].label}
              </span>
              <span className="dev-derived-item">
                推导端点：
                <strong>
                  {selectedStation ? `${selectedStation.endpointLabel} (${selectedStation.endpoint})` : "待选场站"}
                </strong>
              </span>
              <span className="dev-derived-item">
                推导站号：
                <strong>
                  {selectedStation
                    ? selectedStation.stationNo != null
                      ? `${selectedStation.stationNo}`
                      : "台账未登记"
                    : "—"}
                </strong>
                {selectedStation && <small>（{SOURCE_LABEL[selectedStation.stationNoSource]}）</small>}
              </span>
              {branch?.length_km != null && (
                <span className="dev-derived-item">
                  线路长度：<strong>{branch.length_km.toFixed(3)} km</strong>
                </span>
              )}
            </div>

            {needsManualStationNo && <p role="status">当前线路场站缺少台账站号，请先完善地区台账。</p>}
          </div>

          {pairing && (
            <div className="dev-pairing-bar">
              <div className="dev-pairing-nodes">
                <span className="dev-pairing-node">
                  <span>{pairing.mStationName} (M)</span>
                  <code>{pairing.mDevices.length ? pairing.mDevices.join(", ") : "待绑定"}</code>
                </span>
                <ArrowRightLeft size={14} />
                <span className="dev-pairing-node">
                  <span>{pairing.nStationName} (N)</span>
                  <code>{pairing.nDevices.length ? pairing.nDevices.join(", ") : "待绑定"}</code>
                </span>
              </div>
              <span className={`status-chip signal-${pairing.ready ? "normal" : "unknown"}`}>
                {pairing.ready ? (
                  <>
                    <CheckCircle2 size={13} /> {phase} 相双端已就绪
                  </>
                ) : (
                  `${phase} 相尚缺对端装置`
                )}
              </span>
            </div>
          )}

          <div className="dev-assoc-actions">
            <button type="submit" className="primary" disabled={!canSubmit}>
              <Save size={15} /> {busy ? "正在保存…" : "保存设备关联"}
            </button>
            <button type="button" onClick={resetForm} disabled={busy}>
              <RotateCcw size={14} /> 清空重填
            </button>
            {!canWrite && (
              <span className="small-label" style={{ display: "inline-flex", alignItems: "center", gap: 4 }}>
                <ShieldAlert size={14} /> 当前账户无写入权限（`parameters.write`），仅支持只读查看。
              </span>
            )}
            {message && (
              <span
                role="status"
                style={{
                  fontSize: 12.5,
                  color: messageKind === "err" ? "var(--danger)" : messageKind === "ok" ? "var(--accent)" : "var(--muted)",
                }}
              >
                {message}
              </span>
            )}
          </div>
          <p className="small-label" style={{ margin: 0 }}>
            自动双端测距需配置线路全长、波速和配对时窗，并收到同一线路 M/N 两端的同相行波录波；预登记未上报设备在后续收到录波时自动生效。
          </p>
        </form>
      )}

      <div className="dev-table-wrap">
        <table>
          <thead>
            <tr>
              <th>设备 ID</th>
              <th>上报状态</th>
              <th>线路</th>
              <th>场站</th>
              <th>端点</th>
              <th>站号</th>
              <th>相位</th>
              {edit && <th>操作</th>}
            </tr>
          </thead>
          <tbody>
            {devices.length === 0 ? (
              <tr>
                <td colSpan={edit ? 8 : 7} style={{ textAlign: "center", color: "var(--muted)", padding: 18 }}>
                  当前地区库暂无已登记设备关联记录。
                </td>
              </tr>
            ) : (
              devices.map((row, index) => {
                const rowId = text(row.device_id);
                const isObserved = observed.includes(rowId);
                const endCode = text(row.endpoint);
                return (
                  <tr key={rowId || index} className={edit && rowId === id.trim() ? "editing-row" : ""}>
                    <td>
                      <strong>{rowId || "—"}</strong>
                    </td>
                    <td>
                      <span className={`status-chip signal-${isObserved ? "normal" : "unknown"}`}>
                        {isObserved ? "已上报" : "预登记"}
                      </span>
                    </td>
                    <td>
                      {branches.find((line) => line.branch_id === text(row.line_id))?.label ??
                        readableLineName(row.line_name)}
                    </td>
                    <td>{text(row.station_name) || "—"}</td>
                    <td>{endCode === "A" ? "M 端 (A)" : endCode === "B" ? "N 端 (B)" : endCode || "—"}</td>
                    <td>{text(row.station_no) || "—"}</td>
                    <td>{text(row.phase) ? `${text(row.phase)} 相` : "—"}</td>
                    {edit && (
                      <td>
                        <button type="button" onClick={() => fillFromExisting(row)}>
                          编辑
                        </button>
                      </td>
                    )}
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>
    </section>
  );
}
