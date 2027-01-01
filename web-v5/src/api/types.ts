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
  /** Started paused, and not let go yet: it reaches no tracker and no peer. */
  held?: boolean;
}

export interface Engine {
  id: string;
  role: string;
  /** Where it puts torrents without a category. "" when it has none. */
  default_save_path?: string;
  network?: "standard" | "i2p";
  listen_port?: number;
  /** "" for any. */
  bind_interface?: string;
  enable_ipv6?: boolean;
  i2p_connected?: boolean;
  i2p_sam?: string;
  listening: boolean;
  stats: EngineStats;
  /** The two sides of the lifetime ratio, null until first measured. */
  figures: { ratio_uploaded: number | null; ratio_base: number | null };
}

/** How the machine does. The counters of the read cache are since the start. */
export interface Performance {
  /** The cache of ZFS was looked at. The wait for the disks has `has_iowait`. */
  measured: boolean;
  zfs: boolean;
  has_iowait?: boolean;
  iowait_pct: number;
  arc_hit_rate_pct: number;
  arc_miss_per_sec: number;
  arc_size_bytes: number;
  read_cache?: { hits: number; reads: number; prefetch_issued: number; prefetch_wasted: number; bytes: number; budget_bytes: number };
}

export interface Status {
  version: string;
  uptime: number;
  engines: Engine[];
  performance?: Performance;
  /** What was saved and is not in use before a restart. */
  restart_waiting?: readonly string[];
  /** The most one request with .torrent files can hold. */
  upload_limit_bytes?: number;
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
  race_peers?: number;
  hoard_peers?: number;
}

/** /api/benchmark/engines: the engines beyond `race` and `hoard`, by id. */
export type EngineSamples = Record<string, { ts: number; upload_rate: number; peers?: number }[]>;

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
  /** Seconds since the daemon started. */
  uptime: number;
}

/** GET /api/store/repair, which only answers when the database does not open. */
export interface Rescue {
  /** The database is on a network share, in a mode that shares cannot hold: Hydranos can convert it. */
  needed: boolean;
  /** Some changes are still beside the database, not in it. */
  hot_wal: boolean;
}

/** What POST /api/store/repair did, one entry per database. */
export interface Repaired {
  repaired?: boolean;
  results?: { backup?: string; error?: string }[];
}

/** One row of /api/race/page and /api/hoard/page. The daemon sends more fields than these. */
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
  /** The verdict on all its trackers: "dead" once every one of them no longer knows it. */
  tracker_error_class: string;
  /** What the last tracker that answered said, as the filters count it. Nodes older than this field do not send it. */
  tracker_message_class?: string;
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
  /** An older node may not send those below. */
  total_upload?: number;
  total_download?: number;
  completed_time?: number;
  seeding_time?: number;
  swarm_seeds?: number;
  swarm_leechers?: number;
  /** A tracker has said how many they are. */
  swarm_counted?: boolean;
  /** The names of its files on the disk, their own included, and those out of the library. Hoard only, once they were looked at. */
  link_count?: number;
  external_links?: number;
  links_checked_at?: number;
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

/**
 * One tracker. The daemon keeps one result for all those of a torrent, so each
 * of them says the same. Times in seconds, -1 when not known.
 */
export interface TrackerState {
  url: string;
  endpoints: {
    status: "ok" | "error" | "never";
    message: string;
    /** The last one that worked. */
    last_announce: number;
    /** 0 is due, or long past: neither a stop nor a failure clears it. */
    next_announce: number;
    /** How long the queue can be before the first one. */
    next_announce_eta_max: number;
  }[];
}

export interface Peer {
  ip: string;
  port: number;
  client: string;
  dl_rate: number;
  ul_rate: number;
  total_download: number;
  total_upload: number;
  /** 0 to 1. */
  progress: number;
  /** One letter each. */
  flags: string;
}

/** /api/race/torrents/:hash and /api/hoard/torrents/:hash. Limits in bytes per second, 0 for none. */
export interface Detail {
  name: string;
  state: string;
  total_size: number;
  total_download: number;
  total_upload: number;
  progress: number;
  checking_progress: number | null;
  check_queued: boolean;
  torrent_error: boolean;
  torrent_error_msg: string;
  tracker_error: boolean;
  tracker_host: string;
  category: string;
  /** When each of its tags was set. */
  tag_since: Record<string, number>;
  save_path: string;
  /** The folder it was asked for, when another torrent's files were in the way. */
  isolated_from: string | null;
  seed_only: boolean;
  num_seeds: number;
  num_peers: number;
  swarm_seeds: number;
  swarm_leechers: number;
  /** A tracker has said how many they are. */
  swarm_counted: boolean;
  dht_swarm_seeds: number | null;
  dht_swarm_leechers: number | null;
  /** The estimate is a floor. */
  dht_swarm_saturated: boolean;
  added_time: number;
  completed_time: number;
  seeding_time: number;
  upload_rate: number;
  download_rate: number;
  avg_upload_rate: number;
  avg_download_rate: number;
  ratio: number;
  /** Null when the engine cannot tell. */
  pieces_have: number | null;
  pieces_total: number;
  piece_length: number;
  upload_limit: number;
  download_limit: number;
  engine_upload_limit: number;
  engine_download_limit: number;
  /** Its own, then the ones that hold. -2 is the engine's, -1 is none, times in minutes. */
  share_limits: {
    ratio_limit: number;
    seeding_time_limit: number;
    inactive_seeding_time_limit: number;
    effective: { ratio: number; seeding_time: number; inactive_seeding_time: number };
    action: "stop" | "remove" | "remove_with_files";
  };
  trackers: TrackerState[];
  peers: Peer[];
}

export interface TorrentFile {
  /** What the daemon calls it; the list can be in another order. */
  index: number;
  path: string;
  size: number;
  /** Null when the engine cannot tell. */
  done: number | null;
  /** 0 when it is not to be downloaded, else 1, 6 or 7: first, the highest. */
  priority: number;
  checking: boolean;
}
export interface TorrentFiles {
  files: TorrentFile[];
  complete: boolean;
}
