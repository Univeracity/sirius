package config

// Config holds tenant-level billing settings.
type Config struct {
	TenantName string
	Currency   string
}

// Default returns baseline tenant billing settings.
func Default() Config {
	return Config{
		TenantName: "Acme Corp",
		Currency:   "GBP",
	}
}
