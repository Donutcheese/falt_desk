/**
 * 桌面壳（Tauri）本地文件入口（UI-05 / UI-27）。
 *
 * 壳层只读「操作系统交给它的文件」：启动参数（资源管理器「打开方式」/命令行）与拖放到窗口，
 * 前端拿不到任意路径读取能力。这里只做三件事：探测桥接、解 base64 字节、把机器码翻成中文。
 * 浏览器里没有 `window.__TAURI__`，所有函数都返回「不可用」，页面不显示桌面入口。
 */

/** 壳层在收到新文件时推送的事件名（与 `src-tauri/src/files.rs` 的 `OPEN_FILE_EVENT` 一致）。 */
export const DESKTOP_OPEN_FILE_EVENT = "desk://open-file";

/** 与桌面壳 `MAX_IMPORT_BYTES`、契约 `x-import-rules.max_file_bytes` 一致。 */
export const DESKTOP_MAX_BYTES = 512 * 1024;

export type DesktopPendingFile = {
  path: string;
  name: string;
  extension: string;
  size_bytes: number;
};

export type DesktopFileError = { code: string; message: string };

export type DesktopPendingSnapshot = {
  files: DesktopPendingFile[];
  rejected: DesktopFileError[];
};

export type DesktopFileReadResult =
  | { ok: true; name: string; extension: string; sizeBytes: number; bytes: Uint8Array }
  | { ok: false; code: string | null; message: string };

type TauriInvoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;
type TauriListen = (
  event: string,
  handler: (payload: { payload: unknown }) => void,
) => Promise<() => void>;

type TauriGlobal = {
  core?: { invoke?: TauriInvoke };
  event?: { listen?: TauriListen };
};

function tauri(): TauriGlobal | null {
  const candidate = (globalThis as { __TAURI__?: TauriGlobal }).__TAURI__;
  return candidate ?? null;
}

/** 是否运行在桌面壳里（浏览器为 false）。 */
export function desktopBridgeAvailable(): boolean {
  const bridge = tauri();
  return typeof bridge?.core?.invoke === "function";
}

export const DESKTOP_FILE_ERROR_TEXT: Record<string, string> = {
  desktop_file_not_pending: "这个路径不是操作系统交给桌面壳的文件，已拒绝读取",
  desktop_file_not_found: "文件已不在原位置，请重新拖入或重新打开",
  desktop_file_extension_unsupported: "只支持 .all / .npy / .csv / .txt",
  desktop_file_too_large: "文件超过 512 KiB 上限",
  desktop_file_empty: "文件是空的（0 字节）",
  desktop_file_read_failed: "读取文件失败，请确认文件没有被占用",
};

export function desktopFileErrorText(code: string | null | undefined, fallback: string): string {
  const key = (code ?? "").trim();
  const known = DESKTOP_FILE_ERROR_TEXT[key];
  if (known) return `${known}（${key}）`;
  return key ? `${fallback}（${key}）` : fallback;
}

const BASE64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/** 解壳层回的 base64（标准字母表 + `=` 填充）；非法字符直接报错，不猜。 */
export function decodeBase64(base64: string): Uint8Array {
  const cleaned = base64.replace(/\s+/g, "");
  if (cleaned.length % 4 !== 0) {
    throw new Error("base64 长度不是 4 的倍数");
  }
  const padding = cleaned.endsWith("==") ? 2 : cleaned.endsWith("=") ? 1 : 0;
  const bytes = new Uint8Array((cleaned.length / 4) * 3 - padding);
  let offset = 0;
  for (let index = 0; index < cleaned.length; index += 4) {
    const chunk = cleaned.slice(index, index + 4);
    let triple = 0;
    for (let slot = 0; slot < 4; slot += 1) {
      const char = chunk[slot];
      let value: number;
      if (char === "=") {
        // 填充只允许出现在最后一组的末尾。
        if (index + 4 !== cleaned.length || slot < 4 - padding) {
          throw new Error("base64 填充位置不对");
        }
        value = 0;
      } else {
        value = BASE64_ALPHABET.indexOf(char);
        if (value < 0) throw new Error(`base64 里有非法字符「${char}」`);
      }
      triple = (triple << 6) | value;
    }
    bytes[offset] = (triple >> 16) & 0xff;
    if (offset + 1 < bytes.length) bytes[offset + 1] = (triple >> 8) & 0xff;
    if (offset + 2 < bytes.length) bytes[offset + 2] = triple & 0xff;
    offset += 3;
  }
  return bytes;
}

