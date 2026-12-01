/** 故障记录导出请求。服务端同时接受 GET/POST，这里固定 POST 并拒绝把错误正文存成 CSV。 */

export function faultExportInit(token: string): RequestInit {
  const headers: Record<string, string> = {};
  if (token) {
    headers.authorization = `Bearer ${token}`;
  }
  return { method: "POST", headers };
}

export function faultExportCsv(ok: boolean, body: string, statusText: string): string {
  if (!ok) {
    throw new Error(body.trim() || statusText || "导出失败");
  }
  return body;
}
