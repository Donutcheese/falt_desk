/**
 * docx 段 79：自定义报文解析规则（兼容主流电力通讯规约，适配不同型号采集终端）。
 *
 * 平台自有规约的分帧与字段解析是固定的；这里登记的是**厂家私有报文**的字段抽取规则。
 * 一条规则 = 一组匹配条件 + 若干字段描述；按 priority 从小到大匹配，命中第一条即停，
 * 只抽取不改报文。界面只负责把机器码翻成人话，不在前端重算偏移。
 */

export type FieldKind = "u8" | "u16" | "u32" | "i16" | "i32" | "bcd" | "ascii" | "hex";
export type ByteOrder = "big" | "little";

export type ParseFieldSpec = {
  name: string;
  offset: number;
  kind: FieldKind;
  len?: number | null;
  order?: ByteOrder;
  scale?: number | null;
  unit?: string | null;
};

export type ParseRuleMatch = {
  frame_type?: number | null;
  packet_type?: number | null;
  header_hex?: string | null;
  min_len?: number | null;
};

export type ParseRule = {
  name: string;
  enabled?: boolean;
  priority?: number;
  description?: string | null;
  field_count?: number;
  match?: ParseRuleMatch;
  fields: ParseFieldSpec[];
  updated_at?: string | null;
  updated_by?: string | null;
};

export type ParseRuleList = {
  rules: ParseRule[];
  total: number;
  enabled: number;
  caliber?: string;
};

export type ParseRuleUpsert = { created: boolean; rule: ParseRule; caliber?: string };

export type ParseRuleDelete = { deleted: boolean; name: string };

export type ParseRulePreviewRequest = {
  hex: string;
  frame_type?: number | null;
  packet_type?: number | null;
  record?: boolean;
};

export type ParsePreviewField = {
  name?: string;
  kind?: string;
  offset?: number;
  raw_hex?: string;
  value?: unknown;
  unit?: string | null;
};

export type ParseRulePreview = {
  matched: boolean;
  rule?: string | null;
  fields: ParsePreviewField[];
  warnings: string[];
  frame_len: number;
  raw_hex: string;
  total: number;
  enabled: number;
  caliber?: string;
  recorded?: number | null;
  record_skipped?: string | null;
};

export type ParseRuleHit = {
  hit_id: string;
  rule: string;
  device_id?: string | null;
  frame_type?: number | null;
  packet_type?: number | null;
  frame_len: number;
  raw_hex: string;
  values: { name?: string; value?: unknown; unit?: string | null }[];
  warnings: string[];
  observed_at: string;
};

export type ParseRuleHitList = { hits: ParseRuleHit[]; total: number; caliber?: string };

const KIND_TEXT: Record<FieldKind, string> = {
  u8: "1 字节无符号（0~255）",
  u16: "2 字节无符号（0~65535）",
  u32: "4 字节无符号（0~4294967295）",
  i16: "2 字节有符号（−32768~32767）",
  i32: "4 字节有符号（−2147483648~2147483647）",
  bcd: "BCD 十进制（变长）",
  ascii: "ASCII 文本（变长，可读字符）",
  hex: "原始 HEX（变长，按字节原样保留）",
};

/** 下拉选项：顺序按常用程度排，值直接就是契约里的编码名。 */
export const FIELD_KINDS: { value: FieldKind; label: string }[] = (
  ["u8", "u16", "u32", "i16", "i32", "bcd", "ascii", "hex"] as FieldKind[]
).map((value) => ({ value, label: KIND_TEXT[value] }));

/** 编码机器码 → 中文说明；未知码原样显示，避免后端新增编码时界面丢信息。 */
export function kindText(kind: string | null | undefined): string {
  if (!kind) return "—";
  return KIND_TEXT[kind as FieldKind] ?? kind;
}

export function orderText(order: string | null | undefined): string {
  if (order === "little") return "小端";
  if (order === "big" || order === undefined || order === null) return "大端";
  return String(order);
}

/** 台账一行：`3 字段 · 优先级 100 · 启用`。 */
export function ruleFieldSummary(rule: ParseRule): string {
  const count = rule.field_count ?? rule.fields.length;
  const priority = rule.priority ?? 100;
  return `${count} 个字段 · 优先级 ${priority} · ${rule.enabled === false ? "停用" : "启用"}`;
}

