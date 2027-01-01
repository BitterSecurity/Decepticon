package engagement

import (
	"bytes"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestRejectOverlappingExclusions(t *testing.T) {
	for _, pair := range [][2]string{
		{"192.0.2.0/24", "192.0.2.1"},
		{"192.0.2.3", "192.0.2.0/24"},
		{"192.0.2.0/24", "192.0.2.128/25"},
		{"2001:db8::/48", "2001:db8::1"},
		{"*.example.test", "admin.example.test"},
		{"ADMIN.example.test.", "*.example.test"},
		{"*.example.test", "*.example.test"},
		{"example.test", "EXAMPLE.test"},
	} {
		t.Run(pair[0]+"_"+pair[1], func(t *testing.T) {
			lists := scopeLists{InScope: []string{pair[0]}, OutOfScope: []string{pair[1]}}
			home := t.TempDir()
			if _, err := createDirectEngagement(home, "blocked-test", lists, scopeOptions{}, time.Now()); err == nil {
				t.Error("conflicting exclusion accepted")
			}
			if _, err := os.Stat(filepath.Join(home, "workspace", "blocked-test")); !os.IsNotExist(err) {
				t.Error("rejected creation left a workspace")
			}
			if _, err := os.Stat(trustedRoePath(home, "blocked-test")); !os.IsNotExist(err) {
				t.Error("rejected creation left trusted state")
			}
		})
	}
}

func TestRejectConflictingDraftBeforeEitherCopyChanges(t *testing.T) {
	home := t.TempDir()
	const slug = "draft-check"
	lists := scopeLists{InScope: []string{"*.example.test"}}
	if _, err := createDirectEngagement(home, slug, lists, scopeOptions{}, time.Now()); err != nil {
		t.Fatal(err)
	}
	read := func(path string) []byte {
		b, e := os.ReadFile(path)
		if e != nil {
			t.Fatal(e)
		}
		return b
	}
	files := []string{trustedRoePath(home, slug), filepath.Join(home, "workspace", slug, "plan", "roe.json")}
	previous := [][]byte{read(files[0]), read(files[1])}
	opts := scopeOptions{ForbiddenDestinations: []string{"admin.example.test"}}
	if err := writeDraftScope(home, slug, lists, opts, time.Now()); err == nil {
		t.Error("conflicting draft accepted")
	}
	for i, file := range files {
		if !bytes.Equal(previous[i], read(file)) {
			t.Errorf("copy %d changed", i)
		}
	}
}

func TestDisjointExclusionsKeepTheDenyList(t *testing.T) {
	for _, pair := range [][2]string{
		{"192.0.2.0/25", "192.0.2.128/25"},
		{"*.example.test", "example.test"},
		{"*.example.test", "admin.other.test"},
	} {
		lists, err := buildScopeLists([]string{pair[0]}, []string{pair[1]})
		if err != nil {
			t.Fatal(err)
		}
		if len(lists.OutOfScope) != 1 || lists.OutOfScope[0] != pair[1] {
			t.Fatal("exclusion lost")
		}
		if err := checkExclusions(lists, scopeOptions{}); err != nil {
			t.Fatal(err)
		}
	}
}

func TestNeverDiscardMalformedExclusion(t *testing.T) {
	for _, v := range []string{"bad..example.test", "*.", "https://", "https://bad%zz"} {
		if _, err := buildScopeLists([]string{"example.test"}, []string{v}); err == nil {
			t.Errorf("discarded %q", v)
		}
	}
}
