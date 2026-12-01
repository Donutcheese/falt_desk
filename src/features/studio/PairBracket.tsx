import React from "react";

export interface PairBracketProps {
  /** 成组位置：top 为上行（蓝点 M），bottom 为下行（青点 N），single 为未成组独立记录 */
  position: "top" | "bottom" | "single";
  /** 终端或角色短标签（默认 top='M', bottom='N'） */
  tag?: string;
  /** 是否处于选中或悬停高亮态 */
  highlighted?: boolean;
  /** 是否深色模式 */
  isDark?: boolean;
  /** 悬停提示文案 */
  title?: string;
}

/**
 * 双端/关联成组记录左侧圆角括号连接器（严格对齐设计图 4：上行蓝圆点 M — 圆角左括号竖线 — 下行青圆点 N，跨行无缝衔接且圆点保持正圆）。
 * 注意：父级 <td> 请使用 `relative` 且让内部 flex 容器铺满行高，本组件使用绝对定位跨越上下边线实现零断裂连接。
 */
export const PairBracket: React.FC<PairBracketProps> = ({
  position,
  tag,
  highlighted = false,
  isDark = false,
  title,
}) => {
  if (position === "single") {
    return (
      <div className="w-[46px] shrink-0 flex items-center justify-end pr-1.5 select-none" aria-hidden="true">
        {tag ? (
          <span
            className={`font-mono-num text-[10.5px] font-bold w-[18px] text-center ${
              isDark ? "text-[#6D86AB]" : "text-[#7E92B0]"
            }`}
          >
            {tag}
          </span>
        ) : (
          <span className={`w-1.5 h-1.5 rounded-full mr-1.5 ${isDark ? "bg-slate-700" : "bg-slate-300"}`} />
        )}
      </div>
    );
  }

  const strokeColor = highlighted
    ? isDark
      ? "#38BDF8"
      : "#165DFF"
    : isDark
      ? "#3B68A8"
      : "#2B6EF6";

  const dotColor =
    position === "top"
      ? isDark
        ? "#38BDF8"
        : "#165DFF"
      : isDark
        ? "#2DD4BF"
        : "#0891B2";

  const labelText = tag ?? (position === "top" ? "M" : "N");
  const labelClass =
    position === "top"
      ? "text-[#165DFF] dark:text-[#38BDF8]"
      : "text-[#0891B2] dark:text-[#2DD4BF]";

  return (
    <div
      className="w-[46px] self-stretch shrink-0 relative flex items-center justify-end pr-1 select-none"
      title={title}
    >
      {/* 跨行无缝圆角折线（仅拉伸直线与圆角拐点，不拉伸圆点） */}
      <svg
        viewBox="0 0 26 36"
        preserveAspectRatio="none"
        className="absolute inset-y-0 left-0 w-[26px] h-full block overflow-visible pointer-events-none"
        aria-hidden="true"
      >
        {position === "top" ? (
          <path
            d="M 8 36.5 L 8 21 Q 8 18 11 18 L 21 18"
            fill="none"
            stroke={strokeColor}
            strokeWidth="2"
            strokeLinecap="round"
            vectorEffect="non-scaling-stroke"
          />
        ) : (
          <path
            d="M 8 -0.5 L 8 15 Q 8 18 11 18 L 21 18"
            fill="none"
            stroke={strokeColor}
            strokeWidth="2"
            strokeLinecap="round"
            vectorEffect="non-scaling-stroke"
          />
        )}
      </svg>

      {/* 独立正圆端点（永不变形） */}
      <span
        className="absolute left-[18px] top-1/2 -translate-y-1/2 w-[6.5px] h-[6.5px] rounded-full pointer-events-none"
        style={{ backgroundColor: dotColor }}
        aria-hidden="true"
      />

      {/* M / N 极性标识 */}
      <span className={`font-mono-num text-[11px] font-bold w-[18px] text-center ${labelClass}`}>
        {labelText}
      </span>
    </div>
  );
};
