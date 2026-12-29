use crate::local;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io::Read,
    time::Duration,
};

pub(crate) const BOUNDARY: &str = "appbox-frame";

pub(crate) struct FrameStream {
    id: String,
    buffer: Vec<u8>,
    started: bool,
    last_frame_hash: Option<u64>,
}

impl FrameStream {
    pub(crate) fn new(id: String) -> Self {
        Self {
            id,
            buffer: Vec::new(),
            started: false,
            last_frame_hash: None,
        }
    }
}

impl Read for FrameStream {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.buffer.is_empty() {
            let frame = loop {
                let data = match local::request(&self.id, &["frame".into()]) {
                    Ok(Value::String(data)) => data,
                    Ok(_) | Err(_) => return Ok(0),
                };
                let Ok(frame) = STANDARD.decode(data) else {
                    return Ok(0);
                };
                let mut hasher = DefaultHasher::new();
                frame.hash(&mut hasher);
                let hash = hasher.finish();
                if self.last_frame_hash == Some(hash) {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                self.last_frame_hash = Some(hash);
                break frame;
            };
            let header = if self.started {
                format!(
                    "\r\n--{BOUNDARY}\r\nContent-Type: image/png\r\nContent-Length: {}\r\nCache-Control: no-cache\r\n\r\n",
                    frame.len()
                )
            } else {
                self.started = true;
                format!(
                    "--{BOUNDARY}\r\nContent-Type: image/png\r\nContent-Length: {}\r\nCache-Control: no-cache\r\n\r\n",
                    frame.len()
                )
            };
            self.buffer.extend_from_slice(header.as_bytes());
            self.buffer.extend_from_slice(&frame);
            std::thread::sleep(Duration::from_millis(100));
        }
        let count = output.len().min(self.buffer.len());
        output[..count].copy_from_slice(&self.buffer[..count]);
        self.buffer.drain(..count);
        Ok(count)
    }
}
