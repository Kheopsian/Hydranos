use std::{
    cmp::Reverse,
    net::SocketAddr,
    str::FromStr,
    sync::{
        atomic::{AtomicU16, Ordering},
        Arc,
    },
    task::Poll,
    time::{Duration, Instant},
};

use crate::{
    bprotocol::{
        self, AnnouncePeer, CompactNodeInfo, ErrorDescription, FindNodeRequest, GetPeersRequest,
        Message, MessageKind, Node, PingRequest, Response,
    },
    peer_store::PeerStore,
    routing_table::{InsertResult, NodeStatus, RoutingTable},
    scrape::{ScrapeBudget, ScrapeUnion, SwarmEstimate, SCRAPE_INTERVAL, SCRAPE_NODES},
    INACTIVITY_TIMEOUT, REQUERY_INTERVAL, RESPONSE_TIMEOUT,
};
use anyhow::{bail, Context};
use backoff::{backoff::Backoff, ExponentialBackoffBuilder};
use bencode::ByteBufOwned;
use dashmap::DashMap;
use futures::{
    future::BoxFuture, stream::FuturesUnordered, FutureExt, Stream, StreamExt, TryFutureExt,
};

use leaky_bucket::RateLimiter;
use librqbit_core::{
    hash_id::Id20,
    spawn_utils::{spawn, spawn_with_cancel},
};
use parking_lot::RwLock;
use rand::RngCore;

use serde::Serialize;
use tokio::{
    net::UdpSocket,
    sync::mpsc::{channel, unbounded_channel, Sender, UnboundedReceiver, UnboundedSender},
};

use tokio_util::sync::CancellationToken;
use tracing::{debug, debug_span, error, error_span, info, trace, warn, Instrument};

#[derive(Debug, Serialize)]
pub struct DhtStats {
    #[serde(serialize_with = "crate::utils::serialize_id20")]
    pub id: Id20,
    pub outstanding_requests: usize,
    pub routing_table_size: usize,
}

/// Incoming queries one source IP may make: a burst, then a steady rate. The
/// replies are the node's own outgoing traffic, so a source that asks faster
/// is answered with nothing.
const QUERY_BURST: f64 = 30.0;
const QUERY_PER_SECOND: f64 = 10.0;
/// Sources remembered at once. A bucket idle long enough to be full again is
/// the same as no bucket, so those are dropped first; past that, the source
/// seen least recently makes room.
const QUERY_SOURCES_MAX: usize = 4096;

#[derive(Default)]
struct QueryLimiter {
    sources: std::collections::HashMap<std::net::IpAddr, (f64, Instant)>,
}

impl QueryLimiter {
    fn allow(&mut self, ip: std::net::IpAddr, now: Instant) -> bool {
        if !self.sources.contains_key(&ip) && self.sources.len() >= QUERY_SOURCES_MAX {
            let idle = Duration::from_secs_f64(QUERY_BURST / QUERY_PER_SECOND);
            self.sources.retain(|_, (_, at)| now.duration_since(*at) < idle);
            if self.sources.len() >= QUERY_SOURCES_MAX {
                if let Some(oldest) = self.sources.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| *k) {
                    self.sources.remove(&oldest);
                }
            }
        }
        let (tokens, at) = self.sources.entry(ip).or_insert((QUERY_BURST, now));
        let elapsed = now.saturating_duration_since(*at).as_secs_f64();
        *tokens = (*tokens + elapsed * QUERY_PER_SECOND).min(QUERY_BURST);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Whether an address another node lists (in `nodes` or `values`) may be
/// queried or kept. Never: port 0, multicast, broadcast, "this network",
/// the reserved 240/4. An address of the local machine or a private network
/// only from a node that is on one itself (as the PEX filter does): a public
/// node cannot name our neighbours, only point us at somewhere to knock.
/// The BEP 42 tie between a node id and its IP is NOT required: too many
/// working nodes do not follow it.
fn listed_addr_is_usable(sender: std::net::IpAddr, listed: &std::net::SocketAddrV4) -> bool {
    let ip = *listed.ip();
    let o = ip.octets();
    if listed.port() == 0
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || o[0] == 0
        || o[0] >= 240
    {
        return false;
    }
    let internal = |ip: std::net::Ipv4Addr| {
        let o = ip.octets();
        ip.is_loopback()
            || ip.is_private()
            || ip.is_link_local()
            || (o[0] == 100 && (o[1] & 0xc0) == 64)
    };
    let sender_internal = match sender.to_canonical() {
        std::net::IpAddr::V4(v4) => internal(v4),
        std::net::IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    };
    sender_internal || !internal(ip)
}

struct OutstandingRequest {
    done: tokio::sync::oneshot::Sender<anyhow::Result<ResponseOrError>>,
}

pub struct WorkerSendRequest {
    // If this is set, we are tracking the response in inflight_by_transaction_id
    our_tid: Option<u16>,
    message: Message<ByteBufOwned>,
    addr: SocketAddr,
}

#[derive(Debug)]
struct MaybeUsefulNode {
    id: Id20,
    addr: SocketAddr,
    last_request: Instant,
    last_response: Option<Instant>,
    errors_in_a_row: usize,
    returned_peers: bool,
}

fn make_rate_limiter() -> RateLimiter {
    // TODO: move to configuration, i'm lazy.
    let dht_queries_per_second = std::env::var("DHT_QUERIES_PER_SECOND")
        .map(|v| v.parse().expect("couldn't parse DHT_QUERIES_PER_SECOND"))
        .unwrap_or(250usize);

    let per_100_ms = dht_queries_per_second / 10;

    RateLimiter::builder()
        .initial(per_100_ms)
        .max(dht_queries_per_second)
        .interval(Duration::from_millis(100))
        .fair(false)
        .refill(per_100_ms)
        .build()
}

trait RecursiveRequestCallbacks: Sized + Send + Sync + 'static {
    fn on_request_start(&self, req: &RecursiveRequest<Self>, target_node: Id20, addr: SocketAddr);
    fn on_request_end(
        &self,
        req: &RecursiveRequest<Self>,
        target_node: Id20,
        addr: SocketAddr,
        resp: &anyhow::Result<ResponseOrError>,
    );
}

struct RecursiveRequestCallbacksGetPeers {
    // Id20::from_str("00000fffffffffffffffffffffffffffffffffff").unwrap()
    min_distance_to_announce: Id20,
    announce_port: Option<u16>,
    /// BEP 33 scrape of the closest nodes. None: the search never scrapes.
    scrape: Option<ScrapeHooks>,
}

/// What the caller of `DhtState::get_peers_scrape` hands over.
struct ScrapeHooks {
    /// Asked before each scrape: false skips it (and costs nothing).
    wanted: Box<dyn Fn() -> bool + Send + Sync>,
    /// Receives the swarm estimate of each scrape.
    sink: Box<dyn Fn(SwarmEstimate) + Send + Sync>,
}

/// Aborts its task when dropped, so a scrape in flight ends with the search.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// When a search scrapes: once its first cycle has gone by, then at most once
/// per `SCRAPE_INTERVAL`, and never while the last scrape is still out.
#[derive(Default)]
struct ScrapeSchedule {
    last: Option<Instant>,
    running: Option<AbortOnDrop>,
}

impl ScrapeSchedule {
    fn due(&self, now: Instant) -> bool {
        self.running.as_ref().is_none_or(|t| t.0.is_finished())
            && self
                .last
                .is_none_or(|last| now.saturating_duration_since(last) >= SCRAPE_INTERVAL)
    }
}

/// The addresses of the (at most `SCRAPE_NODES`) nodes of a search that
/// answered and are closest to the info hash.
fn closest_responders(nodes: &[MaybeUsefulNode], info_hash: Id20) -> Vec<SocketAddr> {
    let mut found: Vec<_> = nodes
        .iter()
        .filter(|n| n.last_response.is_some() && n.errors_in_a_row == 0)
        .map(|n| (n.id.distance(&info_hash), n.addr))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.truncate(SCRAPE_NODES);
    found.into_iter().map(|(_, addr)| addr).collect()
}

impl RecursiveRequestCallbacks for RecursiveRequestCallbacksGetPeers {
    fn on_request_start(&self, _: &RecursiveRequest<Self>, _: Id20, _: SocketAddr) {}

    fn on_request_end(
        &self,
        req: &RecursiveRequest<Self>,
        target_node: Id20,
        addr: SocketAddr,
        resp: &anyhow::Result<ResponseOrError>,
    ) {
        let announce_port = match self.announce_port {
            Some(a) => a,
            None => return,
        };
        let resp = match resp {
            Ok(ResponseOrError::Response(resp)) => resp,
            _ => return,
        };
        let token = match &resp.token {
            Some(token) => token,
            None => return,
        };
        if resp.id != target_node {
            trace!("not announcing, {addr} answered as {:?}", resp.id);
            return;
        }
        if req.info_hash.distance(&target_node) > self.min_distance_to_announce {
            trace!(
                "not announcing, {:?} is too far from {:?}",
                target_node,
                req.info_hash
            );
            return;
        }
        let (tid, message) = req.dht.create_request(Request::Announce {
            info_hash: req.info_hash,
            token: token.clone(),
            port: announce_port,
        });

        let _ = req.dht.worker_sender.send(WorkerSendRequest {
            our_tid: Some(tid),
            message,
            addr,
        });
    }
}

