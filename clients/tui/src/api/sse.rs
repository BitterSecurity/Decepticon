//! Server-sent event decoding with the SDK's exact quirks.

use serde_json::Value;

use crate::error::{Error, Result};
use crate::http::decode;
use crate::js;

/// One decoded server-sent event.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamPart {
    pub id: Option<String>,
    pub event: String,
    pub data: Value,
}

/// Splits bytes on CR, LF or CRLF, including a CRLF split across chunks.
#[derive(Default)]
pub struct LineDecoder {
    buffer: Vec<u8>,
    trailing_cr: bool,
}

impl LineDecoder {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        for &byte in chunk {
            if self.trailing_cr {
                self.trailing_cr = false;
                lines.push(std::mem::take(&mut self.buffer));
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => self.trailing_cr = true,
                b'\n' => lines.push(std::mem::take(&mut self.buffer)),
                _ => self.buffer.push(byte),
            }
        }
        lines
    }

    /// The unterminated last line. A held CR is dropped, as in the SDK.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        self.trailing_cr = false;
        (!self.buffer.is_empty()).then(|| std::mem::take(&mut self.buffer))
    }
}

/// Collects fields into events. The last event id persists between events, so
/// a blank line after an id-only block still emits an event.
#[derive(Default)]
pub struct SseDecoder {
    event: String,
    data: Option<Vec<u8>>,
    last_event_id: String,
    retry: bool,
}

impl SseDecoder {
    pub fn line(&mut self, line: &[u8]) -> Result<Option<StreamPart>> {
        if line.is_empty() {
            let empty =
                self.event.is_empty() && self.data.is_none() && self.last_event_id.is_empty();
            if empty && !self.retry {
                return Ok(None);
            }
            return self.emit().map(Some);
        }
        self.field(line);
        Ok(None)
    }

    /// Emit a named event the server did not terminate.
    pub fn finish(&mut self) -> Result<Option<StreamPart>> {
        if self.event.is_empty() {
            Ok(None)
        } else {
            self.emit().map(Some)
        }
    }

    fn field(&mut self, line: &[u8]) {
        let Some(separator) = line.iter().position(|byte| *byte == b':') else {
            return;
        };
        let value = &line[separator + 1..];
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match &line[..separator] {
            b"event" => self.event = decode(value),
            // Data lines are joined without a newline.
            b"data" => self.data.get_or_insert_default().extend_from_slice(value),
            b"id" if !value.contains(&0) => self.last_event_id = decode(value),
            b"retry" => {
                self.retry |= js::trim(&decode(value)).starts_with(|ch: char| ch.is_ascii_digit())
            }
            // Unknown fields and `:` comments.
            _ => {}
        }
    }

    fn emit(&mut self) -> Result<StreamPart> {
        let event = std::mem::take(&mut self.event);
        self.retry = false;
        let data = match self.data.take() {
            Some(bytes) => js::parse(&decode(&bytes)).map_err(Error::syntax)?,
            None => Value::Null,
        };
        let id = (!self.last_event_id.is_empty()).then(|| self.last_event_id.clone());
        Ok(StreamPart { id, event, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode_all(chunks: &[&[u8]]) -> Vec<StreamPart> {
        let (mut lines, mut events) = (LineDecoder::default(), SseDecoder::default());
        let mut out = Vec::new();
        for chunk in chunks {
            for line in lines.push(chunk) {
                out.extend(events.line(&line).expect("valid event"));
            }
        }
        if let Some(line) = lines.finish() {
            out.extend(events.line(&line).expect("valid event"));
        }
        out.extend(events.finish().expect("valid event"));
        out
    }

    fn part(id: Option<&str>, event: &str, data: Value) -> StreamPart {
        StreamPart {
            id: id.map(Into::into),
            event: event.into(),
            data,
        }
    }

    #[test]
    fn decodes_every_line_ending_split_anywhere() {
        let expected = [
            part(Some("1"), "values", json!({"a": 1})),
            part(Some("1"), "end", Value::Null),
        ];
        for ending in ["\n", "\r", "\r\n"] {
            let source = [
                "id: 1",
                "event: values",
                "data: {\"a\":1}",
                "",
                "event: end",
                "",
                "",
            ]
            .join(ending);
            for split in 0..source.len() {
                let (head, tail) = source.as_bytes().split_at(split);
                assert_eq!(decode_all(&[head, tail]), expected, "{ending:?} at {split}");
            }
        }
    }

    #[test]
    fn joins_data_without_newlines_and_ignores_comments() {
        let events = decode_all(&[b": ping\nnocolon\nevent:x\ndata: [1,\ndata:2]\n\n"]);
        assert_eq!(events, [part(None, "x", json!([1, 2]))]);
    }

    #[test]
    fn blank_lines_after_an_id_emit_an_unnamed_event() {
        let events = decode_all(&[b"id: 7\n\n\nid: bad\0\n\n"]);
        assert_eq!(events, vec![part(Some("7"), "", Value::Null); 3]);
    }

    #[test]
    fn flushes_only_named_events_at_the_end() {
        assert_eq!(
            decode_all(&[b"event: end"]),
            [part(None, "end", Value::Null)]
        );
        assert_eq!(decode_all(&[b"data: 1"]), []);
    }

    #[test]
    fn invalid_json_is_a_syntax_error() {
        let mut events = SseDecoder::default();
        assert_eq!(events.line(b"data: nope"), Ok(None));
        assert_eq!(
            events.line(b"").map_err(|error| error.name),
            Err("SyntaxError")
        );
    }
}
