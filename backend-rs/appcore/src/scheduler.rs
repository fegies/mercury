use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::time::Duration;

use time::OffsetDateTime;
use uuid::Uuid;

/// The longest the driver's timer may stay parked before a sweep wakes it,
/// so clock jumps resync at worst a day later.
pub const WAKE_CAP: Duration = Duration::from_secs(24 * 60 * 60);

/// A deadline that matured, delivered in chronological order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Due {
    pub auction_id: Uuid,
    pub deadline: OffsetDateTime,
}

/// The expiry scheduler: one deadline per auction id, surfaced in chronological
/// order. No timers inside — `now` is a parameter, the driver maps [`WAKE_CAP`]
/// and `next_wake` onto a real sleep. Pure, like the .NET
/// `AuctionDeadlineScheduler` minus its `TimeProvider`.
///
/// The map is the deadline authority; the heap only accelerates the pickup of
/// the earliest entries. Schedule changes leave stale heap entries behind —
/// they self-clear on pickup.
#[derive(Debug, Default)]
pub struct DeadlineScheduler {
    deadlines: HashMap<Uuid, OffsetDateTime>,
    heap: BinaryHeap<Reverse<(OffsetDateTime, Uuid)>>,
}

impl DeadlineScheduler {
    /// Registers or updates the deadline of `auction_id`; the latest call
    /// wins. Forward and backward moves alike leave the superseded heap
    /// entry behind, to be skipped as stale.
    pub fn schedule(&mut self, auction_id: Uuid, deadline: OffsetDateTime) {
        self.deadlines.insert(auction_id, deadline);
        self.heap.push(Reverse((deadline, auction_id)));
    }

    /// Cancels the deadline of `auction_id`; leftover heap entries self-clear
    /// on pickup, so a removed auction never fires again.
    pub fn remove(&mut self, auction_id: Uuid) {
        self.deadlines.remove(&auction_id);
    }

    /// Pops every deadline matured by `now`, earliest first. An entry fires
    /// only while its heap timestamp still equals the map's current deadline
    /// (and consumes that map entry), so rescheduled or removed ids never
    /// fire from stale entries and never fire twice.
    pub fn due(&mut self, now: OffsetDateTime) -> Vec<Due> {
        let mut due = Vec::new();
        while let Some(&Reverse((deadline, auction_id))) = self.heap.peek() {
            if deadline > now {
                break;
            }
            self.heap.pop();
            if self.deadlines.get(&auction_id) == Some(&deadline) {
                self.deadlines.remove(&auction_id);
                due.push(Due {
                    auction_id,
                    deadline,
                });
            }
        }
        due
    }

    /// How long the driver may sleep before the next sweep is due: zero when
    /// a deadline is ready, otherwise until the map's earliest deadline,
    /// capped at [`WAKE_CAP`]. `None` when nothing is scheduled. The map is
    /// authoritative, so a stale heap head costs an extra sweep at most.
    pub fn next_wake(&self, now: OffsetDateTime) -> Option<Duration> {
        let earliest = self.deadlines.values().copied().min()?;
        Some(if earliest <= now {
            Duration::ZERO
        } else {
            // The delta is positive throughout this branch, so only a
            // far-future deadline reaching past the cap needs care.
            Duration::try_from(earliest - now)
                .unwrap_or(WAKE_CAP)
                .min(WAKE_CAP)
        })
    }

    /// The number of scheduled deadlines.
    pub fn len(&self) -> usize {
        self.deadlines.len()
    }

    /// Whether nothing is scheduled.
    pub fn is_empty(&self) -> bool {
        self.deadlines.is_empty()
    }
}
