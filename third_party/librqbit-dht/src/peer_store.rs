use std::{
    collections::VecDeque,
    net::{SocketAddr, SocketAddrV4},
    str::FromStr,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use bencode::ByteBufOwned;
use chrono::{DateTime, Utc};
use librqbit_core::hash_id::Id20;
use parking_lot::RwLock;
use rand::RngCore;
use serde::{
    ser::{SerializeMap, SerializeStruct},
    Deserialize, Serialize,
};
use tracing::trace;

use crate::bprotocol::{AnnouncePeer, CompactPeerInfo};

/// How long an announced peer is served without announcing again (BEP 5: a
/// node re-announces about every 30 minutes).
const PEER_TTL: Duration = Duration::from_secs(30 * 60);
/// The peers one info-hash keeps.
const MAX_PEERS_PER_INFO_HASH: usize = 100;
/// The peers one `get_peers` reply carries: 6 bytes each, one datagram.
const MAX_PEERS_PER_REPLY: usize = 50;

#[derive(Serialize, Deserialize)]
struct StoredToken {
    token: [u8; 4],
    #[serde(serialize_with = "crate::utils::serialize_id20")]
    node_id: Id20,
    addr: SocketAddr,
}

#[derive(Serialize, Deserialize)]
struct StoredPeer {
    addr: SocketAddrV4,
    time: DateTime<Utc>,
}

pub struct PeerStore {
    self_id: Id20,
    max_remembered_tokens: u32,
    max_remembered_peers: u32,
    max_distance: Id20,
    tokens: RwLock<VecDeque<StoredToken>>,
    peers: dashmap::DashMap<Id20, Vec<StoredPeer>>,
    peers_len: AtomicU32,
}

impl Serialize for PeerStore {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        struct SerializePeers<'a> {
            peers: &'a dashmap::DashMap<Id20, Vec<StoredPeer>>,
        }

        impl Serialize for SerializePeers<'_> {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                let mut m = serializer.serialize_map(None)?;
                for entry in self.peers.iter() {
                    m.serialize_entry(&entry.key().as_string(), &entry.value())?;
                }
                m.end()
            }
        }

        let mut s = serializer.serialize_struct("PeerStore", 7)?;
        s.serialize_field("self_id", &self.self_id.as_string())?;
        s.serialize_field("max_remembered_tokens", &self.max_remembered_tokens)?;
        s.serialize_field("max_remembered_peers", &self.max_remembered_peers)?;
        s.serialize_field("max_distance", &self.max_distance.as_string())?;
        s.serialize_field("tokens", &*self.tokens.read())?;
        s.serialize_field("peers", &SerializePeers { peers: &self.peers })?;
        s.serialize_field(
            "peers_len",
            &self.peers_len.load(std::sync::atomic::Ordering::SeqCst),
        )?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for PeerStore {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Tmp {
            self_id: Id20,
            max_remembered_tokens: u32,
            max_remembered_peers: u32,
            max_distance: Id20,
            tokens: VecDeque<StoredToken>,
            peers: dashmap::DashMap<Id20, Vec<StoredPeer>>,
        }

        Tmp::deserialize(deserializer).map(|tmp| Self {
            self_id: tmp.self_id,
            max_remembered_tokens: tmp.max_remembered_tokens,
            max_remembered_peers: tmp.max_remembered_peers,
            max_distance: tmp.max_distance,
            tokens: RwLock::new(tmp.tokens),
            peers_len: AtomicU32::new(tmp.peers.iter().map(|e| e.value().len() as u32).sum()),
            peers: tmp.peers,
        })
    }
}

impl PeerStore {
    pub fn new(self_id: Id20) -> Self {
        Self {
            self_id,
            max_remembered_tokens: 1000,
            max_remembered_peers: 1000,
            max_distance: Id20::from_str("00000fffffffffffffffffffffffffffffffffff").unwrap(),
            tokens: RwLock::new(VecDeque::new()),
            peers: dashmap::DashMap::new(),
            peers_len: AtomicU32::new(0),
        }
    }

