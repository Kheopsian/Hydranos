// A fake Hydranos API with made-up data, so the real web UI can be drawn
// without a daemon. Used only for the README screenshots.
//
// Nothing here comes from a real library: names are free operating systems,
// trackers are *.example.org, addresses are the documentation ranges.

// Every screenshot is taken at the same made-up moment, so a retake only
// changes what the UI changed. shoot.mjs sets the page's clock to it.
export const NOW = Date.UTC(2026, 11, 20, 14, 30, 0) / 1000;

const KiB = 1024, MiB = 1024 * KiB, GiB = 1024 * MiB, TiB = 1024 * GiB, PiB = 1024 * TiB;
const MIN = 60, HOUR = 3600, DAY = 86400;

// Seeded, for the same figures on every run.
function rng(seed) {
    let s = seed >>> 0;
    return () => {
        s = (s + 0x6d2b79f5) >>> 0;
        let x = Math.imul(s ^ (s >>> 15), 1 | s);
        x = (x + Math.imul(x ^ (x >>> 7), 61 | x)) ^ x;
        return ((x ^ (x >>> 14)) >>> 0) / 4294967296;
    };
}
const hash = seed => {
    const r = rng(seed);
    return Array.from({ length: 40 }, () => Math.floor(r() * 16).toString(16)).join("");
};

// ─── Library ────────────────────────────────────────────

const HOARD_TOTAL = 1_053_565;
const NAMES = [
    "debian-13.2.0-amd64-DVD-1.iso", "ubuntu-26.04-desktop-amd64.iso", "Fedora-Workstation-Live-43-x86_64.iso",
    "archlinux-2026.12.01-x86_64.iso", "linuxmint-22.3-cinnamon-64bit.iso", "manjaro-kde-26.0-x86_64.iso",
    "openSUSE-Leap-16.0-offline-x86_64.iso", "Rocky-10.1-x86_64-dvd.iso", "AlmaLinux-10.1-x86_64-dvd.iso",
    "kali-linux-2026.4-installer-amd64.iso", "FreeBSD-15.0-RELEASE-amd64-dvd1.iso", "nixos-graphical-26.05-x86_64.iso",
    "gentoo-livegui-amd64-20261214.iso", "void-live-x86_64-20261001-xfce.iso", "Zorin-OS-18-Core-64-bit.iso",
    "elementaryos-8.1-stable.iso", "endeavouros-2026.11.iso", "alpine-standard-3.23.0-x86_64.iso",
    "OpenBSD-7.8-amd64-install.iso", "raspios-trixie-arm64-full.img.xz", "blender-open-movies-4K",
    "wikipedia_en_all_maxi_2026-11.zim", "openstreetmap-planet-261214.osm.pbf", "gutenberg-epub-collection-2026",
];
const TRACKERS = {
    "tracker.example.org": 612_408, "linux.example.org": 241_377, "archive.example.org": 148_920,
    "iso.example.net": 41_655, "open.example.com": 9_205,
};
const HOSTS = Object.keys(TRACKERS);
const CATEGORIES = { archives: 402_118, books: 187_402, datasets: 96_310, "linux-isos": 318_774, videos: 48_961 };

function row(i, mode) {
    const r = rng(i * 7919 + (mode === "race" ? 17 : 3));
    const name = NAMES[(mode === "race" ? i : i * 7) % NAMES.length];
    const size = Math.round((0.7 + r() * 9) * GiB * (/zim|pbf|4K|gutenberg/.test(name) ? 11 : 1));
    const downloading = mode === "race" ? i === 1 || i === 2 : i === 5;
    const progress = downloading ? 0.35 + r() * 0.5 : 1;
    const busy = r() < (mode === "race" ? 0.75 : 0.45);
    const ratio = downloading ? r() * 0.4 : mode === "race" ? 1.4 + r() * 9 : 0.3 + r() * 14;
    const added = NOW - (mode === "race" ? i * 47 * MIN + 6 * MIN : i * 3.7 * HOUR + 20 * MIN);
    return {
        info_hash: hash(i + (mode === "race" ? 5000 : 1000)), name, agent: `local-${mode}`, mode,
        total_size: size, progress, state: downloading ? "downloading" : "seeding",
        swarm_seeds: 4 + Math.floor(r() * (mode === "race" ? 60 : 340)), swarm_leechers: Math.floor(r() * (mode === "race" ? 45 : 14)),
        swarm_counted: true, num_peers: Math.floor(r() * 30), num_seeds: Math.floor(r() * 8),
        download_rate: downloading ? (18 + r() * 40) * MiB : 0,
        upload_rate: busy ? (0.2 + r() * (mode === "race" ? 28 : 6)) * MiB : 0,
        ratio, total_upload: size * ratio, total_download: size * progress,
        tracker_host: HOSTS[Math.floor(r() * 3.4)], save_path: `/data/${mode}`,
        category: /zim|pbf/.test(name) ? "datasets" : /gutenberg/.test(name) ? "books" : /movies/.test(name) ? "videos" : "linux-isos",
        tags: r() < 0.3 ? ["cross-seed"] : [], added_time: added,
        completed_time: downloading ? 0 : added + 4 * MIN + Math.floor(r() * 20 * MIN),
    };
}
const race = Array.from({ length: 18 }, (_, i) => row(i, "race"));
const hoard = Array.from({ length: 500 }, (_, i) => row(i, "hoard"));

