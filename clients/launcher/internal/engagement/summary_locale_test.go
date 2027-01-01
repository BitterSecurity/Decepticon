package engagement

import (
	"strings"
	"testing"
)

func TestScopeSummaryCannotReorderOrClearTerminal(t *testing.T) {
	for _, raw := range []string{"example.test\u202eabc", "bad\nline", "bad\x1b[2J", "bad\u2069tail"} {
		item := pickerItem{ready: true, scope: scopeSummary{Target: raw, InCount: 2, DenyCount: 1, Enforced: true}}
		got := item.Description()
		if strings.Contains(got, raw) || strings.ContainsAny(got, "\x1b\n\u202e\u2069") {
			t.Errorf("unsafe summary %q", got)
		}
	}
}

func TestScopeSummaryLanguagePersistsAfterRefresh(t *testing.T) {
	for _, tc := range []struct{ language, first, second, locked, missing string }{
		{"ur", "دائرے میں 1", "ممنوع 0", "حدود تبدیل نہیں کی جا سکتیں", "کوئی دائرۂ کار نافذ نہیں ہے"},
		{"ur-latn", "1 daire mein", "0 mamnu", "Hudood badli nahin ja saktin", "Koi daira-e-kaar nafiz nahin hai"},
		{"en", "1 in scope", "0 denied", "scope immutable", "No enforced scope"},
	} {
		t.Run(tc.language, func(t *testing.T) {
			home := t.TempDir()
			mkApprovedScope(t, home, "local-case")
			model := newPickerModel(home, nil, tc.language).refresh()
			items := model.list.Items()
			if len(items) != 2 {
				t.Fatalf("got %d picker rows", len(items))
			}
			item := items[1].(pickerItem)
			for _, want := range []string{tc.first, tc.second, "example.com"} {
				if !strings.Contains(item.Description(), want) {
					t.Errorf("missing %q in %q", want, item.Description())
				}
			}
			if tc.language == "ur" {
				got := item.Description()
				if strings.Count(got, "\u2067") != 3 || strings.Count(got, "\u2069") != 4 || !strings.HasSuffix(got, "\u2066example.com\u2069") {
					t.Fatalf("unbalanced text direction isolation: %q", got)
				}
			}
			if item.FilterValue() != "local-case" || item.scope.Target != "example.com" {
				t.Error("stored identity changed")
			}
			item.started = true
			if !strings.Contains(item.Description(), tc.locked) {
				t.Errorf("missing locked status: %q", item.Description())
			}
			item.inProgress = true
			if !strings.Contains(item.Description(), tc.missing) {
				t.Errorf("missing unenforced status: %q", item.Description())
			}
		})
	}
}
