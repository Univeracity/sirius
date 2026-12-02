use crate::config::BillingConfig;
use crate::invoice::Invoice;
use crate::tax::STANDARD_VAT_RATE;

/// Formats a human-readable invoice summary line.
pub fn render_summary(cfg: &BillingConfig, inv: &Invoice) -> String {
    format!(
        "[{}] {} net={} vat({:.0}%)={} total={} {}",
        cfg.tenant_name,
        inv.id,
        inv.net_cents(),
        STANDARD_VAT_RATE * 100.0,
        inv.vat_cents(),
        inv.total_cents(),
        cfg.currency
    )
}
