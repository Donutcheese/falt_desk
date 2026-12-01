import { PageState } from "../shared/PageState";

/** UI-31：前端静态审查入口说明（非 P7 交接包）。 */
export function Ui31AuditBanner() {
  return (
    <PageState region="shell.toast" state="real">
      <p className="small-label long-zh">
        UI-31：features 内无 mock 回退、无假任务进度；未接线能力以 PageState <span className="mono">failed</span> /{" "}
        <span className="mono">reason=blocked_dependency</span> 展示。F01–F34 逐项映射见{" "}
        <span className="mono">database_gui/docs/design/f01-f34-front-map.md</span> 与 PR #87 描述。
      </p>
    </PageState>
  );
}
