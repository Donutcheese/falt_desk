import { useCallback, useEffect, useState } from "react";
import { apiBase } from "../../api";
import { downloadBlob } from "../../api/legacy-fetch.ts";
import { faultExportCsv, faultExportInit } from "../../faultExport";
import { fetchV1Health } from "../../api/client-v1";
import { REPORT_PDF_CALIBER, readReportPdf, reportPdfHint, type ReportPdfStatus } from "../../api/reportPdf";
import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";
import { ReportAuditLogsTab } from "./ReportAuditLogsTab.tsx";
import { ReportComputationLogsTab } from "./ReportComputationLogsTab.tsx";

/// docx §4.6 数据统计：线路故障统计、告警统计、装置运行状态统计与报表导出。
/// 统计口径由服务端按时间窗聚合，前端只负责展示与导出，避免两边算法漂移。

type ReportTab = "faults" | "alarms" | "devices" | "communication";

type Aggregate = { key: string | null; count: number };
type LineRow = {
  line_id: string | null;
  line_name: string | null;
  count: number;
  last_occurred_at?: string | null;
  avg_confidence?: number | null;
};
type DayRow = { day: string; count: number };
type DeviceRow = { device_id: string | null; waves: number; last_received_at?: string | null };
type CommDeviceRow = {
  device_id: string | null;
  waves: number;
  first_received_at?: string | null;
  last_received_at?: string | null;
  avg_interval_seconds?: number | null;
};

type Overview = {
  generated_at: string;
  faults: { total: number; pending: number };
  alarms: { total: number; critical: number; open: number; recovered: number };
  devices: { registered: number; active: number; offline: number; comm_alarms: number };
  waves: { total: number };
};

type FaultReport = {
  generated_at: string;
  total: number;
  by_status: Aggregate[];
  by_type: Aggregate[];
  by_line: LineRow[];
  daily: DayRow[];
};

type AlarmReport = {
  generated_at: string;
  total: number;
  by_level: { critical: number; warning: number; info: number };
  open: number;
  recovered: number;
  suppressed: number;
  by_status: Aggregate[];
  by_category: Aggregate[];
  by_line: LineRow[];
  daily: DayRow[];
};

type FrameLinkRow = {
  link_id: string;
  transport?: string | null;
  frames_ok: number;
  checksum_failures: number;
  resyncs: number;
  desync_bytes: number;
  overflows: number;
  bytes_in: number;
  error_rate: number | null;
  reported_at?: string | null;
};

/// docx 段 42：采集端分帧器的帧级过滤计数（每链路取窗口内最新一条累计值）。
type FrameReport = {
  links: FrameLinkRow[];
  frames_ok: number;
  checksum_failures: number;
  resyncs: number;
  desync_bytes: number;
  overflows: number;
  bytes_in: number;
  error_rate: number | null;
  caliber: string;
};

type CommunicationReport = {
  generated_at: string;
  total_waves: number;
  complete_waves: number;
  incomplete_waves: number;
  integrity_rate: number | null;
  error_rate: number | null;
  avg_uploads_per_day: number | null;
  daily: DayRow[];
  devices: CommDeviceRow[];
  offline: { total: number; devices: number; last_at?: string | null };
  frame: FrameReport;
};

type DeviceReport = {
  generated_at: string;
  registered_devices: number;
  active_devices: number;
  offline_devices: number;
  waves: number;
  comm_alarms: number;
  devices: DeviceRow[];
};

const TAB_LABELS: Record<ReportTab, string> = {
  faults: "线路故障统计",
  alarms: "告警统计",
  devices: "装置运行统计",
  communication: "通讯状态统计",
};

/// `datetime-local` 不带时区，补 Z 让后端按 UTC 归一化。
function toUtcParam(value: string): string {
  const text = value.trim();
  if (!text) return "";
  if (/[zZ]$|[+-]\d{2}:\d{2}$/.test(text)) return text;
  return `${text}Z`;
}

