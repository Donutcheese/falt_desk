import { useCallback, useEffect, useMemo, useState } from "react";
import {
  FIELD_KINDS,
  PREVIEW_HEX_TEMPLATE,
  RULE_JSON_TEMPLATE,
  fieldValueText,
  hitSummary,
  kindText,
  matchText,
  previewSummary,
  ruleErrorText,
  ruleFieldSummary,
  type ParseRule,
  type ParseRuleHit,
  type ParseRuleHitList,
  type ParseRuleList,
  type ParseRulePreview,
  type ParseRuleUpsert,
} from "../../api/parseRules.ts";
import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";

type RuleDraft = {
  name: string;
  priority: string;
  enabled: boolean;
  description: string;
  spec: string;
};

const EMPTY_DRAFT: RuleDraft = {
  name: "",
  priority: "100",
  enabled: true,
  description: "",
  spec: RULE_JSON_TEMPLATE,
};

function draftOf(rule: ParseRule): RuleDraft {
  return {
    name: rule.name,
    priority: String(rule.priority ?? 100),
    enabled: rule.enabled !== false,
    description: rule.description ?? "",
    spec: JSON.stringify({ match: rule.match ?? {}, fields: rule.fields }, null, 2),
  };
}

/**
 * docx 段 79：自定义报文解析规则（兼容主流电力通讯规约，适配不同型号采集终端）。
 *
 * 左侧是规则台账，右侧是编辑器与试算。留档只记真实发生过的抽取：试算（不勾留档）不写库，
 * 这样「装置真的发过这种报文」这件事不会被误伤成「有人点过试算」。
 */
