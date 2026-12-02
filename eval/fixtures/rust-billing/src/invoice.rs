use crate::discount::{apply_discount_cents, DiscountPolicy};
use crate::tax::calculate_vat_cents;

#[derive(Debug, Clone)]
pub struct LineItem {
    pub sku: String,
    pub unit_cents: i64,
    pub qty: i64,
}

#[derive(Debug, Clone)]
pub struct Invoice {
    pub id: String,
    pub items: Vec<LineItem>,
    pub discount: DiscountPolicy,
}

impl Invoice {
    pub fn subtotal_cents(&self) -> i64 {
        self.items.iter().map(|i| i.unit_cents * i.qty).sum()
    }

    pub fn net_cents(&self) -> i64 {
        let sub = self.subtotal_cents();
        sub - apply_discount_cents(sub, self.discount)
    }

    pub fn vat_cents(&self) -> i64 {
        calculate_vat_cents(self.net_cents())
    }

    pub fn total_cents(&self) -> i64 {
        self.net_cents() + self.vat_cents()
    }
}
