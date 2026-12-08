//! Minimal FTP server (RFC 959 + RFC 2428 EPSV/EPRT + RFC 3659 SIZE/MDTM/REST).
//!
//! Paths: `/<params>/<name>` where `<params>` is `size=N,seed=S[,rate=B]
//! [,drop_after=N][,stall_after=N][,stall_ms=N][,id=K]`. Server-wide options
//! (connection cap, REST support, credentials) come from [`FtpOptions`].
//!
//! [`FtpOptions`]: crate::FtpOptions

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use crate::faults::Faults;
use crate::http::{PumpEnd, Sink, StreamPlan, pump, record_sent};
use crate::state::{ReqLog, State};

const DATA_ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);

struct ActiveFtp(Arc<State>);

impl Drop for ActiveFtp {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        g.ftp_active = g.ftp_active.saturating_sub(1);
    }
}

pub(crate) async fn run_ftp(listener: TcpListener, st: Arc<State>) {
    let mut sessions = JoinSet::new();
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            continue;
        };
        let allowed = {
            let mut g = st.lock();
            g.global.ftp_accepts += 1;
            if st.ftp.max_conns.is_some_and(|m| g.ftp_active >= m) {
                g.global.ftp_rejected += 1;
                false
            } else {
                g.ftp_active += 1;
                true
            }
        };
        if !allowed {
            sessions.spawn(async move {
                let _ = stream
                    .write_all(b"421 Too many connections, try later\r\n")
                    .await;
                let _ = stream.shutdown().await;
            });
            continue;
        }
        let st = st.clone();
        sessions.spawn(async move {
            let _active = ActiveFtp(st.clone());
            let conn_id = st.next_conn_id();
            let _ = session(stream, conn_id, st).await;
        });
        while sessions.try_join_next().is_some() {}
    }
}

/// Parse `/<params>/<name>` (leading slash optional).
fn parse_path(p: &str) -> Option<(String, Faults)> {
    let p = p.trim().trim_start_matches('/');
    let (params, name) = p.split_once('/')?;
    let f = Faults::from_list(params).ok()?;
    let name = name.trim_matches('/').to_string();
    if name.is_empty() {
        return None;
    }
    Some((name, f))
}

async fn reply(w: &mut OwnedWriteHalf, line: &str) -> io::Result<()> {
    w.write_all(line.as_bytes()).await?;
    w.write_all(b"\r\n").await
}

enum DataTarget {
    None,
    Passive(TcpListener),
    Active(SocketAddr),
}