struct RecursiveRequestCallbacksFindNodes {}
impl RecursiveRequestCallbacks for RecursiveRequestCallbacksFindNodes {
    fn on_request_start(&self, req: &RecursiveRequest<Self>, target_node: Id20, addr: SocketAddr) {
        let mut rt = req.dht.routing_table.write();
        match rt.add_node(target_node, addr) {
            InsertResult::WasExisting | InsertResult::ReplacedBad(_) | InsertResult::Added => {
                rt.mark_outgoing_request(&target_node);
            }
            InsertResult::Ignored => {}
        }
    }

    fn on_request_end(
        &self,
        req: &RecursiveRequest<Self>,
        target_node: Id20,
        _addr: SocketAddr,
        resp: &anyhow::Result<ResponseOrError>,
    ) {
        let mut table = req.dht.routing_table.write();
        match resp {
            // The id it was listed under is the one it answers with, or it is
            // not that node: one host cannot be many.
            Ok(ResponseOrError::Response(r)) if r.id != target_node => {
                trace!("{_addr} answered as {:?}, not {target_node:?}", r.id);
                table.remove_node(&target_node);
            }
            Ok(_) => {
                table.mark_response(&target_node);
            }
            Err(_) => {
                table.mark_error(&target_node);
            }
        }
    }
}

struct RecursiveRequest<C: RecursiveRequestCallbacks> {
    max_depth: usize,
    useful_nodes_limit: usize,
    info_hash: Id20,
    request: Request,
    dht: Arc<DhtState>,
    useful_nodes: RwLock<Vec<MaybeUsefulNode>>,
    peer_tx: tokio::sync::mpsc::UnboundedSender<SocketAddr>,
    node_tx: tokio::sync::mpsc::Sender<(Option<Id20>, SocketAddr, usize)>,
    callbacks: C,
}

/// Ceiling on get_peers requests in flight at once. Reached only when the DHT
/// answers slower than the recursion discovers nodes; the excess waits in the
/// channel below instead of being turned into live futures (each of which
/// carries a tracing span and a routing-table entry).
const MAX_INFLIGHT_REQUESTS: usize = 256;

/// Ceiling on nodes queued for querying. Full means the recursion is running
/// ahead of the network; dropping the newest node is correct here -- DHT
/// discovery is lossy by design and the root nodes are re-seeded every
/// REQUERY_INTERVAL.
const MAX_QUEUED_NODES: usize = 1024;

pub struct RequestPeersStream {
    rx: tokio::sync::mpsc::UnboundedReceiver<SocketAddr>,
    cancel_join_handle: tokio::task::JoinHandle<()>,
}

impl RequestPeersStream {
    fn new(
        dht: Arc<DhtState>,
        info_hash: Id20,
        announce_port: Option<u16>,
        scrape: Option<ScrapeHooks>,
    ) -> Self {
        let (peer_tx, peer_rx) = unbounded_channel();
        let (node_tx, node_rx) = channel(MAX_QUEUED_NODES);
        let rp = Arc::new(RecursiveRequest {
            max_depth: 4,
            info_hash,
            useful_nodes_limit: 256,
            request: Request::GetPeers(info_hash),
            dht,
            useful_nodes: RwLock::new(Vec::new()),
            peer_tx,
            node_tx,
            callbacks: RecursiveRequestCallbacksGetPeers {
                min_distance_to_announce: Id20::from_str(
                    "0000ffffffffffffffffffffffffffffffffffff",
                )
                .unwrap(),
                announce_port,
                scrape,
            },
        });
        let join_handle = rp.request_peers_forever(node_rx);
        Self {
            rx: peer_rx,
            cancel_join_handle: join_handle,
        }
    }
}

impl Drop for RequestPeersStream {
    fn drop(&mut self) {
        self.cancel_join_handle.abort();
    }
}

impl Stream for RequestPeersStream {
    type Item = SocketAddr;

    #[inline(never)]
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

impl RecursiveRequest<RecursiveRequestCallbacksFindNodes> {
    async fn find_node_for_routing_table(
        dht: Arc<DhtState>,
        target: Id20,
        addrs: impl Iterator<Item = SocketAddr>,
    ) -> anyhow::Result<()> {
        let (node_tx, mut node_rx) = channel(MAX_QUEUED_NODES);
        let req = RecursiveRequest {
            max_depth: 4,
            info_hash: target,
            request: Request::FindNode(target),
            dht,
            useful_nodes_limit: 32,
            useful_nodes: RwLock::new(Vec::new()),
            peer_tx: unbounded_channel().0,
            node_tx,
            callbacks: RecursiveRequestCallbacksFindNodes {},
        };

        let request_one = |id, addr, depth| {
            req.request_one(id, addr, depth)
                .map_err(|e| {
                    debug!("error: {e:#}");
                    e
                })
                .instrument(error_span!(
                    "find_node",
                    target = format!("{target:?}"),
                    addr = addr.to_string()
                ))
        };

        let mut futs = FuturesUnordered::new();

        let mut initial_addrs = 0;
        for addr in addrs {
            futs.push(request_one(None, addr, 0));
            initial_addrs += 1;
        }

        let mut successes = 0;
        let mut errors = 0;

        loop {
            tokio::select! {
                biased;

                r = node_rx.recv(), if futs.len() < MAX_INFLIGHT_REQUESTS => {
                    let (id, addr, depth) = r.unwrap();
                    futs.push(request_one(id, addr, depth))
                },
                f = futs.next() => {
                    let f = match f {
                        Some(f) => f,
                        None => {
                            // find_node recursion finished.
                            break;
                        }
                    };
                    if f.is_ok() {
                        successes += 1;
                    } else {
                        errors += 1;
                    }
                }
            }
        }
        if successes == 0 {
            bail!("no successful lookups, errors = {errors}");
        }
        debug!(
            "finished, successes = {successes}, errors = {errors}, initial_addrs = {initial_addrs}"
        );
        Ok(())
    }
}

impl RecursiveRequest<RecursiveRequestCallbacksGetPeers> {
    fn request_peers_forever(
        self: &Arc<Self>,
        mut node_rx: tokio::sync::mpsc::Receiver<(Option<Id20>, SocketAddr, usize)>,
    ) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        spawn(
            debug_span!(parent: None, "get_peers", info_hash = format!("{:?}", self.info_hash)),
            async move {
                let this = &this;
                // Looper adds root nodes to the queue every 60 seconds.
                let looper = {
                    async move {
                        let mut iteration = 0;
                        let mut scrape = ScrapeSchedule::default();
                        loop {
                            trace!("iteration {}", iteration);
                            if iteration > 0 && this.callbacks.scrape.is_some() {
                                this.start_scrape(&mut scrape);
                            }
                            let sleep = match this.get_peers_root() {
                                Ok(0) => Duration::from_secs(1),
                                Ok(n) if n < 8 => REQUERY_INTERVAL / 8 * (n as u32),
                                Ok(_) => REQUERY_INTERVAL,
                                Err(e) => {
                                    error!("error in get_peers_root(): {e:#}");
                                    return Err::<(), anyhow::Error>(e);
                                }
                            };
                            tokio::time::sleep(sleep).await;
                            iteration += 1;
                        }
                    }
                };
                tokio::pin!(looper);

                let mut futs = FuturesUnordered::new();
                loop {
                    tokio::select! {
                        addr = node_rx.recv(), if futs.len() < MAX_INFLIGHT_REQUESTS => {
                            let (id, addr, depth) = addr.unwrap();
                            futs.push(
                                this.request_one(id, addr, depth)
                                    .map_err(|e| debug!("error: {e:#}"))
                                    .instrument(debug_span!("addr", addr=addr.to_string()))
                            );
                        }
                        Some(_) = futs.next(), if !futs.is_empty() => {}
                        r = &mut looper => {
                            return r
                        }
                    }
                }
            },
        )
    }

    /// Scrape the closest nodes that answered, in the background, when the
    /// schedule says so. The queries are separate from the search's own, which
    /// never ask for a scrape: libtorrent answers one with filters *instead of*
    /// the peers.
    fn start_scrape(self: &Arc<Self>, schedule: &mut ScrapeSchedule) {
        let now = Instant::now();
        if !schedule.due(now) {
            return;
        }
        let Some(hooks) = &self.callbacks.scrape else {
            return;
        };
        if !(hooks.wanted)() {
            return;
        }
        let targets = closest_responders(&self.useful_nodes.read(), self.info_hash);
        if targets.is_empty() {
            return;
        }
        // Last, so that a torrent that would not scrape takes no room from one that would.
        if !self.dht.scrape_budget.lock().take(now) {
            return;
        }
        let this = self.clone();
        schedule.last = Some(now);
        schedule.running = Some(AbortOnDrop(spawn(
            debug_span!(parent: None, "scrape", info_hash = format!("{:?}", self.info_hash)),
            async move {
                if let Some(estimate) = this.dht.scrape_nodes(this.info_hash, &targets).await {
                    if let Some(hooks) = &this.callbacks.scrape {
                        (hooks.sink)(estimate);
                    }
                }
                Ok(())
            },
        )));
    }

