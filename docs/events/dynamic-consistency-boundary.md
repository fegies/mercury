# Dynamic Consistency Boundary

The event-sourcing write path uses a **Dynamic Consistency Boundary (DCB)** instead of fixed aggregates. A DCB lets each incoming command decide *which* events form the consistency boundary for its own decision, rather than binding every operation to a pre-declared aggregate/stream.

The pattern is generic across use cases — auction lifecycle events, user signup, bids, etc. Nothing in the machinery knows about domains.

## Principles

1. **Lock-free information gathering.** The handler reads the context the decision needs *before* any lock is taken. Slow decisions never block writers.
2. **One query per decision round.** The decision describes its context needs declaratively (event types + payload constraints). The handler performs exactly one read for the whole accumulated scope, then asks the decision to evaluate. If the decision realizes it needs more context, the handler widens the scope and re-reads the *entire* scope (a full reload — never incremental merges).
3. **Sequential consistency by retry.** The result is committed only if the payload set the decision was based on hasn't changed since gathering. If it has, a conflict is detected and the whole pipeline is retried with freshly loaded context. Retries converge to a sequential execution order.
4. **Scopes are live JSON predicates.** A scope is re-evaluated against the database at insert time. Writers do **not** pre-declare tags or streams; every top-level scalar JSON property of an event payload is implicitly a dimension that any query may constrain. Indexes can be added per hot path later without interface changes.
5. **No serializable transactions.** Isolation is READ COMMITTED. Atomicity of "check + insert" is provided by transaction-scoped advisory locks derived from the payload dimensions the operation reads *and* writes.
6. **Invariant violations abort, never retry.** Domain validation failures (`InvariantViolation`) propagate immediately. Only concurrency conflicts and transient DB errors trigger the retry loop.

## Terminology

| Term | Meaning |
|---|---|
| `EventSelector` | One conjunctive term: a set of event types **and** payload dimension constraints. |
| `ConsistencyBoundary` | The disjunction of selectors consulted by a decision, plus `LastPosition`. |
| `LastPosition` | `MAX(sequence_id)` over the events matching the boundary's selectors at the most recent read (`0` when none match). |
| `EventContext` | Immutable snapshot: the events matching the boundary plus its `Head`. |
| Dimension | A top-level scalar property of an event payload (e.g. `auctionId`, `userId`). Queries constrain dimensions; events carry them implicitly. |

In the Rust engine (`backend-rs/wellspring/src/`) these conceptual terms map as follows: the
snapshot is the aggregate context itself (`Aggregate::seed()` plus the folded events), and the
boundary's head/digest state rides inside the store's `CommitLease` until `commit_events` returns.

## Interfaces

The engine lives in `backend-rs/wellspring/`; the sketch below is abridged — the full definitions
are in `wellspring/src/lib.rs`:

