/**
 * 报表 PDF 导出的可用性：服务端要用本机操作系统的 TrueType 中文字体才能出 PDF。
 *
 * 口径（与后端 `crates/api/src/lib.rs` health 的 `report.pdf` 一致）：
 * - 字体来自操作系统，**不随安装包分发**；找不到时就明确不可用，不生成没有中文的假 PDF；
 * - PDF 只嵌入用到的字形轮廓，单份报表约 70 KB，体积口径页面上要写清楚；
 * - 环境变量 `FAULT_PLATFORM_PDF_FONT` 可指定字体文件路径，改字体需重启 API 进程。
 */

export type ReportPdfStatus = {
  available: boolean;
  fontPath: string | null;
  reason: string | null;
  sizeNote: string | null;
  fontEnv: string | null;
};

export const REPORT_PDF_CALIBER =
  "PDF 由平台生成，中文字体取自本机操作系统的 TrueType 字体（不随安装包分发）；只把报表里用到的字形轮廓嵌进去，单份报表约 70 KB。";

function readText(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value : null;
}

/** 从 `/api/v1/health` 响应里读 PDF 可用性；字段缺失或结构不对返回 undefined（按「未知」处理）。 */
export function readReportPdf(body: unknown): ReportPdfStatus | undefined {
  if (!body || typeof body !== "object" || Array.isArray(body)) return undefined;
  const report = (body as Record<string, unknown>).report;
  if (!report || typeof report !== "object" || Array.isArray(report)) return undefined;
  const pdf = (report as Record<string, unknown>).pdf;
  if (!pdf || typeof pdf !== "object" || Array.isArray(pdf)) return undefined;
  const source = pdf as Record<string, unknown>;
  if (typeof source.available !== "boolean") return undefined;
  return {
    available: source.available,
    fontPath: readText(source.font_path),
    reason: readText(source.reason),
    sizeNote: readText(source.size_note),
    fontEnv: readText(source.font_env),
  };
}

/** 按钮禁用/可用时给用户的一句话；体积与「不随包分发」的口径由 `REPORT_PDF_CALIBER` 统一承担，避免两处重复。 */
export function reportPdfHint(status: ReportPdfStatus | undefined): string {
  if (!status) return "正在确认平台的中文 PDF 字体是否就绪…";
  if (!status.available) {
    const reason = status.reason ?? "平台没有可用的中文字体。";
    return `PDF 导出暂不可用：${reason}`;
  }
  const font = status.fontPath ? `字体：${status.fontPath}。` : "字体：本机操作系统 TrueType。";
  return font;
}
