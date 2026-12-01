import { CapabilityNotice } from "../shared/CapabilityNotice";
import { useCallback, useEffect, useState } from "react";
import { useSessionFilters } from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { useAppSession } from "../../state/index.ts";
import {
  commEventLabel,
  commLogHeadline,
  commLogQueryPath,
  transportLabel,
  type CommLogList,
} from "../../api/commLogs.ts";

/** 与后端白名单一致的事件选项；空值表示不筛选。 */
const EVENT_OPTIONS = [
  { value: "", label: "全部事件" },
  { value: "connected", label: "链路连接" },
  { value: "disconnected", label: "链路断开" },
  { value: "connect_failed", label: "连接失败" },
  { value: "reconnect_scheduled", label: "安排重连" },
  { value: "reconnect_succeeded", label: "重连成功" },
  { value: "closed", label: "链路关闭" },
  { value: "frame_filtered", label: "报文过滤" },
  { value: "command_discarded", label: "命令丢弃" },
];

const LIMIT_OPTIONS = [20, 50, 100, 200];

/**
 * docx 段 227「通讯故障日志实时记录」的查询界面。
 *
 * 数据由采集端实时上报后落库，平台只追加不改写；这里只做只读时间线，
 * 不提供伪造的「补传」按钮——装置侧重传能力未定义，补传口径见页面底部说明。
 */
export function CommLogsTab() {
  const { token, can, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [filters, setFilter] = useSessionFilters("proto-logs", { linkId: "", event: "", limit: 20 });
  const linkId = String(filters.linkId ?? "");
  const event = String(filters.event ?? "");
  const limit = LIMIT_OPTIONS.includes(Number(filters.limit)) ? Number(filters.limit) : 20;
  const [list, setList] = useState<CommLogList | null>(null);
  const [state, setState] = useState<"empty" | "real" | "error">("empty");
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    const result = await fetchJson<CommLogList>(commLogQueryPath({ linkId, event }, limit), authToken);
    if (result.ok) {
      setList(result.data);
      setState(result.data.records.length > 0 ? "real" : "empty");
      setError(null);
      return;
    }
    setList(null);
    setState("error");
    setError(result.failure.message);
  }, [authToken, event, fetchJson, limit, linkId]);

  useEffect(() => {
    void load();
  }, [load]);

  const records = list?.records ?? [];
  const readOnly = !can("links.read");

  return (
    <PageState region="protocol.runlog" state={state} reason={error ?? undefined}>
      <div className="filters">
        <label>
          链路
          <input
            value={linkId}
            onChange={(e) => setFilter("linkId", e.target.value)}
            placeholder="按链路 ID 过滤"
          />
        </label>
        <label>
          事件
          <select value={event} onChange={(e) => setFilter("event", e.target.value)}>
            {EVENT_OPTIONS.map((option) => (
              <option key={option.value || "all"} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
        </label>
        <label>
          条数
          <select value={limit} onChange={(e) => setFilter("limit", Number(e.target.value))}>
            {LIMIT_OPTIONS.map((option) => (
              <option key={option} value={option}>
                {option}
              </option>
            ))}
          </select>
        </label>
        <button type="button" onClick={() => void load()}>
          刷新
        </button>
      </div>

      <p className="small-label">{commLogHeadline(list)}</p>
      {readOnly ? (
        <p className="small-label">当前账号没有「链路只读」权限，这里可能看不到日志或只看到一部分；请换有该权限的账号查看。</p>
      ) : null}

      <div className="table-scroll">
        <table>
          <thead>
            <tr>
              <th>发生时刻</th>
              <th>链路</th>
              <th>装置</th>
              <th>类型</th>
              <th>事件</th>
              <th>阶段</th>
              <th>原因</th>
              <th>说明</th>
            </tr>
          </thead>
          <tbody>
            {records.map((log) => {
              const label = commEventLabel(log.event);
              // Tone（normal/warning/error/unknown）映射到现有徽标语气：
              // normal 走绿色 success，error 走红色 danger，unknown 用无附加语气的朴素徽标。
              const toneClass =
                label.tone === "normal" ? "success" : label.tone === "error" ? "danger" : label.tone === "warning" ? "warning" : "";
              return (
                <tr key={log.log_id}>
                  <td className="mono">{log.occurred_at}</td>
                  <td className="mono">{log.link_id}</td>
                  <td className="mono">{log.device_id ?? "—"}</td>
                  <td>{transportLabel(log.transport)}</td>
                  <td>
                    <span className={`badge ${toneClass}`.trim()}>{label.text}</span>
                  </td>
                  <td className="mono">{log.phase ?? "—"}</td>
                  <td className="mono">{log.reason ?? "—"}</td>
                  <td>{log.detail ?? "—"}</td>
                </tr>
              );
            })}
            {records.length === 0 ? (
              <tr>
                <td colSpan={8}>
                  {state === "error" ? "通讯日志读取失败，见上方提示。" : "暂无通讯日志：采集端还没上报过链路连接、断开这类事件。"}
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>

      <p className="small-label">
        {list?.caliber ??
          "通道连上、断开、安排重连、重连成功、报文被过滤、命令被丢弃，采集端都会当场记一条；日志只往后追加，平台不改也不删。"}
      </p>

      <CapabilityNotice
        region="capability.commlogs.timeline"
        title="通讯日志能实时看到；断线期间缺失的数据，能不能补回来看装置本事"
        description="断线、重连、报文被过滤、命令被丢弃，都会当场记进通讯日志。装置恢复后会不会把断线期间缺的数据重传，取决于装置自身能力；平台不会凭空补一条「看起来传过」的记录。"
        technical="采集端 /api/v2/internal/link-events 上报（X-Gateway-Token），API 落 link_comm_logs；GET /api/v2/links/comm-logs 按 links.read 权限只读查询。"
      />
    </PageState>
  );
}
