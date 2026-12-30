//! When to send, and when to take a packet for lost (RFC 9002), with the CUBIC congestion
//! controller (RFC 9438) and pacing.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::time::{Duration, Instant};

use crate::ranges::Ranges;
use crate::streams;

/// Timers are not more exact than this.
const GRANULARITY: Duration = Duration::from_millis(1);
/// A packet is lost once one sent this much later arrived.
const PACKET_THRESHOLD: u64 = 3;
/// Packets that may leave at once.
const BURST: u64 = 10;

/// How long packets take to be answered.
#[derive(Debug, Clone, Copy)]
pub struct Rtt {
    pub latest: Duration,
    pub smoothed: Duration,
    variation: Duration,
    pub min: Duration,
    is_measured: bool,
    /// How much later than others packets may arrive without being taken for lost. It grows when
    /// some were that were only late (RFC 9002 sections 6.1.1 and 6.1.2).
    tolerance: u32,
}

/// Where tolerance ends: packets half a round trip late, or overtaken by a dozen.
const MAX_TOLERANCE: u32 = 4;

impl Rtt {
    pub const fn new(initial: Duration) -> Self {
        Self {
            latest: initial,
            smoothed: initial,
            variation: initial.checked_div(2).expect("two is not zero"),
            min: initial,
            is_measured: false,
            tolerance: 1,
        }
    }

    /// A packet taken for lost was late.
    pub const fn was_wrong(&mut self) {
        if self.tolerance < MAX_TOLERANCE {
            self.tolerance += 1;
        }
    }

    pub fn update(&mut self, sample: Duration, ack_delay: Duration) {
        self.latest = sample;
        if !self.is_measured {
            self.is_measured = true;
            self.min = sample;
            self.smoothed = sample;
            self.variation = sample / 2;
            return;
        }
        self.min = self.min.min(sample);
        let adjusted = sample
            .checked_sub(ack_delay)
            .filter(|adjusted| *adjusted >= self.min)
            .unwrap_or(sample);
        self.variation = self.variation * 3 / 4 + self.smoothed.abs_diff(adjusted) / 4;
        self.smoothed = self.smoothed * 7 / 8 + adjusted / 8;
    }

    /// How long to wait for an answer before asking again.
    pub fn probe_timeout(&self) -> Duration {
        self.smoothed + (self.variation * 4).max(GRANULARITY)
    }

    fn loss_delay(&self) -> Duration {
        (self.smoothed.max(self.latest) * (8 + self.tolerance) / 8).max(GRANULARITY)
    }
}

/// What a sent packet said, for when it is acknowledged or lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// It acknowledged everything up to this.
    Ack(u64),
    Crypto(Range<u64>),
    HandshakeDone,
    NewId(u64),
    RetireId(u64),
    Stream(streams::Record),
}

#[derive(Debug)]
pub struct Sent {
    pub time: Instant,
    pub size: u64,
    pub elicits: bool,
    /// Whether it tries a larger datagram (whose loss says nothing about congestion).
    pub is_probe: bool,
    pub records: Vec<Record>,
}

/// The packets of one packet number space that are not accounted for.
#[derive(Debug, Default)]
pub struct Flight {
    pub sent: BTreeMap<u64, Sent>,
    pub largest_acked: Option<u64>,
    /// When the next packet is to be taken for lost.
    pub loss_time: Option<Instant>,
    /// When the last packet that has to be answered was sent.
    pub last_eliciting: Option<Instant>,
    /// How many that are to be answered are not.
    pub eliciting: usize,
}

impl Flight {
    pub fn add(&mut self, number: u64, sent: Sent) {
        if sent.elicits {
            self.last_eliciting = Some(sent.time);
            self.eliciting += 1;
        }
        self.sent.insert(number, sent);
    }

    pub fn take(&mut self, number: u64) -> Option<Sent> {
        let sent = self.sent.remove(&number)?;
        self.eliciting -= usize::from(sent.elicits);
        Some(sent)
    }

    /// Take out those that `ranges` acknowledges.
    pub fn take_acked(&mut self, ranges: &Ranges) -> Vec<(u64, Sent)> {
        let mut acked = Vec::new();
        for range in ranges.iter() {
            let numbers: Vec<u64> = self.sent.range(range).map(|(number, _)| *number).collect();
            for number in numbers {
                acked.extend(self.take(number).map(|sent| (number, sent)));
            }
        }
        acked
    }

