# Design: auction expiry (auto-close) port

**Status: implemented — bus, scheduler, worker and startup reconcile all
landed; the short-closure e2e assertion (re-enabled integration suite) and
the SSE bridge are the remaining follow-ups.** Tracker reference: item 1 in
[`docs/PORT-STATUS.md`](PORT-STATUS.md). The app bus designed here is
shared infrastructure: tracker item 2 (live events / SSE) builds on it,
which is the rationale for porting the bus first.

.NET reference (kept until the port deletes it):

- `backend/appcore/Infra/Expiry/AuctionExpiryWorker.cs`
- `backend/appcore/Infra/Expiry/AuctionDeadlineScheduler.cs`
- `backend/appcore/Infra/Expiry/AuctionExpiryElapsed.cs` (see D2 — not ported)
- `backend/appcore/Infra/Events/InMemoryAppBus.cs` + `IAppBus.cs`
- Reference tests: `backend/appcore.Tests/Expiry/*`

## Goal

Auctions auto-close when their `closure_time` passes: the store receives
`AuctionClosed { reason: Expired }` with the winner/price computed by the same
evaluator a manual close uses. Today the Rust backend never emits `Expired`,
so auctions stay open forever and keep accepting bids past their deadline.

Non-goals (explicit): live notifications over SSE (tracker item 2 builds on
this design but is its own port); multi-replica correctness (the deadline
scheduler is in-process, same as .NET); persisting deadlines across restarts
(reconciliation from the log covers it).

## Decisions