export function ParseRulesTab() {
  const { token, fetchJson, pushToast, can } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("parameters.read");
  const canWrite = can("parameters.write");
  const canPreview = can("waves.read");
  const canHits = can("realtime.read");

  const [rules, setRules] = useState<ParseRule[]>([]);
  const [caliber, setCaliber] = useState<string | null>(null);
  const [listState, setListState] = useState<"loading" | "real" | "empty" | "error" | "denied">("loading");
  const [listError, setListError] = useState<string | null>(null);

  const [draft, setDraft] = useState<RuleDraft>(EMPTY_DRAFT);
  const [saving, setSaving] = useState(false);
  const [specError, setSpecError] = useState<string | null>(null);

  const [hex, setHex] = useState(PREVIEW_HEX_TEMPLATE);
  const [frameType, setFrameType] = useState("104");
  const [packetType, setPacketType] = useState("3");
  const [preview, setPreview] = useState<ParseRulePreview | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);

  const [hits, setHits] = useState<ParseRuleHit[]>([]);
  const [hitsState, setHitsState] = useState<"loading" | "real" | "empty" | "error" | "denied">("loading");

  const loadRules = useCallback(async () => {
    if (!canRead) {
      setListState("denied");
      return;
    }
    setListState("loading");
    const result = await fetchJson<ParseRuleList>("/api/v2/parse-rules", authToken);
    if (!result.ok) {
      setListError(result.failure.message);
      setListState("error");
      return;
    }
    setRules(result.data.rules ?? []);
    setCaliber(result.data.caliber ?? null);
    setListError(null);
    setListState((result.data.rules ?? []).length === 0 ? "empty" : "real");
  }, [authToken, canRead, fetchJson]);

  const loadHits = useCallback(async () => {
    if (!canHits) {
      setHitsState("denied");
      return;
    }
    setHitsState("loading");
    const result = await fetchJson<ParseRuleHitList>("/api/v2/parse-rules/hits?limit=20", authToken);
    if (!result.ok) {
      setHitsState("error");
      return;
    }
    setHits(result.data.hits ?? []);
    setHitsState((result.data.hits ?? []).length === 0 ? "empty" : "real");
  }, [authToken, canHits, fetchJson]);

  useEffect(() => {
    void loadRules();
  }, [loadRules]);

  useEffect(() => {
    void loadHits();
  }, [loadHits]);

  const parsedSpec = useMemo(() => {
    try {
      const value = JSON.parse(draft.spec);
      if (typeof value !== "object" || value === null || Array.isArray(value)) {
        return { ok: false as const, message: "规则内容要写成一对花括号包住的字段清单：{ match, fields }" };
      }
      const fields = (value as { fields?: unknown }).fields;
      if (!Array.isArray(fields)) return { ok: false as const, message: "缺 fields：方括号里至少要写一条字段怎么取" };
      return { ok: true as const, value: value as Record<string, unknown>, fields };
    } catch {
      return { ok: false as const, message: "规则内容格式不对：多半是少了逗号、引号或括号，请对照下面的说明改。" };
    }
  }, [draft.spec]);

  async function save() {
    if (!canWrite) {
      pushToast("warning", "当前账号没有参数写入权限，不能改解析规则。");
      return;
    }
    const name = draft.name.trim();
    if (!name) {
      setSpecError("规则名不能为空。");
      return;
    }
    if (!parsedSpec.ok) {
      setSpecError(parsedSpec.message);
      return;
    }
    const priority = Number(draft.priority);
    if (!Number.isFinite(priority)) {
      setSpecError("优先级要是数字（越小越先匹配）。");
      return;
    }
    setSaving(true);
    setSpecError(null);
    const patch = {
      ...parsedSpec.value,
      name,
      enabled: draft.enabled,
      priority,
      ...(draft.description.trim() ? { description: draft.description.trim() } : {}),
    };
    const result = await fetchJson<ParseRuleUpsert>(`/api/v2/parse-rules/${encodeURIComponent(name)}`, authToken, {
      method: "PUT",
      body: JSON.stringify(patch),
    });
    setSaving(false);
    if (!result.ok) {
      const hint = result.failure.code ? `${ruleErrorText(result.failure.code)}：` : "";
      setSpecError(`${hint}${result.failure.message}`);
      return;
    }
    pushToast("success", result.data.created ? `已新建规则「${name}」。` : `已覆盖规则「${name}」。`);
    await Promise.all([loadRules(), loadHits()]);
  }

  async function remove(rule: ParseRule) {
    if (!canWrite) return;
    const result = await fetchJson<{ deleted: boolean }>(
      `/api/v2/parse-rules/${encodeURIComponent(rule.name)}`,
      authToken,
      { method: "DELETE" },
    );
    if (!result.ok) {
      pushToast("danger", result.failure.message);
      return;
    }
    pushToast("success", `已删除规则「${rule.name}」，已有抽取留档保留。`);
    if (draft.name === rule.name) setDraft(EMPTY_DRAFT);
    await loadRules();
  }

  async function runPreview(record: boolean) {
    if (!canPreview) {
      pushToast("warning", "当前账号没有波形读权限，不能试算报文。");
      return;
    }
    const body: Record<string, unknown> = { hex };
    const frame = Number(frameType);
    if (frameType.trim() && Number.isFinite(frame)) body.frame_type = frame;
    const packet = Number(packetType);
    if (packetType.trim() && Number.isFinite(packet)) body.packet_type = packet;
    if (record) body.record = true;
    setPreviewError(null);
    const result = await fetchJson<ParseRulePreview>("/api/v2/parse-rules/preview", authToken, {
      method: "POST",
      body: JSON.stringify(body),
    });
    if (!result.ok) {
      setPreview(null);
      setPreviewError(result.failure.message);
      return;
    }
    setPreview(result.data);
    if (result.data.record_skipped) pushToast("warning", result.data.record_skipped);
    else if (record) pushToast("success", `已留档 ${result.data.recorded ?? 0} 条抽取记录。`);
    if (record) await loadHits();
  }

  return (
    <div data-region="proto.rules">
      <section className="panel">
        <h2>自定义报文解析规则</h2>
        <details className="operator-help"><summary>操作说明</summary><p className="small-label">
          平台对自有规约怎么分帧、怎么取数是固定的；这里登记的是厂家私有报文该怎么抽字段——通信人员按厂家报文说明书配一次，之后同类报文就能自动解析。
          规则按优先级从小到大匹配，命中第一条就停；它只负责把字节抽成数值，不改动报文本身，字段取不到时跳过并写警告，不会用 0 冒充量测。
        </p></details>
        {/* 口径句与上面那句说明内容重叠，折进「查看口径」，避免同一段话在界面上出现两遍。 */}
        {caliber ? (
          <details>
            <summary>查看口径</summary>
            <div className="long-zh">{caliber}</div>
          </details>
        ) : null}
        {!canWrite ? <p className="small-label">当前账号只读：要有参数写入权限才能改规则。</p> : null}

        <PageState
          region="proto.rules.list"
          state={listState}
          title={listState === "error" ? (listError ?? undefined) : undefined}
          detail={
            listState === "empty"
              ? "还没有自定义规则：这时厂家私有报文只能按平台自有规约解析，或到「协议工作台」原样看报文十六进制。"
              : undefined
          }
          actions={
            listState === "error" ? (
              <button type="button" onClick={() => void loadRules()}>
                重试
              </button>
            ) : null
          }
        >
          <div className="table-scroll" style={{ maxHeight: 300 }}>
            <table>
              <thead>
                <tr>
                  <th>规则</th>
                  <th>匹配条件</th>
                  <th>字段</th>
                  <th>更新</th>
                  <th>操作</th>
                </tr>
              </thead>
              <tbody>
                {rules.map((rule) => (
                  <tr key={rule.name} data-rule={rule.name}>
                    <td>
                      <span className={`badge ${rule.enabled === false ? "" : "success"}`}>
                        {rule.enabled === false ? "停用" : "启用"}
                      </span>{" "}
                      {rule.name}
                      {rule.description ? <p className="small-label">{rule.description}</p> : null}
                    </td>
                    <td>{matchText(rule.match)}</td>
                    <td>{ruleFieldSummary(rule)}</td>
                    <td className="small-label">
                      {(rule.updated_at ?? "—").replace("T", " ").slice(0, 19)}
                      {rule.updated_by ? ` · ${rule.updated_by}` : ""}
                    </td>
                    <td>
                      <button type="button" onClick={() => setDraft(draftOf(rule))}>
                        编辑
                      </button>{" "}
                      <button type="button" disabled={!canWrite} onClick={() => void remove(rule)}>
                        删除
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </PageState>
      </section>

      <section className="panel" data-region="proto.rules.editor">
        <h2>规则编辑器</h2>
        <form
          className="filters"
          onSubmit={(event) => {
            event.preventDefault();
            void save();
          }}
        >
          <label>
            规则名
            <input value={draft.name} onChange={(event) => setDraft({ ...draft, name: event.target.value })} />
          </label>
          <label>
            优先级
            <input
              value={draft.priority}
              onChange={(event) => setDraft({ ...draft, priority: event.target.value })}
              inputMode="numeric"
            />
          </label>
          <label className="inline-check">
            <input
              type="checkbox"
              checked={draft.enabled}
              onChange={(event) => setDraft({ ...draft, enabled: event.target.checked })}
            />
            启用
          </label>
          <label>
            说明
            <input
              value={draft.description}
              onChange={(event) => setDraft({ ...draft, description: event.target.value })}
            />
          </label>
        </form>
        <p className="small-label">
          规则内容：match 写「什么样的报文算命中」（帧头 / 帧类型 / 报文类型 / 最小长度，都可以不写），fields 写「每个字段从第几个字节开始取、按什么编码解释」。
          编码可填：{FIELD_KINDS.map((item) => `${item.value}=${item.label}`).join("、")}；字节序默认大端（高位在前）。
        </p>
        <textarea
          className="mono"
          value={draft.spec}
          onChange={(event) => {
            setDraft({ ...draft, spec: event.target.value });
            setSpecError(null);
          }}
          style={{ width: "100%", minHeight: 180 }}
          aria-label="规则内容"
        />
        {!parsedSpec.ok ? <p className="badge warning">{parsedSpec.message}</p> : null}
        {specError ? <p className="badge danger">{specError}</p> : null}
        <div className="filters">
          <button type="button" className="primary" disabled={!canWrite || saving} onClick={() => void save()}>
            {saving ? "保存中…" : "保存规则"}
          </button>
          <button type="button" onClick={() => setDraft(EMPTY_DRAFT)}>
            清空
          </button>
        </div>
      </section>

      <section className="panel" data-region="proto.rules.preview">
        <h2>报文试算</h2>
        <form
          className="filters"
          onSubmit={(event) => {
            event.preventDefault();
            void runPreview(false);
          }}
        >
          <label>
            HEX 报文
            <input value={hex} onChange={(event) => setHex(event.target.value)} className="mono" />
          </label>
          <label>
            帧类型
            <input
              value={frameType}
              onChange={(event) => setFrameType(event.target.value)}
              style={{ width: 80 }}
              inputMode="numeric"
            />
          </label>
          <label>
            报文类型
            <input
              value={packetType}
              onChange={(event) => setPacketType(event.target.value)}
              style={{ width: 80 }}
              inputMode="numeric"
            />
          </label>
          <button type="submit" disabled={!canPreview}>
            试算
          </button>
          <button type="button" disabled={!canPreview || !canWrite} onClick={() => void runPreview(true)}>
            试算并留档
          </button>
        </form>
        {previewError ? <p className="badge danger">{previewError}</p> : null}
        {preview ? (
          <>
            <p data-region="proto.rules.preview.summary" data-matched={preview.matched ? "true" : "false"}>
              <span className={`badge ${preview.matched ? "success" : "warning"}`}>
                {preview.matched ? "已命中" : "未命中"}
              </span>{" "}
              {previewSummary(preview)}
            </p>
            {preview.fields.length > 0 ? (
              <div className="table-scroll" style={{ maxHeight: 240 }}>
                <table>
                  <thead>
                    <tr>
                      <th>字段</th>
                      <th>编码</th>
                      <th>偏移</th>
                      <th>原始 HEX</th>
                      <th>值</th>
                    </tr>
                  </thead>
                  <tbody>
                    {preview.fields.map((field, index) => (
                      <tr key={`${field.name ?? "field"}-${index}`}>
                        <td>{field.name ?? "—"}</td>
                        <td>{kindText(field.kind)}</td>
                        <td>{field.offset ?? "—"}</td>
                        <td className="mono">{field.raw_hex ?? "—"}</td>
                        <td>{fieldValueText(field)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : null}
            {/*
              未命中时摘要那行已经把 warnings[0] 说完（后端第一句就是口径），这里只列剩下的，
              免得同一句话在界面上出现两遍。
            */}
            {(preview.matched ? preview.warnings : preview.warnings.slice(1)).length > 0 ? (
              <ul data-region="proto.rules.preview.warnings">
                {(preview.matched ? preview.warnings : preview.warnings.slice(1)).map((warning) => (
                  <li key={warning}>{warning}</li>
                ))}
              </ul>
            ) : null}
            <p className="small-label mono">
              原始帧：{preview.raw_hex}（{preview.frame_len} 字节）· 台账 {preview.total} 条规则、启用{" "}
              {preview.enabled} 条{preview.record_skipped ? ` · 未留档：${preview.record_skipped}` : ""}
            </p>
          </>
        ) : (
          <p className="small-label">填一帧报文点「试算」：命中就按规则抽字段，没命中会说明该核对什么。</p>
        )}
      </section>

      <section className="panel" data-region="proto.rules.hits">
        <h2>抽取留档</h2>
        <details className="operator-help"><summary>操作说明</summary><p className="small-label">
          只记真实发生过的抽取（单纯点「试算」不留档），连同原始报文一起存下来，便于和装置报文逐字节核对；规则删掉也不影响已有留档。
        </p></details>
        <PageState
          region="proto.rules.hits.list"
          state={hitsState}
          detail={hitsState === "empty" ? "还没有抽取留档：点「试算并留档」跑一次就会出现。" : undefined}
          actions={
            hitsState === "error" ? (
              <button type="button" onClick={() => void loadHits()}>
                重试
              </button>
            ) : null
          }
        >
          <div className="table-scroll" style={{ maxHeight: 280 }}>
            <table>
              <thead>
                <tr>
                  <th>时间</th>
                  <th>规则</th>
                  <th>帧</th>
                  <th>原始帧 HEX</th>
                  <th>警告</th>
                </tr>
              </thead>
              <tbody>
                {hits.map((hit) => (
                  <tr key={hit.hit_id}>
                    <td className="small-label">{hit.observed_at.replace("T", " ").slice(0, 19)}</td>
                    <td>{hitSummary(hit)}</td>
                    <td className="small-label">
                      帧类型 {hit.frame_type ?? "—"} / 报文类型 {hit.packet_type ?? "—"}
                    </td>
                    <td className="mono small-label">{hit.raw_hex}</td>
                    <td className="small-label">{hit.warnings.length > 0 ? hit.warnings.join("；") : "—"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </PageState>
      </section>
    </div>
  );
}
