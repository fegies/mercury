pub mod either;

pub use either::{Either, Either3};

use std::{error::Error, fmt::Debug};

use serde::{Deserializer, Serialize};

pub trait Event: Serialize {
    fn event_type(&self) -> &'static str;
}

pub trait ErasedEvent: erased_serde::Serialize {
    fn event_type(&self) -> &'static str;
}

impl<T: Event> ErasedEvent for T {
    fn event_type(&self) -> &'static str {
        Event::event_type(self)
    }
}

pub trait Aggregate {
    fn seed() -> Self
    where
        Self: Sized;

    fn include_event<'de, D: Deserializer<'de>>(
        &mut self,
        insertion_time: time::OffsetDateTime,
        event_type: &str,
        event_payload: D,
    ) -> Result<(), D::Error>
    where
        D::Error: Error + 'static + Send + Sync;
}

pub enum DecisionResult<TResult, TNewEvent, TErr, TSelectors> {
    Accept { output: TResult, events: TNewEvent },
    Reject(TErr),
    NeedMoreData { selectors: TSelectors },
}

pub enum DimensionQueryClause<'a> {
    ExactSubsetMatch(&'a dyn erased_serde::Serialize),
    NotIn {
        linking_dimension: &'a str,
        subset: &'a dyn EventSelector,
    },
    LessThan {
        dimension: &'a str,
        value: &'a dyn erased_serde::Serialize,
    },
    /// Rows inserted before the given instant — the only handle on the
    /// insertion-time column, which payload clauses cannot reach.
    InsertedBefore(time::OffsetDateTime),
}

pub trait EventSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(&'s [&'s str], &mut dyn Iterator<Item = DimensionQueryClause<'s>>),
    );
}

pub trait Decision<TContext>: Sized {
    type Output;
    type TNewEvent: Event;
    type TErr;
    type TSelector<'s>: EventSelector
    where
        Self: 's;
    type TNewEvents<'s>: IntoIterator<Item = Self::TNewEvent>
    where
        Self: 's;
    type TSelectors<'s>: IntoIterator<Item = Self::TSelector<'s>>
    where
        Self: 's;

    fn initial_selector<'s>(&'s self) -> impl IntoIterator<Item = Self::TSelector<'s>> {
        []
    }

    fn decide<'s>(
        &'s self,
        context: TContext,
        selectors: &[Self::TSelector<'s>],
    ) -> DecisionResult<Self::Output, Self::TNewEvents<'s>, Self::TErr, Self::TSelectors<'s>>;
}

#[derive(Debug)]
pub enum EvalError {
    ExpansionsExhausted,
    CommitAttemptsExhausted,
    StoreError(Box<dyn Error + Send + Sync>),
}

impl Error for EvalError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            EvalError::StoreError(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}
impl core::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EvalError::ExpansionsExhausted => write!(
                f,
                "The maximum number of expansion attempts has been exhausted"
            ),
            EvalError::CommitAttemptsExhausted => write!(
                f,
                "the maximum number of commit attempts has been exhausted"
            ),
            EvalError::StoreError(error) => write!(f, "The store returned an error: {error}"),
        }
    }
}

pub async fn evaluate_event_async<TD, TAgg>(
    decision: TD,
    store: &mut impl EventStore,
) -> Result<Result<TD::Output, TD::TErr>, EvalError>
where
    TD: Decision<TAgg>,
    TAgg: Aggregate + Sized,
{
    let mut owned_selectors: Vec<_> = decision.initial_selector().into_iter().collect();
    let mut selectors: Vec<&dyn EventSelector> = owned_selectors
        .iter()
        .map(|s| s as &dyn EventSelector)
        .collect();

    let mut expansions_remaining = 10;
    let mut commit_attempts_remaining = 10;

    loop {
        let mut context = TAgg::seed();
        let commit_lease = store
            .query_context(&selectors, &mut context)
            .await
            .map_err(store_err)?;

        match decision.decide(context, &owned_selectors) {
            DecisionResult::Accept { output, events } => {
                let owned: Vec<TD::TNewEvent> = events.into_iter().collect();
                let erased: Vec<&dyn ErasedEvent> =
                    owned.iter().map(|e| e as &dyn ErasedEvent).collect();
                match commit_lease
                    .commit_events(&erased)
                    .await
                    .map_err(store_err)?
                {
                    CommitResult::Committed => {
                        return Ok(Ok(output));
                    }
                    CommitResult::ConcurrencyConflict => {
                        commit_attempts_remaining -= 1;
                        if commit_attempts_remaining == 0 {
                            return Err(EvalError::CommitAttemptsExhausted);
                        }
                    }
                }
            }
            DecisionResult::Reject(rejection) => {
                return Ok(Err(rejection));
            }
            DecisionResult::NeedMoreData {
                selectors: more_selectors,
            } => {
                expansions_remaining -= 1;
                if expansions_remaining == 0 {
                    return Err(EvalError::ExpansionsExhausted);
                }
                core::mem::drop(commit_lease);
                owned_selectors.extend(more_selectors);
                selectors = owned_selectors
                    .iter()
                    .map(|s| s as &dyn EventSelector)
                    .collect();
            }
        }
    }

    fn store_err(e: impl Error + Send + Sync + 'static) -> EvalError {
        EvalError::StoreError(Box::new(e))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitResult {
    Committed,
    ConcurrencyConflict,
}

#[allow(async_fn_in_trait)]
pub trait EventStore {
    type Err: Error + Send + Sync + 'static;

    type CommitLease<'s>: CommitLease
    where
        Self: 's;

    async fn query_context<'s>(
        &'s mut self,
        selectors: &'s [&'s dyn EventSelector],
        state: &mut impl Aggregate,
    ) -> Result<Self::CommitLease<'s>, Self::Err>;
}

#[allow(async_fn_in_trait)]
pub trait CommitLease {
    type Err: Error + Send + Sync + 'static;

    async fn commit_events(self, events: &[&dyn ErasedEvent]) -> Result<CommitResult, Self::Err>;
}