The headline decisions, made together (2026-12-12; #1–3 in the first review
round, #4 in a later pass):

1. **Port the app bus first.** The expiry worker subscribes to lifecycle
   events exactly like .NET's worker; the bus will be the SSE bridge's feed
   later, so it is designed as shared infrastructure now.
2. **The loop is a webshell tokio task** (`webshell/src/expiry.rs`), spawned
   from `main` after the store handle exists and before the server binds.
   All store access goes through the existing `StoreHandle`; the worker never
   touches a connection itself.
3. **The scheduler is a pure struct** (`appcore::scheduler`): no timers
   inside, `now: OffsetDateTime` is a parameter on every call. The webshell
   loop maps `next_wake()` to `tokio::time::sleep`. Tests drive time
   explicitly instead of faking a clock — a simpler stand-in for .NET's
   `TimeProvider` injection.
4. **The bus is a tokio broadcast channel** (`BusHandle` wraps a
   `broadcast::Sender<DecodedEvent>`). .NET hand-multicasts onto subscriber
   lists only because `System.Threading.Channels` has no broadcast
   primitive; tokio has one, which deletes the fan-out registry along with
   its one genuine hazard (a never-pruned registry of dead subscriber
   senders). The capacity is fixed at creation, so subscribers surface
   falling behind as `RecvError::Lagged` instead of growing a queue forever
   — with a per-subscriber recovery path (see the bus contract below).

Two sub-decisions are embedded here; they deserve review:

### D1 — Where does the bus learn about committed events?

.NET emits from `DbEventStore.Append` after a successful append, centrally.
The Rust equivalent would thread the committed events out of
`wellspring::evaluate_event_async` — but its decision events are a GAT
(`TNewEvents<'s>`), so surfacing them through the core return type is
lifetime surgery, and it would churn every eval call site.

**Decision: emit at the call sites, around the eval.** The webshell handlers
(and the expiry worker for its own closes) emit after a successful eval —
post-commit by construction — through one helper on the `AppState`'s bus
handle. Five emission sites carry meaningful events today:

| Site | Emits | Truthful because |
|---|---|---|
| `create_auction` handler | `AuctionCreated` | output is the handler's own `AuctionCreated` input |
| `extend_close` handler | `AuctionCloseExtended` | same |
| `cancel_auction` handler | `AuctionCancelled` | same |
| `close_auction` handler | `AuctionClosed` (full) | `CloseAuction::Output` **is the committed event** — the evaluator returns the `AuctionClosed` it commits, so the emit cannot drift from what the store received |
| expiry worker after its own successful close | `AuctionClosed` | emits its returned `Output` directly — with the output-event shape, the exact committed event falls out of the eval |

`BidPlaced`, image and user-provisioning events are deferred to the SSE port
(no subscriber consumes them before the bridge). The emission sites are
one-liners beside the existing `evaluate_auction` calls; the risk of "forgot
to emit" stays narrow because the set of bus consumers is explicit.

Rejected alternative, recorded for the record: change
`wellspring::evaluate_event_async` to return the committed events and emit
centrally in `StoreHandle`. It is the honest .NET shape but buys nothing
today: the expiry worker trusts bus payloads (`closure_time` from
`AuctionCreated`/`AuctionCloseExtended`) exactly like .NET, and the future
SSE bridge **re-reads the store** per event anyway (persistence-first, like
its .NET `LiveEventBridge`), so a full-payload central feed is not required.

### D2 — No `AuctionExpiryElapsed` bus round-trip

.NET re-emits the internal `AuctionExpiryElapsed` signal onto the bus and
self-subscribes to it — that is plumbing of the hosted-service shape, not
semantics. In Rust the driver loop handles due ids directly. The divergence
is safe: the signal never left the process in .NET either.

## Architecture

```
                     ┌────────────── webshell/main.rs ──────────────┐
                     │  build pool → schema → StoreHandle::start    │
                     │  AppState { ..., bus: BusHandle }            │
                     │  expiry::spawn(&state)   ← before bind/serve │
                     └────────────┬─────────────────────────────────┘
                                  │ (tokio task)
        webshell/src/expiry.rs    ▼            appcore::scheduler
   ┌──────────────────────────────────┐   ┌───────────────────────────┐
   │ subscribe(lifecycle 4 types)     │   │ DeadlineScheduler         │
   │ reconcile(): open_auctions() ────┼──▶│ schedule / remove         │
   │ loop select! {                   │   │ (HashMap latest-wins +    │
   │   bus event → schedule/remove    │   │  BinaryHeap stale-skip)   │
   │   sleep_until(next_wake, cap 24h)│   │ now as param; no timers   │
   │   → due ids → close eval ────────┼──▶│ due(now) consumed in order│
   └────────────────┬─────────────────┘   └───────────────────────────┘
                    │ StoreHandle::evaluate_auction(CloseAuction::new(
                    │   AuctionClosed{ reason: Expired }, config))
                    ▼
        mercury-store worker thread (existing, unchanged)
                    │
                    ▼
        PostgresStore (existing, unchanged)

   bus (webshell/src/bus.rs): one tokio broadcast channel of DecodedEvent;
   subscribers: expiry worker (4 lifecycle events) — SSE bridge later.
```

### The bus (`webshell/src/bus.rs`) — one broadcast channel, lag-aware subscribers

A `tokio::sync::broadcast` channel of `DecodedEvent`, deliberately in the
webshell crate (the domain crate stays runtime-free, and webshell is the
only subscriber owner today — lift it if a second binary ever needs bus
events).

- `BusHandle(broadcast::Sender<Arc<DecodedEvent>>)` + `Clone` (cloning the
  sender is the handle): `notify(event)` wraps the event in an `Arc` and
  non-`async` `Sender::send`s it — call sites pass plain events;
  `SendError` with no receivers is ignored, like .NET's silent no-op emit.
- `subscribe() = sender.subscribe() -> broadcast::Receiver<Arc<DecodedEvent>>` —
  receivers join by subscribing; subscriber-task death is cleanup-free
  (drop = unsubscribe). No registry, no pruning, no hand fan-out.
- The channel carries `Arc<DecodedEvent>` — .NET's reference semantics
  without the port losing them: a recv is a refcount bump instead of a
  deep copy, and a generous capacity does not scale the channel's peak
  memory with the payload size. `Clone` on `DecodedEvent` stays for the
  eval-side input/output clones (mutation-rate, not bus-related).
- Capacity: a constant fixed at creation (`BUS_CAPACITY`, ~1024 — generous
  against emit bursts and slow subscribers, tiny in memory).

**The contract, precisely** (this is where the design changes vs the
earlier hand-fan-out sketch):

- *Channel-level*: `send` never blocks and never drops; every subscriber
  receives committed events in identical emit order. Emit failures never
  fail the write; `notify` runs strictly **after** a successful eval, so
  only durably committed events flow on the bus (matching .NET). A crash
  between commit and emit loses one notification; restart reconciliation
  papers over it.
- *Subscriber-level*: a receiver reading slower than `BUS_CAPACITY` events
  lags — its missed events are dropped **for that receiver alone** and
  surfaced as `RecvError::Lagged(n)`. That is per-receiver backpressure
  isolation: a slow future SSE bridge cannot stall or grow the expiry
  worker's feed, and vice versa (vs .NET, whose unbounded bus queue grows
  forever if the pump-side consumer stalls).