function buildWindow(start: string, end: string): string {
  const params = new URLSearchParams();
  const startAt = toUtcParam(start);
  const endAt = toUtcParam(end);
  if (startAt) params.set("start_at", startAt);
  if (endAt) params.set("end_at", endAt);
  return params.toString();
}

function formatTime(value?: string | null): string {
  if (!value) return "—";
  return value.replace("T", " ").replace(/(\.\d+)?(Z|[+-]\d{2}:\d{2})$/, "");
}

function percent(value?: number | null): string {
  if (value === null || value === undefined) return "—";
  return `${(value * 100).toFixed(1)}%`;
}

/// 平均上送间隔按秒给人读文本，超过一小时按小时显示。
function formatInterval(seconds?: number | null): string {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds)) return "—";
  if (seconds <= 0) return "—";
  if (seconds >= 3600) return `约 ${(seconds / 3600).toFixed(1)} 小时`;
  if (seconds >= 60) return `约 ${(seconds / 60).toFixed(1)} 分钟`;
  return `约 ${seconds.toFixed(1)} 秒`;
}

export function ReportPage() {
  const { token, pushToast } = useAppSession();
  const authToken = token ?? "";
  const [section, setSection] = useState<"reports" | "audit" | "computation">("reports");
  const [tab, setTab] = useState<ReportTab>("faults");
  const [start, setStart] = useState("");
  const [end, setEnd] = useState("");
  const [overview, setOverview] = useState<Overview | null>(null);
  const [faults, setFaults] = useState<FaultReport | null>(null);
  const [alarms, setAlarms] = useState<AlarmReport | null>(null);
  const [devices, setDevices] = useState<DeviceReport | null>(null);
  const [communication, setCommunication] = useState<CommunicationReport | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setBusy(true);
    setError("");
    const query = buildWindow(start, end);
    const suffix = query ? `?${query}` : "";
    const headers = { authorization: `Bearer ${authToken}` };
    try {
      const [overviewRes, faultRes, alarmRes, deviceRes, commRes] = await Promise.all([
        fetch(`${apiBase()}/api/v2/reports/overview${suffix}`, { headers }),
        fetch(`${apiBase()}/api/v2/reports/faults${suffix}`, { headers }),
        fetch(`${apiBase()}/api/v2/reports/alarms${suffix}`, { headers }),
        fetch(`${apiBase()}/api/v2/reports/devices${suffix}`, { headers }),
        fetch(`${apiBase()}/api/v2/reports/communication${suffix}`, { headers }),
      ]);
      for (const response of [overviewRes, faultRes, alarmRes, deviceRes, commRes]) {
        if (!response.ok) {
          throw new Error(`报表读取失败，平台返回 ${response.status}`);
        }
      }
      setOverview((await overviewRes.json()) as Overview);
      setFaults((await faultRes.json()) as FaultReport);
      setAlarms((await alarmRes.json()) as AlarmReport);
      setDevices((await deviceRes.json()) as DeviceReport);
      setCommunication((await commRes.json()) as CommunicationReport);
    } catch (reason) {
      const message = reason instanceof Error ? reason.message : String(reason);
      setError(message);
      pushToast("danger", "统计报表加载失败，请检查服务连接与账户权限。");
    } finally {
      setBusy(false);
    }
  }, [authToken, start, end, pushToast]);

  useEffect(() => {
    void load();
    // 首次进入只按默认时间窗加载一次，时间窗变化由「查询」按钮触发。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  function applyRange(days: number | null) {
    if (days === null) {
      setStart("");
      setEnd("");
      return;
    }
    const now = new Date();
    const from = new Date(now.getTime() - days * 24 * 60 * 60 * 1000);
    const iso = (value: Date) => value.toISOString().slice(0, 16);
    setStart(iso(from));
    setEnd(iso(now));
  }

  async function exportReport(kind: ReportTab | "overview" | "all", format: "csv" | "docx" | "pdf") {
    const query = buildWindow(start, end);
    const params = new URLSearchParams(query);
    params.set("type", kind);
    params.set("format", format);
    try {
      const response = await fetch(`${apiBase()}/api/v2/reports/export?${params.toString()}`, {
        headers: { authorization: `Bearer ${authToken}` },
      });
      if (!response.ok) {
        const text = await response.text();
        throw new Error(text.slice(0, 200) || response.statusText);
      }
      if (format === "docx") {
        const blob = await response.blob();
        downloadBlob(blob, `report-${kind}.docx`);
        pushToast("success", "统计报表已导出（Word）。");
      } else if (format === "pdf") {
        const blob = await response.blob();
        downloadBlob(blob, `report-${kind}.pdf`);
        pushToast("success", "统计报表已导出（PDF）。");
      } else {
        const text = await response.text();
        downloadBlob(new Blob([text], { type: "text/csv;charset=utf-8" }), `report-${kind}.csv`);
        pushToast("success", "统计报表已导出（CSV）。");
      }
    } catch (reason) {
      const message = reason instanceof Error ? reason.message : String(reason);
      pushToast(
        "danger",
        format === "pdf" ? "PDF 报表没有生成，原因见下方说明。" : "报表导出失败，当前未生成文件。",
      );
      setError(message);
    }
  }

  async function exportRawFaults() {
    try {
      const response = await fetch(`${apiBase()}/api/v2/exports`, faultExportInit(authToken));
      const text = await response.text();
      if (!response.ok) throw new Error(text.slice(0, 200) || response.statusText);
      const csv = faultExportCsv(true, text, response.statusText);
      downloadBlob(new Blob([csv], { type: "text/csv;charset=utf-8" }), "fault-records.csv");
      pushToast("success", "故障记录已导出（CSV）。");
    } catch (reason) {
      const message = reason instanceof Error ? reason.message : String(reason);
      setError(message);
      pushToast("danger", "故障记录导出失败。");
    }
  }

  const [pdfStatus, setPdfStatus] = useState<ReportPdfStatus | undefined>(undefined);
  // PDF 能不能导由服务端字体决定：读 `/api/v1/health` 的 report.pdf，读不到就按「未知」禁用按钮。
  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      try {
        const health = await fetchV1Health(apiBase(), controller.signal);
        if (controller.signal.aborted) return;
        setPdfStatus(health.status === 200 ? readReportPdf(health.body) : undefined);
      } catch {
        if (!controller.signal.aborted) setPdfStatus(undefined);
      }
    })();
    return () => controller.abort();
  }, []);

