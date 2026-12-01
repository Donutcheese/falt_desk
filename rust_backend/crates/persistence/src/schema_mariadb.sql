-- MariaDB 11.4：InnoDB、UTF-8，与 SQLite 业务字段保持一致。

CREATE TABLE IF NOT EXISTS meta (`key` VARCHAR(191) PRIMARY KEY, value LONGTEXT NOT NULL) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS users (
  id BIGINT PRIMARY KEY AUTO_INCREMENT,
  username VARCHAR(191) NOT NULL UNIQUE,
  password_hash LONGTEXT NOT NULL,
  role LONGTEXT NOT NULL,
  disabled BIGINT NOT NULL DEFAULT 0
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS sessions (
  token_hash VARCHAR(191) PRIMARY KEY,
  user_id BIGINT NOT NULL,
  expires_at LONGTEXT NOT NULL,
  revoked BIGINT NOT NULL DEFAULT 0
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS audit_logs (
  id BIGINT PRIMARY KEY AUTO_INCREMENT,
  occurred_at VARCHAR(191) NOT NULL,
  subject LONGTEXT NOT NULL,
  display_actor LONGTEXT,
  action LONGTEXT NOT NULL,
  resource_type LONGTEXT,
  resource_id LONGTEXT,
  outcome LONGTEXT NOT NULL,
  detail LONGTEXT,
  client_ip LONGTEXT
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_audit_occurred ON audit_logs(occurred_at, id);
CREATE TABLE IF NOT EXISTS fault_records (
  record_id VARCHAR(191) PRIMARY KEY,
  occurred_at VARCHAR(191) NOT NULL,
  line LONGTEXT NOT NULL,
  line_id LONGTEXT,
  fault_type LONGTEXT NOT NULL,
  distance_km DOUBLE,
  distance_a_km DOUBLE,
  distance_b_km DOUBLE,
  confidence DOUBLE,
  status LONGTEXT NOT NULL,
  review_note LONGTEXT NOT NULL DEFAULT '',
  review_revision BIGINT NOT NULL DEFAULT 0,
  wave_file_ids LONGTEXT NOT NULL DEFAULT '{}'
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_fault_occurred ON fault_records(occurred_at, record_id);
-- docx 段 235：线路ID / 故障类型 / 状态 与时间组合，支撑故障记录的条件查询。
CREATE INDEX IF NOT EXISTS idx_fault_line_occurred ON fault_records(line_id(64), occurred_at);
CREATE INDEX IF NOT EXISTS idx_fault_type_occurred ON fault_records(fault_type(32), occurred_at);
CREATE INDEX IF NOT EXISTS idx_fault_status_occurred ON fault_records(status(16), occurred_at);
CREATE TABLE IF NOT EXISTS generic_records (
  table_id VARCHAR(191) NOT NULL,
  record_key VARCHAR(191) NOT NULL,
  body LONGTEXT NOT NULL,
  PRIMARY KEY (table_id, record_key)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS waves (
  wave_id VARCHAR(191) PRIMARY KEY,
  device_id LONGTEXT NOT NULL,
  packet_type BIGINT NOT NULL,
  wave_kind LONGTEXT NOT NULL,
  profile LONGTEXT NOT NULL,
  encoding LONGTEXT NOT NULL,
  channel_count BIGINT NOT NULL,
  sample_count BIGINT NOT NULL,
  sample_rate_hz DOUBLE,
  sample_rate_source LONGTEXT NOT NULL,
  ratio_u32 BIGINT,
  gps_valid BIGINT NOT NULL,
  clock_text LONGTEXT,
  integrity LONGTEXT NOT NULL,
  pack_status LONGTEXT,
  raw_digest LONGTEXT NOT NULL,
  samples_json LONGTEXT NOT NULL,
  received_at VARCHAR(191) NOT NULL,
  idempotency_key VARCHAR(191) UNIQUE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_waves_received ON waves(received_at, wave_id);
-- docx 段 235：终端ID / 报文类型 与时间组合；device_id 是 LONGTEXT，只能用前缀索引。
CREATE INDEX IF NOT EXISTS idx_waves_device_received ON waves(device_id(64), received_at);
CREATE INDEX IF NOT EXISTS idx_waves_packet_received ON waves(packet_type, received_at);-- docx 段 45：初步数据预处理的标记结果（极值钳位、饱和、长零段、无信号），随波形入库。
CREATE TABLE IF NOT EXISTS wave_quality (
  wave_id VARCHAR(191) PRIMARY KEY,
  checked BIGINT NOT NULL,
  clamped BIGINT NOT NULL,
  saturated BIGINT NOT NULL,
  zero_run_max BIGINT NOT NULL,
  nonzero_ratio DOUBLE NOT NULL,
  verdict VARCHAR(16) NOT NULL,
  flags_json LONGTEXT NOT NULL,
  policy_json LONGTEXT NOT NULL,
  created_at VARCHAR(64) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_wave_quality_verdict ON wave_quality(verdict, created_at);
-- docx 段 79：自定义报文解析规则（不同型号采集终端的私有报文按规则抽字段）。
CREATE TABLE IF NOT EXISTS parse_rules (
  name VARCHAR(64) PRIMARY KEY,
  enabled BIGINT NOT NULL,
  priority BIGINT NOT NULL,
  spec_json LONGTEXT NOT NULL,
  description LONGTEXT,
  updated_at VARCHAR(64) NOT NULL,
  updated_by VARCHAR(128) NOT NULL DEFAULT ''
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_parse_rules_order ON parse_rules(priority, name);
-- 抽取结果与原始帧一起留档，便于与装置报文逐字节核对。
CREATE TABLE IF NOT EXISTS parse_rule_hits (
  hit_id VARCHAR(64) PRIMARY KEY,
  rule_name VARCHAR(64) NOT NULL,
  device_id VARCHAR(128),
  frame_type BIGINT,
  packet_type BIGINT,
  frame_len BIGINT NOT NULL,
  raw_hex LONGTEXT NOT NULL,
  values_json LONGTEXT NOT NULL,
  warnings_json LONGTEXT NOT NULL,
  observed_at VARCHAR(64) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_parse_rule_hits_observed ON parse_rule_hits(observed_at, rule_name);
CREATE TABLE IF NOT EXISTS alarms (
  id BIGINT PRIMARY KEY AUTO_INCREMENT,
  title LONGTEXT NOT NULL,
  status LONGTEXT NOT NULL,
  detail LONGTEXT NOT NULL DEFAULT '',
  revision BIGINT NOT NULL DEFAULT 0
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS alarm_records (
  id BIGINT PRIMARY KEY AUTO_INCREMENT,
  occurred_at VARCHAR(191) NOT NULL,
  last_seen_at VARCHAR(191) NOT NULL,
  level VARCHAR(32) NOT NULL,
  category VARCHAR(191) NOT NULL DEFAULT '',
  title LONGTEXT NOT NULL,
  content LONGTEXT NOT NULL DEFAULT '',
  line_id VARCHAR(191),
  line_name LONGTEXT,
  device_id VARCHAR(191),
  source VARCHAR(64) NOT NULL DEFAULT 'manual',
  status VARCHAR(32) NOT NULL DEFAULT 'active',
  silenced_until VARCHAR(191),
  recovered BIGINT NOT NULL DEFAULT 0,
  recovered_at VARCHAR(191),
  handled_by VARCHAR(191),
  handled_at VARCHAR(191),
  handling_note LONGTEXT NOT NULL DEFAULT '',
  dedup_key VARCHAR(191) UNIQUE,
  source_key VARCHAR(191),
  revision BIGINT NOT NULL DEFAULT 0
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_alarm_occurred ON alarm_records(occurred_at, id);
CREATE INDEX IF NOT EXISTS idx_alarm_level_status ON alarm_records(level, status);
CREATE INDEX IF NOT EXISTS idx_alarm_line_occurred ON alarm_records(line_id, occurred_at);
CREATE INDEX IF NOT EXISTS idx_alarm_device_occurred ON alarm_records(device_id, occurred_at);
CREATE TABLE IF NOT EXISTS alarm_policies (
  category VARCHAR(191) PRIMARY KEY,
  level VARCHAR(32),
  threshold_value DOUBLE,
  delay_seconds BIGINT NOT NULL DEFAULT 0,
  silence_seconds BIGINT NOT NULL DEFAULT 0,
  enabled BIGINT NOT NULL DEFAULT 1,
  note LONGTEXT NOT NULL DEFAULT '',
  revision BIGINT NOT NULL DEFAULT 0,
  updated_at VARCHAR(191) NOT NULL,
  updated_by VARCHAR(191) NOT NULL DEFAULT ''
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS alarm_pending (
  category VARCHAR(191) NOT NULL,
  source_key VARCHAR(191) NOT NULL,
  first_seen_at VARCHAR(191) NOT NULL,
  last_seen_at VARCHAR(191) NOT NULL,
  level VARCHAR(32) NOT NULL,
  report_count BIGINT NOT NULL DEFAULT 1,
  PRIMARY KEY (category, source_key)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS notifications (
  id BIGINT PRIMARY KEY AUTO_INCREMENT,
  target LONGTEXT NOT NULL,
  payload LONGTEXT NOT NULL,
  status LONGTEXT NOT NULL,
  attempt BIGINT NOT NULL DEFAULT 0,
  last_error LONGTEXT,
  channel VARCHAR(32) NOT NULL DEFAULT 'web_http'
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS topology_versions (
  version BIGINT PRIMARY KEY,
  body LONGTEXT NOT NULL,
  created_at LONGTEXT NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS jobs (
  job_id VARCHAR(191) PRIMARY KEY,
  kind LONGTEXT NOT NULL,
  status LONGTEXT NOT NULL,
  request_json LONGTEXT NOT NULL,
  result_json LONGTEXT,
  idempotency_key VARCHAR(191),
  created_at LONGTEXT NOT NULL,
  started_at LONGTEXT,
  finished_at LONGTEXT,
  reason LONGTEXT,
  progress INT NOT NULL DEFAULT 0
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS events (
  id BIGINT PRIMARY KEY AUTO_INCREMENT,
  `cursor` VARCHAR(191) NOT NULL UNIQUE,
  event_type LONGTEXT NOT NULL,
  occurred_at VARCHAR(191) NOT NULL,
  entity_id LONGTEXT NOT NULL,
  revision BIGINT NOT NULL,
  payload LONGTEXT NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS backups (
  id VARCHAR(191) PRIMARY KEY,
  path LONGTEXT NOT NULL,
  digest LONGTEXT NOT NULL,
  created_at LONGTEXT NOT NULL,
  note LONGTEXT NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS param_versions (
  id BIGINT PRIMARY KEY AUTO_INCREMENT,
  table_id VARCHAR(191) NOT NULL,
  record_key VARCHAR(191) NOT NULL,
  version BIGINT NOT NULL,
  action LONGTEXT NOT NULL,
  snapshot LONGTEXT NOT NULL,
  actor LONGTEXT NOT NULL,
  created_at LONGTEXT NOT NULL,
  UNIQUE KEY uq_param_version (table_id, record_key, version)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- docx 817 §4.3 自动组包：按线路 × 时间窗聚合的离散数据包。
CREATE TABLE IF NOT EXISTS wave_packets (
  packet_id VARCHAR(64) NOT NULL,
  pack_key VARCHAR(191) NOT NULL,
  line_id VARCHAR(64),
  line_name VARCHAR(191),
  window_start VARCHAR(64) NOT NULL,
  window_end VARCHAR(64) NOT NULL,
  window_ms BIGINT NOT NULL,
  device_count BIGINT NOT NULL,
  wave_count BIGINT NOT NULL,
  wave_ids LONGTEXT NOT NULL,
  status VARCHAR(32) NOT NULL,
  job_id VARCHAR(64),
  created_at VARCHAR(64) NOT NULL,
  updated_at VARCHAR(64) NOT NULL,
  PRIMARY KEY (packet_id),
  UNIQUE KEY uq_wave_packet_key (pack_key),
  KEY idx_wave_packet_status (status, window_start)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE INDEX IF NOT EXISTS idx_wave_packet_line_window ON wave_packets(line_id, window_start);

-- docx 817 段 48：未完成配对组包的故障数据在 24 小时后弹出 FIFO 的留痕。
CREATE TABLE IF NOT EXISTS pairing_evictions (
  wave_id VARCHAR(64) NOT NULL,
  device_id VARCHAR(64) NOT NULL,
  line_id VARCHAR(64),
  line_name VARCHAR(191),
  received_at VARCHAR(64) NOT NULL,
  waited_seconds BIGINT NOT NULL,
  evicted_at VARCHAR(64) NOT NULL,
  reason VARCHAR(191) NOT NULL,
  requeued_at VARCHAR(64),
  requeued_by VARCHAR(191),
  PRIMARY KEY (wave_id),
  KEY idx_pairing_evictions_evicted (evicted_at)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;

-- docx 817 §4.3 数据修正：环境参数修正与设备误差修正的配置。
CREATE TABLE IF NOT EXISTS correction_profiles (
  correction_id VARCHAR(64) NOT NULL,
  scope VARCHAR(16) NOT NULL,
  target_id VARCHAR(191) NOT NULL,
  temperature_c DOUBLE,
  wave_speed_factor DOUBLE,
  amplitude_gain DOUBLE,
  amplitude_offset DOUBLE,
  source VARCHAR(32) NOT NULL DEFAULT 'manual',
  note LONGTEXT NOT NULL,
  updated_at VARCHAR(64) NOT NULL,
  updated_by VARCHAR(191) NOT NULL,
  PRIMARY KEY (correction_id),
  UNIQUE KEY uq_correction_target (scope, target_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;

CREATE TABLE IF NOT EXISTS audit_chain (
  entry_id BIGINT PRIMARY KEY,
  prev_hash VARCHAR(64) NOT NULL,
  entry_hash VARCHAR(64) NOT NULL,
  created_at VARCHAR(64) NOT NULL
);

CREATE TABLE IF NOT EXISTS audit_archives (
  archive_id VARCHAR(64) PRIMARY KEY,
  before_at VARCHAR(64) NOT NULL,
  from_id BIGINT NOT NULL,
  to_id BIGINT NOT NULL,
  row_count BIGINT NOT NULL,
  checksum VARCHAR(64) NOT NULL,
  first_prev_hash VARCHAR(64) NOT NULL,
  last_entry_hash VARCHAR(64) NOT NULL,
  created_at VARCHAR(64) NOT NULL,
  created_by VARCHAR(191) NOT NULL
);

CREATE TABLE IF NOT EXISTS audit_archive_rows (
  archive_id VARCHAR(64) NOT NULL,
  id BIGINT NOT NULL,
  prev_hash VARCHAR(64) NOT NULL,
  entry_hash VARCHAR(64) NOT NULL,
  occurred_at VARCHAR(191) NOT NULL,
  subject LONGTEXT NOT NULL,
  display_actor LONGTEXT,
  action LONGTEXT NOT NULL,
  resource_type LONGTEXT,
  resource_id LONGTEXT,
  outcome LONGTEXT NOT NULL,
  detail LONGTEXT,
  client_ip LONGTEXT,
  KEY idx_audit_archive_rows (archive_id, id)
);
CREATE TABLE IF NOT EXISTS line_towers (
  line_id VARCHAR(191) NOT NULL,
  tower_no BIGINT NOT NULL,
  name VARCHAR(191) NOT NULL DEFAULT '',
  distance_km DOUBLE NOT NULL,
  updated_at VARCHAR(64) NOT NULL,
  PRIMARY KEY (line_id, tower_no)
);

CREATE TABLE IF NOT EXISTS fault_spans (
  record_id VARCHAR(64) PRIMARY KEY,
  line_id VARCHAR(191) NOT NULL,
  from_tower BIGINT,
  to_tower BIGINT,
  from_distance_km DOUBLE,
  to_distance_km DOUBLE,
  offset_km DOUBLE,
  span_km DOUBLE,
  label VARCHAR(191) NOT NULL DEFAULT '',
  computed_at VARCHAR(64) NOT NULL
);

CREATE TABLE IF NOT EXISTS fault_type_judgements (
  record_id VARCHAR(64) PRIMARY KEY,
  label VARCHAR(96) NOT NULL,
  code VARCHAR(64) NOT NULL,
  source VARCHAR(32) NOT NULL,
  confidence DOUBLE NOT NULL,
  evidence_json LONGTEXT NOT NULL,
  created_at VARCHAR(64) NOT NULL
);

CREATE TABLE IF NOT EXISTS compute_batches (
  batch_id VARCHAR(64) PRIMARY KEY,
  window_ms BIGINT NOT NULL,
  status VARCHAR(32) NOT NULL,
  total INT NOT NULL,
  ready INT NOT NULL,
  paused INT NOT NULL,
  diagnose INT NOT NULL DEFAULT 1,
  diagnosed INT NOT NULL DEFAULT 0,
  diagnosis_failed INT NOT NULL DEFAULT 0,
  created_by VARCHAR(96) NOT NULL,
  created_at VARCHAR(64) NOT NULL,
  finished_at VARCHAR(64)
);
CREATE INDEX IF NOT EXISTS idx_compute_batch_created ON compute_batches(created_at);
CREATE TABLE IF NOT EXISTS compute_batch_items (
  batch_id VARCHAR(64) NOT NULL,
  line_id VARCHAR(191) NOT NULL,
  line_name VARCHAR(191),
  packet_id VARCHAR(64),
  wave_count INT NOT NULL,
  status VARCHAR(32) NOT NULL,
  reason VARCHAR(96),
  message VARCHAR(512),
  diagnosis LONGTEXT,
  PRIMARY KEY (batch_id, line_id)
);
CREATE TABLE IF NOT EXISTS ingest_quarantine (
  quarantine_id VARCHAR(64) NOT NULL,
  device_id VARCHAR(191) NOT NULL,
  packet_type INT NOT NULL,
  reason VARCHAR(96) NOT NULL,
  detail VARCHAR(512) NOT NULL,
  sample_count BIGINT NOT NULL,
  sample_rate_hz DOUBLE,
  samples_json LONGTEXT NOT NULL,
  idempotency_key VARCHAR(191),
  created_at VARCHAR(64) NOT NULL,
  status VARCHAR(32) NOT NULL DEFAULT 'pending',
  PRIMARY KEY (quarantine_id)
);
CREATE INDEX IF NOT EXISTS idx_ingest_quarantine_created ON ingest_quarantine(created_at);
CREATE TABLE IF NOT EXISTS ingest_quarantine_resolutions (
  quarantine_id VARCHAR(64) NOT NULL,
  action VARCHAR(32) NOT NULL,
  actor VARCHAR(191) NOT NULL,
  note VARCHAR(512),
  wave_id VARCHAR(64),
  created_at VARCHAR(64) NOT NULL,
  PRIMARY KEY (quarantine_id)
);
CREATE INDEX IF NOT EXISTS idx_ingest_quarantine_resolutions_created ON ingest_quarantine_resolutions(created_at);
CREATE TABLE IF NOT EXISTS link_comm_logs (
  log_id VARCHAR(64) NOT NULL,
  link_id VARCHAR(191) NOT NULL,
  device_id VARCHAR(191),
  transport VARCHAR(32) NOT NULL,
  event VARCHAR(48) NOT NULL,
  phase VARCHAR(32),
  reason VARCHAR(191),
  detail VARCHAR(1024),
  occurred_at VARCHAR(64) NOT NULL,
  recorded_at VARCHAR(64) NOT NULL,
  PRIMARY KEY (log_id)
);
CREATE INDEX IF NOT EXISTS idx_link_comm_logs_occurred ON link_comm_logs(occurred_at);
CREATE INDEX IF NOT EXISTS idx_link_comm_logs_link ON link_comm_logs(link_id, occurred_at);
-- docx 817 段 39：装置上送的线路电流、电池状态、设备状态进实时库（每台装置一行，保留最新一次上报）。
CREATE TABLE IF NOT EXISTS device_working_status (
  device_id VARCHAR(191) NOT NULL,
  clock_text VARCHAR(64) NOT NULL,
  power_source BIGINT NOT NULL,
  battery_mv BIGINT NOT NULL,
  temperature_c BIGINT NOT NULL,
  current_a BIGINT NOT NULL,
  record_count BIGINT NOT NULL,
  updated_at VARCHAR(64) NOT NULL,
  PRIMARY KEY (device_id),
  KEY idx_device_working_status_updated (updated_at)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- 需求④：设备在线状态事实表（心跳/工况/波形入库都会刷新；阈值由 API 按配置算）。
CREATE TABLE IF NOT EXISTS device_presence (
  device_id VARCHAR(191) NOT NULL,
  last_seen_at VARCHAR(64) NOT NULL,
  last_evidence VARCHAR(64) NOT NULL,
  protocol VARCHAR(191),
  updated_at VARCHAR(64) NOT NULL,
  PRIMARY KEY (device_id),
  KEY idx_device_presence_seen (last_seen_at)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS retention_policies (
  table_name VARCHAR(64) NOT NULL,
  hot_days BIGINT NOT NULL,
  enabled BIGINT NOT NULL,
  updated_at VARCHAR(64) NOT NULL,
  updated_by VARCHAR(191) NOT NULL DEFAULT '',
  PRIMARY KEY (table_name)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS cold_archives (
  archive_id VARCHAR(64) NOT NULL,
  table_name VARCHAR(64) NOT NULL,
  cutoff_at VARCHAR(64) NOT NULL,
  row_count BIGINT NOT NULL,
  checksum VARCHAR(64) NOT NULL,
  payload LONGTEXT NOT NULL,
  created_at VARCHAR(64) NOT NULL,
  created_by VARCHAR(191) NOT NULL,
  PRIMARY KEY (archive_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_cold_archives_table ON cold_archives(table_name, created_at);
CREATE TABLE IF NOT EXISTS cold_archive_restores (
  restore_id VARCHAR(64) NOT NULL,
  archive_id VARCHAR(64) NOT NULL,
  table_name VARCHAR(64) NOT NULL,
  row_count BIGINT NOT NULL,
  restored BIGINT NOT NULL,
  skipped BIGINT NOT NULL,
  checksum VARCHAR(64) NOT NULL,
  created_at VARCHAR(64) NOT NULL,
  created_by VARCHAR(191) NOT NULL,
  PRIMARY KEY (restore_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX IF NOT EXISTS idx_cold_archive_restores_archive ON cold_archive_restores(archive_id, created_at);
-- docx 段 13/237「双机主从 / 主备切换」：单行租约表，多实例通过条件 UPDATE 争抢同一行。
CREATE TABLE IF NOT EXISTS ha_lease (
  lease_id VARCHAR(32) NOT NULL,
  holder_node VARCHAR(191) NULL,
  epoch BIGINT NOT NULL DEFAULT 0,
  heartbeat_ms BIGINT NOT NULL DEFAULT 0,
  promoted_ms BIGINT NOT NULL DEFAULT 0,
  updated_ms BIGINT NOT NULL DEFAULT 0,
  PRIMARY KEY (lease_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
INSERT IGNORE INTO ha_lease(lease_id, holder_node, epoch, heartbeat_ms, promoted_ms, updated_ms)
  VALUES ('primary', NULL, 0, 0, 0, 0);

-- 需求①（工业级稳定性）：运行时指标时间序列，列与 SQLite 版一一对应（REAL → DOUBLE）。
CREATE TABLE IF NOT EXISTS metric_samples (
  id BIGINT NOT NULL AUTO_INCREMENT,
  sampled_at VARCHAR(32) NOT NULL,
  uptime_seconds BIGINT NOT NULL,
  inflight BIGINT NOT NULL,
  pool_size BIGINT NOT NULL,
  pool_idle BIGINT NOT NULL,
  pool_max BIGINT NOT NULL,
  faults_total BIGINT NULL,
  quarantine_pending BIGINT NULL,
  latency_upload_p95_ms DOUBLE NULL,
  latency_process_p95_ms DOUBLE NULL,
  timeout_total BIGINT NOT NULL,
  rejected_total BIGINT NOT NULL,
  rate_limited_total BIGINT NOT NULL,
  connections_active BIGINT NOT NULL,
  alerts_warn BIGINT NOT NULL,
  alerts_critical BIGINT NOT NULL,
  PRIMARY KEY (id),
  KEY idx_metric_samples_at (sampled_at, id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- 地区注册只放在管理库。数据库名由服务端生成，用户显示名不进入 DDL。
CREATE TABLE IF NOT EXISTS server_profiles (
  server_profile_id VARCHAR(191) PRIMARY KEY,
  code VARCHAR(191) NOT NULL,
  display_name VARCHAR(191) NOT NULL,
  host_label VARCHAR(191) NOT NULL,
  port BIGINT NOT NULL,
  init_credential_ref VARCHAR(191) NOT NULL,
  business_credential_ref VARCHAR(191) NOT NULL,
  enabled BIGINT NOT NULL DEFAULT 1,
  created_at VARCHAR(40) NOT NULL,
  updated_at VARCHAR(40) NOT NULL,
  UNIQUE KEY uq_server_profiles_code (code)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS regional_databases (
  database_id VARCHAR(191) PRIMARY KEY,
  code VARCHAR(64) NOT NULL,
  name VARCHAR(512) NOT NULL,
  server_profile_id VARCHAR(191) NOT NULL,
  database_name VARCHAR(64) NOT NULL,
  state VARCHAR(32) NOT NULL,
  config_revision BIGINT NOT NULL DEFAULT 1,
  is_default BIGINT NOT NULL DEFAULT 0,
  origin VARCHAR(32) NOT NULL,
  failure_code VARCHAR(64) NULL,
  failure_message VARCHAR(512) NULL,
  schema_revision VARCHAR(191) NULL,
  request_hash VARCHAR(64) NULL,
  idempotency_key VARCHAR(128) NULL,
  active_task_id VARCHAR(191) NULL,
  created_at VARCHAR(40) NOT NULL,
  updated_at VARCHAR(40) NOT NULL,
  UNIQUE KEY uq_regional_code (code),
  UNIQUE KEY uq_regional_database_name (database_name),
  UNIQUE KEY uq_regional_idempotency (idempotency_key)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS regional_database_tasks (
  task_id VARCHAR(191) PRIMARY KEY,
  database_id VARCHAR(191) NOT NULL,
  kind VARCHAR(32) NOT NULL,
  state VARCHAR(32) NOT NULL,
  idempotency_key VARCHAR(128) NULL,
  step VARCHAR(64) NULL,
  detail_code VARCHAR(64) NULL,
  detail_message VARCHAR(512) NULL,
  lease_until VARCHAR(40) NULL,
  lease_token VARCHAR(64) NULL,
  created_at VARCHAR(40) NOT NULL,
  updated_at VARCHAR(40) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS regional_provision_steps (
  step_id BIGINT NOT NULL AUTO_INCREMENT,
  database_id VARCHAR(191) NOT NULL,
  task_id VARCHAR(191) NOT NULL,
  step VARCHAR(64) NOT NULL,
  status VARCHAR(32) NOT NULL,
  message VARCHAR(512) NULL,
  created_at VARCHAR(40) NOT NULL,
  PRIMARY KEY (step_id),
  KEY idx_regional_steps_db (database_id, step_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS regional_database_grants (
  database_id VARCHAR(191) NOT NULL,
  subject VARCHAR(191) NOT NULL,
  access VARCHAR(32) NOT NULL,
  created_at VARCHAR(40) NOT NULL,
  PRIMARY KEY (database_id, subject)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS device_database_bindings (
  binding_id VARCHAR(191) PRIMARY KEY,
  device_identity VARCHAR(191) NOT NULL,
  database_id VARCHAR(191) NOT NULL,
  binding_version BIGINT NOT NULL,
  state VARCHAR(32) NOT NULL,
  active_identity VARCHAR(191) NULL,
  created_at VARCHAR(40) NOT NULL,
  updated_at VARCHAR(40) NOT NULL,
  UNIQUE KEY uq_device_binding_active (active_identity)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE IF NOT EXISTS ingest_routes (
  route_id VARCHAR(191) PRIMARY KEY,
  device_identity VARCHAR(191) NOT NULL,
  ingress_session VARCHAR(191) NULL,
  payload_identity VARCHAR(191) NOT NULL,
  database_id VARCHAR(191) NULL,
  binding_version BIGINT NOT NULL DEFAULT 0,
  state VARCHAR(32) NOT NULL,
  reason VARCHAR(512) NULL,
  payload_json MEDIUMTEXT NOT NULL,
  legacy_management BIGINT NOT NULL DEFAULT 0,
  created_at VARCHAR(40) NOT NULL,
  updated_at VARCHAR(40) NOT NULL,
  UNIQUE KEY uq_ingest_route_payload (device_identity, payload_identity)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
