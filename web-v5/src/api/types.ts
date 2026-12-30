// The parts of the daemon's answers this interface reads. Fields the daemon
// sends as null are figures it has not measured yet.

export type Role = "race" | "hoard";

export interface EngineStats {
  torrents: number;
  with_peers: number;
  uploading: number;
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

/** One row of /api/hoard/page. The daemon sends more fields than these. */
export interface Torrent {
  info_hash: string;
  /** The copy: `local-<engine>` here, `<node>-<engine>` on another node. */
  agent: string;
  name: string;
  state: string;
  total_size: number;
  /** 0 to 1. */
  progress: number;
  /** How far a running check has read, 0 to 1. Null when none runs. */
  checking_progress: number | null;
  /** The check waits for its turn on the disk. */
  check_queued: boolean;
  /** Its disk is not mounted. */
  files_absent: boolean;
  torrent_error: boolean;
  tracker_error_class: string;
  tracker_host: string;
  category: string;
  tags: string[] | null;
  save_path: string;
  /** Serves what it has and never downloads. An older node does not say. */
  seed_only?: boolean;
  num_seeds: number;
  num_peers: number;
  added_time: number;
  upload_rate: number;
  download_rate: number;
  ratio: number;
}

export interface TorrentPage {
  /** Torrents in the library, and those the filters keep. */
  total: number;
  filtered: number;
  rows: Torrent[];
  /** Only when asked for. */
  facets: Facets | null;
}

/**
 * How many torrents have each value. Each family is counted with the filters of
 * the others applied, so a count says what a press would show.
 */
export interface Facets {
  all: number;
  /** Uploaded within the last moments. */
  active: number;
  torrent_error: number;
  pinned: number;
  uncategorized: number;
  untagged: number;
  no_tracker: number;
  state: Record<string, number>;
  category: Record<string, number>;
  tracker: Record<string, number>;
  tag: Record<string, number>;
  error_class: Record<string, number>;
}

/** The figures of a torrent that moved, in a `stats_snapshot` frame. */
export interface TorrentStats {
  info_hash: string;
  /** 0 halted, 1 checking, 2 downloading, 3 seeding, 4 in error. */
  status: number;
  upload_rate: number;
  download_rate: number;
  peers_connected: number;
  progress: number;
  checking_progress: number | null;
  check_queued: boolean;
}
