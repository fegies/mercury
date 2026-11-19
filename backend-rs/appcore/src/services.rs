use rust_decimal::Decimal;
use time::OffsetDateTime;
use uuid::Uuid;

use wellspring::EventStore;

use crate::config::AuctionConfig;
use crate::evaluators::bid_pricing;
use crate::selectors::{AuctionSelector, OidIdentitySelector, TypesSelector, UserSelector};
use crate::state::{AuctionIds, AuctionState, UserState};
use crate::AUCTION_CREATED;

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
		let selectors = [AuctionSelector::for_auction(auction_id)];
		let (state, _lease) = self
			.store
			.query_context::<AuctionState, _>(&selectors)
			.await?;
		Ok(state)
	}

	pub async fn get_all_auction_ids(&mut self) -> Result<Vec<Uuid>, S::Err> {
		let selectors = [TypesSelector::new(&[AUCTION_CREATED])];
		let (ids, _lease) = self
			.store
			.query_context::<AuctionIds, _>(&selectors)
			.await?;
		Ok(ids.into_ids())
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

	pub async fn list_auction_summaries(
		&mut self,
		viewer_id: Option<Uuid>,
	) -> Result<Vec<AuctionSummary>, S::Err> {
		let ids = self.get_all_auction_ids().await?;
		let mut summaries = Vec::new();
		for id in ids {
			if let Some(summary) = self.get_auction_summary(id, viewer_id).await? {
				summaries.push(summary);
			}
		}
		Ok(summaries)
	}

	pub fn map_to_summary(&self, state: &AuctionState, viewer_id: Option<Uuid>) -> AuctionSummary {
		let (highest_bidder_id, current_price) =
			bid_pricing(state, self.config.min_bid_increment);

		let my_highest = viewer_id.map(|viewer| state.max_of_bidder(viewer)).flatten();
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
		let selectors = [UserSelector::for_user(user_id)];
		let (state, _lease) = self
			.store
			.query_context::<UserState, _>(&selectors)
			.await?;
		Ok((state.user_id != Uuid::nil()).then_some(state))
	}

	pub async fn find_user_id_by_oid_identity(
		&mut self,
		issuer: &str,
		subject: &str,
	) -> Result<Option<Uuid>, S::Err> {
		let selectors = [OidIdentitySelector::new(issuer, subject)];
		let (state, _lease) = self
			.store
			.query_context::<UserState, _>(&selectors)
			.await?;
		Ok((state.user_id != Uuid::nil()).then_some(state.user_id))
	}
}
