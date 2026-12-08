//! Soak test: the whole host (catalog on disk, manager, queues of work) against
//! testsrv with faults switched on, for minutes. Loopback only. Run with
//! `just soak [SECS]`; `RDM_SOAK_DIR` picks the disk (default: the temp folder),
//! `RDM_SOAK_SEED` repeats a run.
//!
//! What it does, all the time: keeps several downloads going (random sizes, rates,
//! latency, connection caps; dropped and stalled responses; failing first
//! requests), and meanwhile pauses and resumes some, removes some mid-way, takes
//! the network away and gives it back, pretends the computer woke from sleep, and
//! turns the global speed limit on and off. Every finished file is checked byte for
//! byte, then deleted.
//!
//! It fails on: a wrong file, a download that fails (all faults are recoverable),
//! a download stuck without progress, temp files left behind, or memory / open
//! files growing without bound.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rdm_catalog::Catalog;
use rdm_core::download::Policy;
use rdm_core::storage::remove_tree_within;
use rdm_host::{Host, HostConfig};
use rdm_ipc::api::{
    AddOutcome, AddRequest, Event, GlobalLimit, ItemId, ItemStatus, Reply, Request,
};
use rdm_ipc::api::{AppReq, ItemReq, SettingsReq};
use rdm_testsrv::{Faults, Script, TestServer, content};
use sha2::{Digest, Sha256};

/// Small, fast, good-enough randomness (xorshift64*), seeded per run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

struct Live {
    /// testsrv key (the file name).
    name: String,
    size: u64,
    seed: u64,
    last_received: u64,
    last_change: Instant,
}

#[derive(Default, Debug)]
struct Tally {
    added: u64,
    verified: u64,
    bytes: u64,
    removed_mid_way: u64,
    pauses: u64,
    offline: u64,
    wakes: u64,
    limit_toggles: u64,
}

fn rss_kib() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    s.lines()
        .find(|l| l.starts_with("VmRSS:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn open_fds() -> Option<usize> {
    Some(std::fs::read_dir("/proc/self/fd").ok()?.count())
}

fn part_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.to_string_lossy().ends_with(".rdm-part"))
                .collect()
        })
        .unwrap_or_default()
}

async fn call(h: &Arc<Host>, r: impl Into<Request>) -> Reply {
    h.handle(r).await.unwrap()
}

/// Random faults for one file: some on every response (rate, latency, a
/// connection cap), some on chosen responses (drops, stalls, failing first tries).
fn faults_for(rng: &mut Rng, name: &str, srv: &TestServer) -> String {
    let mut q = vec![format!("rate={}", 1_000_000 + rng.below(7_000_000))];
    if rng.chance(30) {
        q.push(format!("latency_ms={}", 20 + rng.below(200)));
    }
    if rng.chance(25) {
        q.push(format!("max_conns={}&cap_status=503", 2 + rng.below(4)));
    }
    if rng.chance(15) {
        q.push(format!("fail_first={}&fail_status=500", 1 + rng.below(2)));
    }
    let mut script = Script::new();
    if rng.chance(50) {
        script = script.every(
            2 + rng.below(4),
            Faults {
                drop_after: Some(50_000 + rng.below(400_000)),
                ..Faults::default()
            },
        );
    }
    if rng.chance(30) {
        script = script.on_nth(
            1 + rng.below(6),
            Faults {
                stall_after: Some(10_000 + rng.below(100_000)),
                ..Faults::default()
            },
        );
    }
    srv.set_script(name, script);
    q.join("&")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "minutes long; run with `just soak`"]
