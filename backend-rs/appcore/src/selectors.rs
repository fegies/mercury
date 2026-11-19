use serde::Serialize;
use serde::ser::SerializeMap;
use uuid::Uuid;

use crate::events::{
	AUCTION_CLOSURE_EVENT_TYPES, AUCTION_EVENT_TYPES, USER_CREATED, USER_EVENT_TYPES,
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
struct NoDimensions {}

impl Serialize for NoDimensions {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		// An empty object, not a unit: `payload @> '{}'` matches every object,
		// while a unit serializes to null and matches nothing.
		serializer.serialize_map(Some(0))?.end()
	}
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
	fn event_types(&self) -> &[&str] {
		self.event_types
	}

	fn dimensions(&self) -> &dyn erased_serde::Serialize {
		&self.dimensions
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
	fn event_types(&self) -> &[&str] {
		self.event_types
	}

	fn dimensions(&self) -> &dyn erased_serde::Serialize {
		&self.dimensions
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
	fn event_types(&self) -> &[&str] {
		self.event_types
	}

	fn dimensions(&self) -> &dyn erased_serde::Serialize {
		&self.dimensions
	}
}

#[derive(Clone)]
pub struct TypesSelector {
	event_types: &'static [&'static str],
}

impl TypesSelector {
	pub fn new(event_types: &'static [&'static str]) -> Self {
		Self { event_types }
	}
}

impl wellspring::EventSelector for TypesSelector {
	fn event_types(&self) -> &[&str] {
		self.event_types
	}

	fn dimensions(&self) -> &dyn erased_serde::Serialize {
		&NoDimensions {}
	}
}
