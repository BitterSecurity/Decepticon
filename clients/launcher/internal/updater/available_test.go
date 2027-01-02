package updater

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

func TestFindUpdate_StaysWithinInstalledMajor(t *testing.T) {
	const old, fresh = "2026-12-01T00:00:00Z", "2027-01-01T00:00:00Z"
	v3 := []Release{
		{TagName: "v3.0.0", PublishedAt: old},
		{TagName: "v2.2.4-rc.1", Prerelease: true, PublishedAt: old},
		{TagName: "v2.2.3", PublishedAt: fresh},
		{TagName: "v2.2.2", PublishedAt: old},
		{TagName: "v1.9.0", PublishedAt: old},
	}
	for _, tc := range []struct {
		name, current      string
		channel            Channel
		releases           []Release
		wantRelease, major string
		wantUpdate         bool
	}{
		{"same major", "2.2.1", ChannelLatest, v3[3:], "v2.2.2", "", true},
		{"patch of the old major behind a new major", "2.2.2", ChannelLatest, v3, "v2.2.3", "v3.0.0", true},
		{"stable waits for the patch to soak", "2.2.2", ChannelStable, v3, "v2.2.2", "v3.0.0", false},
		{"only a new major", "0.9.0", ChannelLatest, v3, "", "v3.0.0", false},
		{"prerelease to its own final", "3.0.0-rc.1", ChannelLatest, v3, "v3.0.0", "", true},
		{"two-digit majors compare as numbers", "9.1.0", ChannelLatest, []Release{{TagName: "v10.0.0", PublishedAt: old}, {TagName: "v9.2.0", PublishedAt: old}}, "v9.2.0", "v10.0.0", true},
		{"channel behind the installed major", "4.0.0", ChannelLatest, v3, "v3.0.0", "", false},
		{"development build", "dev", ChannelLatest, v3, "v3.0.0", "", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path == "/releases/latest" {
					json.NewEncoder(w).Encode(tc.releases[0])
					return
				}
				json.NewEncoder(w).Encode(tc.releases)
			}))
			defer srv.Close()
			defer withAPIBaseURL(srv.URL)()
			defer withSoakClock(time.Date(2027, 1, 3, 0, 0, 0, 0, time.UTC), 7*24*time.Hour)()

			got, err := FindUpdate(tc.current, tc.channel)
			if err != nil {
				t.Fatal(err)
			}
			tag := func(r *Release) string {
				if r == nil {
					return ""
				}
				return r.TagName
			}
			if tag(got.Release) != tc.wantRelease || tag(got.NewerMajor) != tc.major || got.HasUpdate(tc.current) != tc.wantUpdate {
				t.Fatalf("release=%q newer major=%q update=%v; want %q, %q, %v",
					tag(got.Release), tag(got.NewerMajor), got.HasUpdate(tc.current), tc.wantRelease, tc.major, tc.wantUpdate)
			}
		})
	}
}

func TestAutoUpdateIfAvailable_ChecksOncePerCompletedUpdate(t *testing.T) {
	requests := 0
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		requests++
		json.NewEncoder(w).Encode(Release{TagName: "v9.9.9"})
	}))
	defer srv.Close()
	defer withAPIBaseURL(srv.URL)()
	t.Setenv(updatedEnv, "1")
	// The process started by a completed update must not update again.
	if applied, err := AutoUpdateIfAvailable("9.9.8", ChannelLatest); applied || err != nil || requests != 0 {
		t.Fatalf("applied=%v err=%v requests=%d", applied, err, requests)
	}
	// Without a terminal the release is announced, never installed.
	if applied, err := AutoUpdateIfAvailable("9.9.8", ChannelLatest); applied || err != nil || requests != 1 {
		t.Fatalf("applied=%v err=%v requests=%d", applied, err, requests)
	}
}
