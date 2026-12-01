/**
 * 迁移 parity：链路配置（新建 / 关闭 / 端口探测）与装置召测（param_read 提交、回执、取消）。
 *
 * 口径：
 * - 链路是采集端的运行态，本平台只把配置写进控制面，阶段与回执原样展示，不替采集端判断成功。
 * - 202 只代表「命令已受理」，装置是否执行看回执终态（succeeded / failed / timed_out / cancelled）；
 *   超时、断链、无回包都由采集端如实标记，界面不把它翻译成成功。
 * - 关闭链路只关传输并保留登记（阶段变「已断开」），登记名额照旧占着；要彻底清空需重启采集端。
 */
import type {
  CommandReceipt,
  CommandStatus,
  LinkCommandRequest,
  LinkConfig,
  LinkCreateResult,
  LinkEncoding,
  LinkPhase,
  LinkPort,
  LinkPortList,
  LinkView,
  WaveProfile,
} from "../../../contracts/types/v2.ts";

export type {
  CommandReceipt,
  CommandStatus,
  LinkCommandRequest,
  LinkConfig,
  LinkCreateResult,
  LinkEncoding,
  LinkPhase,
  LinkPort,
  LinkPortList,
  LinkView,
  WaveProfile,
};

/** 台账一行就是契约里的 `LinkView`；运行事实（代次、关闭裁决、装置原始字节）随视图一起给出。 */
export type LinkRecord = LinkView;

export const LINKS_PATH = "/api/v2/links";
export const LINK_PORTS_PATH = "/api/v2/links/ports";

export function linkPath(linkId: string): string {
  return `/api/v2/links/${encodeURIComponent(linkId)}`;
}

/** 打开链路（控制面 `open`）：新建只登记配置，传输要显式打开，阶段异步推进。 */
export function linkOpenPath(linkId: string): string {
  return `/api/v2/links/${encodeURIComponent(linkId)}/open`;
}

export function linkCommandsPath(linkId: string): string {
  return `/api/v2/links/${encodeURIComponent(linkId)}/commands`;
}

export function commandPath(commandId: string): string {
  return `/api/v2/commands/${encodeURIComponent(commandId)}`;
}

export function commandCancelPath(commandId: string): string {
  return `/api/v2/commands/${encodeURIComponent(commandId)}/cancel`;
}

export const LINK_PROFILES: WaveProfile[] = [
  "flutter_ceju_current_v1",
  "ceju_abc_extension_v1",
  "light_legacy_v1",
];

export const LINK_PROFILE_TEXT: Record<WaveProfile, string> = {
  flutter_ceju_current_v1: "GB/T 35721 规约",
  ceju_abc_extension_v1: "测距 ABC 扩展（ceju_abc_extension_v1）",
  light_legacy_v1: "早期轻量规约（light_legacy_v1）",
};

export const LINK_ENCODINGS: LinkEncoding[] = [
  "by_packet_type",
  "i16_be_single",
  "u16_be_single",
  "packed12_abc",
  "i16_le_abc",
];

export const LINK_ENCODING_TEXT: Record<LinkEncoding, string> = {
  by_packet_type: "按报文类型（by_packet_type）",
  i16_be_single: "i16 大端单通道（i16_be_single）",
  u16_be_single: "u16 大端单通道（u16_be_single）",
  packed12_abc: "12 位打包 ABC（packed12_abc）",
  i16_le_abc: "i16 小端 ABC（i16_le_abc）",
};

/** 采集端只接受这 13 档波特率（`links_openapi.rs` 的 `SERIAL_BAUD_RATES`）。 */
export const BAUD_RATES = [300, 600, 1200, 2400, 4800, 9600, 14400, 19200, 38400, 57600, 115200, 230400, 460800];

export const PARITY_TEXT: Record<string, string> = {
  none: "无校验",
  odd: "奇校验",
  even: "偶校验",
  mark: "标记校验",
  space: "空格校验",
};

export const FLOW_CONTROL_TEXT: Record<string, string> = {
  none: "无流控",
  xon_xoff: "软件流控（xon_xoff）",
  rts_cts: "硬件流控（rts_cts）",
  dtr_dsr: "硬件流控（dtr_dsr）",
};

