import { useMemo, useRef, useState } from "react";
import type { ApiFailure } from "../../api/legacy-fetch.ts";
import {
  TOPOLOGY_IMPORT_CALIBER,
  TOPOLOGY_REPLACEMENTS_PATH,
  TOPOLOGY_VALIDATIONS_PATH,
  changeText,
  issueText,
  parseTopologyText,
  replacementSummary,
  statsText,
  topologyErrorText,
  validationSummary,
  type TopologyChangeSet,
  type TopologyDocumentBody,
  type TopologyIssue,
  type TopologyReplacementResponse,
  type TopologyStats,
  type TopologyValidationResponse,
} from "../../api/topologyImport.ts";
import { useAppSession } from "../../state/index.ts";

function failureReason(failure: ApiFailure): string | null {
  const reason = failure.details?.reason;
  return typeof reason === "string" ? reason : null;
}

function failureIssues(failure: ApiFailure): TopologyIssue[] {
  const details = failure.details;
  if (!details || typeof details !== "object") return [];
  const issues = (details as Record<string, unknown>).issues;
  if (!Array.isArray(issues)) return [];
  return issues.filter(
    (issue): issue is TopologyIssue =>
      Boolean(issue) &&
      typeof issue === "object" &&
      typeof (issue as TopologyIssue).code === "string" &&
      typeof (issue as TopologyIssue).message === "string",
  );
}

function failureStats(failure: ApiFailure): TopologyStats | null {
  const details = failure.details;
  if (!details || typeof details !== "object") return null;
  const stats = (details as Record<string, unknown>).stats;
  if (!stats || typeof stats !== "object") return null;
  return stats as TopologyStats;
}

/**
 * 轮 56：拓扑整版校验 + 替换导入（补 capability.topo.import 缺口）。
 *
 * 页面上的编辑表单仍然是手工逐条改；这里吃站端导出的拓扑 JSON，先让服务端校验，
 * 再给差异预览，确认后才整版替换。dry_run 不落库，导入成功才写版本与审计。
 */
