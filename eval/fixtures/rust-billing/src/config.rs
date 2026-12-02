/// Global billing settings for a tenant.
#[derive(Debug, Clone)]
pub struct BillingConfig {
    pub tenant_name: String,
    pub currency: String,
}

impl Default for BillingConfig {
    fn default() -> Self {
        Self {
            tenant_name: "Acme Corp".to_string(),
            currency: "GBP".to_string(),
        }
    }
}
