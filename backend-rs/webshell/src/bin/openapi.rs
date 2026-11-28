use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use webshell::{auctions, error::ProblemDetails, userinfo};

// Doc-only contract for the /api/events/stream SSE endpoint, which has no
// Rust implementation yet. Keeping it in the document preserves the C#
// client contract (getApiEventsStream and the LiveEvent types) that
// frontend/src/lib/live.ts builds on.
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LiveEvent {
    pub kind: LiveEventKind,
    pub r#type: LiveEventType,
    pub auction_id: Uuid,
    #[schema(required)]
    pub title: Option<String>,
    #[schema(required)]
    pub price: Option<Decimal>,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub enum LiveEventKind {
    Notification,
    AuctionUpdated,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub enum LiveEventType {
    Outbid,
    Won,
    Cancelled,
    BidPlaced,
    Closed,
    Extended,
}

/// Streams live events to the signed-in user as server-sent events: targeted notifications (outbid, won, cancelled) and broadcast pings telling clients that an auction changed and should be refetched. Transient by design — only events committed while the stream is open are delivered; clients reconnect automatically.
#[utoipa::path(
    get,
    path = "/api/events/stream",
    tag = "Live",
    responses(
        (status = 200, description = "OK", content_type = "text/event-stream", body = LiveEvent),
        (status = 429, description = "Too Many Requests", body = ProblemDetails),
    )
)]
#[allow(dead_code)]
fn live_events_stream() {}

#[derive(OpenApi)]
#[openapi(
    info(title = "webshell | backend", version = "1.0.0"),
    paths(
        auctions::create_auction,
        auctions::list_auctions,
        auctions::get_auction,
        auctions::update_auction,
        auctions::extend_close,
        auctions::upload_images,
        auctions::remove_image,
        auctions::serve_image,
        auctions::close_auction,
        auctions::cancel_auction,
        auctions::place_bid,
        auctions::profile_picture,
        userinfo::me,
        live_events_stream,
    ),
    components(schemas(
        auctions::CreateAuctionRequest,
        auctions::UpdateAuctionRequest,
        auctions::ExtendCloseRequest,
        auctions::BidRequest,
        auctions::BidResultDto,
        auctions::AuctionSummaryDto,
        auctions::ImagesForm,
        auctions::IFormFile,
        userinfo::Me,
        userinfo::UserInfo,
        LiveEvent,
        LiveEventKind,
        LiveEventType,
        ProblemDetails,
    ))
)]
struct Api;

fn main() {
    let mut api = Api::openapi();

    // The workspace crate carries no description or license; CARGO_PKG_*
    // fallbacks would otherwise serialize as empty strings.
    api.info.description = None;
    api.info.license = None;

    // utoipa names operations after their handler functions; the frontend's
    // client generation names methods from method + path instead, so the
    // C#-generated spec carries no operationId at all.
    for item in api.paths.paths.values_mut() {
        for operation in [
            item.get.as_mut(),
            item.put.as_mut(),
            item.post.as_mut(),
            item.delete.as_mut(),
            item.options.as_mut(),
            item.head.as_mut(),
            item.patch.as_mut(),
            item.trace.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            operation.operation_id = None;
        }
    }

    // The frontend's openapi-ts config reads ../backend/webshell/openapi/
    // webshell_backend.json relative to the frontend workspace root.
    let target = std::env::args().nth(1).unwrap_or_else(|| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../backend/webshell/openapi/webshell_backend.json"
        )
        .to_string()
    });
    if let Some(parent) = std::path::Path::new(&target).parent() {
        std::fs::create_dir_all(parent)
            .unwrap_or_else(|error| panic!("failed to create {}: {error}", parent.display()));
    }
    let spec = serde_json::to_string_pretty(&api).expect("spec should serialize");
    std::fs::write(&target, format!("{spec}\n"))
        .unwrap_or_else(|error| panic!("failed to write {target}: {error}"));
    println!("wrote {target}");
}