- *Recovery, per subscriber type*:
  - **Expiry worker** on `Lagged(n)`: `warn!` + **reconcile now**. The
    dangerous lag is a missed `AuctionCreated`/`AuctionCloseExtended`
    (deadline never scheduled); reconcile is exactly the "schedule state is
    suspect — re-derive from the store" path, already built for startup.
    Missed close/cancel events are doubly covered: an orphaned deadline
    hits a benign `InvariantViolation` (dismiss), a missed removal is a
    stale entry that self-clears on pickup.
  - **SSE bridge** (future): tolerates drops by design — notifications are
    transient (its .NET SSE counterpart already drops frames under
    backpressure, `DropOldest` hub channels). A lagged bridge logs and
    continues.

### The scheduler (`appcore/src/scheduler.rs`)

Direct shape of the .NET `AuctionDeadlineScheduler`, minus the timer:

```rust
pub struct Due { pub auction_id: Uuid, pub deadline: OffsetDateTime }

pub struct DeadlineScheduler {
    deadlines: HashMap<Uuid, OffsetDateTime>,   // current deadline per auction
    heap: BinaryHeap<Reverse<(OffsetDateTime, Uuid)>>, // (deadline, id) ties: a total order
}

impl DeadlineScheduler {
    pub fn schedule(&mut self, auction_id: Uuid, deadline: OffsetDateTime); // latest wins
    pub fn remove(&mut self, auction_id: Uuid);
    pub fn due(&mut self, now: OffsetDateTime) -> Vec<Due>; // pops matured entries whose map deadline matches (skip stale); holding a fired entry, like .NET's TryGetNextDue
    pub fn next_wake(&self, now: OffsetDateTime) -> Option<Duration>; // 0 if a due is ready; derived from the map; capped at 24h
    pub fn len(&self) -> usize;
}
```

Semantics carried over 1:1 from .NET: latest-wins upsert; the heap may hold
several entries per id — matured heap entries are skipped unless the heap
timestamp still equals the map's current deadline; the timer wait never sits
parked beyond the **24 h cap**, and every wake re-derives wall-clock from
`OffsetDateTime::now_utc()`, so clock jumps resync at worst at the cap; an
auction removed from the map never fires (its stale heap entries self-clear
on pickup). Two realized divergences, both strictly simplifying: `due` also
*removes the fired entry from the map* (like .NET's `TryGetNextDue` —
otherwise a dead deadline would leave `next_wake` stuck at zero and spin
the loop), and `next_wake` reads the map only, no heap peek (a stale heap
head costs .NET an extra zero-wake; the map can never over-sleep nor miss
its earliest deadline because every live map entry has a matching heap
entry).

The two "lost-wakeup" channels are structurally bounded:
1. a *schedule-change flag* lost by the driver costs nothing — the driver
   re-derives `next_wake` from the map on every pass (the heap is the flag's
   authority, not the flag), matching .NET's cap-1 `DropWrite` channel, and
2. a *due item* can only be lost by never calling `due(now)` again, which
   the loop cannot do (it sweeps on every wake, cap-bounded).

### The worker (`webshell/src/expiry.rs`)

