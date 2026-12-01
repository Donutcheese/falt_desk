/** docx 段 71/72/73：通知渠道台账的前端口径（含 FTP 文件投递，段 71）。 */

export type PushTransport = {
  host: string;
  port: number;
  helo: string;
  tls: string;
  auth: boolean;
  timeout_ms: number;
  from?: string;
  default_recipients?: number;
};

export type PushChannel = {
  channel: string;
  kind: string;
  label: string;
  available: boolean;
  state: string;
  docx: string;
  delivery: string;
  required_config: string[];
  deferred_reason: string | null;
  payload_contract: Record<string, unknown>;
  transport?: PushTransport | null;
  caliber?: string;
};

/** 邮件渠道单独摘出来的一份状态摘要（比渠道数组更好读）。 */
export type PushEmailStatus = {
  channel: string;
  configured: boolean;
  transport: PushTransport | null;
  missing_config: string[];
  reason: string | null;
  caliber?: string;
};

export type PushChannels = {
  channels: PushChannel[];
  total: number;
  available: number;
  deferred: number;
  caliber: string;
  http_dispatcher: Record<string, unknown>;
  email?: PushEmailStatus;
  sms?: PushGatewayStatus;
  app?: PushGatewayStatus;
  ftp?: PushGatewayStatus;
};

/** 短信 / APP 网关的地址摘要（来自网关配置，绝不含口令与令牌）。 */
export type PushEndpoint = {
  url: string;
  host: string;
  port: number;
  path: string;
  tls: string;
};

/** 短信网关传输参数摘要（docx 段 73）。 */
export type SmsTransport = {
  url: PushEndpoint;
  auth: boolean;
  sign: boolean;
  template: string | null;
  default_targets: number;
  timeout_ms: number;
  caliber?: string;
};

/** APP 推送网关传输参数摘要（docx 段 73）。 */
export type AppTransport = {
  url: PushEndpoint;
  auth: boolean;
  timeout_ms: number;
  caliber?: string;
};

/** FTP 上传参数摘要（docx 段 71，被动模式；口令永不返回）。 */
export type FtpTransport = {
  host: string;
  port: number;
  user: string;
  auth: boolean;
  dir: string | null;
  timeout_ms: number;
  mode: string;
  file_name: string;
  tls: string;
  caliber?: string;
};

/** 短信 / APP 网关 / FTP 状态摘要，比渠道数组里那一行更好读。 */
export type PushGatewayStatus = {
  channel: string;
  configured: boolean;
  transport: SmsTransport | AppTransport | FtpTransport | null;
  missing_config: string[];
  reason: string | null;
  caliber?: string;
};

export type GatewayChannel = "sms" | "app" | "ftp";

export function channelStateBadge(channel: PushChannel): { text: string; tone: string } {
  if (channel.available) return { text: "已接入", tone: "success" };
  return { text: "未接入", tone: "warning" };
}

/** 台账概览一句话：只说数字与已接入渠道，不把未接入说成可用。 */
export function channelsHeadline(catalog: PushChannels | null): string {
  if (!catalog) return "渠道台账加载中…";
  const available = catalog.channels
    .filter((item) => item.available)
    .map((item) => item.channel)
    .join("、");
  return `${catalog.total} 个渠道：已接入 ${catalog.available} 个（${available || "无"}），未接入 ${catalog.deferred} 个。`;
}

/** 未接入渠道的缺口描述，含必填配置。 */
export function channelGapText(channel: PushChannel): string {
  if (channel.available) return `需要：${channel.required_config.join("、")}`;
  return `${channel.deferred_reason ?? "未接入"}；需配置：${channel.required_config.join("、")}`;
}

/**
 * 邮件渠道一句话状态（docx 段 72「邮件通知」）。
 *
 * 三种情况分开说：台账还没加载、已配置（给出中继与收件人规模）、未配置（列出缺哪几个环境变量）。
 * 不把「未配置」说成「可用」，与后端 422 channel_unavailable 的口径一致。
 */
export function emailChannelStatus(catalog: PushChannels | null): { text: string; tone: string } {
  if (!catalog) return { text: "邮件渠道状态未知（台账加载中）", tone: "warning" };
  const email = catalog.email ?? null;
  const fromList = catalog.channels.find((item) => item.channel === "email") ?? null;
  const configured = email ? email.configured : Boolean(fromList?.available);
  if (configured) {
    const transport = email?.transport ?? fromList?.transport ?? null;
    const relay = transport ? `${transport.host}:${transport.port}` : "SMTP 中继";
    const recipients =
      transport && typeof transport.default_recipients === "number"
        ? `，默认收件人 ${transport.default_recipients} 个`
        : "";
    return { text: `邮件渠道已接入：${relay}${recipients}`, tone: "success" };
  }
  const missing = email?.missing_config ?? fromList?.required_config ?? [];
  const reason = email?.reason ?? fromList?.deferred_reason ?? null;
  const missingText = missing.length > 0 ? `缺 ${missing.join("、")}` : "缺少 SMTP 配置";
  return {
    text: `邮件渠道未接入：${missingText}${reason ? `（${reason}）` : ""}`,
    tone: "warning",
  };
}

