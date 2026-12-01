/**
 * 省级地区库 → 省份识别。
 *
 * 后端建库契约（`database_gui/contracts/extensions/regional-field-v1.yaml` 的 CreateDatabaseRequest）
 * 只有 `code`/`name`/`purpose`，没有 province 字段，所以省份约定为：
 * - `code` 用省份拼音小写（`ningxia`、`hebei`…），可作为稳定主键；
 * - `name` 以中文省名开头（`宁夏 · 省级库`），便于人读。
 * 前端两边都认：先按 name 找省名，再按 code 拼音兜底。
 */

export type Province = {
  /** 中文省名，如「宁夏」。 */
  name: string;
  /** 省份拼音（小写），用于 code 约定。 */
  code: string;
  /** 省会/代表城市，天气按它取。 */
  capital: string;
  latitude: number;
  longitude: number;
};

export const PROVINCES: readonly Province[] = [
  { name: "北京", code: "beijing", capital: "北京", latitude: 39.9042, longitude: 116.4074 },
  { name: "天津", code: "tianjin", capital: "天津", latitude: 39.3434, longitude: 117.3616 },
  { name: "河北", code: "hebei", capital: "石家庄", latitude: 38.0428, longitude: 114.5149 },
  { name: "山西", code: "shanxi", capital: "太原", latitude: 37.8706, longitude: 112.5489 },
  { name: "内蒙古", code: "neimenggu", capital: "呼和浩特", latitude: 40.8426, longitude: 111.7492 },
  { name: "辽宁", code: "liaoning", capital: "沈阳", latitude: 41.8057, longitude: 123.4315 },
  { name: "吉林", code: "jilin", capital: "长春", latitude: 43.8171, longitude: 125.3235 },
  { name: "黑龙江", code: "heilongjiang", capital: "哈尔滨", latitude: 45.8038, longitude: 126.5349 },
  { name: "上海", code: "shanghai", capital: "上海", latitude: 31.2304, longitude: 121.4737 },
  { name: "江苏", code: "jiangsu", capital: "南京", latitude: 32.0603, longitude: 118.7969 },
  { name: "浙江", code: "zhejiang", capital: "杭州", latitude: 30.2741, longitude: 120.1551 },
  { name: "安徽", code: "anhui", capital: "合肥", latitude: 31.8206, longitude: 117.2272 },
  { name: "福建", code: "fujian", capital: "福州", latitude: 26.0745, longitude: 119.2965 },
  { name: "江西", code: "jiangxi", capital: "南昌", latitude: 28.682, longitude: 115.8579 },
  { name: "山东", code: "shandong", capital: "济南", latitude: 36.6512, longitude: 117.1201 },
  { name: "河南", code: "henan", capital: "郑州", latitude: 34.7466, longitude: 113.6254 },
  { name: "湖北", code: "hubei", capital: "武汉", latitude: 30.5928, longitude: 114.3055 },
  { name: "湖南", code: "hunan", capital: "长沙", latitude: 28.2282, longitude: 112.9388 },
  { name: "广东", code: "guangdong", capital: "广州", latitude: 23.1291, longitude: 113.2644 },
  { name: "广西", code: "guangxi", capital: "南宁", latitude: 22.817, longitude: 108.3665 },
  { name: "海南", code: "hainan", capital: "海口", latitude: 20.044, longitude: 110.1999 },
  { name: "重庆", code: "chongqing", capital: "重庆", latitude: 29.563, longitude: 106.5516 },
  { name: "四川", code: "sichuan", capital: "成都", latitude: 30.5728, longitude: 104.0668 },
  { name: "贵州", code: "guizhou", capital: "贵阳", latitude: 26.647, longitude: 106.6302 },
  { name: "云南", code: "yunnan", capital: "昆明", latitude: 25.0389, longitude: 102.7183 },
  { name: "西藏", code: "xizang", capital: "拉萨", latitude: 29.652, longitude: 91.1721 },
  { name: "陕西", code: "shaanxi", capital: "西安", latitude: 34.3416, longitude: 108.9398 },
  { name: "甘肃", code: "gansu", capital: "兰州", latitude: 36.0611, longitude: 103.8343 },
  { name: "青海", code: "qinghai", capital: "西宁", latitude: 36.6171, longitude: 101.7782 },
  { name: "宁夏", code: "ningxia", capital: "银川", latitude: 38.4872, longitude: 106.2309 },
  { name: "新疆", code: "xinjiang", capital: "乌鲁木齐", latitude: 43.8256, longitude: 87.6168 },
  { name: "台湾", code: "taiwan", capital: "台北", latitude: 25.033, longitude: 121.5654 },
  { name: "香港", code: "hongkong", capital: "香港", latitude: 22.3193, longitude: 114.1694 },
  { name: "澳门", code: "macao", capital: "澳门", latitude: 22.1987, longitude: 113.5439 },
];

export type RegionLike = { code?: string | null; name?: string | null };

/** 从地区库记录里认出省份；认不出返回 null（不瞎猜）。 */
export function provinceOf(region: RegionLike | null | undefined): Province | null {
  if (!region) return null;
  const name = (region.name ?? "").trim();
  const code = (region.code ?? "").trim().toLowerCase();
  if (name) {
    // 长名优先（内蒙古/黑龙江/新疆…），避免「河北」被「河」类误配。
    const byName = [...PROVINCES].sort((a, b) => b.name.length - a.name.length).find((p) => name.includes(p.name));
    if (byName) return byName;
  }
  if (code) {
    const byCode = PROVINCES.find((p) => p.code === code || code.startsWith(`${p.code}_`) || code.startsWith(`${p.code}-`));
    if (byCode) return byCode;
  }
  return null;
}

/** 省份展示名；识别不出时用库名兜底。 */
export function provinceLabel(region: RegionLike | null | undefined): string {
  const province = provinceOf(region);
  if (province) return province.name;
  const name = (region?.name ?? "").trim();
  return name || "未选库";
}
