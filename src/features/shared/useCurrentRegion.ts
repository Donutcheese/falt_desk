import { useEffect, useMemo, useState } from "react";
import { listRegions, readRuntimeDatabase, type RegionItem } from "../../api/regionalDatabases.ts";
import { subscribeDatabase } from "../../runtime/databaseContext.ts";
import { useAppSession } from "../../state/index.ts";
import { provinceLabel, provinceOf, type Province } from "./province.ts";

export type CurrentRegion = {
  /** 当前运行库记录；未登录或接口失败为 null。 */
  region: RegionItem | null;
  /** 从库名/code 认出的省份；认不出为 null。 */
  province: Province | null;
  /** 省份名，认不出时退回库名，再退回「未选库」。 */
  label: string;
  /** 首次读回完成（含失败）。 */
  ready: boolean;
};

/**
 * 当前运行地区库 + 省份。
 *
 * 首页省份胶囊与天气都按它来：库切到哪个省，显示和天气就跟到哪个省。
 * 订阅 databaseContext，切库后自动刷新。
 */
export function useCurrentRegion(): CurrentRegion {
  const { token, apiBaseUrl } = useAppSession();
  const [region, setRegion] = useState<RegionItem | null>(null);
  const [ready, setReady] = useState(false);

  useEffect(() => {
    if (!token) {
      setRegion(null);
      setReady(true);
      return;
    }
    let disposed = false;
    async function refresh() {
      try {
        const [active, regions] = await Promise.all([readRuntimeDatabase(apiBaseUrl), listRegions(apiBaseUrl)]);
        if (disposed) return;
        const databaseId = (active.body as { database_id?: string | null }).database_id;
        const items = regions.status === 200 ? ((regions.body as { items?: RegionItem[] }).items ?? []) : [];
        setRegion(items.find((item) => item.database_id === databaseId) ?? null);
      } catch {
        if (!disposed) setRegion(null);
      } finally {
        if (!disposed) setReady(true);
      }
    }
    void refresh();
    const unsubscribe = subscribeDatabase(() => {
      void refresh();
    });
    return () => {
      disposed = true;
      unsubscribe();
    };
  }, [token, apiBaseUrl]);

  const province = useMemo(() => provinceOf(region), [region]);

  return { region, province, label: provinceLabel(region), ready };
}