    fn get_peers_root(&self) -> anyhow::Result<usize> {
        let mut count = 0;
        for (id, addr) in self
            .dht
            .routing_table
            .read()
            .sorted_by_distance_from(self.info_hash)
            .iter()
            .map(|n| (n.id(), n.addr()))
            .take(8)
        {
            // Bounded queue: drop the node instead of growing the backlog.
            if self.node_tx.try_send((Some(id), addr, 0)).is_ok() {
                count += 1;
            }
        }
        Ok(count)
    }
}

impl<C: RecursiveRequestCallbacks> RecursiveRequest<C> {
    async fn request_one(
        &self,
        id: Option<Id20>,
        addr: SocketAddr,
        depth: usize,
    ) -> anyhow::Result<()> {
        if let Some(id) = id {
            self.callbacks.on_request_start(self, id, addr);
        }

        let response = self
            .dht
            .request(self.request.clone(), addr)
            .await
            .inspect(|r| {
                self.mark_node_responded(addr, r);
            });
        if let Some(id) = id {
            self.callbacks.on_request_end(self, id, addr, &response);
        }

        let response = match response {
            Ok(ResponseOrError::Response(r)) => r,
            Ok(ResponseOrError::Error(e)) => bail!("error response: {:?}", e),
            Err(e) => {
                self.mark_node_error(addr);
                return Err(e);
            }
        };

        if let Some(peers) = response.values {
            for peer in peers {
                if !listed_addr_is_usable(addr.ip(), &peer.addr) {
                    continue;
                }
                self.peer_tx.send(SocketAddr::V4(peer.addr))?;
            }
        }

        if let Some(nodes) = response.nodes {
            for node in nodes.nodes {
                if !listed_addr_is_usable(addr.ip(), &node.addr) {
                    continue;
                }
                let addr = SocketAddr::V4(node.addr);
                let should_request = self.should_request_node(node.id, addr, depth);
                trace!(
                    "should_request={}, id={:?}, addr={}, depth={}/{}",
                    should_request,
                    node.id,
                    addr,
                    depth,
                    self.max_depth
                );
                if should_request {
                    // Bounded queue: drop rather than grow (see get_peers_root).
                    let _ = self.node_tx.try_send((Some(node.id), addr, depth + 1));
                }
            }
        }
        Ok(())
    }

    fn mark_node_error(&self, addr: SocketAddr) -> bool {
        self.useful_nodes
            .write()
            .iter_mut()
            .find(|n| n.addr == addr)
            .map(|n| {
                n.errors_in_a_row += 1;
            })
            .is_some()
    }

    fn mark_node_responded(&self, addr: SocketAddr, response: &ResponseOrError) -> bool {
        self.useful_nodes
            .write()
            .iter_mut()
            .find(|n| n.addr == addr)
            .map(|node| {
                node.last_response = Some(Instant::now());
                node.errors_in_a_row = 0;
                match response {
                    ResponseOrError::Response(r) => {
                        node.returned_peers =
                            r.values.as_ref().map(|c| !c.is_empty()).unwrap_or(false)
                    }
                    ResponseOrError::Error(_) => {
                        node.returned_peers = false;
                    }
                }
            })
            .is_some()
    }

    fn should_request_node(&self, node_id: Id20, addr: SocketAddr, depth: usize) -> bool {
        if depth >= self.max_depth {
            return false;
        }

        let mut closest_nodes = self.useful_nodes.write();

        // If recently requested, ignore
        if let Some(existing) = closest_nodes.iter_mut().find(|n| n.id == node_id) {
            if existing.last_request.elapsed() > Duration::from_secs(60) {
                existing.last_request = Instant::now();
                return true;
            }
            return false;
        }

        closest_nodes.push(MaybeUsefulNode {
            id: node_id,
            addr,
            last_request: Instant::now(),
            last_response: None,
            returned_peers: false,
            errors_in_a_row: 0,
        });

        closest_nodes.sort_by_key(|n| {
            let has_returned_peers_desc = Reverse(n.returned_peers);
            let has_responded_desc = Reverse(n.last_response.is_some() as u8);
            let distance = n.id.distance(&self.info_hash);
            let freshest_response = n
                .last_response
                .map(|r| r.elapsed())
                .unwrap_or(Duration::MAX);
            (
                has_returned_peers_desc,
                has_responded_desc,
                distance,
                freshest_response,
            )
        });
        if closest_nodes.len() > self.useful_nodes_limit {
            let popped = closest_nodes.pop().unwrap();
            if popped.id == node_id {
                return false;
            }
        }
        true
    }
}

pub struct DhtState {
    id: Id20,
    next_transaction_id: AtomicU16,

    // Created requests: (transaction_id, addr) => Requests.
    // If we get a response, it gets removed from here.
    inflight_by_transaction_id: DashMap<(u16, SocketAddr), OutstandingRequest>,

    routing_table: RwLock<RoutingTable>,
    listen_addr: SocketAddr,

    // Sending requests to the worker.
    rate_limiter: RateLimiter,
    // This is to send raw messages
    worker_sender: UnboundedSender<WorkerSendRequest>,

    cancellation_token: CancellationToken,

    pub(crate) peer_store: PeerStore,

    /// Scrapes started in the current minute, for the whole node.
    scrape_budget: parking_lot::Mutex<ScrapeBudget>,

    /// Per source IP, for the queries we are sent.
    query_limiter: parking_lot::Mutex<QueryLimiter>,
}

impl DhtState {
    fn new_internal(
        id: Id20,
        sender: UnboundedSender<WorkerSendRequest>,
        routing_table: Option<RoutingTable>,
        listen_addr: SocketAddr,
        peer_store: PeerStore,
        cancellation_token: CancellationToken,
    ) -> Self {
        let routing_table = routing_table.unwrap_or_else(|| RoutingTable::new(id, None));
        Self {
            id,
            // Hydra/Typhon patch: random start, so the first tids say nothing about
            // when this node came up.
            next_transaction_id: AtomicU16::new(rand::random()),
            inflight_by_transaction_id: Default::default(),
            routing_table: RwLock::new(routing_table),
            worker_sender: sender,
            listen_addr,
            rate_limiter: make_rate_limiter(),
            peer_store,
            cancellation_token,
            scrape_budget: Default::default(),
            query_limiter: Default::default(),
        }
    }

    async fn request(&self, request: Request, addr: SocketAddr) -> anyhow::Result<ResponseOrError> {
        self.rate_limiter.acquire_one().await;
        let (tid, message) = self.create_request(request);
        let key = (tid, addr);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.inflight_by_transaction_id
            .insert(key, OutstandingRequest { done: tx });
        trace!("sending {message:?}");
        match self.worker_sender.send(WorkerSendRequest {
            our_tid: Some(tid),
            message,
            addr,
        }) {
            Ok(_) => {}
            Err(e) => {
                self.inflight_by_transaction_id.remove(&key);
                return Err(e.into());
            }
        };
        match tokio::time::timeout(RESPONSE_TIMEOUT, rx).await {
            Ok(Ok(r)) => r.map(|r| {
                trace!("received {r:?}");
                r
            }),
            Ok(Err(e)) => {
                self.inflight_by_transaction_id.remove(&key);
                warn!("recv error, did not expect this: {:?}", e);
                Err(e.into())
            }
            Err(_) => {
                self.inflight_by_transaction_id.remove(&key);
                bail!("timeout ({RESPONSE_TIMEOUT:?})")
            }
        }
    }

    fn create_request(&self, request: Request) -> (u16, Message<ByteBufOwned>) {
        let transaction_id = self.next_transaction_id.fetch_add(1, Ordering::Relaxed);
        let transaction_id_buf = [(transaction_id >> 8) as u8, (transaction_id & 0xff) as u8];

        let message = match request {
            Request::GetPeers(info_hash) => Message {
                transaction_id: ByteBufOwned::from(transaction_id_buf.as_ref()),
                version: None,
                ip: None,
                kind: MessageKind::GetPeersRequest(GetPeersRequest {
                    id: self.id,
                    info_hash,
                    scrape: None,
                }),
            },
            Request::Scrape(info_hash) => Message {
                transaction_id: ByteBufOwned::from(transaction_id_buf.as_ref()),
                version: None,
                ip: None,
                kind: MessageKind::GetPeersRequest(GetPeersRequest {
                    id: self.id,
                    info_hash,
                    scrape: Some(1),
                }),
            },
            Request::FindNode(target) => Message {
                transaction_id: ByteBufOwned::from(transaction_id_buf.as_ref()),
                version: None,
                ip: None,
                kind: MessageKind::FindNodeRequest(FindNodeRequest {
                    id: self.id,
                    target,
                }),
            },
            Request::Ping => Message {
                transaction_id: ByteBufOwned::from(transaction_id_buf.as_ref()),
                version: None,
                ip: None,
                kind: MessageKind::PingRequest(PingRequest { id: self.id }),
            },
            Request::Announce {
                info_hash,
                token,
                port,
            } => Message {
                kind: MessageKind::AnnouncePeer(AnnouncePeer {
                    id: self.id,
                    implied_port: 0,
                    info_hash,
                    port,
                    token,
                }),
                transaction_id: ByteBufOwned::from(transaction_id_buf.as_ref()),
                version: None,
                ip: None,
            },
        };
        (transaction_id, message)
    }

