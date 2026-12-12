use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use appcore::config::AuctionConfig;
use appcore::evaluators::bid_pricing;
use appcore::events::{
    AuctionCancelled, AuctionCloseExtended, AuctionClosed, BidPlaced, DecodedEvent,
};
use axum::extract::State;
use axum::http::HeaderValue;
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Response, Sse};
use rust_decimal::Decimal;
use serde::Serialize;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::auth::CurrentUser;
use crate::error::{ProblemDetails, WebshellError};
use crate::state::AppState;
use crate::store::StoreHandle;

// Doc comments are deliberately absent from these three types: utoipa turns
// them into schema descriptions, and the published C# contract carries none.
// What a live event is for: a targeted user notification (a toast), or a
// broadcast ping telling clients that some auction changed (Kind) and what
// changed (Type).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub enum LiveEventKind {
    Notification,
    AuctionUpdated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub enum LiveEventType {
    Outbid,
    Won,
    Cancelled,
    BidPlaced,
    Closed,
    Extended,
}

// A single frame pushed over the live SSE stream: notifications target one
// user, auction updates touch every connected client, whose pages refetch
// the affected auction. Transient by design: nothing is stored.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LiveEvent {
    pub kind: LiveEventKind,
    pub r#type: LiveEventType,
    pub auction_id: Uuid,
    #[schema(required)]
    pub title: Option<String>,
    // Like every other decimal on the wire, a JSON number, not decimal's
    // default string form.
    #[schema(required)]
    #[serde(with = "rust_decimal::serde::float_option")]
    pub price: Option<Decimal>,
}

impl LiveEvent {
    pub fn notification(
        r#type: LiveEventType,
        auction_id: Uuid,
        title: impl Into<String>,
        price: Option<Decimal>,
    ) -> Self {
        Self {
            kind: LiveEventKind::Notification,
            r#type,
            auction_id,
            title: Some(title.into()),
            price,
        }
    }

    pub fn auction_updated(auction_id: Uuid, r#type: LiveEventType) -> Self {
        Self {
            kind: LiveEventKind::AuctionUpdated,
            r#type,
            auction_id,
            title: None,
            price: None,
        }
    }
}

/// Ceiling on simultaneous connections per user. Tabs are legitimate;
/// thousands of open streams per identity are not — the SSE endpoint
/// surfaces the refusal as HTTP 429.
pub const MAX_CONNECTIONS_PER_USER: usize = 20;

/// The per-connection bound. A bounded transient: a stalled client absorbs
/// backpressure by lagging its ring (surfaced on read), never by the hub
/// queueing unboundedly or blocking a push while the registry lock is held.
pub const HUB_CHANNEL_CAPACITY: usize = 64;

/// Registry of open live-stream connections. Pure fan-out primitive with no
/// bus or domain knowledge: the bridge resolves domain events into messages
/// and pushes them here; the SSE endpoint registers and unregisters
/// connections. Supports several concurrent connections per user (multiple
/// tabs), bounded by [`MAX_CONNECTIONS_PER_USER`].
#[derive(Clone)]
pub struct LiveEventHub(Arc<Registry>);

impl Default for LiveEventHub {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Default)]
struct Registry {
    by_user: Mutex<HashMap<Uuid, HashMap<u64, broadcast::Sender<LiveEvent>>>>,
    next_connection_id: AtomicU64,
    open_connections: AtomicUsize,
}

impl LiveEventHub {
    pub fn new() -> Self {
        Self(Arc::new(Registry::default()))
    }

    /// True while at least one connection is open.
    pub fn has_connections(&self) -> bool {
        self.0.open_connections.load(Ordering::Relaxed) > 0
    }

    /// Opens a connection for the user unless they already hold
    /// [`MAX_CONNECTIONS_PER_USER`] open connections. Dropping the returned
    /// connection when its request ends is the disconnect; that is once by
    /// move semantics (the C# dispose contract, idempotent by construction).
    pub fn connect(&self, user_id: Uuid) -> Option<LiveConnection> {
        // Connect and disconnect mutate under the lock, and the empty-entry
        // cleanup of a disconnect can therefore never race a concurrent
        // connect into orphaning a fresh connection.
        let mut registry = self.0.by_user.lock().expect("hub registry mutex poisoned");
        let connections = registry.entry(user_id).or_default();

        if connections.len() >= MAX_CONNECTIONS_PER_USER {
            return None;
        }

        let id = self.0.next_connection_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = broadcast::channel(HUB_CHANNEL_CAPACITY);
        connections.insert(id, sender);
        self.0.open_connections.fetch_add(1, Ordering::Relaxed);

        Some(LiveConnection {
            hub: self.0.clone(),
            key: (user_id, id),
            receiver,
        })
    }

