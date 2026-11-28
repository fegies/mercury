use std::collections::HashSet;

use appcore::evaluators::{
    AddImages, BidResult, CancelAuction, CloseAuction, CreateAuction, ExtendAuctionClose, PlaceBid,
    RemoveImages, UpdateAuction,
};
use appcore::events::{
    AuctionCancelled, AuctionCloseExtended, AuctionCloseReason, AuctionClosed, AuctionCreated,
    AuctionImageRef, AuctionImagesAdded, AuctionImagesRemoved, AuctionUpdated, BidPlaced,
};
use appcore::events::{DecodedEvent, decode};
use appcore::services::AuctionSummary;
use axum::extract::{Multipart, Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, patch, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tower_sessions::Session;
use utoipa::ToSchema;
use uuid::Uuid;
use wellspring_store_postgres::StoredEvent;

use crate::auth::{AdminUser, CurrentUser, is_admin, session_roles};
use crate::error::{ProblemDetails, WebshellError};
use crate::state::AppState;
use crate::store::StoreHandle;

pub const IMAGE_AREA: &str = "auctions";
pub const PROFILE_PICTURE_AREA: &str = "users";
pub const IMAGE_FORM_FIELD: &str = "Files";
pub const CACHE_CONTROL: &str = "private, max-age=86400";

// The C# controller lists every auction without a bound; the Rust store only
// offers a paginated query, so the cap is a deliberate safety limit (the
// reference deployment holds far fewer than this).
const LIST_LIMIT: i64 = 500;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", post(create_auction).get(list_auctions))
        .route("/{id}", patch(update_auction).get(get_auction))
        .route("/{id}/bid", post(place_bid))
        .route("/{id}/extend-close", post(extend_close))
        .route("/{id}/images", post(upload_images))
        .route(
            "/{id}/images/{image_id}",
            delete(remove_image).get(serve_image),
        )
        .route("/{id}/close", post(close_auction))
        .route("/{id}/cancel", post(cancel_auction))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateAuctionRequest {
    pub title: String,
    pub description: String,
    #[serde(with = "rust_decimal::serde::float")]
    pub minimum_price: Decimal,
    #[serde(with = "time::serde::rfc3339")]
    pub closure_time: OffsetDateTime,
    pub is_published: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAuctionRequest {
    pub title: Option<String>,
    pub description: Option<String>,
    // `serde(with)` drops serde's implicit Option default, so the field must
    // be marked default explicitly to stay absent-able in the request body.
    #[serde(default, with = "rust_decimal::serde::float_option")]
    pub minimum_price: Option<Decimal>,
    pub is_published: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtendCloseRequest {
    #[serde(with = "time::serde::rfc3339")]
    pub closure_time: OffsetDateTime,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BidRequest {
    #[serde(with = "rust_decimal::serde::float")]
    pub maximum_amount: Decimal,
}

// Schema documentation for the multipart images endpoint. The struct names
// mirror the C# contract so the generated client keeps the IFormFile type.
#[derive(ToSchema)]
#[serde(rename_all = "PascalCase")]
pub struct ImagesForm {
    #[schema(required = false)]
    pub files: Vec<IFormFile>,
}

#[derive(ToSchema)]
#[schema(value_type = String, format = Binary)]
pub struct IFormFile(());

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
#[schema(as = BidResult)]
pub struct BidResultDto {
    #[serde(with = "rust_decimal::serde::float")]
    pub current_bid: Decimal,
    #[serde(with = "rust_decimal::serde::float_option")]
    #[schema(required)]
    pub my_highest: Option<Decimal>,
    pub is_highest_bidder: bool,
}

impl From<BidResult> for BidResultDto {
    fn from(result: BidResult) -> Self {
        Self {
            current_bid: result.current_bid,
            my_highest: result.my_highest,
            is_highest_bidder: result.is_highest_bidder,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
#[schema(as = AuctionSummary)]
pub struct AuctionSummaryDto {
    pub id: Uuid,
    pub title: String,
    pub description: String,
    #[serde(with = "rust_decimal::serde::float")]
    pub minimum_price: Decimal,
    #[serde(with = "time::serde::rfc3339")]
    pub closure_time: OffsetDateTime,
    pub is_closed: bool,
    pub is_cancelled: bool,
    pub is_published: bool,
    pub image_urls: Vec<String>,
    #[serde(with = "rust_decimal::serde::float_option")]
    pub current_bid: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::float_option")]
    pub my_highest: Option<Decimal>,
    #[schema(required = false)]
    pub is_highest_bidder: bool,
}

impl From<AuctionSummary> for AuctionSummaryDto {
    fn from(summary: AuctionSummary) -> Self {
        Self {
            id: summary.id,
            title: summary.title,
            description: summary.description,
            minimum_price: summary.minimum_price,
            closure_time: summary.closure_time,
            is_closed: summary.is_closed,
            is_cancelled: summary.is_cancelled,
            is_published: summary.is_published,
            image_urls: summary.image_urls,
            current_bid: summary.current_bid,
            my_highest: summary.my_highest,
            is_highest_bidder: summary.is_highest_bidder,
        }
    }
}

/// Creates a new auction and returns its id.
#[utoipa::path(
    post,
    path = "/api/auctions",
    tag = "Auction",
    request_body = CreateAuctionRequest,
    responses(
        (status = 200, description = "The new auction id", content_type = "application/json", body = Uuid),
        (status = 400, description = "The auction request violates an invariant", body = ProblemDetails),
    )
)]
pub async fn create_auction(
    State(state): State<AppState>,
    _admin: AdminUser,
    Json(request): Json<CreateAuctionRequest>,
) -> Result<Json<Uuid>, WebshellError> {
    let auction_id = Uuid::new_v4();
    let event = AuctionCreated {
        auction_id,
        title: request.title,
        description: request.description,
        minimum_price: request.minimum_price,
        closure_time: request.closure_time,
        is_published: Some(request.is_published),
    };
    let created = state
        .store
        .evaluate_auction(CreateAuction::new(event, OffsetDateTime::now_utc()))
        .await??;
    Ok(Json(created))
}

/// Updates the mutable fields of an auction. Closed auctions cannot be updated. The closure time is updated via a dedicated extension endpoint below.
#[utoipa::path(
    patch,
    path = "/api/auctions/{id}",
    tag = "Auction",
    params(("id" = Uuid, Path, description = "The auction to update")),
    request_body = UpdateAuctionRequest,
    responses(
        (status = 204, description = "The auction was updated"),
        (status = 400, description = "The auction does not exist or is closed", body = ProblemDetails),
    )
)]
pub async fn update_auction(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
    Json(request): Json<UpdateAuctionRequest>,
) -> Result<axum::http::StatusCode, WebshellError> {
    let event = AuctionUpdated {
        auction_id: id,
        title: request.title,
        description: request.description,
        minimum_price: request.minimum_price,
        is_published: request.is_published,
    };
    state
        .store
        .evaluate_auction(UpdateAuction::new(event))
        .await??;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Extends the closure time of an open auction. The new closure time must be later than the current one; the closure date can only be moved further out, never closer.
#[utoipa::path(
    post,
    path = "/api/auctions/{id}/extend-close",
    tag = "Auction",
    params(("id" = Uuid, Path, description = "The auction to extend")),
    request_body = ExtendCloseRequest,
    responses(
        (status = 204, description = "The closure time was extended"),
        (status = 400, description = "The closure time cannot be extended", body = ProblemDetails),
    )
)]
pub async fn extend_close(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
    Json(request): Json<ExtendCloseRequest>,
) -> Result<axum::http::StatusCode, WebshellError> {
    let event = AuctionCloseExtended {
        auction_id: id,
        new_closure_time: request.closure_time,
    };
    state
        .store
        .evaluate_auction(ExtendAuctionClose::new(event, OffsetDateTime::now_utc()))
        .await??;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Adds new images to an existing auction.
#[utoipa::path(
    post,
    path = "/api/auctions/{id}/images",
    tag = "Auction",
    params(("id" = Uuid, Path, description = "The auction to add the images to")),
    request_body(
        content = ImagesForm,
        content_type = "multipart/form-data",
    ),
    responses(
        (status = 204, description = "The images were added"),
        (status = 400, description = "The auction does not exist or is closed", body = ProblemDetails),
    )
)]
pub async fn upload_images(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
    mut multipart: Multipart,
) -> Result<axum::http::StatusCode, WebshellError> {
    let mut files = Vec::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|error| WebshellError::BadRequest(Some(error.body_text())))?
    {
        if field.name() == Some(IMAGE_FORM_FIELD) {
            let bytes = field
                .bytes()
                .await
                .map_err(|error| WebshellError::BadRequest(Some(error.body_text())))?;
            files.push(bytes);
        }
    }
    if files.is_empty() {
        return Err(WebshellError::BadRequest(Some("No files uploaded.".into())));
    }

    let mut image_refs = Vec::with_capacity(files.len());
    for bytes in &files {
        let hash = Sha256::digest(bytes);
        let mut source: &[u8] = bytes;
        let image_id = state.image_storage.store(IMAGE_AREA, &mut source).await?;
        image_refs.push(AuctionImageRef {
            id: image_id,
            file_path: image_id.to_string(),
            hash: uppercase_hex(&hash),
        });
    }

    // Every failure after the blobs were stored must clean them up first
    // (the C# equivalent throws from inside the try/catch of StoreAndAddImages);
    // a pool fault must not skip the rollback either.
    let result = match state
        .store
        .evaluate_auction(AddImages::new(AuctionImagesAdded {
            auction_id: id,
            images: image_refs.clone(),
        }))
        .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(rejection)) => Err(WebshellError::from(rejection)),
        Err(error) => Err(WebshellError::from(error)),
    };
    if result.is_err() {
        delete_stored_images(&state, &image_refs).await;
    }
    result.map(|()| axum::http::StatusCode::NO_CONTENT)
}