```rust
pub fn spawn(state: &AppState)   // tokio::spawn, owns its own subscription

async fn run(
    store: StoreHandle,
    bus_rx: broadcast::Receiver<DecodedEvent>,
    config: AuctionConfig,
) {
    let mut sched = DeadlineScheduler::default();   // pure state, owned by the loop
    // 1. Subscribe before reconcile (subscribe-first, like .NET):
    //    events arriving during reconciliation schedule themselves; the
    //    reconcile pass covers what's already on disk; upserts are
    //    idempotent (latest wins), so any overlap is harmless.
    reconcile(&store, ...).await;

    // 2. Drive:
    loop {
        tokio::select! {
            received = bus_rx.recv() => match received {
                Ok(DecodedEvent::AuctionCreated(e)) =>
                    sched.schedule(e.auction_id, e.closure_time),
                Ok(DecodedEvent::AuctionCloseExtended(e)) =>
                    sched.schedule(e.auction_id, e.new_closure_time),
                Ok(DecodedEvent::AuctionClosed(e)) => sched.remove(e.auction_id),
                Ok(DecodedEvent::AuctionCancelled(e)) => sched.remove(e.auction_id),
                Ok(_) => {}   // the bus carries other payloads; the scheduler ignores them
                Err(Lagged(n)) => { warn!("bus lag {n}"); reconcile().await; }
                Err(Closed) => return,   // every sender dropped: shutting down
            },
            // No deadlines → sleep the cap and re-check; the bus arm wakes
            // the loop for any schedule change meanwhile.
            _ = tokio::time::sleep(sched.next_wake(now).unwrap_or(Duration::from_secs(24 * 3600))) => {
                let now = OffsetDateTime::now_utc();
                for due in sched.due(now) {
                    handle_due(&store, config, due.auction_id).await;
                }
            }
        }
    }
}
```

`handle_due` maps the eval outcome exactly like the .NET worker maps its
three outcomes:

| eval outcome | Rust | action |
|---|---|---|
| committed | `Ok(Ok(AuctionClosed))` | tracing `info!` ("auto-closed"), emit the returned committed event on the bus |
| raced another writer | `Ok(Err(InvariantViolation))` | benign — a manual close/cancel won; **dismiss** (drop the entry) |
| exhausted / store fault | `Err(EvalError)` | **re-arm**: `schedule(id, now + 10s)` (`RetryDelay`), `warn!` — the .NET code comment applies: without a re-arm, a lost scheduler entry would strand the auction open (still accepting bids) until the next restart |

The re-arm mirrors .NET's: `schedule` is latest-wins, so a re-arm racing a
schedule change is uncomplicated and self-correcting.

The recv arm's `Lagged` case is the bounded-capacity counterpart of the
hand-fan-out sketch's "never drops" promise: instead of an unbounded queue
that silently grows, lag is *detected* and answered with the one operation
that restores full correctness (a fresh reconcile scan), so a burst around
a slow moment still leaves the deadline state exact.

### Reconcile (appcore additions)

