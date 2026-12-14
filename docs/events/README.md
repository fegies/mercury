# Event Sourcing — Project Mercury

This document describes the event-sourced backend of Project Mercury: a self-hosted auction platform for organization-internal auctions. Users browse and bid on auctions; admins create and manage them.

## Design Principles

- **Append-only event log.** Events are never deleted or mutated once persisted. The system state at any point in time is derived by replaying events.
- **Single event table.** All events live in `app_events` with a shared global `sequence_id`. This provides a global ordering across all event types.
- **Dynamic Consistency Boundary (DCB).** Write operations do not target fixed aggregates. Each command declares its own consistency boundary — a query over event types and payload properties — and the result is committed only if that boundary is unchanged since the decision's context was loaded. Conflicts are retried with fresh context (sequential consistency by retry). See [Dynamic Consistency Boundary](dynamic-consistency-boundary.md).
- **State reconstruction.** Aggregate state is reconstructed on demand by replaying the events selected by a scoped query for a given entity.

## The Store — `app_events`

All events live in a single append-only PostgreSQL table, `app_events` (ensured at startup by
`wellspring-store-postgres::create_schema`):

| Column | Type | Description |
|---|---|---|
| `sequence_id` | `bigint GENERATED ALWAYS AS IDENTITY` | Global ordering across all event types; the optimistic-concurrency anchor. |
| `insertion_time` | `timestamptz` | UTC timestamp, defaults to `now()`. |
| `event_type` | `text` | One of the catalog entries below. |
| `payload` | `jsonb` | The event's own JSON object (camelCase keys). |

Indexed on `event_type` and `gin (payload jsonb_path_ops)`. Events are never deleted or mutated.

## Event Catalog

### Auction Lifecycle Events

| Event | Purpose | Key Fields |
|---|---|---|
| `AuctionCreated` | A new auction is created by an admin. | `auctionId`, `title`, `description`, `minimumPrice`, `closureTime`, `isPublished?` |
| `AuctionUpdated` | An admin modifies auction metadata. | `auctionId`, optional `title?`, `description?`, `minimumPrice?`, `isPublished?` |
| `AuctionImagesAdded` | One or more images are attached to an auction. | `auctionId`, list of `{ id, filePath, hash }` |
| `AuctionImagesRemoved` | One or more images are detached from an auction. | `auctionId`, list of image guids |
| `AuctionCloseExtended` | An admin moves the closure time later. | `auctionId`, `newClosureTime` |
| `AuctionClosed` | An auction is closed (manually or by expiry). | `auctionId`, `reason` (`Manual` \| `Expired`), `winnerUserId?`, `winningPrice?` |
| `AuctionCancelled` | An admin cancels the auction — closed with no winner. | `auctionId` |
| `BidPlaced` | A bidder places or raises a maximum bid (see [Bidding rules](../bids.md)). | `auctionId`, `bidderId`, `maximumAmount`, `timestamp` |

### User Provisioning Events

`UserCreated` is the identity→user link record and carries the `oidIss`/`oidSub` dimensions; all other user events key on `userId` alone. This keeps profile and role history attached to the *user*, not to whichever identity performed the login, so multiple IdP identities can be linked to one user in the future (via additional link events). Roles are managed on the IdP side; role events record observed transitions at login time (authorization itself uses the freshly stamped `mercury.role` claim).

| Event | Purpose | Key Fields |
|---|---|---|
| `UserCreated` | First login of an OIDC identity provisions the user. | `userId`, `oidIss`, `oidSub`, `name`, `email?`, `profilePictureUrl?`, `role?` |
| `UserUpdated` | Profile deltas detected at login. | `userId`, optional `name?`, `email?`, `profilePictureUrl?` |
| `UserRoleChanged` | The observed IdP role differs from the recorded one. | `userId`, `role?` (null clears) |

Find-or-create is keyed on the `(oidIss, oidSub)` dimensions of `UserCreated`: concurrent first logins serialize on their advisory locks, the loser's append returns `ConcurrencyConflict` and its retry adopts the winner's user id. Provisioning resolves identity→userId with a small lookup read up front, then scopes the consistency boundary to `UserSelector::for_user(userId)`.

### Bid Events

Bid placement is event-sourced and follows the eBay-style proxy-bidding rules
described in [Bidding rules](../bids.md); `BidPlaced` appears in the catalog
above. Outbid/won/cancelled notifications are live fan-out over SSE, not
persisted events. Withdrawn bids remain future work.

## Concurrency Model

Write operations use a **Dynamic Consistency Boundary** (see [the full scheme](dynamic-consistency-boundary.md)):

- Information gathering is lock-free and declarative: the decision function returns an initial `EventSelector` (event types + payload constraints), the handler reads the context, and the decision may request a wider scope, which triggers a full reload.
- The commit is guarded by a `ConsistencyBoundary` (the accumulated selectors plus `LastPosition` — the global `MAX(sequence_id)` at the last reload).
- Appends run in a short READ COMMITTED transaction. Transaction-scoped advisory locks derived from the payload dimensions the operation reads and writes (acquired in sorted order) prevent write skew. The scope predicate is re-evaluated at insert time: the re-check compares a SHA-256 digest over the matched `sequence_id`s, their count, and the head `MAX(sequence_id)` against what was loaded; any drift answers `ConcurrencyConflict`.
- On conflict the entire pipeline is retried with a freshly loaded context. `Reject` (invariant violation) failures abort immediately and are never retried.

```
Gather phase:  read boundary = DNF of selectors, observe LastPosition = MAX(sequence_id)
Decide phase:  pure decision over the snapshot; may widen scope → full reload
Commit phase:  advisory locks on (property, value) keys → re-check digest + head at insert
               if stale → ConcurrencyConflict → retry from Gather
               if clean → insert events (binary COPY) → commit
```

## Further Reading

- [Auction Lifecycle](auction-lifecycle.md) — Creation, updates, image management, closure invariants and flows.
