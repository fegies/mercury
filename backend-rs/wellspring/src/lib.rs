use std::{error::Error, fmt::Debug};

use serde::Serialize;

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

/// Caller-chosen output wrapper for decisions committing more than one event type;
/// serializes transparently so event payloads and dimensions stay flat.
#[derive(Debug)]
pub enum Either<A, B> {
    A(A),
    B(B),
}

impl<A, B> Event for Either<A, B>
where
    A: Event,
    B: Event,
{
    fn event_type(&self) -> &'static str {
        match self {
            Self::A(event) => event.event_type(),
            Self::B(event) => event.event_type(),
        }
    }
}

impl<A, B> serde::Serialize for Either<A, B>
where
    A: Event,
    B: Event,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::A(event) => event.serialize(serializer),
            Self::B(event) => event.serialize(serializer),
        }
    }
}

/// Caller-chosen output wrapper for decisions committing up to three event types;
/// serializes transparently so event payloads and dimensions stay flat.
#[derive(Debug)]
pub enum Either3<A, B, C> {
    A(A),
    B(B),
    C(C),
}

impl<A, B, C> Event for Either3<A, B, C>
where
    A: Event,
    B: Event,
    C: Event,
{
    fn event_type(&self) -> &'static str {
        match self {
            Self::A(event) => event.event_type(),
            Self::B(event) => event.event_type(),
            Self::C(event) => event.event_type(),
        }
    }
}

impl<A, B, C> serde::Serialize for Either3<A, B, C>
where
    A: Event,
    B: Event,
    C: Event,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::A(event) => event.serialize(serializer),
            Self::B(event) => event.serialize(serializer),
            Self::C(event) => event.serialize(serializer),
        }
    }
}

pub trait Aggregate {
    fn seed() -> Self
    where
        Self: Sized;

    fn include_event(
        &mut self,
        insertion_time: time::OffsetDateTime,
        event_type: &str,
        event_payload: &str,
    ) -> Result<(), Box<dyn Error + 'static>>;
}

pub enum DecisionResult<TResult, TNewEvent, TErr, TSelectors> {
    Accept { output: TResult, events: TNewEvent },
    Reject(TErr),
    NeedMoreData { selectors: TSelectors },
}

pub trait EventSelector {
    fn event_types(&self) -> &[&str];
    fn dimensions(&self) -> &dyn erased_serde::Serialize;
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
impl<E: Error + Send + Sync + 'static> From<E> for EvalError {
    fn from(value: E) -> Self {
        Self::StoreError(Box::new(value))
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
        let commit_lease = store.query_context(&selectors, &mut context).await?;

        match decision.decide(context, &owned_selectors) {
            DecisionResult::Accept { output, events } => {
                let owned: Vec<TD::TNewEvent> = events.into_iter().collect();
                let erased: Vec<&dyn ErasedEvent> =
                    owned.iter().map(|e| e as &dyn ErasedEvent).collect();
                match commit_lease.commit_events(&erased).await? {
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
        state: &mut dyn Aggregate,
    ) -> Result<Self::CommitLease<'s>, Self::Err>;
}

#[allow(async_fn_in_trait)]
pub trait CommitLease {
    type Err: Error + Send + Sync + 'static;

    async fn commit_events(self, events: &[&dyn ErasedEvent]) -> Result<CommitResult, Self::Err>;
}