const facets = {
    all: HOARD_TOTAL, active: 412, pinned: 12, tracker_error: 1_204, torrent_error: 9,
    state: { seeding: 1_051_907, downloading: 38, stopped: 1_596, queued: 0, checking_files: 3, error: 9, seed_only: 21 },
    category: CATEGORIES, uncategorized: 0, tracker: TRACKERS, no_tracker: 0,
    error_class: { dead: 61, throttled: 318, unreachable: 825 },
    tag: { "cross-seed": 83_930, keep: 16_851 }, untagged: HOARD_TOTAL - 83_930 - 16_851,
};

// ─── Status, engines ────────────────────────────────────

const RACE_UP = 312.4 * MiB, RACE_DOWN = 71.8 * MiB, HOARD_UP = 86.2 * MiB, HOARD_DOWN = 9.6 * MiB;
const engines = [
    {
        id: "race", name: "race", role: "race", listening: true, network: "standard", torrents: 126, ratio: 3.87, default_save_path: "/data/race",
        stats: { torrents: 126, uploading: 58, with_peers: 91, peers: 1_184, upload_rate: RACE_UP, download_rate: RACE_DOWN, seed_size: 0.92 * TiB, states: { downloading: 2 } },
        figures: {},
    },
    {
        id: "hoard", name: "hoard", role: "hoard", listening: true, network: "standard", torrents: HOARD_TOTAL, ratio: 2.31, default_save_path: "/data/hoard",
        stats: { torrents: HOARD_TOTAL, uploading: 412, with_peers: 1_938, peers: 3_406, upload_rate: HOARD_UP, download_rate: HOARD_DOWN, seed_size: 418 * TiB, states: { downloading: 38 } },
        figures: {
            ratio_uploaded: 965 * TiB, ratio_base: 418 * TiB, share_count: 1_000_000, share_sum: 61_000,
            unseeded_peers: 3_406, swarm_leechers: 41_800, announced: HOARD_TOTAL, grabbed: 1_270,
        },
    },
];
// The UI shows the difference between two readings, so the counters grow with time.
const readCache = () => {
    const s = process.uptime();
    return {
        bytes: 243 * MiB, budget_bytes: 256 * MiB, hits: 90_000 + s * 5_460, reads: 9_000 + s * 412,
        prefetch_issued: 4_000 + s * 300, prefetch_wasted: 120 + s * 9,
    };
};
const status = () => ({
    uptime: 6 * DAY + 4 * HOUR + 12 * MIN, server_ts: NOW,
    race: {
        torrents: 126, torrents_with_peers: 91, torrents_announced: 126, active_seeds: 58, active_downloads: 2,
        total_upload_rate: RACE_UP, total_download_rate: RACE_DOWN, total_peers: 1_184, ratio: 3.87,
        ratio_uploaded: 214 * TiB, ratio_base: 55.3 * TiB, avg_share: 0.182, session_grabbed: 203, seed_size: 0.92 * TiB,
    },
    hoard: {
        total_torrents: HOARD_TOTAL, torrents_with_peers: 1_938, active_peers: 3_406,
        active_upload_rate: HOARD_UP, active_download_rate: HOARD_DOWN, ratio: 2.31, seed_size: 418 * TiB,
    },
    engines,
    storage: {
        seeded_bytes: 418.9 * TiB, data_bytes: 371.2 * TiB, shared_bytes: 48.6 * TiB, missing_files: 0,
        measured_at: NOW - 3 * HOUR, measured_torrents: HOARD_TOTAL,
    },
    day_uploaded: 14.6 * TiB, day_downloaded: 2.1 * TiB,
    baseline: { global_uploaded: 1.42 * PiB, global_downloaded: 0.473 * PiB },
    performance: {
        zfs: true, has_iowait: true, measured: true, iowait_pct: 3.4, arc_hit_rate_pct: 98.7,
        arc_miss_per_sec: 212, arc_size_bytes: 61.5 * GiB, read_cache: readCache(),
    },
});

