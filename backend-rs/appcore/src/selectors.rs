use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::events::{
    AUCTION_CANCELLED, AUCTION_CLOSE_EXTENDED, AUCTION_CLOSED, AUCTION_CLOSURE_EVENT_TYPES,
    AUCTION_CREATED, AUCTION_EVENT_TYPES, USER_CREATED, USER_EVENT_TYPES,
};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AuctionDimensions {
    auction_id: Uuid,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UserDimensions {
    user_id: Uuid,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OidIdentityDimensions {
    oid_iss: String,
    oid_sub: String,
}

#[derive(Clone)]
pub struct AuctionSelector {
    event_types: &'static [&'static str],
    dimensions: AuctionDimensions,
}

impl AuctionSelector {
    pub fn new(auction_id: Uuid, event_types: &'static [&'static str]) -> Self {
        Self {
            event_types,
            dimensions: AuctionDimensions { auction_id },
        }
    }

    pub fn for_auction(auction_id: Uuid) -> Self {
        Self::new(auction_id, AUCTION_EVENT_TYPES)
    }

    pub fn for_closure(auction_id: Uuid) -> Self {
        Self::new(auction_id, AUCTION_CLOSURE_EVENT_TYPES)
    }
}

impl wellspring::EventSelector for AuctionSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = wellspring::DimensionQueryClause<'s>>,
        ),
    ) {
        let mut clauses = core::iter::once(wellspring::DimensionQueryClause::ExactSubsetMatch(
            &self.dimensions,
        ));
        action(self.event_types, &mut clauses);
    }
}

#[derive(Clone)]
pub struct UserSelector {
    event_types: &'static [&'static str],
    dimensions: UserDimensions,
}

impl UserSelector {
    pub fn new(user_id: Uuid, event_types: &'static [&'static str]) -> Self {
        Self {
            event_types,
            dimensions: UserDimensions { user_id },
        }
    }

    pub fn for_user(user_id: Uuid) -> Self {
        Self::new(user_id, USER_EVENT_TYPES)
    }
}

impl wellspring::EventSelector for UserSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = wellspring::DimensionQueryClause<'s>>,
        ),
    ) {
        let mut clauses = core::iter::once(wellspring::DimensionQueryClause::ExactSubsetMatch(
            &self.dimensions,
        ));
        action(self.event_types, &mut clauses);
    }
}

#[derive(Clone)]
pub struct OidIdentitySelector {
    event_types: &'static [&'static str],
    dimensions: OidIdentityDimensions,
}

impl OidIdentitySelector {
    pub fn new(issuer: impl Into<String>, subject: impl Into<String>) -> Self {
        Self {
            event_types: &[USER_CREATED],
            dimensions: OidIdentityDimensions {
                oid_iss: issuer.into(),
                oid_sub: subject.into(),
            },
        }
    }
}

impl wellspring::EventSelector for OidIdentitySelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = wellspring::DimensionQueryClause<'s>>,
        ),
    ) {
        let mut clauses = core::iter::once(wellspring::DimensionQueryClause::ExactSubsetMatch(
            &self.dimensions,
        ));
        action(self.event_types, &mut clauses);
    }
}

/// The inner half of the listing scope: closures recorded before `boundary`
/// ("closed long ago").
#[derive(Clone, Copy, Debug)]
pub struct ClosedBeforeSelector {
    boundary: OffsetDateTime,
}

impl ClosedBeforeSelector {
    pub fn new(boundary: OffsetDateTime) -> Self {
        Self { boundary }
    }
}

impl wellspring::EventSelector for ClosedBeforeSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = wellspring::DimensionQueryClause<'s>>,
        ),
    ) {
        let mut clauses = core::iter::once(wellspring::DimensionQueryClause::InsertedBefore(
            self.boundary,
        ));
        action(&[AUCTION_CLOSED], &mut clauses);
    }
}

/// The auctions the listing still shows: every created auction whose id is not
/// among the closures recorded before the boundary — i.e. all open auctions
/// plus those closed within the "recently closed" window. The inner selector
/// is a field because clause items may only borrow `'s`-lived data.
#[derive(Clone, Copy, Debug)]
pub struct ListingSelector {
    closed_before: ClosedBeforeSelector,
}

impl ListingSelector {
    pub fn new(closed_before: OffsetDateTime) -> Self {
        Self {
            closed_before: ClosedBeforeSelector::new(closed_before),
        }
    }
}

impl wellspring::EventSelector for ListingSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = wellspring::DimensionQueryClause<'s>>,
        ),
    ) {
        let clause = wellspring::DimensionQueryClause::NotIn {
            linking_dimension: "auctionId",
            subset: &self.closed_before,
        };
        let mut clauses = core::iter::once(clause);
        action(&[AUCTION_CREATED], &mut clauses);
    }
}

/// The closure half of the expiry read window: every recorded close and
/// cancel, without a time bound — the `NotIn` set of
/// `AuctionLifecycleSelector`.
#[derive(Clone, Copy, Debug)]
struct AuctionClosuresSelector;

impl wellspring::EventSelector for AuctionClosuresSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = wellspring::DimensionQueryClause<'s>>,
        ),
    ) {
        action(
            &[AUCTION_CLOSED, AUCTION_CANCELLED],
            &mut core::iter::empty(),
        );
    }
}

/// The expiry reconcile's scope: the create and extend events of auctions
/// with no recorded closure — "still open" expressed in the store's query
/// language, in the `NotIn`-over-a-sub-select shape the listing scope
/// established. It reads and never commits, so the advisory-lock/digest
/// machinery is irrelevant rather than bypassed. The closures selector is
/// a field because clause items may only borrow `'s`-lived data.
#[derive(Clone, Copy, Debug)]
pub struct AuctionLifecycleSelector {
    closures: AuctionClosuresSelector,
}

impl AuctionLifecycleSelector {
    pub fn new() -> Self {
        Self {
            closures: AuctionClosuresSelector,
        }
    }
}

impl Default for AuctionLifecycleSelector {
    fn default() -> Self {
        Self::new()
    }
}

impl wellspring::EventSelector for AuctionLifecycleSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = wellspring::DimensionQueryClause<'s>>,
        ),
    ) {
        let clause = wellspring::DimensionQueryClause::NotIn {
            linking_dimension: "auctionId",
            subset: &self.closures,
        };
        let mut clauses = core::iter::once(clause);
        action(&[AUCTION_CREATED, AUCTION_CLOSE_EXTENDED], &mut clauses);
    }
}
