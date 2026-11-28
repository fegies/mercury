use appcore::AuctionImageRef;

pub mod add_images;
pub mod cancel_auction;
pub mod close_auction;
pub mod create_auction;
pub mod extend_auction_close;
pub mod place_bid;
pub mod provision_user;
pub mod remove_images;
pub mod update_auction;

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
