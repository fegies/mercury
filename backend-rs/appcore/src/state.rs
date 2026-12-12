use std::collections::HashMap;

use rust_decimal::Decimal;
use time::OffsetDateTime;
use uuid::Uuid;

use wellspring::Aggregate;

use crate::events::{self, DecodedEvent};

pub const NIL_AUCTION_ID: Uuid = Uuid::nil();

#[derive(Debug, Clone, PartialEq)]
pub struct AuctionImage {
    pub id: Uuid,
    pub file_path: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuctionState {
    pub auction_id: Uuid,
    pub title: String,
    pub description: String,
    pub minimum_price: Decimal,
    pub closure_time: OffsetDateTime,
    pub is_closed: bool,
    pub is_cancelled: bool,
    pub is_published: bool,
    pub images: Vec<AuctionImage>,
    pub highest_bidder_id: Option<Uuid>,
    pub highest_max: Decimal,
    pub second_bidder_id: Option<Uuid>,
    pub second_max: Decimal,
    pub winner_user_id: Option<Uuid>,
    pub winning_price: Option<Decimal>,
    bids: HashMap<Uuid, Decimal>,
}

impl AuctionState {
    pub fn empty() -> Self {
        Self {
            auction_id: Uuid::nil(),
            title: String::new(),
            description: String::new(),
            minimum_price: Decimal::ZERO,
            closure_time: events::default_closure_time(),
            is_closed: false,
            is_cancelled: false,
            is_published: true,
            images: Vec::new(),
            highest_bidder_id: None,
            highest_max: Decimal::ZERO,
            second_bidder_id: None,
            second_max: Decimal::ZERO,
            winner_user_id: None,
            winning_price: None,
            bids: HashMap::new(),
        }
    }

    pub fn max_of_bidder(&self, bidder_id: Uuid) -> Option<Decimal> {
        self.bids.get(&bidder_id).copied()
    }

    fn incorporate_created(&mut self, created: &events::AuctionCreated) {
        self.auction_id = created.auction_id;
        self.title = created.title.clone();
        self.description = created.description.clone();
        self.minimum_price = created.minimum_price;
        self.closure_time = created.closure_time;
        self.is_published = created.is_published.unwrap_or(self.is_published);
    }

    fn incorporate_updated(&mut self, updated: &events::AuctionUpdated) {
        if let Some(title) = &updated.title {
            self.title = title.clone();
        }
        if let Some(description) = &updated.description {
            self.description = description.clone();
        }
        if let Some(minimum_price) = updated.minimum_price {
            self.minimum_price = minimum_price;
        }
        if let Some(is_published) = updated.is_published {
            self.is_published = is_published;
        }
    }

    pub fn incorporate_bid(&mut self, bidder_id: Uuid, amount: Decimal) {
        self.bids
            .entry(bidder_id)
            .and_modify(|current| {
                if amount > *current {
                    *current = amount;
                }
            })
            .or_insert(amount);

        if self.highest_bidder_id == Some(bidder_id) {
            if amount > self.highest_max {
                self.highest_max = amount;
            }
            return;
        }

        // New, previously lower-ranked, or second-highest bidder. A valid raise of the current
        // second-highest always exceeds their own max (it must beat the current price), so the
        // general branches below update them correctly, including an overtake of the leader.
        if amount > self.highest_max {
            self.second_bidder_id = self.highest_bidder_id;
            self.second_max = self.highest_max;
            self.highest_bidder_id = Some(bidder_id);
            self.highest_max = amount;
            return;
        }

        if amount > self.second_max {
            self.second_bidder_id = Some(bidder_id);
            self.second_max = amount;
        }
    }
}

// The shared fold body of every AuctionState replay, including the
// outbid reconstruction below; keeps the two folds from drifting.
fn incorporate(state: &mut AuctionState, event: &DecodedEvent) {
    match event {
        DecodedEvent::AuctionCreated(event) => state.incorporate_created(event),
        DecodedEvent::AuctionUpdated(event) => state.incorporate_updated(event),
        DecodedEvent::AuctionCloseExtended(event) => state.closure_time = event.new_closure_time,
        DecodedEvent::AuctionImagesAdded(event) => {
            state
                .images
                .extend(event.images.iter().map(|image| AuctionImage {
                    id: image.id,
                    file_path: image.file_path.clone(),
                    hash: image.hash.clone(),
                }));
        }
        DecodedEvent::AuctionImagesRemoved(event) => {
            state
                .images
                .retain(|image| !event.image_ids.contains(&image.id));
        }
        DecodedEvent::AuctionClosed(event) => {
            state.is_closed = true;
            state.winner_user_id = event.winner_user_id;
            state.winning_price = event.winning_price;
        }
        DecodedEvent::AuctionCancelled(_) => {
            state.is_closed = true;
            state.is_cancelled = true;
        }
        DecodedEvent::BidPlaced(event) => {
            state.incorporate_bid(event.bidder_id, event.maximum_amount);
        }
        _ => {}
    }
}

impl Aggregate for AuctionState {
    fn seed() -> Self {
        Self::empty()
    }