// ─── Race detail and timeline ───────────────────────────

const CLIENTS = ["qBittorrent 5.2.3", "qBittorrent 5.1.4", "Transmission 4.1.3", "libtorrent 2.0.11", "rtorrent 0.16.24", "Deluge 2.2.0"];
const raced = race[3];
const RACE_SECS = 372, STEP = 3;
const timeline = (() => {
    const r = rng(42), t0 = raced.added_time;
    const leechers = Array.from({ length: 23 }, (_, i) => ({
        ip: `198.51.100.${11 + i * 7}`, client: CLIENTS[i % CLIENTS.length], late: 6 + r() * 60, pace: 0.62 + r() * 0.33,
        weight: r() * r() * 5, phase: r() * 6,
    }));
    const seeds = [0, 1].map(i => ({ ip: `203.0.113.${20 + i * 31}`, client: CLIENTS[i], weight: 4, phase: i * 2 }));
    const curve = x => Math.max(0, Math.min(1, x * x * (3 - 2 * x) * 0.35 + x * 0.65));
    const snapshots = [];
    let previous = 0;
    for (let s = 0; s <= RACE_SECS; s += STEP) {
        const progress = s >= RACE_SECS ? 1 : curve(s / RACE_SECS) * 0.999;
        const rate = (progress - previous) * raced.total_size / STEP * (0.82 + r() * 0.36);
        previous = progress;
        const live = [...seeds.map(p => ({ ...p, progress: 1 })), ...leechers.map(p => ({
            ...p, progress: curve(Math.max(0, (s - p.late) / RACE_SECS) * p.pace),
        }))].filter(p => p.progress > 0);
        const share = live.map(p => p.weight * (1.1 + Math.sin(s / 23 + p.phase)));
        const total = share.reduce((a, b) => a + b, 0) || 1;
        snapshots.push({
            ts: t0 + s, progress, download_rate: Math.round(rate), peers: live.length,
            peers_json: JSON.stringify(live.map((p, i) => ({
                ip: p.ip, client: p.client, progress: p.progress, dl_speed: Math.round(rate * share[i] / total), flags: i < 2 ? "SF" : "UF",
            }))),
        });
    }
    const ev = (event, s, extra) => ({ event, ts: t0 + s, peers: 0, swarm_seeds: 2, swarm_leechers: 24, ...extra });
    return {
        snapshots,
        events: [
            ev("added", 0, { swarm_seeds: 1, swarm_leechers: 3 }), ev("announce", 1), ev("first_peer", 3, { peers: 4 }),
            ev("first_upload", 17, { peers: 19 }), ev("announce", 181),
            ev("completed", RACE_SECS, {
                peers: 25, download_time: RACE_SECS, size: raced.total_size,
                upload_total: raced.total_size * 2.36, download_total: raced.total_size,
            }),
        ],
    };
})();

// ─── Benchmark history ──────────────────────────────────

