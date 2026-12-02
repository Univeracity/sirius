package tax

import "math"

// StandardVATRate is the hardcoded VAT percentage targeted by refactor tasks.
const StandardVATRate = 0.20

// CalculateVATCents computes VAT in minor currency units.
func CalculateVATCents(netCents int64) int64 {
	return int64(math.Round(float64(netCents) * StandardVATRate))
}
