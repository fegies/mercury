use rust_decimal::Decimal;
use uuid::Uuid;

use wellspring::{Decision, DecisionResult, EvalError, Event, EventStore, evaluate_event_async};

use crate::config::AuctionConfig;
use crate::events::{
    AUCTION_EVENT_TYPES, AuctionCancelled, AuctionCloseExtended, AuctionClosed, AuctionCreated,
    AuctionImagesAdded, AuctionImagesRemoved, AuctionUpdated, BidPlaced, UserCreated,
    UserRoleChanged, UserUpdated,
};
use crate::selectors::{AuctionSelector, OidIdentitySelector, UserSelector};
use crate::state::{AuctionState, UserState};

#[derive(Debug, Clone, PartialEq)]
pub struct InvariantViolation(pub String);

impl core::fmt::Display for InvariantViolation {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for InvariantViolation {}

pub type AuctionDecisionResult<D> = DecisionResult<
    <D as AuctionDecision>::Output,
    [<D as AuctionDecision>::TEvent; 1],
    InvariantViolation,
    [AuctionSelector; 1],
>;

pub trait AuctionDecision: Sized + 'static {
    type TEvent: Event;
    type Output;

    /// The auction the input applies to; defaults `initial_selector`.
    fn input_auction_id(&self) -> Uuid;

    fn initial_selector(&self) -> AuctionSelector {
        AuctionSelector::new(self.input_auction_id(), AUCTION_EVENT_TYPES)
    }

    fn decide(
        &self,
        state: AuctionState,
        selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self>;
}

struct AuctionShim<D: AuctionDecision>(D);

impl<D: AuctionDecision> From<D> for AuctionShim<D> {
    fn from(decision: D) -> Self {
        Self(decision)
    }
}

impl<D: AuctionDecision> Decision<AuctionState> for AuctionShim<D> {
    type Output = D::Output;
    type TNewEvent = D::TEvent;
    type TErr = InvariantViolation;
    type TSelector<'s> = AuctionSelector;
    type TNewEvents<'s> = [D::TEvent; 1];
    type TSelectors<'s> = [AuctionSelector; 1];

    fn initial_selector(&self) -> impl IntoIterator<Item = Self::TSelector<'_>> {
        [AuctionDecision::initial_selector(&self.0)]
    }

    fn decide<'s>(
        &'s self,
        context: AuctionState,
        selectors: &[Self::TSelector<'s>],
    ) -> DecisionResult<Self::Output, Self::TNewEvents<'s>, Self::TErr, Self::TSelectors<'s>> {
        AuctionDecision::decide(&self.0, context, selectors)
    }
}

pub async fn evaluate_auction<D: AuctionDecision>(
    decision: D,
    store: &mut impl EventStore,
) -> Result<Result<D::Output, InvariantViolation>, EvalError> {
    evaluate_event_async(AuctionShim::from(decision), store).await
}

/// Resolves the current highest bidder and the displayed current price from the
/// top-two maxima. The price is the second-highest maximum plus the minimum increment,
/// floored at the auction's minimum price (or the minimum price when only one bidder exists).
pub fn bid_pricing(state: &AuctionState, increment: Decimal) -> (Option<Uuid>, Decimal) {
    let price = match state.second_bidder_id {
        Some(_) => state.minimum_price.max(state.second_max + increment),
        None => state.minimum_price,
    };
    (state.highest_bidder_id, price)
}

#[derive(Debug, Clone, PartialEq)]
pub struct BidResult {
    pub current_bid: Decimal,
    pub my_highest: Option<Decimal>,
    pub is_highest_bidder: bool,
}

