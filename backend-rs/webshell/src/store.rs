use std::future::Future;
use std::pin::Pin;

use deadpool_postgres::Pool;
use tokio::sync::{mpsc, oneshot};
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
}

impl StoreHandle {
    pub fn start(pool: Pool) -> Self {
        let (tx, mut rx) = mpsc::channel::<Job>(1);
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
        Self { tx, pool }
    }

    pub async fn evaluate_event<TD, TAgg>(
        &self,
        decision: impl Into<TD> + Send + 'static,
    ) -> Result<Result<TD::Output, TD::TErr>, WebshellError>
    where
        TD: Decision<TAgg> + Send + 'static,
        TAgg: Aggregate + 'static,
        TD::Output: Send + 'static,
        TD::TErr: Send + 'static,
    {
        let pool = self.pool.clone();
        let (tx, rx) = oneshot::channel();

        self.tx
            .send(Box::new(move || {
                Box::pin(async move {
                    let res = async move {
                        let mut connection = pool.get().await.map_err(|_| {
                            WebshellError::Internal(Some("Could not get pg connection".to_owned()))
                        })?;
                        wellspring::evaluate_event_async(
                            decision.into(),
                            &mut PostgresStore::new(&mut **connection),
                        )
                        .await
                        .map_err(|e| WebshellError::Internal(Some(e.to_string())))
                    };
                    _ = tx.send(res.await);
                })
            }))
            .await
            .map_err(|_| backend_died())?;

        return rx.await.map_err(|_| backend_died())?;

        fn backend_died() -> WebshellError {
            WebshellError::Internal(Some("Db backend died".to_owned()))
        }
    }
}
