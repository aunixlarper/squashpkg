# SquashPKG (`sqpkg`)

A lightweight, daemonless SquashFS package manager written in Rust (`edition = "2024"`).

`SquashPKG` takes the best parts of immutable SquashFS application bundles—compressed single-file packages, read-only user-space FUSE mounting, and clean ephemeral sandboxes—without background daemons, `systemd` dependencies, `/dev/loop*` clutter, or propietary stores.

```text
~/.sqpkg/
├── config.toml             # Optional remote repository URL
├── store/                  # Compressed .sqpkg images (only active versions kept)
├── mnt/<app>/<rev>/        # Read-only squashfuse mounts (or unsquashfs fallback)
├── apps/<app>/current      # Symlink to active revision
└── bin/<app> -> sqpkg      # BusyBox-style argv launchers in \$PATH
```

## Features

- **Zero background daemons:** No resident service (`snapd`) or `systemd` required—packages mount on first run via `squashfuse` and stay mounted until shutdown.
- **Rootless by default:** Mounts in user space without `root` privileges. Packages that genuinely need elevated permissions can enforce `require_root = true` in `sqpkg.toml`.
- **Ephemeral `try` mode:** Run any `.sqpkg` or `.snap` inside an isolated temporary `HOME` and mountpoint (`sqpkg try`) that cleans itself up completely on exit.
- **Clean upgrades (`update`):** Automatically unmounts and deletes previous revisions so old versions never eat up disk space.
- **Native `.snap` compatibility (`--snap`):** Can fetch and run `.snap` packages directly from the Snapcraft Store API or local `.snap` files (including LZO fallback extraction via `unsquashfs`).
- **Smart dependency bundling (`pack --bundle`):** Detects your host distro and native package manager (`pacman`, `apt`, `dnf`, `apk`, `xbps`, `zypper`, `pkg`) via `/etc/os-release` to bundle shared libraries (`ldd`) and `host_deps` directly inside the `.sqpkg`.

## Package Manifest (`sqpkg.toml`)

Place a `sqpkg.toml` at the root of your application directory before running `sqpkg pack`:

```toml
name = "myapp"
version = "0.1.0"
exec = "bin/myapp"
require_root = false
bundle_libs = true
host_deps = []
```

## Commands

| Command | Description |
| --- | --- |
| `sqpkg setup [bash\|zsh\|fish\|sh]` | Adds `~/.sqpkg/bin` to your shell configuration file |
| `sqpkg doctor` | Checks host distro, package manager, `$PATH`, and required tools |
| `sqpkg pack [--bundle] <dir> <out.sqpkg>` | Builds a zstd-compressed `.sqpkg` image (optionally bundling `.so` libs & `host_deps`) |
| `sqpkg install [--snap] <file\|name>` | Installs a local or remote `.sqpkg` / `.snap` into `~/.sqpkg` |
| `sqpkg try [--snap] <file\|name> [args...]` | Runs a package in a temporary sandbox and cleans up on exit |
| `sqpkg update [file\|name]` | Updates one or all installed packages and removes old revisions |
| `sqpkg list` | Lists installed applications and mount status |
| `sqpkg remove <app>` | Unmounts and removes an installed package completely |

## Quick Start

### 1. Build & Install

```sh
cargo build --release
sudo install -Dm755 target/release/sqpkg /usr/bin/sqpkg
sqpkg setup
sqpkg doctor
```

### 2. Pack & Install Your Own App

```sh
mkdir -p /tmp/vse-pkg/bin
cp /usr/local/bin/vse /tmp/vse-pkg/bin/vse

cat <<'EOF' > /tmp/vse-pkg/sqpkg.toml
name = "myapp"
version = "0.1.0"
exec = "bin/myapp"
require_root = false
EOF

sqpkg pack /tmp/vse-pkg /tmp/vse-0.1.0.sqpkg
sqpkg try /tmp/vse-0.1.0.sqpkg /tmp/test.txt
sqpkg install /tmp/vse-0.1.0.sqpkg
```

### 3. Optional Remote Repository (`~/.sqpkg/config.toml`)

```toml
repo_url = "https://example.com"
```

## Requirements

- `squashfs-tools` (`mksquashfs`, `unsquashfs`)
- `squashfuse`
- `curl` (for remote repositories and `--snap` store downloads)

## License

This project is licensed under the **GNU General Public License v2.0 or later** (`GPL-2.0-or-later`). See the [LICENSE](LICENSE "LICENSE") file for details.
