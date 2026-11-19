use appcore::AuctionImageRef;

pub mod create_auction;
pub mod update_auction;
pub mod add_images;
pub mod remove_images;
pub mod extend_auction_close;
pub mod close_auction;
pub mod cancel_auction;
pub mod place_bid;
pub mod provision_user;

/// Builds a row for synchronous evaluator tests, the equivalent of
/// `EventSerializer.Serialize(e) with { SequenceId = n }`.
pub fn row(event: &impl wellspring::Event, sequence_id: i64) -> crate::infrastructure::StoredRow {
	crate::infrastructure::StoredRow::new(event, sequence_id)
}

pub fn image(file_path: &str, hash: &str) -> AuctionImageRef {
	AuctionImageRef {
		id: uuid::Uuid::new_v4(),
		file_path: file_path.into(),
		hash: hash.into(),
	}
}
