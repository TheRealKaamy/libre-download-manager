//! The admin API: scripts, edges, stats and resets.

use std::sync::Arc;

use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;

use crate::faults::{Script, percent_decode};
use crate::state::{EdgeConfig, State};

use super::{RespBody, json, text};

pub(super) async fn admin(
    req: Request<Incoming>,
    rest: &str,
    query: &str,
    st: &Arc<State>,
) -> Response<RespBody> {
    let method = req.method().clone();
    let body = match req.into_body().collect().await {
        Ok(c) => c.to_bytes(),
        Err(_) => return text(StatusCode::BAD_REQUEST, "unreadable body"),
    };
    let arg = |prefix: &str| rest.strip_prefix(prefix).map(percent_decode);
    match method {
        Method::GET if rest == "stats" => {
            let key = query
                .split('&')
                .find_map(|p| p.strip_prefix("key="))
                .map(percent_decode);
            match key {
                Some(k) => json(&st.stats(&k)),
                None => json(&st.all_stats()),
            }
        }
        Method::GET if rest == "global" => json(&st.global_stats()),
        Method::POST => {
            if let Some(key) = arg("script/") {
                match serde_json::from_slice::<Script>(&body) {
                    Ok(s) => {
                        st.set_script(&key, s);
                        json(&serde_json::json!({"ok": true}))
                    }
                    Err(e) => text(StatusCode::BAD_REQUEST, &e.to_string()),
                }
            } else if let Some(key) = arg("bump/") {
                json(&serde_json::json!({"version": st.bump(&key)}))
            } else if let Some(i) = arg("edge/") {
                let Ok(i) = i.parse::<usize>() else {
                    return text(StatusCode::BAD_REQUEST, "bad edge index");
                };
                match serde_json::from_slice::<EdgeConfig>(&body) {
                    Ok(cfg) => {
                        if st.set_edge(i, cfg) {
                            json(&serde_json::json!({"ok": true}))
                        } else {
                            text(StatusCode::NOT_FOUND, "no such edge")
                        }
                    }
                    Err(e) => text(StatusCode::BAD_REQUEST, &e.to_string()),
                }
            } else if rest == "tls" {
                #[derive(serde::Deserialize)]
                struct Tls {
                    handshake_delay_ms: u64,
                }
                match serde_json::from_slice::<Tls>(&body) {
                    Ok(t) => {
                        st.set_tls_handshake_delay(t.handshake_delay_ms);
                        json(&serde_json::json!({"ok": true}))
                    }
                    Err(e) => text(StatusCode::BAD_REQUEST, &e.to_string()),
                }
            } else if rest == "expire-all" {
                st.expire_all_tokens();
                json(&serde_json::json!({"ok": true}))
            } else if rest == "reset" {
                st.reset();
                json(&serde_json::json!({"ok": true}))
            } else {
                text(StatusCode::NOT_FOUND, "unknown admin endpoint")
            }
        }
        _ => text(StatusCode::NOT_FOUND, "unknown admin endpoint"),
    }
}
