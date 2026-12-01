import { useCallback, useEffect, useState } from "react";

import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";
import { readableDeviceName, readableLineName } from "../shared/displayNames";
import { StatusDot } from "../home/HomePage";
import {
  DEVICE_OVERVIEW_CALIBER,
  deviceAgeText,
  deviceEvidenceText,
  deviceOverviewHeadline,
  deviceOverviewMessage,
  deviceOverviewQuery,
  deviceStateLabel,
  deviceStateTone,
  parseDeviceOverview,
  telemetrySummary,
  type DeviceOverviewPage,
  type DeviceOverviewState,
} from "../../api/deviceOverview.ts";

const PAGE_SIZE = 100;

/**
 * 设备总览（用户新增需求④）：在线状态灯 + 最新工况遥测。
 *
 * 数据来自 `GET /api/v2/devices/overview`：台账、在线证据表、实时库三处 device_id 的并集。
 * 「未知」和「离线」分开显示——新装未联调与掉线是两种现场问题，混在一起会误导排障。
 * 遥测只显示装置真的上报过的量，没有工频电压字段就不给这一列。
 */
export function DeviceOverviewPanel() {
  const { token, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const canRead = can("devices.read");

  const [page, setPage] = useState<DeviceOverviewPage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [stateFilter, setStateFilter] = useState<DeviceOverviewState | "">("");
  const [keyword, setKeyword] = useState("");
  const [appliedKeyword, setAppliedKeyword] = useState("");
  const [offset, setOffset] = useState(0);
  const [tick, setTick] = useState(0);

  useEffect(() => {
    if (!canRead) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    void fetchJson<unknown>(
      deviceOverviewQuery({ state: stateFilter, keyword: appliedKeyword, offset, limit: PAGE_SIZE }),
      authToken,
    ).then((result) => {
      if (cancelled) return;
      setLoading(false);
      if (!result.ok) {
        setError(deviceOverviewMessage(result.failure.status));
        return;
      }
      const parsed = parseDeviceOverview(result.data);
      if (!parsed) {
        setError("平台返回的设备总览数据格式不对，本页先按读取失败处理；点「刷新」重试，仍不行请联系平台维护人员。");
        return;
      }
      setError(null);
      setPage(parsed);
    });
    return () => {
      cancelled = true;
    };
  }, [canRead, fetchJson, authToken, stateFilter, appliedKeyword, offset, tick]);

  const refresh = useCallback(() => setTick((value) => value + 1), []);

  if (!canRead) {
    return (
      <section className="panel" data-region="device.overview.denied">
        <p className="chart-caption">当前账号没有「设备台账读取」权限，看不到设备总览。需要的话请管理员开通。</p>
      </section>
    );
  }

  const records = page?.records ?? [];
  const counts = page?.counts ?? { online: 0, offline: 0, unknown: 0, total: 0 };
  const filteredTotal = page?.filtered_total ?? 0;
  const canPrev = offset > 0;
  const canNext = offset + PAGE_SIZE < filteredTotal;

  return (
    <section className="panel" data-region="device.overview">
      <div className="panel-heading">
        <div>
          <span className="eyebrow">台账 · 在线证据 · 实时库三处合起来看</span>
          <h2>设备总览：在线状态与遥测</h2>
        </div>
        <button type="button" className="ghost" data-region="device.overview.refresh" onClick={refresh}>
          刷新
        </button>
      </div>

      <div className="overview-metrics" data-region="device.overview.counts">
        <div className="metric-card">
          <span className="metric-top">
            <span>在线</span>
            <StatusDot tone="normal" />
          </span>
          <strong data-region="device.overview.counts.online">{counts.online}</strong>
          <span className="metric-note">最后上报距今没超过判定时长</span>
        </div>
        <div className="metric-card">
          <span className="metric-top">
            <span>离线</span>
            <StatusDot tone="error" />
          </span>
          <strong data-region="device.overview.counts.offline">{counts.offline}</strong>
          <span className="metric-note">有上报，但已经超过判定时长</span>
        </div>
        <div className="metric-card">
          <span className="metric-top">
            <span>未知（从未上报）</span>
            <StatusDot tone="unknown" />
          </span>
          <strong data-region="device.overview.counts.unknown">{counts.unknown}</strong>
          <span className="metric-note">台账里登记过，平台没收到过任何上报</span>
        </div>
        <div className="metric-card">
          <span className="metric-top">
            <span>台账合计</span>
          </span>
          <strong data-region="device.overview.counts.total">{counts.total}</strong>
          <span className="metric-note">装置通讯参数表登记数</span>
        </div>
      </div>

      <div className="filters" data-region="device.overview.filters">
        <label>
          在线状态
          <select
            value={stateFilter}
            data-region="device.overview.filter.state"
            onChange={(event) => {
              setOffset(0);
              setStateFilter(event.target.value as DeviceOverviewState | "");
            }}
          >
            <option value="">全部</option>
            <option value="online">在线</option>
            <option value="offline">离线</option>
            <option value="unknown">未知</option>
          </select>
        </label>
        <label>
          装置 / 线路
          <input
            value={keyword}
            placeholder="装置 ID、线路编号或名称"
            data-region="device.overview.filter.keyword"
            onChange={(event) => setKeyword(event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter") return;
              setOffset(0);
              setAppliedKeyword(keyword);
            }}
          />
        </label>
        <button
          type="button"
          data-region="device.overview.filter.apply"
          onClick={() => {
            setOffset(0);
            setAppliedKeyword(keyword);
          }}
        >
          查询
        </button>
        <button
          type="button"
          className="ghost"
          data-region="device.overview.filter.clear"
          onClick={() => {
            setKeyword("");
            setAppliedKeyword("");
            setStateFilter("");
            setOffset(0);
          }}
        >
          清空条件
        </button>
      </div>

      <p className="chart-caption" data-region="device.overview.headline">
        {error ?? deviceOverviewHeadline(page)}
        {page && filteredTotal > records.length
          ? ` 当前显示第 ${offset + 1}–${offset + records.length} 条（筛选命中 ${filteredTotal} 条）。`
          : ""}
      </p>

      <PageState
        region="device.overview.table"
        state={error ? "error" : loading ? "loading" : records.length ? "real" : "empty"}
        detail={
          error
            ? undefined
            : records.length === 0 && counts.total > 0
              ? "试试清空条件或换一个关键字。"
              : undefined
        }
        title={records.length ? undefined : counts.total === 0 ? "台账里还没有装置" : "没有符合条件的装置"}
      >
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>状态</th>
                <th>装置</th>
                <th>线路</th>
                <th>最近证据</th>
                <th>最近上报</th>
                <th>遥测（最近一帧工况）</th>
              </tr>
            </thead>
            <tbody>
              {records.map((item) => (
                <tr key={item.device_id} data-region="device.overview.row" data-state={item.state}>
                  <td>
                    <span className="state-cell">
                      <StatusDot tone={deviceStateTone(item.state)} />
                      {deviceStateLabel(item.state)}
                    </span>
                  </td>
                  <td title={item.device_id}>{readableDeviceName(item.device_id)}</td>
                  <td>{item.line_name || item.line_id ? readableLineName(item.line_name ?? item.line_id) : "—"}</td>
                  <td>{deviceEvidenceText(item)}</td>
                  <td>{deviceAgeText(item.age_seconds)}</td>
                  <td>{telemetrySummary(item.telemetry)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </PageState>

      <div className="pager" data-region="device.overview.pager">
        <button
          type="button"
          className="ghost"
          disabled={!canPrev || loading}
          onClick={() => setOffset(Math.max(0, offset - PAGE_SIZE))}
        >
          上一页
        </button>
        <span className="small-label">
          共 {filteredTotal} 条
          {page ? ` · 判定时长 ${page.timeout_seconds} 秒` : ""}
        </span>
        <button
          type="button"
          className="ghost"
          disabled={!canNext || loading}
          onClick={() => setOffset(offset + PAGE_SIZE)}
        >
          下一页
        </button>
      </div>

      <p className="chart-caption" data-region="device.overview.caliber">
        {page?.caliber ?? DEVICE_OVERVIEW_CALIBER}
      </p>
    </section>
  );
}