```rust
pub trait Event: Serialize {
    fn event_type(&self) -> &'static str;
}
/// Type-erased counterpart, used by the store's binary COPY path.
pub trait ErasedEvent: erased_serde::Serialize {
    fn event_type(&self) -> &'static str;
}

/// The decision context: seeded empty and folded over the events the
/// boundary's selectors match.
pub trait Aggregate {
    fn seed() -> Self;
    fn include_event<'de, D: Deserializer<'de>>(
        &mut self,
        insertion_time: OffsetDateTime,
        event_type: &str,
        event_payload: D,
    ) -> Result<(), D::Error>;
}

/// One dimension clause, compiled to SQL by the store:
pub enum DimensionQueryClause<'a> {
    /// jsonb containment (`payload @> $value`).
    ExactSubsetMatch(&'a dyn erased_serde::Serialize),
    /// Events matching the selector must not appear in a sub-selection
    /// joined over a dimension (`NotIn` over a linked sub-select).
    NotIn { linking_dimension: &'a str, subset: &'a dyn EventSelector },
    /// `payload -> dimension < $value` (jsonb comparison).
    LessThan { dimension: &'a str, value: &'a dyn erased_serde::Serialize },
    /// `insertion_time < boundary` — the only clause that reaches the
    /// insertion-time column; contributes no lock keys (rides the head/digest check).
    InsertedBefore(OffsetDateTime),
}

/// One conjunctive term: event types **and** dimension clauses.
pub trait EventSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = DimensionQueryClause<'s>>,
        ),
    );
}

pub enum DecisionResult<TResult, TNewEvents, TErr, TSelectors> {
    Accept { output: TResult, events: TNewEvents },
    Reject(TErr),                           // invariant violation — aborts, never retried
    NeedMoreData { selectors: TSelectors }, // widen the scope → full reload
}

pub trait Decision<TContext>: Sized {
    type Output;
    // plus TNewEvent, TErr, TSelector, TNewEvents, TSelectors associated items
    fn initial_selector(&self) -> impl IntoIterator<Item = Self::TSelector>;
    fn decide(
        &self,
        context: TContext,
        selectors: &[Self::TSelector],
    ) -> DecisionResult<Self::Output, Self::TNewEvents, Self::TErr, Self::TSelectors>;
}

pub trait EventStore {
    type Err: Error + Send + Sync + 'static;
    type CommitLease<'s>: CommitLease where Self: 's;

    // One scoped read over the whole boundary (a single SELECT compiled from
    // the selectors) that seeds the aggregate and hands back the commit lease.
    async fn query_context<'s>(
        &'s mut self,
        selectors: &'s [&'s dyn EventSelector],
        state: &mut impl Aggregate,
    ) -> Result<Self::CommitLease<'s>, Self::Err>;
}

pub trait CommitLease {
    type Err: Error + Send + Sync + 'static;
    // Commits iff the boundary is still unchanged since the read; a stale
    // boundary answers ConcurrencyConflict and the caller retries with fresh context.
    async fn commit_events(self, events: &[&dyn ErasedEvent]) -> Result<CommitResult, Self::Err>;
}

pub enum CommitResult { Committed, ConcurrencyConflict }

pub enum EvalError {
    ExpansionsExhausted,       // more than 10 NeedMoreData rounds
    CommitAttemptsExhausted,   // more than 10 ConcurrencyConflict retries
    StoreError(Box<dyn Error + Send + Sync>),
}

/// The evaluate loop: gather → decide → conditional append, with the budgets
/// pinned in code (10 commit attempts / 10 selector expansions — not configurable).
pub async fn evaluate_event_async<TD, TAgg>(
    decision: TD,
    store: &mut impl EventStore,
) -> Result<Result<TD::Output, TD::TErr>, EvalError>
where
    TD: Decision<TAgg>,
    TAgg: Aggregate + Sized;
```

## Handler loop

Driven by `evaluate_event_async` (budgets pinned at 10 commit attempts / 10 expansions):

```
selectors  = decision.initial_selector()
attempts   = 10           # commit retries
expansions = 10           # scope widenings
loop:
    context = Aggregate::seed()
    lease   = store.query_context(&selectors, &mut context)     # one scoped SELECT, lock-free

    match decision.decide(context, &selectors):
        Accept { output, events } =>
            match lease.commit_events(events):                  # may answer ConcurrencyConflict
                Committed           → return Ok(Ok(output))
                ConcurrencyConflict → attempts -= 1; retry from the top with fresh context
        Reject(err) => return Ok(Err(err))                      # abort, never retried
        NeedMoreData { more } =>
            selectors += more; expansions -= 1                  # FULL reload next iteration
            (0 expansions left → EvalError::ExpansionsExhausted)
```

## Append protocol (PostgreSQL, READ COMMITTED)

Implemented by the Postgres store's `CommitLease` (`commit_events`):

