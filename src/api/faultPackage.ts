/**
 * docx 段 34「故障记录归档」与段 47「数据封装成标准文件」：一次故障的归档 ZIP。
 *
 * 口径（与后端 `crates/api/src/fault_package.rs` 的 manifest 一致）：
 * - 波形由服务端按 COMTRADE 1999 ASCII 现场渲染，导出原始样点，不改样点也不重采样；
 * - 渲染不了的波形不猜，列进 manifest 的 `skipped` 并给错误码；
 * - 测距结果取故障记录字段（复核前值），逐端算法原始输出尚未入库。
 */

export const FAULT_PACKAGE_CALIBER =
  "故障包由平台在现场生成：波形按 COMTRADE 1999 ASCII 导出原始样点（不改样点、不重采样），测距结果取故障记录里登记的值（复核前的值）；生成不了的波形不硬凑，会在包内清单里单独列出（skipped）并写明原因。";

export type FaultPackageResult = {
  blob: Blob;
  fileName: string;
  /** 整包 sha256（服务端 `x-package-digest`）。 */
  digest: string;
  /** 包内条目数（服务端 `x-package-entries`）。 */
  entries: number;
};

export const DEFAULT_PACKAGE_DIGEST = "未知摘要";
export const DEFAULT_PACKAGE_ENTRIES = 0;

/** 附件名以响应头为准（服务端按故障号生成），头缺失时退回 `fault-{id}.zip`。 */
export function faultPackageFileName(disposition: string | null | undefined, faultId: string): string {
  const matched = disposition ? /filename="([^"]+)"/.exec(disposition) : null;
  const fallback = `fault-${faultId || "unknown"}.zip`;
  const name = matched?.[1]?.trim();
  return name ? name : fallback;
}

/** 摘要只展示前 16 位：足够现场比对，又不至于把一行撑爆。 */
export function shortPackageDigest(digest: string): string {
  const text = (digest || "").trim();
  if (!text) return DEFAULT_PACKAGE_DIGEST;
  return text.slice(0, 16);
}

/** 下载成功后的提示：包名、条目数、摘要前缀，够现场确认拿到的是哪一包。 */
export function faultPackageHeadline(result: {
  fileName: string;
  digest: string;
  entries: number;
}): string {
  const entries = result.entries > 0 ? `包内 ${result.entries} 个文件` : "包内文件数未知";
  return `已下载故障包：${result.fileName || "fault.zip"} · ${entries} · 校验摘要 ${shortPackageDigest(result.digest)}`;
}

/** 读响应头里的条目数；缺失或不是正整数时按 0（未知）处理。 */
export function readPackageEntries(value: string | null | undefined): number {
  const parsed = Number.parseInt((value ?? "").trim(), 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : DEFAULT_PACKAGE_ENTRIES;
}

/** 真正下载：`GET /api/v2/faults/{id}/package`，失败时把服务端的中文说明带出去。 */
export async function downloadFaultPackage(
  apiBase: string,
  faultId: string,
  token: string,
): Promise<FaultPackageResult> {
  const response = await fetch(
    `${apiBase}/api/v2/faults/${encodeURIComponent(faultId)}/package`,
    { headers: { authorization: `Bearer ${token}` } },
  );
  if (!response.ok) {
    const text = await response.text();
    throw new Error(text.slice(0, 200) || response.statusText);
  }
  return {
    blob: await response.blob(),
    fileName: faultPackageFileName(response.headers.get("content-disposition"), faultId),
    digest: (response.headers.get("x-package-digest") ?? "").trim(),
    entries: readPackageEntries(response.headers.get("x-package-entries")),
  };
}
