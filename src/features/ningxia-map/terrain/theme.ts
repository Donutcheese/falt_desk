/** 沙盘主题。后续杆塔、站体沿用这些色值，不在各处另写一套。 */

export const MAP_THEME = {
  heightExaggeration: 6,
  peakThreshold: 0.6,
  peakExtra: 0.7,
  /** 草地低地 */
  sage: "#7BD48F",
  /** 草地浅层 */
  meadow: "#A8E09A",
  /** 山麓过渡 */
  foothill: "#F3E2A0",
  /** 黄山主体 */
  sand: "#E8C15A",
  /** 黄山暖金 */
  warmGold: "#D4A017",
  /** 峰岩赭黄受光 */
  rock: "#C4843A",
  /** 连续浅奶油底座（侧壁） */
  pedestal: "#F3ECDF",
  /** 天空清色 */
  sky: "#E8F2F6",
  /** 搪瓷壳体 */
  enamel: "#F7F4EC",
  /** 钢蓝饰条 */
  steelBlue: "#2E8BC7",
  stationPad: "#F5F2EB",
  /** 架空明亮铜金导线 */
  overheadWire: "#FFC34D",
  /** 地缆青绿槽道 */
  cableChannel: "#1DB8C9",
  /** 故障告警朱红（仅真实故障线路使用） */
  fault: "#E11D48",
  /** 悬停/选中高亮钴蓝（与故障红严格区分） */
  hover: "#165DFF",
  /** 立体字面 */
  labelFace: "#FFF8EC",
  /** 立体字侧面 */
  labelSide: "#3A4A52",
  /** 图标搪瓷白边 */
  iconRim: "#FFF6E4",
  ink: "#243028",
  /** 主变提亮受光参考 */
  transformerLit: "#6A8A90",
  cableChannelLift: 0.15,
  cableGhostOpacity: 0.52,
} as const;

export const STAGE_LIGHT = {
  hemiSky: 0xeef6fb,
  hemiGround: 0x8ed49a,
  hemiIntensity: 0.62,
  ambient: 0xf2f6f8,
  ambientIntensity: 0.28,
  sun: 0xf4f7ff,
  sunIntensity: 1.18,
  exposure: 1.18,
} as const;