#[expect(clippy::too_many_lines, reason = "split in pass 3 (testsrv routes)")]
async fn session(stream: TcpStream, conn_id: u64, st: Arc<State>) -> io::Result<()> {
    let local_ip = stream.local_addr()?.ip();
    let (rd, mut w) = stream.into_split();
    let mut lines = BufReader::new(rd).lines();
    reply(&mut w, "220 rdm-testsrv FTP ready").await?;

    let mut user: Option<String> = None;
    let mut logged_in = false;
    let mut rest: u64 = 0;
    let mut data = DataTarget::None;
    let mut transfer: Option<JoinHandle<PumpEnd>> = None;

    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else { break };
                let line = line.trim_end().to_string();
                let (cmd, arg) = line.split_once(' ').unwrap_or((line.as_str(), ""));
                let cmd = cmd.to_ascii_uppercase();
                let arg = arg.trim();
                let needs_login = !matches!(cmd.as_str(), "USER" | "PASS" | "QUIT" | "FEAT" | "SYST" | "OPTS" | "NOOP");
                if needs_login && !logged_in {
                    reply(&mut w, "530 Not logged in").await?;
                    continue;
                }
                match cmd.as_str() {
                    "USER" => {
                        user = Some(arg.to_string());
                        reply(&mut w, "331 Password required").await?;
                    }
                    "PASS" => {
                        let ok = match &st.ftp.credentials {
                            None => true,
                            Some((u, p)) => user.as_deref() == Some(u.as_str()) && arg == p,
                        };
                        if ok {
                            logged_in = true;
                            reply(&mut w, "230 Logged in").await?;
                        } else {
                            reply(&mut w, "530 Login incorrect").await?;
                        }
                    }
                    "SYST" => reply(&mut w, "215 UNIX Type: L8").await?,
                    "FEAT" => {
                        let rest_feat = if st.ftp.no_rest { "" } else { " REST STREAM\r\n" };
                        let msg = format!("211-Features\r\n SIZE\r\n MDTM\r\n EPSV\r\n UTF8\r\n{rest_feat}211 End");
                        reply(&mut w, &msg).await?;
                    }
                    "OPTS" | "TYPE" | "MODE" | "STRU" | "NOOP" => reply(&mut w, "200 OK").await?,
                    "PWD" => reply(&mut w, "257 \"/\" is the current directory").await?,
                    "CWD" | "CDUP" => reply(&mut w, "250 OK").await?,
                    "PASV" => {
                        let IpAddr::V4(v4) = local_ip else {
                            reply(&mut w, "425 Use EPSV on IPv6").await?;
                            continue;
                        };
                        let l = TcpListener::bind((local_ip, 0)).await?;
                        let port = l.local_addr()?.port();
                        let o = v4.octets();
                        let msg = format!(
                            "227 Entering Passive Mode ({},{},{},{},{},{})",
                            o[0], o[1], o[2], o[3], port >> 8, port & 0xff
                        );
                        data = DataTarget::Passive(l);
                        reply(&mut w, &msg).await?;
                    }
                    "EPSV" => {
                        let l = TcpListener::bind((local_ip, 0)).await?;
                        let port = l.local_addr()?.port();
                        data = DataTarget::Passive(l);
                        reply(&mut w, &format!("229 Entering Extended Passive Mode (|||{port}|)")).await?;
                    }
                    "PORT" => match parse_port(arg) {
                        Some(a) => {
                            data = DataTarget::Active(a);
                            reply(&mut w, "200 PORT OK").await?;
                        }
                        None => reply(&mut w, "501 Bad PORT").await?,
                    },
                    "EPRT" => match parse_eprt(arg) {
                        Some(a) => {
                            data = DataTarget::Active(a);
                            reply(&mut w, "200 EPRT OK").await?;
                        }
                        None => reply(&mut w, "501 Bad EPRT").await?,
                    },
                    "SIZE" => match parse_path(arg) {
                        Some((_, f)) => reply(&mut w, &format!("213 {}", f.size.unwrap_or(1 << 20))).await?,
                        None => reply(&mut w, "550 No such file").await?,
                    },
                    "MDTM" => match parse_path(arg) {
                        Some((name, f)) => {
                            let key = f.id.clone().unwrap_or(name);
                            let v = st.version(&key);
                            // 2024-01-01T00:00:00Z + v hours, as YYYYMMDDHHMMSS.
                            let days = v / 24;
                            let msg = format!("213 202401{:02}{:02}0000", 1 + days.min(30), v % 24);
                            reply(&mut w, &msg).await?;
                        }
                        None => reply(&mut w, "550 No such file").await?,
                    },
                    "REST" => {
                        if st.ftp.no_rest {
                            reply(&mut w, "502 REST not implemented").await?;
                        } else if let Ok(n) = arg.parse::<u64>() {
                            rest = n;
                            reply(&mut w, &format!("350 Restarting at {n}")).await?;
                        } else {
                            reply(&mut w, "501 Bad REST").await?;
                        }
                    }
                    "RETR" => {
                        if transfer.is_some() {
                            reply(&mut w, "425 Transfer already in progress").await?;
                            continue;
                        }
                        let Some((name, f)) = parse_path(arg) else {
                            reply(&mut w, "550 No such file").await?;
                            continue;
                        };
                        let size = f.size.unwrap_or(1 << 20);
                        let from = std::mem::take(&mut rest);
                        if from > size {
                            reply(&mut w, "554 Restart offset beyond end of file").await?;
                            continue;
                        }
                        let sock = match std::mem::replace(&mut data, DataTarget::None) {
                            DataTarget::Passive(l) => match timeout(DATA_ACCEPT_TIMEOUT, l.accept()).await {
                                Ok(Ok((s, _))) => Some(s),
                                _ => None,
                            },
                            DataTarget::Active(a) => TcpStream::connect(a).await.ok(),
                            DataTarget::None => None,
                        };
                        let Some(sock) = sock else {
                            reply(&mut w, "425 Can't open data connection").await?;
                            continue;
                        };
                        let key = f.id.clone().unwrap_or(name);
                        let (version, idx) = {
                            let mut g = st.lock();
                            let ks = g.keys.entry(key.clone()).or_default();
                            ks.requests += 1;
                            ks.conn_ids.insert(conn_id);
                            let n = ks.requests;
                            ks.log.push(ReqLog {
                                n,
                                conn_id,
                                method: "RETR".into(),
                                range: Some(format!("rest={from}")),
                                status: 150,
                                served: (from < size).then(|| (from, size - 1)),
                                ..ReqLog::default()
                            });
                            *ks.statuses.entry(150).or_default() += 1;
                            (ks.version, ks.log.len() - 1)
                        };
                        reply(&mut w, &format!("150 Opening BINARY mode data connection ({} bytes)", size - from)).await?;
                        let plan = StreamPlan {
                            seed: f.seed.unwrap_or(0),
                            version,
                            from,
                            len: size - from,
                            rate: f.rate,
                            agg: None,
                            drop_after: f.drop_after,
                            stall_after: f.stall_after,
                            stall_ms: f.stall_ms,
                        };
                        let st2 = st.clone();
                        transfer = Some(tokio::spawn(async move {
                            let mut sink = Sink::Tcp(sock);
                            let end = pump(&mut sink, &plan, |n| record_sent(&st2, &key, idx, n)).await;
                            if let Sink::Tcp(mut s) = sink
                                && end == PumpEnd::Complete {
                                    let _ = s.shutdown().await;
                                }
                            end
                        }));
                    }
                    "ABOR" => match transfer.take() {
                        Some(h) if h.is_finished() => {
                            let _ = h.await;
                            reply(&mut w, "226 Closing data connection").await?;
                        }
                        Some(h) => {
                            h.abort();
                            let _ = h.await;
                            reply(&mut w, "426 Transfer aborted").await?;
                            reply(&mut w, "226 ABOR successful").await?;
                        }
                        None => reply(&mut w, "225 No transfer to abort").await?,
                    },
                    "QUIT" => {
                        if let Some(h) = transfer.take() {
                            h.abort();
                        }
                        reply(&mut w, "221 Bye").await?;
                        break;
                    }
                    _ => reply(&mut w, "502 Command not implemented").await?,
                }
            }
            end = async { match transfer.as_mut() { Some(h) => h.await, None => std::future::pending().await } }, if transfer.is_some() => {
                transfer = None;
                match end {
                    Ok(PumpEnd::Complete) => reply(&mut w, "226 Transfer complete").await?,
                    _ => reply(&mut w, "426 Connection closed; transfer aborted").await?,
                }
            }
        }
    }
    Ok(())
}

