package ui

import (
	"bytes"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestHumanOutputPreservesNewlinesWithoutColorOrPadding(t *testing.T) {
	t.Setenv("NO_COLOR", "1")
	var b bytes.Buffer
	w := NeutralWriter{Writer: &b}
	for _, chunk := range []string{"first\nsecond\n", "third", "\n"} {
		n, err := w.Write([]byte(chunk))
		if err != nil || n != len(chunk) {
			t.Fatalf("write: %d %v", n, err)
		}
	}
	if b.String() != "first\nsecond\nthird\n" {
		t.Fatalf("unexpected human output: %q", b.String())
	}
}

// TestSelectedOptionCarriesOwnBackground guards the update/consent prompt
// legibility fix: the active (cursor) option must paint its own background so
// it stays readable even when Huh mis-detects the terminal canvas (e.g. a WSL
// terminal that doesn't answer the OSC 11 background query selects the light
// ramp on a dark screen). Without an explicit background the near-black
// light-ramp option text lands on the real dark canvas and disappears.
func TestSelectedOptionCarriesOwnBackground(t *testing.T) {
	for _, dark := range []bool{true, false} {
		th := DecepticonTheme(dark)
		if _, _, _, a := th.Focused.SelectedOption.GetBackground().RGBA(); a == 0 {
			t.Fatalf("dark=%v: SelectedOption has no background; active row can render invisibly when canvas detection flips", dark)
		}
	}
}

// TestUnselectedOptionCarriesOwnBackground guards Auth Methods MultiSelect
// rows. Huh paints an unchecked cursor row with UnselectedOption, not
// SelectedOption, and resets SGR after the option text. Without an explicit
// background the option glyphs fall through to the real terminal canvas.
func TestUnselectedOptionCarriesOwnBackground(t *testing.T) {
	for _, dark := range []bool{true, false} {
		th := DecepticonTheme(dark)
		if _, _, _, a := th.Focused.UnselectedOption.GetBackground().RGBA(); a == 0 {
			t.Fatalf("dark=%v: UnselectedOption has no background; Auth Methods rows can render invisibly on a dark canvas", dark)
		}
		if _, _, _, a := th.Blurred.UnselectedOption.GetBackground().RGBA(); a == 0 {
			t.Fatalf("dark=%v: blurred UnselectedOption has no background", dark)
		}
	}
}

func optionForegroundRGB(t *testing.T, darkHint bool) (uint32, uint32, uint32) {
	t.Helper()
	r, g, b, _ := FormTheme().Theme(darkHint).Focused.UnselectedOption.GetForeground().RGBA()
	return r >> 8, g >> 8, b >> 8
}

// TestFormThemeUsesDetectedDarkBackground covers standalone huh forms, which
// never request the terminal background and therefore always call Theme(false).
func TestFormThemeUsesDetectedDarkBackground(t *testing.T) {
	orig := detectDarkBackground
	t.Cleanup(func() { detectDarkBackground = orig })

	detectDarkBackground = func() bool { return true }
	r, g, b := optionForegroundRGB(t, false)
	if r != 0xd4 || g != 0xd4 || b != 0xd4 {
		t.Fatalf("dark terminal: UnselectedOption fg #%02x%02x%02x, want dark-ramp #d4d4d4", r, g, b)
	}

	detectDarkBackground = func() bool { return false }
	r, g, b = optionForegroundRGB(t, true)
	if r != 0x34 || g != 0x34 || b != 0x34 {
		t.Fatalf("light terminal: UnselectedOption fg #%02x%02x%02x, want light-ramp #343434", r, g, b)
	}
}

// TestFormsOutsideUIUseFormTheme keeps launcher forms off the raw theme:
// huh.ThemeFunc(DecepticonTheme) takes Huh's background hint, which is always
// light for a standalone Form.Run.
func TestFormsOutsideUIUseFormTheme(t *testing.T) {
	err := filepath.WalkDir("../..", func(path string, d fs.DirEntry, err error) error {
		if err != nil || d.IsDir() || filepath.Ext(path) != ".go" || strings.HasSuffix(path, "_test.go") {
			return err
		}
		src, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		if strings.Contains(string(src), "ui.DecepticonTheme") {
			t.Errorf("%s uses ui.DecepticonTheme, use ui.FormTheme()", path)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
}
