/// Hardcoded standard VAT rate (target for config-refactor tasks).
pub const STANDARD_VAT_RATE: f64 = 0.20;

/// Computes VAT in minor currency units (cents/pence).
pub fn calculate_vat_cents(net_cents: i64) -> i64 {
    ((net_cents as f64) * STANDARD_VAT_RATE).round() as i64
}
