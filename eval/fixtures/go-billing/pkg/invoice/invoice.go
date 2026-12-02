package invoice

import (
	"example.com/gobilling/pkg/discount"
	"example.com/gobilling/pkg/tax"
)

// LineItem represents a billed item.
type LineItem struct {
	SKU       string
	UnitCents int64
	Qty       int64
}

// Invoice aggregates line items and a discount policy.
type Invoice struct {
	ID       string
	Items    []LineItem
	Discount discount.Policy
}

func (inv Invoice) SubtotalCents() int64 {
	var sum int64
	for _, it := range inv.Items {
		sum += it.UnitCents * it.Qty
	}
	return sum
}

func (inv Invoice) NetCents() int64 {
	sub := inv.SubtotalCents()
	return sub - discount.ApplyCents(sub, inv.Discount)
}

func (inv Invoice) VATCents() int64 {
	return tax.CalculateVATCents(inv.NetCents())
}

func (inv Invoice) TotalCents() int64 {
	return inv.NetCents() + inv.VATCents()
}
