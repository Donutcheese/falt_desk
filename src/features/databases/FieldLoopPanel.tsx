import { useEffect, useState } from "react";
import { useLinkerSession } from "../../state/session.tsx";
import { inspectFieldLink, isCurrentField, readFieldLink, readFieldPolicy, saveFieldPolicy, startFieldLink, stopFieldLink } from "../../api/fieldLink.ts";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { desktopBridgeAvailable } from "../../api/desktop.ts";
import "./field-loop.css";

const KIND_OPTIONS = [
  ["traveling_wave_current", "行波电流"],
  ["hazard_current", "隐患电流"],
  ["power_frequency_current", "工频电流"],
] as const;

type Line = { line_id: string; line_name: string; line_length_km: number; wave_speed_km_per_ms: number; window_ms: number };
type Link = { phase: string; owns_process: boolean; server_addr: string; server_port: number; directory: string; managed?: {
  dir: string; config: { path: string; server_addr: string; server_port: number };
  service: { state: string; state_label: string; pid: number | null };
  log: { status_label: string; status: string };
  proxy_listeners: { name: string; address: string; remote_port: number; listening: boolean | null }[];
  generated_at: string;
} };

function messageOf(body: unknown, fallback: string) {
  if (body && typeof body === "object" && "message" in body) {
    const message = (body as { message?: string }).message;
    if (message) return message;
  }
  return fallback;
}

