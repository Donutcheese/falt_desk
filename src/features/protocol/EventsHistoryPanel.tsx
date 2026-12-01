import { useCallback, useEffect, useState } from "react";
import { useAppSession } from "../../state/index.ts";
import {
  EVENT_HISTORY_CALIBER,
  EVENT_HISTORY_PAGE_SIZE,
  eventHistoryErrorText,
  eventHistoryPath,
  historyTotalText,
  nextPageHint,
  payloadPreview,
  rowText,
  typeOptions,
  type EventHistoryResponse,
  type EventHistoryItem,
} from "../../api/eventHistory.ts";

/**
 * 轮 55：事件历史回放面板（补 capability.events.replay 缺口）。
 *
 * 上面那条事件区仍然只显示「本页打开后实时收到」的增量；这里从服务端翻历史，
 * 于是刷新页面也能补看之前发生过什么。只读：不写库、不发事件。
 */
export function EventsHistoryPanel() {
  const { token, can, fetchJson } = useAppSession();
  const authToken = token ?? "";
  const [data, setData] = useState<EventHistoryResponse | null>(null);
  const [rows, setRows] = useState<EventHistoryItem[]>([]);
  const [typeFilter, setTypeFilter] = useState("");
  const [loading, setLoading] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState("");

  const load = useCallback(
    async (before?: string | null) => {
      const more = Boolean(before);
      if (more) setLoadingMore(true);
      else setLoading(true);
      setError("");
      const result = await fetchJson<EventHistoryResponse>(
        eventHistoryPath({ limit: EVENT_HISTORY_PAGE_SIZE, before, type: typeFilter || null }),
        authToken,
      );
      if (more) setLoadingMore(false);
      else setLoading(false);
      if (!result.ok) {
        const reason =
          result.failure.details && typeof result.failure.details.reason === "string"
            ? result.failure.details.reason
            : "";
        setError(eventHistoryErrorText(reason, result.failure.message));
        return;
      }
      setData(result.data);
      setRows((prev) => (more ? [...prev, ...result.data.items] : result.data.items));
    },
    [authToken, fetchJson, typeFilter],
  );

  useEffect(() => {
    void load(null);
  }, [load]);

  if (!can("events.read")) {
    return (
      <section className="panel" data-region="events.history">
        <h3>事件历史回放</h3>
        <p className="small-label">当前账号没有事件读取权限，这里不显示历史事件；请换有该权限的账号查看。</p>
      </section>
    );
  }

  return (
    <section className="panel" data-region="events.history" data-total={data?.total ?? 0}>
      <div className="panel-heading">
        <h3>事件历史回放</h3>
        <button type="button" onClick={() => void load(null)} disabled={loading}>
          刷新历史
        </button>
      </div>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label">
        上面的实时区只显示本页打开之后收到的事件；这里按时间倒序翻平台存下的历史，刷新页面也能回头看。只读，不会改动任何记录。
      </p></details>
      <div className="filters">
        <label>
          事件类型
          <select
            data-region="events.history.type"
            value={typeFilter}
            onChange={(event) => setTypeFilter(event.target.value)}
          >
            {typeOptions(data).map((option) => (
              <option key={option.value} value={option.value}>
                {option.text}
              </option>
            ))}
          </select>
        </label>
        <button type="button" onClick={() => void load(null)} disabled={loading}>
          应用过滤
        </button>
      </div>
      {error ? (
        <p className="small-label" data-region="events.history.error" role="alert">
          {error}
        </p>
      ) : null}
      <div className="table-scroll" style={{ maxHeight: 260 }}>
        <table>
          <thead>
            <tr>
              <th>时间</th>
              <th>类型</th>
              <th>实体</th>
              <th>内容</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((item, index) => {
              const text = rowText(item);
              const key =
                (("cursor" in item && typeof item.cursor === "string" && item.cursor) || "") || `row-${index}`;
              return (
                <tr key={key} data-region="events.history.row">
                  <td className="mono">{text.occurredAt}</td>
                  <td>{text.type}</td>
                  <td className="mono">{text.entity}</td>
                  <td className="mono">{payloadPreview(item)}</td>
                </tr>
              );
            })}
            {!loading && rows.length === 0 ? (
              <tr>
                <td colSpan={4}>还没有可回放的事件，等待采集或诊断产生事件后刷新。</td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      <p className="small-label">
        {data ? `${historyTotalText(data, rows.length)}；${nextPageHint(data)}` : "正在读取历史…"}
      </p>
      {data?.next_cursor ? (
        <button
          type="button"
          data-region="events.history.more"
          disabled={loadingMore}
          onClick={() => void load(data.next_cursor)}
        >
          {loadingMore ? "加载中…" : "加载更早的事件"}
        </button>
      ) : null}
      <details data-region="events.history.caliber">
        <summary>查看口径</summary>
        <p className="small-label">{EVENT_HISTORY_CALIBER}</p>
      </details>
    </section>
  );
}
