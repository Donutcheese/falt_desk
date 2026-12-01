import { VIEW_PANS, type ViewId } from "../background/motion.ts";

export type { ViewId };

export const NAV: { id: ViewId; label: string; group: "数据" | "系统" | "工具" | "后台数据库" }[] = [
  { id: "home", label: "运行总览", group: "数据" },
  { id: "fault", label: "故障记录", group: "数据" },
  { id: "wave", label: "波形数据", group: "数据" },
  { id: "result", label: "手动测距", group: "数据" },
  { id: "device", label: "设备配置", group: "系统" },
  { id: "topo", label: "线路拓扑", group: "系统" },
  { id: "schema", label: "数据字典", group: "系统" },
  { id: "user", label: "用户管理", group: "系统" },
  { id: "admin", label: "人工复核", group: "系统" },
  { id: "proto", label: "协议调试", group: "工具" },
  { id: "report", label: "报告记录", group: "工具" },
  { id: "ops", label: "进程管理", group: "工具" },
  { id: "databases", label: "地区与建库", group: "后台数据库" },
];

export const NAV_GROUPS = ["数据", "系统", "工具", "后台数据库"] as const;

export function isViewId(value: string): value is ViewId {
  return Object.prototype.hasOwnProperty.call(VIEW_PANS, value);
}

/** 只接受已登记页面。未知 id 保持当前页，避免背景观察坐标为空。 */
export function setView(current: ViewId, next: string): ViewId {
  return isViewId(next) ? next : current;
}
