use std::net::SocketAddr;
use std::time::Duration;

use rdm_testsrv::{FtpOptions, TestServer, content};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

struct Ctl {
    r: BufReader<OwnedReadHalf>,
    w: OwnedWriteHalf,
}

impl Ctl {
    async fn connect(addr: SocketAddr) -> (Self, String) {
        let s = TcpStream::connect(addr).await.unwrap();
        let (r, w) = s.into_split();
        let mut c = Ctl {
            r: BufReader::new(r),
            w,
        };
        let greet = c.read_reply().await;
        (c, greet)
    }

    /// Read one (possibly multi-line) reply; returns the final line.
    async fn read_reply(&mut self) -> String {
        let mut line = String::new();
        self.r.read_line(&mut line).await.unwrap();
        if line.len() >= 4 && &line[3..4] == "-" {
            let code = line[..3].to_string();
            loop {
                line.clear();
                self.r.read_line(&mut line).await.unwrap();
                if line.starts_with(&format!("{code} ")) {
                    break;
                }
            }
        }
        line.trim_end().to_string()
    }

    async fn cmd(&mut self, c: &str) -> String {
        self.w
            .write_all(format!("{c}\r\n").as_bytes())
            .await
            .unwrap();
        self.read_reply().await
    }

    async fn login(&mut self) {
        assert!(self.cmd("USER anonymous").await.starts_with("331"));
        assert!(self.cmd("PASS x").await.starts_with("230"));
        assert!(self.cmd("TYPE I").await.starts_with("200"));
    }

    async fn epsv(&mut self) -> TcpStream {
        let r = self.cmd("EPSV").await;
        assert!(r.starts_with("229"), "{r}");
        let port: u16 = r
            .split("|||")
            .nth(1)
            .unwrap()
            .trim_end_matches(")")
            .trim_end_matches('|')
            .parse()
            .unwrap();
        TcpStream::connect(("127.0.0.1", port)).await.unwrap()
    }
}

fn opts() -> FtpOptions {
    FtpOptions::default()
}

#[tokio::test]
async fn login_size_rest_retr_epsv() {
    let srv = TestServer::builder()
        .ftp_options(opts())
        .start()
        .await
        .unwrap();
    let (mut c, greet) = Ctl::connect(srv.ftp_addr().unwrap()).await;
    assert!(greet.starts_with("220"));
    assert!(
        c.cmd("SIZE /size=1K/a").await.starts_with("530"),
        "must log in first"
    );
    c.login().await;
    assert!(c.cmd("FEAT").await.starts_with("211"));
    assert_eq!(c.cmd("SIZE /size=200000,seed=4/a.bin").await, "213 200000");
    assert!(c.cmd("REST 1000").await.starts_with("350"));
    let mut data = c.epsv().await;
    assert!(
        c.cmd("RETR /size=200000,seed=4/a.bin")
            .await
            .starts_with("150")
    );
    let mut buf = Vec::new();
    data.read_to_end(&mut buf).await.unwrap();
    assert_eq!(buf, content::bytes(4, 0, 1000, 199_000));
    assert!(c.read_reply().await.starts_with("226"));

    // Reuse the logged-in control connection for a second range (PASV this time).
    let r = c.cmd("PASV").await;
    let nums: Vec<u16> = r[r.find('(').unwrap() + 1..r.find(')').unwrap()]
        .split(',')
        .map(|x| x.parse().unwrap())
        .collect();
    let mut data = TcpStream::connect(("127.0.0.1", (nums[4] << 8) | nums[5]))
        .await
        .unwrap();
    assert!(
        c.cmd("RETR /size=200000,seed=4/a.bin")
            .await
            .starts_with("150")
    );
    let mut buf = Vec::new();
    data.read_to_end(&mut buf).await.unwrap();
    assert_eq!(buf.len(), 200_000);
    assert!(c.read_reply().await.starts_with("226"));
    let st = srv.stats("a.bin");
    assert_eq!((st.requests, st.connections), (2, 1));
    assert!(c.cmd("QUIT").await.starts_with("221"));
}

#[tokio::test]
async fn active_mode_port() {
    let srv = TestServer::builder().ftp(true).start().await.unwrap();
    let (mut c, _) = Ctl::connect(srv.ftp_addr().unwrap()).await;
    c.login().await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p = l.local_addr().unwrap().port();
    assert!(
        c.cmd(&format!("PORT 127,0,0,1,{},{}", p >> 8, p & 0xff))
            .await
            .starts_with("200")
    );
    c.w.write_all(b"RETR /size=5000/p.bin\r\n").await.unwrap();
    let (mut data, _) = l.accept().await.unwrap();
    assert!(c.read_reply().await.starts_with("150"));
    let mut buf = Vec::new();
    data.read_to_end(&mut buf).await.unwrap();
    assert_eq!(buf, content::bytes(0, 0, 0, 5000));
    assert!(c.read_reply().await.starts_with("226"));
}

#[tokio::test]
async fn connection_limit_and_no_rest() {
    let srv = TestServer::builder()
        .ftp_options(FtpOptions {
            max_conns: Some(1),
            no_rest: true,
            credentials: None,
        })
        .start()
        .await
        .unwrap();
    let (mut c1, g1) = Ctl::connect(srv.ftp_addr().unwrap()).await;
    assert!(g1.starts_with("220"));
    let (_c2, g2) = Ctl::connect(srv.ftp_addr().unwrap()).await;
    assert!(g2.starts_with("421"), "{g2}");
    c1.login().await;
    assert!(c1.cmd("REST 10").await.starts_with("502"));
    c1.cmd("QUIT").await;
    drop(c1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (_c3, g3) = Ctl::connect(srv.ftp_addr().unwrap()).await;
    assert!(g3.starts_with("220"), "slot must be released: {g3}");
    assert_eq!(srv.global_stats().ftp_rejected, 1);
}

#[tokio::test]
async fn abort_and_drop() {
    let srv = TestServer::builder().ftp(true).start().await.unwrap();
    let (mut c, _) = Ctl::connect(srv.ftp_addr().unwrap()).await;
    c.login().await;
    let _data = c.epsv().await;
    assert!(
        c.cmd("RETR /size=10M,rate=100000/slow.bin")
            .await
            .starts_with("150")
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(c.cmd("ABOR").await.starts_with("426"));
    assert!(c.read_reply().await.starts_with("226"));

    let mut data = c.epsv().await;
    assert!(
        c.cmd("RETR /size=100000,drop_after=3000/d.bin")
            .await
            .starts_with("150")
    );
    let mut buf = Vec::new();
    let _ = data.read_to_end(&mut buf).await;
    assert_eq!(buf.len(), 3000);
    assert!(c.read_reply().await.starts_with("426"));
}

#[tokio::test]
async fn credentials_enforced() {
    let srv = TestServer::builder()
        .ftp_options(FtpOptions {
            credentials: Some(("bob".into(), "pw".into())),
            ..opts()
        })
        .start()
        .await
        .unwrap();
    let (mut c, _) = Ctl::connect(srv.ftp_addr().unwrap()).await;
    c.cmd("USER bob").await;
    assert!(c.cmd("PASS nope").await.starts_with("530"));
    c.cmd("USER bob").await;
    assert!(c.cmd("PASS pw").await.starts_with("230"));
}
