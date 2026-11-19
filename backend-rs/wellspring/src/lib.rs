use std::{error::Error, fmt::Debug};

use serde::Serialize;

pub trait Event: Serialize {
	fn event_type(&self) -> &'static str;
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
    type Error: Error + 'static;

    fn seed() -> Self;

    fn include_event(
        &mut self,
        insertion_time: time::OffsetDateTime,
        event_type: &str,
        event_payload: &str,
    ) -> Result<(), Self::Error>;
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
    StoreError(Box<dyn Error>),
}
impl<E: Error + 'static> From<E> for EvalError {
    fn from(value: E) -> Self {
        Self::StoreError(Box::new(value))
    }
}

pub async fn evaluate_event_async<TR, TErr, TD, TAgg>(
    decision: &TD,
    store: &mut impl EventStore,
) -> Result<Result<TR, TErr>, EvalError>
where
    TD: Decision<TAgg, Output = TR, TErr = TErr>,
    TAgg: Aggregate,
{
    let mut selectors: Vec<_> = decision.initial_selector().into_iter().collect();

    let mut expansions_remaining = 10;
    let mut commit_attempts_remaining = 10;

    loop {
        let (context, commit_lease) = store.query_context(&selectors).await?;

        match decision.decide(context, &selectors) {
            DecisionResult::Accept { output, events } => {
                match commit_lease.commit_events(events).await? {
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
                selectors.extend(more_selectors);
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
    type Err: Error + 'static;

    type CommitLease<'s, TS>: CommitLease
    where
        TS: EventSelector + 's,
        Self: 's;

    async fn query_context<'s, TA, TS>(
        &'s mut self,
        selectors: &'s [TS],
    ) -> Result<(TA, Self::CommitLease<'s, TS>), Self::Err>
    where
        TA: Aggregate,
        TS: EventSelector;
}

#[allow(async_fn_in_trait)]
pub trait CommitLease {
    type Err: Error + 'static;

    async fn commit_events(
        self,
        events: impl IntoIterator<Item: Event>,
    ) -> Result<CommitResult, Self::Err>;
}
