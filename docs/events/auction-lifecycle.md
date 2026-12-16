# Auction Lifecycle

This document covers the full lifecycle of an auction in Project Mercury: creation, updates, image management, and closure. Each section describes the relevant events, invariants, user stories, and flow.

---

## Auction Creation

### Event

`AuctionCreated`

| Field | Type | Description |
|---|---|---|
| `auctionId` | guid | Unique identifier for the auction. Generated server-side. |
| `title` | string | Display name of the auction. |
| `description` | string | Longer description of the item or auction terms. |
| `minimumPrice` | decimal | Lowest acceptable bid. |
| `closureTime` | datetime | UTC timestamp after which no new bids are accepted. |
| `isPublished` | bool? | Whether the auction is visible to non-admin users. Unpublished auctions are hidden from them (404). |

### Invariants

- `Title` must be non-empty.
- `MinimumPrice` must be greater than or equal to 0.
- `closureTime` must be in the future at the time of creation.
- Only users with the Admin role may create auctions.

### User Story

As an admin, I want to create a new auction with a title, description, minimum price, and closure time so that organization members can begin bidding.

### Flow

1. Admin submits the auction form via the `/manage-auctions/new` route.
2. The backend validates all fields against the invariants above.
3. An `AuctionCreated` event is persisted.
4. The frontend redirects to the newly created auction detail page.

---

## Auction Updates

### Event

`AuctionUpdated`

| Field | Type | Description |
|---|---|---|
| `auctionId` | guid | The auction being modified. |
| `title` | string? | New title, or null if unchanged. |
| `description` | string? | New description, or null if unchanged. |
| `minimumPrice` | decimal? | New minimum price, or null if unchanged. |
| `isPublished` | bool? | Publish/unpublish toggle, or null if unchanged. |

All optional fields are nullable. Only the fields present (non-null) in the event represent changes. This keeps events minimal and allows consumers to distinguish intentional changes from unchanged values. Closure time changes use the dedicated `AuctionCloseExtended` event described below.

### Invariants

- The target auction must not already be closed — with one exception: the publish/unpublish toggle (`isPublished`) is still accepted on a closed auction; content edits are rejected.
- If `Title` is provided, it must be non-empty.
- If `MinimumPrice` is provided, it must be greater than or equal to 0.
- Only users with the Admin role may update auctions.

### User Story

As an admin, I want to edit the title, description, or minimum price of an open auction so that I can correct mistakes or adjust terms before bidding ends.

### Flow

1. Admin opens the edit form for an existing auction.
2. The backend resolves which fields have actually changed.
3. An `AuctionUpdated` event is persisted with only the changed fields set.
4. The frontend reflects the updated state on the auction detail page.

---

## Extending Auction Closure Time

### Event

`AuctionCloseExtended`

| Field | Type | Description |
|---|---|---|
| `auctionId` | guid | The auction whose closure is being extended. |
| `newClosureTime` | datetime | The new, later closure time. |

### Invariants

- The target auction must not already be closed.
- `newClosureTime` must be in the future.
- `newClosureTime` must be later than the current closure time. The closure date can only be extended, never moved earlier.
- Only users with the Admin role may extend an auction's closure time.

### User Story

As an admin, I want to extend an auction's closing time so that bidders have more time to place bids. The closing date must always move forward; it cannot be shortened.

### Flow

1. Admin edits the auction-end date in the auction edit form.
2. The frontend calls `POST /api/auctions/{id}/extend-close` with the new closure time.
3. The backend validates that the new time is later than the current one.
4. An `AuctionCloseExtended` event is persisted.
5. The frontend reflects the extended closure time on the auction detail page.

---

## Image Management

### Adding Images

#### Event

`AuctionImagesAdded`

| Field | Type | Description |
|---|---|---|
| `auctionId` | guid | The auction receiving images. |
| `images` | list | List of added images, each `{ id, filePath, hash }`. |

Each image record:

| Field | Type | Description |
|---|---|---|
| `id` | guid | Unique identifier for the image. |
| `filePath` | string | Path to the stored image file on disk. |
| `hash` | string | Content hash for deduplication and integrity checks. |

#### Invariants

- The target auction must not be closed.
- Only users with the Admin role may add images.

#### User Story

As an admin, I want to upload one or more images to an auction so that bidders can see what is being auctioned.

#### Flow

1. Admin submits images via the auction edit form.
2. Images are stored on disk and their metadata is recorded.
3. An `AuctionImagesAdded` event is persisted with the list of image records.
4. The frontend updates the auction's image gallery.

### Removing Images

#### Event

`AuctionImagesRemoved`

| Field | Type | Description |
|---|---|---|
| `auctionId` | guid | The auction losing images. |
| `imageIds` | array of guids | Identifiers of the images to remove. |