/**
 * 匹配条件一行。全部条件都没给时如实写「无条件」——那意味着任何帧都会被它命中，
 * 现场多半是配错了，界面必须让人一眼看出来。
 */
export function matchText(match: ParseRuleMatch | null | undefined): string {
  const parts: string[] = [];
  if (match?.frame_type !== null && match?.frame_type !== undefined) {
    parts.push(`帧类型 0x${match.frame_type.toString(16).toUpperCase()}`);
  }
  if (match?.packet_type !== null && match?.packet_type !== undefined) {
    parts.push(`报文类型 ${match.packet_type}`);
  }
  if (match?.header_hex) parts.push(`帧头 ${match.header_hex.replace(/\s+/g, "").toUpperCase()}`);
  if (match?.min_len !== null && match?.min_len !== undefined) parts.push(`整帧至少 ${match.min_len} 字节`);
  return parts.length === 0 ? "无条件（命中任何帧）" : parts.join(" / ");
}

const RULE_ERROR_TEXT: Record<string, string> = {
  too_many_rules: "规则条数超过上限（最多 64 条）",
  empty_name: "规则名不能为空",
  invalid_name: "规则名只能含字母、数字、下划线、短横线与点，长度 1..48",
  duplicate_name: "规则名重复",
  too_many_fields: "字段数超过上限（每条规则最多 64 个字段）",
  empty_fields: "至少要有一个字段",
  empty_field_name: "字段名不能为空",
  duplicate_field_name: "字段名重复",
  field_out_of_bounds: "字段偏移超出单帧允许的最大长度",
  bad_scale: "比例系数必须是有限数值",
  bad_header_hex: "帧头 HEX 不合法（偶数个十六进制字符）",
  bad_json: "规则内容不是合法的 JSON",
};

/** 校验失败机器码 → 中文；界面把 message 与这句一起显示，现场不必猜码。 */
export function ruleErrorText(reason: string | null | undefined): string {
  if (!reason) return "规则校验未通过";
  return RULE_ERROR_TEXT[reason] ?? `规则校验未通过（${reason}）`;
}

/** 试算结论一行：命中了就点名规则与字段数，没命中就说没命中并带排查方向。 */
export function previewSummary(preview: ParseRulePreview | null | undefined): string {
  if (!preview) return "未试算";
  // 后端给的 warnings 第一句已经把事情说完，别再叠一层前缀（界面会出现「未命中 没有…没有…」）。
  if (!preview.matched) return preview.warnings[0] ?? "没有任何启用规则命中这一帧";
  return `命中规则「${preview.rule ?? "—"}」，抽出 ${preview.fields.length} 个字段（帧长 ${preview.frame_len} 字节）`;
}

/** 字段值一行：带单位就带上，比例换算后的数值保留后端给的精度。 */
export function fieldValueText(field: ParsePreviewField): string {
  const value = field.value === null || field.value === undefined ? "—" : String(field.value);
  return field.unit ? `${value} ${field.unit}` : value;
}

/** 留档里「多少个字段」这类摘要，避免界面直接摊 JSON。 */
export function hitSummary(hit: ParseRuleHit): string {
  return `规则「${hit.rule}」抽出 ${hit.values.length} 个字段 · 帧长 ${hit.frame_len} 字节`;
}

/** 新建规则时的示例 JSON：新手上手就能改，而不是对着空文本框猜结构。 */
export const RULE_JSON_TEMPLATE = `{
  "description": "厂家私有报文：故障距离在第 5 字节起",
  "match": { "frame_type": 104, "packet_type": 3, "min_len": 8 },
  "fields": [
    { "name": "故障距离", "offset": 4, "kind": "u16", "scale": 0.1, "unit": "km" },
    { "name": "故障类型", "offset": 6, "kind": "u8" }
  ]
}`;

/** 试算面板默认填的示例帧，与模板配套（9 字节）。 */
export const PREVIEW_HEX_TEMPLATE = "68 12 A0 FF 00 4A 03 68 16";