    fn include_event<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _insertion_time: OffsetDateTime,
        event_type: &str,
        event_payload: D,
    ) -> Result<(), D::Error>
    where
        D::Error: core::error::Error + Send + Sync + 'static,
    {
        let event = events::decode_deserializer(event_type, event_payload)?;
        incorporate(self, &event);
        Ok(())
    }
}

/// State-free bid-attribution fold for the live bridge: snapshots the state
/// right before the incoming bid is incorporated (events appended after it
/// cannot corrupt the snapshot) and the state after every event so far —
/// the read snapshot may contain later events, which must not change who
/// the incoming bid outbid. `matched` only flips on an identity match, so
/// an unmatched fold is structurally prior-free and the query maps it to
/// `None` (.NET's null reconstruction).
#[derive(Debug, Clone, PartialEq)]
pub struct OutbidReconstruction {
    incident: (Uuid, Decimal),
    prior: Option<AuctionState>,
    current: AuctionState,
    // crate-visible so the query folds the .NET null-reconstruction
    // observable (None when unmatched) without widening the public API.
    pub(crate) matched: bool,
}

impl OutbidReconstruction {
    pub fn for_incident(bidder_id: Uuid, maximum_amount: Decimal) -> Self {
        Self {
            incident: (bidder_id, maximum_amount),
            prior: None,
            current: AuctionState::empty(),
            matched: false,
        }
    }

    /// The user that lost the lead to the incoming bid, or None when the bid
    /// did not take the lead away from anyone: first bid, self-raise, or an
    /// equal maximum that keeps the earlier bidder in front. A concurrent
    /// later overtake of someone else does not retroactively change who the
    /// incoming bid outbid.
    pub fn outbid_user(&self, incoming_bidder_id: Uuid) -> Option<Uuid> {
        let prior = self.prior.as_ref()?;
        let prior_leader = prior.highest_bidder_id?;
        (prior_leader != incoming_bidder_id && self.current.highest_bidder_id != Some(prior_leader))
            .then_some(prior_leader)
    }

    /// The state after every event in the snapshot, including later bids;
    /// the bridge derives the displayed price and title from it.
    pub fn current(&self) -> &AuctionState {
        &self.current
    }
}

impl Aggregate for OutbidReconstruction {
    fn seed() -> Self {
        // The placeholder identity never matches a well-formed committed bid
        // (bidder ids are real uuids; maxima must be positive), keeping the
        // seeded aggregate unmatched until `for_incident` parameterizes the
        // fold.
        Self::for_incident(Uuid::nil(), Decimal::ZERO)
    }

    fn include_event<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _insertion_time: OffsetDateTime,
        event_type: &str,
        event_payload: D,
    ) -> Result<(), D::Error>
    where
        D::Error: core::error::Error + Send + Sync + 'static,
    {
        let event = events::decode_deserializer(event_type, event_payload)?;
        if let DecodedEvent::BidPlaced(bid) = &event
            && (bid.bidder_id, bid.maximum_amount) == self.incident
        {
            // Snapshot BEFORE incorporating the matching row: every matching
            // row overwrites the previous snapshot, so the latest match in
            // sequence order defines the snapshot point (an identical rebid
            // snapshots the leader already being in front).
            self.prior = Some(self.current.clone());
            self.matched = true;
        }
        incorporate(&mut self.current, &event);
        Ok(())
    }
}

/// Every user that ever placed a bid on an auction, in first-bid order —
/// the cancel notification's audience. State-free like `ListingState`,
/// with the same seen-set dedup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistinctBidders {
    bidders: Vec<Uuid>,
    seen: std::collections::HashSet<Uuid>,
}

impl DistinctBidders {
    pub fn empty() -> Self {
        Self {
            bidders: Vec::new(),
            seen: std::collections::HashSet::new(),
        }
    }

    pub fn bidders(&self) -> &[Uuid] {
        &self.bidders
    }
}

impl Aggregate for DistinctBidders {
    fn seed() -> Self {
        Self::empty()
    }