/** 拉当前待读文件列表；不在桌面壳里返回空表。 */
export async function listPendingDesktopFiles(): Promise<DesktopPendingSnapshot> {
  const invoke = tauri()?.core?.invoke;
  if (typeof invoke !== "function") return { files: [], rejected: [] };
  try {
    const snapshot = (await invoke("desktop_pending_files")) as DesktopPendingSnapshot | null;
    return {
      files: snapshot?.files ?? [],
      rejected: snapshot?.rejected ?? [],
    };
  } catch {
    return { files: [], rejected: [] };
  }
}

/** 读队列里的文件内容；路径不在壳层队列里会被壳层拒绝。 */
export async function readDesktopFile(path: string): Promise<DesktopFileReadResult> {
  const invoke = tauri()?.core?.invoke;
  if (typeof invoke !== "function") {
    return { ok: false, code: "desktop_bridge_unavailable", message: "不在桌面壳里，没有本地文件入口" };
  }
  try {
    const payload = (await invoke("desktop_read_pending_file", { path })) as {
      name?: string;
      extension?: string;
      size_bytes?: number;
      base64?: string;
    } | null;
    const bytes = decodeBase64(payload?.base64 ?? "");
    return {
      ok: true,
      name: payload?.name ?? "未命名",
      extension: payload?.extension ?? "",
      sizeBytes: payload?.size_bytes ?? bytes.length,
      bytes,
    };
  } catch (thrown) {
    const failure = thrown as { code?: string; message?: string } | null;
    const code = failure?.code ?? null;
    return {
      ok: false,
      code,
      message: desktopFileErrorText(code, failure?.message ?? "桌面文件读取失败"),
    };
  }
}

/** 监听壳层推送的新文件；不在桌面壳里返回 null。 */
export async function listenDesktopOpenFiles(
  handler: (snapshot: DesktopPendingSnapshot) => void,
): Promise<(() => void) | null> {
  const listen = tauri()?.event?.listen;
  if (typeof listen !== "function") return null;
  try {
    return await listen(DESKTOP_OPEN_FILE_EVENT, (event) => {
      const payload = event?.payload as DesktopPendingSnapshot | null;
      if (!payload) return;
      handler({ files: payload.files ?? [], rejected: payload.rejected ?? [] });
    });
  } catch {
    return null;
  }
}

/**
 * 壳层只读探测的本机服务状态（`desktop_service_snapshot` 的原样投影）。
 * 字段与 `src-tauri/src/service.rs` 的 `ServiceSnapshot` 逐项对应：壳层只探测端口与密钥文件，不启动任何服务。
 */
export type DesktopServiceSnapshot = {
  api_port: number;
  ingest_control_port: number;
  api_reachable: boolean;
  ingest_control_reachable: boolean;
  control_key_present: boolean;
  control_key_path: string;
  api_message: string;
  ingest_control_message: string;
  blocked_dependency: string[];
  notes: string[];
};

function stringList(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
}

/** 把壳层回来的对象校验成快照；端口字段缺失或类型不对直接 null，不拿默认值糊过去。 */
export function parseDesktopServiceSnapshot(raw: unknown): DesktopServiceSnapshot | null {
  if (!raw || typeof raw !== "object") return null;
  const record = raw as Record<string, unknown>;
  if (typeof record.api_port !== "number" || typeof record.ingest_control_port !== "number") {
    return null;
  }
  return {
    api_port: record.api_port,
    ingest_control_port: record.ingest_control_port,
    api_reachable: record.api_reachable === true,
    ingest_control_reachable: record.ingest_control_reachable === true,
    control_key_present: record.control_key_present === true,
    control_key_path: typeof record.control_key_path === "string" ? record.control_key_path : "",
    api_message: typeof record.api_message === "string" ? record.api_message : "",
    ingest_control_message:
      typeof record.ingest_control_message === "string" ? record.ingest_control_message : "",
    blocked_dependency: stringList(record.blocked_dependency),
    notes: stringList(record.notes),
  };
}