    fn on_received_message(
        self: &Arc<Self>,
        msg: Message<ByteBufOwned>,
        addr: SocketAddr,
    ) -> anyhow::Result<()> {
        let generate_compact_nodes = |target| {
            let nodes = self
                .routing_table
                .read()
                .sorted_by_distance_from(target)
                .into_iter()
                .filter_map(|r| {
                    Some(Node {
                        id: r.id(),
                        addr: match r.addr() {
                            SocketAddr::V4(v4) => v4,
                            SocketAddr::V6(_) => return None,
                        },
                    })
                })
                .take(8)
                .collect::<Vec<_>>();
            CompactNodeInfo { nodes }
        };

        match &msg.kind {
            // If it's a response to a request we made, find the request task, notify it with the response,
            // and let it handle it.
            MessageKind::Error(_) | MessageKind::Response(_) => {
                let tid = msg.get_our_transaction_id().context("bad transaction id")?;
                let request = match self
                    .inflight_by_transaction_id
                    .remove(&(tid, addr))
                    .map(|(_, v)| v)
                {
                    Some(req) => req,
                    None => {
                        bail!("outstanding request not found. Message: {:?}", msg)
                    }
                };

                let response_or_error = match msg.kind {
                    MessageKind::Error(e) => ResponseOrError::Error(e),
                    MessageKind::Response(r) => ResponseOrError::Response(r),
                    _ => unreachable!(),
                };
                match request.done.send(Ok(response_or_error)) {
                    Ok(_) => {}
                    Err(e) => {
                        debug!(
                            "recieved response, but the receiver task is closed: {:?}",
                            e
                        );
                    }
                }
                return Ok(());
            }
            _ => {}
        };

        if !self.query_limiter.lock().allow(addr.ip(), Instant::now()) {
            trace!("query from {addr} over the per-source limit, not answered");
            return Ok(());
        }
        trace!("received query from {addr}: {msg:?}");

        match &msg.kind {
            // Otherwise, respond to a query.
            MessageKind::PingRequest(req) => {
                let message = Message {
                    transaction_id: msg.transaction_id,
                    version: None,
                    ip: None,
                    kind: MessageKind::Response(bprotocol::Response {
                        id: self.id,
                        ..Default::default()
                    }),
                };
                self.routing_table.write().mark_last_query(&req.id);
                self.worker_sender.send(WorkerSendRequest {
                    our_tid: None,
                    message,
                    addr,
                })?;
                Ok(())
            }
            MessageKind::AnnouncePeer(ann) => {
                self.routing_table.write().mark_last_query(&ann.id);
                let added = self.peer_store.store_peer(ann, addr);
                trace!("{addr}: added_peer={added}, announce={ann:?}");
                let message = Message {
                    transaction_id: msg.transaction_id,
                    version: None,
                    ip: None,
                    kind: MessageKind::Response(bprotocol::Response {
                        id: self.id,
                        ..Default::default()
                    }),
                };
                self.worker_sender.send(WorkerSendRequest {
                    our_tid: None,
                    message,
                    addr,
                })?;
                Ok(())
            }
            MessageKind::GetPeersRequest(req) => {
                let compact_node_info = generate_compact_nodes(req.info_hash);
                let compact_peer_info = self.peer_store.get_for_info_hash(req.info_hash);
                self.routing_table.write().mark_last_query(&req.id);
                let message = Message {
                    transaction_id: msg.transaction_id,
                    version: None,
                    ip: None,
                    kind: MessageKind::Response(bprotocol::Response {
                        id: self.id,
                        nodes: Some(compact_node_info),
                        values: Some(compact_peer_info),
                        token: Some(ByteBufOwned::from(
                            &self.peer_store.gen_token_for(req.id, addr)[..],
                        )),
                        ..Default::default()
                    }),
                };
                self.worker_sender.send(WorkerSendRequest {
                    our_tid: None,
                    message,
                    addr,
                })?;
                Ok(())
            }
            MessageKind::FindNodeRequest(req) => {
                let compact_node_info = generate_compact_nodes(req.target);
                self.routing_table.write().mark_last_query(&req.id);
                let message = Message {
                    transaction_id: msg.transaction_id,
                    version: None,
                    ip: None,
                    kind: MessageKind::Response(bprotocol::Response {
                        id: self.id,
                        nodes: Some(compact_node_info),
                        ..Default::default()
                    }),
                };
                self.worker_sender.send(WorkerSendRequest {
                    our_tid: None,
                    message,
                    addr,
                })?;
                Ok(())
            }
            _ => unreachable!(),
        }
    }

    pub fn get_stats(&self) -> DhtStats {
        DhtStats {
            id: self.id,
            outstanding_requests: self.inflight_by_transaction_id.len(),
            routing_table_size: self.routing_table.read().len(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Request {
    GetPeers(Id20),
    /// A get_peers that asks for BEP 33 filters. Sent apart from the search.
    Scrape(Id20),
    FindNode(Id20),
    Announce {
        info_hash: Id20,
        token: ByteBufOwned,
        port: u16,
    },
    Ping,
}

enum ResponseOrError {
    Response(Response<ByteBufOwned>),
    Error(ErrorDescription<ByteBufOwned>),
}

impl core::fmt::Debug for ResponseOrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Response(r) => write!(f, "{r:?}"),
            Self::Error(e) => write!(f, "{e:?}"),
        }
    }
}

struct DhtWorker {
    socket: UdpSocket,
    dht: Arc<DhtState>,
}

impl DhtWorker {
    fn on_send_error(&self, tid: u16, addr: SocketAddr, err: anyhow::Error) {
        if let Some((_, OutstandingRequest { done })) =
            self.dht.inflight_by_transaction_id.remove(&(tid, addr))
        {
            let _ = done.send(Err(err)).is_err();
        };
    }

    async fn bootstrap_hostname(&self, hostname: &str) -> anyhow::Result<()> {
        let addrs = tokio::net::lookup_host(hostname)
            .await
            .with_context(|| format!("error looking up {}", hostname))?;
        RecursiveRequest::find_node_for_routing_table(self.dht.clone(), self.dht.id, addrs).await
    }

    async fn bootstrap_hostname_with_backoff(&self, addr: &str) -> anyhow::Result<()> {
        let mut backoff = ExponentialBackoffBuilder::new()
            .with_initial_interval(Duration::from_secs(10))
            .with_multiplier(1.5)
            .with_max_interval(Duration::from_secs(60))
            .with_max_elapsed_time(Some(Duration::from_secs(86400)))
            .build();

        loop {
            let backoff = match self
                .bootstrap_hostname(addr)
                .instrument(error_span!("bootstrap", hostname = addr))
                .await
            {
                Ok(_) => return Ok(()),
                Err(e) => {
                    warn!("error: {}", e);
                    backoff.next_backoff()
                }
            };
            if let Some(backoff) = backoff {
                tokio::time::sleep(backoff).await;
                continue;
            }
            bail!("bootstrap failed")
        }
    }

    async fn bootstrap(&self, bootstrap_addrs: &[String]) -> anyhow::Result<()> {
        let mut futs = FuturesUnordered::new();

        for addr in bootstrap_addrs.iter() {
            futs.push(self.bootstrap_hostname_with_backoff(addr));
        }
        let mut successes = 0;
        while let Some(resp) = futs.next().await {
            if resp.is_ok() {
                successes += 1
            }
        }
        if successes == 0 {
            bail!("bootstrapping failed")
        }
        Ok(())
    }

    async fn bucket_refresher(&self) -> anyhow::Result<()> {
        let (tx, mut rx) = unbounded_channel();

        let mut futs = FuturesUnordered::new();
        let filler = async {
            let mut interval = tokio::time::interval(INACTIVITY_TIMEOUT);
            interval.tick().await;
            let mut iteration = 0;
            loop {
                interval.tick().await;
                let mut found = 0;
                for bucket in self.dht.routing_table.read().iter_buckets() {
                    if bucket.leaf.last_refreshed.elapsed() < INACTIVITY_TIMEOUT {
                        continue;
                    }
                    found += 1;
                    let random_id = bucket.random_within();
                    tx.send(random_id).unwrap();
                }
                trace!("iteration {}, refreshing {} buckets", iteration, found);
                iteration += 1;
            }
        };

        tokio::pin!(filler);

        loop {
            tokio::select! {
                _ = &mut filler => {},
                random_id = rx.recv() => {
                    let random_id = random_id.unwrap();
                    let addrs = self
                        .dht
                        .routing_table
                        .read()
                        .sorted_by_distance_from(random_id)
                        .iter()
                        .map(|n| n.addr())
                        .take(8).collect::<Vec<_>>();
                    futs.push(
                        RecursiveRequest::find_node_for_routing_table(
                            self.dht.clone(), random_id, addrs.into_iter()
                        ).instrument(error_span!("refresh_bucket"))
                    );
                },
                _ = futs.next(), if !futs.is_empty() => {},
            }
        }
    }

