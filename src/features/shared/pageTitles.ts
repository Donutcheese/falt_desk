import type { ViewId } from "../../app/nav";

export const PAGE_TITLES: Record<ViewId, string> = {
  home: "运行总览",
  fault: "故障记录",
  wave: "波形数据",
  result: "手动测距",
  device: "设备配置",
  topo: "线路拓扑",
  schema: "数据字典",
  user: "用户管理",
  admin: "人工复核",
  proto: "协议调试",
  report: "报告记录",
  ops: "进程管理",
  databases: "后台数据库",
};