const wave = (ts, period, phase = 0) => Math.sin(ts / period * 2 * Math.PI + phase);
function sample(ts) {
    const r = rng(Math.floor(ts));
    const noise = k => 1 + (r() - 0.5) * k;
    const day = 1 + 0.35 * wave(ts, DAY, 1.4);
    const burst = Math.max(0, wave(ts, 3.1 * HOUR) * wave(ts, 1.3 * HOUR, 2)) ** 2;
    return {
        ts,
        race_upload_rate: (150 * day + 620 * burst) * MiB * noise(0.35), race_download_rate: (24 + 130 * burst) * MiB * noise(0.5),
        hoard_upload_rate: 82 * day * MiB * noise(0.25), extra_upload_rate: 0,
        race_uploading: Math.round(48 * day * noise(0.3)), hoard_uploading: Math.round(400 * day * noise(0.12)),
        race_peers: Math.round((820 + 900 * burst) * noise(0.1)), hoard_peers: Math.round(3_300 * day * noise(0.06)),
        // The scale docs/scale-1m.md measured: 365/s needed, 380/s made.
        hoard_announce_rate: 380 * noise(0.16), hoard_announce_needed: 365, hoard_announce_fail_rate: 3.1 * noise(0.8),
        race_announce_rate: 0.6 * noise(0.8), race_announce_fail_rate: 0.02,
        hoard_announce_late: 3_898, hoard_announce_lag_p50: 41, hoard_announce_lag_p90: 164,
        hoard_announce_in_flight: 74, hoard_announce_concurrency: 160, hoard_announce_latency_ms: 190, hoard_announce_throttled_pct: 0.2,
        iowait_pct: (2.6 + 5 * burst) * noise(0.5), arc_miss_per_sec: (170 + 420 * burst) * noise(0.4),
    };
}
function range(q) {
    const start = Number(q.get("start")), end = Number(q.get("end"));
    const step = Math.max(5, (end - start) / Number(q.get("points") || 60));
    const out = [];
    for (let ts = start; ts <= end; ts += step) out.push(sample(ts));
    return out;
}
const speedtests = Array.from({ length: 28 }, (_, i) => {
    const r = rng(i + 900);
    return { ts: NOW - (28 - i) * 6 * HOUR, ul_mbps: 8_900 + r() * 700, dl_mbps: 9_100 + r() * 500, ul_torrent_mbps: 2_400, dl_torrent_mbps: 610 };
});

// ─── Trackers ───────────────────────────────────────────

const trackers = HOSTS.map((host, i) => ({
    host, torrents: TRACKERS[host], status: "ok", ok: true, hidden: false, ip_mode: i === 1 ? "v4" : "auto",
    passkey_set: i < 3, passkey_unplaced: false, min_seed_hours: [72, 48, 0, 24, -1][i], last_error: i === 3 ? "timed out" : "",
}));
const health = {
    hoard: {
        hosts: Object.fromEntries(HOSTS.map((host, i) => [host, {
            severity: i === 3 ? "amber" : "none", muted: false,
            errors: i === 3 ? [{ class: "unreachable", count: 825 }, { class: "throttled", count: 318 }] : [],
        }])),
    },
    race: { hosts: Object.fromEntries(HOSTS.slice(0, 3).map(host => [host, { severity: "none", muted: false, errors: [] }])) },
    badges: { trackers_red: 0, trackers_amber: 1 },
};
const trackerStats = HOSTS.flatMap((tracker, i) => (i < 3 ? ["hoard", "race"] : ["hoard"]).map(engine => {
    const isRace = engine === "race", share = [0.52, 0.26, 0.14, 0.06, 0.02][i];
    return {
        tracker, engine, upload_rate: (isRace ? RACE_UP : HOARD_UP) * share, download_rate: (isRace ? RACE_DOWN : HOARD_DOWN) * share,
        peers: (isRace ? 1_184 : 3_406) * share, active: (isRace ? 58 : 412) * share, torrents: isRace ? 126 * share : TRACKERS[tracker],
        seed_size: (isRace ? 0.92 : 418) * TiB * share, cum_uploaded: (isRace ? 214 : 965) * TiB * share, cum_downloaded: (isRace ? 55.3 : 418) * TiB * share,
    };
}));
function trackerRange(q) {
    const out = [];
    for (let ts = Number(q.get("start")); ts <= Number(q.get("end")); ts += 10 * MIN) {
        const s = sample(ts);
        out.push({ ts, engine: "hoard", upload_rate: s.hoard_upload_rate * 0.5 }, { ts, engine: "race", upload_rate: s.race_upload_rate * 0.5 });
    }
    return out;
}

// ─── Workflows ──────────────────────────────────────────

