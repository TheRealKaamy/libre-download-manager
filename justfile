# LDM task runner: local builds and tests only (nothing here touches the internet).
# `just` lists recipes. Everything that compiles uses release builds (debug test
# builds stall the machine) at idle I/O and low CPU priority (Linux: ionice/nice).

low := if os() == "linux" { "ionice -c3 nice -n 10" } else { "" }

default:
    @just --list --unsorted

# Check the build/test/packaging tools are installed (installs nothing).
setup:
    #!/usr/bin/env bash
    ok=1
    need() { if ! command -v "$1" >/dev/null 2>&1; then echo "missing: $1  ($2)"; ok=0; fi; }
    need cargo "https://rustup.rs"
    need cargo-nextest "cargo install cargo-nextest --locked"
    need cargo-deny "cargo install cargo-deny --locked"
    if [ "$(uname)" = Linux ]; then
        need x86_64-w64-mingw32-gcc "Windows packages: mingw-w64-gcc (Arch) / gcc-mingw-w64-x86-64 (Debian)"
        need x86_64-w64-mingw32-windres "Windows packages: mingw-w64-binutils"
        need zip "Windows packages: zip"
        need wixl "Windows installer: msitools (Arch) / wixl (Debian)"
        if ! rustup target list --installed 2>/dev/null | grep -q x86_64-pc-windows-gnu; then
            echo "missing: Rust target x86_64-pc-windows-gnu  (rustup target add x86_64-pc-windows-gnu)"; ok=0
        fi
    fi
    if [ $ok = 1 ]; then echo "all tools found"; fi

# Build the release binaries (LDM, ldm-cli) into target/release/.
build:
    {{low}} cargo build --workspace --release

# Start LDM from this checkout (release build; opens its window).
run *ARGS:
    {{low}} cargo build -p ldm-host --release
    target/release/libre-download-manager {{ARGS}}

# Run all tests (nextest, release; at most 8 test threads).
test *ARGS:
    {{low}} cargo nextest run --workspace --release --test-threads 8 {{ARGS}}

# Tests for one crate, like `just t ldm-core download`.
t CRATE *FILTER:
    {{low}} cargo nextest run --release -p {{CRATE}} {{FILTER}}

# Clippy with warnings as errors.
lint: lint-windows
    {{low}} cargo clippy --workspace --all-targets --release -- -D warnings

# Clippy for the Windows build too, so Windows-only code can't rot unseen (from
# Linux; needs the x86_64-pc-windows-gnu target, see `just setup`).
lint-windows:
    {{ if os() == "linux" { low + " cargo clippy --workspace --all-targets --release --target " + windows_target + " -- -D warnings" } else { "true" } }}

# The API docs of the library crates, with broken links as errors. Opens
# nothing; the pages land in target/doc.
docs:
    RUSTDOCFLAGS="-D warnings" {{low}} cargo doc --release --no-deps --all-features -p ldm-core -p ldm-catalog -p ldm-sched -p ldm-ipc -p ldm-model

# Format the code.
fmt:
    cargo fmt --all

# License / advisory / source checks (offline: uses the cached advisory DB).
deny:
    cargo deny --offline check

# Everything CI would run: fmt check, clippy (also for Windows), tests, doc tests,
# deny, short crash run.
check:
    cargo fmt --all --check
    {{low}} cargo clippy --workspace --all-targets --release -- -D warnings
    @just lint-windows
    @just docs
    {{low}} cargo nextest run --workspace --release
    {{low}} cargo test --workspace --doc --release -q
    cargo deny --offline check
    {{low}} cargo xtask crash --iterations 4 --size 24MiB --rate 2MB --seed 42

# Heavier allocator property test (default 20k cases).
prop CASES="20000":
    PROPTEST_CASES={{CASES}} {{low}} cargo nextest run -p ldm-core --release allocator_invariants

# kill -9 crash harness against the local testsrv (sizes > 256MiB need --allow-large).
crash ITER="16" SIZE="64MiB" RATE="1MB":
    {{low}} cargo xtask crash --iterations {{ITER}} --size {{SIZE}} --rate {{RATE}}

# Soak test: the whole host against testsrv with faults and chaos for SECS seconds
# (loopback only; plain cargo test, as nextest's profile stops tests after 120 s). LDM_SOAK_DIR=/path picks the disk; LDM_SOAK_SEED repeats a run.
soak SECS="600":
    LDM_SOAK_SECS={{SECS}} {{low}} cargo test --release -p ldm-host --test soak -- --ignored --nocapture

# Corruption hunt: CASES random mixes of server faults, lies, file changes and
# stops; a finished download must be byte-exact (loopback only). LDM_FUZZ_SEED
# repeats a run, LDM_FUZZ_DIR=/path picks the disk.
fuzz CASES="200":
    LDM_FUZZ_CASES={{CASES}} {{low}} cargo test --release -p ldm-core --test corruption -- --nocapture

