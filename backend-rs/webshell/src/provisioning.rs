use std::sync::{Arc, Mutex};

use appcore::evaluators::ProvisionUserInput;
use async_trait::async_trait;
use uuid::Uuid;

use crate::claims::Claims;
use crate::error::WebshellError;
use crate::image_storage::ImageStorage;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProvisionedClaims {
    pub local_userid: Uuid,
    pub roles: Vec<String>,
}

#[async_trait]
pub trait UserProvisioner: Send + Sync {
    async fn build_input(
        &self,
        claims: &Claims,
        access_token: Option<&str>,
    ) -> Result<ProvisionUserInput, WebshellError>;

    fn apply_claims(&self, provisioned: &mut ProvisionedClaims, input: &ProvisionUserInput);

    async fn rollback_pending_writes(&self) {}
}

const ROLE_ADMIN: &str = "role.admin";
const ROLE_ADMIN_VALUE: &str = "Admin";
pub const ZITADEL_ROLES_CLAIM: &str = "urn:zitadel:iam:org:project:roles";

// sub/name/email are mandated by the OIDC layer; a missing claim means the
// claim snapshot was built wrong, which the C# provisioner surfaces as an
// unhandled exception (a 500), hence Internal rather than BadRequest.
fn read_core(claims: &Claims) -> Result<ProvisionUserInput, WebshellError> {
    let subject = claims
        .first("sub")
        .ok_or_else(|| WebshellError::Internal(Some("sub not found".into())))?;
    let name = claims
        .first("name")
        .ok_or_else(|| WebshellError::Internal(Some("name not found".into())))?;
    let email = claims
        .first("email")
        .ok_or_else(|| WebshellError::Internal(Some("email not found".into())))?;

    Ok(ProvisionUserInput {
        existing_user_id: None,
        issuer: claims.issuer.clone(),
        subject: subject.to_string(),
        name: name.to_string(),
        email: Some(email.to_string()),
        profile_picture_url: None,
        role: None,
    })
}

pub struct GenericUserProvisioner;

#[async_trait]
impl UserProvisioner for GenericUserProvisioner {
    async fn build_input(
        &self,
        claims: &Claims,
        _access_token: Option<&str>,
    ) -> Result<ProvisionUserInput, WebshellError> {
        let mut input = read_core(claims)?;
        input.role = read_role_claims(claims)
            .iter()
            .any(|role| role.as_str() == ROLE_ADMIN)
            .then(|| ROLE_ADMIN_VALUE.to_string());
        Ok(input)
    }

    fn apply_claims(&self, provisioned: &mut ProvisionedClaims, input: &ProvisionUserInput) {
        if let Some(role) = &input.role {
            provisioned.roles = vec![role.clone()];
        }
    }
}