    /// Take out those that are lost, and see when the next one is.
    pub fn take_lost(&mut self, now: Instant, rtt: &Rtt) -> Vec<(u64, Sent)> {
        self.loss_time = None;
        let Some(largest) = self.largest_acked else {
            return Vec::new();
        };
        let delay = rtt.loss_delay();
        let threshold = PACKET_THRESHOLD * u64::from(rtt.tolerance);
        let mut lost = Vec::new();
        for (number, sent) in self.sent.range(..largest) {
            if largest - number >= threshold || sent.time + delay <= now {
                lost.push(*number);
            } else {
                // (Later ones were sent later.)
                self.loss_time = Some(sent.time + delay);
                break;
            }
        }
        lost.into_iter()
            .filter_map(|number| self.take(number).map(|sent| (number, sent)))
            .collect()
    }
}

/// Lost packets that are remembered in case they arrive.
const MAX_MISSING: usize = 256;

/// CUBIC. Windows are in bytes.
#[derive(Debug)]
pub struct Congestion {
    pub window: u64,
    pub in_flight: u64,
    /// Whether the window is what keeps us from sending more.
    pub is_full: bool,
    threshold: u64,
    mtu: u64,
    /// Where the window is to get back to.
    before: f64,
    /// The window before it was last cut.
    prior: f64,
    /// What to go back to if that was a mistake: `window`, `threshold` and `before`.
    undo: Option<(u64, u64, f64)>,
    /// The packets it was cut for that did not arrive after all.
    missing: BTreeSet<u64>,
    /// What a Reno window would be.
    reno: f64,
    /// When growth since the last cut began, and how long until `before` is reached again.
    epoch: Option<(Instant, f64)>,
    /// Packets sent before this do not cut the window again.
    recovery: Option<Instant>,
}

impl Congestion {
    /// How much a window is cut.
    const BETA: f64 = 0.7;
    /// How fast it grows.
    const C: f64 = 0.4;

    pub fn new(mtu: u64) -> Self {
        Self {
            window: (10 * mtu).min(14_720.max(2 * mtu)),
            in_flight: 0,
            is_full: false,
            threshold: u64::MAX,
            mtu,
            before: 0.0,
            prior: 0.0,
            undo: None,
            missing: BTreeSet::new(),
            reno: 0.0,
            epoch: None,
            recovery: None,
        }
    }

    pub const fn set_mtu(&mut self, mtu: u64) {
        self.mtu = mtu;
        if self.window < 2 * mtu {
            self.window = 2 * mtu;
        }
    }

    pub const fn has_room(&self) -> bool {
        self.in_flight + self.mtu <= self.window
    }

    pub const fn is_slow_start(&self) -> bool {
        self.window < self.threshold
    }

    /// `bytes` sent at `sent` arrived.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )] // windows are far below 2^52
    pub fn acked(&mut self, now: Instant, sent: Instant, bytes: u64, rtt: &Rtt) {
        if self.recovery.is_some_and(|start| sent <= start) {
            return;
        }
        // (A window that is not used up does not show whether it could be larger.)
        if !self.is_full {
            self.epoch = None;
            return;
        }
        if self.is_slow_start() {
            self.window += bytes;
            return;
        }
        let mtu = self.mtu as f64;
        let window = self.window as f64;
        let (start, until) = *self.epoch.get_or_insert_with(|| {
            self.before = self.before.max(window);
            self.reno = window;
            (now, ((self.before - window) / mtu / Self::C).cbrt())
        });
        let elapsed = now.saturating_duration_since(start).as_secs_f64();
        let at = |time: f64| (time - until).powi(3).mul_add(Self::C * mtu, self.before);
        // (Slower than Reno grows as long as the cut was smaller than Reno's.)
        let speed = if self.reno < self.prior {
            3.0 * (1.0 - Self::BETA) / (1.0 + Self::BETA)
        } else {
            1.0
        };
        self.reno += speed * mtu * bytes as f64 / window;
        let next = if at(elapsed) < self.reno {
            self.reno
        } else {
            let target = at(elapsed + rtt.smoothed.as_secs_f64()).clamp(window, window * 1.5);
            (target - window).mul_add(bytes as f64 / window, window)
        };
        self.window = self.window.max(next as u64);
    }

