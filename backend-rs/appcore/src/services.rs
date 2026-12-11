use rust_decimal::Decimal;
use time::OffsetDateTime;
use uuid::Uuid;

use wellspring::{Aggregate, EventSelector, EventStore};

use crate::config::AuctionConfig;
use crate::evaluators::bid_pricing;
use crate::selectors::{AuctionSelector, ListingSelector, OidIdentitySelector, UserSelector};
use crate::state::{AuctionState, ListingState, UserState};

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

pub struct AuctionService<'a, S: EventStore> {
    store: &'a mut S,
    config: AuctionConfig,
}

impl<'a, S: EventStore> AuctionService<'a, S> {
    pub fn new(store: &'a mut S, config: AuctionConfig) -> Self {
        Self { store, config }
    }

    pub async fn get_auction_state(&mut self, auction_id: Uuid) -> Result<AuctionState, S::Err> {
        let selector = AuctionSelector::for_auction(auction_id);
        let selectors: [&dyn EventSelector; 1] = [&selector];
        let mut state = AuctionState::seed();
        let _lease = self.store.query_context(&selectors, &mut state).await?;
        Ok(state)
    }

    /// The auction ids the listing still shows: every created auction whose id
    /// is not among the closures recorded before `closed_before` — all open
    /// auctions plus those closed within the "recently closed" window. Order
    /// follows first occurrence in event order.
    pub async fn listing_auction_ids(
        &mut self,
        closed_before: OffsetDateTime,
    ) -> Result<Vec<Uuid>, S::Err> {
        let selector = ListingSelector::new(closed_before);
        let selectors: [&dyn EventSelector; 1] = [&selector];
        let mut state = ListingState::seed();
        let _lease = self.store.query_context(&selectors, &mut state).await?;
        Ok(state.ids().to_vec())
    }

    pub async fn get_auction_summary(
        &mut self,
        auction_id: Uuid,
        viewer_id: Option<Uuid>,
    ) -> Result<Option<AuctionSummary>, S::Err> {
        let state = self.get_auction_state(auction_id).await?;
        if state.auction_id == Uuid::nil() {
            return Ok(None);
        }
        Ok(Some(self.map_to_summary(&state, viewer_id)))
    }

    pub fn map_to_summary(&self, state: &AuctionState, viewer_id: Option<Uuid>) -> AuctionSummary {
        let (highest_bidder_id, current_price) = bid_pricing(state, self.config.min_bid_increment);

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

pub struct UserService<'a, S: EventStore> {
    store: &'a mut S,
}

impl<'a, S: EventStore> UserService<'a, S> {
    pub fn new(store: &'a mut S) -> Self {
        Self { store }
    }

    pub async fn get_user_by_id(&mut self, user_id: Uuid) -> Result<Option<UserState>, S::Err> {
        let selector = UserSelector::for_user(user_id);
        let selectors: [&dyn EventSelector; 1] = [&selector];
        let mut state = UserState::seed();
        let _lease = self.store.query_context(&selectors, &mut state).await?;
        Ok((state.user_id != Uuid::nil()).then_some(state))
    }

    pub async fn find_user_id_by_oid_identity(
        &mut self,
        issuer: &str,
        subject: &str,
    ) -> Result<Option<Uuid>, S::Err> {
        let selector = OidIdentitySelector::new(issuer, subject);
        let selectors: [&dyn EventSelector; 1] = [&selector];
        let mut state = UserState::seed();
        let _lease = self.store.query_context(&selectors, &mut state).await?;
        Ok((state.user_id != Uuid::nil()).then_some(state.user_id))
    }
}
