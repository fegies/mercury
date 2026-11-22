use std::sync::Arc;

use appcore::config::AuctionConfig;
use deadpool_postgres::Pool;
use openidconnect::EndSessionUrl;

use crate::config::AppConfig;
use crate::image_storage::ImageStorage;
use crate::oidc::DiscoveredOidcClient;
use crate::provisioning::UserProvisioner;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub pool: Pool,
    pub oidc: Arc<DiscoveredOidcClient>,
    pub end_session: Option<EndSessionUrl>,
    pub http: reqwest::Client,
    pub provisioner: Arc<dyn UserProvisioner>,
    pub image_storage: Arc<dyn ImageStorage>,
    pub auction_config: AuctionConfig,
}
