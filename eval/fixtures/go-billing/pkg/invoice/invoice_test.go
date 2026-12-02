package invoice_test

import (
	"strings"
	"testing"

	"example.com/gobilling/pkg/config"
	"example.com/gobilling/pkg/discount"
	"example.com/gobilling/pkg/invoice"
	"example.com/gobilling/pkg/report"
)

func TestInvoiceTotalAndSummary(t *testing.T) {
	cfg := config.Default()
	inv := invoice.Invoice{
		ID: "INV-200",
		Items: []invoice.LineItem{
			{SKU: "BOOK-1", UnitCents: 5000, Qty: 2},
			{SKU: "PEN-2", UnitCents: 1000, Qty: 1},
		},
		Discount: discount.Policy{Percent: 10},
	}
	if inv.SubtotalCents() != 11000 {
		t.Fatalf("unexpected subtotal: %d", inv.SubtotalCents())
	}
	if inv.TotalCents() != 11880 {
		t.Fatalf("unexpected total: %d", inv.TotalCents())
	}
	summary := report.RenderSummary(cfg, inv)
	if !strings.Contains(summary, "INV-200") {
		t.Fatalf("missing invoice id in summary: %s", summary)
	}
}
