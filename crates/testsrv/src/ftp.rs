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
use crate::state::{ReqLog, State};
use crate::stream::{PumpEnd, Sink, StreamPlan, pump, record_sent};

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

async fn session(stream: TcpStream, conn_id: u64, st: Arc<State>) -> io::Result<()> {
    let local_ip = stream.local_addr()?.ip();
    let (rd, w) = stream.into_split();
    let mut lines = BufReader::new(rd).lines();
    let mut s = Session {
        st,
        conn_id,
        local_ip,
        w,
        user: None,
        logged_in: false,
        rest: 0,
        data: DataTarget::None,
        transfer: None,
    };
    s.reply("220 rdm-testsrv FTP ready").await?;
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else { break };
                if !s.command(line.trim_end()).await? {
                    break;
                }
            }
            end = async {
                match s.transfer.as_mut() {
                    Some(h) => h.await,
                    None => std::future::pending().await,
                }
            }, if s.transfer.is_some() => {
                s.transfer = None;
                match end {
                    Ok(PumpEnd::Complete) => s.reply("226 Transfer complete").await?,
                    _ => s.reply("426 Connection closed; transfer aborted").await?,
                }
            }
        }
    }
    Ok(())
}

/// One control connection.
struct Session {
    st: Arc<State>,
    conn_id: u64,
    local_ip: IpAddr,
    w: OwnedWriteHalf,
    user: Option<String>,
    logged_in: bool,
    /// The offset `REST` set for the next `RETR`.
    rest: u64,
    data: DataTarget,
    transfer: Option<JoinHandle<PumpEnd>>,
}

impl Session {
    async fn reply(&mut self, line: &str) -> io::Result<()> {
        reply(&mut self.w, line).await
    }

    /// Answer one command line. False: the client said goodbye.
    async fn command(&mut self, line: &str) -> io::Result<bool> {
        let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
        let cmd = cmd.to_ascii_uppercase();
        let arg = arg.trim();
        let open = matches!(
            cmd.as_str(),
            "USER" | "PASS" | "QUIT" | "FEAT" | "SYST" | "OPTS" | "NOOP"
        );
        if !open && !self.logged_in {
            self.reply("530 Not logged in").await?;
            return Ok(true);
        }
        match cmd.as_str() {
            "USER" => {
                self.user = Some(arg.to_string());
                self.reply("331 Password required").await?;
            }
            "PASS" => self.login(arg).await?,
            "SYST" => self.reply("215 UNIX Type: L8").await?,
            "FEAT" => {
                let rest = if self.st.ftp.no_rest {
                    ""
                } else {
                    " REST STREAM\r\n"
                };
                let msg =
                    format!("211-Features\r\n SIZE\r\n MDTM\r\n EPSV\r\n UTF8\r\n{rest}211 End");
                self.reply(&msg).await?;
            }
            "OPTS" | "TYPE" | "MODE" | "STRU" | "NOOP" => self.reply("200 OK").await?,
            "PWD" => self.reply("257 \"/\" is the current directory").await?,
            "CWD" | "CDUP" => self.reply("250 OK").await?,
            "PASV" => self.passive(false).await?,
            "EPSV" => self.passive(true).await?,
            "PORT" | "EPRT" => self.active(&cmd, arg).await?,
            "SIZE" => match parse_path(arg) {
                Some((_, f)) => {
                    let msg = format!("213 {}", f.size.unwrap_or(1 << 20));
                    self.reply(&msg).await?;
                }
                None => self.reply("550 No such file").await?,
            },
            "MDTM" => self.mdtm(arg).await?,
            "REST" => self.rest_at(arg).await?,
            "RETR" => self.retr(arg).await?,
            "ABOR" => self.abort().await?,
            "QUIT" => {
                if let Some(h) = self.transfer.take() {
                    h.abort();
                }
                self.reply("221 Bye").await?;
                return Ok(false);
            }
            _ => self.reply("502 Command not implemented").await?,
        }
        Ok(true)
    }

    async fn login(&mut self, pass: &str) -> io::Result<()> {
        let ok = match &self.st.ftp.credentials {
            None => true,
            Some((u, p)) => self.user.as_deref() == Some(u.as_str()) && pass == p,
        };
        if ok {
            self.logged_in = true;
            self.reply("230 Logged in").await
        } else {
            self.reply("530 Login incorrect").await
        }
    }