async fn delete_stored_images(state: &AppState, image_refs: &[AuctionImageRef]) {
    for image in image_refs {
        state.image_storage.delete(IMAGE_AREA, image.id).await;
    }
}

/// Removes an image from an auction.
#[utoipa::path(
    delete,
    path = "/api/auctions/{id}/images/{imageId}",
    tag = "Auction",
    params(
        ("id" = Uuid, Path, description = "The auction the image belongs to"),
        ("imageId" = Uuid, Path, description = "The image to remove"),
    ),
    responses(
        (status = 204, description = "The image was removed"),
        (status = 400, description = "The image does not belong to the auction", body = ProblemDetails),
    )
)]
pub async fn remove_image(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path((id, image_id)): Path<(Uuid, Uuid)>,
) -> Result<axum::http::StatusCode, WebshellError> {
    state
        .store
        .evaluate_auction(RemoveImages::new(AuctionImagesRemoved {
            auction_id: id,
            image_ids: vec![image_id],
        }))
        .await??;
    state.image_storage.delete(IMAGE_AREA, image_id).await;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Closes an auction permanently.
#[utoipa::path(
    post,
    path = "/api/auctions/{id}/close",
    tag = "Auction",
    params(("id" = Uuid, Path, description = "The auction to close")),
    responses(
        (status = 204, description = "The auction was closed"),
        (status = 400, description = "The auction does not exist or is already closed", body = ProblemDetails),
    )
)]
pub async fn close_auction(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<axum::http::StatusCode, WebshellError> {
    state
        .store
        .evaluate_auction(CloseAuction::new(
            AuctionClosed {
                auction_id: id,
                reason: AuctionCloseReason::Manual,
                winner_user_id: None,
                winning_price: None,
            },
            state.auction_config,
        ))
        .await??;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Cancels an open auction. The auction is closed permanently without a winner.
#[utoipa::path(
    post,
    path = "/api/auctions/{id}/cancel",
    tag = "Auction",
    params(("id" = Uuid, Path, description = "The auction to cancel")),
    responses(
        (status = 204, description = "The auction was cancelled"),
        (status = 400, description = "The auction does not exist or is already closed", body = ProblemDetails),
    )
)]
pub async fn cancel_auction(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<axum::http::StatusCode, WebshellError> {
    state
        .store
        .evaluate_auction(CancelAuction::new(AuctionCancelled { auction_id: id }))
        .await??;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Lists all auctions.
#[utoipa::path(
    get,
    path = "/api/auctions",
    tag = "Auction",
    responses(
        (status = 200, description = "The visible auctions", body = [AuctionSummaryDto]),
    )
)]
pub async fn list_auctions(
    State(state): State<AppState>,
    current: CurrentUser,
    session: Session,
) -> Result<Json<Vec<AuctionSummaryDto>>, WebshellError> {
    let admin = is_admin(&session_roles(&session).await);
    let ids = auction_ids(&state.store).await?;
    let mut summaries = Vec::new();
    for id in ids {
        let Some(summary) = get_summary(&state, id, Some(current.0)).await? else {
            continue;
        };
        if !admin && !summary.is_published {
            continue;
        }
        summaries.push(AuctionSummaryDto::from(summary));
    }
    Ok(Json(summaries))
}

