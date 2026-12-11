use std::future::Future;
use std::pin::Pin;

use appcore::config::AuctionConfig;
use appcore::evaluators::{AuctionDecision, InvariantViolation, evaluate_auction};
use appcore::services::{AuctionService, AuctionSummary, UserService};
use appcore::state::{AuctionState, UserState};
use deadpool_postgres::{Object, Pool};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;
use wellspring::{Aggregate, Decision, EvalError};
use wellspring_store_postgres::PostgresStore;

use crate::error::WebshellError;

// Handlers must return Send futures while the store futures capture `&dyn`
// selector borrows, so a dedicated worker thread runs every store operation
// on its own pooled connection inside a LocalSet and replies over a oneshot
// channel.

type Job = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()>>> + Send>;

type EvaluateEventReply<TD, TAgg> = oneshot::Sender<
    Result<Result<<TD as Decision<TAgg>>::Output, <TD as Decision<TAgg>>::TErr>, EvalError>,
>;

#[derive(Clone)]
pub struct StoreHandle {
    tx: mpsc::Sender<Job>,
    pool: Pool,
    auction_config: AuctionConfig,
}

impl StoreHandle {
    pub fn start(pool: Pool, auction_config: AuctionConfig) -> Self {
        let (tx, mut rx) = mpsc::channel::<Job>(64);
        std::thread::Builder::new()
            .name("mercury-store".to_string())
            .spawn(move || {
                let runtime = tokio::runtime::LocalRuntime::new()
                    .expect("the store worker runtime should build");
                runtime.block_on(async move {
                    while let Some(job) = rx.recv().await {
                        tokio::task::spawn_local(job());
                    }
                });
            })
            .expect("the store worker thread should spawn");
        Self {
            tx,
            pool,
            auction_config,
        }
    }

    pub async fn evaluate_auction<D>(
        &self,
        decision: D,
    ) -> Result<Result<D::Output, InvariantViolation>, EvalError>
    where
        D: AuctionDecision + Send + 'static,
        D::Output: Send + 'static,
    {
        let pool = self.pool.clone();
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move || {
                Box::pin(job_evaluate_auction(pool, decision, reply))
            }))
            .await
            .map_err(|_| backend_died())?;
        return rx.await.map_err(|_| backend_died())?;

        fn backend_died() -> EvalError {
            EvalError::StoreError("Db backend died".into())
        }
    }

    pub async fn evaluate_event<TD, TAgg>(
        &self,
        decision: impl Into<TD> + Send + 'static,
    ) -> Result<Result<TD::Output, TD::TErr>, EvalError>
    where
        TD: Decision<TAgg> + Send + 'static,
        TAgg: Aggregate + 'static,
        TD::Output: Send + 'static,
        TD::TErr: Send + 'static,
    {
        let pool = self.pool.clone();
        let (reply, rx) = oneshot::channel();

        self.tx
            .send(Box::new(move || {
                Box::pin(job_evaluate_event(pool, decision.into(), reply))
            }))
            .await
            .map_err(|_| EvalError::StoreError("Db backend died".into()))?;

        return rx
            .await
            .map_err(|_| EvalError::StoreError("Db backend died".into()))?;
    }

    /// The ids the listing shows: created auctions not in closures recorded
    /// before `closed_before` — all open auctions plus those closed within the
    /// recently-closed window. Compiled from the `ListingSelector`, so the
    /// store stays generic and the shell runs no unbounded event scans.
    pub async fn listing_auction_ids(
        &self,
        closed_before: time::OffsetDateTime,
    ) -> Result<Vec<Uuid>, WebshellError> {
        let pool = self.pool.clone();
        let auction_config = self.auction_config;
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move || {
                Box::pin(job_listing_auction_ids(
                    pool,
                    auction_config,
                    closed_before,
                    reply,
                ))
            }))
            .await
            .map_err(|_| backend_died())?;
        return rx.await.map_err(|_| backend_died())?;

        fn backend_died() -> WebshellError {
            WebshellError::Internal(Some("Db backend died".to_owned()))
        }
    }

    pub async fn auction_summary(
        &self,
        auction_id: Uuid,
        viewer_id: Option<Uuid>,
    ) -> Result<Option<AuctionSummary>, WebshellError> {
        let pool = self.pool.clone();
        let auction_config = self.auction_config;
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move || {
                Box::pin(job_auction_summary(
                    pool,
                    auction_config,
                    auction_id,
                    viewer_id,
                    reply,
                ))
            }))
            .await
            .map_err(|_| backend_died())?;
        return rx.await.map_err(|_| backend_died())?;

        fn backend_died() -> WebshellError {
            WebshellError::Internal(Some("Db backend died".to_owned()))
        }
    }

    pub async fn auction_state(&self, auction_id: Uuid) -> Result<AuctionState, WebshellError> {
        let pool = self.pool.clone();
        let auction_config = self.auction_config;
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move || {
                Box::pin(job_auction_state(pool, auction_config, auction_id, reply))
            }))
            .await
            .map_err(|_| backend_died())?;
        return rx.await.map_err(|_| backend_died())?;

        fn backend_died() -> WebshellError {
            WebshellError::Internal(Some("Db backend died".to_owned()))
        }
    }

    pub async fn user_by_id(&self, user_id: Uuid) -> Result<Option<UserState>, WebshellError> {
        let pool = self.pool.clone();
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move || {
                Box::pin(job_user_by_id(pool, user_id, reply))
            }))
            .await
            .map_err(|_| backend_died())?;
        return rx.await.map_err(|_| backend_died())?;

        fn backend_died() -> WebshellError {
            WebshellError::Internal(Some("Db backend died".to_owned()))
        }
    }

    pub async fn user_id_by_oid_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<Option<Uuid>, WebshellError> {
        let pool = self.pool.clone();
        let issuer = issuer.to_string();
        let subject = subject.to_string();
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move || {
                Box::pin(job_user_id_by_oid_identity(pool, issuer, subject, reply))
            }))
            .await
            .map_err(|_| backend_died())?;
        return rx.await.map_err(|_| backend_died())?;

        fn backend_died() -> WebshellError {
            WebshellError::Internal(Some("Db backend died".to_owned()))
        }
    }
}