    /// Pushes a message to every open connection of the user; unknown users
    /// are silent no-ops.
    pub fn push_to_user(&self, user_id: Uuid, event: LiveEvent) {
        let registry = self.0.by_user.lock().expect("hub registry mutex poisoned");
        let Some(connections) = registry.get(&user_id) else {
            return;
        };
        for sender in connections.values() {
            self.try_write(sender, &event);
        }
    }

    /// Pushes a message to every open connection of every user.
    pub fn broadcast(&self, event: LiveEvent) {
        let registry = self.0.by_user.lock().expect("hub registry mutex poisoned");
        for connections in registry.values() {
            for sender in connections.values() {
                self.try_write(sender, &event);
            }
        }
    }

    // Pushes only perform non-blocking writes (broadcast's send never
    // waits), so a stalled client can never hold the lock; the only failure
    // is "no live receiver", which is the push being dropped — the same
    // contract as the bus's notify.
    fn try_write(&self, sender: &broadcast::Sender<LiveEvent>, event: &LiveEvent) {
        let _ = sender.send(event.clone());
    }
}

/// One open live-stream connection. Holds the read side the SSE loop drains;
/// AXUM drops the stream's state — and with it this guard — when the client
/// disconnects or the response is discarded, which unregisters the connection
/// under the hub lock and prunes the user's empty entry (the C# dispose at
/// the end of the request).
pub struct LiveConnection {
    hub: Arc<Registry>,
    key: (Uuid, u64),
    receiver: broadcast::Receiver<LiveEvent>,
}

impl LiveConnection {
    async fn recv(&mut self) -> Result<LiveEvent, RecvError> {
        self.receiver.recv().await
    }
}

