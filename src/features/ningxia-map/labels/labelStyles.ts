import { MAP_THEME } from "../terrain/theme.ts";

/** 仅定义业务标签层级；本阶段不创建场站、线路或杆塔对象。 */
export const LABEL_STYLES = {
  administrative: { size: 4.275, depth: 0.5, front: MAP_THEME.labelFace, side: MAP_THEME.labelSide, visibility: "overview" },
  substation: { size: 2.85, depth: 0.3, front: MAP_THEME.labelFace, side: MAP_THEME.labelSide, visibility: "selected-or-overview" },
  line: { size: 2.85, depth: 0.18, front: MAP_THEME.overheadWire, side: MAP_THEME.labelSide, visibility: "selected" },
  tower: { size: 2.85, depth: 0.14, front: "#c6d0d8", side: "#596c7c", visibility: "selected-or-close" },
} as const;