#### Invariants

- The target auction must not be closed.
- Only users with the Admin role may remove images.
- The referenced image IDs must exist on the target auction.

#### User Story

As an admin, I want to remove images from an auction so that incorrect or outdated photos are no longer shown to bidders.

#### Flow

1. Admin selects images to remove from the auction.
2. An `AuctionImagesRemoved` event is persisted with the list of image IDs.
3. The frontend removes the corresponding images from the gallery.

---

## Auction Closure

### Event

`AuctionClosed`

| Field | Type | Description |
|---|---|---|
| `auctionId` | guid | The auction being closed. |
| `reason` | enum | `Manual` — admin closed the auction early. `Expired` — the closure time was reached. |

### Invariants

- The target auction must not already be closed.
- Only users with the Admin role may manually close an auction. Expired closure is triggered by the system.

### User Story

As an admin, I want to close an auction before its scheduled end time so that bidding stops immediately. As the system, I want to automatically close auctions when their closure time expires.

### Flow

#### Manual Closure

1. Admin triggers closure on an open auction.
2. An `AuctionClosed` event is persisted with `Reason = Manual`.
3. The frontend marks the auction as closed and disables further bidding.

#### Automatic Closure

1. When an `AuctionCreated` or `AuctionCloseExtended` event is committed, the expiry worker re-arms the auction's deadline in the in-process `DeadlineScheduler`. A close (manual or expired) or a cancel removes it.
2. When a deadline matures, the expiry worker (`backend-rs/webshell/src/expiry.rs`) evaluates `CloseAuction` with reason `Expired`; only when that append actually commits is the auction closed with `Reason = Expired`, and the committed `AuctionClosed` is emitted on the app bus for live subscribers.
3. The auction is marked as closed in all subsequent queries.

Implementation notes:

- The scheduler is **not** the source of truth. It is an in-memory, loss-tolerant wakeup index: a matured deadline only tells the worker to *check* the log, and the close itself is a normal, conflict-guarded store append. A missed signal is recovered on the next process start, when the worker reconciles over the open set produced by `queries::open_auctions` and re-arms deadlines for every auction still open.
- Deadlines further than 24h ahead are handled by re-arming the clock in capped hops (the scheduler's `WAKE_CAP`), so multi-month auctions cost nothing to keep running.
- Perceived races (a manual close or cancellation landing before the expiry append, an auction already closed) surface as benign rejections and are logged, not retried; a store fault re-arms the deadline 10 s later so the auction is never stranded open. The worker is at-most-once: if the close cannot converge after exhausting the evaluate loop's commit attempts, the error is logged and the auction is left open until the next deadline (or the next restart's reconcile).

---

## State Reconstruction

Current auction state is derived by replaying events in `sequence_id` order:

```
State = fold over [AuctionCreated, AuctionUpdated..., AuctionCloseExtended..., AuctionImagesAdded..., AuctionImagesRemoved..., AuctionClosed, AuctionCancelled]
```

- After `AuctionCreated`: auction exists with initial field values.
- After each `AuctionUpdated`: only the non-null fields are merged into the current state.
- After each `AuctionCloseExtended`: the closure time is replaced with the (later) new closure time.
- After `AuctionImagesAdded`: new images are appended to the image list.
- After `AuctionImagesRemoved`: referenced images are removed from the image list.
- After `AuctionClosed`: the auction is marked as closed and immutably frozen — no further content updates, image changes, or bids are allowed (only the published flag can still change).
- After `AuctionCancelled`: the auction is marked as closed **and** cancelled and immutably frozen — no further updates, image changes, bids, or closure are allowed.

An auction that has received an `AuctionClosed` or `AuctionCancelled` event is considered terminal. All mutation operations must check for this state and reject changes with an appropriate error — except the publish/unpublish toggle.

---

## Auction Cancellation

### Event

`AuctionCancelled`

| Field | Type | Description |
|---|---|---|
| `auctionId` | guid | The auction being cancelled. |

### Invariants

- The target auction must not already be closed.
- Only users with the Admin role may cancel an auction.
- Cancellation does not compute a winner or a winning price; the auction is simply closed with no winner.

### User Story

As an admin, I want to cancel an open auction so that the sale is abandoned entirely and bidding stops immediately, without declaring a winner.

### Flow

1. Admin triggers cancellation on an open auction.
2. An `AuctionCancelled` event is persisted.
3. The auction is marked as closed **and** cancelled (`is_closed = true`, `is_cancelled = true` in the `AuctionState` fold) in all subsequent queries. No winner fields are set.

### State Reconstruction

An auction that has received an `AuctionCancelled` event is terminal. Unlike `AuctionClosed`, cancellation never fills in `winnerUserId` or `winningPrice`.
