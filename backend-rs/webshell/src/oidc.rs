use appcore::evaluators::ProvisionUser;
use appcore::state::UserState;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreErrorResponseType, CoreGenderClaim, CoreJsonWebKey,
    CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm, CoreResponseType,
    CoreRevocableToken, CoreRevocationErrorResponse, CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::url::Url;
use openidconnect::{
    AdditionalClaims, AuthenticationFlow, AuthorizationCode, Client, ClientId, ClientSecret,
    CsrfToken, EmptyExtraTokenFields, EndSessionUrl, IdTokenClaims, IdTokenFields, IssuerUrl,
    LocalizedClaim, LogoutRequest, Nonce, OAuth2TokenResponse, PostLogoutRedirectUrl,
    ProviderMetadataWithLogout, RedirectUrl, Scope, StandardErrorResponse, StandardTokenResponse,
    SubjectIdentifier, TokenResponse, UserInfoClaims,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::{challenge, forwarded_base_url, is_local_url, redirect_to, session_roles};
use crate::claims::Claims;
use crate::config::OidcConfig;
use crate::error::WebshellError;
use crate::provisioning::{ProvisionedClaims, ZITADEL_ROLES_CLAIM};
use crate::session;
use crate::state::AppState;

// The role and Zitadel project-role claims are non-standard; both the ID
// token and the userinfo response are parsed with these additional claims so
// the snapshot mirrors the C# principal, which is built from both sources.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OidcExtraClaims {
    #[serde(default)]
    pub roles: Option<RoleValues>,
    #[serde(rename = "urn:zitadel:iam:org:project:roles", default)]
    pub zitadel_roles: Option<serde_json::Value>,
}

impl AdditionalClaims for OidcExtraClaims {}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoleValues(Vec<String>);

impl RoleValues {
    pub fn values(&self) -> &[String] {
        &self.0
    }
}

// The C# principal flattens a JSON claim into one claim per value (a string
// yields a single claim, an array one claim per element, scalars their
// string form); containers keep their JSON text.
impl<'de> Deserialize<'de> for RoleValues {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let values = match raw {
            serde_json::Value::Array(items) => items
                .into_iter()
                .filter_map(claim_value_to_string)
                .collect(),
            value => claim_value_to_string(value).into_iter().collect(),
        };
        Ok(Self(values))
    }
}

impl Serialize for RoleValues {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.collect_seq(&self.0)
    }
}

fn claim_value_to_string(value: serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(value) => Some(value),
        serde_json::Value::Number(value) => Some(value.to_string()),
        serde_json::Value::Bool(value) => Some(value.to_string()),
        other => serde_json::to_string(&other).ok(),
    }
}

pub type OidcTokenResponse = StandardTokenResponse<
    IdTokenFields<
        OidcExtraClaims,
        EmptyExtraTokenFields,
        CoreGenderClaim,
        CoreJweContentEncryptionAlgorithm,
        CoreJwsSigningAlgorithm,
    >,
    CoreTokenType,
>;

pub type OidcClient<
    HasAuthUrl = openidconnect::EndpointNotSet,
    HasDeviceAuthUrl = openidconnect::EndpointNotSet,
    HasIntrospectionUrl = openidconnect::EndpointNotSet,
    HasRevocationUrl = openidconnect::EndpointNotSet,
    HasTokenUrl = openidconnect::EndpointNotSet,
    HasUserInfoUrl = openidconnect::EndpointNotSet,
> = Client<
    OidcExtraClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    OidcTokenResponse,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    HasAuthUrl,
    HasDeviceAuthUrl,
    HasIntrospectionUrl,
    HasRevocationUrl,
    HasTokenUrl,
    HasUserInfoUrl,
>;

pub type DiscoveredOidcClient = OidcClient<
    openidconnect::EndpointSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointSet,
    openidconnect::EndpointSet,
>;

