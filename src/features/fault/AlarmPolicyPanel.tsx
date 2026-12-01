import { useCallback, useEffect, useState } from "react";
import { Plus, Trash2 } from "lucide-react";
import { useAppSession } from "../../state/index.ts";
import {
  FALLBACK_LIMITS,
  LEVEL_OPTIONS,
  emptyPolicyForm,
  policyPayload,
  policyRuleText,
  validatePolicyForm,
  type AlarmPolicy,
  type AlarmPolicyList,
  type PolicyForm,
} from "../../api/alarmPolicy.ts";

/** docx 段 62：告警分级参数（阈值 / 延时 / 屏蔽）的可视化维护面板（对齐 Studio 现代卡片风格）。 */
export function AlarmPolicyPanel() {
  const { token, can, health, fetchJson, pushToast } = useAppSession();
  const authToken = token ?? "";
  const canWrite = can("alarms.write");
  const [catalog, setCatalog] = useState<AlarmPolicyList | null>(null);
  const [form, setForm] = useState<PolicyForm>(emptyPolicyForm);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);

  const load = useCallback(async () => {
    const result = await fetchJson<AlarmPolicyList>("/api/v2/alarms/policies", authToken);
    if (result.ok) {
      setCatalog(result.data);
      setFailure(null);
    } else {
      setCatalog(null);
      setFailure(result.failure.message || "告警策略加载失败");
    }
  }, [authToken, fetchJson]);

  useEffect(() => {
    void load();
  }, [load]);

  const limits = catalog?.limits ?? FALLBACK_LIMITS;

  const save = useCallback(async () => {
    const complaint = validatePolicyForm(form, limits);
    if (complaint) {
      setFailure(complaint);
      return;
    }
    setBusy(true);
    const category = form.category.trim();
    const result = await fetchJson<{ policy: AlarmPolicy }>(
      `/api/v2/alarms/policies/${encodeURIComponent(category)}`,
      authToken,
      { method: "PUT", body: JSON.stringify(policyPayload(form)) },
    );
    setBusy(false);
    if (!result.ok) {
      setFailure(result.failure.message || "保存失败");
      return;
    }
    setFailure(null);
    setForm(emptyPolicyForm());
    pushToast("success", `已保存分类「${category}」的告警分级策略`);
    await load();
  }, [form, limits, authToken, fetchJson, pushToast, load]);

  const remove = useCallback(
    async (category: string) => {
      setBusy(true);
      const result = await fetchJson<{ deleted: boolean }>(
        `/api/v2/alarms/policies/${encodeURIComponent(category)}`,
        authToken,
        { method: "DELETE" },
      );
      setBusy(false);
      if (!result.ok) {
        setFailure(result.failure.message || "删除失败");
        return;
      }
      setFailure(null);
      pushToast("warning", `已删除分类「${category}」的策略`);
      await load();
    },
    [authToken, fetchJson, pushToast, load],
  );

  return (
    <section
      className="cepri-studio-scope rounded-xl border border-[#D4E0F2] dark:border-[#1D3050] bg-white dark:bg-[#0B1629] overflow-hidden shadow-xs"
      aria-label="告警分级策略"
      data-region="fault.alarm-policy"
    >
      <header className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 border-b border-[#E2EAF5] dark:border-[#1D3050] bg-[#F7FAFF] dark:bg-[#0A1426]">
        <div>
          <h3 className="text-xs font-bold text-[#0B192E] dark:text-[#E6EEFC]">
            告警分级策略（门限 / 延时 / 屏蔽）
          </h3>
          <p className="text-[11px] text-[#677B99] dark:text-[#8CA5CA] mt-0.5">
            {catalog ? `共 ${catalog.total} 条生效策略` : "读取策略中…"} · 低于门限不提示，持续达延时才触发，屏蔽窗内同源合并
          </p>
        </div>
        {failure && <span className="text-[11px] font-semibold text-[#DC2626]">{failure}</span>}
      </header>

      <div className="overflow-x-auto">
        <table aria-label="告警分级策略" className="w-full text-left border-collapse text-xs">
          <thead className="bg-[#F3F7FE] dark:bg-[#0E1C33] border-b border-[#DCE7F7] dark:border-[#1D3050] text-[11px] text-[#475872] dark:text-[#9BB1D1]">
            <tr>
              <th className="py-2 px-3">分类</th>
              <th className="py-2 px-3">分级与门限规则</th>
              <th className="py-2 px-3">延时 / 屏蔽</th>
              <th className="py-2 px-3">启用</th>
              <th className="py-2 px-3">版本 / 更新人</th>
              <th className="py-2 px-4 text-right">操作</th>
            </tr>
          </thead>
          <tbody>
            {catalog && catalog.records.length === 0 ? (
              <tr>
                <td colSpan={6} className="py-5 text-center text-[#677B99] dark:text-[#8CA5CA]">
                  尚未配置分类策略，当前按装置上报内容原样入库（可在下方直接新增规则）
                </td>
              </tr>
            ) : (
              (catalog?.records ?? []).map((policy) => (
                <tr key={policy.category} className="border-b border-[#EDF3FA] dark:border-[#172844]">
                  <td className="py-2 px-3 font-semibold text-[#0B192E] dark:text-[#E6EEFC] whitespace-nowrap">
                    {policy.category}
                  </td>
                  <td className="py-2 px-3 text-[#165DFF] dark:text-[#60A5FA]">
                    {policyRuleText(policy)}
                  </td>
                  <td className="py-2 px-3 font-mono-num text-[#475872] dark:text-[#9BB1D1] whitespace-nowrap">
                    延时 {policy.delay_seconds}s · 屏蔽 {policy.silence_seconds}s
                  </td>
                  <td className="py-2 px-3 whitespace-nowrap">
                    <span
                      className={`text-[11px] font-semibold ${
                        policy.enabled ? "text-[#059669] dark:text-[#34D399]" : "text-[#7E92B0]"
                      }`}
                    >
                      {policy.enabled ? "已启用" : "已停用"}
                    </span>
                  </td>
                  <td className="py-2 px-3 font-mono-num text-[#677B99] whitespace-nowrap">
                    v{policy.revision} · {policy.updated_by || "admin"}
                  </td>
                  <td className="py-2 px-4 text-right whitespace-nowrap">
                    {canWrite && (
                      <button
                        type="button"
                        disabled={busy || !health.online}
                        onClick={() => void remove(policy.category)}
                        className="p-1 rounded hover:bg-rose-50 dark:hover:bg-rose-950/40 text-[#7E92B0] hover:text-[#DC2626] cursor-pointer"
                        title={`删除 ${policy.category}`}
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                      </button>
                    )}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>

      {canWrite && (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
          className="grid grid-cols-2 md:grid-cols-12 gap-2 px-4 py-2.5 border-t border-[#E2EAF5] dark:border-[#1D3050] bg-[#F8FAFE] dark:bg-[#0D1A31] items-end text-xs"
        >
          <label className="md:col-span-2">
            <span className="text-[10.5px] text-[#5E708B]">分类</span>
            <input
              type="text"
              placeholder="如 线路故障/终端离线"
              value={form.category}
              onChange={(e) => setForm((f) => ({ ...f, category: e.target.value }))}
              className="mt-0.5 w-full px-2 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs"
            />
          </label>
          <label className="md:col-span-2">
            <span className="text-[10.5px] text-[#5E708B]">等级</span>
            <select
              value={form.level}
              onChange={(e) => setForm((f) => ({ ...f, level: e.target.value }))}
              className="mt-0.5 w-full pl-2 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs"
            >
              {LEVEL_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          </label>
          <label className="md:col-span-2">
            <span className="text-[10.5px] text-[#5E708B]">门限</span>
            <input
              type="text"
              placeholder="留空不判定"
              value={form.threshold}
              onChange={(e) => setForm((f) => ({ ...f, threshold: e.target.value }))}
              className="mt-0.5 w-full px-2 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs"
            />
          </label>
          <label className="md:col-span-1">
            <span className="text-[10.5px] text-[#5E708B]">延时(秒)</span>
            <input
              type="number"
              value={form.delay}
              onChange={(e) => setForm((f) => ({ ...f, delay: e.target.value }))}
              className="mt-0.5 w-full px-2 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] font-mono-num text-xs"
            />
          </label>
          <label className="md:col-span-1">
            <span className="text-[10.5px] text-[#5E708B]">屏蔽(秒)</span>
            <input
              type="number"
              value={form.silence}
              onChange={(e) => setForm((f) => ({ ...f, silence: e.target.value }))}
              className="mt-0.5 w-full px-2 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] font-mono-num text-xs"
            />
          </label>
          <label className="md:col-span-2">
            <span className="text-[10.5px] text-[#5E708B]">备注</span>
            <input
              type="text"
              placeholder="处置说明"
              value={form.note}
              onChange={(e) => setForm((f) => ({ ...f, note: e.target.value }))}
              className="mt-0.5 w-full px-2 py-1 rounded border border-[#C9D8EE] dark:border-[#243B61] bg-white dark:bg-[#11203A] text-xs"
            />
          </label>
          <div className="md:col-span-2 flex justify-end">
            <button
              type="submit"
              disabled={busy || !health.online}
              className="w-full inline-flex items-center justify-center gap-1 px-3 py-1.5 rounded-md bg-[#165DFF] hover:bg-[#0E47D1] disabled:opacity-50 text-white text-xs font-semibold cursor-pointer"
            >
              <Plus className="w-3.5 h-3.5" />
              新增策略
            </button>
          </div>
        </form>
      )}
    </section>
  );
}
