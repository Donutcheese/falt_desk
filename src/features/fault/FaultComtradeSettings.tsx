import { useEffect, useState, useSyncExternalStore } from "react";
import { useAppSession } from "../../state/index.ts";
import { databaseGeneration, sameView, subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { comtradePolicyBody } from "./faultSource.ts";

const KINDS = [["traveling_wave_current", "行波电流"], ["hazard_current", "隐患电流"], ["power_frequency_current", "工频电流"]] as const;
type Policy = { enabled: boolean; destination: string; kinds: string[] };

export function FaultComtradeSettings() {
  const { token, health, can, fetchJson } = useAppSession();
  const database = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const [policy, setPolicy] = useState<Policy | null>(null);
  const [loadedDatabase, setLoadedDatabase] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  useEffect(() => {
    setPolicy(null); setSaving(false); setNotice("");
    if (!token || !database) return;
    const controller = new AbortController();
    const generation = databaseGeneration();
    void fetchJson<Policy>("/api/v2/field/comtrade-policy", token, { signal: controller.signal }).then(result => {
      if (controller.signal.aborted || !sameView(generation, database)) return;
      if (!result.ok) { setNotice(`无法读取自动组包设置：${result.failure.message}`); return; }
      setPolicy({ enabled: result.data.enabled === true, destination: result.data.destination ?? "", kinds: result.data.kinds ?? [] });
      setLoadedDatabase(database);
    });
    return () => controller.abort();
  }, [token, database, fetchJson, reload]);
  const current = loadedDatabase === database ? policy : null;
  const locked = !current || !can("parameters.write") || saving || !health.online;
  async function save() {
    if (!current || !token || locked) return;
    const generation = databaseGeneration();
    setSaving(true); setNotice("");
    const result = await fetchJson("/api/v2/field/comtrade-policy", token, { method: "PATCH", body: JSON.stringify(comtradePolicyBody(current.enabled, current.destination, current.kinds)) });
    if (!sameView(generation, database)) return;
    setSaving(false);
    if (!result.ok) { setNotice(`保存失败：${result.failure.message}`); return; }
    setNotice("自动组包设置已保存，正在从当前数据库读回。"); setReload(value => value + 1);
  }
  return <details className="fault-comtrade-settings"><summary>自动组包 COMTRADE 设置</summary><p className="small-label">设置保存在当前地区数据库。完整录波入库后，后台按所选电流类型自动生成 .cfg 与 .dat；目录位于后台电脑，按地区和电流类型分开保存。</p>
    {!database ? <p>请先选择地区数据库。</p> : null}
    {current ? <><div className="filters"><label className="inline-check"><input type="checkbox" checked={current.enabled} disabled={locked} onChange={event => setPolicy({ ...current, enabled: event.target.checked })} />自动组包并保存 COMTRADE</label><label>后台保存目录<input value={current.destination} disabled={locked} onChange={event => setPolicy({ ...current, destination: event.target.value })} placeholder="填写后台电脑上的绝对路径" /></label>{KINDS.map(([kind, label]) => <label key={kind} className="inline-check"><input type="checkbox" checked={current.kinds.includes(kind)} disabled={locked} onChange={event => setPolicy({ ...current, kinds: event.target.checked ? [...current.kinds, kind] : current.kinds.filter(item => item !== kind) })} />{label}</label>)}<button type="button" disabled={locked || (current.enabled && !current.destination.trim())} onClick={() => void save()}>{saving ? "保存中…" : "保存自动组包设置"}</button></div>{current.kinds.length === 0 ? <p className="small-label">未选择电流类型：不会自动导出任何录波。</p> : null}</> : database && !notice ? <p role="status">正在读取设置…</p> : null}
    {!can("parameters.write") ? <p className="small-label">当前账号仅可查看自动组包设置。</p> : null}<p role="status" className="small-label">{notice}</p>
  </details>;
}
