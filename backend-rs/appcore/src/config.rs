use rust_decimal::Decimal;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AuctionConfig {
    /// The minimum amount a new maximum bid must exceed the second-highest maximum by.
    pub min_bid_increment: Decimal,
}

impl Default for AuctionConfig {
    fn default() -> Self {
        Self {
            min_bid_increment: Decimal::new(50, 2),
        }
    }
}