export const LINK_PHASE_TEXT: Record<string, string> = {
  configured: "已配置",
  opening: "打开中",
  transport_open: "传输已打开",
  closing: "关闭中",
  disconnected: "已断开",
  fault: "故障",
};

export function phaseText(phase: string | null | undefined): string {
  if (!phase) return "—";
  return LINK_PHASE_TEXT[phase] ?? phase;
}

/**
 * 打开与关闭都由采集端异步推进，`opening` / `closing` 只是过渡阶段。
 * 台账停在这两个阶段时页面要接着刷新，才能看到稳定阶段与关闭裁决。
 */
export const LINK_TRANSITION_PHASES: readonly string[] = ["opening", "closing"];

export function linkTransitionPending(rows: readonly { phase: string }[] | null | undefined): boolean {
  if (!rows || rows.length === 0) return false;
  return rows.some((row) => LINK_TRANSITION_PHASES.includes(row.phase));
}

/** 关闭请求的裁决文案；空表示还没关闭过或采集端没上报。 */
export const CLOSE_OUTCOME_TEXT: Record<string, string> = {
  accepted: "本次关闭被接受",
  already_closing: "链路本来就在关闭",
  already_disconnected: "链路本来已断开",
};

export function closeOutcomeText(outcome: string | null | undefined): string {
  if (!outcome) return "—";
  return CLOSE_OUTCOME_TEXT[outcome] ?? outcome;
}

/**
 * 代次文案：`generation` 是采集端的传输代次计数，每次打开、关闭、重连或转故障都会换一代。
 * `evidence_generation` 与它不一致，说明在线/规约证据是上一代留下的，不能当成当前连接已确认。
 */
export function generationText(
  view: { generation?: number | null; evidence_generation?: number | null } | null | undefined,
): string {
  const generation = view?.generation ?? null;
  if (generation === null) return "—";
  const evidence = view?.evidence_generation ?? null;
  if (evidence === generation) return `第 ${generation} 代`;
  return `第 ${generation} 代（证据停在${evidence === null ? "无" : `第 ${evidence} 代`}）`;
}

export const LINK_RUNTIME_CALIBER =
  "代次由采集端推进：打开、关闭、重连和转入故障都会换一代。装置在线与规约确认的证据只在同一代里有效，" +
  "「证据停在上一代」说明当前这次连接还没有拿到可信证据，界面照实标出，不把它读成在线。";

export const LINK_ADMIN_CALIBER =
  "链路配置写进采集端控制面：新建后由采集端按 transport 打开（tcp 直连 / 串口按波特率与校验位），阶段依次是已配置、打开中、传输已打开；" +
  "关闭链路只关传输并保留登记，阶段变「已断开」，登记名额照旧占着，要彻底清空需重启采集端。" +
  "装置召测（param_read）提交的是受控命令，202 只代表受理，装置回包、超时、失败都由采集端回执如实标记，平台不代填结论。";

export type LinkForm = {
  transport: "tcp" | "serial";
  device_id: string;
  profile: WaveProfile;
  encoding: LinkEncoding;
  /** 空串表示跟随报文（提交为 null）。 */
  manual_rate_hz: string;
  auto_reconnect: boolean;
  host: string;
  port: string;
  endpoint: string;
  baud_rate: string;
  parity: string;
  flow_control: string;
};

export function defaultLinkForm(): LinkForm {
  return {
    transport: "tcp",
    device_id: "",
    profile: "flutter_ceju_current_v1",
    encoding: "i16_be_single",
    manual_rate_hz: "",
    auto_reconnect: true,
    host: "127.0.0.1",
    port: "",
    endpoint: "",
    baud_rate: "115200",
    parity: "none",
    flow_control: "none",
  };
}

function manualRate(text: string): { ok: true; value: number | null } | { ok: false; error: string } {
  const raw = text.trim();
  if (raw === "") return { ok: true, value: null };
  const value = Number(raw);
  if (!Number.isFinite(value) || value <= 0) {
    return { ok: false, error: "采样率要填正数（单位 Hz），留空表示跟随报文" };
  }
  return { ok: true, value };
}

