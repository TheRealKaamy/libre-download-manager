# rdm task runner: local builds and tests only (nothing here touches the internet).
# `just` lists recipes. Heavy disk/CPU recipes run at idle I/O priority and low CPU
# priority (Linux: ionice/nice) so the machine stays responsive.

low := if os() == "linux" { "ionice -c3 nice -n 10" } else { "" }

default:
    @just --list

# Build the workspace (debug).
build:
    cargo build --workspace

# Release build of the binaries.
release:
    cargo build --workspace --release

# Run all tests (nextest; at most 8 test threads to limit disk/CPU pressure).
test *ARGS:
    cargo nextest run --workspace --test-threads 8 {{ARGS}}

# Tests for one crate, e.g. `just t rdm-core download`.
t CRATE *FILTER:
    cargo nextest run -p {{CRATE}} {{FILTER}}

# Clippy with warnings as errors.
lint:
    cargo clippy --workspace --all-targets -- -D warnings

# Format the code.
fmt:
    cargo fmt --all

# License / advisory / source checks (offline: uses the cached advisory DB).
deny:
    cargo deny --offline check

# Everything CI would run: fmt check, clippy, tests, doc tests, deny, short crash run.
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo nextest run --workspace
    cargo test --workspace --doc -q
    cargo deny --offline check
    {{low}} cargo xtask crash --iterations 4 --size 24MiB --rate 2MB --seed 42

# Heavier allocator property test (default 20k cases).
prop CASES="20000":
    PROPTEST_CASES={{CASES}} {{low}} cargo nextest run -p rdm-core --release allocator_invariants

# kill -9 crash harness against the local testsrv (sizes > 256MiB need --allow-large).
crash ITER="16" SIZE="64MiB" RATE="1MB":
    {{low}} cargo xtask crash --iterations {{ITER}} --size {{SIZE}} --rate {{RATE}}

# Loopback benchmark vs curl/aria2c (see `cargo xtask bench --help`).
bench *ARGS:
    {{low}} cargo xtask bench {{ARGS}}

# Run the test server standalone (HTTP :8080, HTTPS :8443, FTP :2121).
srv:
    cargo run -p rdm-testsrv -- --tls --ftp --cert-out target/testsrv-cert.der

# Download through the CLI, e.g. `just get http://127.0.0.1:8080/file/x.bin?size=64MiB&rate=1MB`.
get URL *ARGS:
    cargo run -q -p rdm-cli -- get '{{URL}}' -o target/downloads --state-dir target/cli-state {{ARGS}}

# Offscreen GUI renders (kittest + wgpu, no window): PNGs in target/gui-renders/.
# `just renders menu` renders only scenes whose name contains "menu".
# One test thread: two wgpu devices in parallel crashed the GPU driver (SIGSEGV).
renders ONLY="":
    RDM_RENDER_ONLY='{{ONLY}}' cargo test -q -p rdm-gui --test render -- --ignored --nocapture --test-threads=1