fn parse_port(arg: &str) -> Option<SocketAddr> {
    // PORT h1,h2,h3,h4,p1,p2: each number is one byte.
    let n: Vec<u8> = arg
        .split(',')
        .map(|x| x.trim().parse().ok())
        .collect::<Option<_>>()?;
    let [a, b, c, d, p1, p2] = n[..] else {
        return None;
    };
    Some(SocketAddr::new(
        IpAddr::from([a, b, c, d]),
        u16::from_be_bytes([p1, p2]),
    ))
}

fn parse_eprt(arg: &str) -> Option<SocketAddr> {
    let d = arg.chars().next()?;
    let parts: Vec<&str> = arg.split(d).collect();
    // "", proto, addr, port, ""
    if parts.len() < 5 {
        return None;
    }
    let ip: IpAddr = parts[2].parse().ok()?;
    let port: u16 = parts[3].parse().ok()?;
    Some(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_parsing() {
        let (name, f) = parse_path("/size=1K,seed=9/a.bin").unwrap();
        assert_eq!(name, "a.bin");
        assert_eq!((f.size, f.seed), (Some(1024), Some(9)));
        assert!(parse_path("/a.bin").is_none());
    }

    #[test]
    fn port_parsing() {
        assert_eq!(
            parse_port("127,0,0,1,4,1"),
            Some("127.0.0.1:1025".parse().unwrap())
        );
        assert_eq!(
            parse_eprt("|1|127.0.0.1|2121|"),
            Some("127.0.0.1:2121".parse().unwrap())
        );
        assert_eq!(
            parse_eprt("|2|::1|2121|"),
            Some("[::1]:2121".parse().unwrap())
        );
    }
}
