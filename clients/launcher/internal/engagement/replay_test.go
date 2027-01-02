package engagement

import (
	"encoding/json"
	"slices"
	"testing"
)

func TestReplayContent(t *testing.T) {
	for _, tc := range []struct{ content, want string }{
		{`"한글\n🙂"`, "한글\n🙂"},
		{`[{"type":"text","text":"a"},{"type":"unknown"},{"type":"text","text":"b"}]`, "ab"},
		{`[{"type":"tool_use","name":"example","input":"hidden"},{"type":"tool_result","content":"hidden"}]`, "[tool_use: example][tool_result]"},
		{`[{"type":"text","text":42}]`, ""},
		{`{"text":"unsupported"}`, ""},
		{`null`, ""},
	} {
		m := rawMessage{Content: json.RawMessage(tc.content)}
		if got := m.renderedText(); got != tc.want {
			t.Errorf("content %s: got %q, want %q", tc.content, got, tc.want)
		}
	}
}

func TestReplayWindow(t *testing.T) {
	messages := []TranscriptMessage{
		{Role: "human", Content: "first"},
		{Role: "ai", Content: "second"},
		{Role: "human", Content: ""},
		{Role: "ai", Content: "\t\u3000"},
	}
	before := slices.Clone(messages)
	for _, tc := range []struct{ limit, start int }{{-1, 0}, {0, 0}, {1, 2}, {2, 1}, {3, 0}, {4, 0}} {
		got := ReplayLimit(messages, tc.limit)
		if !slices.Equal(got, before[tc.start:3]) {
			t.Errorf("limit %d: got %#v", tc.limit, got)
		}
	}
	if !slices.Equal(messages, before) {
		t.Fatal("replay changed saved messages")
	}
}
