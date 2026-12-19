//! IPC protocol between the host and its clients (GUI, `rdm-cli`, `rdm-nmh`).
//!
//! Transport: local socket (Unix domain socket / Windows named pipe) carrying
//! length-prefixed JSON-RPC 2.0. Each frame is a 4-byte big-endian length followed by
//! a UTF-8 JSON body. The protocol is versioned by [`PROTOCOL_VERSION`].
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use serde::{Deserialize, Serialize};

pub mod api;
#[cfg(feature = "client")]
pub mod local;
pub mod text;

/// Bumped on any incompatible change to method names, params, or results.
pub const PROTOCOL_VERSION: u32 = 2;

/// The JSON-RPC method of an event sent to a subscribed socket client.
pub const EVENT_METHOD: &str = "app.event";

/// Upper bound for one frame, matching the browser native-messaging limit.
pub const MAX_FRAME_BYTES: u32 = 1024 * 1024;

/// JSON-RPC 2.0 request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    pub id: Option<u64>,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// JSON-RPC 2.0 response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("rpc error {code}: {message}")]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

/// Encode a frame: 4-byte big-endian length + JSON.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(msg)?;
    let len = u32::try_from(body.len()).map_err(|_| FrameError::TooLarge)?;
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge);
    }
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Frame encoding/decoding errors.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame exceeds {MAX_FRAME_BYTES} bytes")]
    TooLarge,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_has_length_prefix() {
        let req = Request {
            jsonrpc: "2.0".into(),
            id: Some(1),
            method: "host.version".into(),
            params: serde_json::Value::Null,
        };
        let f = encode_frame(&req).unwrap();
        let len = u32::from_be_bytes([f[0], f[1], f[2], f[3]]) as usize;
        assert_eq!(len, f.len() - 4);
        let back: Request = serde_json::from_slice(&f[4..]).unwrap();
        assert_eq!(back, req);
    }
}
