package cmd

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"
)

var errComposeProbeTimeout = errors.New("Compose version discovery timed out")

// A cold Docker CLI/plugin can exceed three seconds on a busy desktop/WSL host.
// Keep discovery bounded separately from the longer service-readiness deadline.
func checkComposeVersion(ctx context.Context, runtimeName string, probe func(context.Context) ([]byte, error)) error {
	probeCtx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	out, err := probe(probeCtx)
	if err == nil {
		return nil
	}
	if ctx.Err() != nil {
		return fmt.Errorf("%s Compose version check cancelled: %w", runtimeName, ctx.Err())
	}
	if errors.Is(probeCtx.Err(), context.DeadlineExceeded) {
		return fmt.Errorf("%w; check %s Compose: %w", errComposeProbeTimeout, runtimeName, probeCtx.Err())
	}
	if errors.Is(probeCtx.Err(), context.Canceled) {
		return fmt.Errorf("%s Compose version check cancelled: %w", runtimeName, probeCtx.Err())
	}
	details := strings.TrimSpace(string(out))
	if details == "" {
		details = err.Error()
	}
	return fmt.Errorf("%s Compose is required. Got: %s", runtimeName, details)
}