/** 拉本机服务快照；不在桌面壳里或壳层调用失败时返回 null，页面据此如实说「没有这条命令」。 */
export async function desktopServiceSnapshot(): Promise<DesktopServiceSnapshot | null> {
  const invoke = tauri()?.core?.invoke;
  if (typeof invoke !== "function") return null;
  try {
    return parseDesktopServiceSnapshot(await invoke("desktop_service_snapshot"));
  } catch {
    return null;
  }
}

/** 取壳层认定的数据目录（Windows 为 `%ProgramData%\FaultLocation`）；浏览器里返回 null。 */
export async function desktopDataDir(): Promise<string | null> {
  const invoke = tauri()?.core?.invoke;
  if (typeof invoke !== "function") return null;
  try {
    const value = await invoke("desktop_data_dir");
    return typeof value === "string" && value.trim() !== "" ? value : null;
  } catch {
    return null;
  }
}

/** 端口可达性的中文口径；还没探测到（null）不写成「不可达」。 */
export function reachText(reachable: boolean | null): string {
  if (reachable === null) return "未探测";
  return reachable ? "可达" : "不可达";
}

/** 壳层打印命令 `desktop_print_window` 的结果。 */
export type DesktopPrintResult =
  | { ok: true; requested: boolean; detail: string; channel: string }
  | { ok: false; code: string; message: string };

/** 与 `src-tauri/src/print.rs` 的 `PRINT_DETAIL` 同口径的兜底文案（命令回了但没带 detail 时用）。 */
export const DESKTOP_PRINT_FALLBACK_DETAIL =
  "壳层已把打印请求交给 WebView：系统会弹出打印对话（Windows 上为 WebView2 打印预览），不会自动保存文件。";

/** 打印通道标识（与 `src-tauri/src/print.rs` 的 `PRINT_CHANNEL` 一致）。 */
export const DESKTOP_PRINT_CHANNEL = "webview_window_print";

/** 校验壳层回的打印结果：`requested` 不是 true 或整个不是对象时返回 null，不猜。 */
export function parseDesktopPrintOutcome(
  raw: unknown,
): { requested: boolean; detail: string; channel: string } | null {
  if (!raw || typeof raw !== "object") return null;
  const record = raw as Record<string, unknown>;
  if (record.requested !== true) return null;
  const detail = typeof record.detail === "string" ? record.detail.trim() : "";
  const channel = typeof record.channel === "string" ? record.channel.trim() : "";
  return {
    requested: true,
    detail: detail === "" ? DESKTOP_PRINT_FALLBACK_DETAIL : detail,
    channel: channel === "" ? DESKTOP_PRINT_CHANNEL : channel,
  };
}

/**
 * 调壳层命令打印当前页面。
 *
 * 壳层实现是 `WebviewWindow::print()`（等价于 `window.print()`）：弹系统打印对话，
 * 不落盘、不静默打印。浏览器里没有这条命令，返回 `desktop_bridge_unavailable`，
 * 由页面改用 `window.print()`。
 */
export async function printDesktopWindow(): Promise<DesktopPrintResult> {
  const invoke = tauri()?.core?.invoke;
  if (typeof invoke !== "function") {
    return {
      ok: false,
      code: "desktop_bridge_unavailable",
      message: "不在桌面壳里，没有桌面壳打印命令（浏览器请用页面上的浏览器打印）",
    };
  }
  try {
    const parsed = parseDesktopPrintOutcome(await invoke("desktop_print_window"));
    if (!parsed) {
      return { ok: false, code: "desktop_print_bad_payload", message: "壳层没有返回可识别的打印结果" };
    }
    return { ok: true, ...parsed };
  } catch (thrown) {
    const failure = thrown as { code?: string; message?: string } | string | null;
    const code =
      typeof failure === "string" ? "desktop_print_failed" : failure?.code ?? "desktop_print_failed";
    const reason =
      typeof failure === "string" ? failure : failure?.message ?? "壳层打印命令调用失败";
    return { ok: false, code, message: `桌面壳打印失败：${reason}` };
  }
}