/// Returns a single auction by id.
#[utoipa::path(
    get,
    path = "/api/auctions/{id}",
    tag = "Auction",
    params(("id" = Uuid, Path, description = "The auction to return")),
    responses(
        (status = 200, description = "The auction", body = AuctionSummaryDto),
        (status = 404, description = "The auction does not exist or is not published", body = ProblemDetails),
    )
)]
pub async fn get_auction(
    State(state): State<AppState>,
    current: CurrentUser,
    session: Session,
    Path(id): Path<Uuid>,
) -> Result<Json<AuctionSummaryDto>, WebshellError> {
    let summary = get_summary(&state, id, Some(current.0))
        .await?
        .ok_or(WebshellError::NotFound(None))?;
    if !is_admin(&session_roles(&session).await) && !summary.is_published {
        return Err(WebshellError::NotFound(None));
    }
    Ok(Json(AuctionSummaryDto::from(summary)))
}

/// Places a maximum bid on an auction and returns the resulting bid state.
#[utoipa::path(
    post,
    path = "/api/auctions/{id}/bid",
    tag = "Auction",
    params(("id" = Uuid, Path, description = "The auction to bid on")),
    request_body = BidRequest,
    responses(
        (status = 200, description = "The resulting bid state", body = BidResultDto),
        (status = 400, description = "The bid violates an invariant", body = ProblemDetails),
        (status = 404, description = "The auction does not exist or is not published", body = ProblemDetails),
    )
)]
pub async fn place_bid(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<Uuid>,
    Json(request): Json<BidRequest>,
) -> Result<Json<BidResultDto>, WebshellError> {
    let result = state
        .store
        .evaluate_auction(PlaceBid::new(
            BidPlaced {
                auction_id: id,
                bidder_id: current.0,
                maximum_amount: request.maximum_amount,
                timestamp: OffsetDateTime::now_utc(),
            },
            state.auction_config,
        ))
        .await??;
    Ok(Json(BidResultDto::from(result)))
}

