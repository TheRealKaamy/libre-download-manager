//! Minimal raw HTTP/1.1 client for testsrv's own tests.
#![allow(dead_code)]

use std::net::SocketAddr;

use bytes::Bytes;
use http::{HeaderMap, Request};
use http_body_util::{BodyExt, Empty};
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

pub struct Client {
    sr: SendRequest<Empty<Bytes>>,
    host: String,
}

#[derive(Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub error: Option<String>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

pub async fn connect(addr: SocketAddr) -> Client {
    let s = TcpStream::connect(addr).await.expect("connect");
    connect_io(TokioIo::new(s), addr.to_string()).await
}

pub async fn connect_io<I>(io: I, host: String) -> Client
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (sr, conn) = http1::handshake(io).await.expect("handshake");
    tokio::spawn(conn);
    Client { sr, host }
}

impl Client {
    pub async fn get(&mut self, pq: &str, headers: &[(&str, &str)]) -> Resp {
        self.req("GET", pq, headers).await
    }

    pub async fn req(&mut self, method: &str, pq: &str, headers: &[(&str, &str)]) -> Resp {
        let mut b = Request::builder()
            .method(method)
            .uri(pq)
            .header("host", &self.host);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let resp = self
            .sr
            .send_request(b.body(Empty::new()).unwrap())
            .await
            .expect("send");
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let mut body = resp.into_body();
        let mut buf = Vec::new();
        let mut error = None;
        while let Some(f) = body.frame().await {
            match f {
                Ok(fr) => {
                    if let Some(d) = fr.data_ref() {
                        buf.extend_from_slice(d);
                    }
                }
                Err(e) => {
                    error = Some(e.to_string());
                    break;
                }
            }
        }
        Resp {
            status,
            headers,
            body: buf,
            error,
        }
    }
}

/// One-shot GET on a fresh connection.
pub async fn get(addr: SocketAddr, pq: &str, headers: &[(&str, &str)]) -> Resp {
    connect(addr).await.get(pq, headers).await
}