pub async fn discover(
    config: &OidcConfig,
    http: &reqwest::Client,
) -> Result<(DiscoveredOidcClient, Option<EndSessionUrl>), String> {
    let issuer_url = IssuerUrl::new(config.authority_url.clone()).map_err(|error| {
        format!("MERCURY_OIDC_AUTHORITY_URL is not a valid issuer URL: {error}.")
    })?;

    let metadata = ProviderMetadataWithLogout::discover_async(issuer_url, http)
        .await
        .map_err(|error| {
            format!(
                "failed to fetch the OIDC discovery document from {}: {error}",
                config.authority_url
            )
        })?;

    let end_session_endpoint = metadata.additional_metadata().end_session_endpoint.clone();
    let token_endpoint = metadata
        .token_endpoint()
        .cloned()
        .ok_or_else(|| "the OIDC provider does not advertise a token endpoint.".to_string())?;
    let userinfo_endpoint = metadata
        .userinfo_endpoint()
        .cloned()
        .ok_or_else(|| "the OIDC provider does not advertise a userinfo endpoint.".to_string())?;

    let client = OidcClient::new(
        ClientId::new(config.client_id.clone()),
        metadata.issuer().clone(),
        metadata.jwks().clone(),
    )
    .set_client_secret(ClientSecret::new(config.client_secret.clone()))
    .set_auth_uri(metadata.authorization_endpoint().clone())
    .set_token_uri(token_endpoint)
    .set_user_info_url(userinfo_endpoint)
    .set_redirect_uri(
        RedirectUrl::new("http://localhost/api/signin-oidc".to_string())
            .map_err(|error| format!("failed to build the initial redirect URL: {error}"))?,
    );

    Ok((client, end_session_endpoint))
}

fn redirected_client(
    state: &AppState,
    parts: &Parts,
) -> Result<DiscoveredOidcClient, WebshellError> {
    let base_url = forwarded_base_url(parts, &state.config);
    let redirect_url = RedirectUrl::new(format!("{base_url}/api/signin-oidc"))
        .map_err(|error| WebshellError::Internal(Some(error.to_string())))?;
    Ok(state.oidc.as_ref().clone().set_redirect_uri(redirect_url))
}

pub fn build_authorize_url(
    client: &DiscoveredOidcClient,
    base_url: &str,
) -> Result<(Url, CsrfToken, Nonce), WebshellError> {
    let redirect_url = RedirectUrl::new(format!("{base_url}/api/signin-oidc"))
        .map_err(|error| WebshellError::Internal(Some(error.to_string())))?;
    let (url, csrf_state, nonce) = client
        .clone()
        .set_redirect_uri(redirect_url)
        .authorize_url(
            AuthenticationFlow::<CoreResponseType>::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("profile".to_string()))
        .add_scope(Scope::new("email".to_string()))
        .url();
    Ok((url, csrf_state, nonce))
}

fn push_extra(claims: &mut Claims, extra: &OidcExtraClaims) {
    for role in extra.roles.as_ref().map(RoleValues::values).unwrap_or(&[]) {
        claims.add("roles", role);
    }
    if let Some(roles_dict) = &extra.zitadel_roles
        && !roles_dict.is_null()
        && let Some(json) = serde_json::to_string(roles_dict).ok()
    {
        claims.add(ZITADEL_ROLES_CLAIM, json);
    }
}

fn push_common(
    claims: &mut Claims,
    subject: &SubjectIdentifier,
    name: Option<&LocalizedClaim<openidconnect::EndUserName>>,
    email: Option<&openidconnect::EndUserEmail>,
    picture: Option<&LocalizedClaim<openidconnect::EndUserPictureUrl>>,
    extra: &OidcExtraClaims,
) {
    claims.add("sub", subject.as_str());
    if let Some(name) = name.and_then(|name| name.get(None)) {
        claims.add("name", name.as_str());
    }
    if let Some(email) = email {
        claims.add("email", email.as_str());
    }
    if let Some(picture) = picture.and_then(|picture| picture.get(None)) {
        claims.add("picture", picture.as_str());
    }
    push_extra(claims, extra);
}