    /// The packets `numbers` were lost, of which the last was sent at `sent`.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn lost(&mut self, now: Instant, sent: Instant, numbers: impl Iterator<Item = u64>) {
        if self.recovery.is_some_and(|start| sent <= start) {
            self.missing.extend(numbers);
            if self.missing.len() > MAX_MISSING {
                self.undo = None;
                self.missing.clear();
            }
            return;
        }
        self.undo = Some((self.window, self.threshold, self.before));
        self.missing = numbers.collect();
        self.recovery = Some(now);
        self.epoch = None;
        let window = self.window as f64;
        // (Make room for others if the window did not get back to where it was.)
        self.before = if window < self.before {
            window * f64::midpoint(1.0, Self::BETA)
        } else {
            window
        };
        self.prior = window;
        self.window = ((window * Self::BETA) as u64).max(2 * self.mtu);
        self.threshold = self.window;
    }

    /// `ranges` arrived. Returns whether some of it was taken for lost: if all was that the
    /// window was last cut for, the cut is undone (RFC 9438 section 4.9).
    pub fn arrived(&mut self, ranges: &Ranges) -> bool {
        let before = self.missing.len();
        if before == 0 {
            return false;
        }
        self.missing.retain(|number| !ranges.contains(*number));
        if self.missing.is_empty()
            && let Some((window, threshold, before)) = self.undo.take()
        {
            self.window = self.window.max(window);
            self.threshold = threshold;
            self.before = before;
            self.recovery = None;
            self.epoch = None;
        }
        self.missing.len() < before
    }

    /// Nothing arrived for so long that the path has to be tried anew.
    pub const fn collapse(&mut self) {
        self.window = 2 * self.mtu;
        self.undo = None;
        self.recovery = None;
        self.epoch = None;
    }
}

/// Spreads packets over the round trip.
#[derive(Debug)]
pub struct Pacer {
    tokens: u64,
    time: Instant,
}

impl Pacer {
    pub const fn new(now: Instant) -> Self {
        Self {
            tokens: u64::MAX,
            time: now,
        }
    }

    /// Bytes per second.
    fn rate(congestion: &Congestion, rtt: &Rtt) -> u128 {
        // (Faster than the window needs, so that it is the window that limits.)
        let quarters = if congestion.is_slow_start() { 8 } else { 5 };
        let nanos = rtt.smoothed.as_nanos().max(1);
        (u128::from(congestion.window) * quarters * 1_000_000_000 / 4 / nanos).max(1)
    }

    /// When a datagram may leave, if not now.
    pub fn delay(&mut self, now: Instant, congestion: &Congestion, rtt: &Rtt) -> Option<Instant> {
        let rate = Self::rate(congestion, rtt);
        let gained = rate * now.saturating_duration_since(self.time).as_nanos() / 1_000_000_000;
        // (Enough for what falls due while a timer is late.)
        let late = u64::try_from(rate / 400).unwrap_or(u64::MAX);
        let most = (BURST * congestion.mtu).max(late);
        if gained > 0 {
            let gained = u64::try_from(gained).unwrap_or(u64::MAX);
            self.tokens = self.tokens.saturating_add(gained);
            self.time = now;
        }
        self.tokens = self.tokens.min(most);
        if self.tokens >= congestion.mtu {
            return None;
        }
        // (Wait for several, rather than wake for each.)
        let missing = u128::from((2 * congestion.mtu).max(most / 4) - self.tokens);
        let nanos = u64::try_from(missing * 1_000_000_000 / rate).unwrap_or(u64::MAX);
        let wait = Duration::from_nanos(nanos).min(rtt.smoothed);
        // (Not at all, if the peer is no way away.)
        (!wait.is_zero()).then(|| now + wait)
    }

