use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tower_sessions::Session;
use uuid::Uuid;

use crate::error::WebshellError;
use crate::session;

pub const PERMIT_LIMIT: u32 = 600;
pub const WINDOW: Duration = Duration::from_secs(60);

// Windows never outlive WINDOW, so entries beyond this count can only be
// stale user ids; sweep them before the map grows without bound.
const SWEEP_THRESHOLD: usize = 1024;

#[derive(Default)]
pub struct RateLimiter {
    windows: Mutex<HashMap<Uuid, Window>>,
}

struct Window {
    start: Instant,
    count: u32,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn acquire(&self, user: Uuid) -> bool {
        self.check(user, Instant::now())
    }

    fn check(&self, user: Uuid, now: Instant) -> bool {
        let mut windows = self.windows.lock().expect("rate limiter mutex poisoned");
        let expired = |window: &Window| now.duration_since(window.start) >= WINDOW;
        if windows.len() > SWEEP_THRESHOLD {
            windows.retain(|_, window| !expired(window));
        }
        let window = windows.entry(user).or_insert(Window {
            start: now,
            count: 0,
        });
        if expired(window) {
            *window = Window {
                start: now,
                count: 0,
            };
        }
        window.count += 1;
        window.count <= PERMIT_LIMIT
    }
}

pub async fn rate_limit(
    session: Session,
    Extension(limiter): Extension<Arc<RateLimiter>>,
    request: Request,
    next: Next,
) -> Response {
    // Parity with the C# partitioned limiter: a missing or unreadable
    // local_userid means the request takes the anonymous NoLimiter partition.
    if let Ok(Some(user_id)) = session.get::<Uuid>(session::LOCAL_USERID_KEY).await
        && !limiter.acquire(user_id)
    {
        return WebshellError::TooManyRequests(None).into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limiter() -> RateLimiter {
        RateLimiter::new()
    }

    #[test]
    fn allows_up_to_the_permit_limit_within_a_window() {
        let limiter = limiter();
        let user = Uuid::new_v4();
        let start = Instant::now();
        for count in 1..=PERMIT_LIMIT {
            assert!(limiter.check(user, start), "request {count} should pass");
        }
        assert!(
            !limiter.check(user, start),
            "request {PERMIT_LIMIT} over the limit must fail"
        );
        assert!(!limiter.check(user, start + Duration::from_secs(1)));
    }

    #[test]
    fn buckets_are_per_user() {
        let limiter = limiter();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let start = Instant::now();
        for _ in 0..PERMIT_LIMIT {
            assert!(limiter.check(a, start));
        }
        assert!(!limiter.check(a, start));
        assert!(limiter.check(b, start));
    }

    #[test]
    fn the_window_resets_after_a_minute() {
        let limiter = limiter();
        let user = Uuid::new_v4();
        let start = Instant::now();
        for _ in 0..PERMIT_LIMIT {
            assert!(limiter.check(user, start));
        }
        assert!(!limiter.check(user, start + Duration::from_secs(59)));
        assert!(limiter.check(user, start + Duration::from_secs(60)));
        for _ in 0..PERMIT_LIMIT - 1 {
            assert!(limiter.check(user, start + Duration::from_secs(60)));
        }
        assert!(!limiter.check(user, start + Duration::from_secs(60)));
    }

    #[test]
    fn stale_windows_are_swept_past_the_threshold() {
        let limiter = limiter();
        let start = Instant::now();
        for _ in 0..SWEEP_THRESHOLD + 1 {
            limiter.check(Uuid::new_v4(), start);
        }
        assert_eq!(limiter.windows.lock().unwrap().len(), SWEEP_THRESHOLD + 1);

        limiter.check(Uuid::new_v4(), start + WINDOW);
        assert_eq!(limiter.windows.lock().unwrap().len(), 1);
    }
}
