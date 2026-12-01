import { useCallback, useEffect, useState } from "react";
import { SchemaPage } from "../schema/SchemaPage.tsx";
import { useLinkerSession } from "../../state/session.tsx";
import {
  copyParameters,
  createRegion,
  initializeRegion,
  isCurrent,
  listRegions,
  messageOf,
  patchRegion,
  readParameter,
  readRegion,
  regionFailure,
  regionState,
  saveParameter,
  waitRegion,
  unregisterRegion,
  type RegionItem,
} from "../../api/regionalDatabases.ts";
import { switchDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { PROVINCES } from "../shared/province.ts";
import { FieldLoopPanel } from "./FieldLoopPanel.tsx";
import { RuntimeDatabasePanel } from "./RuntimeDatabasePanel.tsx";
import "./database-center.css";

type Section = "overview" | "regions" | "wizard" | "config" | "catalog" | "field";

function itemsOf(body: unknown): RegionItem[] {
  if (!body || typeof body !== "object" || !("items" in body)) return [];
  const items = (body as { items: unknown }).items;
  return Array.isArray(items) ? items as RegionItem[] : [];
}

export function DatabaseCenter() {
  const { apiBaseUrl, token } = useLinkerSession();
  const [section, setSection] = useState<Section>("overview");
  const [regions, setRegions] = useState<RegionItem[]>([]);
  const [notice, setNotice] = useState("尚未从后台读回地区列表");
  const [currentId, setCurrentId] = useState<string | null>(viewDatabaseId());
  const [provinceCode, setProvinceCode] = useState("");
  const [code, setCode] = useState("");
  const [name, setName] = useState("");
  const [purpose, setPurpose] = useState("acceptance");
  const [copyScope, setCopyScope] = useState(false);
  const [copySource, setCopySource] = useState("");
  const [copyTables, setCopyTables] = useState<string[]>([]);
  const [paramKey, setParamKey] = useState("");
  const [paramNote, setParamNote] = useState("");
  const [rename, setRename] = useState("");

  const reload = useCallback(async (keepNotice = false) => {
    const result = await listRegions(apiBaseUrl);
    if (!isCurrent(result)) return;
    if (result.status !== 200) {
      setNotice(messageOf(result.body, "地区列表读取失败"));
      return;
    }
    setRegions(itemsOf(result.body));
    if (!keepNotice) setNotice("列表来自后台读回");
  }, [apiBaseUrl]);

  useEffect(() => {
    void reload();
  }, [reload, currentId, token]);

  const current = regions.find((item) => item.database_id === currentId) ?? null;

  async function onCreate() {
    if (copyScope && (!copySource || copyTables.length === 0)) {
      setNotice("要复制参数时，必须选择来源地区和参数表。不选则只建空白库");
      return;
    }
    const result = await createRegion(apiBaseUrl, code.trim(), name.trim(), purpose, `wizard-${code.trim()}-${Date.now()}`);
    if (!isCurrent(result)) return;
    if (result.status !== 200 && result.status !== 201 && result.status !== 202) {
      setNotice(messageOf(result.body, "建库失败"));
      return;
    }
    const created = result.body as { database?: { database_id?: string } };
    const createdId = created.database?.database_id;
    if (!createdId) {
      setNotice("后台没有返回地区标识，不能把前端状态当成成功");
      return;
    }
    const read = await waitRegion(apiBaseUrl, createdId);
    if (!isCurrent(read) || (read.status !== 200 && read.status !== 202)) {
      setNotice(messageOf(read.body, "创建响应已收到，但读回失败"));
      return;
    }
    const state = regionState(read.body);
    if (state === "failed" || state === "disabled") {
      setNotice(regionFailure(read.body) || "建库失败，登记还在，可以重新初始化");
      await reload(true);
      return;
    }
    if (state !== "ready") {
      setNotice("建库任务还没有结束，页面不会把未就绪的库当成成功");
      await reload(true);
      return;
    }
    if (copyScope) {
      const copied = await copyParameters(apiBaseUrl, createdId, copySource, copyTables);
      if (!isCurrent(copied) || (copied.status !== 200 && copied.status !== 202)) {
        setNotice(messageOf(copied.body, "空白库已建立，参数复制未执行"));
        await reload(true);
        return;
      }
    }
    setNotice(`已从后台读回：${state}`);
    await reload(true);
  }

  async function onRecover(item: RegionItem) {
    const result = await initializeRegion(apiBaseUrl, item.database_id, item.config_revision);
    if (!isCurrent(result)) return;
    setNotice(result.status === 200 || result.status === 202 ? "已重新提交初始化，请看列表中的状态和失败原因" : messageOf(result.body, "恢复失败"));
    await reload();
  }

  async function onRename() {
    if (!current) return;
    const result = await patchRegion(apiBaseUrl, current.database_id, current.config_revision, rename);
    if (!isCurrent(result)) return;
    setNotice(result.status === 200 ? "名称已保存，并重新读回" : messageOf(result.body, "保存失败"));
    await reload();
  }

  async function onSaveParameter() {
    if (!currentId) {
      setNotice("先选择地区。未选择时不会把参数写到别的库");
      return;
    }
    if (!paramKey.trim()) {
      setNotice("装置标识是必填项");
      return;
    }
    const existing = await readParameter(apiBaseUrl, paramKey.trim());
    if (!isCurrent(existing)) return;
    const payload = existing.body as { records?: Record<string, unknown>[]; version?: number };
    const prior = payload.records?.[0] ?? null;
    const expectedVersion = prior ? Number(payload.version ?? 0) : 0;
    const record: Record<string, unknown> = { ...(prior ?? {}), device_id: paramKey.trim() };
    if (paramNote.trim()) record.note = paramNote.trim();
    const result = await saveParameter(apiBaseUrl, paramKey.trim(), record, expectedVersion);
    if (!isCurrent(result)) return;
    if (result.status === 409) {
      setNotice(messageOf(result.body, "参数版本已变化，未覆盖原记录"));
      return;
    }
    if (result.status !== 200) {
      setNotice(messageOf(result.body, "参数保存失败"));
      return;
    }
    const read = await readParameter(apiBaseUrl, paramKey.trim());
    if (!isCurrent(read) || read.status !== 200) {
      setNotice(messageOf(read.body, "写入后读回失败"));
      return;
    }
    const confirmed = (read.body as { records?: Record<string, unknown>[] }).records?.[0];
    if (!confirmed || confirmed.device_id !== paramKey.trim()) {
      setNotice("读回的记录与提交的装置标识不一致");
      return;
    }
    const preserved = prior ? Object.entries(prior).every(([key, value]) => key === "note" || confirmed[key] === value || record[key] === value) : true;
    setNotice(preserved ? `已读回装置 ${String(confirmed.device_id)}，原有字段仍在` : "读回记录丢了原有字段，请不要继续保存");
    await reload(true);
  }

  async function onUnregister(item: RegionItem) {
    const result = await unregisterRegion(apiBaseUrl, item.database_id);
    if (!isCurrent(result)) return;
    setNotice(result.status === 200 ? "已移除注册。物理库按接口返回保留，这不是删库" : messageOf(result.body, "移除注册失败"));
    if (currentId === item.database_id) {
      switchDatabase(null);
      setCurrentId(null);
    }
    await reload();
  }

  return (
    <section className="panel db-center-compact" data-region="databases.center">
      <div className="page-tabs" data-region="databases.tabs">
        {([
          ["overview", "总览"],
          ["regions", "地区管理"],
          ["wizard", "建库向导"],
          ["config", "当前地区配置"],
          ["catalog", "参数 / 实时 / 历史"],
          ["field", "现场链路"],
        ] as const).map(([id, label]) => (
          <button key={id} type="button" className={section === id ? "active" : ""} onClick={() => setSection(id)}>{label}</button>
        ))}
      </div>
      <div className="database-context-bar"><span className={`status-chip signal-${current?.state === "ready" ? "normal" : "unknown"}`}>浏览：{current?.name ?? "未选择"}</span>{!["列表来自后台读回","尚未从后台读回地区列表"].includes(notice) && <span role="status">{notice}</span>}</div>

      {section === "overview" && (
        <RuntimeDatabasePanel regions={regions} onReload={() => reload(true)} onChanged={id => { setCurrentId(id); void reload(true); }} />
      )}

      {section === "regions" && (
        <div className="database-regions-grid">
          {regions.map((item) => (
            <article key={item.database_id} data-region="databases.region">
              <h3>{item.name}</h3>
              <div className="database-row-meta"><span className={`status-chip signal-${item.state === "ready" ? "normal" : item.state === "failed" ? "error" : "unknown"}`}>{({ready:"就绪",disabled:"停用",failed:"异常",creating:"建库中",initializing:"初始化中"} as Record<string,string>)[item.state] ?? item.state}</span><code>{item.database_name}</code><small>版本 {item.config_revision}</small></div>
              {item.failure_message && <p>失败原因：{item.failure_message}</p>}
              <button type="button" onClick={() => { switchDatabase(item.database_id); setCurrentId(item.database_id); }}>查看该地区</button>
              <button type="button" onClick={() => void onRecover(item)}>失败后重新初始化</button>
              <button type="button" onClick={() => void onUnregister(item)}>移除注册（保留物理库）</button>
            </article>
          ))}
        </div>
      )}

      {section === "wizard" && (
        <form onSubmit={(event) => { event.preventDefault(); void onCreate(); }}>
          <p>新库默认只有空配置。不手写 SQL，也不在浏览器保存数据库口令。</p>
          <label>省份
            <select
              value={provinceCode}
              onChange={(event) => {
                const next = event.target.value;
                setProvinceCode(next);
                const province = PROVINCES.find((item) => item.code === next);
                if (province) {
                  // 后端建库契约没有 province 字段，省份约定写进 code 与名称，首页据此识别。
                  setCode(province.code);
                  setName(`${province.name} · 省级库`);
                }
              }}
            >
              <option value="">不指定（按自定义填写）</option>
              {PROVINCES.map((item) => (
                <option key={item.code} value={item.code}>{item.name}</option>
              ))}
            </select>
          </label>
          <label>地区编号 <input value={code} onChange={(event) => setCode(event.target.value)} placeholder="省份拼音，如 ningxia" /></label>
          <label>地区名称 <input value={name} onChange={(event) => setName(event.target.value)} placeholder="省份名开头，如 宁夏 · 省级库" /></label>
          <label>用途
            <select value={purpose} onChange={(event) => setPurpose(event.target.value)}>
              <option value="acceptance">验收临时库</option>
              <option value="production">正式地区库</option>
            </select>
          </label>
          <label><input type="checkbox" checked={copyScope} onChange={(event) => setCopyScope(event.target.checked)} />从其他地区复制参数（默认不复制）</label>
          {copyScope && (
            <div>
              <label>来源地区
                <select value={copySource} onChange={(event) => setCopySource(event.target.value)}>
                  <option value="">请选择</option>
                  {regions.map((item) => <option key={item.database_id} value={item.database_id}>{item.name}</option>)}
                </select>
              </label>
              {["device_communications", "device_settings", "trunks", "branches"].map((table) => (
                <label key={table}>
                  <input
                    type="checkbox"
                    checked={copyTables.includes(table)}
                    onChange={(event) => setCopyTables((current) => event.target.checked ? [...current, table] : current.filter((item) => item !== table))}
                  />
                  {table}
                </label>
              ))}
              <p>只复制上面勾选的参数。波形、故障、审计和历史不在可选范围。</p>
            </div>
          )}
          <button type="submit">创建并读回</button>
          <p>宁夏等已有登记使用现有数据。向导不会重新初始化生产库，也不会写入演示数据。</p>
        </form>
      )}

      {section === "config" && (
        <form onSubmit={(event) => { event.preventDefault(); void onSaveParameter(); }}>
          {!current && <p>未选择地区。未知、停用或未连接的地区会由后台拒绝，页面不静默改到别的库。</p>}
          {current && <p>正在维护 {current.name}。装置、线路、支线和杆塔的完整表单仍在「设备配置」和「线路拓扑」，请求会带上本标签页的地区标识。</p>}
          <label>新名称 <input value={rename} onChange={(event) => setRename(event.target.value)} /></label>
          <button type="button" onClick={() => void onRename()}>按当前配置版本保存名称</button>
          <p>若别人已经改过，后台会返回版本冲突，旧页面不会覆盖新配置。</p>
          <label>装置标识 <input value={paramKey} onChange={(event) => setParamKey(event.target.value)} /></label>
          <label>备注（安装位置、电流、通信延时没有现场值时留空，显示待录入） <input value={paramNote} onChange={(event) => setParamNote(event.target.value)} /></label>
          <button type="submit">保存到当前地区并读回</button>
          <p>实时数据、故障结果和历史记录在目录页只读。删除前由原有引用检查拦截孤立设备。</p>
        </form>
      )}

      {section === "field" && <FieldLoopPanel />}

      {section === "catalog" && (
        <div>
          <details className="operator-help"><summary>操作说明</summary><p>下面复用现有数据字典。空表保持为空；没有数据源的列显示为空，不补演示值。实时和历史目录只读。</p></details>
          <SchemaPage />
        </div>
      )}
    </section>
  );
}
