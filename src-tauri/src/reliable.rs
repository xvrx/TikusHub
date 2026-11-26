use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const RETRANSMIT_INTERVAL: Duration = Duration::from_millis(35);
const MAX_RETRIES: u8 = 6;
const DEDUP_WINDOW: usize = 256;

struct PendingPacket {
    dest: SocketAddr,
    data: Vec<u8>,
    last_sent: Instant,
    retries: u8,
}

/// Lightweight UDP reliability tracker for critical packets (KeyEvent, MouseButton,
/// ScreenEnter, ScreenLeave, ClipboardText, Auth).
pub struct ReliableTracker {
    pending: HashMap<(SocketAddr, u32), PendingPacket>,
    seen_order: HashMap<SocketAddr, VecDeque<u32>>,
    seen_set: HashMap<SocketAddr, HashSet<u32>>,
    last_unreliable_seq: HashMap<SocketAddr, u32>,
}

impl ReliableTracker {
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
            seen_order: HashMap::new(),
            seen_set: HashMap::new(),
            last_unreliable_seq: HashMap::new(),
        }
    }

    /// Track an outgoing reliable packet for potential retransmission.
    pub fn track_sent(&mut self, dest: SocketAddr, seq: u32, data: Vec<u8>) {
        self.pending.insert(
            (dest, seq),
            PendingPacket {
                dest,
                data,
                last_sent: Instant::now(),
                retries: 0,
            },
        );
    }

    /// Mark an outgoing packet as acknowledged.
    pub fn on_ack(&mut self, src: SocketAddr, acked_seq: u32) {
        self.pending.remove(&(src, acked_seq));
    }

    /// Collect packets that are due for retransmission and drop exhausted entries.
    pub fn collect_retransmits(&mut self) -> Vec<(SocketAddr, Vec<u8>)> {
        let now = Instant::now();
        let mut to_send = Vec::new();
        let mut expired = Vec::new();

        for (&key, entry) in self.pending.iter_mut() {
            if now.duration_since(entry.last_sent) >= RETRANSMIT_INTERVAL {
                if entry.retries >= MAX_RETRIES {
                    expired.push(key);
                } else {
                    entry.retries += 1;
                    entry.last_sent = now;
                    to_send.push((entry.dest, entry.data.clone()));
                }
            }
        }

        for k in expired {
            self.pending.remove(&k);
        }

        to_send
    }

    /// Returns `true` if this reliable `seq` from `src` is a duplicate we already processed.
    pub fn is_duplicate_reliable(&mut self, src: SocketAddr, seq: u32) -> bool {
        let set = self.seen_set.entry(src).or_default();
        if set.contains(&seq) {
            return true;
        }
        set.insert(seq);
        let order = self.seen_order.entry(src).or_default();
        order.push_back(seq);
        if order.len() > DEDUP_WINDOW {
            if let Some(old) = order.pop_front() {
                set.remove(&old);
            }
        }
        false
    }

    /// Returns `true` if an unreliable packet (e.g. MouseMove) is newer than the last seen seq.
    pub fn is_fresh_unreliable(&mut self, src: SocketAddr, seq: u32) -> bool {
        match self.last_unreliable_seq.get_mut(&src) {
            Some(last) => {
                // Signed wrapping difference handles u32 wraparound cleanly.
                let diff = seq.wrapping_sub(*last) as i32;
                if diff > 0 {
                    *last = seq;
                    true
                } else {
                    false
                }
            }
            None => {
                self.last_unreliable_seq.insert(src, seq);
                true
            }
        }
    }

    pub fn clear_peer(&mut self, peer: SocketAddr) {
        self.pending.retain(|&(addr, _), _| addr != peer);
        self.seen_order.remove(&peer);
        self.seen_set.remove(&peer);
        self.last_unreliable_seq.remove(&peer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[test]
    fn dedup_and_ack_work() {
        let mut tracker = ReliableTracker::new();
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 24800);

        assert!(!tracker.is_duplicate_reliable(peer, 10));
        assert!(tracker.is_duplicate_reliable(peer, 10));
        assert!(!tracker.is_duplicate_reliable(peer, 11));

        assert!(tracker.is_fresh_unreliable(peer, 5));
        assert!(!tracker.is_fresh_unreliable(peer, 4));
        assert!(tracker.is_fresh_unreliable(peer, 6));

        tracker.track_sent(peer, 1, vec![1, 2, 3]);
        tracker.on_ack(peer, 1);
        assert!(tracker.pending.is_empty());
    }
}