/** 按 `LinkConfig` 契约拼请求体；全部校验在本地先做一遍，错在哪一句就直接说清。 */
export function buildLinkConfig(form: LinkForm): { ok: true; config: LinkConfig } | { ok: false; error: string } {
  const deviceId = form.device_id.trim();
  if (deviceId === "") return { ok: false, error: "装置标识不能为空" };
  if (deviceId.length > 64) return { ok: false, error: "装置标识最长 64 个字符" };
  const rate = manualRate(form.manual_rate_hz);
  if (!rate.ok) return { ok: false, error: rate.error };
  const common = {
    device_id: deviceId,
    profile: form.profile,
    encoding: form.encoding,
    manual_rate_hz: rate.value,
    auto_reconnect: form.auto_reconnect,
  };
  if (form.transport === "tcp") {
    const host = form.host.trim();
    if (host === "") return { ok: false, error: "tcp 链路要填主机名或 IP" };
    const port = Number(form.port.trim());
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      return { ok: false, error: "tcp 端口要填 1–65535 的整数" };
    }
    return { ok: true, config: { transport: "tcp", host, port, ...common } };
  }
  const endpoint = form.endpoint.trim();
  if (endpoint === "") return { ok: false, error: "串口链路要填设备节点（例如 COM3 或 /dev/ttyS0）" };
  const baud = Number(form.baud_rate.trim());
  if (!BAUD_RATES.includes(baud)) {
    return { ok: false, error: `波特率只能是 ${BAUD_RATES.join(" / ")} 之一` };
  }
  return {
    ok: true,
    config: {
      transport: "serial",
      endpoint,
      baud_rate: baud as (typeof BAUD_RATES)[number],
      parity: form.parity as "none" | "odd" | "even" | "mark" | "space",
      flow_control: form.flow_control as "none" | "xon_xoff" | "rts_cts" | "dtr_dsr",
      ...common,
    } as LinkConfig,
  };
}

const PROTOCOL_DEVICE_ID_HEX = /^[0-9a-fA-F]{34}$/;

/** 界面支持的两类受控命令：参数召测与人工触发报文（人工报文 10 秒无确认会记 timed_out）。 */
export type ManualCommandKind = "param_read" | "manual";

export const MANUAL_COMMAND_TEXT: Record<ManualCommandKind, string> = {
  param_read: "参数召测（param_read，等装置回参数应答）",
  manual: "人工触发报文（manual，等装置确认，10 秒无确认记超时）",
};

/** 报文类型：9/10/11 由协议定义为人工触发报文（契约 `ManualCommandRequest.packet_type`）。 */
export const MANUAL_PACKET_TYPES = [9, 10, 11];

/**
 * 拼受控命令：两类命令都要装置标识与 16 字节十六进制装置地址（协议里就是 32 个 hex 字符）。
 * `manual` 还要报文类型；`param_read` 不带报文类型，避免和契约字段冲突。
 */
export function buildManualCommand(
  kind: ManualCommandKind,
  deviceId: string,
  protocolDeviceIdHex: string,
  packetType: number = 11,
): { ok: true; command: LinkCommandRequest } | { ok: false; error: string } {
  const device = deviceId.trim();
  const hex = protocolDeviceIdHex.trim();
  if (device === "") return { ok: false, error: "召测要选一条链路，链路里带装置标识" };
  if (!PROTOCOL_DEVICE_ID_HEX.test(hex)) {
    return { ok: false, error: "装置地址要填 34 个十六进制字符（17 字节）" };
  }
  const idHex = hex.toUpperCase();
  if (kind === "manual") {
    if (!MANUAL_PACKET_TYPES.includes(packetType)) {
      return { ok: false, error: `人工报文类型只能是 ${MANUAL_PACKET_TYPES.join(" / ")}` };
    }
    return { ok: true, command: { kind: "manual", device_id: device, protocol_device_id_hex: idHex, packet_type: packetType as 9 | 10 | 11 } };
  }
  return { ok: true, command: { kind: "param_read", device_id: device, protocol_device_id_hex: idHex } };
}

export function commandKindText(kind: string | null | undefined): string {
  switch (kind) {
    case "manual":
      return "人工报文";
    case "param_read":
      return "参数召测";
    case "param_set":
      return "参数整定";
    case "reset":
      return "装置复位";
    case "debug_frame":
      return "调试试发帧";
    default:
      return kind || "—";
  }
}

