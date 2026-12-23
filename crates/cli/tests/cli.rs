//! `ldm-cli` against an app in this process, over the real socket (loopback
//! testsrv, no internet).

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use ldm_catalog::Catalog;
use ldm_core::download::Policy;
use ldm_host::{Host, HostConfig, instance};
use ldm_ipc::api::{AppReq, ItemStatus, Reply, SettingsReq};
use ldm_ipc::local::Conn;
use ldm_testkit::{TmpDir, sha256_file, within};
use ldm_testsrv::{TestServer, content};

/// An app serving the socket for `dir`, ready to answer.
async fn app(dir: &Path) -> Arc<Host> {
    let h = Host::start(
        Arc::new(Catalog::open_in_memory().unwrap()),
        HostConfig::new(
            dir.to_path_buf(),
            Policy {
                max_attempts: 1,
                ..Policy::default()
            },
        ),
    )
    .await
    .unwrap();
    tokio::spawn(instance::serve(
        h.clone(),
        dir.to_path_buf(),
        instance::Clients::default(),
    ));
    within(async {
        while Conn::connect(dir).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    h
}

fn cli(state: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ldm-cli"));
    c.arg("--state-dir").arg(state).args(args);
    c
}

/// Run to the end (off the runtime threads).
async fn output(mut c: Command) -> Output {
    within(tokio::task::spawn_blocking(move || c.output().unwrap()))
        .await
        .unwrap()
}

/// The temp folder can have two spellings (short names on Windows, a link on
/// macOS), so compare what the paths lead to.
fn assert_same_file(got: &str, want: &Path) {
    assert_eq!(
        std::fs::canonicalize(got).unwrap(),
        std::fs::canonicalize(want).unwrap()
    );
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn get_downloads_through_the_app_and_a_second_copy_gets_a_new_name() {
    let srv = TestServer::start().await.unwrap();
    let dir = TmpDir::new("ldm-cli-", "get");
    let (state, dl) = (dir.join("state"), dir.join("dl"));
    std::fs::create_dir_all(&state).unwrap();
    let _app = app(&state).await;
    let url = srv.url("/file/a.bin?size=3MiB&seed=7");
    let dl_s = dl.to_str().unwrap();

    let out = output(cli(&state, &["get", &url, "-o", dl_s, "-q"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let path = text(&out.stdout).trim().to_string();
    assert!(!path.starts_with(r"\\?\"), "a path for people: {path}");
    assert_same_file(&path, &dl.join("a.bin"));
    assert_eq!(
        sha256_file(Path::new(&path)),
        content::sha256(3 << 20, 7, 0)
    );

    // The same address again, finished: a numbered copy, not a resume.
    let out = output(cli(&state, &["get", &url, "-o", dl_s, "-q"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_same_file(text(&out.stdout).trim(), &dl.join("a (1).bin"));

    // A failure comes back as a failure, with the reason.
    let bad = srv.url("/file/gone.bin?size=1MiB&status=404");
    let out = output(cli(&state, &["get", &bad, "-o", dl_s, "-q"])).await;
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("failed"),
        "{}",
        text(&out.stderr)
    );
    dir.remove();
}

/// Ctrl-C pauses (exit code 3); the same command again resumes and finishes.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_pauses_and_the_same_command_resumes() {
    let srv = TestServer::start().await.unwrap();
    let dir = TmpDir::new("ldm-cli-", "pause");
    let (state, dl) = (dir.join("state"), dir.join("dl"));
    std::fs::create_dir_all(&state).unwrap();
    let h = app(&state).await;
    let size: u64 = 8 << 20;
    let url = srv.url(&format!("/file/p.bin?size={size}&seed=3"));
    let dl_s = dl.to_str().unwrap();
    // Slow until the pause, so the download can't finish before Ctrl-C.
    let slow = ldm_testsrv::EdgeConfig {
        rate_override: Some(100_000),
        ..ldm_testsrv::EdgeConfig::default()
    };
    assert!(srv.set_edge(0, slow));

    let child = cli(&state, &["get", &url, "-o", dl_s, "-q"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Wait until it runs, then press Ctrl-C.
    within(async {
        while !*h.activity().borrow() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let pid = child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-INT", &pid])
            .status()
            .unwrap()
            .success()
    );
    let out = within(tokio::task::spawn_blocking(move || {
        child.wait_with_output().unwrap()
    }))
    .await
    .unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("paused at"));

    assert!(srv.set_edge(0, ldm_testsrv::EdgeConfig::default()));
    let out = output(cli(&state, &["get", &url, "-o", dl_s, "-q"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let path = dl.join("p.bin");
    assert_eq!(Path::new(text(&out.stdout).trim()), path);
    assert_eq!(sha256_file(&path), content::sha256(size, 3, 0));
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn queues_are_made_filled_listed_and_run_through_the_app() {
    let srv = TestServer::start().await.unwrap();
    let dir = TmpDir::new("ldm-cli-", "queue");
    let (state, dl) = (dir.join("state"), dir.join("dl"));
    std::fs::create_dir_all(&state).unwrap();
    let h = app(&state).await;
    let dl_s = dl.to_str().unwrap();
    let run = |args: &[&str]| cli(&state, args);

    let out = output(run(&["queue", "create", "night"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let (u1, u2) = (
        srv.url("/file/q1.bin?size=1MiB&seed=1"),
        srv.url("/file/q2.bin?size=1MiB&seed=2"),
    );
    let out = output(run(&["queue", "add", &u1, &u2, "-q", "night", "-o", dl_s])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let ids: Vec<String> = text(&out.stdout)
        .lines()
        .map(|l| l.split('\t').next().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    // Adding one again leaves it alone.
    let out = output(run(&["queue", "add", &u1, "-q", "night", "-o", dl_s])).await;
    assert!(text(&out.stderr).contains("already in the list"));

    let out = output(run(&["queue", "move", &ids[1], "0", "-q", "night"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = output(run(&[
        "queue",
        "set",
        "night",
        "--parallel",
        "1",
        "--start",
        "08:00",
        "--days",
        "mon,wed",
    ]))
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = output(run(&["queue", "list", "-q", "night"])).await;
    let list = text(&out.stdout);
    assert!(
        list.contains("[night] download queue, 1 at once, starts 08:00 mon,wed"),
        "{list}"
    );
    let q2 = list.find("q2.bin").unwrap();
    assert!(q2 < list.find("q1.bin").unwrap(), "moved first: {list}");

    let out = output(run(&["queue", "run", "-q", "night"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("completed 2, failed 0"));
    assert_eq!(
        sha256_file(&dl.join("q1.bin")),
        content::sha256(1 << 20, 1, 0)
    );
    assert_eq!(
        sha256_file(&dl.join("q2.bin")),
        content::sha256(1 << 20, 2, 0)
    );

    let out = output(run(&["queue", "remove", &ids[0]])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let Reply::Snapshot(s) = h.handle(AppReq::Snapshot).await.unwrap() else {
        panic!()
    };
    assert_eq!(s.items.len(), 1);
    assert_eq!(s.items[0].status, ItemStatus::Completed);
    assert!(dl.join("q1.bin").exists(), "removing keeps the file");
    dir.remove();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_quota_is_set_and_removed_through_the_app() {
    let dir = TmpDir::new("ldm-cli-", "quota");
    let h = app(&dir).await;
    let quota = || async {
        let Reply::Settings(s) = h.handle(SettingsReq::Get).await.unwrap() else {
            panic!()
        };
        s.quota
    };
    let out = output(cli(&dir, &["quota", "set", "500", "24"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let q = quota().await.unwrap();
    assert_eq!((q.limit_bytes, q.window_secs), (500_000_000, 24 * 3600));
    let out = output(cli(&dir, &["quota", "off"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(quota().await, None);
    dir.remove();
}

/// A list whose snapshot is far over the browser's 1 MiB message limit:
/// `ldm-cli` asks only for what it needs, and the snapshot still fits a frame.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_download_list_doesnt_stop_the_cli() {
    let srv = TestServer::start().await.unwrap();
    let dir = TmpDir::new("ldm-cli-", "long");
    let (state, dl) = (dir.join("state"), dir.join("dl"));
    std::fs::create_dir_all(&state).unwrap();
    let h = app(&state).await;
    // 2,000 paused downloads with long signed-looking addresses: about 3 MiB.
    let sig = "s".repeat(1200);
    h.manager()
        .db()
        .call(move |c| {
            for n in 0..2000 {
                let it = ldm_catalog::queues::NewItem {
                    url: format!("http://127.0.0.1:9/file/{n}.bin?sig={sig}"),
                    dest_dir: std::path::PathBuf::from("/nowhere"),
                    file_name: None,
                    headers: Vec::new(),
                    description: None,
                    category: None,
                    overwrite: false,
                };
                c.add_item(&it, &format!("old-{n}"))?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let mut conn = Conn::connect(&state).await.unwrap();
    let Reply::Snapshot(s) = conn.call(AppReq::Snapshot).await.unwrap() else {
        panic!()
    };
    assert_eq!(s.items.len(), 2000);
    assert!(s.items.iter().map(|i| i.url.len()).sum::<usize>() > 2 << 20);

    let url = srv.url("/file/new.bin?size=1MiB&seed=3");
    let dl_s = dl.to_str().unwrap();
    let out = output(cli(&state, &["get", &url, "-o", dl_s, "-q"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        sha256_file(&dl.join("new.bin")),
        content::sha256(1 << 20, 3, 0)
    );
    let out = output(cli(&state, &["queue", "list"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    h.shutdown().await;
    dir.remove();
}
