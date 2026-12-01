import { useCallback, useEffect, useState } from "react";
import { Download, RefreshCw, Search, ShieldCheck } from "lucide-react";
import { apiBase } from "../../api";
import { downloadBlob } from "../../api/legacy-fetch.ts";
import { useAppSession } from "../../state/index.ts";
import { formatTimestamp } from "../shared/format";

type AuditLogRow = {
  id: number;
  occurred_at: string;
  subject: string;
  display_actor?: string | null;
  action: string;
  resource_type?: string | null;
  resource_id?: string | null;
  outcome: string;
  detail?: string | null;
  client_ip?: string | null;
};

type IntegritySummary = {
  verified: boolean;
  checked: number;
  head_hash: string;
};

/**
 * 报告记录 → 操作审计日志子视图（直连真实 Rust 后端 `/api/v2/audit-logs`、防篡改哈希链校验与 CSV 导出）。
 */
export function ReportAuditLogsTab() {
  const { token, can, fetchJson, pushToast } = useAppSession();
  const authToken = token ?? "";
  const readable = can("audit.read");

  const [rows, setRows] = useState<AuditLogRow[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(false);
  const [subject, setSubject] = useState("");
  const [action, setAction] = useState("");
  const [outcome, setOutcome] = useState("");
  const [integrity, setIntegrity] = useState<IntegritySummary | null>(null);

  const loadLogs = useCallback(async () => {
    if (!authToken || !readable) return;
    setLoading(true);
    const params = new URLSearchParams({ offset: "0", limit: "60" });
    if (subject.trim()) params.set("subject", subject.trim());
    if (action.trim()) params.set("action", action.trim());
    if (outcome.trim()) params.set("outcome", outcome.trim());

    const [listRes, chainRes] = await Promise.all([
      fetchJson<{ records: AuditLogRow[]; total: number }>(`/api/v2/audit-logs?${params}`, authToken),
      fetchJson<IntegritySummary>("/api/v2/audit-logs/integrity", authToken),
    ]);
    setLoading(false);
    if (listRes.ok) {
      setRows(listRes.data.records ?? []);
      setTotal(listRes.data.total ?? 0);
    } else {
      pushToast("warning", `读取操作审计日志失败：${listRes.failure.message}`);
    }
    if (chainRes.ok) {
      setIntegrity(chainRes.data);
    }
  }, [authToken, readable, subject, action, outcome, fetchJson, pushToast]);

  useEffect(() => {
    void loadLogs();
  }, [loadLogs]);

  const handleExportCsv = async () => {
    if (!authToken) return;
    try {
      const params = new URLSearchParams();
      if (subject.trim()) params.set("subject", subject.trim());
      if (action.trim()) params.set("action", action.trim());
      if (outcome.trim()) params.set("outcome", outcome.trim());
      const res = await fetch(`${apiBase()}/api/v2/audit-logs/export?${params}`, {
        headers: { authorization: `Bearer ${authToken}` },
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const text = await res.text();
      downloadBlob(new Blob([text], { type: "text/csv;charset=utf-8" }), "operation-audit-logs.csv");
      pushToast("success", "操作审计日志已导出（CSV）。");
    } catch (err) {
      pushToast("danger", `导出失败：${err instanceof Error ? err.message : String(err)}`);
    }
  };

  if (!readable) {
    return (
      <div className="cepri-studio-scope p-6 text-center text-xs text-[#677B99] dark:text-[#8CA5CA]">
        当前账号没有「审计日志只读（audit.read）」权限（运维操作账号与游客账号按合规要求不可查看审计记录，请使用审计员或管理员账号查看）。
      </div>
    );
  }

  return (
    <div className="cepri-studio-scope space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-[#F7FAFF] dark:bg-[#0A1426] px-4 py-2.5">
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <span className="inline-flex items-center gap-1.5 font-bold text-[#0B192E] dark:text-[#E6EEFC]">
            <ShieldCheck className="w-4 h-4 text-[#059669] dark:text-[#34D399]" />
            操作审计日志（固化只读 · 不可篡改）
          </span>
          {integrity && (
            <span
              className={`px-2 py-0.5 rounded-full text-[11px] font-semibold font-mono-num ${
                integrity.verified
                  ? "bg-emerald-500/12 text-[#059669] dark:text-[#34D399]"
                  : "bg-rose-500/12 text-[#DC2626] dark:text-[#FB7185]"
              }`}
            >
              {integrity.verified ? `哈希链校验通过 (${integrity.checked} 条)` : "哈希链异常需核查"}
            </span>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <div className="relative">
            <Search className="w-3.5 h-3.5 text-[#7E92B0] absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
            <input
              type="text"
              value={subject}
              onChange={(e) => setSubject(e.target.value)}
              placeholder="筛选操作账号…"
              className="pl-8 pr-2.5 py-1 w-[135px] text-xs bg-white dark:bg-[#11203A] border border-[#C9D8EE] dark:border-[#243B61] rounded-md"
            />
          </div>
          <input
            type="text"
            value={action}
            onChange={(e) => setAction(e.target.value)}
            placeholder="筛选动作（如 login / review）"
            className="px-2.5 py-1 w-[170px] text-xs bg-white dark:bg-[#11203A] border border-[#C9D8EE] dark:border-[#243B61] rounded-md"
          />
          <select
            value={outcome}
            onChange={(e) => setOutcome(e.target.value)}
            className="pl-2.5 py-1 text-xs bg-white dark:bg-[#11203A] border border-[#C9D8EE] dark:border-[#243B61] rounded-md"
          >
            <option value="">全部结果</option>
            <option value="success">成功</option>
            <option value="failure">失败 / 拦截</option>
          </select>
          <button
            type="button"
            onClick={() => void loadLogs()}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs cursor-pointer"
          >
            <RefreshCw className="w-3 h-3" />
            刷新
          </button>
          <button
            type="button"
            onClick={() => void handleExportCsv()}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md bg-[#165DFF] text-white text-xs font-semibold cursor-pointer"
          >
            <Download className="w-3 h-3" />
            导出 CSV
          </button>
        </div>
      </div>

      <div className="rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-white dark:bg-[#0B1629] overflow-x-auto">
        <table className="w-full text-left border-collapse text-xs">
          <thead className="bg-[#F3F7FE] dark:bg-[#0E1C33] border-b border-[#DCE7F7] dark:border-[#1D3050] text-[11px] text-[#475872] dark:text-[#9BB1D1]">
            <tr>
              <th className="py-2 px-3">时间</th>
              <th className="py-2 px-3">操作账号</th>
              <th className="py-2 px-3">客户端 IP</th>
              <th className="py-2 px-3">操作动作</th>
              <th className="py-2 px-3">作用对象</th>
              <th className="py-2 px-3">结果</th>
              <th className="py-2 px-3">明细摘要</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.id} className="border-b border-[#EDF3FA] dark:border-[#172844] hover:bg-[#F5F9FF] dark:hover:bg-[#12223C]">
                <td className="py-2 px-3 font-mono-num whitespace-nowrap">{formatTimestamp(r.occurred_at)}</td>
                <td className="py-2 px-3 font-semibold text-[#165DFF] dark:text-[#60A5FA] whitespace-nowrap">
                  {r.display_actor || r.subject}
                </td>
                <td className="py-2 px-3 font-mono-num text-[#5E708B] whitespace-nowrap">{r.client_ip || "本机/后台"}</td>
                <td className="py-2 px-3 font-mono-num whitespace-nowrap">{r.action}</td>
                <td className="py-2 px-3 whitespace-nowrap text-[#475872] dark:text-[#9BB1D1]">
                  {[r.resource_type, r.resource_id].filter(Boolean).join(" / ") || "—"}
                </td>
                <td className="py-2 px-3 whitespace-nowrap">
                  <span
                    className={`px-2 py-0.5 rounded text-[11px] font-semibold ${
                      r.outcome === "success"
                        ? "bg-emerald-500/12 text-[#059669] dark:text-[#34D399]"
                        : "bg-rose-500/12 text-[#DC2626] dark:text-[#FB7185]"
                    }`}
                  >
                    {r.outcome === "success" ? "成功" : "失败/拦截"}
                  </span>
                </td>
                <td className="py-2 px-3 max-w-[320px] truncate text-[#5E708B] dark:text-[#8CA5CA]" title={r.detail ?? ""}>
                  {r.detail || "—"}
                </td>
              </tr>
            ))}
            {!loading && rows.length === 0 && (
              <tr>
                <td colSpan={7} className="py-8 text-center text-[#677B99]">
                  当前筛选条件下暂无操作审计日志
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
      <div className="text-[11px] text-[#5E708B] dark:text-[#8CA5CA]">
        共 {total} 条固化审计记录（当前展示最新 {rows.length} 条）。系统禁止人工修改或删除审计日志。
      </div>
    </div>
  );
}
