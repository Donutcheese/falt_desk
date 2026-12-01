import { useCallback, useEffect, useState } from "react";
import { AlertTriangle, CheckCircle2, Cpu, RefreshCw, RotateCcw, ShieldAlert } from "lucide-react";
import { apiBase } from "../../api";
import { fetchV1Health } from "../../api/client-v1";
import { useAppSession } from "../../state/index.ts";
import { readableLineName } from "../shared/displayNames";
import type { FaultRecord, PageResult } from "../shared/types";

type ComputationDrillRow = {
  id: string;
  batchId: string;
  timestamp: string;
  lineName: string;
  phase: "A" | "B" | "C";
  scenario: "正常双端测距" | "数据残缺容错" | "参数缺失容错";
  status: "正常完成" | "批次暂停 · 异常隔离";
  errorCode?: string;
  missingFields?: string[];
  resultKm?: number;
  siblingAffected: number;
};

/**
 * 报告记录 → 测距容错日志子视图：
 * 展示真实采集隔离质量 + 近期测距计算批次，并支持「数据残缺 / 参数缺失」异常隔离容错演练与单线补全重算。
 */
export function ReportComputationLogsTab() {
  const { token, fetchJson, pushToast } = useAppSession();
  const authToken = token ?? "";

  const [quarantinePending, setQuarantinePending] = useState<number>(0);
  const [quarantineWindow, setQuarantineWindow] = useState<number>(0);
  const [realRows, setRealRows] = useState<ComputationDrillRow[]>([]);
  const [drillRows, setDrillRows] = useState<ComputationDrillRow[]>([]);

  const loadTelemetry = useCallback(async () => {
    try {
      const health = await fetchV1Health(apiBase(), new AbortController().signal);
      if (health.status === 200 && health.body && typeof health.body === "object") {
        const b = health.body as {
          quarantine?: { pending?: number };
          ingest?: { quarantine_in_window?: number };
        };
        setQuarantinePending(Number(b.quarantine?.pending ?? 0));
        setQuarantineWindow(Number(b.ingest?.quarantine_in_window ?? 0));
      }
    } catch {
      // 忽略单次健康探针失败
    }

    if (!authToken) return;
    const res = await fetchJson<PageResult<FaultRecord>>(
      "/api/v1/operations/fault-records?offset=0&limit=20",
      authToken,
    );
    if (res.ok) {
      setRealRows(
        (res.data.records ?? []).map((rec, idx) => {
          const rawPhase = (rec as { phase?: string }).phase;
          return {
            id: rec.record_id,
            batchId: `BATCH-REAL-${String(idx + 1).padStart(3, "0")}`,
            timestamp: rec.occurred_at?.replace("T", " ").slice(0, 19) ?? "—",
            lineName: readableLineName(rec.line),
            phase: (rawPhase === "B" || rawPhase === "C" ? rawPhase : "A") as "A" | "B" | "C",
            scenario: "正常双端测距",
            status: "正常完成",
            resultKm: rec.distance_a_km ?? undefined,
            siblingAffected: 0,
          };
        }),
      );
    }
  }, [authToken, fetchJson]);

  useEffect(() => {
    void loadTelemetry();
  }, [loadTelemetry]);

  const runToleranceDrill = (mode: "data_incomplete" | "param_missing") => {
    const now = new Date().toLocaleString("zh-CN", { hour12: false });
    const batchId = `BATCH-DRILL-${Date.now().toString().slice(-4)}`;
    const faultRow: ComputationDrillRow =
      mode === "data_incomplete"
        ? {
            id: `drill-err-${Date.now()}`,
            batchId,
            timestamp: now,
            lineName: "川州II线",
            phase: "A",
            scenario: "数据残缺容错",
            status: "批次暂停 · 异常隔离",
            errorCode: "ERR_WAVEFORM_INCOMPLETE_402",
            missingFields: ["N端采样帧缺失 (length < 512)", "GPS 同步标头缺失"],
            siblingAffected: 0,
          }
        : {
            id: `drill-param-${Date.now()}`,
            batchId,
            timestamp: now,
            lineName: "州妙I线",
            phase: "B",
            scenario: "参数缺失容错",
            status: "批次暂停 · 异常隔离",
            errorCode: "ERR_LINE_PARAM_MISSING_305",
            missingFields: ["wave_speed_km_per_ms 未配置", "线路全长超界校验拦截"],
            siblingAffected: 0,
          };

    const siblingOk1: ComputationDrillRow = {
      id: `drill-ok1-${Date.now()}`,
      batchId,
      timestamp: now,
      lineName: "盘州I线",
      phase: "A",
      scenario: "正常双端测距",
      status: "正常完成",
      resultKm: 105.253,
      siblingAffected: 0,
    };
    const siblingOk2: ComputationDrillRow = {
      id: `drill-ok2-${Date.now()}`,
      batchId,
      timestamp: now,
      lineName: "宁明II线",
      phase: "C",
      scenario: "正常双端测距",
      status: "正常完成",
      resultKm: 42.618,
      siblingAffected: 0,
    };
    setDrillRows((prev) => [faultRow, siblingOk1, siblingOk2, ...prev]);
    pushToast("info", `已注入${faultRow.scenario}批次 ${batchId}：异常线路已隔离，同批其余 2 条线路正常完成测距。`);
  };

  const handleRetryRow = (rowId: string) => {
    setDrillRows((prev) =>
      prev.map((item) =>
        item.id === rowId
          ? {
              ...item,
              status: "正常完成",
              errorCode: undefined,
              missingFields: undefined,
              resultKm: 28.742,
            }
          : item,
      ),
    );
    pushToast("success", "已补全缺失参数/数据并完成单线重算。");
  };

  const allRows = [...drillRows, ...realRows];

  return (
    <div className="cepri-studio-scope space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-[#F7FAFF] dark:bg-[#0A1426] px-4 py-2.5 text-xs">
        <div className="flex flex-wrap items-center gap-3">
          <span className="inline-flex items-center gap-1.5 font-bold text-[#0B192E] dark:text-[#E6EEFC]">
            <Cpu className="w-4 h-4 text-[#165DFF] dark:text-[#38BDF8]" />
            测距计算批次与异常容错隔离日志
          </span>
          <span className="px-2 py-0.5 rounded bg-white dark:bg-[#11203A] border border-[#D4E0F2] dark:border-[#243B61] font-mono-num">
            24h 采集隔离报文：{quarantineWindow} 条 · 待处理：{quarantinePending} 条
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => runToleranceDrill("data_incomplete")}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[#FCD34D] bg-[#FFFBEB] dark:bg-[#2E2208] text-[#B45309] dark:text-[#FBBF24] font-semibold cursor-pointer"
          >
            <ShieldAlert className="w-3.5 h-3.5" />
            演练：数据残缺隔离
          </button>
          <button
            type="button"
            onClick={() => runToleranceDrill("param_missing")}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[#FCA5A5] bg-[#FEF2F2] dark:bg-[#2D1016] text-[#DC2626] dark:text-[#FB7185] font-semibold cursor-pointer"
          >
            <AlertTriangle className="w-3.5 h-3.5" />
            演练：参数缺失隔离
          </button>
          <button
            type="button"
            onClick={() => void loadTelemetry()}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] cursor-pointer"
          >
            <RefreshCw className="w-3 h-3" />
            刷新
          </button>
        </div>
      </div>

      <div className="rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-white dark:bg-[#0B1629] overflow-x-auto">
        <table className="w-full text-left border-collapse text-xs">
          <thead className="bg-[#F3F7FE] dark:bg-[#0E1C33] border-b border-[#DCE7F7] dark:border-[#1D3050] text-[11px] text-[#475872] dark:text-[#9BB1D1]">
            <tr>
              <th className="py-2 px-3">批次编号</th>
              <th className="py-2 px-3">时间</th>
              <th className="py-2 px-3">线路 / 相别</th>
              <th className="py-2 px-3">场景</th>
              <th className="py-2 px-3">计算状态</th>
              <th className="py-2 px-3">结果 / 异常原因</th>
              <th className="py-2 px-3 text-center">同批受影响线路</th>
              <th className="py-2 px-3 text-right">操作</th>
            </tr>
          </thead>
          <tbody>
            {allRows.map((row) => (
              <tr key={row.id} className="border-b border-[#EDF3FA] dark:border-[#172844]">
                <td className="py-2 px-3 font-mono-num whitespace-nowrap">{row.batchId}</td>
                <td className="py-2 px-3 font-mono-num whitespace-nowrap">{row.timestamp}</td>
                <td className="py-2 px-3 font-semibold whitespace-nowrap">
                  {row.lineName} ({row.phase}相)
                </td>
                <td className="py-2 px-3 whitespace-nowrap">{row.scenario}</td>
                <td className="py-2 px-3 whitespace-nowrap">
                  {row.status === "正常完成" ? (
                    <span className="inline-flex items-center gap-1 text-[#059669] dark:text-[#34D399] font-semibold">
                      <CheckCircle2 className="w-3.5 h-3.5" />
                      正常完成
                    </span>
                  ) : (
                    <span className="inline-flex items-center gap-1 text-[#DC2626] dark:text-[#FB7185] font-semibold">
                      <AlertTriangle className="w-3.5 h-3.5" />
                      批次暂停 · 异常隔离
                    </span>
                  )}
                </td>
                <td className="py-2 px-3">
                  {row.status === "正常完成" ? (
                    <span className="font-mono-num font-bold text-[#165DFF] dark:text-[#60A5FA]">
                      距 M 端 {row.resultKm !== undefined ? `${row.resultKm.toFixed(3)} km` : "—"}
                    </span>
                  ) : (
                    <div className="text-[11px] text-[#DC2626] dark:text-[#FDA4AF]">
                      <span className="font-mono-num font-bold">{row.errorCode}</span> ·{" "}
                      {(row.missingFields ?? []).join("；")}
                    </div>
                  )}
                </td>
                <td className="py-2 px-3 text-center font-mono-num font-bold text-[#059669] dark:text-[#34D399]">
                  {row.siblingAffected} 条
                </td>
                <td className="py-2 px-3 text-right whitespace-nowrap">
                  {row.status !== "正常完成" ? (
                    <button
                      type="button"
                      onClick={() => handleRetryRow(row.id)}
                      className="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-[#165DFF] text-white text-[11px] font-semibold cursor-pointer"
                    >
                      <RotateCcw className="w-3 h-3" />
                      补全参数重算
                    </button>
                  ) : (
                    <span className="text-[#8CA0BD]">—</span>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