export function FieldLoopPanel() {
  const { apiBaseUrl, token } = useLinkerSession();
  const [notice, setNotice] = useState("正在同步运行参数…");
  const [ecsHost, setEcsHost] = useState("");
  const [ecsPort, setEcsPort] = useState("");
  const [directory, setDirectory] = useState("");
  const [enabled, setEnabled] = useState(false);
  const [destination, setDestination] = useState("");
  const [kinds, setKinds] = useState<string[]>([]);
  const [lineId, setLineId] = useState("");
  const [lineName, setLineName] = useState("");
  const [lengthKm, setLengthKm] = useState("");
  const [speed, setSpeed] = useState("");
  const [windowMs, setWindowMs] = useState("5000");
  const [link, setLink] = useState<Link | null>(null);
  const [linkError, setLinkError] = useState("");
  const [lines, setLines] = useState<Line[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [reload, setReload] = useState(0);
  const [savedExport, setSavedExport] = useState<{ enabled: boolean; kinds: string[] } | null>(null);
  const managedBusy = !!link?.managed && !["stopped", "not_installed"].includes(link.managed.service.state);
  const linkLocked = !link || !!linkError || managedBusy || link.owns_process;
  const managedRunning = link?.managed?.service.state === "running";
  const configLocked = !loaded || !editing || saving;

  function applyLine(line?: Line) {
    setLineId(line?.line_id ?? ""); setLineName(line?.line_name ?? "");
    setLengthKm(line ? String(line.line_length_km) : "");
    setSpeed(line ? String(line.wave_speed_km_per_ms) : "");
    setWindowMs(line ? String(line.window_ms) : "5000");
  }

  useEffect(() => {
    let disposed = false;
    let pending = false;
    async function refreshLink() {
      if (pending) return;
      pending = true;
      try {
        const result = await readFieldLink(apiBaseUrl);
        if (disposed) return;
        if (result.status !== 200) { setLinkError(messageOf(result.body, "无法读取通道状态，暂时锁定连接设置")); return; }
        const body = result.body as Link;
        if (!body.managed?.service || !body.managed.config) { setLinkError("后台尚未提供完整运行状态，暂时锁定连接设置"); return; }
        setLink(body); setLinkError("");
        const system = !["stopped", "not_installed"].includes(body.managed.service.state);
        if (system || body.owns_process) {
          setEcsHost(system ? body.managed.config.server_addr ?? "" : body.server_addr);
          setEcsPort(String(system ? body.managed.config.server_port ?? "" : body.server_port));
          setDirectory(system ? body.managed.dir : body.directory);
        } else {
          setEcsHost(value => value || body.managed?.config.server_addr || "");
          setEcsPort(value => value || String(body.managed?.config.server_port || ""));
          setDirectory(value => value || body.managed?.dir || "");
        }
      } catch { if (!disposed) setLinkError("通道状态读取失败，保留上次参数并锁定连接设置"); }
      finally { pending = false; }
    }
    void refreshLink();
    const timer = window.setInterval(() => void refreshLink(), 15000);
    return () => { disposed = true; window.clearInterval(timer); };
  }, [apiBaseUrl, token, reload]);

  useEffect(() => {
    let disposed = false;
    async function load() {
      setLoaded(false); setEditing(false); setSavedExport(null); setLines([]);
      setEnabled(false); setKinds([]); setDestination("");
      setLineId(""); setLineName(""); setLengthKm(""); setSpeed(""); setWindowMs("5000");
      if (!viewDatabaseId()) return;
      try {
        const result = await readFieldPolicy(apiBaseUrl);
        if (disposed || !isCurrentField(result)) return;
        if (result.status !== 200) { setNotice(messageOf(result.body, "读取保存策略失败，请勿覆盖保存")); return; }
        const body = result.body as { enabled?: boolean; destination?: string; kinds?: string[]; lines?: Line[]; lines_total?: number };
        setEnabled(body.enabled === true); setDestination(body.destination ?? "");
        setKinds(Array.isArray(body.kinds) ? body.kinds : []);
        setSavedExport({ enabled: body.enabled === true, kinds: body.kinds ?? [] });
        const records = Array.isArray(body.lines) ? body.lines : [];
        setLines(records); applyLine(records.length === 1 ? records[0] : undefined);
        setLoaded(true);
        setNotice((body.lines_total ?? 0) > records.length ? "仅显示前 1000 条线路" : "配置已同步");
      } catch { if (!disposed) setNotice("读取保存策略失败，请检查后台连接后重新进入页面。"); }
    }
    void load();
    const unsubscribe = subscribeDatabase(() => void load());
    return () => { disposed = true; unsubscribe(); };
  }, [apiBaseUrl, token, reload]);

  async function chooseDirectory(save: boolean) {
    const region = viewDatabaseId();
    try {
      const bridge = (globalThis as unknown as { __TAURI__: { core: { invoke: (name: string) => Promise<string | null> } } }).__TAURI__;
      const path = await bridge.core.invoke("desktop_select_folder");
      if (save && region !== viewDatabaseId()) return;
      if (path) (save ? setDestination : setDirectory)(path);
    } catch {
      setNotice("无法打开目录选择器，请在输入框手动填写后台电脑的完整目录。");
    }
  }

  async function onSave() {
    if (configLocked) return;
    if (!viewDatabaseId()) {
      setNotice("先选择地区。策略写进该地区库，不写进管理库。");
      return;
    }
    setSaving(true);
    try {
    const result = await saveFieldPolicy(apiBaseUrl, {
      enabled,
      destination,
      kinds,
      line_id: lineId,
      line_name: lineName,
      line_length_km: Number(lengthKm),
      wave_speed_km_per_ms: Number(speed),
      window_ms: Number(windowMs),
    });
    if (!isCurrentField(result)) return;
    setNotice(result.status === 200 ? "已从当前地区读回自动保存和线路计算参数" : messageOf(result.body, "保存失败"));
    if (result.status === 200) {
      setReload(value => value + 1);
    }
    } catch { setNotice("保存失败，请检查连接。未确认保存成功。"); }
    finally { setSaving(false); }
  }

  async function onInspect() {
    const result = await inspectFieldLink(apiBaseUrl, directory, ecsHost, Number(ecsPort));
    setNotice(result.status === 200 ? "程序和配置核对通过。ECS 地址与端口与配置文件一致。" : messageOf(result.body, "核对失败"));
  }

  async function onStart() {
    if (linkLocked) return;
    const result = await startFieldLink(apiBaseUrl, directory, ecsHost, Number(ecsPort));
    setNotice(result.status === 200 ? "frpc 已由本后台进程启动。设备数据仍进入采集进程的本地监听，这里不另开端口。" : messageOf(result.body, "启动失败"));
    setReload(value => value + 1);
  }

  async function onStop() {
    if (!link?.owns_process || managedBusy) return;
    const result = await stopFieldLink(apiBaseUrl);
    setNotice(result.status === 200 ? "已停止本进程启动的 frpc" : messageOf(result.body, "停止失败"));
    setReload(value => value + 1);
  }

  async function onStatus() {
    if (editing) { setNotice("正在编辑，请先保存或取消修改，再刷新全部参数。"); return; }
    setReload(value => value + 1);
  }

  return (
    <div className="field-loop" data-region="databases.field">
      <p className="field-notice" role="status">{notice}</p>
      <section className="field-section">
      <h3>采集通道 / FRP 连接</h3>
      <div className={`status-chip signal-${linkError ? "warning" : managedRunning ? "normal" : link?.owns_process ? "warning" : "unknown"}`}>{linkError || (managedRunning ? "已启动 · 系统服务托管 · 连接参数只读" : link?.owns_process ? `本进程已启动 · ${link.phase}` : link ? "系统隧道未运行" : "正在读取真实通道状态…")}</div>
      {link?.managed && <p>服务：{link.managed.service.state_label} · PID：{link.managed.service.pid ?? "—"} · 最近日志：{link.managed.log.status_label} · 检查时间：{new Date(link.managed.generated_at).toLocaleTimeString("zh-CN", { hour12: false })}</p>}
      <div className="field-grid">
      <label>ECS 地址 <input readOnly={linkLocked} placeholder="从运行配置读取" value={ecsHost} onChange={(event) => setEcsHost(event.target.value)} /></label>
      <label>FRP 控制端口 <input readOnly={linkLocked} value={ecsPort} onChange={(event) => setEcsPort(event.target.value)} /></label>
      <label className="field-wide">后台电脑上的 FRP 文件夹 <span className="field-path"><input readOnly={linkLocked} placeholder="未运行时选择目录" value={directory} onChange={(event) => setDirectory(event.target.value)} />{desktopBridgeAvailable() && <button disabled={linkLocked} type="button" onClick={() => void chooseDirectory(false)}>选择文件夹…</button>}</span></label>
      </div>
      {managedBusy && <div className="field-actions"><span>配置文件</span><code>{link?.managed?.config.path}</code><span className="status-chip signal-normal">服务托管 · 只读</span></div>}
      {link?.managed && <div className="table-scroll"><table aria-label="当前代理与本机监听"><thead><tr><th>代理名称</th><th>ECS 转发端口</th><th>本机接收地址</th><th>本机监听</th></tr></thead><tbody>{link.managed.proxy_listeners?.map(item => <tr key={item.name}><td>{item.name}</td><td>{item.remote_port}</td><td>{item.address}</td><td><span className={`status-chip signal-${item.listening === true ? "normal" : item.listening === false ? "warning" : "unknown"}`}>{item.listening === true ? "正在监听" : item.listening === false ? "未监听" : "未探测"}</span></td></tr>)}</tbody></table></div>}
      <details className="operator-help"><summary>操作说明</summary><p className="field-help">以上端口来自后台配置与本机探测。FRP 控制端口与 ECS 转发端口用途不同；设备最外层入口由 ECS 分流配置决定，此处不猜测入口端口。</p></details>
      <div className="field-actions">
      <button disabled={linkLocked} type="button" onClick={() => void onInspect()}>核对程序和配置</button>
      <button disabled={linkLocked} type="button" onClick={() => void onStart()}>连接</button>
      <button disabled={editing || saving} type="button" onClick={() => void onStatus()}>刷新运行参数</button>
      <button disabled={!link?.owns_process || managedBusy} type="button" onClick={() => void onStop()}>停止本进程的 frpc</button>
      </div></section>
      <section className="field-section"><h3>自动保存录波文件</h3>
      <div className="field-actions"><span className={`status-chip signal-${!loaded ? "unknown" : savedExport?.enabled && savedExport.kinds.length ? "normal" : savedExport?.enabled ? "warning" : "unknown"}`}>{!loaded ? "未读取 · 请登录并选择地区" : savedExport?.enabled && savedExport.kinds.length ? "已启用 · 完整录波到达后自动保存" : savedExport?.enabled ? "已打开开关 · 未选类型，不导出" : "自动保存已关闭"}</span>{!editing && <button type="button" disabled={!loaded} onClick={() => setEditing(true)}>编辑保存与测距配置</button>}{editing && <span>正在编辑，尚未保存</span>}</div>
      <label className="field-check"><input disabled={configLocked} type="checkbox" checked={enabled} onChange={(event) => setEnabled(event.target.checked)} /> 自动保存 COMTRADE</label>
      <label className="field-directory">后台保存目录 <span className="field-path"><input readOnly={configLocked} value={destination} onChange={(event) => setDestination(event.target.value)} />{desktopBridgeAvailable() && <button disabled={configLocked} type="button" onClick={() => void chooseDirectory(true)}>选择文件夹…</button>}</span></label>
      <div className="field-kinds" role="group" aria-label="自动保存的电流类型">
      {KIND_OPTIONS.map(([id, label]) => (
        <label className="field-check" key={id}>
          <input
            disabled={configLocked}
            type="checkbox"
            checked={kinds.includes(id)}
            onChange={(event) => setKinds((current) => event.target.checked ? [...current, id] : current.filter((item) => item !== id))}
          />
          {label}
        </label>
      ))}
      </div><p>三项都未勾选时不导出。关闭自动保存后，组包和计算仍会进行。文件写在后台电脑上。</p></section>
      <section className="field-section"><h3>线路与双端测距</h3><span className={`status-chip signal-${loaded && lines.some(line => line.line_id === lineId) ? "normal" : "unknown"}`}>{loaded && lines.some(line => line.line_id === lineId) ? "已配置 · 同线路完整 A/B 端行波到达后自动计算" : "请选择已配置线路，或编辑后新增线路参数"}</span><details className="operator-help"><summary>操作说明</summary><p>在当前地区的装置通信参数中配置相同线路标识，以及 A / B 端点。设备入库按绑定地区，不随浏览页面变化。</p></details>
      <label>查看线路 <select disabled={!loaded || saving} value={lines.some(line => line.line_id === lineId) ? lineId : ""} onChange={event => applyLine(lines.find(line => line.line_id === event.target.value))}><option value="">{editing ? "新增线路 / 未选择" : "请选择线路"}</option>{lines.map(line => <option key={line.line_id} value={line.line_id}>{line.line_name || line.line_id}（{line.line_id}）</option>)}</select></label><div className="field-grid">
      <label>线路标识 <input readOnly={configLocked} value={lineId} onChange={(event) => setLineId(event.target.value)} /></label>
      <label>线路名称 <input readOnly={configLocked} value={lineName} onChange={(event) => setLineName(event.target.value)} /></label>
      <label>线路长度 km <input readOnly={configLocked} value={lengthKm} onChange={(event) => setLengthKm(event.target.value)} /></label>
      <label>波速 km/ms <input readOnly={configLocked} value={speed} onChange={(event) => setSpeed(event.target.value)} /></label>
      <label>组包时间窗 ms <input readOnly={configLocked} value={windowMs} onChange={(event) => setWindowMs(event.target.value)} /></label>
      </div></section><div className="field-actions">
      {editing && <><button disabled={saving} type="button" onClick={() => void onSave()}>{saving ? "正在保存…" : "保存到当前地区并读回"}</button><button disabled={saving} type="button" onClick={() => setReload(value => value + 1)}>取消修改并读回</button></>}
      </div>
    </div>
  );
}
