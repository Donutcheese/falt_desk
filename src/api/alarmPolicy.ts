/** docx 段 62：告警分级参数（阈值 / 延时 / 屏蔽）的前端口径。 */

export type AlarmPolicy = {
  category: string;
  level: "critical" | "warning" | "info" | null;
  threshold_value: number | null;
  delay_seconds: number;
  silence_seconds: number;
  enabled: boolean;
  note: string;
  revision: number;
  updated_at: string;
  updated_by: string;
};

export type AlarmPolicyLimits = { delay_seconds_max: number; silence_seconds_max: number };

export type AlarmPolicyList = {
  records: AlarmPolicy[];
  total: number;
  caliber: string;
  category_presets: string[];
  limits: AlarmPolicyLimits;
};

export type AlarmAdmission = {
  id: number | null;
  deduplicated: boolean;
  revision: number;
  level: string;
  requested_level: string;
  status: "active" | "pending" | "skipped";
  policy: {
    applied: boolean;
    category: string;
    outcome: "created" | "deduplicated" | "delayed" | "silenced" | "skipped";
    code: "delay_pending" | "silence_window" | "below_threshold" | null;
    message: string;
    level_overridden: boolean;
    fires_in_seconds: number | null;
    confirmed_after_seconds: number | null;
  };
};

export const FALLBACK_LIMITS: AlarmPolicyLimits = { delay_seconds_max: 3600, silence_seconds_max: 86400 };

export const LEVEL_OPTIONS: { value: string; label: string }[] = [
  { value: "", label: "沿用上报等级" },
  { value: "critical", label: "一级紧急" },
  { value: "warning", label: "二级预警" },
  { value: "info", label: "三级提示" },
];

export type PolicyForm = {
  category: string;
  level: string;
  threshold: string;
  delay: string;
  silence: string;
  enabled: boolean;
  note: string;
};

export function emptyPolicyForm(): PolicyForm {
  return { category: "", level: "", threshold: "", delay: "0", silence: "0", enabled: true, note: "" };
}

export function formFromPolicy(policy: AlarmPolicy): PolicyForm {
  return {
    category: policy.category,
    level: policy.level ?? "",
    threshold: policy.threshold_value === null ? "" : String(policy.threshold_value),
    delay: String(policy.delay_seconds),
    silence: String(policy.silence_seconds),
    enabled: policy.enabled,
    note: policy.note,
  };
}

/** 表单校验：返回第一条中文提示，合法时返回 `null`。 */
export function validatePolicyForm(form: PolicyForm, limits: AlarmPolicyLimits = FALLBACK_LIMITS): string | null {
  if (!form.category.trim()) return "请填写告警分类";
  const delay = Number(form.delay);
  if (!Number.isInteger(delay) || delay < 0) return "延时必须是 0 或正整数秒";
  if (delay > limits.delay_seconds_max) return `延时最多 ${limits.delay_seconds_max} 秒`;
  const silence = Number(form.silence);
  if (!Number.isInteger(silence) || silence < 0) return "屏蔽窗口必须是 0 或正整数秒";
  if (silence > limits.silence_seconds_max) return `屏蔽窗口最多 ${limits.silence_seconds_max} 秒`;
  if (form.threshold.trim()) {
    const threshold = Number(form.threshold);
    if (!Number.isFinite(threshold) || threshold < 0) return "阈值必须是不小于 0 的数字";
  }
  return null;
}

/** 表单转接口请求体：空阈值表示不按阈值判定。 */
export function policyPayload(form: PolicyForm) {
  return {
    level: form.level || null,
    threshold_value: form.threshold.trim() ? Number(form.threshold) : null,
    delay_seconds: Number(form.delay || 0),
    silence_seconds: Number(form.silence || 0),
    enabled: form.enabled,
    note: form.note.trim(),
  };
}

export const LEVEL_LABELS: Record<string, string> = {
  critical: "一级紧急",
  warning: "二级预警",
  info: "三级提示",
};

/** 策略一句话：没有约束的部分明确写「不限制」，避免看成已生效。 */
export function policyRuleText(policy: AlarmPolicy): string {
  const parts: string[] = [];
  parts.push(policy.level ? `等级固定为${LEVEL_LABELS[policy.level] ?? policy.level}` : "等级沿用上报");
  parts.push(
    policy.threshold_value === null ? "不设阈值" : `上报值低于 ${policy.threshold_value} 不生成`,
  );
  parts.push(policy.delay_seconds > 0 ? `持续 ${policy.delay_seconds} 秒才生成` : "无延时确认");
  parts.push(policy.silence_seconds > 0 ? `同源 ${policy.silence_seconds} 秒内合并` : "不合并重复上报");
  return parts.join(" · ");
}

/** 准入结果一句话：区分「生成了」「等延时」「被阈值丢弃」「被屏蔽合并」。 */
export function admissionHeadline(admission: AlarmAdmission): string {
  const { policy } = admission;
  if (policy.code === "delay_pending") {
    const wait = policy.fires_in_seconds ?? 0;
    return `还未到延时确认窗口，约 ${wait} 秒后再判定`;
  }
  if (policy.code === "below_threshold") return "上报值低于该分类的阈值，未生成告警";
  if (policy.code === "silence_window") return `屏蔽窗口内已合并到告警 #${admission.id ?? "-"}`;
  if (admission.deduplicated) return `命中去重键，已刷新告警 #${admission.id ?? "-"}`;
  return `已生成告警 #${admission.id ?? "-"}（${LEVEL_LABELS[admission.level] ?? admission.level}）`;
}
