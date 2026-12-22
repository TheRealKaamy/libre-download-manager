//! `cargo xtask <command>`: project automation.
//!
//! - `crash`: kills the app at random points while it downloads, resumes,
//!   compares the files
//! - `bench`: speed benchmark against curl and aria2c, on loopback
//! - `icons`: app icon files for packaging (`packaging/icons/`)
//! - `licenses`: the third-party license file for the packages
//! - `update-info`: `dist/update.json` for the updater
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod apps;
mod licenses;
mod update_info;

use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use ldm_core::storage::remove_tree_within;
use ldm_testsrv::{Faults, Script, TestServer, content};
use sha2::{Digest, Sha256};

/// PNG bytes of the app icon at `size`.
fn icon_png(size: u32) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, size, size);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header()?;
        w.write_image_data(&ldm_platform::icon::rgba(
            size,
            ldm_platform::icon::Icon::App,
        ))?;
    }
    Ok(out)
}

/// Write `ldm-<size>.png` for the hicolor sizes and `ldm.ico` (PNG-compressed
/// entries, read by Windows Vista and later) into `dir` (default
/// `packaging/icons`).
fn icons(dir: Option<PathBuf>) -> anyhow::Result<()> {
    let dir = dir.unwrap_or_else(|| PathBuf::from("packaging/icons"));
    std::fs::create_dir_all(&dir)?;
    for size in [16, 24, 32, 48, 64, 128, 256, 512] {
        std::fs::write(dir.join(format!("ldm-{size}.png")), icon_png(size)?)?;
    }
    let sizes = [16u32, 20, 24, 32, 40, 48, 64, 256];
    let pngs: Vec<Vec<u8>> = sizes
        .iter()
        .map(|s| icon_png(*s))
        .collect::<Result<_, _>>()?;
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&u16::try_from(sizes.len())?.to_le_bytes());
    let mut offset = 6 + 16 * u32::try_from(sizes.len())?;
    for (s, p) in sizes.iter().zip(&pngs) {
        // 256 is written as 0.
        let b = u8::try_from(*s).unwrap_or(0);
        ico.extend_from_slice(&[b, b, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        let len = u32::try_from(p.len())?;
        ico.extend_from_slice(&len.to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += len;
    }
    for p in &pngs {
        ico.extend_from_slice(p);
    }
    std::fs::write(dir.join("ldm.ico"), ico)?;
    println!("icons written to {}", dir.display());
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    match args.first().map(String::as_str) {
        Some("crash") => rt.block_on(crash(&args[1..])),
        Some("bench") => rt.block_on(bench(&args[1..])),
        Some("icons") => icons(args.get(1).map(PathBuf::from)),
        Some("clean-tmp") => clean_tmp(),
        Some("licenses") => licenses::run(&args[1..]),
        Some("update-info") => update_info::run(&args[1..]),
        Some(other) => bail!("unknown xtask command: {other}"),
        None => {
            eprintln!(
                "usage: cargo xtask <crash|bench|icons|clean-tmp|licenses|update-info> [options]   (--help per command)"
            );
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// clean-tmp

/// Remove test folders (`ldm-*`) left in the temp folder by test runs that were
/// killed, or by tests from before they cleaned up after themselves. Only
/// folders, only that prefix, through the guarded delete; anything changed in
/// the last 30 minutes is kept (a test may be running).
fn clean_tmp() -> anyhow::Result<()> {
    let tmp = std::env::temp_dir();
    let recent = std::time::SystemTime::now() - std::time::Duration::from_mins(30);
    let (mut removed, mut kept, mut bytes) = (0u32, 0u32, 0u64);
    for e in std::fs::read_dir(&tmp)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        let meta = e.metadata()?;
        if !name.starts_with("ldm-") || !meta.is_dir() {
            continue;
        }
        if meta.modified().is_ok_and(|m| m > recent) {
            kept += 1;
            continue;
        }
        bytes += tree_size(&e.path());
        remove_tree_within(&e.path(), &tmp, "ldm-")?;
        removed += 1;
    }
    println!(
        "removed {removed} test folders ({} MiB) from {}; kept {kept} changed in the last 30 minutes",
        bytes >> 20,
        tmp.display()
    );
    Ok(())
}

fn tree_size(p: &Path) -> u64 {
    std::fs::read_dir(p).map_or(0, |rd| {
        rd.filter_map(Result::ok)
            .map(|e| match e.metadata() {
                Ok(m) if m.is_dir() => tree_size(&e.path()),
                Ok(m) => m.len(),
                Err(_) => 0,
            })
            .sum()
    })
}

// ---------------------------------------------------------------------------
// tiny option parsing

fn opt<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> anyhow::Result<T> {
    match args.iter().position(|a| a == name) {
        Some(i) => args
            .get(i + 1)
            .with_context(|| format!("{name} needs a value"))?
            .parse()
            .map_err(|_| anyhow::anyhow!("bad value for {name}")),
        None => Ok(default),
    }
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn parse_size(s: &str) -> anyhow::Result<u64> {
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, suf) = s.split_at(split);
    let n: u64 = n.parse()?;
    Ok(n * match suf {
        "" => 1,
        "K" | "KiB" => 1 << 10,
        "M" | "MiB" => 1 << 20,
        "G" | "GiB" => 1 << 30,
        "kB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        _ => bail!("bad size suffix in {s}"),
    })
}

/// Largest test file without `--allow-large` (no needless disk pressure).
const MAX_SIZE_DEFAULT: u64 = 256 << 20;

/// Refuse oversized runs unless explicitly allowed, and check free space first.
fn guard_size(args: &[String], size: u64, dir: &Path) -> anyhow::Result<()> {
    if size > MAX_SIZE_DEFAULT && !flag(args, "--allow-large") {
        bail!(
            "size {size} B exceeds {MAX_SIZE_DEFAULT} B; pass --allow-large if you really want this much disk I/O"
        );
    }
    std::fs::create_dir_all(dir)?;
    // Leave plenty of room for the rest of the system.
    ldm_core::storage::check_space(dir, size + (2 << 30))
        .context("not enough free space for this run")?;
    Ok(())
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn sha256_file(p: &Path) -> anyhow::Result<[u8; 32]> {
    let mut f = std::fs::File::open(p).with_context(|| format!("open {}", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo).max(1)
    }
}

// ---------------------------------------------------------------------------
// crash harness

async fn crash(args: &[String]) -> anyhow::Result<()> {
    if flag(args, "--help") {
        eprintln!(
            "cargo xtask crash [--iterations 20] [--size 64MiB] [--rate 2MB] [--seed N]\n\
             While ldm-cli downloads through the app, kill the app (SIGKILL /\n\
             TerminateProcess) at random points. Then ldm-cli resumes with an app of\n\
             its own, and the file is compared with the source. Release builds."
        );
        return Ok(());
    }
    let iterations: u32 = opt(args, "--iterations", 20)?;
    let size = parse_size(&opt(args, "--size", "64MiB".to_string())?)?;
    let rate = parse_size(&opt(args, "--rate", "2MB".to_string())?)?;
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let default_seed = since.as_secs() ^ u64::from(since.subsec_nanos());
    let seed: u64 = opt(args, "--seed", default_seed)?;
    guard_size(args, size, &workspace_root().join("target"))?;
    let bins = apps::build(&["ldm-cli", "ldm-host"], None)?;
    let (cli, app) = (
        apps::exe(&bins, "ldm-cli"),
        apps::exe(&bins, "libre-download-manager"),
    );
    eprintln!("crash harness: {iterations} iterations, size {size}, rate {rate}/conn, seed {seed}");

    let srv = TestServer::start().await?;
    let mut rng = Rng(seed | 1);
    let base = workspace_root().join("target").join("crash");
    let target = workspace_root().join("target");
    std::fs::create_dir_all(&target)?;
    remove_tree_within(&base, &target, "crash")?;
    // Rough single-run duration: the adaptive ramp reaches ~8-16 connections.
    let est_ms = ldm_model::num::f64_to_u64(size as f64 / (rate as f64 * 8.0) * 1000.0);
    let mut failures = 0;
    for i in 0..iterations {
        let dir = base.join(format!("run-{i}"));
        std::fs::create_dir_all(&dir)?;
        let content_seed = seed.wrapping_add(u64::from(i));
        let name = format!("c{i}.bin");
        let url = srv.url(&format!(
            "/file/{name}?size={size}&seed={content_seed}&rate={rate}"
        ));
        let state = dir.join("state");
        std::fs::create_dir_all(&state)?;
        let get = || {
            let mut c = Command::new(&cli);
            c.arg("--state-dir")
                .arg(&state)
                .args(["get", &url, "-q", "-o"])
                .arg(&dir);
            c.stdout(Stdio::null()).stderr(Stdio::null());
            c
        };
        let kills = if i % 4 == 3 { 2 } else { 1 };
        let mut killed_at = Vec::new();
        for _ in 0..kills {
            let wait = rng.range(50, est_ms.max(100));
            let (app, state, mut get) = (app.clone(), state.clone(), get());
            tokio::task::spawn_blocking(move || kill_app_during(&app, &state, &mut get, wait))
                .await??;
            killed_at.push(wait);
        }
        // No app runs now: ldm-cli starts its own and resumes.
        let t = Instant::now();
        let status = tokio::task::spawn_blocking({
            let mut c = get();
            move || c.status()
        })
        .await??;
        let st = state.clone();
        tokio::task::spawn_blocking(move || apps::stop(&st)).await??;
        let out = dir.join(&name);
        let expected = content::sha256(size, content_seed, 0);
        let ok = status.success()
            && out.exists()
            && sha256_file(&out)? == expected
            && !std::fs::read_dir(&dir)?
                .flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(".ldm-part"));
        eprintln!(
            "  [{i:>3}] killed at {killed_at:?} ms, resumed in {:.1}s: {}",
            t.elapsed().as_secs_f64(),
            if ok { "ok" } else { "FAILED" }
        );
        if ok {
            remove_tree_within(&dir, &base, "run-")?;
        } else {
            failures += 1;
            eprintln!("        status {status}, output kept in {}", dir.display());
        }
    }
    if failures > 0 {
        bail!("{failures}/{iterations} crash iterations failed (seed {seed})");
    }
    eprintln!("all {iterations} iterations passed (seed {seed})");
    Ok(())
}

/// Start the app, let `get` download through it, and kill the app `wait_ms`
/// after the download showed up in its list.
fn kill_app_during(
    app: &Path,
    state: &Path,
    get: &mut Command,
    wait_ms: u64,
) -> anyhow::Result<()> {
    let mut host = apps::start(app, state)?;
    // Whatever goes wrong, the app doesn't outlive this step (the next one
    // would find it running and refuse to start).
    let client = get.spawn();
    let waited = if client.is_ok() {
        apps::wait_for_item(state)
    } else {
        Ok(())
    };
    if client.is_ok() && waited.is_ok() {
        std::thread::sleep(Duration::from_millis(wait_ms));
    }
    // std's kill() is SIGKILL on Unix and TerminateProcess on Windows.
    let _ = host.kill();
    let _ = host.wait();
    // ldm-cli sees the connection close and ends.
    let mut client = client?;
    let _ = client.wait();
    waited
}

// ---------------------------------------------------------------------------
// benchmark

/// The programs the benchmark runs besides curl and aria2c.
struct Progs {
    /// The engine alone (`crates/core/examples/fetch.rs`).
    fetch: PathBuf,
    cli: PathBuf,
    app: PathBuf,
}

/// The command that downloads `url` to `work/bench.bin` with `tool`.
fn tool_cmd(
    tool: &str,
    url: &str,
    work: &Path,
    state: &Path,
    p: &Progs,
) -> anyhow::Result<Command> {
    let mut c = match tool {
        "curl" => {
            let mut c = Command::new("curl");
            c.args(["-sS", "-o"]).arg(work.join("bench.bin")).arg(url);
            c
        }
        "aria2c" => {
            let mut c = Command::new("aria2c");
            c.args(["-q", "-x16", "-s16", "-k1M", "--file-allocation=none"])
                .args(["--allow-overwrite=true", "--auto-file-renaming=false", "-d"])
                .arg(work)
                .args(["-o", "bench.bin", url]);
            c
        }
        "ldm" | "ldm-fixed" => {
            let mut c = Command::new(&p.fetch);
            c.args([url, "-O", "bench.bin", "-o"]).arg(work);
            if tool == "ldm-fixed" {
                c.args(["-c", "16", "--fixed"]);
            }
            c
        }
        "ldm-app" => {
            let mut c = Command::new(&p.cli);
            c.arg("--state-dir")
                .arg(state)
                .args(["get", url, "-q", "-O", "bench.bin", "-o"])
                .arg(work);
            c
        }
        other => bail!("unknown tool {other}"),
    };
    c.stdout(Stdio::null()).stderr(Stdio::inherit());
    Ok(c)
}

struct Row {
    scenario: String,
    tool: String,
    secs: f64,
    mib_s: f64,
    connections: u64,
    overfetch: i64,
    ok: bool,
}

#[expect(clippy::too_many_lines, reason = "split in pass 6")]
async fn bench(args: &[String]) -> anyhow::Result<()> {
    if flag(args, "--help") {
        eprintln!(
            "cargo xtask bench [--size 64MiB] [--rate 4MB] [--latency-ms 40]\n\
             \x20                 [--tools curl,aria2c,ldm,ldm-fixed,ldm-app] [--scenarios per-conn,aggregate,...]\n\
             Loopback only (no internet traffic): testsrv simulates server conditions.\n\
             Tools: ldm and ldm-fixed run the engine alone (adaptive, and 16 fixed\n\
             connections); ldm-app is ldm-cli through a running app (its start is not timed).\n\
             Scenarios: per-conn (per-connection throttle), aggregate (whole-file cap),\n\
             far (300 ms latency), flaky (every 5th response drops), slow-tail (one\n\
             connection 20x slower), capped (max 4 connections, 503 + Retry-After).\n\
             Writes bench-out/bench-<unix>.md and .json."
        );
        return Ok(());
    }
    let size = parse_size(&opt(args, "--size", "64MiB".to_string())?)?;
    let rate = parse_size(&opt(args, "--rate", "4MB".to_string())?)?;
    let latency: u64 = opt(args, "--latency-ms", 40)?;
    let tools: Vec<String> = opt(
        args,
        "--tools",
        "curl,aria2c,ldm,ldm-fixed,ldm-app".to_string(),
    )?
    .split(',')
    .map(str::to_string)
    .collect();
    let runs: u32 = opt(args, "--runs", 1)?;
    guard_size(args, size, &workspace_root().join("target"))?;
    apps::build(&["ldm-cli", "ldm-host"], None)?;
    let bins = apps::build(&["ldm-core"], Some("fetch"))?;
    let progs = Progs {
        fetch: apps::exe(&bins.join("examples"), "fetch"),
        cli: apps::exe(&bins, "ldm-cli"),
        app: apps::exe(&bins, "libre-download-manager"),
    };
    let srv = TestServer::start().await?;
    let out_dir = workspace_root().join("bench-out");
    let work = workspace_root().join("target").join("bench");
    std::fs::create_dir_all(&out_dir)?;
    let expected = content::sha256(size, 1, 0);
    let base = format!("rate={rate}&latency_ms={latency}");
    let none = Script::new();
    let all_scenarios: Vec<(&str, String, Script)> = vec![
        ("per-conn", base.clone(), none.clone()),
        (
            "aggregate",
            format!("agg_rate={}&latency_ms={latency}", rate * 4),
            none.clone(),
        ),
        ("far", format!("rate={rate}&latency_ms=300"), none.clone()),
        (
            "flaky",
            base.clone(),
            Script::new().every(
                5,
                Faults {
                    drop_after: Some(512 << 10),
                    ..Faults::default()
                },
            ),
        ),
        (
            "slow-tail",
            base.clone(),
            Script::new().on_nth(
                3,
                Faults {
                    rate: Some(rate / 20),
                    ..Faults::default()
                },
            ),
        ),
        (
            "capped",
            format!("{base}&max_conns=4&retry_after=1"),
            none.clone(),
        ),
    ];
    let wanted: Vec<String> = opt(args, "--scenarios", String::new())?
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let scenarios: Vec<_> = all_scenarios
        .into_iter()
        .filter(|(n, _, _)| wanted.is_empty() || wanted.iter().any(|w| w == n))
        .collect();
    let mut rows = Vec::new();
    for (scenario, q, script) in &scenarios {
        for tool in &tools {
            let mut samples: Vec<Row> = Vec::new();
            for run in 0..runs {
                remove_tree_within(&work, &workspace_root().join("target"), "bench")?;
                std::fs::create_dir_all(&work)?;
                let id = format!("{scenario}-{tool}-{run}");
                srv.set_script(&id, script.clone());
                let url = srv.url(&format!("/file/bench.bin?size={size}&seed=1&{q}&id={id}"));
                let out = work.join("bench.bin");
                let state = work.join("state");
                let mut cmd = tool_cmd(tool, &url, &work, &state, &progs)?;
                // ldm-app: the app runs before the clock starts.
                let app = (tool == "ldm-app")
                    .then(|| apps::start(&progs.app, &state))
                    .transpose()?;
                cmd.stdout(Stdio::null()).stderr(Stdio::inherit());
                let t = Instant::now();
                let status = tokio::task::spawn_blocking(move || cmd.status()).await?;
                let secs = t.elapsed().as_secs_f64();
                // Stopped before anything else, also when the tool didn't
                // start: the next run deletes this state folder.
                if let Some(mut child) = app {
                    apps::stop(&state)?;
                    let _ = child.wait();
                }
                let status = match status {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("  {scenario:<10} {tool:<10} skipped ({e})");
                        continue;
                    }
                };
                let ok = status.success() && sha256_file(&out).is_ok_and(|h| h == expected);
                let st = srv.stats(&id);
                let row = Row {
                    scenario: scenario.to_string(),
                    tool: tool.clone(),
                    secs,
                    mib_s: size as f64 / 1_048_576.0 / secs,
                    connections: st.connections,
                    overfetch: ldm_model::num::u64_to_i64(st.bytes_sent)
                        - ldm_model::num::u64_to_i64(size),
                    ok,
                };
                eprintln!(
                    "  {:<10} {:<10} {:>7.2}s {:>8.1} MiB/s  conns {:>3}  over-fetch {:>9} B  {}",
                    row.scenario,
                    row.tool,
                    row.secs,
                    row.mib_s,
                    row.connections,
                    row.overfetch,
                    if ok { "ok" } else { "FAILED" }
                );
                samples.push(row);
            }
            // Median run by time; any failed run marks the row failed.
            let all_ok = samples.iter().all(|r| r.ok);
            samples.sort_by(|a, b| a.secs.total_cmp(&b.secs));
            if !samples.is_empty() {
                let mut row = samples.swap_remove(samples.len() / 2);
                row.ok = all_ok;
                rows.push(row);
            }
        }
    }
    remove_tree_within(&work, &workspace_root().join("target"), "bench")?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let mut md = format!(
        "# LDM benchmark ({stamp})\n\nLoopback testsrv, size {size} B, per-connection rate {rate} B/s, latency {latency} ms.\n\
         `aggregate` caps the whole resource at 4x the per-connection rate; `far` uses 300 ms latency;\n\
         `flaky` drops every 5th response after 512 KiB; `slow-tail` makes the 3rd response 20x slower;\n\
         `capped` allows 4 concurrent responses (503 + Retry-After: 1 beyond that).\n\n\
         | scenario | tool | seconds | MiB/s | TCP connections | over-fetch (B) | sha256 |\n|---|---|---:|---:|---:|---:|---|\n"
    );
    for r in &rows {
        let _ = writeln!(
            md,
            "| {} | {} | {:.2} | {:.1} | {} | {} | {} |",
            r.scenario,
            r.tool,
            r.secs,
            r.mib_s,
            r.connections,
            r.overfetch,
            if r.ok { "ok" } else { "FAIL" }
        );
    }
    let json: Vec<_> = rows
        .iter()
        .map(|r| {
            serde_json::json!({"scenario": r.scenario, "tool": r.tool, "seconds": r.secs, "mib_s": r.mib_s,
                "connections": r.connections, "overfetch": r.overfetch, "ok": r.ok})
        })
        .collect();
    std::fs::write(out_dir.join(format!("bench-{stamp}.md")), &md)?;
    std::fs::write(
        out_dir.join(format!("bench-{stamp}.json")),
        serde_json::to_string_pretty(&json)?,
    )?;
    println!("{md}");
    if rows.iter().any(|r| !r.ok) {
        bail!("some benchmark runs produced wrong output");
    }
    Ok(())
}