#[expect(
    clippy::too_many_lines,
    reason = "one long scenario that reads top to bottom"
)]
async fn soak() {
    let secs: u64 = std::env::var("RDM_SOAK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(120);
    let seed: u64 = std::env::var("RDM_SOAK_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.as_secs() ^ u64::from(d.subsec_nanos()))
                | 1
        });
    let base = std::env::var("RDM_SOAK_DIR").map_or_else(|_| std::env::temp_dir(), PathBuf::from);
    let dir = base.join(format!("rdm-soak-{}", std::process::id()));
    remove_tree_within(&dir, &base, "rdm-soak-").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    println!(
        "soak: {secs} s, seed {seed}, folder {} (RDM_SOAK_SEED={seed} repeats it)",
        dir.display()
    );

    let mut rng = Rng(seed);
    let srv = TestServer::start().await.unwrap();
    let catalog = Arc::new(Catalog::open(&dir.join("catalog.db")).unwrap());
    let h = Host::start(
        catalog,
        HostConfig::new(
            dir.clone(),
            Policy {
                max_attempts: 8,
                stall_timeout: Duration::from_secs(3),
                ..Policy::default()
            },
        ),
    )
    .await
    .unwrap();
    h.set_online(true).await;
    let mut rx = h.subscribe();

    let mut live: HashMap<ItemId, Live> = HashMap::new();
    let mut tally = Tally::default();
    let mut failures: Vec<String> = Vec::new();
    let mut n = 0u64;
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut next_chaos = Instant::now() + Duration::from_secs(1);
    let mut next_report = Instant::now() + Duration::from_secs(30);
    // Memory and files after warming up (first downloads, caches, pools).
    let mut baseline: Option<(u64, usize)> = None;
    let warm_at = Instant::now() + Duration::from_secs(secs.min(60) / 3);
    // Things to undo later: (when, what).
    let mut pending: Vec<(Instant, Request)> = Vec::new();
    let mut online_again: Option<Instant> = None;

    while Instant::now() < deadline {
        // Keep 6 downloads going.
        while live.len() < 6 {
            n += 1;
            let name = format!("soak-{n}.bin");
            let size = (256 << 10) + rng.below(12 << 20);
            let seed = rng.below(1 << 30);
            let q = faults_for(&mut rng, &name, &srv);
            let url = srv.url(&format!("/file/{name}?size={size}&seed={seed}&{q}"));
            let id = match call(
                &h,
                Request::Items(ItemReq::Add(AddRequest {
                    url,
                    start: true,
                    ..AddRequest::default()
                })),
            )
            .await
            {
                Reply::Added(AddOutcome::Added(id)) => id,
                other => panic!("add: {other:?}"),
            };
            tally.added += 1;
            live.insert(
                id,
                Live {
                    name: name.clone(),
                    size,
                    seed,
                    last_received: 0,
                    last_change: Instant::now(),
                },
            );
        }

        // Events for up to 200 ms.
        let until = Instant::now() + Duration::from_millis(200);
        while let Ok(Ok(m)) = tokio::time::timeout_at(until.into(), rx.recv()).await {
            match m.event {
                Event::Progress(ps) => {
                    for p in ps {
                        if let Some(l) = live.get_mut(&p.id)
                            && p.received != l.last_received
                        {
                            l.last_received = p.received;
                            l.last_change = Instant::now();
                        }
                    }
                }
                Event::Finished { id, .. } => {
                    let Some(l) = live.remove(&id) else { continue };
                    let Reply::Snapshot(snap) = call(&h, Request::App(AppReq::Snapshot)).await
                    else {
                        panic!("list")
                    };
                    let Some(v) = snap.items.into_iter().find(|i| i.id == id) else {
                        failures.push(format!("item {id} vanished"));
                        continue;
                    };
                    let path = PathBuf::from(v.path.unwrap_or_default());
                    let data = std::fs::read(&path).unwrap_or_default();
                    let got: [u8; 32] = Sha256::digest(&data).into();
                    if data.len() as u64 != l.size || got != content::sha256(l.size, l.seed, 0) {
                        failures.push(format!(
                            "{}: wrong content ({} of {} bytes)",
                            path.display(),
                            data.len(),
                            l.size
                        ));
                    } else {
                        tally.verified += 1;
                        tally.bytes += l.size;
                    }
                    call(
                        &h,
                        Request::Items(ItemReq::Remove {
                            ids: vec![id],
                            delete_files: false,
                        }),
                    )
                    .await;
                    srv.forget(&l.name);
                    if let Err(e) = remove_tree_within(&path, &dir, "soak-") {
                        failures.push(format!("couldn't delete {}: {e}", path.display()));
                    }
                }
                Event::ItemChanged(v)
                    if v.status == ItemStatus::Failed && live.contains_key(&v.id) =>
                {
                    live.remove(&v.id);
                    failures.push(format!(
                        "{} failed: {}",
                        v.name,
                        v.last_error.unwrap_or_default()
                    ));
                }
                _ => {}
            }
        }

        // Undo what's due: resume paused ones, network back.
        let now = Instant::now();
        let due: Vec<Request> = {
            let (due, keep): (Vec<_>, Vec<_>) = pending.drain(..).partition(|(t, _)| *t <= now);
            pending = keep;
            due.into_iter().map(|(_, r)| r).collect()
        };
        for r in due {
            // The download may have finished and been removed meanwhile.
            let _ = h.handle(r).await;
        }
        if online_again.is_some_and(|t| t <= now) {
            online_again = None;
            h.set_online(true).await;
        }

        // Chaos, about once a second.
        if now >= next_chaos && online_again.is_none() {
            next_chaos = now + Duration::from_millis(500 + rng.below(1500));
            let ids: Vec<ItemId> = live.keys().copied().collect();
            let pick = ids
                .get(usize::try_from(rng.below(ids.len() as u64)).unwrap())
                .copied();
            match rng.below(100) {
                0..40 => {
                    if let Some(id) = pick {
                        call(&h, Request::Items(ItemReq::Pause { ids: vec![id] })).await;
                        pending.push((
                            now + Duration::from_millis(200 + rng.below(2000)),
                            Request::Items(ItemReq::Start { ids: vec![id] }),
                        ));
                        tally.pauses += 1;
                    }
                }
                40..50 => {
                    if let Some(id) = pick {
                        if let Some(l) = live.remove(&id) {
                            srv.forget(&l.name);
                        }
                        call(
                            &h,
                            Request::Items(ItemReq::Remove {
                                ids: vec![id],
                                delete_files: false,
                            }),
                        )
                        .await;
                        tally.removed_mid_way += 1;
                    }
                }
                50..58 => {
                    h.set_online(false).await;
                    online_again = Some(now + Duration::from_millis(500 + rng.below(4000)));
                    tally.offline += 1;
                }
                58..64 => {
                    h.woke().await;
                    online_again = Some(now + Duration::from_millis(200 + rng.below(1500)));
                    tally.wakes += 1;
                }
                64..72 => {
                    let on = rng.chance(50);
                    let limit = GlobalLimit {
                        on,
                        rate: 4_000_000 + rng.below(20_000_000),
                        between: None,
                    };
                    call(
                        &h,
                        Request::Settings(SettingsReq::Set {
                            key: rdm_ipc::api::GLOBAL_LIMIT_KEY.into(),
                            value: serde_json::to_value(limit).unwrap(),
                        }),
                    )
                    .await;
                    tally.limit_toggles += 1;
                }
                _ => {}
            }
        }

        // Stuck: no progress for 90 s while it should be running (not paused,
        // not waiting for the network).
        let held: Vec<ItemId> = pending
            .iter()
            .filter_map(|(_, r)| match r {
                Request::Items(ItemReq::Start { ids }) => ids.first().copied(),
                _ => None,
            })
            .collect();
        for (id, l) in &live {
            if online_again.is_none()
                && !held.contains(id)
                && l.last_change.elapsed() > Duration::from_secs(90)
            {
                failures.push(format!("item {id} made no progress for 90 s"));
            }
        }
        if !failures.is_empty() {
            break;
        }

        if baseline.is_none() && now >= warm_at {
            baseline = rss_kib().zip(open_fds());
        }
        if now >= next_report {
            next_report = now + Duration::from_secs(30);
            println!(
                "soak: {:>4} s  verified {:>4} ({:>6} MiB)  RSS {} MiB  fds {}  {:?}",
                secs - deadline.saturating_duration_since(now).as_secs(),
                tally.verified,
                tally.bytes >> 20,
                rss_kib().unwrap_or(0) >> 10,
                open_fds().unwrap_or(0),
                tally
            );
        }
    }

    // Wind down: everything paused, nothing left running.
    h.set_online(true).await;
    call(&h, Request::Items(ItemReq::PauseAll)).await;
    for _ in 0..100 {
        if h.manager().handles().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Remove what's left; then no temp files may remain.
    let left: Vec<ItemId> = live.keys().copied().collect();
    if !left.is_empty() {
        call(
            &h,
            Request::Items(ItemReq::Remove {
                ids: left,
                delete_files: false,
            }),
        )
        .await;
    }
    let parts = part_files(&dir);
    if !parts.is_empty() {
        failures.push(format!("temp files left behind: {parts:?}"));
    }
    let end = rss_kib().zip(open_fds());
    println!("soak: done after {secs} s: {tally:?}");
    if let (Some((rss0, fd0)), Some((rss1, fd1))) = (baseline, end) {
        println!(
            "soak: RSS {} -> {} MiB, open files {fd0} -> {fd1}",
            rss0 >> 10,
            rss1 >> 10
        );
        if rss1 > rss0 + (256 << 10) {
            failures.push(format!("memory grew {} -> {} MiB", rss0 >> 10, rss1 >> 10));
        }
        if fd1 > fd0 + 32 {
            failures.push(format!("open files grew {fd0} -> {fd1}"));
        }
    }
    if tally.verified == 0 {
        failures.push("nothing finished".into());
    }
    if failures.is_empty() {
        remove_tree_within(&dir, &base, "rdm-soak-").unwrap();
    } else {
        println!("soak: kept {} for a look", dir.display());
    }
    assert!(failures.is_empty(), "seed {seed}:\n{}", failures.join("\n"));
}