export function TopologyImportPanel({
  currentVersion,
  onImported,
}: {
  currentVersion: number;
  onImported: () => void;
}) {
  const { token, health, can, fetchJson, pushToast } = useAppSession();
  const authToken = token ?? "";
  const fileRef = useRef<HTMLInputElement>(null);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState<"" | "validate" | "preview" | "import">("");
  const [error, setError] = useState("");
  const [issues, setIssues] = useState<TopologyIssue[]>([]);
  const [stats, setStats] = useState<TopologyStats | null>(null);
  const [changes, setChanges] = useState<TopologyChangeSet | null>(null);
  const [result, setResult] = useState<string>("");

  const writable = can("topology.write");
  const readyHint = useMemo(() => `平台当前版本：${currentVersion}`, [currentVersion]);

  function resetOutput() {
    setError("");
    setIssues([]);
    setStats(null);
    setChanges(null);
    setResult("");
  }

  function pickFile(file: File | null) {
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      setText(typeof reader.result === "string" ? reader.result : "");
      resetOutput();
    };
    reader.onerror = () => {
      setError("读取文件失败：请确认选的是站端导出的拓扑文件（纯文本格式）。");
    };
    reader.readAsText(file);
  }

  function takeDocument(): TopologyDocumentBody | null {
    const parsed = parseTopologyText(text);
    if (!parsed.ok) {
      setError(parsed.text);
      return null;
    }
    return parsed.body;
  }

  async function runValidate() {
    const body = takeDocument();
    if (!body) return;
    resetOutput();
    setBusy("validate");
    const response = await fetchJson<TopologyValidationResponse>(TOPOLOGY_VALIDATIONS_PATH, authToken, {
      method: "POST",
      body: JSON.stringify({ body }),
    });
    setBusy("");
    if (!response.ok) {
      const reason = failureReason(response.failure);
      setError(topologyErrorText(reason ?? undefined, response.failure.message));
      pushToast("danger", topologyErrorText(reason ?? undefined, response.failure.message));
      return;
    }
    setIssues(response.data.issues);
    setStats(response.data.stats);
    setResult(validationSummary(response.data));
  }

  async function runReplacement(dryRun: boolean) {
    const body = takeDocument();
    if (!body) return;
    resetOutput();
    setBusy(dryRun ? "preview" : "import");
    const response = await fetchJson<TopologyReplacementResponse>(TOPOLOGY_REPLACEMENTS_PATH, authToken, {
      method: "POST",
      body: JSON.stringify({ body, expected_version: currentVersion, dry_run: dryRun }),
    });
    setBusy("");
    if (!response.ok) {
      const reason = failureReason(response.failure);
      const message = topologyErrorText(reason ?? undefined, response.failure.message);
      if (reason === "topology_invalid") {
        setIssues(failureIssues(response.failure));
        setStats(failureStats(response.failure));
        setError(`${message}；平台说明：${response.failure.message}`);
      } else {
        setError(`${message}；平台说明：${response.failure.message}`);
      }
      pushToast("danger", message);
      return;
    }
    setIssues(response.data.issues);
    setStats(response.data.stats);
    setChanges(response.data.changes);
    setResult(replacementSummary(response.data));
    if (response.data.imported) {
      pushToast("success", `已导入拓扑：版本 ${response.data.version ?? "—"}`);
      onImported();
    }
  }

  return (
    <section className="panel" data-region="topo.import">
      <div className="panel-heading">
        <h4>拓扑导入（整版校验 + 替换）</h4>
        <span className="badge info">{readyHint}</span>
      </div>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label long-zh">
        站端拓扑有整版更新时用这里：选择站端导出的拓扑文件，先点「先校验」让平台检查结构和引用，再点「预览差异」看这次改动，最后点「导入并替换」。导入会写成一个新版本并记审计；只预览不导入则只算差异，台账不动。
      </p></details>
      <div className="filters">
        <input
          ref={fileRef}
          type="file"
          accept=".json,application/json"
          data-region="topo.import.pick"
          onChange={(e) => pickFile(e.target.files?.[0] ?? null)}
        />
        <button type="button" onClick={() => void runValidate()} disabled={busy !== "" || !health.online || !can("topology.read")}>
          先校验
        </button>
        <button type="button" onClick={() => void runReplacement(true)} disabled={busy !== "" || !health.online || !writable}>
          预览差异
        </button>
        <button type="button" className="primary" onClick={() => void runReplacement(false)} disabled={busy !== "" || !health.online || !writable}>
          导入并替换
        </button>
      </div>
      <textarea
        data-region="topo.import.text"
        value={text}
        rows={10}
        spellCheck={false}
        placeholder={'{"nodes":[{"id":"A","name":"甲站"}],"edges":[{"from":"A","to":"B","length_km":12.5}]}'}
        onChange={(e) => {
          setText(e.target.value);
          resetOutput();
        }}
      />
      {!writable ? <p className="small-label long-zh">当前账号没有拓扑写入权限（topology.write），只能校验。</p> : null}
      {result ? (
        <p className="badge success long-zh" data-region="topo.import.result">
          {result}
        </p>
      ) : null}
      {stats ? (
        <p className="small-label long-zh" data-region="topo.import.stats">
          {statsText(stats)}
        </p>
      ) : null}
      {issues.length > 0 ? (
        <ul className="list" data-region="topo.import.issues">
          {issues.map((issue, index) => (
            <li key={`${issue.code}-${index}`} data-severity={issue.severity}>
              {issueText(issue)}
            </li>
          ))}
        </ul>
      ) : null}
      {changes ? (
        <p className="small-label long-zh" data-region="topo.import.changes">
          {changeText(changes)}
        </p>
      ) : null}
      {error ? (
        <p className="badge danger long-zh" data-region="topo.import.error">
          {error}
        </p>
      ) : null}
      <details className="caliber" data-region="topo.import.caliber">
        <summary>查看口径</summary>
        <p className="small-label long-zh">{TOPOLOGY_IMPORT_CALIBER}</p>
      </details>
    </section>
  );
}