fn push_id_token_claims(
    claims: &mut Claims,
    id_token_claims: &IdTokenClaims<OidcExtraClaims, CoreGenderClaim>,
) {
    push_common(
        claims,
        id_token_claims.subject(),
        id_token_claims.name(),
        id_token_claims.email(),
        id_token_claims.picture(),
        id_token_claims.additional_claims(),
    );
}

fn push_userinfo_claims(
    claims: &mut Claims,
    userinfo: &UserInfoClaims<OidcExtraClaims, CoreGenderClaim>,
) {
    push_common(
        claims,
        userinfo.subject(),
        userinfo.name(),
        userinfo.email(),
        userinfo.picture(),
        userinfo.additional_claims(),
    );
}

fn oidc_error(context: &str, error: &impl std::fmt::Display) -> WebshellError {
    WebshellError::Internal(Some(format!("{context}: {error}")))
}

fn session_error(error: &impl std::fmt::Display) -> WebshellError {
    WebshellError::Internal(Some(error.to_string()))
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
}

pub async fn signin_oidc(
    State(state): State<AppState>,
    session: session::Session,
    Query(query): Query<CallbackQuery>,
    parts: Parts,
) -> Result<Response, WebshellError> {
    let Some(code) = query.code else {
        return Err(WebshellError::BadRequest(None));
    };
    let Some(state_param) = query.state else {
        return Err(WebshellError::BadRequest(None));
    };
    let stored_csrf: Option<String> = session
        .get::<String>(session::CSRF_KEY)
        .await
        .map_err(|error| session_error(&error))?;
    if stored_csrf.as_deref() != Some(state_param.as_str()) {
        return Err(WebshellError::BadRequest(None));
    }
    let nonce: Option<String> = session
        .get::<String>(session::NONCE_KEY)
        .await
        .map_err(|error| session_error(&error))?;
    let Some(nonce) = nonce else {
        return Err(WebshellError::BadRequest(None));
    };

    let client = redirected_client(&state, &parts)?;
    let token_response = client
        .exchange_code(AuthorizationCode::new(code))
        .request_async(&state.http)
        .await
        .map_err(|error| oidc_error("the token exchange failed", &error))?;

    let id_token = token_response.id_token().ok_or_else(|| {
        WebshellError::Internal(Some(
            "the token response did not contain an ID token.".into(),
        ))
    })?;
    let nonce = Nonce::new(nonce);
    let id_token_claims = id_token
        .claims(&client.id_token_verifier(), &nonce)
        .map_err(|error| oidc_error("the ID token verification failed", &error))?;

    let userinfo = client
        .user_info(token_response.access_token().clone(), None)
        .request_async(&state.http)
        .await
        .map_err(|error| oidc_error("the userinfo request failed", &error))?;

    let mut claims = Claims::new(&state.config.oidc.authority_url);
    push_id_token_claims(&mut claims, id_token_claims);
    push_userinfo_claims(&mut claims, &userinfo);

    let input = state
        .provisioner
        .build_input(&claims, Some(token_response.access_token().secret()))
        .await?;

    let existing_user_id = state
        .store
        .user_id_by_oid_identity(&input.issuer, &input.subject)
        .await?;
    let mut input = input;
    input.existing_user_id = existing_user_id;

    let outcome = state
        .store
        .evaluate_event::<ProvisionUser, UserState>(ProvisionUser::new(input.clone()))
        .await
        .map_err(|eval_error| {
            let message = format!("{eval_error:?}");
            WebshellError::Internal(Some(message))
        });

    match outcome {
        Ok(Ok(result)) => {
            let mut provisioned = ProvisionedClaims {
                local_userid: result.user_id,
                roles: Vec::new(),
            };
            state.provisioner.apply_claims(&mut provisioned, &input);
            session::insert(
                &session,
                session::LOCAL_USERID_KEY,
                provisioned.local_userid,
            )
            .await?;
            session::insert(&session, session::ROLES_KEY, provisioned.roles).await?;
            session::remove(&session, session::CSRF_KEY).await?;
            session::remove(&session, session::NONCE_KEY).await?;
            let return_to: Option<String> = session
                .get::<String>(session::RETURN_TO_KEY)
                .await
                .map_err(|error| session_error(&error))?;
            session::remove(&session, session::RETURN_TO_KEY).await?;
            let return_to = return_to
                .filter(|return_to| is_local_url(return_to))
                .unwrap_or_else(|| "/".to_string());
            Ok(redirect_to(&return_to))
        }
        Ok(Err(violation)) => Err(violation.into()),
        Err(error) => {
            state.provisioner.rollback_pending_writes().await;
            Err(error)
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct LoginQuery {
    pub return_to: Option<String>,
}

pub async fn login(
    State(state): State<AppState>,
    session: session::Session,
    Query(query): Query<LoginQuery>,
    parts: Parts,
) -> Result<Response, WebshellError> {
    // A malformed or absent id counts as not signed in: the challenge flow
    // re-provisions and overwrites it.
    let local_userid: Option<Uuid> = session
        .get::<Uuid>(session::LOCAL_USERID_KEY)
        .await
        .ok()
        .flatten();
    let local_userid = match local_userid {
        Some(local_userid) => local_userid,
        None => {
            // The caller hands the post-login target in the query (the
            // frontend's auth hook always does); the challenge must return
            // to THAT, never to /api/login itself — a self-stamped target
            // would bounce the freshly signed-in browser right back here.
            // A foreign target is refused like the signed-in branch does.
            if let Some(return_to) = &query.return_to
                && !is_local_url(return_to)
            {
                return Err(WebshellError::BadRequest(Some(
                    "return_to must be a local URL.".into(),
                )));
            }
            return challenge(&session, &parts, &state, query.return_to).await;
        }
    };

    if let Some(return_to) = query.return_to {
        if !is_local_url(&return_to) {
            return Err(WebshellError::BadRequest(Some(
                "return_to must be a local URL.".into(),
            )));
        }
        return Ok(redirect_to(&return_to));
    }

    let mut grouped = serde_json::Map::new();
    grouped.insert(
        "local_userid".to_string(),
        serde_json::Value::Array(vec![serde_json::Value::String(local_userid.to_string())]),
    );
    let roles = session_roles(&session).await;
    if !roles.is_empty() {
        grouped.insert(
            "mercury.role".to_string(),
            serde_json::Value::Array(roles.into_iter().map(serde_json::Value::String).collect()),
        );
    }
    Ok(Json(serde_json::Value::Object(grouped)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct LogoutQuery {
    pub idp: Option<String>,
}

pub async fn logout(
    State(state): State<AppState>,
    session: session::Session,
    Query(query): Query<LogoutQuery>,
    parts: Parts,
) -> Result<Response, WebshellError> {
    let local_userid: Option<Uuid> = session
        .get::<Uuid>(session::LOCAL_USERID_KEY)
        .await
        .ok()
        .flatten();
    match local_userid {
        Some(_) => {}
        // An anonymous logout challenges with the request's own public
        // path (no caller target exists to forward).
        None => return challenge(&session, &parts, &state, None).await,
    }

    session
        .flush()
        .await
        .map_err(|error| session_error(&error))?;

    let idp_requested = query
        .idp
        .is_some_and(|value| value.eq_ignore_ascii_case("true") || value == "1");
    if idp_requested && let Some(end_session_endpoint) = &state.end_session {
        let base_url = forwarded_base_url(&parts, &state.config);
        let post_logout_redirect_uri = PostLogoutRedirectUrl::new(format!("{base_url}/signedout"))
            .map_err(|error| WebshellError::Internal(Some(error.to_string())))?;
        let end_session_url = LogoutRequest::from(end_session_endpoint.clone())
            .set_post_logout_redirect_uri(post_logout_redirect_uri)
            .http_get_url();
        return Ok(redirect_to(end_session_url.as_str()));
    }
    // The signed-out landing page exists client-side; the browser
    // navigates there on the redirect.
    Ok(redirect_to("/signedout"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidconnect::{AuthUrl, JsonWebKeySet, RedirectUrl, TokenUrl, UserInfoUrl};

    fn test_client() -> DiscoveredOidcClient {
        OidcClient::new(
            ClientId::new("client-id".to_string()),
            IssuerUrl::new("https://idp.example.com".to_string()).expect("issuer should parse"),
            JsonWebKeySet::new(Vec::new()),
        )
        .set_client_secret(ClientSecret::new("client-secret".to_string()))
        .set_auth_uri(
            AuthUrl::new("https://idp.example.com/authorize".to_string())
                .expect("auth url should parse"),
        )
        .set_token_uri(
            TokenUrl::new("https://idp.example.com/token".to_string())
                .expect("token url should parse"),
        )
        .set_user_info_url(
            UserInfoUrl::new("https://idp.example.com/userinfo".to_string())
                .expect("userinfo url should parse"),
        )
        .set_redirect_uri(
            RedirectUrl::new("http://localhost/api/signin-oidc".to_string())
                .expect("redirect url should parse"),
        )
    }

    #[test]
    fn authorize_url_carries_the_challenge_parameters() {
        let (url, _csrf, _nonce) = build_authorize_url(&test_client(), "https://backend.example")
            .expect("url should build");
        let url = url.to_string();
        assert!(
            url.starts_with("https://idp.example.com/authorize?"),
            "{url}"
        );
        assert!(url.contains("response_type=code"), "{url}");
        assert!(url.contains("client_id=client-id"), "{url}");
        assert!(
            url.contains("redirect_uri=https%3A%2F%2Fbackend.example%2Fapi%2Fsignin-oidc"),
            "{url}"
        );
        assert!(url.contains("scope=openid+profile+email"), "{url}");
        assert!(url.contains("state="), "{url}");
        assert!(url.contains("nonce="), "{url}");
    }

    #[test]
    fn extra_claims_accept_the_documented_roles_shapes() {
        let extra: OidcExtraClaims = serde_json::from_value(serde_json::json!({
            "roles": ["role.user", "role.admin"],
        }))
        .expect("array roles should parse");
        assert_eq!(
            extra.roles.expect("roles should be present").values(),
            ["role.user", "role.admin"]
        );

        let extra: OidcExtraClaims =
            serde_json::from_value(serde_json::json!({ "roles": "role.admin" }))
                .expect("string roles should parse");
        assert_eq!(
            extra.roles.expect("roles should be present").values(),
            ["role.admin"]
        );

        let extra: OidcExtraClaims =
            serde_json::from_value(serde_json::json!({})).expect("missing roles should parse");
        assert_eq!(extra.roles, None);

        let extra: OidcExtraClaims = serde_json::from_value(serde_json::json!({
            "roles": [1, true, "role.admin", {"nested": true}],
        }))
        .expect("mixed roles should parse");
        assert_eq!(
            extra.roles.expect("roles should be present").values(),
            ["1", "true", "role.admin", r#"{"nested":true}"#]
        );
    }

    #[test]
    fn extra_claims_carry_the_zitadel_roles_dict() {
        let extra: OidcExtraClaims = serde_json::from_value(serde_json::json!({
            "urn:zitadel:iam:org:project:roles": { "role.admin": {}, "role.user": {} },
        }))
        .expect("the dict claim should parse");
        let dict = extra.zitadel_roles.expect("dict should be present");
        assert!(dict.get("role.admin").is_some());
        assert_eq!(
            serde_json::to_string(&dict).unwrap(),
            r#"{"role.admin":{},"role.user":{}}"#
        );
    }
}
