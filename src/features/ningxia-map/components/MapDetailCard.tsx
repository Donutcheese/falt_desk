import { useEffect, useState, useSyncExternalStore } from "react";
import { deviceOverviewQuery, deviceStateLabel, parseDeviceOverview } from "../../../api/deviceOverview.ts";
import type { ViewId } from "../../../app/nav.ts";
import { subscribeDatabase, viewDatabaseId } from "../../../runtime/databaseContext.ts";
import { useAppSession } from "../../../state/index.ts";
import { ACTIVE_LINES as NETWORK_LINES, ACTIVE_STATIONS as NETWORK_STATIONS } from "../network/activeNetwork.ts";
import {displayCorridors} from '../network/displayCorridors.ts';

export type MapSelection = { kind: "station" | "line"; id: string; anchor?: {x:number;y:number} };

export function MapDetailCard({ selection: incoming, onClose, navigate }: { selection: MapSelection; onClose: () => void; navigate: (view: ViewId) => void }) {
  const [selection,setSelection]=useState(incoming);
  useEffect(()=>setSelection(incoming),[incoming]);
  const { token, can, fetchJson, pageSessions } = useAppSession();
  const databaseId = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const [presence, setPresence] = useState("待确认");
  const station = NETWORK_STATIONS.find((item) => item.rtu === selection.id);
  const selectedLine = NETWORK_LINES.find(item => item.lineId === (selection.kind === 'line' ? selection.id : station?.lines[0]?.lineId));
  const corridorLines = displayCorridors().find(lines=>lines.some(l=>l.lineId===selectedLine?.lineId))??[];
  const NINGMING_II = {
    ...selectedLine,
    lineId: selectedLine?.lineId ?? '', name: selectedLine?.name ?? '未关联线路',
    lengthKm: selectedLine?.lengthKm,
    stations: [selectedLine?.m, selectedLine?.n].map(rtu => NETWORK_STATIONS.find(s => s.rtu === rtu)),
    positionLabel: '位置示意', pathLabel: '路径示意', typeLabel: '类型待确认',
    notMergedWith: '其他独立回路', topologyLengthKm: selectedLine?.lineId === 'line_033' ? 100.73 : '未逐条核验',
    topologySource: 'ningxia_topology_completed.json',
  };

  useEffect(() => {
    if (selection.kind !== "station" || !token || !can("devices.read")) {
      setPresence("待确认");
      return;
    }
    let cancelled = false;
    setPresence("待确认");
    void fetchJson<unknown>(deviceOverviewQuery({ keyword: selection.id, limit: 20 }), token).then((result) => {
      if (cancelled || !result.ok) return;
      const page = parseDeviceOverview(result.data);
      const row = page?.records.find((item) => item.device_id === selection.id);
      if (!row) return;
      setPresence(deviceStateLabel(row.state));
    });
    return () => { cancelled = true; };
  }, [selection, token, can, fetchJson]);

  const openFiltered = (pageId: ViewId, filters: Record<string, string>) => {
    const store = pageSessions.storeFor(`${pageId}:${databaseId ?? "unset"}`);
    const current = store.get();
    store.set({ ...current, filters: { ...(current.filters ?? {}), ...filters } });
    navigate(pageId);
  };

  return (
    <aside className="nx-detail" style={selection.anchor ? {left:`clamp(12px, ${selection.anchor.x}px, calc(100% - 372px))`,top:`clamp(12px, ${selection.anchor.y}px, calc(100% - 420px))`,right:'auto',width:'min(350px, calc(100% - 24px))',maxHeight:'min(400px, calc(100% - 24px))'} : undefined} role="dialog" aria-label={selection.kind === "station" ? "场站详情" : "线路详情"}>
      <button type="button" className="nx-close" onClick={onClose}>关闭</button>
      {selection.id!==incoming.id ? <button type="button" onClick={()=>setSelection(incoming)}>返回所选对象</button> : null}
      {selection.kind === "station" && station ? (
        <>
          <h2>{station.name}</h2>
          <p>RTU {station.rtu} · 终端站号 {station.stationNo} · {NINGMING_II.positionLabel}</p>
          <p>在线状态：{presence}</p>
          <p>关联线路（点击查看参数）：</p>
          <div className="nx-corridor-list">{station.lines.map(item=><button key={item.lineId} type="button" onClick={()=>setSelection({kind:'line',id:item.lineId,anchor:incoming.anchor})}>{item.name} · {NETWORK_LINES.find(l=>l.lineId===item.lineId)?.lengthKm} km</button>)}</div>
          <p>厂站代码 YXS 是主站代码，不代表这座变电站。</p>
          <div className="nx-detail-actions">
            <button type="button" onClick={() => navigate("device")}>设备配置</button>
            <button type="button" onClick={() => openFiltered("fault", { line_id: NINGMING_II.lineId, status: "" })}>故障记录</button>
            <button type="button" onClick={() => navigate("wave")}>波形数据</button>
          </div>
          <p>设备页和波形页没有按这座 RTU 预筛选。故障记录会带上 {NINGMING_II.lineId}。</p>
        </>
      ) : (
        <>
          <h2>{NINGMING_II.name}</h2>
          <p>本走廊包含 {corridorLines.length} 条独立线路：</p>
          <p>按邻近区域合并显示，内部线路也在列表内；实际端点仍以各线路参数为准。</p>
          <div className="nx-corridor-list">{corridorLines.map(l => <button type="button" key={l.lineId} aria-pressed={selection.id===l.lineId} onClick={() => setSelection({kind:'line',id:l.lineId,anchor:incoming.anchor})}>{l.name} · {l.lineId} · {l.lengthKm} km</button>)}</div>
          <p>{NINGMING_II.lineId} · 参数表长度 {NINGMING_II.lengthKm} km</p>
          <p>M 端 {NINGMING_II.stations[0]?.name}（{NINGMING_II.stations[0]?.rtu}）</p>
          <p>N 端 {NINGMING_II.stations[1]?.name}（{NINGMING_II.stations[1]?.rtu}）</p>
          <div className="nx-detail-actions">{NINGMING_II.stations.filter(s=>!!s).map(s=><button key={s!.rtu} type="button" onClick={()=>setSelection({kind:'station',id:s!.rtu,anchor:incoming.anchor})}>查看 {s!.name}</button>)}</div>
          <p>类型码 {NINGMING_II.typeCode}：{NINGMING_II.typeLabel}。{NINGMING_II.pathLabel}，杆塔是抽样，不是真实设施数量。不与 {NINGMING_II.notMergedWith} 合并。</p>
          <p>历史拓扑长度 {NINGMING_II.topologyLengthKm} km，来源 {NINGMING_II.topologySource}，与参数表并列，不互替。</p>
          <p>绿色光点为传输动效示意，不代表实测电流方向、大小或线路带电状态。</p>
          {selectedLine?.lengthConflict ? <p>长度存在来源冲突：参数表 242.43 km、历史表 142.43 km，禁止故障落点。</p> : null}
          <div className="nx-detail-actions">
            <button type="button" onClick={() => openFiltered("topo", { search: NINGMING_II.name })}>线路拓扑</button>
            <button type="button" onClick={() => openFiltered("fault", { line_id: NINGMING_II.lineId, status: "" })}>相关故障</button>
          </div>
        </>
      )}
    </aside>
  );
}