// The part of /api/workflows/fields the sample rules use (rulesapi.rs).
const op = (o, label) => ({ op: o, label });
const NUMBER = [op("eq", "is"), op("ne", "is not"), op("gt", "more than"), op("ge", "at least"), op("lt", "less than"), op("le", "at most")];
const TEXT = [op("eq", "is"), op("ne", "is not"), op("contains", "contains")];
const field = (name, label, group, kind, ops, extra) => ({
    name, label, group, kind, operators: ops.map(o => o.op), operators_labelled: ops, arg: null, choices_from: "", choices: null, hint: "", ...extra,
});
const fields = {
    groups: ["Torrent", "Transfer", "Time", "Disk & hardlinks"],
    fields: [
        field("category", "category", "Torrent", "text", TEXT, { choices_from: "categories" }),
        field("ratio", "ratio", "Transfer", "number", NUMBER),
        field("seeding_time", "time spent seeding", "Time", "duration", NUMBER, { hint: "time actually spent seeding since the torrent completed; stopped time is not counted" }),
        field("external_links", "hardlinks from outside Hydranos", "Disk & hardlinks", "number", NUMBER, { hint: "0 means only Hydranos points at these files, so deleting them loses nothing" }),
    ],
};
const cond = (f, o, value) => ({ kind: "cond", field: f, op: o, value });
const workflows = [
    {
        id: "wf-unlinked", name: "Tag files nothing else links to", enabled: true, trigger: "schedule", interval_secs: 900, cap: 500, last_run: NOW - 7 * MIN, problem: null,
        when: { kind: "all", of: [cond("external_links", "eq", "0"), { kind: "any", of: [cond("category", "eq", "videos"), cond("category", "eq", "books")] }] },
        then: [{ type: "add_tags", tags: ["unlinked"] }],
    },
    {
        id: "wf-keep", name: "Keep what seeds well", enabled: true, trigger: "schedule", interval_secs: 3600, cap: 200, last_run: NOW - 22 * MIN, problem: null,
        when: { kind: "all", of: [cond("ratio", "ge", "5"), cond("seeding_time", "ge", "3d")] },
        then: [{ type: "graduate", to: "archives" }],
    },
];
// What each rule matches: the preview and the activity must agree with them.
const unlinked = hoard.filter(t => t.category === "videos" || t.category === "books");
const kept = hoard.filter(t => t.ratio >= 5 && t.completed_time && t.completed_time < NOW - 4 * DAY);
const activity = [0, 1, 2, 3].map(i => ({
    at: NOW - (7 + i * 15) * MIN, workflow_name: workflows[i % 2].name, torrent_name: (i % 2 ? kept[i] : unlinked[i / 2]).name,
    action: i % 2 ? "graduate" : "add_tags", outcome: "applied", detail: i % 2 ? "to archives" : "unlinked",
}));

// ─── Routes ─────────────────────────────────────────────

