package engagement

import (
	"net"
	"net/http"
	"os"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

// ApplyAPIToken attaches the local Quantum API token from the process or the
// persisted installation .env. A new logs/cancel process does not inherit the
// token exported by a prior start. The server accepts x-api-key or Bearer.
func ApplyAPIToken(req *http.Request) {
	if req.URL == nil || (req.URL.Scheme != "http" && req.URL.Scheme != "https") {
		return
	}
	host := req.URL.Hostname()
	ip := net.ParseIP(host)
	if !strings.EqualFold(host, "localhost") && (ip == nil || !ip.IsLoopback()) {
		return
	}
	token, set := os.LookupEnv("DECEPTICON_QUANTUM_API_TOKEN")
	if !set {
		if saved, err := config.LoadEnv(config.EnvPath()); err == nil {
			token = saved["DECEPTICON_QUANTUM_API_TOKEN"]
		}
	}
	if token = strings.TrimSpace(token); token != "" {
		req.Header.Set("x-api-key", token)
	}
}