impl Drop for LiveConnection {
    fn drop(&mut self) {
        let mut registry = self
            .hub
            .by_user
            .lock()
            .expect("hub registry mutex poisoned");
        let Some(connections) = registry.get_mut(&self.key.0) else {
            return;
        };
        if connections.remove(&self.key.1).is_none() {
            return;
        }
        if connections.is_empty() {
            registry.remove(&self.key.0);
        }
        self.hub.open_connections.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Spawns the live bridge. Subscribing happens here, before the loop task
/// runs, so no committed event can slip between the subscription and the
/// reads the per-event handlers perform; there is no startup reconcile —
/// the bridge holds no derived state to re-derive (the C# subscriptions are
/// registered before `ExecuteAsync` parks, the same slot).
pub fn spawn(state: &AppState) {
    let bus_rx = state.bus.subscribe();
    let worker = run(
        state.store.clone(),
        state.hub.clone(),
        state.auction_config,
        bus_rx,
    );
    tokio::spawn(worker);
}

/// Broadcasts an auction-updated ping on every relevant event and pushes the
/// targeted notifications — outbid, won, cancelled — to the affected users'
/// open connections. Reads nothing while no client is connected; the
/// per-event facts it needs (previous leader, bidders, title) are
/// reconstructed from the event store on demand, so there is no in-memory
/// mirror to maintain and nothing to reconcile at startup.
async fn run(
    store: StoreHandle,
    hub: LiveEventHub,
    config: AuctionConfig,
    mut bus_rx: broadcast::Receiver<Arc<DecodedEvent>>,
) {
    // A plain match loop, not the expiry worker's select!: the bridge has no
    // timer arm and no state, so there is nothing to race the receive with.
    loop {
        match bus_rx.recv().await {
            Ok(event) => handle_event(&store, &hub, config, &event).await,
            Err(RecvError::Lagged(missed)) => {
                // Unlike the expiry worker's lag there is nothing to
                // reconcile: every fact the bridge pushes is re-read from the
                // store per event, so a skipped dispatch only skips ping(s).
                tracing::warn!("the live bridge lagged the bus by {missed}");
            }
            // Every sender dropped: shutting down.
            Err(RecvError::Closed) => return,
        }
    }
}

async fn handle_event(
    store: &StoreHandle,
    hub: &LiveEventHub,
    config: AuctionConfig,
    event: &Arc<DecodedEvent>,
) {
    match &**event {
        DecodedEvent::BidPlaced(bid) => bid_placed(store, hub, config, bid).await,
        DecodedEvent::AuctionClosed(closed) => auction_closed(store, hub, closed).await,
        DecodedEvent::AuctionCancelled(cancelled) => auction_cancelled(store, hub, cancelled).await,
        DecodedEvent::AuctionCloseExtended(extended) => auction_close_extended(hub, extended).await,
        // AuctionCreated and the image/user payloads carry no live traffic.
        _ => {}
    }
}

async fn bid_placed(
    store: &StoreHandle,
    hub: &LiveEventHub,
    config: AuctionConfig,
    bid: &BidPlaced,
) {
    if !hub.has_connections() {
        return;
    }

    // Every connected client receives the broadcast ping, not just the bidder.
    hub.broadcast(LiveEvent::auction_updated(
        bid.auction_id,
        LiveEventType::BidPlaced,
    ));

    match store
        .outbid_reconstruction(bid.auction_id, (bid.bidder_id, bid.maximum_amount))
        .await
    {
        Ok(Some(reconstruction)) => {
            if let Some(outbid_user) = reconstruction.outbid_user(bid.bidder_id) {
                let (_, price) = bid_pricing(reconstruction.current(), config.min_bid_increment);
                hub.push_to_user(
                    outbid_user,
                    LiveEvent::notification(
                        LiveEventType::Outbid,
                        bid.auction_id,
                        reconstruction.current().title.clone(),
                        Some(price),
                    ),
                );
            }
        }
        // The read snapshot may not contain the bid yet; nobody is notified.
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(auction_id = %bid.auction_id, "reading the outbid reconstruction failed: {error:?}");
        }
    }
}

async fn auction_closed(store: &StoreHandle, hub: &LiveEventHub, closed: &AuctionClosed) {
    if !hub.has_connections() {
        return;
    }

    hub.broadcast(LiveEvent::auction_updated(
        closed.auction_id,
        LiveEventType::Closed,
    ));

    let Some(winner_user_id) = closed.winner_user_id else {
        return;
    };

    match store.auction_state(closed.auction_id).await {
        Ok(state) => hub.push_to_user(
            winner_user_id,
            LiveEvent::notification(
                LiveEventType::Won,
                closed.auction_id,
                state.title.clone(),
                closed.winning_price,
            ),
        ),
        Err(error) => {
            tracing::warn!(auction_id = %closed.auction_id, "reading the winner notification facts failed: {error:?}");
        }
    }
}

async fn auction_cancelled(store: &StoreHandle, hub: &LiveEventHub, cancelled: &AuctionCancelled) {
    if !hub.has_connections() {
        return;
    }

    hub.broadcast(LiveEvent::auction_updated(
        cancelled.auction_id,
        LiveEventType::Cancelled,
    ));

    let (state, bidders) = match (
        store.auction_state(cancelled.auction_id).await,
        store.distinct_bidders(cancelled.auction_id).await,
    ) {
        (Ok(state), Ok(bidders)) => (state, bidders),
        (Err(error), _) | (_, Err(error)) => {
            tracing::warn!(auction_id = %cancelled.auction_id, "reading the cancellation notification facts failed: {error:?}");
            return;
        }
    };
    for bidder in bidders {
        hub.push_to_user(
            bidder,
            LiveEvent::notification(
                LiveEventType::Cancelled,
                cancelled.auction_id,
                state.title.clone(),
                None,
            ),
        );
    }
}

async fn auction_close_extended(hub: &LiveEventHub, extended: &AuctionCloseExtended) {
    if !hub.has_connections() {
        return;
    }

    hub.broadcast(LiveEvent::auction_updated(
        extended.auction_id,
        LiveEventType::Extended,
    ));
}

// Same 25s cadence .NET's unconditional PeriodicTimer used; axum's keep-alive
// only writes the comment while the stream would otherwise sit idle, which
// serves the same proxy-idle-timeout purpose.
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(25);

/// Streams live events to the signed-in user as server-sent events: targeted notifications (outbid, won, cancelled) and broadcast pings telling clients that an auction changed and should be refetched. Transient by design — only events committed while the stream is open are delivered; clients reconnect automatically.
#[utoipa::path(
    get,
    path = "/api/events/stream",
    tag = "Live",
    responses(
        (status = 200, description = "OK", content_type = "text/event-stream", body = LiveEvent),
        (status = 429, description = "Too Many Requests", body = ProblemDetails),
    )
)]
pub async fn events_stream(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Response, WebshellError> {
    let Some(connection) = state.hub.connect(current.0) else {
        return Err(WebshellError::TooManyRequests(Some(
            "Too many live connections for this user; close unused tabs and reconnect.".into(),
        )));
    };

    // The guard lives inside the stream's state, so axum discarding the
    // response body — client disconnect, proxy timeout, shutdown — runs the
    // disconnect cleanup (the C# dispose in `finally`). The shutdown arm is
    // the linked `ApplicationStopping` token: without it, the body would
    // never complete and axum's graceful shutdown would wait on it forever.
    let stream = futures_util::stream::unfold(
        (connection, state.shutdown.clone()),
        |(mut connection, mut shutdown)| async move {
            loop {
                tokio::select! {
                    received = connection.recv() => match received {
                        Ok(live) => {
                            return Some((Event::default().json_data(&live), (connection, shutdown)));
                        }
                        Err(RecvError::Lagged(missed)) => {
                            // Bounded drop-oldest backpressure: skip the dropped
                            // frames and keep draining the retained ones.
                            tracing::warn!(missed, "a live stream lagged its hub channel");
                        }
                        Err(RecvError::Closed) => return None,
                    },
                    _ = shutdown.changed() => return None,
                }
            }
        },
    );

    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE_INTERVAL))
        .into_response();
    // Deactivates nginx response buffering for this stream in production
    // (axum already sets content-type and cache-control on the SSE body).
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::broadcast::error::TryRecvError;

    fn ping(auction_id: Uuid) -> LiveEvent {
        LiveEvent::auction_updated(auction_id, LiveEventType::BidPlaced)
    }

    fn try_next(connection: &mut LiveConnection) -> LiveEvent {
        connection
            .receiver
            .try_recv()
            .expect("a frame should be queued")
    }

    #[test]
    fn new_hub_has_no_connections() {
        assert!(!LiveEventHub::new().has_connections());
    }

    #[test]
    fn connection_cap_rejects_once_full_and_allows_again_after_a_guard_drops() {
        let hub = LiveEventHub::new();
        let user_id = Uuid::new_v4();

        let mut connections = Vec::new();
        while let Some(connection) = hub.connect(user_id) {
            connections.push(connection);
        }
        assert_eq!(
            connections.len(),
            MAX_CONNECTIONS_PER_USER,
            "the loop above ended on a refusal: the per-user cap was reached"
        );

        // Dropping one connection frees exactly one slot.
        drop(connections.pop().unwrap());
        let reconnected = hub.connect(user_id);
        assert!(reconnected.is_some());

        drop(reconnected);
        for connection in connections {
            drop(connection);
        }
        assert!(!hub.has_connections());
    }

    #[tokio::test]
    async fn connect_gives_a_queue_that_receives_pushes() {
        let hub = LiveEventHub::new();
        let user_id = Uuid::new_v4();
        let mut connection = hub.connect(user_id).expect("a fresh user connects");

        assert!(hub.has_connections());

        hub.push_to_user(user_id, ping(Uuid::new_v4()));

        let received = connection.recv().await.expect("the push should arrive");
        assert_eq!(received.kind, LiveEventKind::AuctionUpdated);
        assert_eq!(received.title, None);
        assert_eq!(received.price, None);
    }

    #[test]
    fn push_to_user_isolates_users() {
        let hub = LiveEventHub::new();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let mut alice_connection = hub.connect(alice).unwrap();
        let mut bob_connection = hub.connect(bob).unwrap();

        hub.push_to_user(bob, ping(Uuid::new_v4()));

        assert!(matches!(
            alice_connection.receiver.try_recv(),
            Err(TryRecvError::Empty)
        ));
        assert!(bob_connection.receiver.try_recv().is_ok());
    }

    #[tokio::test]
    async fn broadcast_reaches_every_connection_of_every_user() {
        let hub = LiveEventHub::new();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let mut first_alice = hub.connect(alice).unwrap();
        let mut second_alice = hub.connect(alice).unwrap();
        let mut bob_connection = hub.connect(bob).unwrap();

        let message = ping(Uuid::new_v4());
        hub.broadcast(message.clone());

        assert_eq!(try_next(&mut first_alice), message);
        assert_eq!(try_next(&mut second_alice), message);
        assert_eq!(try_next(&mut bob_connection), message);
    }

    #[tokio::test]
    async fn dropping_the_guard_stops_delivery_and_prunes_the_registry() {
        let hub = LiveEventHub::new();
        let user_id = Uuid::new_v4();
        drop(hub.connect(user_id).unwrap());

        assert!(
            !hub.has_connections(),
            "the drop unregistered the connection"
        );

        // Delivery after the drop is dropped silently: the registry entry —
        // the channel's only sender — went with the guard (the .NET reader
        // draining buffered items has no Rust counterpart because the
        // receiver dies with the guard it lives in).
        hub.push_to_user(user_id, ping(Uuid::new_v4()));
    }

    #[test]
    fn connections_are_independent_and_prune_only_their_own_entry() {
        let hub = LiveEventHub::new();
        let user_id = Uuid::new_v4();
        let first = hub.connect(user_id).unwrap();
        let second = hub.connect(user_id).unwrap();

        drop(first);
        assert!(hub.has_connections(), "the sibling stays connected");

        drop(second);
        assert!(!hub.has_connections());
    }

    #[test]
    fn pushes_to_unknown_users_are_dropped_silently() {
        let hub = LiveEventHub::new();
        hub.push_to_user(Uuid::new_v4(), ping(Uuid::new_v4()));
        hub.broadcast(ping(Uuid::new_v4()));
        assert!(!hub.has_connections());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_connect_and_disconnect_leaves_the_registry_consistent() {
        let hub = LiveEventHub::new();
        let user_id = Uuid::new_v4();

        let mut handles = Vec::new();
        for _ in 0..8 {
            let hub = hub.clone();
            handles.push(tokio::spawn(async move {
                for _ in 0..500 {
                    // Sibling tasks contend for the same user's slots; a
                    // capped connect yields until one frees up.
                    match hub.connect(user_id) {
                        Some(connection) => {
                            tokio::task::yield_now().await;
                            drop(connection);
                        }
                        None => tokio::task::yield_now().await,
                    }
                }
            }));
        }
        for handle in handles {
            handle.await.expect("storm tasks should not panic");
        }

        // Every storm connection was dropped, so the open-connection counter
        // must be back to zero — an orphaned connection (one that raced a
        // disconnect's empty-entry cleanup) would leak its count here.
        assert!(!hub.has_connections());

        // A fresh connection after the storm must be registered and reachable.
        let mut connection = hub.connect(user_id).unwrap();
        let ping = ping(Uuid::new_v4());
        hub.push_to_user(user_id, ping.clone());
        assert_eq!(try_next(&mut connection), ping);
    }

    #[tokio::test]
    async fn an_over_capacity_receiver_frames_the_misses_instead_of_queueing_unboundedly() {
        let hub = LiveEventHub::new();
        let user_id = Uuid::new_v4();
        let mut connection = hub.connect(user_id).unwrap();
        let ids: Vec<Uuid> = (0..HUB_CHANNEL_CAPACITY + 1)
            .map(|_| Uuid::new_v4())
            .collect();

        for id in &ids {
            hub.push_to_user(user_id, ping(*id));
        }

        // The stale receiver surfaces the drop count, then continues from the
        // oldest retained frame — the transient is bounded and detected, so
        // the client-side reconnect it implies is the caller's concern.
        assert!(matches!(connection.recv().await, Err(RecvError::Lagged(1))));
        assert_eq!(connection.recv().await.unwrap().auction_id, ids[1]);
    }

    #[test]
    fn the_dto_serializes_camel_case_with_explicit_nulls() {
        let event = LiveEvent::notification(
            LiveEventType::Outbid,
            Uuid::nil(),
            "Widget",
            Some(Decimal::new(10_050, 2)),
        );
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "kind": "Notification",
                "type": "Outbid",
                "auctionId": Uuid::nil().to_string(),
                "title": "Widget",
                "price": 100.5,
            })
        );

        let ping = ping(Uuid::nil());
        let json = serde_json::to_value(&ping).unwrap();
        assert_eq!(json["title"], serde_json::Value::Null);
        assert_eq!(json["price"], serde_json::Value::Null);
        assert_eq!(json["type"], "BidPlaced");
    }

    // The capped-connect and shutdown-watch behaviors are pinned in lib.rs's
    // test module, where the router scaffolding lives.
}
