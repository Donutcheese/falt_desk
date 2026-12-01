import { useEffect, useState } from "react";
import { Database, CheckCircle2, ArrowRightLeft, RefreshCw } from "lucide-react";
import { useLinkerSession } from "../../state/session.tsx";
import { activateRuntimeDatabase, readRuntimeDatabase, messageOf, type RegionItem } from "../../api/regionalDatabases.ts";
import { switchDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";

export function RuntimeDatabasePanel({ regions, onChanged, onReload }: { regions: RegionItem[]; onChanged: (id: string) => void; onReload: () => Promise<void> }) {
  const { apiBaseUrl, token } = useLinkerSession();
  const [active, setActive] = useState<string | null>(null);
  const [generation, setGeneration] = useState(0);
  const [target, setTarget] = useState("");
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [message, setMessage] = useState("");
  async function refresh() {
    try {
      const [result] = await Promise.all([readRuntimeDatabase(apiBaseUrl),onReload()]);
      if (result.status !== 200) { setLoaded(false); setMessage(messageOf(result.body,"状态读取失败")); return; }
      const body = result.body as { database_id: string | null; generation: number };
      setActive(body.database_id); setGeneration(body.generation); setLoaded(true);
      if (body.database_id && !viewDatabaseId()) { switchDatabase(body.database_id); onChanged(body.database_id); }
    } catch { setLoaded(false); setMessage("无法连接后台"); }
  }
  useEffect(() => { void refresh(); }, [apiBaseUrl, token]);
  async function activate() {
    if (!target || !loaded || busy) return;
    setBusy(true); setMessage("正在验证目标库并切换…");
    try {
      const result = await activateRuntimeDatabase(apiBaseUrl,target,generation);
      if (result.status !== 200) { setMessage(messageOf(result.body,"切换失败")); await refresh(); return; }
      // 以第二次后台读回确认实际运行库，再改变前端数据上下文。
      const read = await readRuntimeDatabase(apiBaseUrl);
      const body = read.body as { database_id?: string; generation?: number };
      if (read.status !== 200 || body.database_id !== target) { setLoaded(false); setMessage("切换结果待确认，请刷新"); return; }
      setActive(target); setGeneration(body.generation ?? generation); switchDatabase(target); onChanged(target);
      setMessage("切换完成 · 采集通道在线");
    } catch { setMessage("结果待确认，请刷新运行状态"); setLoaded(false); }
    finally { setBusy(false); }
  }
  const running = regions.find(item => item.database_id === active);
  const labels: Record<string,string> = {ready:"就绪",disabled:"已停用",failed:"异常",creating:"建库中",initializing:"初始化中",dropping:"删除中"};
  return <section className="runtime-databases" aria-label="数据库热切换">
    <div className="runtime-db-heading">
      <div>
        <span className="eyebrow">当前运行采集库 · 实例总览（{regions.length} 个地区库）</span>
        <h2><Database size={18}/>{loaded ? running?.name ?? "按设备分配" : "待连接"}</h2>
        <code>{running?.database_name ?? "—"}</code>
      </div>
      <span className={`status-chip signal-${loaded && running ? running.state === "ready" ? "normal" : "error" : "unknown"}`}>{busy ? "正在切换" : loaded && running ? running.state === "ready" ? "运行中" : "运行库不可用" : "待确认"}</span>
    </div>
    <div className="database-card-grid">{regions.map(item => <button type="button" className={`database-choice ${active === item.database_id ? "is-running" : ""} ${target === item.database_id ? "selected" : ""}`} key={item.database_id} aria-pressed={target === item.database_id} disabled={busy || item.state !== "ready"} onClick={() => setTarget(item.database_id)}>
      <span className="database-choice-title"><Database size={16}/><strong>{item.name}</strong>{active === item.database_id && <CheckCircle2 size={16} color="#0891B2"/>}</span>
      <code>{item.database_name}</code>
      <span className="database-choice-foot">
        <span className={`status-chip signal-${item.state === "ready" ? "normal" : item.state === "failed" ? "error" : "unknown"}`}>{active === item.database_id ? item.state === "ready" ? "当前运行" : "当前库不可用" : labels[item.state] ?? item.state}</span>
        <small>v{item.config_revision}</small>
      </span>
    </button>)}</div>
    <div className="field-actions"><button className="primary" disabled={!loaded || !target || target === active || busy} onClick={() => void activate()}><ArrowRightLeft size={16}/>{busy ? "正在切换…" : "切换到所选数据库"}</button><button disabled={busy} onClick={() => void refresh()}><RefreshCw size={15}/>刷新状态</button><span role="status">{message}</span></div>
  </section>;
}
