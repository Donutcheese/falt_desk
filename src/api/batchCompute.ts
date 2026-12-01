import type { Tone } from "../state/operational.ts";

/** docx 段 234：批次里单条线路的诊断结果（后端 `items[].diagnosis`）。 */
export type BatchDiagnosis = {
  attempted?: boolean;
  status?: string;
  reason?: string | null;
  message?: string | null;
  job_id?: string | null;
  record_id?: string | null;
  distance_from_a_km?: number | null;
  confidence?: number | null;
  packet_id?: string | null;
};

export type BatchCounters = {
  ready?: number;
  paused?: number;
  diagnosed?: number;
  diagnosis_failed?: number;
  diagnosis_skipped?: number;
};

/** 诊断结果的中文标签与语气。 */
export function diagnosisLabel(diagnosis: BatchDiagnosis | null | undefined): {
  text: string;
  tone: Tone;
} {
  if (!diagnosis) {
    return { text: "—", tone: "unknown" };
  }
  if (diagnosis.attempted === false) {
    return {
      text: diagnosis.message ?? "未执行诊断",
      tone: "warning",
    };
  }
  const distance = diagnosis.distance_from_a_km;
  const distanceText =
    typeof distance === "number" && Number.isFinite(distance)
      ? `距 A ${distance.toFixed(2)} km`
      : "距离未给出";
  if (diagnosis.status === "succeeded") {
    return { text: `诊断成功 · ${distanceText}`, tone: "normal" };
  }
  if (diagnosis.status === "failed") {
    return {
      text: `诊断失败（${diagnosis.reason ?? "未知原因"}）`,
      tone: "error",
    };
  }
  return { text: `状态未识别（${diagnosis.status ?? "空"}）`, tone: "unknown" };
}

/** 批次头部摘要：可计算几条、诊断成功几条、失败几条、跳过几条。 */
export function batchDiagnosisSummary(batch: BatchCounters | null | undefined): string {
  if (!batch) return "";
  const ready = batch.ready ?? 0;
  const diagnosed = batch.diagnosed ?? 0;
  const failed = batch.diagnosis_failed ?? 0;
  const skipped = batch.diagnosis_skipped ?? 0;
  return `可计算 ${ready} 条 · 诊断成功 ${diagnosed} 条 · 诊断失败 ${failed} 条 · 未诊断 ${skipped} 条`;
}

/** 执行批次后的 toast 文案与语气。 */
export function batchRunToast(batch: BatchCounters | null | undefined): {
  kind: "success" | "warning";
  message: string;
} {
  const ready = batch?.ready ?? 0;
  const paused = batch?.paused ?? 0;
  const diagnosed = batch?.diagnosed ?? 0;
  const failed = batch?.diagnosis_failed ?? 0;
  const summary = batchDiagnosisSummary(batch);
  if (paused > 0 || failed > 0) {
    return {
      kind: "warning",
      message: `这一批已跑完：${summary}；暂停线路已隔离，不影响其它线路。`,
    };
  }
  if (ready > 0 && diagnosed === 0) {
    return {
      kind: "warning",
      message: `这一批已跑完：${summary}；本次未执行双端诊断。`,
    };
  }
  return { kind: "success", message: `这一批已跑完：${summary}。` };
}
