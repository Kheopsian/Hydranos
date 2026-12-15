//! BEP 33 scrape: the Bloom filters a node returns for an info hash, their
//! union over the nodes closest to it, and the swarm size they estimate.
//!
//! Display only. Nothing here decides who to dial or whom to ask.

use std::time::{Duration, Instant};

/// Bytes in a BEP 33 filter. A filter of any other size is not one.
pub const BLOOM_BYTES: usize = 256;
const BLOOM_BITS: usize = BLOOM_BYTES * 8;

/// Closest nodes a scrape asks, at most.
pub const SCRAPE_NODES: usize = 8;

/// The least time between two scrapes of one info hash. A scrape is a burst of
/// `SCRAPE_NODES` extra queries, so it is rare next to the 60 s search cycle.
pub const SCRAPE_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Scrapes a whole node may start in one `SCRAPE_WINDOW`: 60 a minute is about
/// 8 packets a second. A torrent that finds no room waits for its next cycle;
/// nothing queues.
pub const MAX_SCRAPES_PER_WINDOW: u32 = 60;
pub const SCRAPE_WINDOW: Duration = Duration::from_secs(60);

/// How many scrapes a node has started in the current window. The clock is
/// passed in.
#[derive(Default)]
pub struct ScrapeBudget {
    window_start: Option<Instant>,
    used: u32,
}

impl ScrapeBudget {
    /// Take one scrape out of the window `now` falls in; false when it is spent.
    pub fn take(&mut self, now: Instant) -> bool {
        match self.window_start {
            Some(start) if now.saturating_duration_since(start) < SCRAPE_WINDOW => {}
            _ => {
                self.window_start = Some(now);
                self.used = 0;
            }
        }
        if self.used >= MAX_SCRAPES_PER_WINDOW {
            return false;
        }
        self.used += 1;
        true
    }
}

/// A BEP 33 Bloom filter: 2048 bits, 2 indices per address.
#[derive(Clone, PartialEq, Eq)]
pub struct BloomFilter([u8; BLOOM_BYTES]);

impl std::fmt::Debug for BloomFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BloomFilter({} bits set)", self.set_bits())
    }
}

impl Default for BloomFilter {
    fn default() -> Self {
        Self([0; BLOOM_BYTES])
    }
}

/// A count read from one filter, or from the union of several.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Estimate {
    /// Estimated number of addresses, rounded. When `saturated`, a floor.
    pub count: u64,
    /// No bit is left at zero: the filter says "at least this many".
    pub saturated: bool,
}

impl BloomFilter {
    /// The filter in `bytes`, None unless it is exactly 256 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Some(Self(bytes.try_into().ok()?))
    }

    #[cfg(test)]
    pub fn as_bytes(&self) -> &[u8; BLOOM_BYTES] {
        &self.0
    }

    /// Bitwise OR: the filter of the union of both sets.
    pub fn union_with(&mut self, other: &Self) {
        for (a, b) in self.0.iter_mut().zip(other.0.iter()) {
            *a |= *b;
        }
    }

    fn set_bits(&self) -> usize {
        self.0.iter().map(|b| b.count_ones() as usize).sum()
    }

    /// The BEP's size estimate, `ln(c/m) / (k * ln(1 - 1/m))` with m = 2048,
    /// k = 2 and c the bits at zero. An empty filter is 0. One with no zero
    /// bit left has no finite estimate: it reads as the estimate for one zero
    /// bit (about 7800) and says so.
    pub fn estimate(&self) -> Estimate {
        let m = BLOOM_BITS as f64;
        let zeros = BLOOM_BITS - self.set_bits();
        if zeros == BLOOM_BITS {
            return Estimate {
                count: 0,
                saturated: false,
            };
        }
        let saturated = zeros == 0;
        // The BEP caps c at m-1; the floor of 1 only keeps the log finite.
        let c = zeros.clamp(1, BLOOM_BITS - 1) as f64;
        let n = (c / m).ln() / (2.0 * (1.0 - 1.0 / m).ln());
        Estimate {
            count: n.round() as u64,
            saturated,
        }
    }
}

/// Seeds and leechers of a swarm, estimated from the filters of the nodes
/// nearest its info hash. A leecher is a peer that is not a seed (what
/// libtorrent puts in `BFpe`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwarmEstimate {
    pub seeds: u64,
    pub leechers: u64,
    /// Either filter is full: both numbers are floors.
    pub saturated: bool,
}

/// What `BFsd`/`BFpe` of the answers add up to.
#[derive(Default)]
pub struct ScrapeUnion {
    seeds: BloomFilter,
    peers: BloomFilter,
    answers: usize,
}

impl ScrapeUnion {
    /// Fold in one response's fields. Both must be present and 256 bytes; a
    /// response without them (a node that does not know BEP 33) or with any
    /// other size is left out, and `false` says so.
    pub fn add(&mut self, bf_sd: Option<&[u8]>, bf_pe: Option<&[u8]>) -> bool {
        let (Some(sd), Some(pe)) = (
            bf_sd.and_then(BloomFilter::from_bytes),
            bf_pe.and_then(BloomFilter::from_bytes),
        ) else {
            return false;
        };
        self.seeds.union_with(&sd);
        self.peers.union_with(&pe);
        self.answers += 1;
        true
    }

