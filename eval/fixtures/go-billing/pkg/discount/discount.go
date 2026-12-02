package discount

// Policy describes an invoice discount percentage.
type Policy struct {
	Percent int
}

// ApplyCents returns the discount amount in minor currency units.
func ApplyCents(subtotalCents int64, p Policy) int64 {
	pct := p.Percent
	if pct < 0 {
		pct = 0
	}
	if pct > 100 {
		pct = 100
	}
	return (subtotalCents * int64(pct)) / 100
}