const generatedAt = overview?.generated_at ?? faults?.generated_at ?? alarms?.generated_at;

  return (
    <div>
      <div className="page-tabs">
        <button
          type="button"
          className={section === "reports" ? "selected" : ""}
          onClick={() => setSection("reports")}
        >
          报告与导出
        </button>
        <button
          type="button"
          className={section === "audit" ? "selected" : ""}
          onClick={() => setSection("audit")}
        >
          操作日志
        </button>
        <button
          type="button"
          className={section === "computation" ? "selected" : ""}
          onClick={() => setSection("computation")}
        >
          测距日志
        </button>
      </div>

      {section === "audit" ? (
        <ReportAuditLogsTab />
      ) : section === "computation" ? (
        <ReportComputationLogsTab />
      ) : (
        <>
          <PageState region="report.subject" state="real">
        <h2>数据统计</h2>
        <div className="filters report-window">
          <label>
            开始时间（世界时）
            <input type="datetime-local" value={start} onChange={(e) => setStart(e.target.value)} />
          </label>
          <label>
            结束时间（世界时）
            <input type="datetime-local" value={end} onChange={(e) => setEnd(e.target.value)} />
          </label>
          <button type="button" className="primary" disabled={busy} onClick={() => void load()}>
            查询
          </button>
          <button
            type="button"
            onClick={() => {
              applyRange(7);
            }}
          >
            近 7 天
          </button>
          <button
            type="button"
            onClick={() => {
              applyRange(30);
            }}
          >
            近 30 天
          </button>
          <button
            type="button"
            onClick={() => {
              applyRange(null);
            }}
          >
            全部
          </button>
        </div>
        <p className="small-label">
          统计口径：故障按发生时间、告警按发生时间、装置按波形入库时间过滤；不填时间窗表示全部历史。
          {generatedAt ? ` 生成于 ${formatTime(generatedAt)}。` : ""}
        </p>

        {error ? <p className="badge danger">{error}</p> : null}

        <div className="report-stats">
          <article>
            <strong>{overview?.faults.total ?? "—"}</strong>
            <span>故障总数</span>
            <em>待复核 {overview?.faults.pending ?? 0}</em>
          </article>
          <article>
            <strong>{overview?.alarms.total ?? "—"}</strong>
            <span>告警总数</span>
            <em>
              一级 {overview?.alarms.critical ?? 0} · 未结案 {overview?.alarms.open ?? 0}
            </em>
          </article>
          <article>
            <strong>{overview?.devices.active ?? "—"}</strong>
            <span>活跃装置</span>
            <em>登记 {overview?.devices.registered ?? 0} · 离线 {overview?.devices.offline ?? 0}</em>
          </article>
          <article>
            <strong>{overview?.waves.total ?? "—"}</strong>
            <span>入库波形</span>
            <em>通信类告警 {overview?.devices.comm_alarms ?? 0}</em>
          </article>
        </div>

        <div className="report-tabs">
          {(Object.keys(TAB_LABELS) as ReportTab[]).map((key) => (
            <button
              key={key}
              type="button"
              className={tab === key ? "selected" : ""}
              onClick={() => setTab(key)}
            >
              {TAB_LABELS[key]}
            </button>
          ))}
          <button type="button" disabled={busy} onClick={() => void exportReport(tab, "csv")}>
            导出当前报表 CSV
          </button>
          <button type="button" disabled={busy} onClick={() => void exportReport("overview", "csv")}>
            导出总览 CSV
          </button>
          <button type="button" disabled={busy} onClick={() => void exportReport("all", "docx")}>
            下载 Word 报告（五类合并）
          </button>
          <button
            type="button"
            data-region="report.export.pdf"
            disabled={busy || !pdfStatus?.available}
            onClick={() => void exportReport("all", "pdf")}
          >
            下载 PDF 报告（五类合并）
          </button>
        </div>
        <p className="small-label" data-region="report.export.pdf.caliber">
          {reportPdfHint(pdfStatus)}
          {pdfStatus?.available ? ` ${REPORT_PDF_CALIBER}` : ""}
        </p>

        {tab === "faults" ? (
          <section className="report-section">
            <p className="small-label">
              共 {faults?.total ?? 0} 条故障；按线路聚合前 20 条，含平均置信度。
            </p>
            <div className="report-grid">
              <div>
                <h3>按复核状态</h3>
                <table>
                  <thead>
                    <tr>
                      <th>状态</th>
                      <th>数量</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(faults?.by_status ?? []).map((row) => (
                      <tr key={`status-${row.key ?? "null"}`}>
                        <td>{row.key ?? "未标注"}</td>
                        <td>{row.count}</td>
                      </tr>
                    ))}
                    {!faults?.by_status.length ? (
                      <tr>
                        <td colSpan={2}>暂无数据</td>
                      </tr>
                    ) : null}
                  </tbody>
                </table>
              </div>
              <div>
                <h3>按故障类型</h3>
                <table>
                  <thead>
                    <tr>
                      <th>类型</th>
                      <th>数量</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(faults?.by_type ?? []).map((row) => (
                      <tr key={`type-${row.key ?? "null"}`}>
                        <td>{row.key ?? "未判定"}</td>
                        <td>{row.count}</td>
                      </tr>
                    ))}
                    {!faults?.by_type.length ? (
                      <tr>
                        <td colSpan={2}>暂无数据</td>
                      </tr>
                    ) : null}
                  </tbody>
                </table>
              </div>
            </div>
            <h3>按线路</h3>
            <table>
              <thead>
                <tr>
                  <th>线路</th>
                  <th>故障次数</th>
                  <th>最近发生</th>
                  <th>平均置信度</th>
                </tr>
              </thead>
              <tbody>
                {(faults?.by_line ?? []).map((row) => (
                  <tr key={`fault-line-${row.line_id ?? row.line_name ?? "null"}`}>
                    <td>
                      {row.line_name || row.line_id || "未标注"}
                      {row.line_name && row.line_id ? (
                        <span className="small-label"> / {row.line_id}</span>
                      ) : null}
                    </td>
                    <td>{row.count}</td>
                    <td>{formatTime(row.last_occurred_at)}</td>
                    <td>{percent(row.avg_confidence)}</td>
                  </tr>
                ))}
                {!faults?.by_line.length ? (
                  <tr>
                    <td colSpan={4}>该时间窗内没有故障记录</td>
                  </tr>
                ) : null}
              </tbody>
            </table>
            <h3>按日分布</h3>
            <table>
              <thead>
                <tr>
                  <th>日期</th>
                  <th>故障数</th>
                </tr>
              </thead>
              <tbody>
                {(faults?.daily ?? []).map((row) => (
                  <tr key={`fault-day-${row.day}`}>
                    <td>{row.day}</td>
                    <td>{row.count}</td>
                  </tr>
                ))}
                {!faults?.daily.length ? (
                  <tr>
                    <td colSpan={2}>暂无数据</td>
                  </tr>
                ) : null}
              </tbody>
            </table>
          </section>
        ) : null}

        {tab === "alarms" ? (
          <section className="report-section">
            <p className="small-label">
              共 {alarms?.total ?? 0} 条告警；未结案 {alarms?.open ?? 0}、已恢复{" "}
              {alarms?.recovered ?? 0}、屏蔽中 {alarms?.suppressed ?? 0}。
            </p>
            <div className="report-grid">
              <div>
                <h3>按等级</h3>
                <table>
                  <thead>
                    <tr>
                      <th>等级</th>
                      <th>数量</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr>
                      <td>一级紧急</td>
                      <td>{alarms?.by_level.critical ?? 0}</td>
                    </tr>
                    <tr>
                      <td>二级预警</td>
                      <td>{alarms?.by_level.warning ?? 0}</td>
                    </tr>
                    <tr>
                      <td>三级提示</td>
                      <td>{alarms?.by_level.info ?? 0}</td>
                    </tr>
                  </tbody>
                </table>
              </div>
              <div>
                <h3>按类型</h3>
                <table>
                  <thead>
                    <tr>
                      <th>类型</th>
                      <th>数量</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(alarms?.by_category ?? []).map((row) => (
                      <tr key={`alarm-cate-${row.key ?? "null"}`}>
                        <td>{row.key ?? "未分类"}</td>
                        <td>{row.count}</td>
                      </tr>
                    ))}
                    {!alarms?.by_category.length ? (
                      <tr>
                        <td colSpan={2}>暂无数据</td>
                      </tr>
                    ) : null}
                  </tbody>
                </table>
              </div>
            </div>
            <h3>按线路</h3>
            <table>
              <thead>
                <tr>
                  <th>线路</th>
                  <th>告警次数</th>
                </tr>
              </thead>
              <tbody>
                {(alarms?.by_line ?? []).map((row) => (
                  <tr key={`alarm-line-${row.line_id ?? row.line_name ?? "null"}`}>
                    <td>{row.line_name || row.line_id || "未标注"}</td>
                    <td>{row.count}</td>
                  </tr>
                ))}
                {!alarms?.by_line.length ? (
                  <tr>
                    <td colSpan={2}>该时间窗内没有告警记录</td>
                  </tr>
                ) : null}
              </tbody>
            </table>
            <h3>按日分布</h3>
            <table>
              <thead>
                <tr>
                  <th>日期</th>
                  <th>告警数</th>
                </tr>
              </thead>
              <tbody>
                {(alarms?.daily ?? []).map((row) => (
                  <tr key={`alarm-day-${row.day}`}>
                    <td>{row.day}</td>
                    <td>{row.count}</td>
                  </tr>
                ))}
                {!alarms?.daily.length ? (
                  <tr>
                    <td colSpan={2}>暂无数据</td>
                  </tr>
                ) : null}
              </tbody>
            </table>
          </section>
        ) : null}

        {tab === "communication" ? (
          <section className="report-section">
            <details className="operator-help"><summary>操作说明</summary><p className="small-label">
              口径：上传频率按波形入库时间算；报文完整性按波形是否完整统计（没有帧级计数时，
              「报文错误率」= 1 − 完整率）；帧校验计数由采集端累计上报，每条链路取窗口内
              最新一次（按终端或线路筛选不影响这些计数）；终端离线次数按
              通信类告警统计。
            </p></details>
            <div className="report-stats report-stats-5">
              <article>
                <strong>{communication?.total_waves ?? "—"}</strong>
                <span>窗口内上传波形</span>
                <em>完整 {communication?.complete_waves ?? 0} · 异常 {communication?.incomplete_waves ?? 0}</em>
              </article>
              <article>
                <strong>{percent(communication?.integrity_rate)}</strong>
                <span>报文完整率</span>
                <em>错误率 {percent(communication?.error_rate)}</em>
              </article>
              <article>
                <strong>
                  {communication?.avg_uploads_per_day === null ||
                  communication?.avg_uploads_per_day === undefined
                    ? "—"
                    : communication.avg_uploads_per_day.toFixed(1)}
                </strong>
                <span>日均上传份数</span>
                <em>按有数据的天数折算</em>
              </article>
              <article>
                <strong>{percent(communication?.frame.error_rate)}</strong>
                <span>帧校验错误率</span>
                <em>
                  校验码不符 {communication?.frame.checksum_failures ?? 0} 帧 · 收帧{" "}
                  {communication?.frame.frames_ok ?? 0} · 重新对齐{" "}
                  {communication?.frame.resyncs ?? 0} 次
                </em>
              </article>
              <article>
                <strong>{communication?.offline.total ?? "—"}</strong>
                <span>终端离线次数</span>
                <em>
                  涉及装置 {communication?.offline.devices ?? 0} 台 · 最近{" "}
                  {formatTime(communication?.offline.last_at)}
                </em>
              </article>
            </div>
            <div className="report-grid">
              <div>
                <h3>按日上传量</h3>
                <table>
                  <thead>
                    <tr>
                      <th>日期</th>
                      <th>上传份数</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(communication?.daily ?? []).map((row) => (
                      <tr key={`comm-day-${row.day}`}>
                        <td>{row.day}</td>
                        <td>{row.count}</td>
                      </tr>
                    ))}
                    {!communication?.daily.length ? (
                      <tr>
                        <td colSpan={2}>该时间窗内没有波形上传</td>
                      </tr>
                    ) : null}
                  </tbody>
                </table>
              </div>
              <div>
                <h3>终端离线明细</h3>
                <table>
                  <thead>
                    <tr>
                      <th>统计项</th>
                      <th>数值</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr>
                      <td>通信类告警次数</td>
                      <td>{communication?.offline.total ?? 0}</td>
                    </tr>
                    <tr>
                      <td>涉及装置数</td>
                      <td>{communication?.offline.devices ?? 0}</td>
                    </tr>
                    <tr>
                      <td>最近一次</td>
                      <td>{formatTime(communication?.offline.last_at)}</td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </div>
            <h3>帧校验明细</h3>
            <table>
              <thead>
                <tr>
                  <th>链路</th>
                  <th>链路类型</th>
                  <th>收帧</th>
                  <th>校验码不符</th>
                  <th>重新对齐</th>
                  <th>错位字节</th>
                  <th>缓冲溢出</th>
                  <th>错误率</th>
                  <th>上报时刻</th>
                </tr>
              </thead>
              <tbody>
                {(communication?.frame.links ?? []).map((row) => (
                  <tr key={`comm-frame-${row.link_id}`}>
                    <td className="mono">{row.link_id}</td>
                    <td>{row.transport ?? "—"}</td>
                    <td>{row.frames_ok}</td>
                    <td>{row.checksum_failures}</td>
                    <td>{row.resyncs}</td>
                    <td>{row.desync_bytes}</td>
                    <td>{row.overflows}</td>
                    <td>{percent(row.error_rate)}</td>
                    <td>{formatTime(row.reported_at)}</td>
                  </tr>
                ))}
                {!communication?.frame.links.length ? (
                  <tr>
                    <td colSpan={9}>
                      该时间窗内没有帧级计数上报（采集端每 30 秒上报一次，仅有链路运行时才有数据）
                    </td>
                  </tr>
                ) : null}
              </tbody>
            </table>
            <p className="small-label">
              {communication?.frame.caliber ??
                "帧计数由采集端累计上报，取窗口内每条链路最新一次。"}
            </p>
            <h3>装置上送明细</h3>
            <table>
              <thead>
                <tr>
                  <th>装置 ID</th>
                  <th>波形数</th>
                  <th>首次上送</th>
                  <th>最近上送</th>
                  <th>平均间隔</th>
                </tr>
              </thead>
              <tbody>
                {(communication?.devices ?? []).map((row) => (
                  <tr key={`comm-device-${row.device_id ?? "null"}`}>
                    <td className="mono">{row.device_id ?? "未标注"}</td>
                    <td>{row.waves}</td>
                    <td>{formatTime(row.first_received_at)}</td>
                    <td>{formatTime(row.last_received_at)}</td>
                    <td>{formatInterval(row.avg_interval_seconds)}</td>
                  </tr>
                ))}
                {!communication?.devices.length ? (
                  <tr>
                    <td colSpan={5}>该时间窗内没有装置上送</td>
                  </tr>
                ) : null}
              </tbody>
            </table>
          </section>
        ) : null}

        {tab === "devices" ? (
          <section className="report-section">
            <p className="small-label">
              登记装置 {devices?.registered_devices ?? 0} 台、窗口内活跃{" "}
              {devices?.active_devices ?? 0} 台、离线 {devices?.offline_devices ?? 0} 台；
              入库波形 {devices?.waves ?? 0} 份，通信类告警 {devices?.comm_alarms ?? 0} 条。
            </p>
            <h3>装置上送明细</h3>
            <table>
              <thead>
                <tr>
                  <th>装置 ID</th>
                  <th>波形数</th>
                  <th>最近上送</th>
                </tr>
              </thead>
              <tbody>
                {(devices?.devices ?? []).map((row) => (
                  <tr key={`device-${row.device_id ?? "null"}`}>
                    <td className="mono">{row.device_id ?? "未标注"}</td>
                    <td>{row.waves}</td>
                    <td>{formatTime(row.last_received_at)}</td>
                  </tr>
                ))}
                {!devices?.devices.length ? (
                  <tr>
                    <td colSpan={3}>该时间窗内没有波形上送</td>
                  </tr>
                ) : null}
              </tbody>
            </table>
          </section>
        ) : null}
      </PageState>

      <PageState region="report.export" state="real">
        <h2>原始故障记录导出</h2>
        <div className="filters">
          <button type="button" disabled={busy} onClick={() => void exportRawFaults()}>
            导出全部故障记录 CSV
          </button>
        </div>
        <p className="small-label">按平台内原始记录一次导出全部，不做汇总，用于离线核对。</p>
      </PageState>

      <PageState region="report.artifact" state="real">
        <h2>报告产物口径</h2>
        <details className="operator-help"><summary>操作说明</summary><p className="small-label">
          Word 报告（.docx）把总览、故障、告警、装置运行与通讯状态五节合在一起，
          数字与页面、CSV 完全一致，可以直接用 Word 或 WPS 打开。
        </p></details>
        <details className="operator-help"><summary>操作说明</summary><p className="small-label">
          PDF 报告能否下载，取决于运行平台是否安装了中文字体：装好并能被识别时按钮可用，
          导出的 PDF 只嵌入实际用到的字形；平台没有可用字体时按钮置灰，并给出原因。
        </p></details>
      </PageState>
        </>
      )}
    </div>
  );
}
