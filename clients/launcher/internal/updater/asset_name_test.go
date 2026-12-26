package updater

import "testing"

func TestBinaryAssetName(t *testing.T) {
	for _, tc := range []struct {
		goos, goarch, want string
	}{
		{"windows", "amd64", "decepticon-windows-amd64.exe"},
		{"windows", "arm64", "decepticon-windows-arm64.exe"},
		{"linux", "amd64", "decepticon-linux-amd64"},
		{"linux", "arm64", "decepticon-linux-arm64"},
		{"darwin", "amd64", "decepticon-darwin-amd64"},
		{"darwin", "arm64", "decepticon-darwin-arm64"},
	} {
		t.Run(tc.goos+"/"+tc.goarch, func(t *testing.T) {
			if got := binaryAssetName(tc.goos, tc.goarch); got != tc.want {
				t.Fatalf("asset = %q, want published name %q", got, tc.want)
			}
		})
	}
}
