// The parts of the daemon's answers this interface reads. Fields the daemon
// sends as null are figures it has not measured yet.

export type Role = "race" | "hoard";

export interface EngineStats {
  torrents: number;
  with_peers: number;
  upload_rate: number;
  download_rate: number;
  peers: number;
  seed_size: number | null;
}

export interface Engine {
  id: string;
  role: string;
  listening: boolean;
  stats: EngineStats;
  /** The two sides of the lifetime ratio, null until first measured. */
  figures: { ratio_uploaded: number | null; ratio_base: number | null };
}

export interface Status {
  version: string;
  uptime: number;
  engines: Engine[];
  day_uploaded: number;
  day_downloaded: number;
  baseline: { global_uploaded: number; global_downloaded: number };
  storage: {
    seeded_bytes: number | null;
    data_bytes: number | null;
    shared_bytes: number | null;
    missing_files: number | null;
  };
}

export interface RecordRow {
  label: string;
  value: number;
  unit: string;
  date: string;
}

export interface Records {
  records: RecordRow[];
  next_pib: number;
  next_eta_date?: string;
}

/** One point of /api/benchmark/range. */
export interface Sample {
  ts: number;
  race_upload_rate: number;
  hoard_upload_rate: number;
}

/** /api/benchmark/engines: the engines beyond `race` and `hoard`, by id. */
export type EngineSamples = Record<string, { ts: number; upload_rate: number }[]>;

export interface NetworkEngines {
  exits: string[];
}

export interface UpdateCheck {
  enabled: boolean;
  latest?: string;
  update_available?: boolean;
}

export interface Startup {
  ready: boolean;
  phase?: string;
  total: number;
  restored: number;
}
