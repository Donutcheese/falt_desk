import { useSyncExternalStore } from "react";
import { subscribeDatabase, viewDatabaseId } from "../../runtime/databaseContext.ts";
import { useSessionActiveTab } from "../shell/pageSessionHelpers.ts";
import { ManualCommandPanel } from "./ManualCommandPanel";
import { DeviceAssociation } from "./DeviceAssociation";

const tabs = [["association", "设备关联"], ["overview", "设备配置"], ["manual", "设备调试"]] as const;

export function DevicePage() {
  const databaseId = useSyncExternalStore(subscribeDatabase, viewDatabaseId, viewDatabaseId);
  const [active, setActive] = useSessionActiveTab("device", "association");
  const tab = tabs.some(([id]) => id === active) ? active : "association";
  return <div>
    <div className="page-tabs">{tabs.map(([id,text]) => <button key={id} type="button" className={tab === id ? "selected" : ""} onClick={() => setActive(id)}>{text}</button>)}</div>
    {tab === "manual" ? <ManualCommandPanel key={databaseId ?? "current"} /> : <DeviceAssociation key={`${databaseId ?? "current"}:${tab}`} edit={tab === "association"}/>}
  </div>;
}