    pub fn gen_token_for(&self, node_id: Id20, addr: SocketAddr) -> [u8; 4] {
        let mut token = [0u8; 4];
        rand::rng().fill_bytes(&mut token);
        let mut tokens = self.tokens.write();
        tokens.push_back(StoredToken {
            token,
            addr,
            node_id,
        });
        if tokens.len() > self.max_remembered_tokens as usize {
            tokens.pop_front();
        }
        token
    }

    pub fn store_peer(&self, announce: &AnnouncePeer<ByteBufOwned>, addr: SocketAddr) -> bool {
        // If the info_hash in announce is too far away from us, don't store it.
        // If the token doesn't match, don't store it.
        // If we are out of capacity (after dropping what has expired), don't store it.
        // Otherwise, store it.
        let mut addr = match addr {
            SocketAddr::V4(addr) => addr,
            SocketAddr::V6(_) => {
                trace!("peer store: IPv6 not supported");
                return false;
            }
        };

        if announce.info_hash.distance(&self.self_id) > self.max_distance {
            trace!("peer store: info_hash too far to store");
            return false;
        }
        if !self.tokens.read().iter().any(|t| {
            t.token[..] == announce.token[..]
                && t.addr == std::net::SocketAddr::V4(addr)
                && t.node_id == announce.id
        }) {
            trace!("peer store: can't find this token / addr combination");
            return false;
        }

        if announce.implied_port == 0 {
            addr.set_port(announce.port);
        }

        let now = Utc::now();
        // Before the entry is taken: collecting walks the whole map, and the
        // entry holds a shard of it.
        if self.peers_len.load(Ordering::SeqCst) >= self.max_remembered_peers {
            self.collect_at(now);
        }

        use dashmap::mapref::entry::Entry;
        let peers_entry = self.peers.entry(announce.info_hash);
        let peers_len = self.peers_len.load(Ordering::SeqCst);
        match peers_entry {
            Entry::Occupied(mut occ) => {
                let list = occ.get_mut();
                let before = list.len();
                list.retain(|s| !expired(s, now));
                let dropped = before - list.len();
                if dropped > 0 {
                    self.peers_len.fetch_sub(dropped as u32, Ordering::SeqCst);
                }
                if let Some(s) = list.iter_mut().find(|s| s.addr == addr) {
                    s.time = now;
                    return true;
                }
                if list.len() >= MAX_PEERS_PER_INFO_HASH {
                    // The oldest makes room: a swarm that is announced to keeps
                    // its recent peers, and one source cannot hold the list.
                    if let Some(oldest) = list
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, s)| s.time)
                        .map(|(i, _)| i)
                    {
                        list.swap_remove(oldest);
                        self.peers_len.fetch_sub(1, Ordering::SeqCst);
                    }
                } else if self.peers_len.load(Ordering::SeqCst) >= self.max_remembered_peers {
                    trace!("peer store: out of capacity");
                    return false;
                }
                list.push(StoredPeer { addr, time: now });
            }
            Entry::Vacant(vac) => {
                if peers_len >= self.max_remembered_peers {
                    trace!("peer store: out of capacity");
                    return false;
                }
                vac.insert(vec![StoredPeer { addr, time: now }]);
            }
        }

        self.peers_len.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// The most recent peers of this info-hash, at most `MAX_PEERS_PER_REPLY`
    /// (what fits one datagram), none of them older than `PEER_TTL`.
    pub fn get_for_info_hash(&self, info_hash: Id20) -> Vec<CompactPeerInfo> {
        let now = Utc::now();
        if let Some(stored_peers) = self.peers.get(&info_hash) {
            let mut live: Vec<&StoredPeer> =
                stored_peers.iter().filter(|p| !expired(p, now)).collect();
            live.sort_by_key(|p| std::cmp::Reverse(p.time));
            live.truncate(MAX_PEERS_PER_REPLY);
            return live
                .into_iter()
                .map(|p| CompactPeerInfo { addr: p.addr })
                .collect();
        }
        Vec::new()
    }

    /// Forgets the peers that have not announced for `PEER_TTL`.
    pub fn garbage_collect_peers(&self) {
        self.collect_at(Utc::now());
    }

    fn collect_at(&self, now: DateTime<Utc>) {
        let mut dropped = 0u32;
        self.peers.retain(|_, list| {
            let before = list.len();
            list.retain(|s| !expired(s, now));
            dropped += (before - list.len()) as u32;
            !list.is_empty()
        });
        if dropped > 0 {
            self.peers_len.fetch_sub(dropped, Ordering::SeqCst);
        }
    }
}

