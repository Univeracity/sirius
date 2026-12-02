package report

import (
	"fmt"

	"example.com/gobilling/pkg/config"
	"example.com/gobilling/pkg/invoice"
	"example.com/gobilling/pkg/tax"
)

// RenderSummary formats a human-readable invoice summary.
func RenderSummary(cfg config.Config, inv invoice.Invoice) string {
	return fmt.Sprintf("[%s] %s net=%d vat(%.0f%%)=%d total=%d %s",
		cfg.TenantName, inv.ID, inv.NetCents(), tax.StandardVATRate*100, inv.VATCents(), inv.TotalCents(), cfg.Currency)
}