# Remove leftover test folders (ldm-*) from the temp folder (/tmp is in RAM on
# many systems). Keeps anything changed in the last 30 minutes.
clean-tmp:
    cargo xtask clean-tmp

# Loopback benchmark against curl and aria2c (see `cargo xtask bench --help`).
bench *ARGS:
    {{low}} cargo xtask bench {{ARGS}}

# Run the test server standalone (HTTP :8080, HTTPS :8443, FTP :2121).
srv:
    {{low}} cargo run --release -p ldm-testsrv -- --tls --ftp --cert-out target/testsrv-cert.der

# Download through the CLI, like `just get http://127.0.0.1:8080/file/x.bin?size=64MiB&rate=1MB`.
# ldm-cli starts the app (built next to it) for target/cli-state when none runs.
get URL *ARGS:
    {{low}} cargo build --release -q -p ldm-cli -p ldm-host
    target/release/ldm-cli --state-dir target/cli-state get '{{URL}}' -o target/downloads {{ARGS}}

# (One test thread: two wgpu devices in parallel crashed the GPU driver.)
# GUI screenshots without a window into target/gui-renders/; `just renders menu` = only "menu" scenes.
renders ONLY="":
    LDM_RENDER_ONLY='{{ONLY}}' {{low}} cargo test --release -q -p ldm-gui --test render -- --ignored --nocapture --test-threads=1

# Redraw the app icon files in packaging/icons/ (after changing platform::icon).
icons:
    cargo xtask icons

# -- packaging ---------------------------------------------------------------------
# Packages land in dist/. `just dist` makes all three; `just install` installs on this
# Linux machine (into ~/.local, no root).

version := `sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1`
windows_target := "x86_64-pc-windows-gnu"

# Linux package, Windows zip and Windows installer.
dist: package-linux package-windows package-msi

# Browser extension into target/extension/{chromium,firefox} (bun, offline; no type
# check: no TypeScript compiler is installed).
extension:
    #!/usr/bin/env bash
    set -euo pipefail
    for b in chromium firefox; do
      out=target/extension/$b
      mkdir -p "$out/icons"
      bun build extension/src/background.ts --outfile "$out/background.js" --target browser
      sed "s/@VERSION@/{{version}}/" "extension/manifest.$b.json" > "$out/manifest.json"
      for s in 16 32 48 128; do cp "packaging/icons/ldm-$s.png" "$out/icons/$s.png"; done
    done

# Container for portable Linux builds (docker or podman; LDM_CONTAINER overrides)
# and its image (LDM_BUILD_IMAGE overrides; any Debian 12 image with gcc, libc6-dev,
# pkg-config and a writable /cargo works).
container := env_var_or_default("LDM_CONTAINER", "docker")
build_image := env_var_or_default("LDM_BUILD_IMAGE", "ldm-build:debian-12")

# One-time: build the portable-build image (downloads debian:12-slim + gcc, ~100 MB).
build-image:
    {{container}} build -t ldm-build:debian-12 -f packaging/linux/build-image/Containerfile packaging/linux/build-image

# Offline: the host's pinned toolchain and cargo cache are mounted, and the
# container has no network. Runs on most current distributions.
# Linux binaries built in Debian 12 (glibc 2.36) into target/debian12/dist.
build-linux-portable:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! {{container}} image inspect {{build_image}} >/dev/null 2>&1; then
      echo "No build image {{build_image}}. Run 'just build-image' once (about 100 MB download)," >&2
      echo "or set LDM_BUILD_IMAGE to an existing Debian 12 image with gcc." >&2
      exit 1
    fi
    toolchain=$(dirname "$(dirname "$(rustup which cargo)")")
    registry=${CARGO_HOME:-$HOME/.cargo}/registry
    mkdir -p target/debian12
    {{container}} run --rm --network none --user "$(id -u):$(id -g)" \
      -v "$PWD":/src -w /src -v "$toolchain":/rust:ro -v "$registry":/cargo/registry \
      -e CARGO_HOME=/cargo -e HOME=/tmp -e CARGO_TARGET_DIR=/src/target/debian12 \
      -e PATH=/rust/bin:/usr/local/bin:/usr/bin:/bin \
      {{build_image}} nice -n 10 cargo build --offline --locked -p ldm-host -p ldm-cli -p ldm-nmh --profile dist

