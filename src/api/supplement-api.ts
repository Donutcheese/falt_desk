import type { Client } from "./client.ts";
import { assertDeviceParamWireValue } from "./device-param-dictionary.ts";
import { ApiError } from "./errors.ts";
import type {
  DeviceSettingsDesiredPutRequest,
  DeviceSettingsDesiredPutResponse,
  DeviceSettingsDocument,
  ProtocolPreviewRequest,
  ProtocolPreviewResponse,
} from "./supplement-contract.ts";

async function supplementFetch<T>(
  baseUrl: string,
  getToken: () => string | null,
  path: string,
  init: RequestInit & { signal: AbortSignal },
): Promise<T> {
  const headers = new Headers(init.headers);
  const token = getToken();
  if (token) headers.set("authorization", `Bearer ${token}`);
  if (init.body && !headers.has("content-type")) headers.set("content-type", "application/json");
  const res = await fetch(`${baseUrl.replace(/\/$/, "")}${path}`, { ...init, headers });
  const text = await res.text();
  if (!res.ok) {
    let payload: unknown = null;
    try {
      payload = text ? JSON.parse(text) : null;
    } catch {
      payload = null;
    }
    throw new ApiError({
      kind: "http",
      status: res.status,
      code: payload && typeof payload === "object" && "code" in payload ? String((payload as { code: string }).code) : null,
      message:
        payload && typeof payload === "object" && "message" in payload
          ? String((payload as { message: string }).message)
          : res.statusText,
      requestId:
        payload && typeof payload === "object" && "request_id" in payload
          ? String((payload as { request_id: string }).request_id)
          : null,
      operation: path,
    });
  }
  if (res.status === 204 || !text) return null as T;
  return JSON.parse(text) as T;
}

export function createSupplementApi(deps: { baseUrl: string; getToken: () => string | null; client: Client }) {
  return {
    /** CONTRACT-SUPPLEMENT §3 已签 @ b22bca2 — GET — needs_backend */
    getDeviceSettings(deviceId: string, signal: AbortSignal) {
      return supplementFetch<DeviceSettingsDocument>(
        deps.baseUrl,
        deps.getToken,
        `/api/v2/devices/${encodeURIComponent(deviceId)}/settings`,
        { method: "GET", signal },
      );
    },
    /** §3 PUT — 发送前按参数字典校验 wire 类型，不做隐式转换；needs_backend */
    putDeviceSettingsDesired(deviceId: string, body: DeviceSettingsDesiredPutRequest, signal: AbortSignal) {
      for (const ch of body.changes) {
        assertDeviceParamWireValue(ch.key, ch.value);
      }
      return supplementFetch<DeviceSettingsDesiredPutResponse>(
        deps.baseUrl,
        deps.getToken,
        `/api/v2/devices/${encodeURIComponent(deviceId)}/settings/desired`,
        { method: "PUT", body: JSON.stringify(body), signal },
      );
    },
    /** §3：V1 dispatch 适配层（backend 内部映射 V2）；needs_backend */
    dispatchDeviceSettingsV1Adapter(deviceId: string, signal: AbortSignal) {
      return supplementFetch<{ command_id: string }>(
        deps.baseUrl,
        deps.getToken,
        `/api/v1/parameters/device_settings/${encodeURIComponent(deviceId)}/dispatch`,
        { method: "POST", signal },
      );
    },
    /** §10 现网 preview */
    protocolPreview(body: ProtocolPreviewRequest, signal: AbortSignal) {
      return supplementFetch<ProtocolPreviewResponse>(deps.baseUrl, deps.getToken, "/api/v2/protocol/preview", {
        method: "POST",
        body: JSON.stringify(body),
        signal,
      });
    },
  };
}

export type SupplementApi = ReturnType<typeof createSupplementApi>;
