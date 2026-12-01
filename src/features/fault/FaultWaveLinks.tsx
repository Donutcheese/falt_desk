import { useEffect, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";
import { formatSampleRate, formatTimestamp } from "../shared/format";
import type { WaveDetail } from "../shared/types";

const FILE_KIND_LABELS: Record<string, string> = { raw: "原始录波", cfg: "COMTRADE 配置 .cfg", dat: "COMTRADE 数据 .dat", bundle: "打包文件" };

type Props = {
  token: string;
  waveIds: string[];
};

type FileProbe = { kind: string; state: "missing" | "pack_failed" | "blocked_route" | "ok" };

/** UI-07：关联录波元数据、GPS、pack_status，并探测 COMTRADE 文件路由。 */
export function FaultWaveLinks({ token, waveIds }: Props) {
  const { fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [waves, setWaves] = useState<WaveDetail[]>([]);
  const [files, setFiles] = useState<Record<string, FileProbe[]>>({});
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    if (!waveIds.length) {
      setWaves([]);
      setFiles({});
      return;
    }
    let cancelled = false;
    setLoading(true);
    void (async () => {
      const loaded: WaveDetail[] = [];
      const fileMap: Record<string, FileProbe[]> = {};
      for (const id of waveIds) {
        const meta = await fetchJson<WaveDetail>(`/api/v2/waves/${encodeURIComponent(id)}`, authToken);
        if (meta.ok) loaded.push(meta.data);
        const probes: FileProbe[] = [];
        for (const kind of ["raw", "cfg", "dat", "bundle"] as const) {
          const probe = await fetchJson<unknown>(
            `/api/v2/waves/${encodeURIComponent(id)}/files/${kind}`,
            token,
          );
          if (probe.ok) probes.push({ kind, state: "ok" });
          else if (probe.failure.status === 404) probes.push({ kind, state: "missing" });
          else if (probe.failure.status === 409) probes.push({ kind, state: "pack_failed" });
          else if (probe.failure.status === 0 || probe.failure.status === 405) {
            probes.push({ kind, state: "blocked_route" });
          } else probes.push({ kind, state: "missing" });
        }
        fileMap[id] = probes;
      }
      if (!cancelled) {
        setWaves(loaded);
        setFiles(fileMap);
        setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [token, waveIds.join("|")]);

  if (!waveIds.length) {
    return <p className="small-label">这条故障没有关联录波。</p>;
  }

  return (
    <PageState region="fault.detail" state={loading ? "loading" : "real"}>
      {waves.map((wave) => (
        <article key={wave.wave_id} className="chart-panel">
          <h3 className="mono">{wave.wave_id}</h3>
          <div className="parameter-grid">
            <div>
              <span className="small-label">GPS</span>
              <p>
                {wave.gps_valid ? (
                  <span className="badge success">有效</span>
                ) : (
                  <span className="badge warning">GPS 无效</span>
                )}
              </p>
            </div>
            <div>
              <span className="small-label">装置时钟</span>
              <p className="mono">{wave.clock_text ?? "—"}</p>
            </div>
            <div>
              <span className="small-label">完整性</span>
              <p>
                <span className={`badge ${wave.integrity === "complete" ? "success" : "danger"}`}>{wave.integrity}</span>
              </p>
            </div>
            <div>
              <span className="small-label">组包状态</span>
              <p className="mono">{wave.pack_status ?? "—"}</p>
            </div>
            <div>
              <span className="small-label">采样率</span>
              <p>{formatSampleRate(wave.sample_rate_hz)}</p>
            </div>
            <div>
              <span className="small-label">入库时间</span>
              <p className="mono">{formatTimestamp(wave.received_at)}</p>
            </div>
          </div>
          <table>
            <thead>
              <tr>
                <th>文件类型</th>
                <th>状态</th>
              </tr>
            </thead>
            <tbody>
              {(files[wave.wave_id] ?? []).map((row) => (
                <tr key={row.kind}>
                  <td>{FILE_KIND_LABELS[row.kind] ?? row.kind}</td>
                  <td>
                    {row.state === "ok" ? (
                      <span className="badge success">可下载</span>
                    ) : row.state === "pack_failed" ? (
                      <span className="badge danger">组包失败</span>
                    ) : row.state === "blocked_route" ? (
                      <span className="badge warning">本版不能下载</span>
                    ) : (
                      <span className="badge warning">没有这份文件</span>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </article>
      ))}
    </PageState>
  );
}
