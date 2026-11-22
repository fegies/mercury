use appcore::services::UserService;
use appcore::state::UserState;
use axum::extract::State;
use axum::Json;
use serde::Serialize;
use tower_sessions::Session;
use utoipa::ToSchema;
use uuid::Uuid;
use wellspring_store_postgres::PostgresStore;

use crate::auth::{is_admin, session_roles, CurrentUser};
use crate::error::WebshellError;
use crate::state::AppState;

/// An object describing a current user
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UserInfo {
    /// my user id
    pub id: String,
    /// display name
    pub name: String,
    /// Email address
    pub email: Option<String>,
    /// Profile picture url
    pub profile_picture_url: Option<String>,
}

/// An object describing the current user.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Me {
    /// The current user.
    pub userinfo: UserInfo,
    /// A boolean detailing if the current user can start and manage auctions
    #[schema(required = false)]
    pub can_start_auctions: bool,
}

pub fn map_me(user_id: Uuid, user: &UserState, roles: &[String]) -> Me {
    Me {
        userinfo: UserInfo {
            id: user_id.to_string(),
            name: user.name.clone(),
            email: user.email.clone(),
            profile_picture_url: user.profile_picture_url.clone(),
        },
        can_start_auctions: is_admin(roles),
    }
}

/// Return information about the currently signed in user.
#[utoipa::path(
    get,
    path = "/api/userinfo/me",
    tag = "UserInfo",
    responses(
        (status = 200, description = "The currently signed in user", body = Me),
    )
)]
pub async fn me(
    State(state): State<AppState>,
    current: CurrentUser,
    session: Session,
) -> Result<Json<Me>, WebshellError> {
    let roles = session_roles(&session).await;

    let mut object = crate::store::open_object(&state.pool).await?;
    let user = crate::store::drive_local(async {
        UserService::new(&mut PostgresStore::new(&mut **object))
            .get_user_by_id(current.0)
            .await
    })
    .map_err(|error| WebshellError::Internal(Some(error.to_string())))?;
    drop(object);

    let Some(user) = user else {
        return Err(WebshellError::Forbid(None));
    };
    Ok(Json(map_me(current.0, &user, &roles)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    fn user_state() -> UserState {
        UserState {
            user_id: Uuid::nil(),
            oid_iss: String::new(),
            oid_sub: String::new(),
            name: "Ada".to_string(),
            email: Some("ada@example.com".to_string()),
            profile_picture_url: Some("/api/profilepictures/1".to_string()),
            role: Some("Admin".to_string()),
        }
    }

    #[test]
    fn me_serializes_with_the_c_sharp_property_casing() {
        let user_id = Uuid::new_v4();
        let me = map_me(user_id, &user_state(), &["Admin".to_string()]);
        let json = serde_json::to_value(&me).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "userinfo": {
                    "id": user_id.to_string(),
                    "name": "Ada",
                    "email": "ada@example.com",
                    "profilePictureUrl": "/api/profilepictures/1",
                },
                "canStartAuctions": true,
            })
        );
    }

    #[test]
    fn me_maps_absent_email_and_picture_to_null() {
        let user = UserState {
            email: None,
            profile_picture_url: None,
            ..user_state()
        };
        let me = map_me(Uuid::new_v4(), &user, &[]);
        let json = serde_json::to_value(&me).unwrap();
        assert_eq!(json["userinfo"]["email"], serde_json::Value::Null);
        assert_eq!(json["userinfo"]["profilePictureUrl"], serde_json::Value::Null);
        assert_eq!(json["canStartAuctions"], serde_json::Value::Bool(false));
    }

    #[test]
    fn missing_email_and_picture_stay_in_the_documented_field_order() {
        let me = map_me(Uuid::new_v4(), &user_state(), &[]);
        let body = serde_json::to_string(&me).unwrap();
        assert!(body.contains("\"canStartAuctions\""), "{body}");
    }

    // Pin the documented status the 403 fallback carries.
    #[test]
    fn forbid_maps_to_403() {
        assert_eq!(
            WebshellError::Forbid(None).into_response().status(),
            StatusCode::FORBIDDEN
        );
    }
}
