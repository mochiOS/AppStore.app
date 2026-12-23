use serde::Deserialize;

pub(crate) const PRODUCTION_API_BASE_URL: &str = "https://store.mochios.org/api/v1";

#[derive(Debug, Deserialize)]
pub(crate) struct Storefront {
    #[serde(default)]
    pub withdrawals: Vec<Withdrawal>,
    #[serde(default)]
    pub sections: Vec<StorefrontSection>,
    #[serde(default)]
    pub categories: Vec<StorefrontCategory>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StorefrontSection {
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub apps: Vec<CatalogApp>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StorefrontCategory {
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct CatalogApp {
    pub bundle_id: String,
    pub name: String,
    pub version: String,
    pub developer: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct CatalogRelease {
    pub release_id: String,
    pub bundle_id: String,
    pub version: String,
    pub size: i64,
    pub sha256: String,
    pub architecture: Option<String>,
    pub abi: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReleaseResponse {
    pub bundle_id: String,
    #[serde(default)]
    pub releases: Vec<CatalogRelease>,
    #[serde(default)]
    pub withdrawals: Vec<Withdrawal>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Withdrawal {
    pub bundle_id: String,
    pub version: String,
    pub fixed_version: Option<String>,
}
