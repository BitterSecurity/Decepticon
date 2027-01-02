package config

import (
	"encoding/json"
	"errors"
	"io"
	"maps"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"testing/iotest"
)

func TestEnvironmentFileContract(t *testing.T) {
	data, err := os.ReadFile("../../../../contracts/settings/environment.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct {
		Name, Input string
		Launcher    map[string]string
	}
	if err := json.Unmarshal(data, &cases); err != nil || len(cases) == 0 {
		t.Fatalf("invalid settings fixture: %v", err)
	}
	for _, tc := range cases {
		t.Run(tc.Name, func(t *testing.T) {
			t.Setenv("SETTING_TEST", "from-process")
			path := filepath.Join(t.TempDir(), ".env")
			if err := os.WriteFile(path, []byte(tc.Input), 0600); err != nil {
				t.Fatal(err)
			}
			got, err := LoadEnv(path)
			if err != nil {
				t.Fatal(err)
			}
			if tc.Launcher == nil || !maps.Equal(got, tc.Launcher) {
				t.Fatal("file entries differ from launcher fixture")
			}
		})
	}
}

func TestReadEnvRejectsPartialInput(t *testing.T) {
	failure := errors.New("interrupted")
	input := io.MultiReader(strings.NewReader("SETTING_TEST=synthetic-marker\n"), iotest.ErrReader(failure))
	entries, err := readEnv(input)
	if entries != nil || !errors.Is(err, failure) {
		t.Fatal("expected a read error without partial settings")
	}
	if strings.Contains(err.Error(), "synthetic-marker") {
		t.Fatal("read error disclosed a setting")
	}
}

func TestLoadEnvMissingFileReturnsNoEntries(t *testing.T) {
	t.Setenv("SETTING_TEST", "from-process")
	entries, err := LoadEnv(filepath.Join(t.TempDir(), "absent.env"))
	if entries != nil || !errors.Is(err, os.ErrNotExist) {
		t.Fatal("expected a missing-file error without any settings")
	}
}