#[derive(Clone)]
pub struct ProvisionUserInput {
    pub existing_user_id: Option<Uuid>,
    pub issuer: String,
    pub subject: String,
    pub name: String,
    pub email: Option<String>,
    pub profile_picture_url: Option<String>,
    pub role: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UserProvisionResult {
    pub user_id: Uuid,
}

pub struct CreateAuction {
    input: AuctionCreated,
    now: time::OffsetDateTime,
}

impl CreateAuction {
    pub fn new(input: AuctionCreated, now: time::OffsetDateTime) -> Self {
        Self { input, now }
    }
}

impl AuctionDecision for CreateAuction {
    type TEvent = AuctionCreated;
    type Output = Uuid;

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        if self.input.title.is_empty() {
            return DecisionResult::Reject(InvariantViolation("Title must be non-empty.".into()));
        }
        if self.input.minimum_price < Decimal::ZERO {
            return DecisionResult::Reject(InvariantViolation(
                "Minimum price must be non-negative.".into(),
            ));
        }
        if self.input.closure_time <= self.now {
            return DecisionResult::Reject(InvariantViolation(
                "Closure time must be in the future.".into(),
            ));
        }
        if state.auction_id != Uuid::nil() {
            return DecisionResult::Reject(InvariantViolation(
                "An auction with this ID already exists.".into(),
            ));
        }
        DecisionResult::Accept {
            output: self.input.auction_id,
            events: [self.input.clone()],
        }
    }
}

pub struct UpdateAuction {
    input: AuctionUpdated,
}

impl UpdateAuction {
    pub fn new(input: AuctionUpdated) -> Self {
        Self { input }
    }
}

impl AuctionDecision for UpdateAuction {
    type TEvent = AuctionUpdated;
    type Output = ();

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        if state.auction_id == Uuid::nil() {
            return DecisionResult::Reject(InvariantViolation("Auction does not exist.".into()));
        }
        if state.is_closed
            && (self.input.title.is_some()
                || self.input.description.is_some()
                || self.input.minimum_price.is_some())
        {
            return DecisionResult::Reject(InvariantViolation(
                "Cannot update a closed auction.".into(),
            ));
        }
        if self
            .input
            .title
            .as_ref()
            .is_some_and(|title| title.is_empty())
        {
            return DecisionResult::Reject(InvariantViolation("Title must be non-empty.".into()));
        }
        if self
            .input
            .minimum_price
            .is_some_and(|minimum_price| minimum_price < Decimal::ZERO)
        {
            return DecisionResult::Reject(InvariantViolation(
                "Minimum price must be non-negative.".into(),
            ));
        }
        DecisionResult::Accept {
            output: (),
            events: [self.input.clone()],
        }
    }
}

pub struct AddImages {
    input: AuctionImagesAdded,
}

impl AddImages {
    pub fn new(input: AuctionImagesAdded) -> Self {
        Self { input }
    }
}

impl AuctionDecision for AddImages {
    type TEvent = AuctionImagesAdded;
    type Output = ();

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        if state.auction_id == Uuid::nil() {
            return DecisionResult::Reject(InvariantViolation("Auction does not exist.".into()));
        }
        if state.is_closed {
            return DecisionResult::Reject(InvariantViolation(
                "Cannot add images to a closed auction.".into(),
            ));
        }
        if self.input.images.is_empty() {
            return DecisionResult::Reject(InvariantViolation(
                "Must provide at least one image.".into(),
            ));
        }
        DecisionResult::Accept {
            output: (),
            events: [self.input.clone()],
        }
    }
}

pub struct RemoveImages {
    input: AuctionImagesRemoved,
}

impl RemoveImages {
    pub fn new(input: AuctionImagesRemoved) -> Self {
        Self { input }
    }
}

impl AuctionDecision for RemoveImages {
    type TEvent = AuctionImagesRemoved;
    type Output = ();

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        if state.auction_id == Uuid::nil() {
            return DecisionResult::Reject(InvariantViolation("Auction does not exist.".into()));
        }
        if state.is_closed {
            return DecisionResult::Reject(InvariantViolation(
                "Cannot remove images from a closed auction.".into(),
            ));
        }
        for image_id in &self.input.image_ids {
            if !state.images.iter().any(|image| image.id == *image_id) {
                return DecisionResult::Reject(InvariantViolation(format!(
                    "Image with ID {image_id} does not exist."
                )));
            }
        }
        DecisionResult::Accept {
            output: (),
            events: [self.input.clone()],
        }
    }
}

pub struct ExtendAuctionClose {
    input: AuctionCloseExtended,
    now: time::OffsetDateTime,
}

impl ExtendAuctionClose {
    pub fn new(input: AuctionCloseExtended, now: time::OffsetDateTime) -> Self {
        Self { input, now }
    }
}