    /// `PASV` (IPv4 only) or `EPSV`: listen for the data connection.
    async fn passive(&mut self, extended: bool) -> io::Result<()> {
        let v4 = match self.local_ip {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) if !extended => return self.reply("425 Use EPSV on IPv6").await,
            IpAddr::V6(_) => None,
        };
        let l = TcpListener::bind((self.local_ip, 0)).await?;
        let port = l.local_addr()?.port();
        self.data = DataTarget::Passive(l);
        let msg = match v4 {
            Some(v4) if !extended => {
                let o = v4.octets();
                format!(
                    "227 Entering Passive Mode ({},{},{},{},{},{})",
                    o[0],
                    o[1],
                    o[2],
                    o[3],
                    port >> 8,
                    port & 0xff
                )
            }
            _ => format!("229 Entering Extended Passive Mode (|||{port}|)"),
        };
        self.reply(&msg).await
    }

    /// `PORT` or `EPRT`: connect to the client for the data.
    async fn active(&mut self, cmd: &str, arg: &str) -> io::Result<()> {
        let addr = if cmd == "PORT" {
            parse_port(arg)
        } else {
            parse_eprt(arg)
        };
        match addr {
            Some(a) => {
                self.data = DataTarget::Active(a);
                self.reply(&format!("200 {cmd} OK")).await
            }
            None => self.reply(&format!("501 Bad {cmd}")).await,
        }
    }

    async fn mdtm(&mut self, arg: &str) -> io::Result<()> {
        let Some((name, f)) = parse_path(arg) else {
            return self.reply("550 No such file").await;
        };
        let v = self.st.version(&f.id.clone().unwrap_or(name));
        // 2024-01-01T00:00:00Z + v hours, as YYYYMMDDHHMMSS.
        let days = v / 24;
        let msg = format!("213 202401{:02}{:02}0000", 1 + days.min(30), v % 24);
        self.reply(&msg).await
    }

    async fn rest_at(&mut self, arg: &str) -> io::Result<()> {
        if self.st.ftp.no_rest {
            return self.reply("502 REST not implemented").await;
        }
        match arg.parse::<u64>() {
            Ok(n) => {
                self.rest = n;
                self.reply(&format!("350 Restarting at {n}")).await
            }
            Err(_) => self.reply("501 Bad REST").await,
        }
    }

    /// The data connection set up by the last `PASV`, `EPSV`, `PORT` or `EPRT`.
    async fn data_socket(&mut self) -> Option<TcpStream> {
        match std::mem::replace(&mut self.data, DataTarget::None) {
            DataTarget::Passive(l) => match timeout(DATA_ACCEPT_TIMEOUT, l.accept()).await {
                Ok(Ok((s, _))) => Some(s),
                _ => None,
            },
            DataTarget::Active(a) => TcpStream::connect(a).await.ok(),
            DataTarget::None => None,
        }
    }

    async fn retr(&mut self, arg: &str) -> io::Result<()> {
        if self.transfer.is_some() {
            return self.reply("425 Transfer already in progress").await;
        }
        let Some((name, f)) = parse_path(arg) else {
            return self.reply("550 No such file").await;
        };
        let size = f.size.unwrap_or(1 << 20);
        let from = std::mem::take(&mut self.rest);
        if from > size {
            return self.reply("554 Restart offset beyond end of file").await;
        }
        let Some(sock) = self.data_socket().await else {
            return self.reply("425 Can't open data connection").await;
        };
        let key = f.id.clone().unwrap_or(name);
        let (version, idx) = self.log_retr(&key, from, size);
        let msg = format!(
            "150 Opening BINARY mode data connection ({} bytes)",
            size - from
        );
        self.reply(&msg).await?;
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
        let st = self.st.clone();
        self.transfer = Some(tokio::spawn(async move {
            let mut sink = Sink::Tcp(sock);
            let end = pump(&mut sink, &plan, |n| record_sent(&st, &key, idx, n)).await;
            if let Sink::Tcp(mut s) = sink
                && end == PumpEnd::Complete
            {
                let _ = s.shutdown().await;
            }
            end
        }));
        Ok(())
    }

    /// Count the request in the key's stats. Returns the file version and the
    /// log entry.
    fn log_retr(&self, key: &str, from: u64, size: u64) -> (u64, usize) {
        let mut g = self.st.lock();
        let ks = g.keys.entry(key.to_string()).or_default();
        ks.requests += 1;
        ks.conn_ids.insert(self.conn_id);
        let n = ks.requests;
        ks.log.push(ReqLog {
            n,
            conn_id: self.conn_id,
            method: "RETR".into(),
            range: Some(format!("rest={from}")),
            status: 150,
            served: (from < size).then(|| (from, size - 1)),
            ..ReqLog::default()
        });
        *ks.statuses.entry(150).or_default() += 1;
        (ks.version, ks.log.len() - 1)
    }

    async fn abort(&mut self) -> io::Result<()> {
        match self.transfer.take() {
            Some(h) if h.is_finished() => {
                let _ = h.await;
                self.reply("226 Closing data connection").await
            }
            Some(h) => {
                h.abort();
                let _ = h.await;
                self.reply("426 Transfer aborted").await?;
                self.reply("226 ABOR successful").await
            }
            None => self.reply("225 No transfer to abort").await,
        }
    }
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