fn expired(p: &StoredPeer, now: DateTime<Utc>) -> bool {
    now.signed_duration_since(p.time) > chrono::Duration::from_std(PEER_TTL).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SELF: [u8; 20] = [0x10; 20];

    fn store() -> PeerStore {
        PeerStore::new(Id20::new(SELF))
    }

    /// An info-hash close enough to the node's id to be stored.
    fn hash(n: u8) -> Id20 {
        let mut h = SELF;
        h[19] = n;
        Id20::new(h)
    }

    /// One announce from `src`, with the token it was just given.
    fn announce(s: &PeerStore, src: SocketAddr, ih: Id20, port: u16) -> bool {
        let id = Id20::new([7; 20]);
        let token = s.gen_token_for(id, src);
        s.store_peer(
            &AnnouncePeer {
                id,
                implied_port: 0,
                info_hash: ih,
                port,
                token: ByteBufOwned::from(&token[..]),
            },
            src,
        )
    }

    fn src(n: u8) -> SocketAddr {
        format!("192.0.2.{n}:6881").parse().unwrap()
    }

    /// Makes every stored peer look `minutes` older.
    fn age(s: &PeerStore, minutes: i64) {
        for mut e in s.peers.iter_mut() {
            for p in e.value_mut().iter_mut() {
                p.time -= chrono::Duration::minutes(minutes);
            }
        }
    }

    // One get_peers must not carry more than a datagram's worth of peers, and
    // one info-hash must not hold more than its share of the store.
    #[test]
    fn one_info_hash_is_capped_and_get_peers_returns_few() {
        let s = store();
        for port in 1..=600u16 {
            announce(&s, src(1), hash(1), 10_000 + port);
        }
        let got = s.get_for_info_hash(hash(1)).len();
        assert!(got <= 50, "get_peers returned {got} peers");
        let held: usize = s.peers.get(&hash(1)).map_or(0, |v| v.len());
        assert!(held <= 100, "one info-hash holds {held} peers");
    }

    // The newest peers are the ones returned.
    #[test]
    fn get_peers_returns_the_newest() {
        let s = store();
        for port in 1..=80u16 {
            announce(&s, src(1), hash(1), 20_000 + port);
        }
        let got = s.get_for_info_hash(hash(1));
        assert!(got.iter().any(|p| p.addr.port() == 20_080), "{got:?}");
        assert!(got.iter().all(|p| p.addr.port() > 20_030), "{got:?}");
    }

    // A full store takes announces again once its peers are older than 30 min.
    #[test]
    fn a_full_store_empties_with_age() {
        let s = store();
        for h in 0..10u8 {
            for port in 1..=100u16 {
                announce(&s, src(1), hash(h), 10_000 + port);
            }
        }
        assert!(
            !announce(&s, src(2), hash(50), 9_999),
            "the store should be full"
        );
        age(&s, 31);
        assert!(
            s.get_for_info_hash(hash(0)).is_empty(),
            "an expired peer was served"
        );
        assert!(
            announce(&s, src(2), hash(50), 9_999),
            "the store never made room"
        );
        assert!(
            s.peers_len.load(std::sync::atomic::Ordering::SeqCst) <= 1,
            "peers_len still counts expired peers"
        );
        assert_eq!(s.get_for_info_hash(hash(50)).len(), 1);
    }

    // A peer that announces again before 30 min keeps its place.
    #[test]
    fn a_peer_that_reannounces_does_not_expire() {
        let s = store();
        announce(&s, src(1), hash(1), 5_000);
        age(&s, 20);
        announce(&s, src(1), hash(1), 5_000);
        age(&s, 20);
        assert_eq!(s.get_for_info_hash(hash(1)).len(), 1);
    }

    #[test]
    fn collecting_garbage_drops_only_expired_peers() {
        let s = store();
        announce(&s, src(1), hash(1), 5_000);
        age(&s, 31);
        announce(&s, src(1), hash(1), 5_001);
        s.garbage_collect_peers();
        assert_eq!(s.get_for_info_hash(hash(1)).len(), 1);
        assert_eq!(s.peers_len.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
