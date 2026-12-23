# Releases

How LDM's releases are made, how to check a download, and how LDM updates
itself.

## What a release contains

| File | What |
|---|---|
| `libre-download-manager-<version>-linux-x86_64.tar.gz` | Linux, with an install script |
| `libre-download-manager-<version>-windows-x86_64.msi` | Windows installer |
| `libre-download-manager-<version>-windows-x86_64.zip` | Windows, portable |
| `SHA256SUMS` | the checksums of the packages |
| `update.json` | the version, a short summary and the packages, for LDM's own updates |
| `SHA256SUMS.minisig`, `update.json.minisig` | the signatures of these two files |

Every package has a `licenses` folder with the licenses of all the code in it.

## Check a download

The packages are built on GitHub, from the code of the release's tag. You can
check that a file is the one that was built there:

```sh
gh attestation verify libre-download-manager-<version>-linux-x86_64.tar.gz --repo TheRealKaamy/libre-download-manager
```

Or check the signature and the checksums with
[minisign](https://jedisct1.github.io/minisign/). The public key is
[`packaging/update-key.pub`](../packaging/update-key.pub):

```sh
minisign -V -p update-key.pub -m SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS
```

## How LDM updates itself

The first time you open LDM each day, it reads `update.json` of the newest
release from GitHub. If LDM keeps running, it looks again the next day. When
there is a newer version, the status bar shows it. LDM downloads nothing until
you click "Update now". Then it:

1. downloads the package for your system,
2. checks that it is exactly the released file, with the signed `update.json`,
3. installs it: with the `.msi` on Windows, with the `install.sh` of the new
   package on Linux,
4. closes and opens again as the new version. Your running downloads continue.

If downloads are running, you can let the update wait until they finish.

LDM can do this if it was installed for one user, with the `.msi` or with
`install.sh`. Other copies show you the release page instead: the portable
`.zip`, a package of your Linux distribution, or a copy that was installed for
everyone on the computer. LDM 0.14 can't update itself yet, so install the
version after it by hand.

You can look for a new version at any time with Help > Check for updates, and
turn the daily check off in Options > General. The check sends nothing about
you or your downloads.

### The signing key

Releases are signed with a pair of keys:

- The **private key** makes the signatures. It is secret and is never in this
  repository.
- The **public key** can only check them. It is in this repository and is
  built into LDM, so LDM can tell a real `update.json` from a fake one.

Nobody can sign anything with the public key, so it is safe to share. It has
to be public, or nobody could check a release.

## How a release is made

1. The version in the root `Cargo.toml` goes up, and `CHANGELOG.md` gets a
   section for it. If the version before it was never released, its section is
   merged into the new one. This way the release notes hold everything that
   changed since the last release.
2. A tag like `v0.14.0` starts the
   [release workflow](../.github/workflows/release.yml). It builds and signs
   the packages and puts them on a draft release.
3. The packages are tried on Linux and Windows: install, upgrade over the last
   release, uninstall.
4. The draft is published, and running copies of LDM start to offer it.

## Build the packages yourself

`just dist` builds all three packages into `dist/`. `just setup` shows which
tools are missing. The Linux package is built in a Debian 12 container, so it
also runs on older systems. Run `just build-image` once to make the container
image.

If you package LDM for a Linux distribution, build with `LDM_UPDATES=off`.
This turns the update check off, because the package manager updates LDM.