impl AuctionDecision for ExtendAuctionClose {
    type TEvent = AuctionCloseExtended;
    type Output = ();

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        if state.auction_id == Uuid::nil() {
            return DecisionResult::Reject(InvariantViolation("Auction does not exist.".into()));
        }
        if state.is_closed {
            return DecisionResult::Reject(InvariantViolation(
                "Cannot extend a closed auction.".into(),
            ));
        }
        if self.input.new_closure_time <= self.now {
            return DecisionResult::Reject(InvariantViolation(
                "Closure time must be in the future.".into(),
            ));
        }
        if self.input.new_closure_time <= state.closure_time {
            return DecisionResult::Reject(InvariantViolation(
                "Closure time can only be extended.".into(),
            ));
        }
        DecisionResult::Accept {
            output: (),
            events: [self.input.clone()],
        }
    }
}

pub struct CloseAuction {
    input: AuctionClosed,
    config: AuctionConfig,
}

impl CloseAuction {
    pub fn new(input: AuctionClosed, config: AuctionConfig) -> Self {
        Self { input, config }
    }
}

impl AuctionDecision for CloseAuction {
    type TEvent = AuctionClosed;
    /// The committed `AuctionClosed` event itself — post-commit emitters
    /// (the HTTP handler, the expiry worker) notify about exactly this and
    /// cannot drift from what the store received.
    type Output = AuctionClosed;

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        if state.auction_id == Uuid::nil() {
            return DecisionResult::Reject(InvariantViolation("Auction does not exist.".into()));
        }
        if state.is_closed {
            return DecisionResult::Reject(InvariantViolation("Auction is already closed.".into()));
        }

        let (winner_user_id, current_price) = bid_pricing(&state, self.config.min_bid_increment);
        let event = AuctionClosed {
            auction_id: self.input.auction_id,
            reason: self.input.reason,
            winner_user_id,
            winning_price: winner_user_id.map(|_| current_price),
        };

        DecisionResult::Accept {
            output: event.clone(),
            events: [event],
        }
    }
}

pub struct CancelAuction {
    input: AuctionCancelled,
}

impl CancelAuction {
    pub fn new(input: AuctionCancelled) -> Self {
        Self { input }
    }
}

impl AuctionDecision for CancelAuction {
    type TEvent = AuctionCancelled;
    type Output = ();

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        if state.auction_id == Uuid::nil() {
            return DecisionResult::Reject(InvariantViolation("Auction does not exist.".into()));
        }
        if state.is_closed {
            return DecisionResult::Reject(InvariantViolation("Auction is already closed.".into()));
        }
        DecisionResult::Accept {
            output: (),
            events: [self.input.clone()],
        }
    }
}

pub struct PlaceBid {
    input: BidPlaced,
    config: AuctionConfig,
}

impl PlaceBid {
    pub fn new(input: BidPlaced, config: AuctionConfig) -> Self {
        Self { input, config }
    }
}

impl AuctionDecision for PlaceBid {
    type TEvent = BidPlaced;
    type Output = BidResult;

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        if state.auction_id == Uuid::nil() {
            return DecisionResult::Reject(InvariantViolation("Auction does not exist.".into()));
        }
        if state.is_closed {
            return DecisionResult::Reject(InvariantViolation(
                "Cannot bid on a closed auction.".into(),
            ));
        }
        if !state.is_published {
            return DecisionResult::Reject(InvariantViolation(
                "Cannot bid on an unpublished auction.".into(),
            ));
        }
        if self.input.maximum_amount <= Decimal::ZERO {
            return DecisionResult::Reject(InvariantViolation(
                "Maximum bid must be positive.".into(),
            ));
        }

        let previous_max = state
            .max_of_bidder(self.input.bidder_id)
            .unwrap_or(Decimal::ZERO);
        if self.input.maximum_amount < previous_max {
            return DecisionResult::Reject(InvariantViolation(
                "Cannot lower your previous bid".into(),
            ));
        }

        let current_price = bid_pricing(&state, self.config.min_bid_increment).1;
        if self.input.maximum_amount <= current_price {
            return DecisionResult::Reject(InvariantViolation(
                "Bid must exceed the current price.".into(),
            ));
        }