# `native` builds on this machine instead (needs this machine's glibc or newer).
# Linux package dist/libre-download-manager-<version>-linux-x86_64.tar.gz, built in Debian 12.
package-linux MODE="portable": extension
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "{{MODE}}" = native ]; then
      {{low}} cargo build -p ldm-host -p ldm-cli -p ldm-nmh --profile dist
      bin=target/dist
    else
      just build-linux-portable
      bin=target/debian12/dist
    fi
    name=libre-download-manager-{{version}}-linux-x86_64
    out=dist/$name
    mkdir -p "$out/bin" "$out/icons" "$out/licenses"
    cp "$bin/libre-download-manager" "$bin/ldm-cli" "$bin/ldm-nmh" "$out/bin/"
    mkdir -p "$out/extension"
    cp -r target/extension/chromium target/extension/firefox "$out/extension/"
    cp packaging/icons/ldm-*.png packaging/icons/ldm.svg packaging/icons/ldm-symbolic.svg "$out/icons/"
    cp packaging/linux/libre-download-manager.desktop packaging/linux/install.sh packaging/linux/uninstall.sh "$out/"
    just licenses x86_64-unknown-linux-gnu "$out/licenses"
    glibc=$(objdump -T "$out/bin/libre-download-manager" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -1)
    sed "s/@VERSION@/{{version}}/; s/@GLIBC@/$glibc/" packaging/linux/README.txt > "$out/README.txt"
    tar -C dist -czf "dist/$name.tar.gz" "$name"
    echo "needs glibc $glibc or newer"
    ls -lh "dist/$name.tar.gz"

# License files for a package: LDM's, the fonts', the Rust standard library's
# and every crate built into the programs for TARGET (`cargo xtask licenses`).
licenses TARGET DIR:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p "{{DIR}}"
    cp LICENSE "{{DIR}}/LICENSE-LDM.txt"
    cp crates/gui/assets/fonts/OFL-Inter.txt crates/gui/assets/fonts/OFL-FiraSans.txt "{{DIR}}/"
    cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "{{DIR}}/rust-std-COPYRIGHT.html"
    {{low}} cargo xtask licenses --target {{TARGET}} --out "{{DIR}}/THIRD-PARTY-LICENSES.txt"

# Install for this user into ~/.local (`just install --autostart`: tray at login).
install *ARGS: (package-linux "native")
    dist/libre-download-manager-{{version}}-linux-x86_64/install.sh {{ARGS}}

# Remove what `just install` put in place (settings and download list stay).
uninstall:
    packaging/linux/uninstall.sh

# Release binaries for Windows, cross-compiled with MinGW (see `just setup`).
build-windows:
    {{low}} cargo build -p ldm-host -p ldm-cli -p ldm-nmh --profile dist --target {{windows_target}}

# Fails if an exe needs a runtime DLL that Windows doesn't ship.
# Windows package: dist/libre-download-manager-<version>-windows-x86_64.zip (portable: the programs,
# the browser add-on, the licenses; the .msi is built from this folder).
package-windows: build-windows extension
    #!/usr/bin/env bash
    set -euo pipefail
    name=libre-download-manager-{{version}}-windows-x86_64
    out=dist/$name
    mkdir -p "$out/licenses"
    cp target/{{windows_target}}/dist/libre-download-manager.exe target/{{windows_target}}/dist/ldm-cli.exe target/{{windows_target}}/dist/ldm-nmh.exe "$out/"
    mkdir -p "$out/extension"
    cp -r target/extension/chromium target/extension/firefox "$out/extension/"
    just licenses {{windows_target}} "$out/licenses"
    sed 's/@VERSION@/{{version}}/; s/$/\r/' packaging/windows/README.txt > "$out/README.txt"
    for exe in libre-download-manager.exe ldm-cli.exe ldm-nmh.exe; do
        deps=$(x86_64-w64-mingw32-objdump -p "$out/$exe" | sed -n 's/.*DLL Name: //p' | tr 'A-Z' 'a-z' | sort -u | tr '\n' ' ')
        echo "$exe imports: $deps"
        if echo "$deps" | grep -qE 'libgcc|libstdc|libwinpthread|vcruntime|msvcp'; then
            echo "error: $exe needs a runtime DLL that Windows doesn't ship" >&2
            exit 1
        fi
    done
    if x86_64-w64-mingw32-objdump -h "$out/libre-download-manager.exe" | grep -q '\.rsrc'; then
        echo "libre-download-manager.exe has its icon and version info"
    else
        echo "warning: libre-download-manager.exe has no icon (windres missing?)" >&2
    fi
    (cd dist && zip -qr -FS "$name.zip" "$name")
    ls -lh "dist/$name.zip"

# Built from the Windows package with wixl (msitools). Per user, no admin rights;
# a newer MSI upgrades an installed LDM in place (see packaging/windows/ldm.wxs).
# Windows installer: dist/libre-download-manager-<version>-windows-x86_64.msi.
package-msi: package-windows
    #!/usr/bin/env bash
    set -euo pipefail
    name=libre-download-manager-{{version}}-windows-x86_64
    src=$PWD/dist/$name
    mkdir -p target/msi
    # The licenses and the browser add-on, as listed in the package.
    find "$src/licenses" "$src/extension" -type f | LC_ALL=C sort |
        wixl-heat -p "$src/" --var var.SourceDir --directory-ref INSTALLDIR --component-group Extras --win64 \
        > target/msi/extras.wxs
    wixl -a x64 -D Version={{version}} -D SourceDir="$src" -D Win64=yes -D Icon=packaging/icons/ldm.ico \
        -o "dist/$name.msi" packaging/windows/ldm.wxs target/msi/extras.wxs
    ls -lh "dist/$name.msi"