    fn include_event<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _insertion_time: OffsetDateTime,
        event_type: &str,
        event_payload: D,
    ) -> Result<(), D::Error>
    where
        D::Error: core::error::Error + Send + Sync + 'static,
    {
        let event = events::decode_deserializer(event_type, event_payload)?;
        if let DecodedEvent::BidPlaced(bid) = event {
            if self.seen.insert(bid.bidder_id) {
                self.bidders.push(bid.bidder_id);
            }
        }
        Ok(())
    }
}

/// Aggregates the auction ids the listing still shows, in first-occurrence
/// event order. Only `AuctionCreated` events arrive (the listing selector
/// filters by creation events that are not in the closed-long-ago set), but
/// malformed or unrelated replay events are ignored defensively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingState {
    ids: Vec<Uuid>,
    seen: std::collections::HashSet<Uuid>,
}

impl ListingState {
    pub fn empty() -> Self {
        Self {
            ids: Vec::new(),
            seen: std::collections::HashSet::new(),
        }
    }

    pub fn ids(&self) -> &[Uuid] {
        &self.ids
    }
}

impl Aggregate for ListingState {
    fn seed() -> Self {
        Self::empty()
    }

    fn include_event<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _insertion_time: OffsetDateTime,
        event_type: &str,
        event_payload: D,
    ) -> Result<(), D::Error>
    where
        D::Error: core::error::Error + Send + Sync + 'static,
    {
        let event = events::decode_deserializer(event_type, event_payload)?;
        if let DecodedEvent::AuctionCreated(event) = event {
            if self.seen.insert(event.auction_id) {
                self.ids.push(event.auction_id);
            }
        }
        Ok(())
    }
}

/// The expiry reconcile's read model: the current deadline per still-open
/// auction. The selector passes only the create/extend events of auctions
/// with no recorded closure, so the fold never sees closed history and the
/// map is bounded by the open set; the later of the two events wins (replay
/// is in sequence order). Malformed or unrelated replay events are ignored
/// defensively like `ListingState`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CatalogState {
    open_auctions: HashMap<Uuid, OffsetDateTime>,
}

impl CatalogState {
    /// The auctions to re-arm: id and deadline, a non-nil id (nil can only
    /// arrive from a malformed replay and cannot be armed).
    pub fn open(&self) -> impl Iterator<Item = (&Uuid, &OffsetDateTime)> {
        self.open_auctions
            .iter()
            .filter(|(auction_id, _)| **auction_id != Uuid::nil())
    }
}

impl Aggregate for CatalogState {
    fn seed() -> Self {
        Self::default()
    }

    fn include_event<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _insertion_time: OffsetDateTime,
        event_type: &str,
        event_payload: D,
    ) -> Result<(), D::Error>
    where
        D::Error: core::error::Error + Send + Sync + 'static,
    {
        match events::decode_deserializer(event_type, event_payload)? {
            DecodedEvent::AuctionCreated(event) => {
                self.open_auctions
                    .insert(event.auction_id, event.closure_time);
            }
            DecodedEvent::AuctionCloseExtended(event) => {
                self.open_auctions
                    .insert(event.auction_id, event.new_closure_time);
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UserState {
    pub user_id: Uuid,
    pub oid_iss: String,
    pub oid_sub: String,
    pub name: String,
    pub email: Option<String>,
    pub profile_picture_url: Option<String>,
    pub role: Option<String>,
}

impl UserState {
    pub fn empty() -> Self {
        Self {
            user_id: Uuid::nil(),
            oid_iss: String::new(),
            oid_sub: String::new(),
            name: String::new(),
            email: None,
            profile_picture_url: None,
            role: None,
        }
    }
}

impl Aggregate for UserState {
    fn seed() -> Self {
        Self::empty()
    }

    fn include_event<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _insertion_time: OffsetDateTime,
        event_type: &str,
        event_payload: D,
    ) -> Result<(), D::Error>
    where
        D::Error: core::error::Error + Send + Sync + 'static,
    {
        let event = events::decode_deserializer(event_type, event_payload)?;
        match event {
            DecodedEvent::UserCreated(event) => {
                self.user_id = event.user_id;
                self.oid_iss = event.oid_iss;
                self.oid_sub = event.oid_sub;
                self.name = event.name;
                self.email = event.email;
                self.profile_picture_url = event.profile_picture_url;
                self.role = event.role;
            }
            DecodedEvent::UserUpdated(event) => {
                if let Some(name) = event.name {
                    self.name = name;
                }
                if let Some(email) = event.email {
                    self.email = Some(email);
                }
                if let Some(profile_picture_url) = event.profile_picture_url {
                    self.profile_picture_url = Some(profile_picture_url);
                }
            }
            DecodedEvent::UserRoleChanged(event) => {
                self.role = event.role;
            }
            _ => {}
        }
        Ok(())
    }
}