        let mut next_state = state;
        next_state.incorporate_bid(self.input.bidder_id, self.input.maximum_amount);
        let (highest_bidder_id, next_price) =
            bid_pricing(&next_state, self.config.min_bid_increment);

        DecisionResult::Accept {
            output: BidResult {
                current_bid: next_price,
                my_highest: Some(self.input.maximum_amount),
                is_highest_bidder: highest_bidder_id == Some(self.input.bidder_id),
            },
            events: [self.input.clone()],
        }
    }
}

pub struct ProvisionUser {
    input: ProvisionUserInput,
}

impl ProvisionUser {
    pub fn new(input: ProvisionUserInput) -> Self {
        Self { input }
    }
}

impl Decision<UserState> for ProvisionUser {
    type Output = UserProvisionResult;
    type TNewEvent = wellspring::Either3<UserUpdated, UserRoleChanged, UserCreated>;
    type TErr = InvariantViolation;
    type TSelector<'s> = ProvisionSelector;
    type TNewEvents<'s> = Vec<wellspring::Either3<UserUpdated, UserRoleChanged, UserCreated>>;
    type TSelectors<'s> = [ProvisionSelector; 1];

    fn initial_selector(&self) -> impl IntoIterator<Item = Self::TSelector<'_>> {
        [match self.input.existing_user_id {
            Some(user_id) => {
                ProvisionSelector::User(UserSelector::new(user_id, crate::events::USER_EVENT_TYPES))
            }
            None => ProvisionSelector::Oid(OidIdentitySelector::new(
                self.input.issuer.clone(),
                self.input.subject.clone(),
            )),
        }]
    }

    fn decide<'s>(
        &'s self,
        state: UserState,
        _selectors: &[Self::TSelector<'s>],
    ) -> DecisionResult<Self::Output, Self::TNewEvents<'s>, Self::TErr, Self::TSelectors<'s>> {
        if self.input.issuer.is_empty() {
            return DecisionResult::Reject(InvariantViolation("Issuer must be non-empty.".into()));
        }
        if self.input.subject.is_empty() {
            return DecisionResult::Reject(InvariantViolation("Subject must be non-empty.".into()));
        }
        if self.input.name.is_empty() {
            return DecisionResult::Reject(InvariantViolation("Name must be non-empty.".into()));
        }

        if state.user_id == Uuid::nil() {
            let user_id = Uuid::new_v4();
            let events = vec![wellspring::Either3::C(UserCreated {
                user_id,
                oid_iss: self.input.issuer.clone(),
                oid_sub: self.input.subject.clone(),
                name: self.input.name.clone(),
                email: self.input.email.clone(),
                profile_picture_url: self.input.profile_picture_url.clone(),
                role: self.input.role.clone(),
            })];
            return DecisionResult::Accept {
                output: UserProvisionResult { user_id },
                events,
            };
        }

        let mut events = Vec::new();

        if self.input.name != state.name
            || self.input.email != state.email
            || self.input.profile_picture_url != state.profile_picture_url
        {
            events.push(wellspring::Either3::A(UserUpdated {
                user_id: state.user_id,
                name: (self.input.name != state.name).then(|| self.input.name.clone()),
                email: (self.input.email != state.email)
                    .then(|| self.input.email.clone())
                    .flatten(),
                profile_picture_url: (self.input.profile_picture_url != state.profile_picture_url)
                    .then(|| self.input.profile_picture_url.clone())
                    .flatten(),
            }));
        }

        if self.input.role != state.role {
            events.push(wellspring::Either3::B(UserRoleChanged {
                user_id: state.user_id,
                role: self.input.role.clone(),
            }));
        }

        DecisionResult::Accept {
            output: UserProvisionResult {
                user_id: state.user_id,
            },
            events,
        }
    }
}

#[derive(Clone)]
pub enum ProvisionSelector {
    User(UserSelector),
    Oid(OidIdentitySelector),
}

impl wellspring::EventSelector for ProvisionSelector {
    fn read<'s>(
        &'s self,
        action: &mut dyn FnMut(
            &'s [&'s str],
            &mut dyn Iterator<Item = wellspring::DimensionQueryClause<'s>>,
        ),
    ) {
        match self {
            Self::User(selector) => selector.read(action),
            Self::Oid(selector) => selector.read(action),
        }
    }
}
