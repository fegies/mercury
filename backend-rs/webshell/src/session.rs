use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use time::{Duration, OffsetDateTime};
use tower_sessions::cookie::Key;
use tower_sessions::session::Expiry;
use tower_sessions_cookie_store::{
    CookieSessionConfig, CookieSessionManagerLayer, SameSite, SignedCookie,
};

use crate::config::{AppConfig, Environment};
use crate::error::WebshellError;

pub use tower_sessions::Session;

pub const SESSION_COOKIE_NAME: &str = "session";

pub const LOCAL_USERID_KEY: &str = "local_userid";
pub const ROLES_KEY: &str = "roles";
pub const CSRF_KEY: &str = "csrf";
pub const NONCE_KEY: &str = "nonce";
pub const RETURN_TO_KEY: &str = "return_to";

const EXPIRY_KEY: &str = "expiry";
const SESSION_EXPIRY: Duration = Duration::hours(12);

// The C# cookie policy: HttpOnly, Lax, Secure outside development, absolute
// 12-hour expiry with no sliding. The absolute expiry cannot be expressed as
// a static layer setting (it must start at session creation), so it is
// stamped at creation and carried inside the signed cookie payload; the
// middleware below re-applies it on load so later saves cannot slide it.
pub fn session_layer(
    key: Key,
    environment: Environment,
) -> CookieSessionManagerLayer<SignedCookie> {
    CookieSessionManagerLayer::signed(key).with_config(
        CookieSessionConfig::default()
            .with_name(SESSION_COOKIE_NAME)
            .with_same_site(SameSite::Lax)
            .with_secure(environment != Environment::Development),
    )
}

// Production requires a stable configured key so sessions survive restarts
// and replicas agree; development may fall back to an ephemeral one.
pub fn signing_key(config: &AppConfig) -> Key {
    match &config.session_signing_key {
        Some(hex) => {
            let mut bytes = [0u8; 64];
            for (index, pair) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
                let hi = (pair[0] as char).to_digit(16).expect("validated hex") as u8;
                let lo = (pair[1] as char).to_digit(16).expect("validated hex") as u8;
                bytes[index] = (hi << 4) | lo;
            }
            Key::from(&bytes)
        }
        None => {
            tracing::warn!("MERCURY_SESSION_SIGNING_KEY not set; sessions reset on restart");
            Key::generate()
        }
    }
}

async fn stored_expiry(session: &Session) -> Option<Expiry> {
    let seconds = session.get::<i64>(EXPIRY_KEY).await.ok()??;
    let expiry = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
    Some(Expiry::AtDateTime(expiry))
}

// Only runs once per session: a re-stamp would slide the expiry forward.
pub async fn stamp_absolute_expiry(session: &Session) -> Result<(), WebshellError> {
    if stored_expiry(session).await.is_some() {
        return Ok(());
    }
    let expiry = OffsetDateTime::now_utc() + SESSION_EXPIRY;
    insert(session, EXPIRY_KEY, expiry.unix_timestamp()).await?;
    session.set_expiry(Some(Expiry::AtDateTime(expiry)));
    Ok(())
}

pub async fn insert<T: serde::Serialize>(
    session: &Session,
    key: &str,
    value: T,
) -> Result<(), WebshellError> {
    session
        .insert(key, value)
        .await
        .map_err(|error| WebshellError::Internal(Some(error.to_string())))
}

pub async fn remove(session: &Session, key: &str) -> Result<(), WebshellError> {
    session
        .remove_value(key)
        .await
        .map_err(|error| WebshellError::Internal(Some(error.to_string())))?;
    Ok(())
}

pub async fn restore_absolute_expiry(session: &Session) {
    if let Some(expiry) = stored_expiry(session).await {
        session.set_expiry(Some(expiry));
    }
}

pub async fn restore_absolute_expiry_middleware(
    session: Session,
    request: Request,
    next: Next,
) -> Response {
    restore_absolute_expiry(&session).await;
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tower_sessions::session::{Id, Record};
    use tower_sessions::session_store::{self, SessionStore};

    #[derive(Debug, Default)]
    struct MemoryStore(Mutex<HashMap<Id, Record>>);

    #[async_trait]
    impl SessionStore for MemoryStore {
        async fn create(&self, record: &mut Record) -> session_store::Result<()> {
            self.0.lock().unwrap().insert(record.id, record.clone());
            Ok(())
        }

        async fn save(&self, record: &Record) -> session_store::Result<()> {
            self.0.lock().unwrap().insert(record.id, record.clone());
            Ok(())
        }

        async fn load(&self, session_id: &Id) -> session_store::Result<Option<Record>> {
            Ok(self.0.lock().unwrap().get(session_id).cloned())
        }

        async fn delete(&self, session_id: &Id) -> session_store::Result<()> {
            self.0.lock().unwrap().remove(session_id);
            Ok(())
        }
    }

    fn fresh_session() -> Session {
        Session::new(None, Arc::new(MemoryStore::default()), None)
    }

    #[tokio::test]
    async fn stamps_an_absolute_expiry_on_a_fresh_session() {
        let session = fresh_session();
        stamp_absolute_expiry(&session).await.unwrap();

        let Some(Expiry::AtDateTime(expiry)) = session.expiry() else {
            panic!("the session should carry an absolute expiry");
        };
        let remaining = expiry.unix_timestamp() - OffsetDateTime::now_utc().unix_timestamp();
        assert!(
            (11 * 3600..=12 * 3600).contains(&remaining),
            "expiry should be 12h from now, got {remaining}s"
        );
        assert!(session.get::<i64>(EXPIRY_KEY).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn re_stamping_does_not_slide_the_expiry() {
        let session = fresh_session();
        stamp_absolute_expiry(&session).await.unwrap();
        let stamped = session.expiry();

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        stamp_absolute_expiry(&session).await.unwrap();
        assert_eq!(session.expiry(), stamped);
    }

    #[tokio::test]
    async fn restoring_reapplies_the_stored_expiry() {
        let session = fresh_session();
        session.set_expiry(None);
        stamp_absolute_expiry(&session).await.unwrap();

        let other = fresh_session();
        assert_eq!(other.expiry(), None);
        restore_absolute_expiry(&other).await;
        // Nothing stored yet on the fresh session: no expiry is invented.
        assert_eq!(other.expiry(), None);

        insert(&other, EXPIRY_KEY, expiry_of(&session).await)
            .await
            .unwrap();
        restore_absolute_expiry(&other).await;
        let Some(Expiry::AtDateTime(restored)) = other.expiry() else {
            panic!("the restored session should carry an absolute expiry");
        };
        assert_eq!(
            restored.unix_timestamp(),
            expected_timestamp(&session).await
        );
    }

    async fn expiry_of(session: &Session) -> i64 {
        session.get::<i64>(EXPIRY_KEY).await.unwrap().unwrap()
    }

    async fn expected_timestamp(session: &Session) -> i64 {
        let Some(Expiry::AtDateTime(stamped)) = session.expiry() else {
            panic!("the session should carry an absolute expiry");
        };
        stamped.unix_timestamp()
    }
}