async fn open(pool: &Pool) -> Result<Object, WebshellError> {
    pool.get()
        .await
        .map_err(|error| WebshellError::Internal(Some(error.to_string())))
}

async fn job_evaluate_auction<D>(
    pool: Pool,
    decision: D,
    reply: oneshot::Sender<Result<Result<D::Output, InvariantViolation>, EvalError>>,
) where
    D: AuctionDecision + Send + 'static,
    D::Output: Send + 'static,
{
    let outcome = async {
        let mut object = pool
            .get()
            .await
            .map_err(|_| EvalError::StoreError("Could not get pg connection".into()))?;
        evaluate_auction(decision, &mut PostgresStore::new(&mut **object)).await
    }
    .await;
    let _ = reply.send(outcome);
}

async fn job_evaluate_event<TD, TAgg>(pool: Pool, decision: TD, reply: EvaluateEventReply<TD, TAgg>)
where
    TD: Decision<TAgg> + Send + 'static,
    TAgg: Aggregate + 'static,
    TD::Output: Send + 'static,
    TD::TErr: Send + 'static,
{
    let outcome = async {
        let mut object = pool
            .get()
            .await
            .map_err(|_| EvalError::StoreError("Could not get pg connection".into()))?;
        wellspring::evaluate_event_async(decision, &mut PostgresStore::new(&mut **object)).await
    }
    .await;
    let _ = reply.send(outcome);
}

async fn job_listing_auction_ids(
    pool: Pool,
    auction_config: AuctionConfig,
    closed_before: time::OffsetDateTime,
    reply: oneshot::Sender<Result<Vec<Uuid>, WebshellError>>,
) {
    let outcome = async {
        let mut object = open(&pool).await?;
        AuctionService::new(&mut PostgresStore::new(&mut **object), auction_config)
            .listing_auction_ids(closed_before)
            .await
            .map_err(|error| WebshellError::Internal(Some(error.to_string())))
    }
    .await;
    let _ = reply.send(outcome);
}

async fn job_auction_summary(
    pool: Pool,
    auction_config: AuctionConfig,
    auction_id: Uuid,
    viewer_id: Option<Uuid>,
    reply: oneshot::Sender<Result<Option<AuctionSummary>, WebshellError>>,
) {
    let outcome = async {
        let mut object = open(&pool).await?;
        AuctionService::new(&mut PostgresStore::new(&mut **object), auction_config)
            .get_auction_summary(auction_id, viewer_id)
            .await
            .map_err(|error| WebshellError::Internal(Some(error.to_string())))
    }
    .await;
    let _ = reply.send(outcome);
}

async fn job_auction_state(
    pool: Pool,
    auction_config: AuctionConfig,
    auction_id: Uuid,
    reply: oneshot::Sender<Result<AuctionState, WebshellError>>,
) {
    let outcome = async {
        let mut object = open(&pool).await?;
        AuctionService::new(&mut PostgresStore::new(&mut **object), auction_config)
            .get_auction_state(auction_id)
            .await
            .map_err(|error| WebshellError::Internal(Some(error.to_string())))
    }
    .await;
    let _ = reply.send(outcome);
}

async fn job_user_by_id(
    pool: Pool,
    user_id: Uuid,
    reply: oneshot::Sender<Result<Option<UserState>, WebshellError>>,
) {
    let outcome = async {
        let mut object = open(&pool).await?;
        UserService::new(&mut PostgresStore::new(&mut **object))
            .get_user_by_id(user_id)
            .await
            .map_err(|error| WebshellError::Internal(Some(error.to_string())))
    }
    .await;
    let _ = reply.send(outcome);
}

async fn job_user_id_by_oid_identity(
    pool: Pool,
    issuer: String,
    subject: String,
    reply: oneshot::Sender<Result<Option<Uuid>, WebshellError>>,
) {
    let outcome = async {
        let mut object = open(&pool).await?;
        UserService::new(&mut PostgresStore::new(&mut **object))
            .find_user_id_by_oid_identity(&issuer, &subject)
            .await
            .map_err(|error| WebshellError::Internal(Some(error.to_string())))
    }
    .await;
    let _ = reply.send(outcome);
}
