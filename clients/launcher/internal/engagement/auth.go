package engagement

import (
	"net"
	"net/http"
	"os"
	"strings"
)

// ApplyAPIToken attaches the local Quantum API bearer token when the launcher
// has exported one from .env. The server accepts x-api-key (or Authorization:
// Bearer) for every non-public API route.
func ApplyAPIToken(req *http.Request) {
	if req.URL == nil || (req.URL.Scheme != "http" && req.URL.Scheme != "https") {
		return
	}
	host := req.URL.Hostname()
	ip := net.ParseIP(host)
	if !strings.EqualFold(host, "localhost") && (ip == nil || !ip.IsLoopback()) {
		return
	}
	if token := strings.TrimSpace(os.Getenv("DECEPTICON_QUANTUM_API_TOKEN")); token != "" {
		req.Header.Set("x-api-key", token)
	}
}
