import { useEffect, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";
import { readableDeviceName } from "../shared/displayNames";
import {
  batteryText,
  currentText,
  powerSourceLabel,
  REALTIME_CALIBER,
  realtimeHeadline,
  temperatureText,
  type DeviceWorkingStatusList,
} from "../../api/deviceRealtime.ts";

/**
 * 运行总览里的「装置实时状态（实时库）」面板（docx 段 39、表 5.2.4）。
 *
 * 只读：数据来自采集端上报的工况帧，平台按 upsert 保留每台装置最新一条。
 * 没有数据就说清「要先上报工况帧」，不拿波形或通讯日志顶替量测。
 */
export function DeviceRealtimePanel() {
  const { token, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("realtime.read");

  const [list, setList] = useState<DeviceWorkingStatusList | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    if (!canRead) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    void fetchJson<DeviceWorkingStatusList>(
      "/api/v2/realtime/device-statuses?limit=20",
      authToken,
    ).then((result) => {
      if (cancelled) return;
      setLoading(false);
      if (!result.ok) {
        setError(result.failure.message || "装置实时状态读取失败");
        return;
      }
      setError(null);
      setList(result.data);
    });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken]);

  const records = list?.records ?? [];

  return (
    <section className="overview-panel realtime-panel" data-region="home.device-realtime">
      <div className="panel-heading">
        <div>
          <span className="eyebrow">装置工况</span>
          <h2>装置实时状态</h2>
        </div>
      </div>
      {!canRead ? (
        <p className="chart-caption">当前账号缺少「实时状态只读」权限，看不到装置工况。</p>
      ) : (
        <>
          <p className="chart-caption" data-region="home.device-realtime.headline">
            {error ?? realtimeHeadline(list)}
          </p>
          <PageState
            region="home.device-realtime.table"
            state={error ? "error" : loading ? "loading" : records.length ? "real" : "empty"}
            detail={error ?? undefined}
            title={records.length ? undefined : "还没有装置上报工况"}
          >
            <div className="table-scroll">
              <table>
                <thead>
                  <tr>
                    <th>装置</th>
                    <th>装置时钟</th>
                    <th>电源</th>
                    <th>电池电压</th>
                    <th>机箱温度</th>
                    <th>线路工频电流</th>
                    <th>入库时间</th>
                  </tr>
                </thead>
                <tbody>
                  {records.map((item) => (
                    <tr key={item.device_id}>
                      <td title={item.device_id}>{readableDeviceName(item.device_id)}</td>
                      <td>{item.clock}</td>
                      <td>{powerSourceLabel(item.power_source)}</td>
                      <td>{batteryText(item.battery_mv)}</td>
                      <td>{temperatureText(item.temperature_c)}</td>
                      <td>{currentText(item.current_a)}</td>
                      <td>{item.updated_at || "—"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </PageState>
          <p className="chart-caption">{REALTIME_CALIBER}</p>
        </>
      )}
    </section>
  );
}


