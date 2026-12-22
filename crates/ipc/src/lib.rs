//! IPC protocol between the host and its clients (GUI, `ldm-cli`, `ldm-nmh`).
//!
//! Transport: local socket (Unix domain socket / Windows named pipe) carrying
//! length-prefixed JSON-RPC 2.0. Each frame is a 4-byte big-endian length followed by
//! a UTF-8 JSON body. The protocol is versioned by [`PROTOCOL_VERSION`].
#![warn(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use serde::{Deserialize, Serialize};

pub mod api;
#[cfg(feature = "client")]
pub mod local;
pub mod text;

/// Bumped on any incompatible change to method names, params, or results
/// (`docs/PROTOCOL.md`, "Compatibility").
pub const PROTOCOL_VERSION: u32 = 3;

/// The JSON-RPC method of an event sent to a subscribed socket client.
pub const EVENT_METHOD: &str = "app.event";

/// Upper bound for one frame on the local socket. It only guards against a
/// broken length prefix: a snapshot of a long download list is big (about
/// 1 KiB per download), and clients that need less ask for less
/// ([`api::ItemReq::Get`], [`api::QueueReq::List`]). The browser's own
/// 1 MiB limit applies only between `ldm-nmh` and the browser.
pub const MAX_FRAME_BYTES: u32 = 64 << 20;

/// JSON-RPC 2.0 request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Matches the answer to the request; `None` for a notification.
    pub id: Option<u64>,
    /// Like `items.add`.
    pub method: String,
    /// The method's parameters; `null` when it has none.
    #[serde(default)]
    pub params: serde_json::Value,
}

/// JSON-RPC 2.0 response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// The request's id.
    pub id: Option<u64>,
    /// The answer, on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// The error, on failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("rpc error {code}: {message}")]
pub struct RpcError {
    /// The error code (see [`api::ErrorCode::rpc_code`]).
    pub code: i64,
    /// What went wrong, for the user.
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
    /// The body is over [`MAX_FRAME_BYTES`].
    #[error("frame exceeds {MAX_FRAME_BYTES} bytes")]
    TooLarge,
    /// The value couldn't be turned into JSON.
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
            method: "app.snapshot".into(),
            params: serde_json::Value::Null,
        };
        let f = encode_frame(&req).unwrap();
        let len = u32::from_be_bytes([f[0], f[1], f[2], f[3]]) as usize;
        assert_eq!(len, f.len() - 4);
        let back: Request = serde_json::from_slice(&f[4..]).unwrap();
        assert_eq!(back, req);
    }
}
