package cmd

import (
	"slices"
	"testing"
)

func TestMethodOrderListsBothOpencodePlansOnceWithZenFirst(t *testing.T) {
	zen := slices.Index(methodOrder, methodOpencodeAPI)
	plan := slices.Index(methodOrder, methodOpencodeGoAPI)

	if zen < 0 || plan < 0 {
		t.Fatalf("methodOrder must list both OpenCode plans: zen=%d go=%d", zen, plan)
	}
	if zen > plan {
		t.Errorf("OpenCode Zen must precede Go in methodOrder so the picker reads pay-as-you-go first: zen=%d go=%d", zen, plan)
	}
	for _, method := range []string{methodOpencodeAPI, methodOpencodeGoAPI} {
		count := 0
		for _, listed := range methodOrder {
			if listed == method {
				count++
			}
		}
		if count != 1 {
			t.Errorf("methodOrder contains %q %d times, want 1", method, count)
		}
	}
}

func TestOpencodeEnvValuesSeparatesTheTwoBillingPlans(t *testing.T) {
	cases := []struct {
		name  string
		zen   string
		goKey string
		want  map[string]string
	}{
		{
			name: "zen key only writes the pay-as-you-go variable",
			zen:  "oc_sk_zen_aaaaaaaaaaaaaaaaaaaa",
			want: map[string]string{"OPENCODE_API_KEY": "oc_sk_zen_aaaaaaaaaaaaaaaaaaaa"},
		},
		{
			name:  "go key only writes the subscription variable",
			goKey: "oc_sk_go_aaaaaaaaaaaaaaaaaaaaa",
			want:  map[string]string{"OPENCODE_GO_API_KEY": "oc_sk_go_aaaaaaaaaaaaaaaaaaaaa"},
		},
		{
			name:  "both keys stay in their own variables",
			zen:   "oc_sk_zen_aaaaaaaaaaaaaaaaaaaa",
			goKey: "oc_sk_go_aaaaaaaaaaaaaaaaaaaaa",
			want: map[string]string{
				"OPENCODE_API_KEY":    "oc_sk_zen_aaaaaaaaaaaaaaaaaaaa",
				"OPENCODE_GO_API_KEY": "oc_sk_go_aaaaaaaaaaaaaaaaaaaaa",
			},
		},
		{
			name: "blank answers write nothing",
			want: map[string]string{},
		},
		{
			name:  "surrounding whitespace is trimmed",
			goKey: "  oc_sk_go_aaaaaaaaaaaaaaaaaaaaa\n",
			want:  map[string]string{"OPENCODE_GO_API_KEY": "oc_sk_go_aaaaaaaaaaaaaaaaaaaaa"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got := opencodeEnvValues(tc.zen, tc.goKey)
			if len(got) != len(tc.want) {
				t.Fatalf("opencodeEnvValues(%q, %q) = %v, want %v", tc.zen, tc.goKey, got, tc.want)
			}
			for name, value := range tc.want {
				if got[name] != value {
					t.Errorf("opencodeEnvValues(%q, %q)[%q] = %q, want %q", tc.zen, tc.goKey, name, got[name], value)
				}
			}
		})
	}
}
