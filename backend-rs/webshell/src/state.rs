use std::sync::Arc;

use appcore::config::AuctionConfig;
use openidconnect::EndSessionUrl;

use crate::bus::BusHandle;
use crate::config::AppConfig;
use crate::image_storage::ImageStorage;
use crate::oidc::DiscoveredOidcClient;
use crate::provisioning::UserProvisioner;
use crate::store::StoreHandle;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub store: StoreHandle,
    pub bus: BusHandle,
    pub oidc: Arc<DiscoveredOidcClient>,
    pub end_session: Option<EndSessionUrl>,
    pub http: reqwest::Client,
    pub provisioner: Arc<dyn UserProvisioner>,
    pub image_storage: Arc<dyn ImageStorage>,
    pub auction_config: AuctionConfig,
}