    pub const fn sent(&mut self, size: u64) {
        self.tokens = self.tokens.saturating_sub(size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RTT: Duration = Duration::from_millis(100);

    fn rtt() -> Rtt {
        let mut rtt = Rtt::new(Duration::from_millis(333));
        rtt.update(RTT, Duration::ZERO);
        rtt
    }

    #[test]
    fn round_trips_are_smoothed() {
        let mut rtt = rtt();
        assert_eq!(rtt.probe_timeout(), Duration::from_millis(300));
        rtt.update(Duration::from_millis(140), Duration::from_millis(20));
        assert_eq!(rtt.smoothed, Duration::from_micros(102_500));
        assert_eq!(rtt.min, RTT);
    }

    #[test]
    fn a_window_doubles_until_a_loss_and_then_grows_back() {
        let start = Instant::now();
        let mut congestion = Congestion::new(1200);
        assert_eq!(congestion.window, 12_000);
        congestion.is_full = true;
        for round in 0..5 {
            let now = start + RTT * round;
            congestion.acked(now, now, congestion.window, &rtt());
        }
        assert_eq!(congestion.window, 12_000 << 5);
        let full = congestion.window;
        let cut = start + RTT * 5;
        congestion.lost(cut, start, 1..2);
        congestion.lost(cut, start, 2..3);
        assert_eq!(congestion.window, full * 7 / 10);
        // (0.4 of a segment per cubic second: the old window is back after k seconds.)
        let segments = f64::from(u32::try_from(full).unwrap()) * 0.3 / 1200.0;
        let until = Duration::from_secs_f64((segments / 0.4).cbrt());
        let mut now = cut + RTT;
        let mut back = None;
        while now < cut + until * 2 {
            for _ in 0..10 {
                congestion.acked(now, now, congestion.window / 10, &rtt());
            }
            if back.is_none() && congestion.window >= full * 98 / 100 {
                back = Some(now - cut);
            }
            now += RTT;
        }
        let back = back.unwrap();
        assert!(
            back > until / 2 && back < until * 5 / 4,
            "{back:?} of {until:?}"
        );
        assert!(congestion.window > full * 11 / 10);
        congestion.is_full = false;
        congestion.acked(now, now, 1 << 30, &rtt());
        assert!(congestion.window < full * 4);
    }

    #[test]
    fn a_cut_for_what_was_only_late_is_undone() {
        let start = Instant::now();
        let mut congestion = Congestion::new(1200);
        congestion.lost(start + RTT, start, 3..5);
        assert_eq!(congestion.window, 8400);
        let mut late = Ranges::new();
        late.insert(3..4);
        assert!(congestion.arrived(&late));
        assert_eq!(congestion.window, 8400);
        late.insert(0..6);
        assert!(congestion.arrived(&late));
        assert_eq!(congestion.window, 12_000);
        assert!(congestion.is_slow_start() && !congestion.arrived(&late));
    }

    #[test]
    fn packets_are_spread_over_the_round_trip() {
        let start = Instant::now();
        let mut congestion = Congestion::new(1200);
        congestion.window = 1_200_000;
        congestion.threshold = 0;
        let (mut pacer, rtt) = (Pacer::new(start), rtt());
        let (mut now, mut sent) = (start, 0);
        while now < start + RTT {
            if let Some(next) = pacer.delay(now, &congestion, &rtt) {
                assert!(next > now);
                now = next;
            } else {
                pacer.sent(1200);
                sent += 1200;
            }
        }
        // A quarter more than the window, and a burst.
        assert!((1_500_000..1_550_000).contains(&sent), "{sent}");
    }

    #[test]
    fn what_later_packets_overtook_is_lost() {
        let start = Instant::now();
        let mut flight = Flight::default();
        for number in 0..10 {
            let time = start + Duration::from_millis(number);
            flight.add(
                number,
                Sent {
                    time,
                    size: 1,
                    elicits: true,
                    is_probe: false,
                    records: vec![],
                },
            );
        }
        let mut ranges = Ranges::new();
        ranges.insert(6..7);
        assert_eq!(flight.take_acked(&ranges).len(), 1);
        flight.largest_acked = Some(6);
        let now = start + RTT;
        let lost: Vec<u64> = flight
            .take_lost(now, &rtt())
            .iter()
            .map(|lost| lost.0)
            .collect();
        assert_eq!(lost, [0, 1, 2, 3]);
        let due = start + Duration::from_millis(4) + RTT * 9 / 8;
        assert_eq!(flight.loss_time, Some(due));
        let lost: Vec<u64> = flight
            .take_lost(due, &rtt())
            .iter()
            .map(|lost| lost.0)
            .collect();
        assert_eq!(lost, [4]);
        assert_eq!(flight.eliciting, 5 - 1);
    }
}
