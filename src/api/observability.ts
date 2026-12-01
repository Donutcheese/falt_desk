/**
 * 需求①「外部监控接入」的产品化说明：把平台的 Prometheus 端点、配套文件、
 * 校验命令讲清楚，让能力在界面里可发现（不用翻代码或问运维）。
 *
 * 这里全是静态事实，不发请求：
 * - 端点本身需要 `ops.manage`，面板不代替认证，只告诉人「去哪抓、抓什么」；
 * - 指标条数与分组改动时必须同步本文件与 `scripts/observability/check-exposition.py`
 *   的 `EXPECTED_METRICS`，否则自检会报不一致（这是故意的：防止文档漂移）。
 */

export const OBSERVABILITY_CALIBER =
  "平台只对外开一个给监控系统抓取的取数地址：指标要留多久、告警发给谁、多台机器怎么汇总，都由你自己的 Prometheus / Grafana / Alertmanager 负责；平台不存长期历史、不主动推送。";

export const OBSERVABILITY_ENDPOINT = "/api/v2/system/metrics/prometheus";

export const OBSERVABILITY_AUTH = "抓取时要带登录凭证（请求头 Authorization: Bearer <登录凭证>），所用账号需具备「运维管理」权限（ops.manage）";

export const OBSERVABILITY_SCRAPE_INTERVAL = "15 秒";

export const OBSERVABILITY_METRICS_COUNT = 34;

export const OBSERVABILITY_METRICS_BREAKDOWN = "28 个指标 + 6 个累计计数（重启归零，规则里要用 increase/rate）";

export const OBSERVABILITY_CHECK_COMMAND =
  "python database_gui/scripts/observability/check-exposition.py --token-file /etc/prometheus/fault-platform.token";

export interface ObservabilityAsset {
  key: string;
  name: string;
  path: string;
  purpose: string;
}

export const OBSERVABILITY_ASSETS: ObservabilityAsset[] = [
  {
    key: "scrape",
    name: "抓取配置",
    path: "scripts/observability/prometheus-scrape.yml",
    purpose: "每 15 秒抓取一次；带登录凭证认证；内网、公网两种地址都给了注释示例",
  },
  {
    key: "rules",
    name: "告警规则",
    path: "scripts/observability/alert-rules.yml",
    purpose: "18 条 PromQL 规则分 4 组，复写平台内可表达的判定，文件头注明差异",
  },
  {
    key: "dashboard",
    name: "Grafana 面板",
    path: "scripts/observability/grafana-dashboard.json",
    purpose: "uid fault-platform-ops：9 个数字卡 + 4 张时序图",
  },
  {
    key: "checker",
    name: "自检脚本",
    path: "scripts/observability/check-exposition.py",
    purpose: "逐个核对指标说明、类型与取值，并检查面板和规则里引用的指标是否真的存在",
  },
  {
    key: "readme",
    name: "接入说明",
    path: "scripts/observability/README.md",
    purpose: "三步接入、凭证最小权限、与平台内 14 条告警规则的关系、常见故障处理",
  },
];

export interface ObservabilityMetricGroup {
  key: string;
  label: string;
  metrics: string[];
}

export const OBSERVABILITY_METRIC_GROUPS: ObservabilityMetricGroup[] = [
  {
    key: "traffic",
    label: "请求与连接",
    metrics: [
      "fault_platform_guard_inflight",
      "fault_platform_guard_max_inflight",
      "fault_platform_connections_active",
      "fault_platform_connections_max",
      "fault_platform_db_pool_size",
      "fault_platform_db_pool_max",
    ],
  },
  {
    key: "ingest",
    label: "入库与质量",
    metrics: [
      "fault_platform_latency_upload_p95_ms",
      "fault_platform_latency_process_p95_ms",
      "fault_platform_waves_ingested_window",
      "fault_platform_quarantine_pending",
      "fault_platform_ingest_quality_ratio",
    ],
  },
  {
    key: "devices",
    label: "装置三态",
    metrics: [
      "fault_platform_devices_total",
      "fault_platform_devices_online",
      "fault_platform_devices_offline",
      "fault_platform_devices_unknown",
    ],
  },
  {
    key: "jobs",
    label: "任务与队列",
    metrics: [
      "fault_platform_jobs_total",
      "fault_platform_jobs_running",
      "fault_platform_jobs_pruned_total",
    ],
  },
  {
    key: "process",
    label: "进程与内存",
    metrics: [
      "fault_platform_process_rss_mb",
      "fault_platform_process_peak_rss_mb",
      "fault_platform_process_handles",
    ],
  },
  {
    key: "guard",
    label: "护栏计数",
    metrics: [
      "fault_platform_guard_timeout_total",
      "fault_platform_guard_rejected_total",
      "fault_platform_guard_rate_limited_total",
      "fault_platform_guard_login_lockouts_total",
      "fault_platform_connections_rejected_total",
    ],
  },
];

export const OBSERVABILITY_LIMITS: string[] = [
  "平台内采样历史默认只留 7 天；长期留存、趋势对比由 Prometheus 负责。",
  "不提供匿名公开地址：抓取必须带登录凭证，指标不对外公开。",
  "只由监控系统来拉（pull），平台不主动推（push）；反过来要平台推，需自行加 Prometheus Agent Mode 或 remote-write。",
  "公网访问要先做 nginx 加密（TLS）并只开 443，抓取请求会按 X-Forwarded-For 记来源，计入限流与审计。",
];

export function observabilityHeadline(metricCount = OBSERVABILITY_METRICS_COUNT): string {
  return `可供抓取的指标 ${metricCount} 条；建议每 ${OBSERVABILITY_SCRAPE_INTERVAL}抓一次；历史留存与告警通知由你自己的监控系统负责。`;
}

export function observabilityMetricSummary(): string {
  return `${OBSERVABILITY_METRICS_COUNT} 条指标（${OBSERVABILITY_METRICS_BREAKDOWN}），分 ${OBSERVABILITY_METRIC_GROUPS.length} 组展示。`;
}
