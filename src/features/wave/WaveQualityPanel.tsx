import { useCallback, useEffect, useState } from "react";
import {
  flagText,
  policyText,
  qualityAbsenceText,
  qualitySummary,
  verdictText,
  type WaveQualityReport,
} from "../../api/waveQuality.ts";
import { useAppSession } from "../../state/index.ts";
import { PageState } from "../shared/PageState";

type Props = {
  waveId: string | null;
};

/**
 * docx 段 45：选中波形的预处理标记。
 *
 * 这里只展示后端入库时记下的结论，不在前端重算阈值：现场核对要以入库那一刻的口径为准。
 * 没有标记的旧数据按「没有标记」显示，不显示成「正常」。
 */
export function WaveQualityPanel({ waveId }: Props) {
  const { token, fetchJson, can } = useAppSession();
  const authToken = token ?? "";
  const [report, setReport] = useState<WaveQualityReport | null>(null);
  const [state, setState] = useState<"loading" | "real" | "empty" | "error">("empty");
  const [absence, setAbsence] = useState<string | null>(null);
  const canRead = can("waves.read");

  const load = useCallback(async () => {
    if (!waveId || !authToken || !canRead) {
      setReport(null);
      setAbsence(null);
      setState("empty");
      return;
    }
    setState("loading");
    const result = await fetchJson<WaveQualityReport>(
      `/api/v2/waves/${encodeURIComponent(waveId)}/quality`,
      authToken,
    );
    if (!result.ok) {
      setReport(null);
      setAbsence(qualityAbsenceText(result.failure.code));
      setState("error");
      return;
    }
    setReport(result.data);
    setAbsence(null);
    setState("real");
  }, [authToken, canRead, fetchJson, waveId]);

  useEffect(() => {
    void load();
  }, [load]);

  const tone = report?.verdict === "ok" ? "success" : report?.verdict === "suspect" ? "warning" : "danger";

  return (
    <section className="panel" data-region="wave.quality">
      <h2>预处理标记</h2>
      <details className="operator-help"><summary>操作说明</summary><p className="small-label">
        极值超限点按满量程钳位但不删样点（删点会破坏首波时序）；空样点与样点数不足的帧不进正式表，
        转异常留存。饱和、长零段、非零占比过低只打标记不改数据。
      </p></details>
      <PageState
        region="wave.quality.report"
        state={!waveId ? "empty" : state}
        reason={!waveId ? "no_selection" : undefined}
        title={
          !waveId
            ? "先在波形列表里选一条波形"
            : state === "error"
              ? (absence ?? undefined)
              : undefined
        }
        detail={
          !waveId
            ? "预处理标记按波形逐条记录：选中后显示极值钳位点数、异常标记与当时生效的门限。"
            : undefined
        }
        actions={state === "error" ? <button type="button" onClick={() => void load()}>重试</button> : null}
      >
        {report ? (
          <>
            <p data-region="wave.quality.verdict" data-verdict={report.verdict}>
              <span className={`badge ${tone}`}>{verdictText(report.verdict)}</span>{" "}
              {qualitySummary(report)}
            </p>
            <ul data-region="wave.quality.flags">
              {report.flags.length === 0 ? (
                <li>无异常标记</li>
              ) : (
                report.flags.map((flag) => (
                  <li key={flag} data-flag={flag}>
                    {flagText(flag)}
                  </li>
                ))
              )}
            </ul>
            <p className="small-label" data-region="wave.quality.policy">
              入库判定门限：{policyText(report.policy)}
            </p>
          </>
        ) : null}
      </PageState>
    </section>
  );
}
