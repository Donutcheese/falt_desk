import { useEffect, useState } from "react";
import { useAppSession } from "../../state";
import type { FaultRecord, WaveRecord } from "../shared/types";

type Result = { distance_a_km: number; distance_b_km: number; saved: boolean; markers: number[] };

export function WaveRecalculation({ wave, onMarkers }: { wave: WaveRecord; onMarkers: (markers: number[]) => void }) {
  const { token, fetchJson, health, can } = useAppSession();
  const [records, setRecords] = useState<FaultRecord[]>([]);
  const [id, setId] = useState("");
  const [algorithm, setAlgorithm] = useState("legacy");
  const [preview, setPreview] = useState<Result | null>(null);
  const [status, setStatus] = useState("");
  const [busy,setBusy] = useState(false);
  const selected = records.find(record => record.record_id === id);
  const canCalculate = can("location.write");

  useEffect(() => {
    if (!token || !wave.line_id || !canCalculate || !health.online) return;
    const controller = new AbortController();
    async function load() {
      const found: FaultRecord[] = [];
      for (let offset=0; !controller.signal.aborted; offset+=100) {
        const response = await fetchJson<{records:FaultRecord[];total:number}>(`/api/v1/operations/fault-records?line_id=${encodeURIComponent(String(wave.line_id))}&offset=${offset}&limit=100`,token ?? "",{signal:controller.signal});
        if (controller.signal.aborted) return;
        if (!response.ok) {setStatus(response.failure.message);return;}
        found.push(...response.data.records.filter(record=>Array.isArray(record.wave_file_ids) && record.wave_file_ids.length===2 && record.wave_file_ids.includes(wave.wave_id)));
        if (offset+response.data.records.length>=response.data.total || response.data.records.length<100) break;
      }
      setRecords(found);
      setId(found[0]?.record_id ?? "");
    }
    void load();
    return () => controller.abort();
  }, [wave.wave_id,wave.line_id,token,fetchJson,canCalculate,health.online]);

  async function run(save: boolean) {
    if (!selected || busy || (save && (!preview || !can("faults.review")))) return;
    setBusy(true);setStatus("");
    try {
      const response = await fetchJson<Result>(`/api/v2/manual-location/recalculate/${encodeURIComponent(selected.record_id)}`,token ?? "",{
        method:"POST",body:JSON.stringify({wave_id:wave.wave_id,algorithm,expected_revision:selected.review_revision,save}),
      });
      if (!response.ok) {setStatus(response.failure.message);return;}
      setPreview(response.data);
      onMarkers(response.data.markers);
      if (response.data.saved) {
        setRecords(previous=>previous.map(record=>record.record_id===id?{...record,review_revision:record.review_revision+1}:record));
        setStatus("故障记录已更新，等待复核。");
      }
    } finally {setBusy(false);}
  }

  if (!canCalculate) return null;
  return <details className="panel wave-recalculate"><summary>二次测距</summary>
    {records.length ? <div className="filters">
      <label>关联故障<select disabled={busy} value={id} onChange={event=>{setId(event.target.value);setPreview(null);onMarkers([]);}}>{records.map(record=><option key={record.record_id} value={record.record_id}>{record.occurred_at} · {record.fault_type}</option>)}</select></label>
      <label>算法<select disabled={busy} value={algorithm} onChange={event=>{setAlgorithm(event.target.value);setPreview(null);onMarkers([]);}}><option value="legacy">波峰法</option><option value="enhanced">ALG-PRJ-0722</option></select></label>
      <button disabled={busy || !health.online} onClick={()=>void run(false)}>计算</button>
      {preview && <><strong>距 M 端 {preview.distance_a_km.toFixed(3)} km · 距 N 端 {preview.distance_b_km.toFixed(3)} km</strong><button className="primary" disabled={busy || !health.online || preview.saved || !can("faults.review")} onClick={()=>void run(true)}>更新数据库结果</button></>}
    </div> : <p className="small-label">当前录波没有可用于二次测距的双端故障记录。</p>}
    {status && <p role="status">{status}</p>}
  </details>;
}