    async fn pinger(&self) -> anyhow::Result<()> {
        let mut futs = FuturesUnordered::new();
        let mut interval = tokio::time::interval(INACTIVITY_TIMEOUT / 4);
        let (tx, mut rx) = unbounded_channel();
        let looper = async {
            let mut iteration = 0;
            loop {
                interval.tick().await;
                let mut found = 0;
                let now = Instant::now();
                for node in self.dht.routing_table.read().iter() {
                    if matches!(
                        node.status(now),
                        NodeStatus::Questionable | NodeStatus::Unknown
                    ) {
                        found += 1;
                        tx.send((node.id(), node.addr())).unwrap();
                    }
                }
                trace!("iteration {}, pinging {} nodes", iteration, found);
                iteration += 1;
            }
        };

        tokio::pin!(looper);

        loop {
            tokio::select! {
                _ = &mut looper => {},
                r = rx.recv() => {
                    let (id, addr) = r.unwrap();
                    futs.push(async move {
                        self.dht.routing_table.write().mark_outgoing_request(&id);
                        match self.dht.request(Request::Ping, addr).await {
                            Ok(ResponseOrError::Response(r)) if r.id != id => {
                                self.dht.routing_table.write().remove_node(&id);
                            },
                            Ok(_) => {
                                self.dht.routing_table.write().mark_response(&id);
                            },
                            Err(e) => {
                                self.dht.routing_table.write().mark_error(&id);
                                debug!("error: {e:#}");
                            }
                        }
                    }.instrument(error_span!("ping", addr=addr.to_string())))
                },
                _ = futs.next(), if !futs.is_empty() => {},
            }
        }
    }

    async fn framer(
        &self,
        socket: &UdpSocket,
        mut input_rx: UnboundedReceiver<WorkerSendRequest>,
        output_tx: Sender<(Message<ByteBufOwned>, SocketAddr)>,
    ) -> anyhow::Result<()> {
        let writer = async {
            let mut buf = Vec::new();
            while let Some(WorkerSendRequest {
                our_tid,
                message,
                addr,
            }) = input_rx.recv().await
            {
                if our_tid.is_none() {
                    trace!("{}: sending {:?}", addr, &message);
                }
                buf.clear();
                bprotocol::serialize_message(
                    &mut buf,
                    message.transaction_id,
                    message.version,
                    message.ip,
                    message.kind,
                )
                .unwrap();
                if let Err(e) = socket.send_to(&buf, addr).await {
                    debug!("error sending to {addr}: {e:#}");
                    if let Some(tid) = our_tid {
                        self.on_send_error(tid, addr, e.into());
                    }
                }
            }
            Err::<(), _>(anyhow::anyhow!(
                "DHT UDP socket writer over, nowhere to read messages from"
            ))
        };
        let reader = async {
            let mut buf = vec![0u8; 16384];
            loop {
                let (size, addr) = match socket.recv_from(&mut buf).await {
                    Ok(v) => v,
                    // Hydra/Typhon patch (Windows): WSAECONNRESET (10054) following an ICMP
                    // port-unreachable is not fatal here — skip it and keep reading.
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                    Err(e) => return Err(e).context("error reading from UDP socket"),
                };
                match bprotocol::deserialize_message::<ByteBufOwned>(&buf[..size]) {
                    Ok(msg) => match output_tx.send((msg, addr)).await {
                        Ok(_) => {}
                        Err(_) => break,
                    },
                    Err(e) => debug!("{}: error deserializing incoming message: {}", addr, e),
                }
            }
            Err::<(), _>(anyhow::anyhow!(
                "DHT UDP socket reader over, nowhere to send responses to"
            ))
        };
        let result = tokio::select! {
            err = writer => err,
            err = reader => err,
        };
        result.context("DHT UDP framer closed")
    }

    async fn start(
        self,
        in_rx: UnboundedReceiver<WorkerSendRequest>,
        bootstrap_addrs: &[String],
    ) -> anyhow::Result<()> {
        let (out_tx, mut out_rx) = channel(1);
        let framer = self
            .framer(&self.socket, in_rx, out_tx)
            .instrument(debug_span!("dht_framer"));

        let bootstrap = self.bootstrap(bootstrap_addrs);
        let mut bootstrap_done = false;

        let response_reader = {
            let this = &self;
            async move {
                while let Some((response, addr)) = out_rx.recv().await {
                    if let Err(e) = this.dht.on_received_message(response, addr) {
                        debug!("error in on_response, addr={:?}: {}", addr, e)
                    }
                }
                Err::<(), _>(anyhow::anyhow!(
                    "closed response reader, nowhere to send results to, DHT closed"
                ))
            }
        }
        .instrument(debug_span!("dht_responese_reader"));

        let pinger = self.pinger().instrument(error_span!("pinger"));
        let bucket_refresher = self
            .bucket_refresher()
            .instrument(error_span!("bucket_refresher"));

        tokio::pin!(framer);
        tokio::pin!(bootstrap);
        tokio::pin!(response_reader);
        tokio::pin!(pinger);
        tokio::pin!(bucket_refresher);

        loop {
            tokio::select! {
                err = &mut framer => {
                    anyhow::bail!("framer quit: {:?}", err)
                },
                result = &mut bootstrap, if !bootstrap_done => {
                    bootstrap_done = true;
                    result?;
                },
                err = &mut pinger => {
                    anyhow::bail!("pinger quit: {:?}", err)
                },
                err = &mut bucket_refresher => {
                    anyhow::bail!("bucket_refresher quit: {:?}", err)
                },
                err = &mut response_reader => {anyhow::bail!("response reader quit: {:?}", err)}
            }
        }
    }
}

#[derive(Default)]
pub struct DhtConfig {
    pub peer_id: Option<Id20>,
    pub bootstrap_addrs: Option<Vec<String>>,
    pub routing_table: Option<RoutingTable>,
    pub listen_addr: Option<SocketAddr>,
    pub peer_store: Option<PeerStore>,
    pub cancellation_token: Option<CancellationToken>,
    /// Hydra/Typhon patch: pin the DHT socket to one network device
    /// (SO_BINDTODEVICE). An engine that leaves by a tunnel must not have its
    /// DHT leave by the host's default route: every node it talks to would
    /// learn the host's own address. Linux only; asking for it elsewhere is an
    /// error rather than an unpinned socket.
    pub bind_device: Option<String>,
}

impl DhtState {
    pub async fn new() -> anyhow::Result<Arc<Self>> {
        Self::with_config(DhtConfig::default()).await
    }
    pub fn cancellation_token(&self) -> &CancellationToken {
        &self.cancellation_token
    }

    #[inline(never)]
    pub fn with_config(mut config: DhtConfig) -> BoxFuture<'static, anyhow::Result<Arc<Self>>> {
        async move {
            let socket = match config.listen_addr {
                Some(addr) => UdpSocket::bind(addr)
                    .await
                    .with_context(|| format!("error binding socket, address {addr}")),
                None => UdpSocket::bind("0.0.0.0:0")
                    .await
                    .context("error binding socket, address 0.0.0.0:0"),
            }?;

            // Hydra/Typhon patch (Windows): suppress WSAECONNRESET (os error 10054) on this
            // UDP socket. An ICMP port-unreachable would otherwise fail the next recv and kill
            // the DHT reader. SIO_UDP_CONNRESET = FALSE restores Unix-like behaviour.
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawSocket;
                use windows_sys::Win32::Networking::WinSock::WSAIoctl;
                const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
                let enable: u32 = 0;
                let mut br: u32 = 0;
                // SAFETY: `socket` is a valid, open UDP socket.
                unsafe {
                    WSAIoctl(
                        socket.as_raw_socket() as _,
                        SIO_UDP_CONNRESET,
                        &enable as *const u32 as *const core::ffi::c_void,
                        core::mem::size_of::<u32>() as u32,
                        core::ptr::null_mut(),
                        0,
                        &mut br,
                        core::ptr::null_mut(),
                        None,
                    );
                }
            }

            // Fail rather than run unpinned: see `DhtConfig::bind_device`.
            if let Some(dev) = config.bind_device.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                socket
                    .bind_device(Some(dev.as_bytes()))
                    .with_context(|| format!("cannot pin the DHT socket to device {dev}"))?;
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                anyhow::bail!("cannot pin the DHT socket to device {dev}: not supported on this platform");
            }

