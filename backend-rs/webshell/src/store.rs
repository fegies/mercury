use deadpool_postgres::Pool;
use std::future::Future;

use crate::error::WebshellError;

// The wellspring evaluation futures capture `&dyn` selector/aggregate
// borrows and are therefore not Send, while axum handlers must return Send
// futures. Driving them to completion on the current worker thread (a
// multi-threaded runtime converts it to a blocking worker for the duration)
// keeps that non-Send borrow scope inside one call.
pub fn drive_local<T>(future: impl Future<Output = T>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(future))
}

pub async fn open_object(pool: &Pool) -> Result<deadpool_postgres::Object, WebshellError> {
    pool.get()
        .await
        .map_err(|error| WebshellError::Internal(Some(error.to_string())))
}
