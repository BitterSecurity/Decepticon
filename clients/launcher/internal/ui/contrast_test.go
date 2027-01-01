package ui

import (
	"strings"
	"testing"

	"charm.land/huh/v2"
)

// Test the rendered rows, since MultiSelect resets the field's background
// between the checkbox and the text. An OSC 11 timeout can pick either ramp.
func TestAuthMethodsRowsRestoreContrastAfterReset(t *testing.T) {
	for _, dark := range []bool{false, true} {
		f := huh.NewMultiSelect[string]().Title("Auth Methods").Description("Press SPACE").Height(8).Options(
			huh.NewOption("Claude Code OAuth", "claude"),
			huh.NewOption("ChatGPT OAuth", "openai").Selected(true),
		)
		f.WithTheme(huh.ThemeFunc(func(bool) *huh.Styles { return DecepticonTheme(dark) }))
		f.WithWidth(55)
		f.Focus()
		view := f.View()
		unchecked, checked := "52;52;52;48;2;244;244;244", "20;20;20;48;2;222;222;222"
		if dark {
			unchecked, checked = "212;212;212;48;2;28;28;28", "238;238;238;48;2;42;42;42"
		}
		for label, pair := range map[string]string{"Claude Code OAuth": unchecked, "ChatGPT OAuth": checked} {
			if !strings.Contains(view, "38;2;"+pair+"m"+label) {
				t.Errorf("dark=%v: %s lacks its foreground/background pair after the checkbox", dark, label)
			}
		}
	}
}