            let listen_addr = socket
                .local_addr()
                .context("cannot determine UDP listen addr")?;
            info!("DHT listening on {:?}", listen_addr);

            // Hydra/Typhon patch: a node id is 20 random bytes, with no client
            // fingerprint in front of them.
            let peer_id = config.peer_id.unwrap_or_else(|| {
                let mut id = [0u8; 20];
                rand::rng().fill_bytes(&mut id);
                Id20::new(id)
            });
            info!("starting up DHT with peer id {:?}", peer_id);
            let bootstrap_addrs = config
                .bootstrap_addrs
                .unwrap_or_else(|| crate::DHT_BOOTSTRAP.iter().map(|v| v.to_string()).collect());

            let token = config.cancellation_token.take().unwrap_or_default();

            let (in_tx, in_rx) = unbounded_channel();
            let state = Arc::new(Self::new_internal(
                peer_id,
                in_tx,
                config.routing_table,
                listen_addr,
                config.peer_store.unwrap_or_else(|| PeerStore::new(peer_id)),
                token,
            ));

            spawn_with_cancel(error_span!("dht"), state.cancellation_token.clone(), {
                let state = state.clone();
                async move {
                    let worker = DhtWorker { socket, dht: state };
                    worker.start(in_rx, &bootstrap_addrs).await
                }
            });
            Ok(state)
        }
        .boxed()
    }

    pub fn get_peers(
        self: &Arc<Self>,
        info_hash: Id20,
        announce_port: Option<u16>,
    ) -> RequestPeersStream {
        RequestPeersStream::new(self.clone(), info_hash, announce_port, None)
    }

    /// `get_peers`, and BEP 33 estimates of the swarm reported to `sink`:
    /// after the search's first cycle, then at most every `SCRAPE_INTERVAL`,
    /// separate queries go to the (at most 8) nodes closest to the info hash
    /// that answered. `wanted` is asked before each one and says whether this
    /// swarm needs it. The whole node starts at most `MAX_SCRAPES_PER_WINDOW`
    /// a minute; a search that finds no room tries again at its next cycle.
    /// The search itself asks and walks exactly as `get_peers` does. Dropping
    /// the stream ends the scrapes.
    pub fn get_peers_scrape(
        self: &Arc<Self>,
        info_hash: Id20,
        announce_port: Option<u16>,
        wanted: impl Fn() -> bool + Send + Sync + 'static,
        sink: impl Fn(SwarmEstimate) + Send + Sync + 'static,
    ) -> RequestPeersStream {
        RequestPeersStream::new(
            self.clone(),
            info_hash,
            announce_port,
            Some(ScrapeHooks {
                wanted: Box::new(wanted),
                sink: Box::new(sink),
            }),
        )
    }

    /// Ask `addrs` for BEP 33 filters of `info_hash` (a get_peers with
    /// `scrape`), and estimate the swarm from the union of what comes back.
    /// None when no node returned usable filters. A node that does not know
    /// BEP 33, errors, or times out is left out; so is a filter that is not
    /// 256 bytes.
    pub(crate) async fn scrape_nodes(
        &self,
        info_hash: Id20,
        addrs: &[SocketAddr],
    ) -> Option<SwarmEstimate> {
        let requests = addrs
            .iter()
            .take(SCRAPE_NODES)
            .map(|addr| self.request(Request::Scrape(info_hash), *addr));
        Self::collect_scrapes(requests).await
    }

    async fn collect_scrapes(
        requests: impl Iterator<Item = impl std::future::Future<Output = anyhow::Result<ResponseOrError>>>,
    ) -> Option<SwarmEstimate> {
        // Each request waits for the same rate limiter. Only poll the requests
        // that woke up. The union of the filters is independent of arrival order.
        let mut answers = requests.collect::<FuturesUnordered<_>>();
        let mut union = ScrapeUnion::default();
        while let Some(answer) = answers.next().await {
            if let Ok(ResponseOrError::Response(r)) = answer {
                union.add(
                    r.bf_sd.as_ref().map(|b| b.as_ref()),
                    r.bf_pe.as_ref().map(|b| b.as_ref()),
                );
            }
        }
        union.estimate()
    }

    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn stats(&self) -> DhtStats {
        self.get_stats()
    }

    pub fn with_routing_table<R, F: FnOnce(&RoutingTable) -> R>(&self, f: F) -> R {
        f(&self.routing_table.read())
    }

    pub fn clone_routing_table(&self) -> RoutingTable {
        self.routing_table.read().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_scrape_reply_does_not_repoll_a_sleeping_sibling() {
        let polls = std::cell::Cell::new(0);
        let (first, rx1) = tokio::sync::oneshot::channel::<()>();
        let (second, rx2) = tokio::sync::oneshot::channel::<()>();
        let requests = [rx1, rx2].into_iter().enumerate().map(|(i, mut rx)| {
            let polls = &polls;
            futures::future::poll_fn(move |cx| {
                if i == 0 {
                    polls.set(polls.get() + 1);
                }
                rx.poll_unpin(cx).map(|_| Err(anyhow::anyhow!("no filters")))
            })
        });
        let result = DhtState::collect_scrapes(requests);
        tokio::pin!(result);
        assert!(futures::poll!(&mut result).is_pending());
        assert_eq!(polls.get(), 1);
        second.send(()).unwrap();
        assert!(futures::poll!(&mut result).is_pending());
        assert_eq!(polls.get(), 1);
        first.send(()).unwrap();
        assert!(result.await.is_none());
        assert_eq!(polls.get(), 2);
    }

    async fn local_node() -> Arc<DhtState> {
        DhtState::with_config(DhtConfig {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            bootstrap_addrs: Some(vec![]),
            ..Default::default()
        })
        .await
        .unwrap()
    }

    // The node id must not carry a client fingerprint ("-rQ....-").
    #[tokio::test]
    async fn node_id_has_no_client_prefix() {
        for _ in 0..8 {
            let node = local_node().await;
            assert_ne!(&node.id.0[..3], b"-rQ", "node id {:?} has a client prefix", node.id);
            node.cancellation_token().cancel();
        }
    }

    // The transaction id counter must not start at the same value on every node.
    #[tokio::test]
    async fn transaction_counter_starts_random() {
        let mut starts = std::collections::HashSet::new();
        for _ in 0..8 {
            let node = local_node().await;
            starts.insert(node.next_transaction_id.load(Ordering::Relaxed));
            node.cancellation_token().cancel();
        }
        assert!(starts.len() > 1, "every node started its tid counter at {starts:?}");
    }

    fn node_at(id_first_byte: u8, port: u16, answered: bool, errors: usize) -> MaybeUsefulNode {
        let mut id = [0u8; 20];
        id[0] = id_first_byte;
        MaybeUsefulNode {
            id: Id20::new(id),
            addr: SocketAddr::from(([10, 0, 0, 1], port)),
            last_request: Instant::now(),
            last_response: answered.then(Instant::now),
            errors_in_a_row: errors,
            returned_peers: false,
        }
    }

    // The scrape goes to the closest nodes that answered, 8 at most.
    #[test]
    fn the_scrape_targets_are_the_closest_nodes_that_answered() {
        let ih = Id20::new([0u8; 20]);
        let mut nodes: Vec<_> = (1..=12u8).map(|i| node_at(i, i as u16, true, 0)).collect();
        nodes.push(node_at(0, 100, false, 0)); // closest, never answered
        nodes.push(node_at(0, 101, true, 2)); // closest, failing
        let ports: Vec<u16> = closest_responders(&nodes, ih).iter().map(|a| a.port()).collect();
        assert_eq!(ports, (1..=8).collect::<Vec<u16>>());
    }

    // A scrape is due after the first cycle, then at most once per interval,
    // and not while the last one is still out.
    #[tokio::test]
    async fn a_scrape_is_due_once_per_interval_and_never_twice_at_a_time() {
        let t0 = Instant::now();
        let mut s = ScrapeSchedule::default();
        assert!(s.due(t0), "nothing sent yet");
        s.last = Some(t0);
        assert!(!s.due(t0 + SCRAPE_INTERVAL - Duration::from_secs(1)));
        assert!(s.due(t0 + SCRAPE_INTERVAL));
        s.running = Some(AbortOnDrop(tokio::spawn(std::future::pending::<()>())));
        assert!(!s.due(t0 + SCRAPE_INTERVAL * 2), "the last scrape has not ended");
    }

    // The search's own get_peers never carries `scrape`: libtorrent answers a
    // scrape with filters instead of the peers.
    #[tokio::test]
    async fn the_search_request_carries_no_scrape_and_the_scrape_request_does() {
        let node = local_node().await;
        let ih = Id20::new([7u8; 20]);
        let encode = |req: Request| {
            let (_, m) = node.create_request(req);
            let mut buf = Vec::new();
            bprotocol::serialize_message(&mut buf, m.transaction_id, m.version, m.ip, m.kind)
                .unwrap();
            buf
        };
        let search = encode(Request::GetPeers(ih));
        assert!(!String::from_utf8_lossy(&search).contains("scrape"), "{search:?}");
        let scrape = encode(Request::Scrape(ih));
        assert!(
            String::from_utf8_lossy(&scrape).contains("6:scrapei1e"),
            "{scrape:?}"
        );
        node.cancellation_token().cancel();
    }

    /// A UDP node that answers every get_peers like a BEP 33 node: with
    /// filters when asked to scrape, with `values` otherwise. Counts both.
    async fn fake_bep33_node(
        bf_sd: Vec<u8>,
        bf_pe: Vec<u8>,
    ) -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let scrapes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = scrapes.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf).await else { return };
                let Ok(msg) = bprotocol::deserialize_message::<ByteBufOwned>(&buf[..n]) else {
                    continue;
                };
                let mut resp = bprotocol::Response::<ByteBufOwned> {
                    id: Id20::new([9u8; 20]),
                    ..Default::default()
                };
                // Bootstrap pings and find_nodes get a plain answer.
                let scrape = match &msg.kind {
                    MessageKind::GetPeersRequest(req) => req.scrape,
                    _ => None,
                };
                if !matches!(msg.kind, MessageKind::GetPeersRequest(_)) {
                    resp.nodes = Some(bprotocol::CompactNodeInfo { nodes: vec![] });
                } else if scrape == Some(1) {
                    counted.fetch_add(1, Ordering::Relaxed);
                    resp.bf_sd = Some(ByteBufOwned::from(&bf_sd[..]));
                    resp.bf_pe = Some(ByteBufOwned::from(&bf_pe[..]));
                } else {
                    resp.values = Some(vec![]);
                }
                let mut out = Vec::new();
                bprotocol::serialize_message(
                    &mut out,
                    msg.transaction_id,
                    None,
                    None,
                    MessageKind::Response(resp),
                )
                .unwrap();
                let _ = sock.send_to(&out, from).await;
            }
        });
        (addr, scrapes)
    }

    // Two nodes, one with an empty seed filter: the union is read and the
    // estimate comes out; a node with no filters is ignored without error.
    #[tokio::test]
    async fn a_scrape_unions_the_filters_of_the_nodes_that_answer() {
        let mut seeds = vec![0u8; 256];
        seeds[0] = 0b0000_0001;
        let mut other = vec![0u8; 256];
        other[1] = 0b0000_0001;
        let (a, hits_a) = fake_bep33_node(seeds, vec![0u8; 256]).await;
        let (b, hits_b) = fake_bep33_node(other, vec![0u8; 256]).await;
        let (wrong, _) = fake_bep33_node(vec![0u8; 100], vec![0u8; 100]).await;
        // The node bootstraps through the first fake one: without a
        // bootstrap that answers, its worker stops at once.
        let node = DhtState::with_config(DhtConfig {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            bootstrap_addrs: Some(vec![a.to_string()]),
            ..Default::default()
        })
        .await
        .unwrap();
        let est = node
            .scrape_nodes(Id20::new([1u8; 20]), &[a, b, wrong])
            .await
            .expect("two nodes answered with filters");
        // 2 bits set in the seed union: about one address.
        assert_eq!((est.seeds, est.leechers, est.saturated), (1, 0, false));
        assert_eq!(hits_a.load(Ordering::Relaxed), 1);
        assert_eq!(hits_b.load(Ordering::Relaxed), 1);

        // Nobody usable: no estimate.
        let none = node.scrape_nodes(Id20::new([1u8; 20]), &[wrong]).await;
        assert!(none.is_none());
        node.cancellation_token().cancel();
    }

    /// A DHT node bootstrapped through a fake BEP 33 node, and a function that
    /// opens a search of that node over the fake one, as a responder, with
    /// `wanted` as the caller's answer.
    async fn node_over_fake() -> (
        Arc<DhtState>,
        Arc<std::sync::atomic::AtomicUsize>,
        impl Fn(Arc<std::sync::atomic::AtomicBool>) -> Arc<RecursiveRequest<RecursiveRequestCallbacksGetPeers>>,
    ) {
        let (fake, scrapes) = fake_bep33_node(vec![0u8; 256], vec![0u8; 256]).await;
        let node = DhtState::with_config(DhtConfig {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            bootstrap_addrs: Some(vec![fake.to_string()]),
            ..Default::default()
        })
        .await
        .unwrap();
        let dht = node.clone();
        let open = move |wanted: Arc<std::sync::atomic::AtomicBool>| {
            let (peer_tx, _peer_rx) = unbounded_channel();
            let (node_tx, _node_rx) = channel(1);
            Arc::new(RecursiveRequest {
                max_depth: 4,
                info_hash: Id20::new([5u8; 20]),
                useful_nodes_limit: 256,
                request: Request::GetPeers(Id20::new([5u8; 20])),
                dht: dht.clone(),
                useful_nodes: RwLock::new(vec![MaybeUsefulNode {
                    id: Id20::new([9u8; 20]),
                    addr: fake,
                    last_request: Instant::now(),
                    last_response: Some(Instant::now()),
                    errors_in_a_row: 0,
                    returned_peers: false,
                }]),
                peer_tx,
                node_tx,
                callbacks: RecursiveRequestCallbacksGetPeers {
                    min_distance_to_announce: Id20::new([0xff; 20]),
                    announce_port: None,
                    scrape: Some(ScrapeHooks {
                        wanted: Box::new(move || wanted.load(Ordering::Relaxed)),
                        sink: Box::new(|_| {}),
                    }),
                },
            })
        };
        (node, scrapes, open)
    }

    /// A UDP node with one id that answers every query with `listed` other
    /// ids, all at its own address. Counts the queries it gets.
    async fn fake_one_host_many_ids(
        listed: u8,
    ) -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(me) = sock.local_addr().unwrap() else { unreachable!() };
        let queries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = queries.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf).await else { return };
                let Ok(msg) = bprotocol::deserialize_message::<ByteBufOwned>(&buf[..n]) else {
                    continue;
                };
                counted.fetch_add(1, Ordering::Relaxed);
                let nodes = (1..=listed)
                    .map(|i| bprotocol::Node { id: Id20::new([i; 20]), addr: me })
                    .collect();
                let resp = bprotocol::Response::<ByteBufOwned> {
                    id: Id20::new([0xee; 20]),
                    nodes: Some(bprotocol::CompactNodeInfo { nodes }),
                    ..Default::default()
                };
                let mut out = Vec::new();
                bprotocol::serialize_message(
                    &mut out,
                    msg.transaction_id,
                    None,
                    None,
                    MessageKind::Response(resp),
                )
                .unwrap();
                let _ = sock.send_to(&out, from).await;
            }
        });
        (SocketAddr::V4(me), queries)
    }

    // A host that lists many ids at its own address, and answers under none
    // of them, ends up with no node in the routing table.
    #[tokio::test]
    async fn a_node_that_answers_under_another_id_is_not_kept() {
        let (fake, _) = fake_one_host_many_ids(40).await;
        let node = DhtState::with_config(DhtConfig {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            bootstrap_addrs: Some(vec![fake.to_string()]),
            ..Default::default()
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (len, claimed) = node.with_routing_table(|t| {
            (t.len(), t.iter().filter(|n| n.id() != Id20::new([0xee; 20])).count())
        });
        assert_eq!(claimed, 0, "{claimed} ids the host claimed are in the table (len {len})");
        node.cancellation_token().cancel();
    }

    // Each node a reply names is asked once.
    #[tokio::test]
    async fn a_listed_node_is_queried_once() {
        let (listed, hits) = fake_one_host_many_ids(0).await;
        let (boot, _) = fake_one_host_many_ids(0).await;
        // `boot` lists nothing; ask `listed` through the recursion directly.
        let node = DhtState::with_config(DhtConfig {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            bootstrap_addrs: Some(vec![boot.to_string()]),
            ..Default::default()
        })
        .await
        .unwrap();
        let (peer_tx, _peer_rx) = unbounded_channel();
        let (node_tx, _node_rx) = channel(1);
        let req = RecursiveRequest {
            max_depth: 1,
            info_hash: Id20::new([5u8; 20]),
            useful_nodes_limit: 8,
            request: Request::FindNode(Id20::new([5u8; 20])),
            dht: node.clone(),
            useful_nodes: RwLock::new(vec![]),
            peer_tx,
            node_tx,
            callbacks: RecursiveRequestCallbacksFindNodes {},
        };
        let _ = req.request_one(None, listed, 0).await;
        assert_eq!(hits.load(Ordering::Relaxed), 1, "the node was asked more than once");
        node.cancellation_token().cancel();
    }

    /// A UDP node that answers every query with the given `nodes` and `values`.
    async fn fake_lister(
        nodes: Vec<(Id20, std::net::SocketAddrV4)>,
        values: Vec<std::net::SocketAddrV4>,
    ) -> SocketAddr {
        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let me = sock.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf).await else { return };
                let Ok(msg) = bprotocol::deserialize_message::<ByteBufOwned>(&buf[..n]) else {
                    continue;
                };
                let resp = bprotocol::Response::<ByteBufOwned> {
                    id: Id20::new([0xee; 20]),
                    nodes: Some(bprotocol::CompactNodeInfo {
                        nodes: nodes.iter().map(|(id, addr)| bprotocol::Node { id: *id, addr: *addr }).collect(),
                    }),
                    values: Some(values.iter().map(|addr| bprotocol::CompactPeerInfo { addr: *addr }).collect()),
                    ..Default::default()
                };
                let mut out = Vec::new();
                bprotocol::serialize_message(
                    &mut out,
                    msg.transaction_id,
                    None,
                    None,
                    MessageKind::Response(resp),
                )
                .unwrap();
                let _ = sock.send_to(&out, from).await;
            }
        });
        me
    }

    fn v4(a: [u8; 4], port: u16) -> std::net::SocketAddrV4 {
        std::net::SocketAddrV4::new(a.into(), port)
    }

    // Addresses a node lists that are never a node or a peer: port 0,
    // multicast, broadcast. They are neither queried nor reported; a usable
    // one beside them is.
    #[tokio::test]
    async fn unusable_listed_addresses_are_neither_queried_nor_reported() {
        let bad = [
            v4([198, 51, 100, 1], 0),
            v4([224, 0, 0, 1], 6881),
            v4([255, 255, 255, 255], 6881),
            v4([0, 0, 0, 0], 6881),
        ];
        let good = v4([198, 51, 100, 7], 6881);
        let nodes = bad
            .iter()
            .chain([&good])
            .enumerate()
            .map(|(i, a)| (Id20::new([i as u8 + 1; 20]), *a))
            .collect();
        let values = bad.iter().chain([&good]).copied().collect();
        let fake = fake_lister(nodes, values).await;
        // Bootstrapped through the fake: a node with no answering bootstrap
        // stops its worker at once.
        let node = DhtState::with_config(DhtConfig {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            bootstrap_addrs: Some(vec![fake.to_string()]),
            ..Default::default()
        })
        .await
        .unwrap();
        let (peer_tx, mut peer_rx) = unbounded_channel();
        let (node_tx, mut node_rx) = channel(16);
        let req = RecursiveRequest {
            max_depth: 4,
            info_hash: Id20::new([5u8; 20]),
            useful_nodes_limit: 16,
            request: Request::GetPeers(Id20::new([5u8; 20])),
            dht: node.clone(),
            useful_nodes: RwLock::new(vec![]),
            peer_tx,
            node_tx,
            callbacks: RecursiveRequestCallbacksFindNodes {},
        };
        let _ = req.request_one(None, fake, 0).await;
        let mut queued = vec![];
        while let Ok((_, a, _)) = node_rx.try_recv() {
            queued.push(a);
        }
        let mut peers = vec![];
        while let Ok(a) = peer_rx.try_recv() {
            peers.push(a);
        }
        assert_eq!(queued, vec![SocketAddr::V4(good)], "nodes queued");
        assert_eq!(peers, vec![SocketAddr::V4(good)], "peers reported");
        node.cancellation_token().cancel();
    }

    // The local machine and private networks are listed to us only by a node
    // that is on one too.
    #[test]
    fn local_and_private_addresses_come_only_from_a_private_sender() {
        let public: std::net::IpAddr = [198, 51, 100, 9].into();
        let lan: std::net::IpAddr = [192, 168, 1, 20].into();
        for a in [
            [127, 0, 0, 1],
            [10, 1, 2, 3],
            [172, 16, 0, 1],
            [192, 168, 1, 5],
            [169, 254, 1, 1],
            [100, 64, 0, 1],
        ] {
            assert!(!listed_addr_is_usable(public, &v4(a, 6881)), "{a:?} from a public node");
            assert!(listed_addr_is_usable(lan, &v4(a, 6881)), "{a:?} from a private node");
        }
        assert!(listed_addr_is_usable(public, &v4([198, 51, 100, 7], 6881)));
        // Whoever sends, these are refused.
        for a in [[224, 0, 0, 5], [255, 255, 255, 255], [0, 0, 0, 0], [240, 0, 0, 1]] {
            assert!(!listed_addr_is_usable(lan, &v4(a, 6881)), "{a:?}");
        }
        assert!(!listed_addr_is_usable(lan, &v4([198, 51, 100, 7], 0)));
    }

    fn get_peers_from(tid: u8) -> Message<ByteBufOwned> {
        Message {
            transaction_id: ByteBufOwned::from(&[0u8, tid][..]),
            version: None,
            ip: None,
            kind: MessageKind::GetPeersRequest(GetPeersRequest {
                id: Id20::new([3u8; 20]),
                info_hash: Id20::new([4u8; 20]),
                scrape: None,
            }),
        }
    }

    // One source asking in a flood is answered up to its burst, and a second
    // source is not affected by it.
    #[tokio::test]
    async fn a_source_that_floods_queries_is_answered_up_to_its_burst() {
        let (tx, mut rx) = unbounded_channel();
        let id = Id20::new([1u8; 20]);
        let node = Arc::new(DhtState::new_internal(
            id,
            tx,
            None,
            "127.0.0.1:0".parse().unwrap(),
            PeerStore::new(id),
            CancellationToken::new(),
        ));
        let flood: SocketAddr = "198.51.100.1:6881".parse().unwrap();
        for i in 0..200u8 {
            node.on_received_message(get_peers_from(i), flood).unwrap();
        }
        let mut answered = 0;
        while rx.try_recv().is_ok() {
            answered += 1;
        }
        assert!(answered > 0 && answered <= 40, "answered {answered} of 200");

        let other: SocketAddr = "198.51.100.2:6881".parse().unwrap();
        node.on_received_message(get_peers_from(1), other).unwrap();
        assert!(rx.try_recv().is_ok(), "another source was refused");
    }

    // The limiter forgets sources: it never holds more than its bound, and a
    // source idle long enough has its full burst again.
    #[test]
    fn the_query_limiter_is_bounded_and_refills() {
        let mut l = QueryLimiter::default();
        let t0 = Instant::now();
        for i in 0..(QUERY_SOURCES_MAX as u32 * 2) {
            assert!(l.allow(std::net::IpAddr::from(i.to_be_bytes()), t0));
        }
        assert!(l.sources.len() <= QUERY_SOURCES_MAX, "{} sources", l.sources.len());
        let ip: std::net::IpAddr = [198, 51, 100, 1].into();
        let spent = (0..100).filter(|_| l.allow(ip, t0)).count();
        assert_eq!(spent as f64, QUERY_BURST);
        assert!(!l.allow(ip, t0));
        assert!(l.allow(ip, t0 + Duration::from_secs(1)));
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    // A torrent a tracker has counted is not scraped; one that has none is.
    #[tokio::test]
    async fn a_swarm_that_is_not_wanted_sends_no_scrape() {
        use std::sync::atomic::AtomicBool;
        let (node, scrapes, open) = node_over_fake().await;
        let counted = Arc::new(AtomicBool::new(false));
        let rp = open(counted.clone());
        let mut schedule = ScrapeSchedule::default();
        rp.start_scrape(&mut schedule);
        settle().await;
        assert_eq!(scrapes.load(Ordering::Relaxed), 0, "a scrape went out");
        assert!(schedule.running.is_none() && schedule.last.is_none());

        counted.store(true, Ordering::Relaxed);
        rp.start_scrape(&mut schedule);
        settle().await;
        assert_eq!(scrapes.load(Ordering::Relaxed), 1);
        node.cancellation_token().cancel();
    }

    // Many torrents over one node: the node starts 60 scrapes a minute and no more,
    // and those that found no room are not queued (they try again at their cycle).
    #[tokio::test]
    async fn a_node_starts_at_most_sixty_scrapes_a_minute() {
        use std::sync::atomic::AtomicBool;
        let (node, scrapes, open) = node_over_fake().await;
        let wanted = Arc::new(AtomicBool::new(true));
        let mut searches: Vec<_> = (0..150)
            .map(|_| (open(wanted.clone()), ScrapeSchedule::default()))
            .collect();
        for (rp, schedule) in searches.iter_mut() {
            rp.start_scrape(schedule);
        }
        settle().await;
        assert_eq!(
            scrapes.load(Ordering::Relaxed),
            crate::scrape::MAX_SCRAPES_PER_WINDOW as usize
        );
        let waiting = searches.iter().filter(|(_, s)| s.last.is_none()).count();
        assert_eq!(waiting, 150 - crate::scrape::MAX_SCRAPES_PER_WINDOW as usize);
        // A second pass in the same minute starts none.
        for (rp, schedule) in searches.iter_mut() {
            rp.start_scrape(schedule);
        }
        settle().await;
        assert_eq!(
            scrapes.load(Ordering::Relaxed),
            crate::scrape::MAX_SCRAPES_PER_WINDOW as usize
        );
        node.cancellation_token().cancel();
    }
}