const json = value => () => value;
const routes = {
    "GET /health": ({ version }) => ({ status: "ok", version }),
    "GET /api/startup": json({ ready: true, phase: "ready", restored: HOARD_TOTAL, total: HOARD_TOTAL }),
    "GET /api/setup": json({ needs_setup: false }),
    "GET /api/provenance": json({ present: false }),
    "GET /api/notices": json([]),
    "GET /api/update-check": json({ enabled: false, update_available: false }),
    "GET /api/startup-pause": json({ holding: false }),
    "GET /api/import/qbit/status": json({ running: false }),
    "GET /api/torrents/add-defaults": json({}),
    "GET /api/nodes": json([]),
    "GET /api/status": status,
    "GET /api/engines": json(engines),
    "GET /api/tags": json(["cross-seed", "keep", "unlinked"]),
    "GET /api/categories": json(Object.entries(CATEGORIES).map(([name, torrents]) => ({ name, torrents, mode: "hoard", save_path: `/data/hoard/${name}` }))),
    "GET /api/public-ip": json({ ip: "192.0.2.45", ip_v6: "" }),
    "GET /api/port-forward": json({
        listen_healthy: true, all_connectable: true, ipv6_wanted: false,
        engines: [["race", 16171, 1_840], ["hoard", 16172, 9_215]].map(([engine, listen_port, inbound_peers]) => ({
            engine, listen_port, inbound_peers, reachable: "yes", forward: { by: "wireguard", external_port: listen_port },
        })),
    }),
    "GET /api/network/engines": json({
        exits: ["192.0.2.45"], exit_ip_v6: "",
        engines: ["race", "hoard"].map((id, i) => ({
            id, engine: id, role: id, state: "ok", local: true, network: "standard", route_kind: "wireguard",
            bind_interface: `wg-${id}`, listen_port: 16171 + i, exit_ip: "192.0.2.45",
        })),
    }),

    "GET /api/race/torrents": json(race),
    "GET /api/race/torrents/:hash": ({ hash: h }) => {
        const t = race.find(x => x.info_hash === h);
        return { ...t, pieces_total: 1200, pieces_have: Array(1200).fill(1), pieces_avail: [], num_pieces: 1200, piece_length: 4 * MiB, seeding_time: 2 * HOUR, peers: [], trackers: [], share_limits: null };
    },
    "GET /api/race/timeline/:hash": json(timeline),
    "GET /api/torrents/:hash/trackers": json({ announced_peer_id: "-HY4E00-k3Zp9QvT1mXa", next_peer_id: "-HY4E00-k3Zp9QvT1mXa", announced_at: NOW - 9 * MIN, trackers: [] }),
    "GET /api/drain/status": json({
        volumes: [{
            id: "/data/race", total: 1.82 * TiB, free: 0.61 * TiB, used_pct: 66.5, torrents: 126, basis: "disk",
            enabled: true, inherited: false, high_watermark: 90, low_watermark: 75, trim_after_drain: false,
        }],
    }),
    "GET /api/drain/history": json([]),
    "GET /api/drain/graduations": json([]),

    "GET /api/hoard/page": json({ total: HOARD_TOTAL, filtered: HOARD_TOTAL, rows: hoard, facets }),
    "GET /api/hoard/pinned": json({ pinned: [] }),
    "GET /api/storage/volumes": json({
        volumes: [["/data/hoard", 480, 371], ["/data/race", 1.82, 1.21]].map(([path, total, used]) => ({
            paths: [path], available: true, total: total * TiB, used: used * TiB, free: (total - used) * TiB,
        })),
    }),

    "GET /api/trackers": json(trackers),
    "GET /api/announce/health": json(health),
    "GET /api/benchmark/trackers/current": json(trackerStats),
    "GET /api/benchmark/trackers/range": ({ query }) => trackerRange(query),

    "GET /api/benchmark/current": () => ({
        ...sample(NOW), race_upload_rate: RACE_UP, race_download_rate: RACE_DOWN, hoard_upload_rate: HOARD_UP, race_peers: 1_184, hoard_peers: 3_406,
        iowait_pct: 3.4, arc_hit_rate_pct: 98.7, arc_miss_per_sec: 212, arc_size_bytes: 61.5 * GiB, zfs: true, read_cache: readCache(),
        engines: engines.map(e => ({ id: e.id, torrents: e.torrents, upload_rate: e.stats.upload_rate, download_rate: e.stats.download_rate, peers: e.stats.peers })),
    }),
    "GET /api/benchmark/range": ({ query }) => range(query),
    "GET /api/benchmark/engines": json({}),
    "GET /api/benchmark/race-events": ({ query }) => {
        const r = rng(7), start = Number(query.get("start")), end = Number(query.get("end"));
        return Array.from({ length: 74 }, () => start + r() * (end - start - 2 * HOUR)).flatMap(ts => [
            { ts, event: "added" }, { ts: ts + 30, event: "first_upload" }, { ts: ts + 9 * MIN, event: "completed" },
        ]);
    },
    "GET /api/benchmark/records": json({
        records: [
            { label: "Peak upload", value: "8.41", unit: "Gbps", date: "Nov 14", hi: true },
            { label: "Peak download", value: "5.02", unit: "Gbps", date: "Oct 30" },
            { label: "Peak swarm peers", value: 6_214, date: "Nov 14" },
            { label: "Best upload day", value: "31.7", unit: "TiB", date: "Nov 15", hi: true },
        ],
        milestones: [{ pib: 1, observed: true, date: "2026-11-21" }],
        next_pib: 2, next_eta_date: "2027-01-31", rate_tib_day: 14.2,
    }),
    "GET /api/vpn-speedtest/latest": json(speedtests.at(-1)),
    "GET /api/vpn-speedtest/history": json(speedtests),

    "GET /api/workflows": json(workflows),
    "GET /api/workflows/fields": json(fields),
    "GET /api/workflows/links": json({ measured: HOARD_TOTAL, catalogue: HOARD_TOTAL, data_missing: 0, partly_missing: 0, sweep: {} }),
    "GET /api/workflows/activity": json({ activity }),
    "POST /api/workflows/preview": json({ trigger: "schedule", matched: 214, would_apply: 37, skipped: 177, capped: false, waiting: 0, freed_bytes: 0, sample: unlinked.slice(0, 2).map(t => ({ name: t.name })) }),
};

const compiled = Object.entries(routes).map(([key, handler]) => {
    const [method, path] = key.split(" ");
    return { method, handler, re: new RegExp("^" + path.replace(/:(\w+)/g, "(?<$1>[^/]+)") + "$") };
});

/** The fake answer to a request, or undefined when the mock has no such route. */
export function answer(method, url, version) {
    for (const r of compiled) {
        const m = r.method === method && url.pathname.match(r.re);
        if (m) return r.handler({ ...m.groups, query: url.searchParams, version });
    }
    return undefined;
}

/** What the live stream repeats every second. */
export const liveFrame = () => ({ event: "status_snapshot", data: status() });

export const racedHash = raced.info_hash;
