use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::macros::date;
use uuid::Uuid;

use wellspring::Event;

pub const AUCTION_CREATED: &str = "AuctionCreated";
pub const AUCTION_UPDATED: &str = "AuctionUpdated";
pub const AUCTION_IMAGES_ADDED: &str = "AuctionImagesAdded";
pub const AUCTION_IMAGES_REMOVED: &str = "AuctionImagesRemoved";
pub const AUCTION_CLOSED: &str = "AuctionClosed";
pub const AUCTION_CLOSE_EXTENDED: &str = "AuctionCloseExtended";
pub const AUCTION_CANCELLED: &str = "AuctionCancelled";
pub const BID_PLACED: &str = "BidPlaced";
pub const USER_CREATED: &str = "UserCreated";
pub const USER_UPDATED: &str = "UserUpdated";
pub const USER_ROLE_CHANGED: &str = "UserRoleChanged";

pub const AUCTION_EVENT_TYPES: &[&str] = &[
    AUCTION_CREATED,
    AUCTION_UPDATED,
    AUCTION_IMAGES_ADDED,
    AUCTION_IMAGES_REMOVED,
    AUCTION_CLOSED,
    AUCTION_CLOSE_EXTENDED,
    AUCTION_CANCELLED,
    BID_PLACED,
];
pub const AUCTION_CLOSURE_EVENT_TYPES: &[&str] = &[
    AUCTION_CREATED,
    AUCTION_CLOSED,
    AUCTION_CLOSE_EXTENDED,
    AUCTION_CANCELLED,
];
pub const USER_EVENT_TYPES: &[&str] = &[USER_CREATED, USER_UPDATED, USER_ROLE_CHANGED];

pub fn default_closure_time() -> OffsetDateTime {
    date!(9999 - 12 - 31).midnight().assume_utc()
}

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuctionCreated {
    pub auction_id: Uuid,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub minimum_price: Decimal,
    #[serde(default = "default_closure_time")]
    pub closure_time: OffsetDateTime,
    #[serde(default)]
    pub is_published: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuctionUpdated {
    pub auction_id: Uuid,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub minimum_price: Option<Decimal>,
    #[serde(default)]
    pub is_published: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuctionCloseExtended {
    pub auction_id: Uuid,
    pub new_closure_time: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuctionImageRef {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub file_path: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuctionImagesAdded {
    pub auction_id: Uuid,
    #[serde(default)]
    pub images: Vec<AuctionImageRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuctionImagesRemoved {
    pub auction_id: Uuid,
    #[serde(default)]
    pub image_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "u8", try_from = "u8")]
pub enum AuctionCloseReason {
    Manual,
    Expired,
}

impl From<AuctionCloseReason> for u8 {
    fn from(reason: AuctionCloseReason) -> u8 {
        match reason {
            AuctionCloseReason::Manual => 0,
            AuctionCloseReason::Expired => 1,
        }
    }
}

impl TryFrom<u8> for AuctionCloseReason {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, u8> {
        match value {
            0 => Ok(Self::Manual),
            1 => Ok(Self::Expired),
            other => Err(other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuctionClosed {
    pub auction_id: Uuid,
    pub reason: AuctionCloseReason,
    #[serde(default)]
    pub winner_user_id: Option<Uuid>,
    #[serde(default)]
    pub winning_price: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuctionCancelled {
    pub auction_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BidPlaced {
    pub auction_id: Uuid,
    pub bidder_id: Uuid,
    pub maximum_amount: Decimal,
    #[serde(default = "now")]
    pub timestamp: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserCreated {
    pub user_id: Uuid,
    pub oid_iss: String,
    pub oid_sub: String,
    pub name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub profile_picture_url: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserUpdated {
    pub user_id: Uuid,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub profile_picture_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRoleChanged {
    pub user_id: Uuid,
    #[serde(default)]
    pub role: Option<String>,
}

macro_rules! impl_event {
    ($ty:ty, $name:ident) => {
        impl Event for $ty {
            fn event_type(&self) -> &'static str {
                $name
            }
        }
    };
}

impl_event!(AuctionCreated, AUCTION_CREATED);
impl_event!(AuctionUpdated, AUCTION_UPDATED);
impl_event!(AuctionCloseExtended, AUCTION_CLOSE_EXTENDED);
impl_event!(AuctionImagesAdded, AUCTION_IMAGES_ADDED);
impl_event!(AuctionImagesRemoved, AUCTION_IMAGES_REMOVED);
impl_event!(AuctionClosed, AUCTION_CLOSED);
impl_event!(AuctionCancelled, AUCTION_CANCELLED);
impl_event!(BidPlaced, BID_PLACED);
impl_event!(UserCreated, USER_CREATED);
impl_event!(UserUpdated, USER_UPDATED);
impl_event!(UserRoleChanged, USER_ROLE_CHANGED);

#[derive(Debug)]
pub enum DecodedEvent {
    AuctionCreated(AuctionCreated),
    AuctionUpdated(AuctionUpdated),
    AuctionCloseExtended(AuctionCloseExtended),
    AuctionImagesAdded(AuctionImagesAdded),
    AuctionImagesRemoved(AuctionImagesRemoved),
    AuctionClosed(AuctionClosed),
    AuctionCancelled(AuctionCancelled),
    BidPlaced(BidPlaced),
    UserCreated(UserCreated),
    UserUpdated(UserUpdated),
    UserRoleChanged(UserRoleChanged),
}

#[derive(Debug)]
pub enum DecodeError {
    UnknownType(String),
    Invalid(String),
}

impl core::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnknownType(event_type) => {
                write!(f, "Unknown event type: {event_type}")
            }
            Self::Invalid(message) => write!(f, "{message}"),
        }
    }
}

impl core::error::Error for DecodeError {}

impl From<serde_json::Error> for DecodeError {
    fn from(error: serde_json::Error) -> Self {
        Self::Invalid(error.to_string())
    }
}

pub fn decode(event_type: &str, payload: &str) -> Result<DecodedEvent, DecodeError> {
    Ok(match event_type {
        AUCTION_CREATED => DecodedEvent::AuctionCreated(serde_json::from_str(payload)?),
        AUCTION_UPDATED => DecodedEvent::AuctionUpdated(serde_json::from_str(payload)?),
        AUCTION_CLOSE_EXTENDED => {
            DecodedEvent::AuctionCloseExtended(serde_json::from_str(payload)?)
        }
        AUCTION_IMAGES_ADDED => DecodedEvent::AuctionImagesAdded(serde_json::from_str(payload)?),
        AUCTION_IMAGES_REMOVED => {
            DecodedEvent::AuctionImagesRemoved(serde_json::from_str(payload)?)
        }
        AUCTION_CLOSED => DecodedEvent::AuctionClosed(serde_json::from_str(payload)?),
        AUCTION_CANCELLED => DecodedEvent::AuctionCancelled(serde_json::from_str(payload)?),
        BID_PLACED => DecodedEvent::BidPlaced(serde_json::from_str(payload)?),
        USER_CREATED => DecodedEvent::UserCreated(serde_json::from_str(payload)?),
        USER_UPDATED => DecodedEvent::UserUpdated(serde_json::from_str(payload)?),
        USER_ROLE_CHANGED => DecodedEvent::UserRoleChanged(serde_json::from_str(payload)?),
        _ => return Err(DecodeError::UnknownType(event_type.to_string())),
    })
}
