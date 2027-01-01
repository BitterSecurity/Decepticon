package engagement

import (
	"fmt"
	"net/netip"
	"regexp"
	"strings"
)

// Exclusions are mandatory. In particular, do not reuse the best-effort
// suggestion path, where an invalid entry can be silently discarded.
func normalizeExclusions(raw []string) ([]string, error) {
	var out []string
	seen := make(map[string]bool)
	for index, v := range splitScopeTargets(raw) {
		normalized, err := normalizeScopeTarget(v)
		if err != nil || normalized == "" || isDeadPattern(normalized) {
			return nil, fmt.Errorf("invalid exclusion at position %d", index+1)
		}
		if !seen[normalized] {
			out = append(out, normalized)
			seen[normalized] = true
		}
	}
	return out, nil
}

func exclusionNetwork(s string) netip.Prefix {
	if addr, err := netip.ParseAddr(s); err == nil {
		return netip.PrefixFrom(addr, addr.BitLen())
	}
	prefix, _ := netip.ParsePrefix(s)
	return prefix
}

func domainMatches(pattern, host string) bool {
	if !strings.ContainsAny(pattern, "*?") {
		return pattern == host
	}
	quoted := regexp.QuoteMeta(pattern)
	expr := strings.NewReplacer(`\*`, "[^.]+", `\?`, "[^.]").Replace(quoted)
	re, err := regexp.Compile("^" + expr + "$")
	return err != nil || re.MatchString(host)
}

// Only reject contradictions here. The runtime must still independently
// enforce the complete policy, including its own system restrictions.
func checkExclusions(lists scopeLists, opts scopeOptions) error {
	for _, items := range [][]string{lists.OutOfScope, opts.ForbiddenDestinations} {
		for _, item := range items {
			if item == "" || isDeadPattern(strings.ToLower(item)) {
				return fmt.Errorf("invalid scope exclusion")
			}
			denied := strings.ToLower(strings.TrimRight(item, "."))
			d := exclusionNetwork(denied)
			for _, entry := range lists.InScope {
				allowed := strings.ToLower(strings.TrimRight(entry, "."))
				a := exclusionNetwork(allowed)
				if a.IsValid() && d.IsValid() {
					if !a.Overlaps(d) {
						continue
					}
				} else if !domainMatches(denied, allowed) && !domainMatches(allowed, denied) {
					continue
				}
				return fmt.Errorf("scope conflicts with an exclusion and cannot be enforced safely")
			}
		}
	}
	return nil
}
