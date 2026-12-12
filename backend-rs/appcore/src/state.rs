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
        match event {
            DecodedEvent::AuctionCreated(event) => self.incorporate_created(&event),
            DecodedEvent::AuctionUpdated(event) => self.incorporate_updated(&event),
            DecodedEvent::AuctionCloseExtended(event) => self.closure_time = event.new_closure_time,
            DecodedEvent::AuctionImagesAdded(event) => {
                self.images
                    .extend(event.images.iter().map(|image| AuctionImage {
                        id: image.id,
                        file_path: image.file_path.clone(),
                        hash: image.hash.clone(),
                    }));
            }
            DecodedEvent::AuctionImagesRemoved(event) => {
                self.images
                    .retain(|image| !event.image_ids.contains(&image.id));
            }
            DecodedEvent::AuctionClosed(event) => {
                self.is_closed = true;
                self.winner_user_id = event.winner_user_id;
                self.winning_price = event.winning_price;
            }
            DecodedEvent::AuctionCancelled(_) => {
                self.is_closed = true;
                self.is_cancelled = true;
            }
            DecodedEvent::BidPlaced(event) => {
                self.incorporate_bid(event.bidder_id, event.maximum_amount);
            }
            _ => {}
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

/// The expiry reconcile's read model: one `AuctionState` per open auction,
/// folded from the closure event types the `AuctionLifecycleSelector` reads.
/// A closure event evicts its entry, so the map is bounded by the open set
/// instead of scaling with every auction ever created; nothing committed can
/// produce a closure-lane event past closure, so eviction is exact. Entries
/// self-init on their first event; malformed or unrelated replay events are
/// ignored defensively like `ListingState`.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogState {
    auctions: HashMap<Uuid, AuctionState>,
}

impl CatalogState {
    pub fn empty() -> Self {
        Self {
            auctions: HashMap::new(),
        }
    }

    /// The auctions to re-arm: created (a non-nil id), and still open — the
    /// fold evicts closed and cancelled entries.
    pub fn open(&self) -> impl Iterator<Item = &AuctionState> {
        self.auctions
            .values()
            .filter(|state| state.auction_id != Uuid::nil())
    }

    fn state_of(&mut self, auction_id: Uuid) -> &mut AuctionState {
        self.auctions
            .entry(auction_id)
            .or_insert_with(AuctionState::seed)
    }
}

impl Aggregate for CatalogState {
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
        match events::decode_deserializer(event_type, event_payload)? {
            DecodedEvent::AuctionCreated(event) => {
                self.state_of(event.auction_id).incorporate_created(&event);
            }
            DecodedEvent::AuctionCloseExtended(event) => {
                self.state_of(event.auction_id).closure_time = event.new_closure_time;
            }
            // Closure evicts: the open set is what reconcile must re-arm, and
            // the fold's memory must not scale with the total auction count.
            DecodedEvent::AuctionClosed(event) => {
                self.auctions.remove(&event.auction_id);
            }
            DecodedEvent::AuctionCancelled(event) => {
                self.auctions.remove(&event.auction_id);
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