    /// None when no node gave usable filters.
    pub fn estimate(&self) -> Option<SwarmEstimate> {
        if self.answers == 0 {
            return None;
        }
        let (s, l) = (self.seeds.estimate(), self.peers.estimate());
        Some(SwarmEstimate {
            seeds: s.count,
            leechers: l.count,
            saturated: s.saturated || l.saturated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The filter BEP 33 gives for 192.0.2.0-255 and 2001:db8::-::3e7.
    const BEP_FILTER: &str = "F6C3F5EAA07FFD91BDE89F777F26FB2BFF37BDB8FB2BBAA2FD3DDDE7BACFFF75EE7CCBAEFE5EEDB1FBFAFF67F6ABFF5E43DDBCA3FD9B9FFDF4FFD3E9DFF12D1BDF59DB53DBE9FA5B7FF3B8FDFCDE1AFB8BEDD7BE2F3EE71EBBBFE93BCDEEFE148246C2BC5DBFF7E7EFDCF24FD8DC7ADFFD8FFFDFDDFFF7A4BBEEDF5CB95CE81FC7FCFF1FF4FFFFDFE5F7FDCBB7FD79B3FA1FC77BFE07FFF905B7B7FFC7FEFEFFE0B8370BB0CD3F5B7F2BD93FEB4386CFDD6F7FD5BFAF2E9EBFFFFEECD67ADBF7C67F17EFD5D75EBA6FFEBA7FFF47A91EB1BFBB53E8ABFB5762ABE8FF237279BFEFBFEEF5FFC5FEBFDFE5ADFFADFEE1FB737FFFFBFD9F6AEFFEEE76B6FD8F72EF";

    fn bep_filter() -> BloomFilter {
        BloomFilter::from_bytes(&hex::decode(BEP_FILTER).unwrap()).unwrap()
    }

    // At most 60 scrapes a minute for the whole node; the window then opens again.
    #[test]
    fn the_budget_allows_sixty_scrapes_a_minute() {
        let t0 = Instant::now();
        let mut b = ScrapeBudget::default();
        let granted = (0..500).filter(|i| b.take(t0 + Duration::from_millis(*i))).count();
        assert_eq!(granted as u32, MAX_SCRAPES_PER_WINDOW);
        assert!(!b.take(t0 + SCRAPE_WINDOW - Duration::from_secs(1)));
        assert!(b.take(t0 + SCRAPE_WINDOW), "a new window");
        let again = (0..500).filter(|_| b.take(t0 + SCRAPE_WINDOW)).count();
        assert_eq!(again as u32, MAX_SCRAPES_PER_WINDOW - 1);
    }

    #[test]
    fn the_bep_test_vector_estimates_1224_9308() {
        let e = bep_filter().estimate();
        assert_eq!(e.count, 1225);
        assert!(!e.saturated);
        // The unrounded number is the BEP's 1224.9308; 1225 is its rounding.
        let m = 2048f64;
        let zeros = (2048 - bep_filter().set_bits()) as f64;
        let n = (zeros / m).ln() / (2.0 * (1.0 - 1.0 / m).ln());
        assert!((n - 1224.9308).abs() < 0.0001, "{n}");
    }

    #[test]
    fn an_empty_filter_is_zero() {
        let e = BloomFilter::default().estimate();
        assert_eq!((e.count, e.saturated), (0, false));
    }

    #[test]
    fn a_full_filter_is_saturated() {
        let full = BloomFilter::from_bytes(&[0xff; BLOOM_BYTES]).unwrap();
        let e = full.estimate();
        assert!(e.saturated);
        assert!(e.count > 7000, "{}", e.count);
        // One zero bit is not saturated.
        let mut almost = [0xff; BLOOM_BYTES];
        almost[0] = 0xfe;
        let e = BloomFilter::from_bytes(&almost).unwrap().estimate();
        assert!(!e.saturated);
    }

    #[test]
    fn a_filter_of_another_size_is_not_one() {
        assert!(BloomFilter::from_bytes(&[0; 255]).is_none());
        assert!(BloomFilter::from_bytes(&[0; 257]).is_none());
        assert!(BloomFilter::from_bytes(&[]).is_none());
    }

    #[test]
    fn the_union_ors_the_filters() {
        let mut a = [0u8; BLOOM_BYTES];
        let mut b = [0u8; BLOOM_BYTES];
        a[0] = 0b0000_0011;
        b[0] = 0b0000_0110;
        b[255] = 0x80;
        let mut u = BloomFilter::from_bytes(&a).unwrap();
        u.union_with(&BloomFilter::from_bytes(&b).unwrap());
        assert_eq!(u.as_bytes()[0], 0b0000_0111);
        assert_eq!(u.as_bytes()[255], 0x80);
    }

    #[test]
    fn a_union_counts_what_two_nodes_share_once() {
        let bep = hex::decode(BEP_FILTER).unwrap();
        let mut u = ScrapeUnion::default();
        assert!(u.estimate().is_none(), "nothing added yet");
        assert!(u.add(Some(&bep), Some(&[0u8; BLOOM_BYTES])));
        assert!(u.add(Some(&bep), Some(&[0u8; BLOOM_BYTES])));
        let e = u.estimate().unwrap();
        assert_eq!((e.seeds, e.leechers, e.saturated), (1225, 0, false));
    }

    #[test]
    fn a_response_without_both_filters_or_with_a_wrong_size_is_left_out() {
        let ok = [0u8; BLOOM_BYTES];
        let mut u = ScrapeUnion::default();
        assert!(!u.add(None, None));
        assert!(!u.add(Some(&ok), None));
        assert!(!u.add(None, Some(&ok)));
        assert!(!u.add(Some(&ok[..255]), Some(&ok)));
        assert!(!u.add(Some(&ok), Some(&[0u8; 300])));
        assert!(u.estimate().is_none());
    }
}