/** 邮件入队参数说明：界面据此提示 target/payload 写法。 */
export function emailEnqueueHint(): string {
  return "channel=email 时 target 填收件人（; 或 , 分隔，留空用默认收件人），payload 填 {\"subject\":\"主题\",\"body\":\"正文\"} 或纯文本正文。";
}

/**
 * 短信 / APP 渠道一句话状态（docx 段 73「告警推送拓展」）。
 *
 * 三种情况分开说：台账还没加载、已配置（给出网关地址与接收人/令牌规模）、
 * 未配置（列出缺哪几个环境变量）。不把「未配置」说成「可用」。
 */
export function gatewayStatus(
  catalog: PushChannels | null,
  channel: GatewayChannel,
): { text: string; tone: string } {
  const label = channel === "sms" ? "短信" : channel === "app" ? "APP 推送" : "FTP 文件投递";
  if (!catalog) return { text: `${label}渠道状态未知（台账加载中）`, tone: "warning" };
  const status =
    (channel === "sms" ? catalog.sms : channel === "app" ? catalog.app : catalog.ftp) ?? null;
  const fromList = catalog.channels.find((item) => item.channel === channel) ?? null;
  const configured = status ? status.configured : Boolean(fromList?.available);
  if (configured) {
    const transport = status?.transport ?? null;
    if (channel === "ftp") {
      const ftp = transport as FtpTransport | null;
      const target = ftp ? `ftp://${ftp.host}:${ftp.port}` : "FTP 服务器";
      const dir = ftp?.dir ? `，目录 ${ftp.dir}` : "，登录后直接上传";
      const auth = ftp?.auth ? "，带账号口令" : "，匿名登录";
      const mode = ftp?.mode === "passive" ? "（被动模式）" : "";
      return { text: `${label}渠道已接入：${target}${dir}${auth}${mode}`, tone: "success" };
    }
    const endpoint = transport ? `${(transport as SmsTransport).url.host}:${(transport as SmsTransport).url.port}` : "HTTP 网关";
    if (channel === "sms") {
      const sms = status?.transport as SmsTransport | null | undefined;
      const receivers = sms && typeof sms.default_targets === "number" ? `，默认接收人 ${sms.default_targets} 个` : "";
      const sign = sms?.sign ? "，已报备签名" : "";
      return { text: `${label}渠道已接入：${endpoint}${receivers}${sign}`, tone: "success" };
    }
    const auth = status?.transport?.auth ? "，带 Bearer 令牌" : "";
    return { text: `${label}渠道已接入：${endpoint}${auth}`, tone: "success" };
  }
  const missing = status?.missing_config ?? fromList?.required_config ?? [];
  const reason = status?.reason ?? fromList?.deferred_reason ?? null;
  const missingText =
    missing.length > 0 ? `缺 ${missing.join("、")}` : `缺少${channel === "ftp" ? "FTP 服务器" : `${label}网关`}配置`;
  return {
    text: `${label}渠道未接入：${missingText}${reason ? `（${reason}）` : ""}`,
    tone: "warning",
  };
}

/** 短信 / APP 入队参数说明：界面据此提示 target/payload 写法。 */
export function gatewayEnqueueHint(channel: GatewayChannel): string {
  if (channel === "sms") {
    return "channel=sms 时 target 填手机号（; 或 , 分隔，留空用 FAULT_PLATFORM_SMS_TO），payload 填 {\"to\":\"13800138000\",\"content\":\"正文\"} 或纯文本正文。";
  }
  if (channel === "ftp") {
    return "channel=ftp 时 target 填远端文件名（含扩展名，如 alarm-1.json，留空按 FAULT_PLATFORM_FTP_FILE_NAME 模板），payload 填 {\"file_name\":\"alarm-1.json\",\"content\":\"正文\",\"remote_dir\":\"tide/wave\"} 或纯文本正文。";
  }
  return "channel=app 时 target 填目标设备/用户标识（; 或 , 分隔，可留空），payload 填 {\"title\":\"标题\",\"body\":\"正文\",\"targets\":[\"device-1\"]} 或纯文本正文。";
}
