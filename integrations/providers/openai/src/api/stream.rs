use super::*;
use std::collections::VecDeque;

/// Incremental lossless JSON event stream. Dropping it closes the request.
pub struct Events {
    response: Response,
    chat: bool,
    done: bool,
    pending: VecDeque<u8>,
    line: Vec<u8>,
    data: Vec<u8>,
    after_cr: bool,
    remaining: usize,
}
impl Events {
    pub(super) fn new(response: Response, chat: bool) -> Self {
        Self {
            response,
            chat,
            done: false,
            pending: VecDeque::new(),
            line: vec![],
            data: vec![],
            after_cr: false,
            remaining: LIMIT,
        }
    }
    /// Raw API errors and incomplete events are not successful model results.
    /// A transport EOF before a terminal event is a protocol error.
    pub async fn next_event(&mut self) -> Result<Option<Value>> {
        if self.done {
            return Ok(None);
        }
        loop {
            if self.pending.is_empty() {
                let chunk = self
                    .response
                    .chunk()
                    .await
                    .map_err(failure)?
                    .ok_or(Error::Protocol)?;
                self.remaining = self
                    .remaining
                    .checked_sub(chunk.len())
                    .ok_or(Error::StreamLimit)?;
                self.pending.extend(chunk);
            }
            let Some(byte) = self.pending.pop_front() else {
                continue;
            };
            let cr = std::mem::replace(&mut self.after_cr, byte == b'\r');
            if cr && byte == b'\n' {
                continue;
            }
            if !matches!(byte, b'\r' | b'\n') {
                self.line.push(byte);
                continue;
            }
            if !self.line.is_empty() {
                if let Some(data) = self.line.strip_prefix(b"data:") {
                    if !self.data.is_empty() {
                        self.data.push(b'\n')
                    }
                    self.data
                        .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                }
                self.line.clear();
                continue;
            }
            if self.data.is_empty() {
                continue;
            }
            let data = std::mem::take(&mut self.data);
            if data == b"[DONE]" {
                self.done = true;
                return if self.chat {
                    Ok(None)
                } else {
                    Err(Error::Protocol)
                };
            }
            let event = parse_unique_json::<true>(&data).map_err(|_| Error::Protocol)?;
            if !event.is_object() {
                return Err(Error::Protocol);
            }
            if !self.chat {
                self.done = matches!(
                    event["type"].as_str(),
                    Some(
                        "response.completed"
                            | "response.incomplete"
                            | "response.failed"
                            | "response.cancelled"
                            | "error"
                    )
                );
            }
            return Ok(Some(event));
        }
    }
}