export function commandStatusText(status: CommandStatus | string | null | undefined): string {
  switch (status) {
    case "queued":
      return "已受理，等待下发（queued）";
    case "sent":
      return "已下发（sent）";
    case "succeeded":
      return "装置已回包（succeeded）";
    case "failed":
      return "下发失败（failed）";
    case "timed_out":
      return "等太久没回包，已超时（timed_out）";
    case "cancelled":
      return "已取消（cancelled）";
    default:
      return status ? String(status) : "—";
  }
}

/** queued / sent 还在路上，界面要继续轮询；其余都是终态。 */
export function receiptTerminal(status: CommandStatus | string | null | undefined): boolean {
  return status !== "queued" && status !== "sent" && Boolean(status);
}

export function receiptText(receipt: CommandReceipt | null | undefined): string {
  if (!receipt) return "还没有提交过召测命令";
  const parts = [
    `${commandKindText(receipt.kind)} · ${commandStatusText(receipt.status)}`,
    `装置 ${receipt.device_id || "—"}`,
  ];
  if (receipt.reason) parts.push(`原因：${receipt.reason}`);
  if (receipt.finished_at) parts.push(`结束于 ${receipt.finished_at}`);
  return parts.join("｜");
}

export function linkConfigSummary(config: LinkConfig | null | undefined): string {
  if (!config) return "—";
  if (config.transport === "tcp") {
    return `tcp ${config.host}:${config.port} · 装置 ${config.device_id} · ${config.profile} / ${config.encoding}`;
  }
  return `串口 ${config.endpoint} · ${config.baud_rate ?? 115200} 8N1 · 装置 ${config.device_id} · ${config.profile} / ${config.encoding}`;
}

/** 控制面与 api 的机器码 → 现场能照着改的一句话；未知码回落服务端说明。 */
export function linkErrorText(reason: string | null | undefined, fallback: string): string {
  switch (reason) {
    case "link_invalid":
      return `链路参数没通过采集端校验：${fallback}`;
    case "link_capacity_exhausted":
      return "链路数已达采集端上限（FAULT_PLATFORM_MAX_LINKS），先关掉不用的链路或调大上限后重启采集端";
    case "idempotency_required":
      return "这条命令没带「重复提交保护」凭据（请求头 Idempotency-Key）；界面已自动生成，重试即可";
    case "link_unavailable":
      return "采集端控制面不可用：确认采集端已用 --serve-control 启动且本机 API 指到同一控制端口";
    case "command_not_found":
      return "这条回执已经查不到了（可能采集端重启过），请重新提交";
    case "forbidden":
      return "当前账号没有「链路管理 / 命令下发」权限（links.manage、links.commands.submit），只能查看";
    case "unauthorized":
      return "登录已失效，请重新登录后再操作";
    case "bad_json":
      return "提交内容格式不对，请检查填写内容";
    case "service_degraded":
      return `采集端返回的数据不完整：${fallback}`;
    default:
      return fallback;
  }
}

/** 回执轮询间隔：现场链路打开/回包都在百毫秒级，2 秒一次足够，且不刷爆控制面。 */
export const COMMAND_POLL_MS = 2000;

/** 协议发送（`capability.protocol.send`）：把整定、复位、调试试发帧做成受控命令，回执看装置回包。 */
export const PROTOCOL_SEND_CALIBER =
  "协议发送走受控命令：链路要已登记并打开传输，命令带 Idempotency-Key，202 只代表已受理。\n" +
  "整定要填齐十项参数（编号 0x0001–0x000A，表 G.21）；复位等装置回 0x01 控制应答，首字节 0x00 为成功、0xFF 为失败。\n" +
  "参数整定与复位没有固定超时（装置不回就一直等），界面轮询约 60 秒后停下等人工刷新；调试试发帧要单独授权（links.commands.debug_frame），admin 默认没有这项。\n" +
  "平台不替装置下结论：回执里的 succeeded 表示采到装置应答，timed_out 只表示主机等待超时。";

/** 表 G.21 固定十项参数编号 0x0001–0x000A；具体含义随装置点表，界面只按编号填值。 */
export const PARAMETER_CODES = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];