```
BEGIN;  -- READ COMMITTED

-- 1. Acquire advisory locks (transaction-scoped) over the lock keys collected
--    read-side (concrete constraints of boundary.Selectors) and write-side
--    (top-level scalars of each inserted event's payload), sorted and
--    deduplicated. Sent as ONE statement over two int8[] arrays:
--      dimension-name keys    → pg_advisory_xact_lock_shared(l)
--      (property, value) keys → pg_advisory_xact_lock(v)
SELECT ... FROM unnest($name_keys) l, unnest($pair_keys) v;

-- 2. Re-evaluate the boundary NOW, against everything committed so far —
--    head, matched count and a content digest must still equal the values
--    captured at gather time:
SELECT COALESCE(MAX(sequence_id), 0),
       sha256(COALESCE(string_agg(int8send(sequence_id), '' ORDER BY sequence_id), '\x'::bytea)),
       COUNT(*)
  FROM app_events WHERE <DNF compiled from boundary.Selectors>;
if head moved past the loaded position, or digest/count differ
   → ConcurrencyConflict;   -- rollback, the evaluate loop retries

-- 3. Insert the result events and commit (locks released by the transaction;
--    insertion_time defaults to now()).
COPY app_events (event_type, payload) FROM STDIN (FORMAT BINARY);
COMMIT;
```

The locks exist solely to stop two concurrent appends from both passing the boundary re-check (write skew under READ COMMITTED). They are held only for the duration of the append — never during information gathering. Unrelated partitions do not share keys and do not contend; only genuine scope overlap serializes.

Roundtrips are constant: the lock statement and the digest/head re-check are two statements inside the transaction, all inserts go out as a single binary `COPY`, and insertion_time needs no parameterization — the cost of an append does not grow with the number of lock keys or events.

## Soundness

- **Read-side locking:** every operation locks every partition it consulted, so two operations whose scopes can observe each other's writes always contend on a shared key.
- **Write-side locking:** because every top-level scalar property is a dimension, any event that *matches* a selector necessarily carries the `(property, value)` pairs of that selector's constraints — so its inserter locks a key the reader holds. Cross-partition outputs (e.g. a `BidPlaced` decision emitting an `OwnerNotified` event for a different user) are still protected: the write-side lock derived from the notification's own properties makes readers of *that* partition serialize against us.
- **Position check:** the commit lease carries the head (`MAX(sequence_id)` over the events that matched the boundary at read; `0` when none matched), a SHA-256 digest over the matched sequence ids (accumulated big-endian on the Rust side; `sha256(string_agg(int8send(...)))` on the SQL side), and the matched count. The read returns the complete matched set, so every matched event in the loaded context has `sequence_id ≤ head`; any event matching the boundary but appended concurrently has `sequence_id > head` (the global sequence is monotonic) or lands after the recorded ones — changing head, digest or count — and is therefore detected.
- **Event validity:** event payloads must be JSON objects, and every persisted event must carry at least one top-level scalar property (a property-less event could never be matched by any scope and would silently live outside all consistency boundaries).

## Conflict handling

A `ConcurrencyConflict` restarts the entire pipeline — the decision is re-run against a freshly loaded context. This is what provides sequential consistency: concurrent operations may interleave arbitrarily, but every committed outcome is the result of a decision made against a context that was still current at commit time, and retries converge to the order in which the appends actually committed.

## Notes

- **Dimension matching is declarative JSONB.** The compiled scope predicate is a DNF of
  `event_type = ANY($types)` terms joined with their clauses: exact constraints as jsonb
  containment (`payload @> $value`), orderings as `payload -> dimension < $value`, and the
  inserted-before bound on the `insertion_time` column (the only clause that can reach it — it
  contributes no lock keys and leans on the head/digest check). Values are bound as JSONB
  parameters, not text-matched: numeric dimension values compare as JSON numbers — constrain
  numeric dimensions with care and keep value formatting consistent.
- **Lock keys are stable hashes.** Dimension-name keys and `(property, value)` pair keys are
  XXH3 64-bit digests of the rendered field name / name-values pair (see
  `wellspring-store-postgres/src/scalar_extraction/`); collisions only cause extra
  serialization, never incorrectness.

## Test strategy

An in-memory event store (`appcore/tests/infrastructure::InMemoryEventStore`) mirroring the append semantics (selector matching, sequence-id assignment, conflict detection, payload validation) provides deterministic test doubles. Concurrency conflicts are injected directly rather than simulated through threads, so the retry loop is exercised without flakiness. The live-Postgres path (selector→SQL compilation, advisory locks, digest/head re-check, `COPY`) is exercised end to end by the NixOS VM integration journey (`tests/`); a dedicated live-Postgres *unit* harness is a known gap.
