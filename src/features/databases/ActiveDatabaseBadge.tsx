import { useEffect, useState } from "react";
import { Database } from "lucide-react";
import { useLinkerSession } from "../../state/session.tsx";
import { listRegions, readRuntimeDatabase, type RegionItem } from "../../api/regionalDatabases.ts";
import { subscribeDatabase } from "../../runtime/databaseContext.ts";

export function ActiveDatabaseBadge({ onOpen, onNameChange }: { onOpen: () => void; onNameChange?: (name: string) => void }) {
  const { apiBaseUrl, token } = useLinkerSession();
  const [name, setName] = useState("未确认");
  useEffect(() => {
    let disposed = false;
    let pending = false;
    async function refresh() {
      if (pending) return;
      pending = true;
      try {
        const [active, regions] = await Promise.all([readRuntimeDatabase(apiBaseUrl),listRegions(apiBaseUrl)]);
        if (disposed) return;
        if (active.status !== 200 || regions.status !== 200) { setName("未确认"); onNameChange?.("未确认"); return; }
        const id = (active.body as {database_id?:string}).database_id;
        const items = (regions.body as {items?:RegionItem[]}).items ?? [];
        const resolved = items.find(item => item.database_id === id)?.name ?? "按设备分配";
        setName(resolved);
        onNameChange?.(resolved);
      } catch { if (!disposed) { setName("未确认"); onNameChange?.("未确认"); } }
      finally { pending = false; }
    }
    void refresh();
    const timer = window.setInterval(() => void refresh(),15000);
    const unsubscribe = subscribeDatabase(() => void refresh());
    return () => { disposed = true; window.clearInterval(timer); unsubscribe(); };
  }, [apiBaseUrl, token, onNameChange]);
  return <button type="button" className="active-database-badge" title="打开数据库切换" onClick={onOpen}><Database size={16}/><span>采集库：{name}</span></button>;
}