export function parameterCodeText(code: number): string {
  return `参数 0x${code.toString(16).toUpperCase().padStart(4, "0")}`;
}

export type ProtocolSendKind = "param_set" | "reset" | "debug_frame";

export const PROTOCOL_SEND_TEXT: Record<ProtocolSendKind, string> = {
  param_set: "参数整定（param_set，十项参数）",
  reset: "装置复位（reset，等 0x01 控制应答）",
  debug_frame: "调试试发帧（debug_frame，要单独授权）",
};

/** 每种命令实际要的权限：面板按权限灰掉，不做“点了才 403”。 */
export const PROTOCOL_SEND_PERMISSION: Record<ProtocolSendKind, string> = {
  param_set: "parameters.write",
  reset: "devices.reset",
  debug_frame: "links.commands.debug_frame",
};

function checkDevice(deviceId: string, hex: string): string | null {
  if (deviceId.trim() === "") return "先选一条链路：受控命令挂在线路上发";
  if (!PROTOCOL_DEVICE_ID_HEX.test(hex.trim())) return "装置地址要填 34 个十六进制字符（17 字节）";
  return null;
}

/** 参数整定：必须十项齐全（装置侧按 0x0001–0x000A 整包校验，缺项提交也发不出去）。 */
type ParamSetParameter = { code: 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10; value: number };

export function buildParamSetCommand(
  deviceId: string,
  protocolDeviceIdHex: string,
  values: string[],
): { ok: true; command: LinkCommandRequest } | { ok: false; error: string } {
  const bad = checkDevice(deviceId, protocolDeviceIdHex);
  if (bad) return { ok: false, error: bad };
  if (values.length !== PARAMETER_CODES.length) {
    return { ok: false, error: `参数整定要填齐 ${PARAMETER_CODES.length} 项参数` };
  }
  const parameters: Array<{ code: number; value: number }> = [];
  for (let index = 0; index < PARAMETER_CODES.length; index += 1) {
    const raw = values[index].trim();
    if (raw === "") {
      return { ok: false, error: `${parameterCodeText(PARAMETER_CODES[index])} 没有填值` };
    }
    const value = Number(raw);
    if (!Number.isFinite(value)) {
      return { ok: false, error: `${parameterCodeText(PARAMETER_CODES[index])} 不是数字：${raw}` };
    }
    parameters.push({ code: PARAMETER_CODES[index], value });
  }
  return {
    ok: true,
    command: {
      kind: "param_set",
      device_id: deviceId.trim(),
      protocol_device_id_hex: protocolDeviceIdHex.trim().toUpperCase(),
      parameters: parameters as ParamSetParameter[],
    },
  };
}

export function buildResetCommand(
  deviceId: string,
  protocolDeviceIdHex: string,
): { ok: true; command: LinkCommandRequest } | { ok: false; error: string } {
  const bad = checkDevice(deviceId, protocolDeviceIdHex);
  if (bad) return { ok: false, error: bad };
  return {
    ok: true,
    command: { kind: "reset", device_id: deviceId.trim(), protocol_device_id_hex: protocolDeviceIdHex.trim().toUpperCase() },
  };
}

const FRAME_HEX = /^([0-9a-fA-F]{2})+$/;

export function buildDebugFrameCommand(
  deviceId: string,
  protocolDeviceIdHex: string,
  frameHex: string,
): { ok: true; command: LinkCommandRequest } | { ok: false; error: string } {
  const bad = checkDevice(deviceId, protocolDeviceIdHex);
  if (bad) return { ok: false, error: bad };
  const frame = frameHex.replace(/\s+/g, "");
  if (frame === "") return { ok: false, error: "调试试发帧要填报文十六进制内容" };
  if (!FRAME_HEX.test(frame)) return { ok: false, error: "调试试发帧要按字节写成十六进制，例如 55 66 …（每个字节两位）" };
  return {
    ok: true,
    command: {
      kind: "debug_frame",
      device_id: deviceId.trim(),
      protocol_device_id_hex: protocolDeviceIdHex.trim().toUpperCase(),
      frame_hex: frame.toUpperCase(),
    },
  };
}