Startup reconciliation computes the open set and re-arms every open
auction — restarts survive long-lived deadlines; this is also the drift
guard for the single-process model. The open set is expressed in the
store's query language — *the create/extend events of auctions not in the
set of recorded closures* — instead of folding all closure history
(what .NET's reconcile-read does):

- `appcore::selectors`: `AuctionLifecycleSelector` — `[AUCTION_CREATED,
  AUCTION_CLOSE_EXTENDED]` with `NotIn { auctionId, closures }`, where the
  sub-select reads `[AUCTION_CLOSED, AUCTION_CANCELLED]` with no time
  bound (the clause shape the listing scope established). Deleting is the
  store's job, not the fold's: closed history beyond the closures index
  is never read. It never commits, so the advisory-lock/digest machinery
  is irrelevant rather than bypassed.
- `appcore::state`: `CatalogState { open_auctions: HashMap<Uuid,
  OffsetDateTime> }` aggregate, molded after `ListingState`: decode via
  `events::decode_deserializer`, the later of create/extend per id wins
  (sequence order). With the store scoping the closure question, the fold
  needs no per-auction aggregate at all — its map is the open set's
  deadlines, bounded by the open set rather than the total auction count
  (.NET retains every auction and filters `IsClosed` at read;
  store-scoping is strictly smaller and answers the same). `open()`
  filters nil ids; nil can only arrive from a malformed replay, whose
  worst outcome is one spurious re-arm that `handle_due` dismisses as a
  benign race.
- `appcore::queries`: `open_auctions(store) -> Result<Vec<OpenAuction>, S::Err>`
  where `pub struct OpenAuction { pub auction_id: Uuid, pub closure_time:
  OffsetDateTime }` — the same open set .NET reports, minus the walk.

Failure: best effort, like .NET — log `warn!` and keep the worker running
(the failed reconciliation retries at the next restart; that is .NET's
accepted shape too).

## Wiring checklist (implementation order)

1. `appcore`: `Clone` on `DecodedEvent`; the committed `AuctionClosed` as
   `CloseAuction::Output`; `AuctionLifecycleSelector`; `CatalogState` +
   `queries::open_auctions`; `scheduler::DeadlineScheduler` + unit tests.
2. `webshell`: `bus.rs` (handle + tests); `AppState.bus`; the five emit
   sites; `expiry.rs` (subscribe → reconcile → select! loop → `handle_due`).
3. `main.rs`: spawn expiry before `axum::serve` (store handle + bus must
   exist by then).
4. Tracker updates: item 1 checkboxes; `docs/ARCHITECTURE.md` gets its
   expiry paragraph during the docs-rewrite item (not separately).

## Testing plan

| What | Where | Shape |
|---|---|---|
| Scheduler: latest-wins, stale-skip, due ordering, 24 h cap, next_wake | `appcore/tests/suites/scheduler.rs` | pure, explicit `now` — no timers |
| Reconcile fold: open set over create/extend/close/cancel interplay (mirror of `queries.rs` fixture style incl. cross-auction isolation) | `appcore/tests/suites/queries.rs` (new cases) | `InMemoryEventStore` fixture events |
| Outcome interpretation (commit / reject / re-arm) | `webshell/src/expiry.rs` `#[cfg(test)]` over a factored `interpret(...)` fn | no store needed |
| Bus: fan-out to all subscribers, notify-when-no-subscribers, `Lagged` surfaced on over-cap readers, `Closed` is distinguishable | `webshell/src/bus.rs` `#[cfg(test)]` | tiny-cap channel, task-free |
| Expiry lag recovery: `Lagged` triggers reconcile (open auctions rescheduled) | `webshell/src/expiry.rs` `#[cfg(test)]` over a factored `on_lagged(...)`, or interpreter-style | `InMemoryEventStore` |
| Emission on success (create route → bus receives) | `webshell/src/lib.rs` router tests with a bus-in-`AppState` | tower oneshot + recv |
| Close eval with `Reason::Expired` (winner/price, already-closed rejection) | `appcore/tests/evaluators/close_auction.rs` (extend) | pure decide() |

The `select!` loop glue itself is not unit-tested (needs fake tokio time for
marginal value); the real-process behavior lands in the re-enabled
integration e2e — add a short-closure auction to `tests/integration_test.py`
then, so auto-close has a first-class assertion and not only SSE-adjacent
coverage.

## Follow-ups unlocked

- Tracker item 2 (SSE bridge) subscribes to the bus and re-reads the store
  per event; its connection hub slots alongside `expiry.rs`.
- The periodic reconciliation idea (a drift guard between restarts) is **not**
  added here (no .NET precedent); if ops telemetry ever shows unexplained
  opens, it slots into `expiry.rs` as an extra `select!` arm.

## Open questions for review

1. Full-payload bus vs minimal `LifecycleChange{kind, auction_id}` events —
   **resolved by implementation**: the bus carries full `DecodedEvent`
   payloads (`CloseAuction::Output` is the committed event, so emissions are
   truthful by construction).
2. `AuctionLifecycleSelector` rides the decision-read machinery with a
   `NotIn`-over-closures clause (the reconciliation read never commits, so
   the advisory-lock/digest machinery is irrelevant). That clause shape also
   answered the "unconstrained event scans" concern — the read is store-
   scoped, not a wide fold; see the read-scoping rule in `agents.md`. Should
   `EventStore` ever grow a designated read-only query shape upstream, this
   selector would move there (potential `wellspring` follow-up; dropped if
   answered).
3. Names: `CatalogState` / `open_auctions` / `BusHandle` / `Due` — bikeshed
   welcome, semantics fixed.
