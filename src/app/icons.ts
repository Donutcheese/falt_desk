import { Activity, AudioLines, Cable, ClipboardCheck, Database, FileChartColumn, HardDrive, ListFilter, Network, ServerCog, Settings2, UsersRound, LayoutDashboard } from "lucide-react";
import type { ViewId } from "./nav";

export const NAV_ICONS = {
  home: LayoutDashboard,
  fault: ListFilter, wave: AudioLines, result: Activity, device: Settings2,
  topo: Network, schema: Database, user: UsersRound, admin: ClipboardCheck, proto: Cable, report: FileChartColumn,   ops: ServerCog,
  databases: HardDrive,
} satisfies Record<ViewId, typeof Activity>;

export const VIEW_DESCRIPTIONS: Record<ViewId, string> = {
  home: "一屏看清采集通不通、最近有没有新数据、有哪些事等你去处理",
  fault: "找故障事件：查记录、对波形、写复核意见",
  wave: "看入库的录波和行波到达时刻，核对采样可不可信",
  result: "选择本地录波和线路，完成单端或双端测距，查看波头与包络",
  device: "登记采集装置、维护通信参数与定值，只改台账不动装置",
  topo: "维护线路连接关系和测距路径（杆塔、区段、长度）",
  schema: "对照需求文档第 6 章核对台账表结构与只读视图",
  user: "管账号、登录会话与本机维护（备份、恢复、迁移）",
  admin: "人工复核：核验故障记录与测距结论，归档历史数据",
  proto: "看报文交互与通道状态，排查收不到、收错了的原因",
  report: "汇总故障分析与复核结果，导出报表与故障包",
  ops: "看本机这些后台服务的状态，必要时重启",
  databases: "登记地区库、按向导建库，并在当前地区维护参数。路径属于运行后台的电脑",
};
