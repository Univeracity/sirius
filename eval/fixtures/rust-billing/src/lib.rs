pub mod config;
pub mod discount;
pub mod invoice;
pub mod report;
pub mod tax;

#[cfg(test)]
mod tests {
    use crate::config::BillingConfig;
    use crate::discount::DiscountPolicy;
    use crate::invoice::{Invoice, LineItem};
    use crate::report::render_summary;

    #[test]
    fn invoice_total_with_vat_and_discount() {
        let cfg = BillingConfig::default();
        let inv = Invoice {
            id: "INV-100".into(),
            items: vec![
                LineItem {
                    sku: "BOOK-1".into(),
                    unit_cents: 5000,
                    qty: 2,
                },
                LineItem {
                    sku: "PEN-2".into(),
                    unit_cents: 1000,
                    qty: 1,
                },
            ],
            discount: DiscountPolicy::Percent(10),
        };
        let summary = render_summary(&cfg, &inv);
        assert!(summary.contains("INV-100"));
        assert_eq!(inv.subtotal_cents(), 11000);
        assert_eq!(inv.total_cents(), 11880);
    }
}
