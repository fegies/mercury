use std::future::Future;
use std::pin::Pin;

use appcore::config::AuctionConfig;
use appcore::evaluators::{AuctionDecision, InvariantViolation, evaluate_auction};
use appcore::queries::{self, AuctionSummary, OpenAuction};
use appcore::state::{AuctionState, OutbidReconstruction, UserState};
use deadpool_postgres::{Object, Pool};
use futures_util::FutureExt;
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

// The eval world's outcome shape: the decision's invariant result wrapped in
// the infrastructure error `EvalError`. `TErr` is generic in `dispatch_eval`
// because only the auction world pins it to `InvariantViolation`; user
// provisioning carries its own decision error through the same wrapper.
pub(crate) type EvalOutcome<T> = Result<Result<T, InvariantViolation>, EvalError>;

// The query world's internal error: the same `Some(message)` shape every
// query path maps today.
fn internal(message: impl core::fmt::Display) -> WebshellError {
    WebshellError::Internal(Some(message.to_string()))
}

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

    /// Runs one store operation on the worker thread with its own pooled
    /// connection, mapped through the per-world error of the caller. The
    /// job's future is deliberately !Send (it holds `&dyn` selector borrows)
    /// and stays inside the worker's LocalSet; only the full outcome crosses
    /// back through the reply channel, so `Err(())` merely means the worker
    /// is gone and each world renders its own death error.
    async fn dispatch<T, F, Fut, G>(&self, on_pool_error: G, body: F) -> Result<T, ()>
    where
        F: FnOnce(Object) -> Fut + Send + 'static, // Send binds the closure…
        Fut: Future<Output = T>,                   // …not the future
        G: Fn(String) -> T + Send + 'static,       // pool-open failure, per error world
        T: Send + 'static,
    {
        let pool = self.pool.clone();
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Box::new(move || {
                Box::pin(async move {
                    let outcome = match pool.get().await {
                        Ok(object) => body(object).await,
                        Err(error) => on_pool_error(error.to_string()),
                    };
                    let _ = reply.send(outcome);
                })
            }))
            .await
            .map_err(drop)?; // worker died
        rx.await.map_err(drop)
    }

    /// The worker-death rendering for both error worlds lives inside the
    /// `.map` below: the transport `Err(())` becomes the world's outcome
    /// `Err(_)` and the body's outcome (already shaped as a `Result`) is
    /// handed through. A future-returning, non-awaiting composition — the
    /// whole chain is plain plumbing.
    fn dispatch_query<T, F, Fut>(
        &self,
        body: F,
    ) -> impl Future<Output = Result<T, WebshellError>> + '_
    where
        T: Send + 'static,
        F: FnOnce(Object) -> Fut + Send + 'static,
        // 'static because the bodies own the pooled connection outright; the
        // explicit bound is what the `impl Future + '_` obligation above can
        // prove against.
        Fut: Future<Output = Result<T, WebshellError>> + 'static,
    {
        self.dispatch::<Result<T, WebshellError>, _, _, _>(|message| Err(internal(message)), body)
            .map(|outcome| {
                outcome
                    .map_err(|_| internal("Db backend died"))
                    .and_then(core::convert::identity)
            })
    }

    fn dispatch_eval<T, TErr, F, Fut>(
        &self,
        body: F,
    ) -> impl Future<Output = Result<Result<T, TErr>, EvalError>> + '_
    where
        T: Send + 'static,
        TErr: Send + 'static,
        F: FnOnce(Object) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Result<T, TErr>, EvalError>> + 'static,
    {
        // The pool-open failure keeps today's fixed message; the eval world
        // discards the deadpool detail the query world surfaces.
        self.dispatch::<Result<Result<T, TErr>, EvalError>, _, _, _>(
            |_| Err(EvalError::StoreError("Could not get pg connection".into())),
            body,
        )
        .map(|outcome| {
            outcome
                .map_err(|_| EvalError::StoreError("Db backend died".into()))
                .and_then(core::convert::identity)
        })
    }

    pub fn evaluate_auction<D>(
        &self,
        decision: D,
    ) -> impl Future<Output = EvalOutcome<D::Output>> + '_
    where
        D: AuctionDecision + Send + 'static,
        D::Output: Send + 'static,
    {
        self.dispatch_eval(move |mut object| async move {
            evaluate_auction(decision, &mut PostgresStore::new(&mut **object)).await
        })
    }

    pub fn evaluate_event<TD, TAgg>(
        &self,
        decision: TD,
    ) -> impl Future<Output = Result<Result<TD::Output, TD::TErr>, EvalError>> + '_
    where
        TD: Decision<TAgg> + Send + 'static,
        TAgg: Aggregate + 'static,
        TD::Output: Send + 'static,
        TD::TErr: Send + 'static,
    {
        self.dispatch_eval(move |mut object| async move {
            wellspring::evaluate_event_async(decision, &mut PostgresStore::new(&mut **object)).await
        })
    }

    /// The ids the listing shows: created auctions not in closures recorded
    /// before `closed_before` — all open auctions plus those closed within the
    /// recently-closed window. Compiled from the `ListingSelector`, so the
    /// store stays generic and the shell runs no unbounded event scans.
    pub fn listing_auction_ids(
        &self,
        closed_before: time::OffsetDateTime,
    ) -> impl Future<Output = Result<Vec<Uuid>, WebshellError>> + '_ {
        self.dispatch_query(move |mut object| async move {
            queries::listing_auction_ids(&mut PostgresStore::new(&mut **object), closed_before)
                .await
                .map_err(internal)
        })
    }

    /// The open set the expiry worker re-arms after a restart: created
    /// auctions the closure fold marks neither closed nor cancelled.
    /// Compiled from the `AuctionLifecycleSelector`, which spans every
    /// auction — the reconcile scan the design accepts.
    pub fn open_auctions(
        &self,
    ) -> impl Future<Output = Result<Vec<OpenAuction>, WebshellError>> + '_ {
        self.dispatch_query(move |mut object| async move {
            queries::open_auctions(&mut PostgresStore::new(&mut **object))
                .await
                .map_err(internal)
        })
    }

    pub fn auction_summary(
        &self,
        auction_id: Uuid,
        viewer_id: Option<Uuid>,
    ) -> impl Future<Output = Result<Option<AuctionSummary>, WebshellError>> + '_ {
        // `AuctionConfig` is `Copy`; the 'static closure owns a snapshot of
        // the handle-held config instead of a borrow.
        let auction_config = self.auction_config;
        self.dispatch_query(move |mut object| async move {
            queries::auction_summary(
                &mut PostgresStore::new(&mut **object),
                auction_config,
                auction_id,
                viewer_id,
            )
            .await
            .map_err(internal)
        })
    }

    pub fn auction_state(
        &self,
        auction_id: Uuid,
    ) -> impl Future<Output = Result<AuctionState, WebshellError>> + '_ {
        self.dispatch_query(move |mut object| async move {
            queries::auction_state(&mut PostgresStore::new(&mut **object), auction_id)
                .await
                .map_err(internal)
        })
    }

    /// The live bridge's per-`BidPlaced` attribution read over one auction's
    /// events; the incident (bidder, maximum) is a parameter of the fold.
    pub fn outbid_reconstruction(
        &self,
        auction_id: Uuid,
        incident: (Uuid, rust_decimal::Decimal),
    ) -> impl Future<Output = Result<Option<OutbidReconstruction>, WebshellError>> + '_ {
        self.dispatch_query(move |mut object| async move {
            queries::outbid_reconstruction(
                &mut PostgresStore::new(&mut **object),
                auction_id,
                incident,
            )
            .await
            .map_err(internal)
        })
    }

    /// The cancel notification's audience: every bidder, in first-bid order.
    pub fn distinct_bidders(
        &self,
        auction_id: Uuid,
    ) -> impl Future<Output = Result<Vec<Uuid>, WebshellError>> + '_ {
        self.dispatch_query(move |mut object| async move {
            queries::distinct_bidders(&mut PostgresStore::new(&mut **object), auction_id)
                .await
                .map_err(internal)
        })
    }

    pub fn user_state(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Option<UserState>, WebshellError>> + '_ {
        self.dispatch_query(move |mut object| async move {
            queries::user_state(&mut PostgresStore::new(&mut **object), user_id)
                .await
                .map_err(internal)
        })
    }

    pub fn user_id_by_oid_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> impl Future<Output = Result<Option<Uuid>, WebshellError>> + '_ {
        // The closure must own its captures, so the slices are copied in.
        let issuer = issuer.to_string();
        let subject = subject.to_string();
        self.dispatch_query(move |mut object| async move {
            queries::user_id_by_oid_identity(
                &mut PostgresStore::new(&mut **object),
                &issuer,
                &subject,
            )
            .await
            .map_err(internal)
        })
    }
}