// Providers emit the role list in the 'roles' claim in different shapes:
// multiple same-type claims (the usual case with MapInboundClaims=false), a
// single claim holding a JSON array, or a single claim holding space-delimited
// values (the OIDC handler flattening). Accept all three.
fn read_role_claims(claims: &Claims) -> Vec<String> {
    let values = claims.all("roles");
    if values.len() == 1 {
        let single = &values[0];
        if single.starts_with('[')
            && let Ok(parsed) = serde_json::from_str::<Vec<String>>(single)
        {
            return parsed;
        }
        if single.contains(' ') {
            return single
                .split(' ')
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    values.to_vec()
}

pub struct ZitadelUserProvisioner;

#[async_trait]
impl UserProvisioner for ZitadelUserProvisioner {
    async fn build_input(
        &self,
        claims: &Claims,
        _access_token: Option<&str>,
    ) -> Result<ProvisionUserInput, WebshellError> {
        let mut input = read_core(claims)?;
        input.profile_picture_url = claims.first("picture").map(str::to_string);
        input.role = read_project_roles(claims)?
            .is_some_and(|roles| roles.contains_key(ROLE_ADMIN))
            .then(|| ROLE_ADMIN_VALUE.to_string());
        Ok(input)
    }

    fn apply_claims(&self, provisioned: &mut ProvisionedClaims, input: &ProvisionUserInput) {
        if let Some(role) = &input.role {
            provisioned.roles = vec![role.clone()];
        }
    }
}

// The C# provisioner lets a malformed roles claim throw (surfacing as a 500);
// `Option` keeps the JSON-null dict of the C# Dictionary parse a "no roles".
fn read_project_roles(
    claims: &Claims,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>, WebshellError> {
    match claims.first(ZITADEL_ROLES_CLAIM) {
        None => Ok(None),
        Some(json) => serde_json::from_str(json).map_err(|_| {
            WebshellError::Internal(Some(format!(
                "claim '{ZITADEL_ROLES_CLAIM}' is not valid JSON"
            )))
        }),
    }
}

const GRAPH_PHOTO_URL: &str = "https://graph.microsoft.com/v1.0/me/photo/$value";
const PROFILE_PICTURE_AREA: &str = "users";

pub struct EntraUserProvisioner {
    generic: GenericUserProvisioner,
    image_storage: Arc<dyn ImageStorage>,
    http: reqwest::Client,
    pending_picture_id: Mutex<Option<Uuid>>,
}

impl EntraUserProvisioner {
    pub fn new(
        generic: GenericUserProvisioner,
        image_storage: Arc<dyn ImageStorage>,
        http: reqwest::Client,
    ) -> Self {
        Self {
            generic,
            image_storage,
            http,
            pending_picture_id: Mutex::new(None),
        }
    }

    async fn store_profile_picture(
        &self,
        access_token: &str,
    ) -> Result<Option<Uuid>, WebshellError> {
        let response = self
            .http
            .get(GRAPH_PHOTO_URL)
            .bearer_auth(access_token)
            .send()
            .await?;
        if !response.status().is_success() {
            return Ok(None);
        }
        let body = response.bytes().await?;
        Ok(Some(self.stage_picture(body.as_ref()).await?))
    }

    async fn stage_picture(&self, body: &[u8]) -> Result<Uuid, WebshellError> {
        let mut source = body;
        let id = self
            .image_storage
            .store(PROFILE_PICTURE_AREA, &mut source)
            .await?;
        *self.pending_picture_id.lock().unwrap() = Some(id);
        Ok(id)
    }
}

#[async_trait]
impl UserProvisioner for EntraUserProvisioner {
    async fn build_input(
        &self,
        claims: &Claims,
        access_token: Option<&str>,
    ) -> Result<ProvisionUserInput, WebshellError> {
        let mut input = self.generic.build_input(claims, access_token).await?;

        let mut picture_url = None;
        if let Some(access_token) = access_token
            && let Some(stored_id) = self.store_profile_picture(access_token).await?
        {
            picture_url = Some(format!("/api/profilepictures/{stored_id}"));
        }
        input.profile_picture_url = picture_url;

        Ok(input)
    }

    fn apply_claims(&self, provisioned: &mut ProvisionedClaims, input: &ProvisionUserInput) {
        self.generic.apply_claims(provisioned, input);
    }

    async fn rollback_pending_writes(&self) {
        let pending = *self.pending_picture_id.lock().unwrap();
        if let Some(id) = pending {
            self.image_storage.delete(PROFILE_PICTURE_AREA, id).await;
            // Unlike the per-request C# provisioner, this instance is shared
            // across requests, so the staged id is cleared to keep the
            // rollback idempotent.
            *self.pending_picture_id.lock().unwrap() = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use tokio::io::AsyncRead;

    fn claims(entries: &[(&str, &str)]) -> Claims {
        let mut claims = Claims::new("https://issuer.example");
        for (r#type, value) in entries {
            claims.add(*r#type, *value);
        }
        claims
    }

    fn input_with_role(role: Option<&str>) -> ProvisionUserInput {
        ProvisionUserInput {
            existing_user_id: None,
            issuer: String::new(),
            subject: String::new(),
            name: String::new(),
            email: None,
            profile_picture_url: None,
            role: role.map(str::to_string),
        }
    }

    #[derive(Default)]
    struct RecordingImageStorage {
        deleted: Mutex<Vec<(String, Uuid)>>,
    }

    #[async_trait]
    impl ImageStorage for RecordingImageStorage {
        async fn store(
            &self,
            _area: &str,
            _source: &mut (dyn AsyncRead + Unpin + Send),
        ) -> Result<Uuid, WebshellError> {
            Ok(Uuid::new_v4())
        }

        fn resolve_path(&self, _area: &str, _id: Uuid) -> Option<PathBuf> {
            None
        }

        async fn delete(&self, area: &str, id: Uuid) {
            self.deleted.lock().unwrap().push((area.to_string(), id));
        }
    }

    fn entra(storage: Arc<RecordingImageStorage>) -> EntraUserProvisioner {
        EntraUserProvisioner::new(GenericUserProvisioner, storage, reqwest::Client::new())
    }

    #[tokio::test]
    async fn generic_builds_admin_role_from_multi_valued_roles_claims() {
        let input = GenericUserProvisioner
            .build_input(
                &claims(&[
                    ("sub", "subject-1"),
                    ("name", "Ada"),
                    ("email", "ada@example.com"),
                    ("roles", "role.user"),
                    ("roles", "role.admin"),
                ]),
                None,
            )
            .await
            .unwrap();
        assert_eq!(input.issuer, "https://issuer.example");
        assert_eq!(input.subject, "subject-1");
        assert_eq!(input.name, "Ada");
        assert_eq!(input.email.as_deref(), Some("ada@example.com"));
        assert_eq!(input.profile_picture_url, None);
        assert_eq!(input.role.as_deref(), Some("Admin"));
    }

    #[tokio::test]
    async fn generic_accepts_a_json_array_roles_claim() {
        let input = GenericUserProvisioner
            .build_input(
                &claims(&[
                    ("sub", "s"),
                    ("name", "n"),
                    ("email", "e"),
                    ("roles", r#"["role.admin", "role.user"]"#),
                ]),
                None,
            )
            .await
            .unwrap();
        assert_eq!(input.role.as_deref(), Some("Admin"));
    }

    #[tokio::test]
    async fn generic_accepts_a_space_delimited_roles_claim() {
        let input = GenericUserProvisioner
            .build_input(
                &claims(&[
                    ("sub", "s"),
                    ("name", "n"),
                    ("email", "e"),
                    ("roles", "role.user role.admin"),
                ]),
                None,
            )
            .await
            .unwrap();
        assert_eq!(input.role.as_deref(), Some("Admin"));
    }

    #[tokio::test]
    async fn generic_grants_no_admin_role_without_role_admin() {
        for roles in ["", "role.user", r#"["role.user"]"#, "role.user role.guest"] {
            let input = GenericUserProvisioner
                .build_input(
                    &claims(&[
                        ("sub", "s"),
                        ("name", "n"),
                        ("email", "e"),
                        ("roles", roles),
                    ]),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(input.role, None, "roles = {roles}");
        }
    }

    #[tokio::test]
    async fn generic_falls_back_to_space_delimited_when_the_json_array_is_malformed() {
        let input = GenericUserProvisioner
            .build_input(
                &claims(&[
                    ("sub", "s"),
                    ("name", "n"),
                    ("email", "e"),
                    ("roles", "[role.admin role.user"),
                ]),
                None,
            )
            .await
            .unwrap();
        assert_eq!(input.role, None);
    }

    #[test]
    fn apply_claims_stamps_the_role_only_when_present() {
        let provisioner = GenericUserProvisioner;

        let mut provisioned = ProvisionedClaims::default();
        provisioner.apply_claims(&mut provisioned, &input_with_role(Some("Admin")));
        assert_eq!(provisioned.roles, ["Admin"]);

        let mut provisioned = ProvisionedClaims::default();
        provisioner.apply_claims(&mut provisioned, &input_with_role(None));
        assert!(provisioned.roles.is_empty());
    }

    #[tokio::test]
    async fn zitadel_builds_admin_from_the_project_roles_dict() {
        let input = ZitadelUserProvisioner
            .build_input(
                &claims(&[
                    ("sub", "s"),
                    ("name", "n"),
                    ("email", "e"),
                    ("picture", "https://pic.example/avatar.png"),
                    (
                        ZITADEL_ROLES_CLAIM,
                        r#"{"role.admin": {}, "role.user": {}}"#,
                    ),
                ]),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            input.profile_picture_url.as_deref(),
            Some("https://pic.example/avatar.png")
        );
        assert_eq!(input.role.as_deref(), Some("Admin"));
    }

    #[tokio::test]
    async fn zitadel_grants_no_admin_role_without_role_admin() {
        for roles_json in [r#"{"role.user": {}}"#, "null"] {
            let input = ZitadelUserProvisioner
                .build_input(
                    &claims(&[
                        ("sub", "s"),
                        ("name", "n"),
                        ("email", "e"),
                        (ZITADEL_ROLES_CLAIM, roles_json),
                    ]),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(input.role, None, "roles = {roles_json}");
            assert_eq!(input.profile_picture_url, None);
        }

        let input = ZitadelUserProvisioner
            .build_input(
                &claims(&[("sub", "s"), ("name", "n"), ("email", "e")]),
                None,
            )
            .await
            .unwrap();
        assert_eq!(input.role, None);
    }

    #[tokio::test]
    async fn zitadel_rejects_a_malformed_roles_claim() {
        let error = ZitadelUserProvisioner
            .build_input(
                &claims(&[
                    ("sub", "s"),
                    ("name", "n"),
                    ("email", "e"),
                    (ZITADEL_ROLES_CLAIM, "not-json"),
                ]),
                None,
            )
            .await
            .err()
            .expect("build_input should reject a malformed roles claim");
        assert!(matches!(error, WebshellError::Internal(_)));
    }

    #[tokio::test]
    async fn entra_without_access_token_delegates_to_generic() {
        let provisioner = entra(Arc::new(RecordingImageStorage::default()));
        let input = provisioner
            .build_input(
                &claims(&[
                    ("sub", "s"),
                    ("name", "n"),
                    ("email", "e"),
                    ("picture", "https://pic.example/avatar.png"),
                    ("roles", "role.admin"),
                ]),
                None,
            )
            .await
            .unwrap();
        assert_eq!(input.role.as_deref(), Some("Admin"));
        assert_eq!(input.profile_picture_url, None);
    }

    #[tokio::test]
    async fn entra_rollback_deletes_a_staged_blob_only_once() {
        let storage = Arc::new(RecordingImageStorage::default());
        let provisioner = entra(storage.clone());

        let id = provisioner.stage_picture(b"photo-bytes").await.unwrap();
        assert_eq!(provisioner.pending_picture_id.lock().unwrap().unwrap(), id);

        provisioner.rollback_pending_writes().await;
        assert_eq!(
            *storage.deleted.lock().unwrap(),
            vec![(PROFILE_PICTURE_AREA.to_string(), id)]
        );

        provisioner.rollback_pending_writes().await;
        assert_eq!(
            *storage.deleted.lock().unwrap(),
            vec![(PROFILE_PICTURE_AREA.to_string(), id)]
        );
    }
}
