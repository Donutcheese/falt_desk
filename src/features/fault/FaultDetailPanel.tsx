import { formatConfidence, formatDistanceKm, formatTimestamp } from "../shared/format";
import { readableEnum, readableLineName } from "../shared/displayNames";
import type { FaultRecord } from "../shared/types";

type Props = {
  record: FaultRecord;
  result: Record<string, unknown> | null;
  span?: Record<string, unknown> | null;
  typeJudgement?: Record<string, unknown> | null;
};

const TYPE_SOURCE_LABELS: Record<string, string> = {
  rules: "规则判定",
  caller: "发起方指定",
};

/** 类型判定：来源 + 置信度 + 判定依据（docx 817 §4.3 段 65）。 */
function typeLines(judgement: Record<string, unknown>): { title: string; evidence: string[] } {
  const label = String(judgement.label ?? "");
  const source = TYPE_SOURCE_LABELS[String(judgement.source ?? "")] ?? String(judgement.source ?? "");
  const confidence = typeof judgement.confidence === "number" ? judgement.confidence : null;
  const details: string[] = [];
  if (source) details.push(source);
  if (confidence !== null && confidence > 0) details.push(`置信度 ${confidence.toFixed(2)}`);
  const evidence = Array.isArray(judgement.evidence)
    ? judgement.evidence.map((item) => String(item)).filter(Boolean)
    : [];
  const title = details.length > 0 ? `${label}（${details.join("，")}）` : label;
  return { title, evidence };
}

/** 故障区间：服务端按杆塔台账换算，label 形如「2#—3#」或「6#之后」。 */
function spanLines(span: Record<string, unknown>): { label: string; detail: string } {
  const label = String(span.label ?? "");
  const offset = typeof span.offset_km === "number" ? span.offset_km : null;
  const length = typeof span.span_km === "number" ? span.span_km : null;
  const from = String(span.from_name ?? span.from_tower ?? "");
  const parts: string[] = [];
  if (from) parts.push(`自 ${from} 起`);
  if (offset !== null) parts.push(`偏移 ${offset} km`);
  if (length !== null) parts.push(`区间长 ${length} km`);
  return { label, detail: parts.join("，") };
}

/** UI-07：故障详情字段与测距 result 分列展示。 */
export function FaultDetailPanel({ record, result, span, typeJudgement }: Props) {
  return (
    <div className="parameter-grid">
      <div>
        <span className="small-label">发生时间</span>
        <p className="mono">{formatTimestamp(record.occurred_at)}</p>
      </div>
      <div>
        <span className="small-label">线路</span>
        <p>{readableLineName(record.line)}</p>
      </div>
      <div>
        <span className="small-label">类型</span>
        <p>{readableEnum(record.fault_type, {}, "类型待确认")}</p>
      </div>
      <div>
        <span className="small-label">距 A 端（km）</span>
        <p className="mono">{formatDistanceKm(record.distance_a_km)}</p>
      </div>
      <div>
        <span className="small-label">置信度</span>
        <p className="mono">{formatConfidence(record.confidence)}</p>
      </div>
      <div>
        <span className="small-label">复核版本</span>
        <p className="mono">{record.review_revision}</p>
      </div>
      <div>
        <span className="small-label">故障区间</span>
        {span && span.label ? (
          <p>
            {spanLines(span).label}
            <span className="small-label long-zh">（{spanLines(span).detail}）</span>
          </p>
        ) : (
          <p className="small-label">未登记杆塔台账，暂不能换算区间。</p>
        )}
      </div>
      <div>
        <span className="small-label">类型判定</span>
        {typeJudgement && typeJudgement.label ? (
          <>
            <p>{typeLines(typeJudgement).title}</p>
            {typeLines(typeJudgement).evidence.length > 0 ? (
              <p className="small-label long-zh">{typeLines(typeJudgement).evidence.join("；")}</p>
            ) : null}
            <p className="small-label long-zh">依据现场规则自动判定。</p>
          </>
        ) : (
          <p className="small-label">还没有类型判定结果。</p>
        )}
      </div>
      <div>
        <span className="small-label">测距结果</span>
        {result ? (
          <details className="fault-raw-detail">
            <summary>查看原始数据（排查用）</summary>
            <pre className="mono" style={{ maxHeight: 160, overflow: "auto" }}>
              {JSON.stringify(result, null, 2)}
            </pre>
          </details>
        ) : (
          <p className="small-label">这次故障没有测距结果。</p>
        )}
      </div>
    </div>
  );
}

