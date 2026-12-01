export type FaultRecord = {
  record_id: string;
  line_id?: string | null;
  occurred_at: string;
  line: string;
  fault_type: string;
  distance_a_km: number | null;
  distance_b_km?: number | null;
  confidence: number | null;
  status: string;
  review_revision: number;
  review_note: string;
  wave_file_ids?: unknown;
};

export type WaveRecord = {
  fault_sample_index?: number | null;
  wave_number?: string;
  line_id?: string | number | null;
  line_name?: string | null;
  parameter_binding?: string;
  wave_id: string;
  device_id: string;
  wave_kind: string;
  encoding: string;
  sample_count: number;
  sample_rate_hz: number | null;
  integrity: string;
  channel_count: number;
  sample_rate_source?: string;
  received_at?: string;
};

export type WaveDetail = WaveRecord & {
  gps_valid: boolean;
  clock_text: string | null;
  pack_status: string | null;
  profile?: string;
};

export type PageResult<T> = {
  records: T[];
  total: number;
  offset: number;
  limit: number;
};

export type WindowBin = {
  start_index: number;
  end_index_exclusive: number;
  min: number;
  max: number;
  min_index: number;
  max_index: number;
};

export type WindowPlot = {
  start_sample: number;
  end_sample_exclusive: number;
  sample_rate_hz: number | null;
  bins: WindowBin[];
  unit: string;
  mode: string;
};
