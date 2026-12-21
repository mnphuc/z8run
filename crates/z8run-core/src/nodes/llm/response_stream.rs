//! Decode provider-delimited streams independently of HTTP transport chunks.

use futures_util::StreamExt;
use serde_json::Value;

#[derive(Clone, Copy)]
pub(super) enum Protocol {
    OpenAI,
    Anthropic,
    Ollama,
}

struct Decoder {
    protocol: Protocol,
    line: Vec<u8>,
    data: String,
    after_cr: bool,
    has_data: bool,
    first_line: bool,
    bytes_seen: usize,
    max_bytes: usize,
}

enum Frame {
    Text(String),
    TextAndDone(String),
    Ignore,
    Done,
}

impl Decoder {
    fn new(protocol: Protocol, max_bytes: usize) -> Self {
        Self {
            protocol,
            line: Vec::new(),
            data: String::new(),
            after_cr: false,
            has_data: false,
            first_line: true,
            bytes_seen: 0,
            max_bytes,
        }
    }

    fn feed(&mut self, bytes: &[u8], mut on_text: impl FnMut(&str)) -> Result<bool, String> {
        for &byte in bytes {
            self.bytes_seen = self.bytes_seen.saturating_add(1);
            if self.bytes_seen > self.max_bytes {
                return Err(format!("Model response exceeds {} bytes", self.max_bytes));
            }
            let skip_lf = std::mem::replace(&mut self.after_cr, byte == b'\r');
            let line = match byte {
                b'\n' if skip_lf => continue,
                b'\r' | b'\n' => std::mem::take(&mut self.line),
                _ => {
                    self.line.push(byte);
                    continue;
                }
            };
            let frame = self.consume_line(&line)?;
            self.line = line;
            self.line.clear();
            match frame {
                Frame::Text(text) => on_text(&text),
                Frame::Ignore => {}
                Frame::Done => return Ok(true),
                Frame::TextAndDone(text) => {
                    on_text(&text);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn consume_line(&mut self, bytes: &[u8]) -> Result<Frame, String> {
        let line = std::str::from_utf8(bytes).map_err(|_| "Model stream contains invalid UTF-8")?;
        if matches!(self.protocol, Protocol::Ollama) {
            if line.trim().is_empty() {
                return Ok(Frame::Ignore);
            }
            return decode(self.protocol, line);
        }
        let line = if std::mem::take(&mut self.first_line) {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        if line.is_empty() && self.has_data {
            self.has_data = false;
            return decode(self.protocol, &std::mem::take(&mut self.data));
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        if field == "data" {
            // SSE removes only the first optional space and recombines repeated data fields.
            if self.has_data {
                self.data.push('\n');
            }
            self.has_data = true;
            self.data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
        Ok(Frame::Ignore)
    }

    fn end(&mut self, mut on_text: impl FnMut(&str)) -> Result<(), String> {
        // Some NDJSON endpoints omit the newline on their final JSON record.
        if matches!(self.protocol, Protocol::Ollama) && !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            match self.consume_line(&line)? {
                Frame::Done => return Ok(()),
                Frame::TextAndDone(text) => {
                    on_text(&text);
                    return Ok(());
                }
                Frame::Text(text) => on_text(&text),
                Frame::Ignore => {}
            }
        }
        Err("Model stream ended before its completion marker".into())
    }
}

fn decode(protocol: Protocol, data: &str) -> Result<Frame, String> {
    if matches!(protocol, Protocol::OpenAI) && data.trim() == "[DONE]" {
        return Ok(Frame::Done);
    }
    let value: Value =
        serde_json::from_str(data).map_err(|_| "Model stream contains invalid JSON")?;
    if !value.is_object() {
        return Err("Model stream event must be a JSON object".into());
    }
    if value.get("error").is_some_and(|error| !error.is_null()) {
        return Err("Model provider returned an error during streaming".into());
    }
    match protocol {
        Protocol::OpenAI => {
            let choices = value["choices"]
                .as_array()
                .ok_or("Invalid OpenAI stream choices")?;
            // Usage-only chunks have no choices. Role-only and final chunks may have no text.
            let Some(choice) = choices.first() else {
                return Ok(Frame::Ignore);
            };
            if choice["delta"].is_object() {
                text_fragment(&choice["delta"]["content"])
            } else if choice["delta"].is_null() && choice["finish_reason"].is_string() {
                Ok(Frame::Ignore)
            } else {
                Err("Invalid OpenAI stream delta".into())
            }
        }
        Protocol::Anthropic => {
            let kind = value["type"]
                .as_str()
                .ok_or("Invalid Anthropic stream event")?;
            match kind {
                "error" => Err("Anthropic returned an error during streaming".into()),
                "message_stop" => Ok(Frame::Done),
                "content_block_start" if value["content_block"]["type"] == "text" => {
                    text_fragment(&value["content_block"]["text"])
                }
                "content_block_delta" => {
                    let delta_type = value["delta"]["type"]
                        .as_str()
                        .ok_or("Invalid Anthropic block delta")?;
                    if delta_type == "text_delta" {
                        let text = value["delta"]["text"]
                            .as_str()
                            .ok_or("Invalid Anthropic text delta")?;
                        Ok(Frame::Text(text.to_owned()))
                    } else {
                        Ok(Frame::Ignore)
                    }
                }
                _ => Ok(Frame::Ignore),
            }
        }
        Protocol::Ollama => {
            // Completion metadata may arrive in a record without message text. A final
            // record with text must still deliver that text before completing.
            let done = value["done"]
                .as_bool()
                .ok_or("Invalid Ollama stream completion flag")?;
            if done {
                if let Frame::Text(text) = text_fragment(&value["message"]["content"])? {
                    return Ok(Frame::TextAndDone(text));
                }
                Ok(Frame::Done)
            } else if value["message"].is_object() {
                text_fragment(&value["message"]["content"])
            } else {
                Err("Invalid Ollama stream message".into())
            }
        }
    }
}

fn text_fragment(value: &Value) -> Result<Frame, String> {
    match value {
        Value::Null => Ok(Frame::Ignore),
        Value::String(text) if text.is_empty() => Ok(Frame::Ignore),
        Value::String(text) => Ok(Frame::Text(text.clone())),
        _ => Err("Model stream text fragment must be a string".into()),
    }
}

pub(super) fn require_text(text: String) -> Result<String, String> {
    if text.trim().is_empty() {
        return Err("Model returned no response text".into());
    }
    Ok(text)
}

pub(super) async fn read_stream(
    response: reqwest::Response,
    protocol: Protocol,
    max_bytes: usize,
    mut emit: impl FnMut(&str),
) -> Result<String, String> {
    let mut stream = response.bytes_stream();
    let mut decoder = Decoder::new(protocol, max_bytes);
    let mut full_text = String::new();
    let mut on_text = |fragment: &str| {
        full_text.push_str(fragment);
        emit(fragment);
    };
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| format!("Model stream read failed: {e}"))?;
        if decoder.feed(&bytes, &mut on_text)? {
            return require_text(full_text);
        }
    }
    decoder.end(on_text)?;
    require_text(full_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_parts(protocol: Protocol, parts: &[&[u8]], limit: usize) -> Result<String, String> {
        let mut decoder = Decoder::new(protocol, limit);
        let mut output = String::new();
        let mut append = |text: &str| output.push_str(text);
        for part in parts {
            if decoder.feed(part, &mut append)? {
                return require_text(output);
            }
        }
        decoder.end(append)?;
        require_text(output)
    }

    fn check_each_fragmentation(protocol: Protocol, body: &str, expected: &str) {
        let body = body.as_bytes();
        for boundary in 0..=body.len() {
            let (before, after) = body.split_at(boundary);
            assert_eq!(
                decode_parts(protocol, &[before, after], body.len()).unwrap(),
                expected,
                "fragmentation at byte {boundary}"
            );
        }
        let individually: Vec<&[u8]> = body.chunks(1).collect();
        assert_eq!(
            decode_parts(protocol, &individually, body.len()).unwrap(),
            expected
        );
    }

    #[test]
    fn openai_sse_with_multiline_data_crlf_comments_and_usage() {
        let body = concat!(
            "\u{feff}: keep-alive\r\n\r\n",
            "data:{\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\r\n\r\n",
            "data: {\"choices\":[\r\ndata: {\"delta\":{\"content\":\"Chào \"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Việt Nam!\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\n",
            "data: {\"choices\":[],\"usage\":{\"completion_tokens\":4}}\r\n\r\n",
            "data: [DONE]\r\n\r\n",
            "data: never read\r\n\r\n",
        );
        check_each_fragmentation(Protocol::OpenAI, body, "Chào Việt Nam!");
    }

    #[test]
    fn anthropic_accumulates_all_text_blocks_and_ignores_thinking() {
        let body = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\"}\n\n",
            "event: ping\ndata: {\"type\":\"ping\"}\n\n",
            "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"Đầu \"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"private\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"cuối\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        check_each_fragmentation(Protocol::Anthropic, body, "Đầu cuối");
    }

    #[test]
    fn ollama_keeps_last_fragment_even_without_final_newline() {
        let body = concat!(
            "{\"message\":{\"content\":\"Tiếng \"},\"done\":false}\r\n",
            "{\"message\":{\"content\":\"Việt\"},\"done\":true}",
        );
        check_each_fragmentation(Protocol::Ollama, body, "Tiếng Việt");
    }

    #[test]
    fn rejects_wrong_shape_invalid_utf8_error_events_empty_and_truncated_streams() {
        let openai_text = b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
        let done = b"data: [DONE]\n\n";
        let wrong_shape = b"data: {\"choices\":[{\"delta\":33}]}\n\n";
        let invalid_json = b"data: nope\n\n";
        let invalid_utf8 = b"data: {\"choices\":[{\"delta\":{\"content\":\"\xff\"}}]}\n\n";
        for middle in [wrong_shape.as_slice(), invalid_json, invalid_utf8] {
            assert!(decode_parts(Protocol::OpenAI, &[openai_text, middle, done], 1000).is_err());
        }
        assert!(decode_parts(Protocol::OpenAI, &[openai_text], 1000).is_err());
        assert!(decode_parts(Protocol::OpenAI, &[done], 1000).is_err());
        assert!(decode_parts(Protocol::OpenAI, &[openai_text, b"data: [DONE]\n"], 1000).is_err());
        let anth_text = b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n";
        assert!(decode_parts(Protocol::Anthropic, &[anth_text], 1000).is_err());
        assert!(decode_parts(
            Protocol::Anthropic,
            &[
                anth_text,
                b"data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n"
            ],
            1000
        )
        .is_err());
        assert!(decode_parts(
            Protocol::Ollama,
            &[b"{\"done\":false,\"message\":{\"content\":\"partial\"}}\n"],
            1000
        )
        .is_err());
        assert!(decode_parts(
            Protocol::Ollama,
            &[b"{\"error\":\"model overloaded\"}\n"],
            1000
        )
        .is_err());
    }

    #[test]
    fn rejects_wrong_nonfinal_provider_events_instead_of_losing_middle_content() {
        for malformed in [r#"{"choices":[null]}"#, r#"{"choices":[{}]}"#] {
            let payload = format!(
                "data: {}\n\ndata: {malformed}\n\ndata: {}\n\ndata: [DONE]\n\n",
                r#"{"choices":[{"delta":{"content":"first"}}]}"#,
                r#"{"choices":[{"delta":{"content":"last"}}]}"#
            );
            assert!(decode_parts(Protocol::OpenAI, &[payload.as_bytes()], 1000).is_err());
        }
        let malformed_anthropic =
            br#"{"type":"content_block_delta","delta":{"type":"text_delta"}}"#;
        let payload = [
            b"data: ".as_slice(),
            malformed_anthropic,
            b"\n\ndata: {\"type\":\"message_stop\"}\n\n",
        ];
        assert!(decode_parts(Protocol::Anthropic, &payload, 1000).is_err());
        assert!(decode_parts(
            Protocol::Ollama,
            &[b"{\"done\":false}\n{\"message\":{\"content\":\"last\"},\"done\":true}\n"],
            1000,
        )
        .is_err());
    }

    #[test]
    fn caps_incomplete_frames_and_cumulative_stream_bytes() {
        let chunk = b"data: [DONE]\n\n";
        assert!(decode_parts(
            Protocol::OpenAI,
            &[b"data: this-is-not-delimited", chunk],
            8
        )
        .unwrap_err()
        .contains("exceeds 8 bytes"));
        assert!(
            decode_parts(Protocol::OpenAI, &[b": 123\n", b": 456\n", chunk], 9)
                .unwrap_err()
                .contains("exceeds 9 bytes")
        );
    }
}