/// Serves an auction image by id. The image must belong to the auction in the URL; images of unpublished auctions are only visible to admins.
#[utoipa::path(
    get,
    path = "/api/auctions/{auctionId}/images/{imageId}",
    tag = "Auction",
    params(
        ("auctionId" = Uuid, Path, description = "The auction the image belongs to"),
        ("imageId" = Uuid, Path, description = "The image to serve"),
    ),
    responses(
        (status = 200, description = "The image bytes"),
        (status = 404, description = "The auction or image does not exist or is not visible", body = ProblemDetails),
    )
)]
pub async fn serve_image(
    State(state): State<AppState>,
    _current: CurrentUser,
    session: Session,
    Path((auction_id, image_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, WebshellError> {
    let auction_state = get_state(&state, auction_id).await?;
    if auction_state.auction_id == Uuid::nil() {
        return Err(WebshellError::NotFound(None));
    }
    if !is_admin(&session_roles(&session).await) && !auction_state.is_published {
        return Err(WebshellError::NotFound(None));
    }
    if !auction_state
        .images
        .iter()
        .any(|image| image.id == image_id)
    {
        return Err(WebshellError::NotFound(None));
    }
    serve_blob(state.image_storage.as_ref(), IMAGE_AREA, image_id).await
}

/// Serves a profile picture by id.
#[utoipa::path(
    get,
    path = "/api/profilepictures/{id}",
    tag = "ProfilePicture",
    params(("id" = Uuid, Path, description = "The profile picture to serve")),
    responses(
        (status = 200, description = "The picture bytes"),
        (status = 404, description = "The picture does not exist", body = ProblemDetails),
    )
)]
pub async fn profile_picture(
    State(state): State<AppState>,
    _current: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, WebshellError> {
    serve_blob(state.image_storage.as_ref(), PROFILE_PICTURE_AREA, id).await
}

async fn get_summary(
    state: &AppState,
    id: Uuid,
    viewer_id: Option<Uuid>,
) -> Result<Option<AuctionSummary>, WebshellError> {
    state.store.auction_summary(id, viewer_id).await
}

async fn get_state(
    state: &AppState,
    auction_id: Uuid,
) -> Result<appcore::state::AuctionState, WebshellError> {
    state.store.auction_state(auction_id).await
}

async fn auction_ids(store: &StoreHandle) -> Result<Vec<Uuid>, WebshellError> {
    let events = store.read_events_of_type("AuctionCreated").await?;
    Ok(auction_ids_from_events(&events))
}

fn auction_ids_from_events(events: &[StoredEvent]) -> Vec<Uuid> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for event in events.iter().take(LIST_LIMIT as usize) {
        let Ok(DecodedEvent::AuctionCreated(created)) = decode(&event.event_type, &event.payload)
        else {
            continue;
        };
        if seen.insert(created.auction_id) {
            ids.push(created.auction_id);
        }
    }
    ids
}

async fn serve_blob(
    storage: &dyn crate::image_storage::ImageStorage,
    area: &str,
    id: Uuid,
) -> Result<Response, WebshellError> {
    let Some(path) = storage.resolve_path(area, id) else {
        return Err(WebshellError::NotFound(None));
    };
    let bytes = tokio::fs::read(&path).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, CACHE_CONTROL),
        ],
        bytes,
    )
        .into_response())
}

