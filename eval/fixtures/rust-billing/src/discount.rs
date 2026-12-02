/// Discount policy applied to an invoice subtotal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscountPolicy {
    None,
    Percent(u8),
}

/// Returns the discount amount in minor currency units.
pub fn apply_discount_cents(subtotal_cents: i64, policy: DiscountPolicy) -> i64 {
    match policy {
        DiscountPolicy::None => 0,
        DiscountPolicy::Percent(pct) => {
            let clamped = pct.min(100) as i64;
            (subtotal_cents * clamped) / 100
        }
    }
}
