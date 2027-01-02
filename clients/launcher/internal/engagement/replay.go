package engagement

import (
	"encoding/json"
	"strings"
)

// TranscriptMessage is one replayable conversation entry.
type TranscriptMessage struct {
	Role    string // "user", "assistant", "tool", …
	Content string // best-effort text rendering of the message content
}

// rawMessage tolerates both content shapes the graph persists — a plain
// string and the provider-style part list.
type rawMessage struct {
	Type             string          `json:"type"`
	Content          json.RawMessage `json:"content"`
	AdditionalKwargs struct {
		Internal bool `json:"decepticon_internal"`
	} `json:"additional_kwargs"`
}

func (m rawMessage) renderedText() string {
	var text string
	if err := json.Unmarshal(m.Content, &text); err == nil {
		return text
	}
	var parts []map[string]any
	if err := json.Unmarshal(m.Content, &parts); err == nil {
		var b strings.Builder
		for _, part := range parts {
			switch part["type"] {
			case "text":
				if s, ok := part["text"].(string); ok {
					b.WriteString(s)
				}
			case "tool_use":
				name, _ := part["name"].(string)
				b.WriteString("[tool_use: " + name + "]")
			case "tool_result":
				b.WriteString("[tool_result]")
			}
		}
		return b.String()
	}
	return ""
}

// ReplayLimit returns the trailing window of messages to print, skipping
// contentless entries (tool-call-only assistant chunks render empty).
func ReplayLimit(messages []TranscriptMessage, limit int) []TranscriptMessage {
	rendered := make([]TranscriptMessage, 0, len(messages))
	for _, message := range messages {
		if strings.TrimSpace(message.Content) == "" && message.Role == "ai" {
			continue
		}
		rendered = append(rendered, message)
	}
	if limit <= 0 || limit >= len(rendered) {
		return rendered
	}
	return rendered[len(rendered)-limit:]
}
