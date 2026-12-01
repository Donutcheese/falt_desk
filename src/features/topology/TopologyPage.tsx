import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  useFormDraftJson,
  useSessionFilters,
  useSessionScroll,
} from "../shell/pageSessionHelpers.ts";
import { PageState } from "../shared/PageState";
import { readableStationName } from "../shared/displayNames";
import { validateTopologyClient } from "../shared/clientTopologyValidate";
import { useAppSession } from "../../state/index.ts";
import { TOPOLOGY_WRITE_READONLY_HINT, writePermissionHint } from "../shared/permissionUi.ts";
import { readTopologyDocument, type TopoBody } from "./topologyDocument";
import { TopologyImportPanel } from "./TopologyImportPanel";

export function TopologyPage() {
  const { token, health, can, pushToast, fetchJson, pageSessions } = useAppSession();
  const authToken = token ?? "";
  const [docDraft, setDocDraft] = useFormDraftJson<TopoBody | null>("topo", "doc", null);
  const [filters, setFilter] = useSessionFilters("topo", { search: "" });
  const search = filters.search;
  const tableScrollRef = useRef<HTMLDivElement>(null);
  const onTableScroll = useSessionScroll("topo", tableScrollRef);
  const doc = docDraft;
  const setDoc = setDocDraft;
  const [state, setState] = useState<"loading" | "real" | "empty" | "error">("loading");
  const [conflict, setConflict] = useState<string | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);

  const load = useCallback(async (replaceDraft = false) => {
    setState("loading");
    const result = await fetchJson<TopoBody>("/api/v2/topology", authToken);
    const drafts = pageSessions.storeFor("topo").get().formDrafts as { doc?: TopoBody } | undefined;
    if (result.ok) {
      const document = readTopologyDocument(result.data);
      if (!document) { setState("error"); return; }
      if (replaceDraft || !drafts?.doc) setDocDraft(document);
      if (replaceDraft) { setConflict(null); setLocalError(null); }
      setState("real");
      return;
    }
    if (result.failure.status === 404) {
      if (replaceDraft || !drafts?.doc) {
        setDocDraft({ version: 0, nodes: [], edges: [] });
      }
      setState("empty");
      return;
    }
    setState("error");
  }, [authToken, fetchJson, pageSessions, setDocDraft]);

  useEffect(() => {
    void load();
  }, [load]);

  const filteredNodes = useMemo(() => {
    if (!doc) return [];
    const q = search.trim().toLowerCase();
    if (!q) return doc.nodes;
    return doc.nodes.filter((n) => n.id.toLowerCase().includes(q) || (n.name ?? "").toLowerCase().includes(q));
  }, [doc, search]);

  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (!doc || !can("topology.write")) {
      pushToast("warning", writePermissionHint("topology.write"));
      return;
    }
    const clientErr = validateTopologyClient(doc);
    setLocalError(clientErr);
    if (clientErr) return;
    const expected = doc.version;
    const nextVersion = doc.version > 0 ? doc.version + 1 : 1;
    const result = await fetchJson<{ version: number }>("/api/v2/topology", authToken, {
      method: "PUT",
      body: JSON.stringify({
        expected_version: expected,
        version: nextVersion,
        body: { nodes: doc.nodes, edges: doc.edges },
      }),
    });
    if (result.ok) {
      setDoc({ ...doc, version: result.data.version });
      setConflict(null);
      pushToast("success", `拓扑已保存，版本 ${result.data.version}。`);
      return;
    }
    if (result.failure.status === 409) {
      setConflict(result.failure.message);
      pushToast("warning", "版本冲突，已保留输入，请重新读取后确认。");
      return;
    }
    pushToast("danger", result.failure.message);
  }

  function updateEdge(index: number, length: string) {
    if (!doc) return;
    const edges = [...doc.edges];
    edges[index] = { ...edges[index], length_km: Number(length) };
    setDoc({ ...doc, edges });
  }

  return (
    <div className="topology-workspace">
      <PageState
        region="fault.detail"
        state={state === "loading" ? "loading" : state === "empty" ? "empty" : state === "error" ? "error" : "real"}
        actions={state === "error" ? <button type="button" onClick={() => void load()}>重试</button> : null}
      >
        {doc ? (
          <>
            <div className="filters">
              <label>
                搜索场站
                <input value={search} onChange={(e) => setFilter("search", e.target.value)} />
              </label>
              <span className="small-label">第 {doc.version} 版</span>
              <button type="button" onClick={() => void load(true)}>
                重新读取（替换草稿）
              </button>
            </div>
            <div className="table-scroll" ref={tableScrollRef} onScroll={onTableScroll}>
              <table aria-label="拓扑节点">
                <thead>
                  <tr>
                    <th>节点 ID</th>
                    <th>名称</th>
                  </tr>
                </thead>
                <tbody>
                  {filteredNodes.map((node) => (
                    <tr key={node.id}>
                      <td title={node.id}>{readableStationName(node.id) || "未登记场站"}</td>
                      <td>{node.name ?? "—"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <div className="table-scroll">
              <table aria-label="拓扑区段">
                <thead>
                  <tr>
                    <th>from</th>
                    <th>to</th>
                    <th>长度 km</th>
                  </tr>
                </thead>
                <tbody>
                  {doc.edges.map((edge, index) => (
                    <tr key={`${edge.from}-${edge.to}`}>
                      <td>{edge.from}</td>
                      <td>{edge.to}</td>
                      <td>
                        <input
                          value={edge.length_km}
                          onChange={(e) => updateEdge(index, e.target.value)}
                          disabled={!can("topology.write")}
                        />
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <p className="badge info long-zh">
              本页先做本地预检：只查本地能查的规则（长度是不是负数、节点引用对不对得上），<strong>还没送到平台校验</strong>。本地通过不代表已经保存；真正存没存上，以点「保存拓扑」后平台的返回为准。
            </p>
            {!can("topology.write") ? <p className="small-label long-zh">{TOPOLOGY_WRITE_READONLY_HINT}</p> : null}
            <form className="filters" onSubmit={(e) => void save(e)}>
              <button type="submit" className="primary" disabled={!health.online || !can("topology.write")}>
                保存拓扑
              </button>
            </form>
            {localError ? (
              <p className="badge warning">本地预检未通过（未发送保存）：{localError}</p>
            ) : null}
            {conflict ? <p className="badge warning">保存时版本冲突（409）：{conflict}</p> : null}
          </>
        ) : null}
      </PageState>
      <TopologyImportPanel currentVersion={doc?.version ?? 0} onImported={() => void load(true)} />
    </div>
  );
}


