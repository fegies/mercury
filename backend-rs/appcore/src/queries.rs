use rust_decimal::Decimal;
use time::OffsetDateTime;
use uuid::Uuid;

use wellspring::{Aggregate, EventSelector, EventStore};

use crate::config::AuctionConfig;
use crate::evaluators::bid_pricing;
use crate::selectors::{
    AuctionLifecycleSelector, AuctionSelector, ListingSelector, OidIdentitySelector, UserSelector,
};
use crate::state::{
    AuctionState, CatalogState, DistinctBidders, ListingState, OutbidReconstruction, UserState,
};

#[derive(Debug, Clone, PartialEq)]
pub struct AuctionSummary {
    pub id: Uuid,
    pub title: String,
    pub description: String,
    pub minimum_price: Decimal,
    pub closure_time: OffsetDateTime,
    pub is_closed: bool,
    pub is_cancelled: bool,
    pub is_published: bool,
    pub image_urls: Vec<String>,
    pub current_bid: Option<Decimal>,
    pub my_highest: Option<Decimal>,
    pub is_highest_bidder: bool,
}

impl AuctionSummary {
    /// The client-visible projection of an auction state; `config` supplies
    /// the increment the pricing needs and takes the place of the field an
    /// old service wrapper carried.
    pub fn of(state: &AuctionState, config: AuctionConfig, viewer_id: Option<Uuid>) -> Self {
        let (highest_bidder_id, current_price) = bid_pricing(state, config.min_bid_increment);

        let my_highest = viewer_id.and_then(|viewer| state.max_of_bidder(viewer));
        let is_highest_bidder = highest_bidder_id == viewer_id;

        AuctionSummary {
            id: state.auction_id,
            title: state.title.clone(),
            description: state.description.clone(),
            minimum_price: state.minimum_price,
            closure_time: state.closure_time,
            is_closed: state.is_closed,
            is_cancelled: state.is_cancelled,
            is_published: state.is_published,
            image_urls: state
                .images
                .iter()
                .map(|image| format!("/api/auctions/{}/images/{}", state.auction_id, image.id))
                .collect(),
            current_bid: state.highest_bidder_id.map(|_| current_price),
            my_highest,
            is_highest_bidder,
        }
    }
}

/// Seeds the aggregate and replays the one event context `selector` reads;
/// the shared read pattern behind every query below.
async fn project<S: EventStore, Agg: Aggregate>(
    store: &mut S,
    selector: &dyn EventSelector,
) -> Result<Agg, S::Err> {
    let mut state = Agg::seed();
    let selectors: [&dyn EventSelector; 1] = [selector];
    let _lease = store.query_context(&selectors, &mut state).await?;
    Ok(state)
}

pub async fn auction_state<S: EventStore>(
    store: &mut S,
    auction_id: Uuid,
) -> Result<AuctionState, S::Err> {
    let selector = AuctionSelector::for_auction(auction_id);
    let state = project::<S, AuctionState>(store, &selector).await?;
    Ok(state)
}

/// The bid-attribution fold the live bridge runs per `BidPlaced` event, over
/// the auction's scoped event history: the state before the incoming
/// (bidder, maximum) was incorporated and the state after every event so
/// far. None when the incoming bid is not part of the read snapshot. The
/// incident identity rides as fold parameters — the caller constructs the
/// aggregate, `seed()` cannot carry them — through the same
/// `query_context` read shape `project` uses.
pub async fn outbid_reconstruction<S: EventStore>(
    store: &mut S,
    auction_id: Uuid,
    incident: (Uuid, Decimal),
) -> Result<Option<OutbidReconstruction>, S::Err> {
    let mut state = OutbidReconstruction::for_incident(incident.0, incident.1);
    let selector = AuctionSelector::for_auction(auction_id);
    let selectors: [&dyn EventSelector; 1] = [&selector];
    let _lease = store.query_context(&selectors, &mut state).await?;
    let matched = state.matched;
    Ok(matched.then_some(state))
}

/// Every user that ever bid on the auction, in first-bid order.
pub async fn distinct_bidders<S: EventStore>(
    store: &mut S,
    auction_id: Uuid,
) -> Result<Vec<Uuid>, S::Err> {
    let selector = AuctionSelector::for_auction(auction_id);
    let state = project::<S, DistinctBidders>(store, &selector).await?;
    Ok(state.bidders().to_vec())
}

/// The auction ids the listing still shows: every created auction whose id
/// is not among the closures recorded before `closed_before` — all open
/// auctions plus those closed within the "recently closed" window. Order
/// follows first occurrence in event order.
pub async fn listing_auction_ids<S: EventStore>(
    store: &mut S,
    closed_before: OffsetDateTime,
) -> Result<Vec<Uuid>, S::Err> {
    let selector = ListingSelector::new(closed_before);
    let state = project::<S, ListingState>(store, &selector).await?;
    Ok(state.ids().to_vec())
}

/// An auction still open per the closure-event fold, what the expiry worker
/// re-arms after a restart. The map order of the fold is arbitrary; the
/// deadlines are re-armed independently.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAuction {
    pub auction_id: Uuid,
    pub closure_time: OffsetDateTime,
}

/// The auctions to auto-close: the store reads the create/extend events of
/// auctions with no recorded close/cancel; the fold keeps the latest
/// deadline per id.
pub async fn open_auctions<S: EventStore>(store: &mut S) -> Result<Vec<OpenAuction>, S::Err> {
    let selector = AuctionLifecycleSelector::new();
    let state = project::<S, CatalogState>(store, &selector).await?;
    Ok(state
        .open()
        .map(|(auction_id, closure_time)| OpenAuction {
            auction_id: *auction_id,
            closure_time: *closure_time,
        })
        .collect())
}

pub async fn auction_summary<S: EventStore>(
    store: &mut S,
    config: AuctionConfig,
    auction_id: Uuid,
    viewer_id: Option<Uuid>,
) -> Result<Option<AuctionSummary>, S::Err> {
    let state = auction_state(store, auction_id).await?;
    if state.auction_id == Uuid::nil() {
        return Ok(None);
    }
    Ok(Some(AuctionSummary::of(&state, config, viewer_id)))
}

pub async fn user_state<S: EventStore>(
    store: &mut S,
    user_id: Uuid,
) -> Result<Option<UserState>, S::Err> {
    let selector = UserSelector::for_user(user_id);
    let state = project::<S, UserState>(store, &selector).await?;
    Ok((state.user_id != Uuid::nil()).then_some(state))
}

pub async fn user_id_by_oid_identity<S: EventStore>(
    store: &mut S,
    issuer: &str,
    subject: &str,
) -> Result<Option<Uuid>, S::Err> {
    let selector = OidIdentitySelector::new(issuer, subject);
    let state = project::<S, UserState>(store, &selector).await?;
    Ok((state.user_id != Uuid::nil()).then_some(state.user_id))
}