fn uppercase_hex(hash: &[u8]) -> String {
    hash.iter().map(|byte| format!("{byte:02X}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_storage::{FsImageStorage, ImageStorage};
    use std::str::FromStr;

    #[test]
    fn uppercase_hex_matches_convert_to_hex_string() {
        let empty = Sha256::digest(b"");
        assert_eq!(
            uppercase_hex(&empty),
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
        let bytes = Sha256::digest(b"mercury");
        assert_eq!(uppercase_hex(&bytes).len(), 64);
        assert_eq!(uppercase_hex(&bytes), uppercase_hex(&bytes).to_uppercase());
    }

    #[test]
    fn create_auction_request_parses_the_camel_case_json_body() {
        let request: CreateAuctionRequest = serde_json::from_str(
            r#"{"title":"Lot","description":"Fine","minimumPrice":12.5,
                "closureTime":"2027-01-01T00:00:00Z","isPublished":true}"#,
        )
        .unwrap();
        assert_eq!(request.title, "Lot");
        assert_eq!(request.minimum_price, Decimal::from_str("12.5").unwrap());
        assert!(request.is_published);
        assert_eq!(request.closure_time.unix_timestamp(), 1798761600);
    }

    #[test]
    fn update_auction_request_accepts_partial_fields() {
        let request: UpdateAuctionRequest =
            serde_json::from_str(r#"{"isPublished":false}"#).unwrap();
        assert_eq!(request.title, None);
        assert_eq!(request.minimum_price, None);
        assert_eq!(request.is_published, Some(false));
    }

    #[test]
    fn decimal_dto_fields_serialize_as_json_numbers() {
        let summary = AuctionSummary {
            id: Uuid::nil(),
            title: "Lot".into(),
            description: "Fine".into(),
            minimum_price: Decimal::from_str("12.50").unwrap(),
            closure_time: OffsetDateTime::UNIX_EPOCH,
            is_closed: false,
            is_cancelled: false,
            is_published: true,
            image_urls: vec!["/api/auctions/x/images/y".into()],
            current_bid: None,
            my_highest: Some(Decimal::from_str("3.10").unwrap()),
            is_highest_bidder: false,
        };
        let json = serde_json::to_value(AuctionSummaryDto::from(summary)).unwrap();
        assert_eq!(json["minimumPrice"], serde_json::json!(12.5));
        assert_eq!(json["myHighest"], serde_json::json!(3.1));
        assert_eq!(json["currentBid"], serde_json::Value::Null);
        assert_eq!(json["id"], serde_json::json!(Uuid::nil().to_string()));
    }

    #[test]
    fn bid_result_dto_serializes_decimals_as_json_numbers() {
        let result = BidResult {
            current_bid: Decimal::from_str("10.00").unwrap(),
            my_highest: Some(Decimal::from_str("11.00").unwrap()),
            is_highest_bidder: true,
        };
        let json = serde_json::to_value(BidResultDto::from(result)).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "currentBid": 10.0,
                "myHighest": 11.0,
                "isHighestBidder": true,
            })
        );
    }

    #[tokio::test]
    async fn serve_blob_sets_the_content_type_and_cache_control() {
        let base = std::env::temp_dir().join(format!(
            "webshell-serve-blob-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock should not go backwards")
                .as_nanos()
        ));
        let storage = FsImageStorage::new(base.clone());
        let mut source: &[u8] = b"blob-bytes";
        let id = storage
            .store(PROFILE_PICTURE_AREA, &mut source)
            .await
            .unwrap();

        let response = serve_blob(&storage, PROFILE_PICTURE_AREA, id)
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, max-age=86400"
        );
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"blob-bytes");

        let missing = serve_blob(&storage, PROFILE_PICTURE_AREA, Uuid::nil())
            .await
            .unwrap_err();
        assert!(matches!(missing, WebshellError::NotFound(None)));

        storage.delete(PROFILE_PICTURE_AREA, id).await;
        tokio::fs::remove_dir_all(&base).await.unwrap();
    }

    fn created_auction_event(auction_id: Uuid) -> StoredEvent {
        StoredEvent {
            sequence_id: 0,
            insertion_time: OffsetDateTime::UNIX_EPOCH,
            event_type: "AuctionCreated".to_string(),
            payload: serde_json::to_string(&AuctionCreated {
                auction_id,
                title: "Lot".into(),
                description: "Fine".into(),
                minimum_price: Decimal::from_str("1.00").unwrap(),
                closure_time: OffsetDateTime::UNIX_EPOCH,
                is_published: Some(true),
            })
            .unwrap(),
        }
    }

    #[test]
    fn dedups_first_occurrence_in_scan_order() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let events = vec![
            created_auction_event(a),
            created_auction_event(b),
            created_auction_event(a),
        ];
        assert_eq!(auction_ids_from_events(&events), vec![a, b]);
    }

    #[test]
    fn skips_malformed_and_unrelated_payloads() {
        let a = Uuid::from_u128(3);
        let mut malformed = created_auction_event(a);
        malformed.payload = "not-json".into();
        let unrelated = StoredEvent {
            sequence_id: 1,
            insertion_time: OffsetDateTime::UNIX_EPOCH,
            event_type: "AuctionUpdated".to_string(),
            payload: serde_json::to_string(&AuctionUpdated {
                auction_id: a,
                title: Some("Changed".into()),
                description: None,
                minimum_price: None,
                is_published: Some(true),
            })
            .unwrap(),
        };
        let valid = created_auction_event(a);
        assert_eq!(
            auction_ids_from_events(&[malformed, unrelated, valid]),
            vec![a]
        );
    }

    #[test]
    fn empty_input_yields_no_ids() {
        assert!(auction_ids_from_events(&[]).is_empty());
    }

    #[test]
    fn listing_is_bounded_at_list_limit() {
        let events: Vec<StoredEvent> = (0..LIST_LIMIT + 10)
            .map(|sequence_id| created_auction_event(Uuid::from_u128(sequence_id as u128)))
            .collect();
        assert_eq!(auction_ids_from_events(&events).len(), LIST_LIMIT as usize);
    }
}
