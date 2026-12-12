use std::time::Duration;

use time::Duration as TimeDuration;
use uuid::Uuid;

use appcore::scheduler::{DeadlineScheduler, Due, WAKE_CAP};

use crate::infrastructure::test_now;

#[test]
fn a_scheduled_deadline_fires_when_matured() {
    let mut scheduler = DeadlineScheduler::default();
    let auction_id = Uuid::new_v4();
    let deadline = test_now() + TimeDuration::hours(1);
    scheduler.schedule(auction_id, deadline);

    assert!(scheduler.due(test_now()).is_empty());

    assert_eq!(
        scheduler.due(deadline),
        vec![Due {
            auction_id,
            deadline
        }]
    );
}

#[test]
fn a_fired_deadline_does_not_fire_twice() {
    let mut scheduler = DeadlineScheduler::default();
    let auction_id = Uuid::new_v4();
    scheduler.schedule(auction_id, test_now());

    assert_eq!(scheduler.due(test_now()).len(), 1);
    assert!(
        scheduler
            .due(test_now() + TimeDuration::hours(1))
            .is_empty()
    );
    // The fire consumed the map entry, so the wake index is empty again.
    assert_eq!(
        scheduler.next_wake(test_now() + TimeDuration::hours(1)),
        None
    );
}

#[test]
fn rescheduling_forward_fires_only_the_latest_deadline() {
    let mut scheduler = DeadlineScheduler::default();
    let auction_id = Uuid::new_v4();
    let earlier = test_now() + TimeDuration::hours(1);
    let later = test_now() + TimeDuration::days(1);
    scheduler.schedule(auction_id, earlier);
    scheduler.schedule(auction_id, later);

    assert_eq!(scheduler.len(), 1);

    // The superseded entry is skipped, not fired.
    assert!(scheduler.due(earlier).is_empty());
    assert_eq!(
        scheduler.due(later),
        vec![Due {
            auction_id,
            deadline: later
        }]
    );
}

#[test]
fn rescheduling_backward_fires_the_rescheduled_earlier_deadline() {
    let mut scheduler = DeadlineScheduler::default();
    let auction_id = Uuid::new_v4();
    let earlier = test_now() + TimeDuration::hours(1);
    let later = test_now() + TimeDuration::days(1);
    scheduler.schedule(auction_id, later);
    scheduler.schedule(auction_id, earlier);

    // The latest call wins even when it moves the deadline back.
    assert_eq!(
        scheduler.due(earlier),
        vec![Due {
            auction_id,
            deadline: earlier
        }]
    );
    // The stale later entry never fires.
    assert!(scheduler.due(later).is_empty());
}

#[test]
fn a_removed_auction_never_fires() {
    let mut scheduler = DeadlineScheduler::default();
    let auction_id = Uuid::new_v4();
    scheduler.schedule(auction_id, test_now() + TimeDuration::hours(1));
    scheduler.remove(auction_id);
    assert!(scheduler.is_empty());

    assert!(scheduler.due(test_now() + TimeDuration::days(1)).is_empty());
}

#[test]
fn equal_deadline_entries_fire_earliest_first_in_a_deterministic_order() {
    let mut scheduler = DeadlineScheduler::default();
    let now = test_now();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let (first, second) = if first < second {
        (first, second)
    } else {
        (second, first)
    };
    scheduler.schedule(second, now + TimeDuration::hours(1));
    scheduler.schedule(first, now + TimeDuration::hours(1));

    assert_eq!(
        scheduler.due(now + TimeDuration::hours(1)),
        vec![
            Due {
                auction_id: first,
                deadline: now + TimeDuration::hours(1)
            },
            Due {
                auction_id: second,
                deadline: now + TimeDuration::hours(1)
            },
        ]
    );
}

#[test]
fn due_returns_entries_in_chronological_order() {
    let mut scheduler = DeadlineScheduler::default();
    let now = test_now();
    let sooner_id = Uuid::new_v4();
    let later_id = Uuid::new_v4();
    let sooner = now + TimeDuration::hours(1);
    let later = now + TimeDuration::days(1);
    scheduler.schedule(later_id, later);
    scheduler.schedule(sooner_id, sooner);

    assert_eq!(
        scheduler.due(later),
        vec![
            Due {
                auction_id: sooner_id,
                deadline: sooner
            },
            Due {
                auction_id: later_id,
                deadline: later
            },
        ]
    );
}

#[test]
fn next_wake_is_none_when_nothing_is_scheduled() {
    assert_eq!(DeadlineScheduler::default().next_wake(test_now()), None);
}

#[test]
fn next_wake_is_zero_when_a_deadline_is_ready() {
    let mut scheduler = DeadlineScheduler::default();
    let auction_id = Uuid::new_v4();
    scheduler.schedule(auction_id, test_now());

    assert_eq!(scheduler.next_wake(test_now()), Some(Duration::ZERO));
}

#[test]
fn next_wake_reaches_the_earliest_deadline() {
    let mut scheduler = DeadlineScheduler::default();
    let soon = test_now() + TimeDuration::hours(1);
    scheduler.schedule(Uuid::new_v4(), test_now() + TimeDuration::days(1));
    scheduler.schedule(Uuid::new_v4(), soon);

    assert_eq!(
        scheduler.next_wake(test_now()),
        Some(Duration::from_secs(3600))
    );
}

#[test]
fn next_wake_is_capped_for_far_future_deadlines() {
    let mut scheduler = DeadlineScheduler::default();
    scheduler.schedule(Uuid::new_v4(), test_now() + TimeDuration::days(30));

    assert_eq!(scheduler.next_wake(test_now()), Some(WAKE_CAP));
}

#[test]
fn next_wake_reflects_the_latest_schedule_call() {
    let mut scheduler = DeadlineScheduler::default();
    let auction_id = Uuid::new_v4();
    let earlier = test_now() + TimeDuration::hours(1);
    let later = test_now() + TimeDuration::days(2);

    scheduler.schedule(auction_id, later);
    assert_eq!(scheduler.next_wake(test_now()), Some(WAKE_CAP));

    // The upsert replaces the (capped) far-away deadline with the near one.
    scheduler.schedule(auction_id, earlier);
    assert_eq!(
        scheduler.next_wake(test_now()),
        Some(Duration::from_secs(3600))
    );
}
