use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Deserialize, Serialize)]
struct PkgMeta {
    name: String,
    version: String,
    exec: String,
    #[serde(default)]
    require_root: bool,
    #[serde(default)]
    bundle_libs: bool,
    #[serde(default)]
    gui: bool,
    #[serde(default)]
    host_deps: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct GlobalConfig {
    repo_url: Option<String>,
}

struct HostSystem {
    distro: String,
    pkg_manager: &'static str,
    install_cmd: &'static str,
}

struct Paths {
    store: PathBuf,
    mnt: PathBuf,
    apps: PathBuf,
    bin: PathBuf,
    tmp: PathBuf,
    config: PathBuf,
}

impl Paths {
    fn new() -> io::Result<Self> {
        let home = env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/tmp"));
        let root = home.join(".sqpkg");
        let p = Self {
            store: root.join("store"),
            mnt: root.join("mnt"),
            apps: root.join("apps"),
            bin: root.join("bin"),
            tmp: root.join("tmp"),
            config: root.join("config.toml"),
        };
        fs::create_dir_all(&p.store)?;
        fs::create_dir_all(&p.mnt)?;
        fs::create_dir_all(&p.apps)?;
        fs::create_dir_all(&p.bin)?;
        fs::create_dir_all(&p.tmp)?;
        Ok(p)
    }

    fn load_config(&self) -> GlobalConfig {
        fs::read_to_string(&self.config)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }
}

fn detect_host_system() -> HostSystem {
    let content = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let mut pretty_name: Option<String> = None;
    let mut id = String::new();
    let mut id_like = String::new();

    for line in content.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let val = v.trim().trim_matches('"');
        match k.trim() {
            "PRETTY_NAME" => pretty_name = Some(val.to_owned()),
            "NAME" if pretty_name.is_none() => pretty_name = Some(val.to_owned()),
            "ID" => id = val.to_lowercase(),
            "ID_LIKE" => id_like = val.to_lowercase(),
            _ => {}
        }
    }

    let combined = format!("{id} {id_like}");
    let (pkg_manager, install_cmd) = if combined.contains("altus")
        || combined.contains("artix")
        || combined.contains("arch")
        || combined.contains("manjaro")
    {
        ("pacman", "pacman -S squashfs-tools squashfuse curl")
    } else if combined.contains("debian") || combined.contains("ubuntu") {
        ("apt", "apt install squashfs-tools squashfuse curl")
    } else if combined.contains("fedora") || combined.contains("rhel") {
        ("dnf", "dnf install squashfs-tools squashfuse curl")
    } else if combined.contains("alpine") {
        ("apk", "apk add squashfs-tools squashfuse curl")
    } else if combined.contains("suse") {
        ("zypper", "zypper install squashfs squashfuse curl")
    } else if combined.contains("void") {
        ("xbps", "xbps-install -S squashfs-tools squashfuse curl")
    } else if combined.contains("freebsd") || combined.contains("illumos") {
        ("pkg", "pkg install squashfs-tools squashfuse curl")
    } else if combined.contains("crux") {
        ("prt-get", "prt-get depinst squashfs-tools squashfuse curl")
    } else if combined.contains("gentoo") {
        (
            "emerge",
            "emerge sys-fs/squashfs-tools sys-fs/squashfuse net-misc/curl",
        )
    } else {
        detect_pm_from_path()
    };

    HostSystem {
        distro: pretty_name.unwrap_or_else(|| String::from("Unknown Linux/Unix")),
        pkg_manager,
        install_cmd,
    }
}

fn detect_pm_from_path() -> (&'static str, &'static str) {
    let candidates = [
        ("pacman", "pacman -S squashfs-tools squashfuse curl"),
        ("apt-get", "apt install squashfs-tools squashfuse curl"),
        ("dnf", "dnf install squashfs-tools squashfuse curl"),
        ("apk", "apk add squashfs-tools squashfuse curl"),
        ("zypper", "zypper install squashfs squashfuse curl"),
        (
            "xbps-install",
            "xbps-install -S squashfs-tools squashfuse curl",
        ),
        ("pkg", "pkg install squashfs-tools squashfuse curl"),
        ("prt-get", "prt-get depinst squashfs-tools squashfuse curl"),
        (
            "emerge",
            "emerge sys-fs/squashfs-tools sys-fs/squashfuse net-misc/curl",
        ),
    ];
    for (bin, cmd) in candidates {
        if tool_exists(bin) {
            return (bin, cmd);
        }
    }
    ("unknown", "install squashfs-tools, squashfuse and curl")
}

fn tool_exists(bin: &str) -> bool {
    let path_var = env::var("PATH").unwrap_or_default();
    path_var
        .split(':')
        .any(|dir| Path::new(dir).join(bin).is_file())
}

fn missing_tool_error(tool: &str) -> io::Error {
    let host = detect_host_system();
    io::Error::new(
        io::ErrorKind::NotFound,
        format!(
            "'{tool}' not found on {} (pm: {}) — install with: {}",
            host.distro, host.pkg_manager, host.install_cmd
        ),
    )
}

fn is_mounted(mountpoint: &Path) -> bool {
    if mountpoint.join(".sqpkg-extracted").is_file() {
        return true;
    }
    let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
        return false;
    };
    let target = mountpoint.to_string_lossy();
    mounts
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(target.as_ref()))
}

fn mount_sqpkg(img_file: &Path, mountpoint: &Path) -> io::Result<()> {
    if is_mounted(mountpoint) {
        return Ok(());
    }
    fs::create_dir_all(mountpoint)?;
    let fuse_ok = Command::new("squashfuse")
        .arg("-o")
        .arg("ro")
        .arg(img_file)
        .arg(mountpoint)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if fuse_ok {
        return Ok(());
    }

    println!("squashfuse unsupported compression, falling back to unsquashfs...");
    let status = Command::new("unsquashfs")
        .arg("-f")
        .arg("-d")
        .arg(mountpoint)
        .arg(img_file)
        .status()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                missing_tool_error("unsquashfs")
            } else {
                e
            }
        })?;

    if !status.success() {
        return Err(io::Error::other(
            "both squashfuse and unsquashfs failed to open image",
        ));
    }
    let _ = fs::write(mountpoint.join(".sqpkg-extracted"), b"1");
    Ok(())
}

fn unmount_sqpkg(mountpoint: &Path) {
    if mountpoint.join(".sqpkg-extracted").is_file() {
        let _ = fs::remove_dir_all(mountpoint);
        return;
    }
    if !is_mounted(mountpoint) {
        return;
    }
    let ok = Command::new("fusermount")
        .arg("-u")
        .arg(mountpoint)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        let _ = Command::new("umount").arg(mountpoint).status();
    }
}

fn parse_snap_yaml(yaml: &str) -> io::Result<PkgMeta> {
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut primary_exec: Option<String> = None;
    let mut fallback_exec: Option<String> = None;
    let mut in_apps = false;
    let mut current_app_block = String::new();

    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();
        if indent == 0 {
            in_apps = trimmed == "apps:";
            current_app_block.clear();
            if let Some((k, v)) = trimmed.split_once(':') {
                let val = v.trim().trim_matches(|c| c == '\'' || c == '"');
                match k.trim() {
                    "name" if !val.is_empty() => name = Some(val.to_owned()),
                    "version" if !val.is_empty() => version = Some(val.to_owned()),
                    _ => {}
                }
            }
        } else if in_apps && let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if val.is_empty() {
                current_app_block = key.to_owned();
            } else if key == "command" {
                let raw_cmd = val.trim_matches(|c| c == '\'' || c == '"');
                let picked = if let Some((_, after_snap)) = raw_cmd.split_once("$SNAP/") {
                    after_snap.split_whitespace().next().unwrap_or("")
                } else {
                    raw_cmd.split_whitespace().next().unwrap_or("")
                };
                let clean = picked.trim_start_matches("./");
                if !clean.is_empty() && !clean.starts_with("snap/hooks/") {
                    if name.as_deref() == Some(current_app_block.as_str()) {
                        primary_exec = Some(clean.to_owned());
                    } else if fallback_exec.is_none() {
                        fallback_exec = Some(clean.to_owned());
                    }
                }
            }
        }
    }

    let name = name.ok_or_else(|| io::Error::other("missing 'name' in meta/snap.yaml"))?;
    let version = version.unwrap_or_else(|| String::from("0.0.0"));
    let exec = primary_exec
        .or(fallback_exec)
        .unwrap_or_else(|| format!("bin/{name}"));

    Ok(PkgMeta {
        name,
        version,
        exec,
        require_root: false,
        bundle_libs: false,
        gui: false,
        host_deps: Vec::new(),
    })
}

fn read_meta_from_image(img_file: &Path, is_snap: bool) -> io::Result<PkgMeta> {
    let meta_file = if is_snap {
        "meta/snap.yaml"
    } else {
        "sqpkg.toml"
    };
    let out = Command::new("unsquashfs")
        .args(["-cat"])
        .arg(img_file)
        .arg(meta_file)
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                missing_tool_error("unsquashfs")
            } else {
                e
            }
        })?;

    if !out.status.success() {
        return Err(io::Error::other(format!(
            "missing or unreadable '{meta_file}' inside image"
        )));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    if is_snap {
        parse_snap_yaml(&raw)
    } else {
        toml::from_str(&raw).map_err(|e| io::Error::other(format!("invalid sqpkg.toml: {e}")))
    }
}
fn read_meta_from_dir(dir: &Path) -> io::Result<PkgMeta> {
    let toml_path = dir.join("sqpkg.toml");
    if toml_path.is_file() {
        let raw = fs::read_to_string(toml_path)?;
        return toml::from_str(&raw)
            .map_err(|e| io::Error::other(format!("invalid sqpkg.toml: {e}")));
    }
    let snap_yaml = dir.join("meta").join("snap.yaml");
    if snap_yaml.is_file() {
        let raw = fs::read_to_string(snap_yaml)?;
        return parse_snap_yaml(&raw);
    }
    Err(io::Error::other("missing sqpkg.toml or meta/snap.yaml"))
}
fn check_root_requirement(meta: &PkgMeta) -> io::Result<()> {
    if meta.require_root && unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "'{}' requires root privileges (require_root = true in sqpkg.toml)",
                meta.name
            ),
        ));
    }
    Ok(())
}
fn update_symlink(target: &Path, link: &Path) -> io::Result<()> {
    if link.exists() || link.symlink_metadata().is_ok() {
        let _ = fs::remove_file(link);
    }
    symlink(target, link)
}
fn cleanup_old_revisions(paths: &Paths, app: &str, keep_rev: &str) {
    let mnt_app = paths.mnt.join(app);
    if let Ok(entries) = fs::read_dir(&mnt_app) {
        for e in entries.flatten() {
            let rev = e.file_name().to_string_lossy().into_owned();
            if rev != keep_rev {
                unmount_sqpkg(&e.path());
                let _ = fs::remove_dir_all(e.path());
            }
        }
    }
    let prefix = format!("{app}-");
    let keep_file = format!("{app}-{keep_rev}.sqpkg");
    if let Ok(entries) = fs::read_dir(&paths.store) {
        for e in entries.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            if fname.starts_with(&prefix) && fname.ends_with(".sqpkg") && fname != keep_file {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}
fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_symlink() {
            let target = fs::read_link(&src_path)?;
            let _ = fs::remove_file(&dst_path);
            symlink(target, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}
fn bundle_shared_libs(bin_path: &Path, staging_dir: &Path) -> io::Result<usize> {
    let out = Command::new("ldd").arg(bin_path).output()?;
    if !out.status.success() {
        return Ok(0);
    }
    let lib_dir = staging_dir.join("lib");
    fs::create_dir_all(&lib_dir)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        let path_str = if let Some((_, right)) = trimmed.split_once("=>") {
            right.split_whitespace().next()
        } else if trimmed.starts_with('/') {
            trimmed.split_whitespace().next()
        } else {
            None
        };
        let Some(p) = path_str else {
            continue;
        };
        let lib_path = Path::new(p);
        let Some(fname) = lib_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if fname.starts_with("ld-linux")
            || fname.starts_with("libc.so")
            || fname.starts_with("libm.so")
            || fname.starts_with("libpthread.so")
            || fname.starts_with("libdl.so")
            || fname.starts_with("librt.so")
        {
            continue;
        }
        if lib_path.is_file() {
            let dest = lib_dir.join(fname);
            if !dest.exists() {
                fs::copy(lib_path, &dest)?;
                count += 1;
            }
        }
    }
    Ok(count)
}
fn list_host_pkg_files(pkg_manager: &str, pkg: &str) -> io::Result<Vec<PathBuf>> {
    let out = match pkg_manager {
        "pacman" => Command::new("pacman").args(["-Qlq", pkg]).output()?,
        "apt" | "apt-get" => Command::new("dpkg").args(["-L", pkg]).output()?,
        "dnf" | "zypper" => Command::new("rpm").args(["-ql", pkg]).output()?,
        "apk" => Command::new("apk").args(["info", "-Lq", pkg]).output()?,
        "xbps" | "xbps-install" => Command::new("xbps-query").args(["-f", pkg]).output()?,
        "pkg" => Command::new("pkg").args(["info", "-lq", pkg]).output()?,
        "prt-get" => Command::new("pkginfo").args(["-l", pkg]).output()?,
        "emerge" => Command::new("equery").args(["files", pkg]).output()?,
        _ => {
            return Err(io::Error::other(format!(
                "unsupported package manager '{pkg_manager}' for host_deps"
            )));
        }
    };
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "host package '{pkg}' not found via {pkg_manager}"
        )));
    }
    let files = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    Ok(files)
}
fn bundle_host_packages(
    host: &HostSystem,
    packages: &[String],
    staging_dir: &Path,
) -> io::Result<usize> {
    let mut copied = HashSet::new();
    for pkg in packages {
        let files = list_host_pkg_files(host.pkg_manager, pkg)?;
        for src in files {
            if !src.is_file() {
                continue;
            }
            let rel = src.strip_prefix("/").unwrap_or(&src);
            if rel.starts_with("usr/share/doc")
                || rel.starts_with("usr/share/man")
                || rel.starts_with("usr/include")
            {
                continue;
            }
            let dest = staging_dir.join(rel);
            if copied.insert(dest.clone()) {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(&src, &dest)?;
            }
        }
    }
    Ok(copied.len())
}
fn cmd_pack(src_dir: &Path, out_file: &Path, force_bundle: bool) -> io::Result<()> {
    let meta = read_meta_from_dir(src_dir)?;
    let exec_path = src_dir.join(&meta.exec);
    if !exec_path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "executable '{}' not found inside source directory",
                meta.exec
            ),
        ));
    }
    let need_staging = force_bundle || meta.bundle_libs || !meta.host_deps.is_empty();
    let staging = env::temp_dir().join(format!("sqpkg-pack-{}", std::process::id()));
    let pack_root = if need_staging {
        let _ = fs::remove_dir_all(&staging);
        copy_dir_recursive(src_dir, &staging)?;
        if force_bundle || meta.bundle_libs {
            let n = bundle_shared_libs(&staging.join(&meta.exec), &staging)?;
            println!("bundled {n} shared libraries via ldd");
        }
        if !meta.host_deps.is_empty() {
            let host = detect_host_system();
            let n = bundle_host_packages(&host, &meta.host_deps, &staging)?;
            println!(
                "bundled {n} files from host packages {:?} ({} / {})",
                meta.host_deps, host.distro, host.pkg_manager
            );
        }
        staging.as_path()
    } else {
        src_dir
    };
    let status = Command::new("mksquashfs")
        .arg(pack_root)
        .arg(out_file)
        .arg("-comp")
        .arg("zstd")
        .arg("-noappend")
        .status()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                missing_tool_error("mksquashfs")
            } else {
                e
            }
        })?;
    if need_staging {
        let _ = fs::remove_dir_all(&staging);
    }
    if !status.success() {
        return Err(io::Error::other("mksquashfs failed"));
    }
    println!(
        "packed {} v{} -> {}",
        meta.name,
        meta.version,
        out_file.display()
    );
    Ok(())
}
fn host_snap_arch() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "arm" => "armhf",
        "riscv64" => "riscv64",
        other => other,
    }
}
fn fetch_from_snapcraft(snap_name: &str, dest_dir: &Path) -> io::Result<PathBuf> {
    let arch = host_snap_arch();
    let snap_slug = snap_name.trim().to_lowercase();
    let base = concat!("https://", "api.", "snapcraft.io", "/v2/snaps/info/");
    let info_url = format!("{base}{snap_slug}?fields=download");
    println!("querying Snapcraft Store for '{snap_slug}' ({arch})...");
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "-H",
            "Snap-Device-Series: 16",
            "-H",
            &format!("Snap-Device-Architecture: {arch}"),
            &info_url,
        ])
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                missing_tool_error("curl")
            } else {
                e
            }
        })?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "snap '{snap_slug}' not found on Snapcraft Store (HTTP error)"
        )));
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let download_url = body
        .split("\"url\":\"")
        .skip(1)
        .filter_map(|part| part.split('"').next())
        .find(|u| u.ends_with(".snap"))
        .ok_or_else(|| {
            io::Error::other(format!(
                "no {arch} .snap download URL found for '{snap_slug}'"
            ))
        })?;
    let out_file = dest_dir.join(format!("{snap_slug}.snap"));
    println!("downloading {download_url}...");
    let ok = Command::new("curl")
        .args(["-fSL", download_url, "-o"])
        .arg(&out_file)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        return Err(io::Error::other(format!(
            "failed to download snap from {download_url}"
        )));
    }
    Ok(out_file)
}
fn fetch_or_resolve(
    paths: &Paths,
    target: &str,
    is_snap: bool,
    dest_dir: &Path,
) -> io::Result<PathBuf> {
    let local = PathBuf::from(target);
    if local.is_file() {
        return Ok(local);
    }
    if is_snap {
        return fetch_from_snapcraft(target, dest_dir);
    }
    let cfg = paths.load_config();
    let Some(repo) = cfg.repo_url else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "file '{target}' not found locally and no repo_url configured in {}",
                paths.config.display()
            ),
        ));
    };
    let url = format!("{}/{}.sqpkg", repo.trim_end_matches('/'), target);
    let out_file = dest_dir.join(format!("{target}.sqpkg"));
    let ok = Command::new("curl")
        .args(["-fsSL", &url, "-o"])
        .arg(&out_file)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        return Err(io::Error::other(format!("failed to download {url}")));
    }
    Ok(out_file)
}
fn desktop_dir() -> PathBuf {
    let base = env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            env::var("HOME")
                .map(|h| PathBuf::from(h).join(".local/share"))
                .unwrap_or_else(|_| PathBuf::from("/tmp"))
        });
    base.join("applications")
}
fn find_desktop_file(mnt_dir: &Path) -> Option<String> {
    for candidate_dir in [mnt_dir.join("meta/gui"), mnt_dir.to_path_buf()] {
        if let Ok(entries) = fs::read_dir(&candidate_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("desktop")
                    && let Ok(content) = fs::read_to_string(&p)
                {
                    return Some(content);
                }
            }
        }
    }
    None
}
fn copy_persistent_icon(mnt_dir: &Path, app_dir: &Path, hint: Option<&str>) -> Option<PathBuf> {
    if let Some(rel) = hint {
        let cleaned = rel
            .trim()
            .trim_start_matches("${SNAP}/")
            .trim_start_matches("$SNAP/")
            .trim_start_matches('/');
        let src = mnt_dir.join(cleaned);
        if src.is_file() {
            let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("png");
            let dest = app_dir.join(format!("icon.{ext}"));
            if fs::copy(&src, &dest).is_ok() {
                return Some(dest);
            }
        }
    }
    for candidate_dir in [mnt_dir.join("meta/gui"), mnt_dir.to_path_buf()] {
        if let Ok(entries) = fs::read_dir(&candidate_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
                if stem == "icon" && matches!(ext, "png" | "svg" | "xpm" | "ico") {
                    let dest = app_dir.join(format!("icon.{ext}"));
                    if fs::copy(&p, &dest).is_ok() {
                        return Some(dest);
                    }
                }
            }
        }
    }
    None
}
fn install_desktop_entry(paths: &Paths, meta: &PkgMeta, mnt_dir: &Path, is_snap: bool) {
    let bundled_desktop = find_desktop_file(mnt_dir);
    if !meta.gui && !(is_snap && bundled_desktop.is_some()) {
        remove_desktop_entry(&meta.name);
        return;
    }
    let out_dir = desktop_dir();
    if fs::create_dir_all(&out_dir).is_err() {
        return;
    }
    let bin_exec = paths.bin.join(&meta.name);
    let app_dir = paths.apps.join(&meta.name);
    let final_content = if let Some(raw) = bundled_desktop {
        let mut lines = Vec::new();
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("Exec=") {
                let args_part = rest.split_once(' ').map(|(_, a)| a).unwrap_or("");
                if args_part.is_empty() {
                    lines.push(format!("Exec={}", bin_exec.display()));
                } else {
                    lines.push(format!("Exec={} {args_part}", bin_exec.display()));
                }
            } else if let Some(icon_val) = line.strip_prefix("Icon=") {
                if let Some(persisted) = copy_persistent_icon(mnt_dir, &app_dir, Some(icon_val)) {
                    lines.push(format!("Icon={}", persisted.display()));
                } else {
                    lines.push(line.to_owned());
                }
            } else {
                lines.push(line.to_owned());
            }
        }
        lines.join("\n") + "\n"
    } else {
        let icon_line = copy_persistent_icon(mnt_dir, &app_dir, None)
            .map(|p| format!("Icon={}\n", p.display()))
            .unwrap_or_default();
        format!(
            "[Desktop Entry]\nType=Application\nName={}\nExec={} %U\n{}Terminal=false\n",
            meta.name,
            bin_exec.display(),
            icon_line
        )
    };
    let dest = out_dir.join(format!("sqpkg-{}.desktop", meta.name));
    if fs::write(&dest, final_content).is_ok() {
        let _ = Command::new("update-desktop-database")
            .arg(&out_dir)
            .status();
    }
}
fn remove_desktop_entry(app: &str) {
    let out_dir = desktop_dir();
    let dest = out_dir.join(format!("sqpkg-{app}.desktop"));
    if fs::remove_file(&dest).is_ok() {
        let _ = Command::new("update-desktop-database")
            .arg(&out_dir)
            .status();
    }
}

fn cmd_install(paths: &Paths, target: &str, is_snap: bool) -> io::Result<()> {
    let tmp_dl = paths.tmp.join(format!("dl-{}", std::process::id()));
    fs::create_dir_all(&tmp_dl)?;
    let src_img = fetch_or_resolve(paths, target, is_snap, &tmp_dl)?;
    let meta = read_meta_from_image(&src_img, is_snap)?;
    let stored_img = paths
        .store
        .join(format!("{}-{}.sqpkg", meta.name, meta.version));
    fs::copy(&src_img, &stored_img)?;
    let _ = fs::remove_dir_all(&tmp_dl);
    let mnt_dir = paths.mnt.join(&meta.name).join(&meta.version);
    mount_sqpkg(&stored_img, &mnt_dir)?;
    let app_dir = paths.apps.join(&meta.name);
    fs::create_dir_all(&app_dir)?;
    let snap_marker = app_dir.join(".snap");
    if is_snap {
        let _ = fs::write(&snap_marker, b"1");
    } else {
        let _ = fs::remove_file(&snap_marker);
    }
    let current_link = app_dir.join("current");
    update_symlink(&mnt_dir, &current_link)?;
    let self_bin = env::current_exe()?;
    let bin_link = paths.bin.join(&meta.name);
    update_symlink(&self_bin, &bin_link)?;
    install_desktop_entry(paths, &meta, &mnt_dir, is_snap);
    cleanup_old_revisions(paths, &meta.name, &meta.version);
    println!(
        "installed {} v{} -> {}",
        meta.name,
        meta.version,
        bin_link.display()
    );
    Ok(())
}

fn cmd_update(paths: &Paths, target: Option<&str>) -> io::Result<()> {
    if let Some(pkg) = target {
        let is_snap = pkg.ends_with(".snap") || paths.apps.join(pkg).join(".snap").is_file();
        cmd_install(paths, pkg, is_snap)?;
        return Ok(());
    }
    let mut installed: Vec<String> = fs::read_dir(&paths.apps)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    installed.sort();
    if installed.is_empty() {
        println!("no packages installed");
        return Ok(());
    }
    for app in installed {
        if app.starts_with('.') {
            continue;
        }
        let is_snap = paths.apps.join(&app).join(".snap").is_file();
        println!("updating {app}...");
        cmd_install(paths, &app, is_snap)?;
    }
    Ok(())
}

fn ensure_snapctl_shim(paths: &Paths) -> io::Result<PathBuf> {
    let shim_dir = paths.apps.join(".shims");
    fs::create_dir_all(&shim_dir)?;
    let snapctl_path = shim_dir.join("snapctl");
    if !snapctl_path.is_file() {
        fs::write(&snapctl_path, "#!/bin/sh\nexit 0\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&snapctl_path, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(shim_dir)
}

fn build_ld_library_path(mnt_dir: &Path, orig_ld: &str) -> String {
    let subdirs = [
        "lib",
        "usr/lib",
        "lib/x86_64-linux-gnu",
        "usr/lib/x86_64-linux-gnu",
        "lib/i386-linux-gnu",
        "usr/lib/i386-linux-gnu",
        "lib32",
        "usr/lib32",
    ];
    let mut parts: Vec<String> = subdirs
        .iter()
        .map(|sub| mnt_dir.join(sub))
        .filter(|p| p.is_dir())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if !orig_ld.is_empty() {
        parts.push(orig_ld.to_owned());
    }
    parts.join(":")
}

fn cmd_try(paths: &Paths, target: &str, is_snap: bool, app_args: &[String]) -> io::Result<()> {
    let sandbox = paths.tmp.join(format!("try-{}", std::process::id()));
    let mnt_dir = sandbox.join("mnt");
    let fake_home = sandbox.join("home");
    let fake_bin = sandbox.join("fake-bin");
    fs::create_dir_all(&mnt_dir)?;
    fs::create_dir_all(fake_home.join(".config"))?;
    fs::create_dir_all(&fake_bin)?;

    let snapctl_path = fake_bin.join("snapctl");
    let _ = fs::write(&snapctl_path, "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&snapctl_path, fs::Permissions::from_mode(0o755));
    }

    let res = (|| -> io::Result<()> {
        let img = fetch_or_resolve(paths, target, is_snap, &sandbox)?;
        let meta = read_meta_from_image(&img, is_snap)?;
        check_root_requirement(&meta)?;
        mount_sqpkg(&img, &mnt_dir)?;

        let snap_data = fake_home.join("snap").join(&meta.name).join("current");
        let snap_common = fake_home.join("snap").join(&meta.name).join("common");
        let _ = fs::create_dir_all(&snap_data);
        let _ = fs::create_dir_all(&snap_common);

        let bin_path = mnt_dir.join(&meta.exec);
        let orig_path = env::var("PATH").unwrap_or_default();
        let orig_ld = env::var("LD_LIBRARY_PATH").unwrap_or_default();

        let new_path = format!(
            "{}:{}:{}:{orig_path}",
            fake_bin.display(),
            mnt_dir.join("bin").display(),
            mnt_dir.join("usr/bin").display()
        );
        let new_ld = build_ld_library_path(&mnt_dir, &orig_ld);

        let status = Command::new(&bin_path)
            .args(app_args)
            .env("HOME", &fake_home)
            .env("XDG_CONFIG_HOME", fake_home.join(".config"))
            .env("SNAP", &mnt_dir)
            .env("SNAP_NAME", &meta.name)
            .env("SNAP_INSTANCE_NAME", &meta.name)
            .env("SNAP_VERSION", &meta.version)
            .env("SNAP_REVISION", "1")
            .env("SNAP_ARCH", host_snap_arch())
            .env("SNAP_USER_DATA", &snap_data)
            .env("SNAP_USER_COMMON", &snap_common)
            .env("SNAP_DATA", &snap_data)
            .env("SNAP_COMMON", &snap_common)
            .env("PATH", new_path)
            .env("LD_LIBRARY_PATH", new_ld)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;

        if !status.success() {
            std::process::exit(status.code().unwrap_or(1));
        }
        Ok(())
    })();

    unmount_sqpkg(&mnt_dir);
    let _ = fs::remove_dir_all(&sandbox);
    res
}

fn cmd_list(paths: &Paths) -> io::Result<()> {
    for entry in fs::read_dir(&paths.apps)?.flatten() {
        let app = entry.file_name().to_string_lossy().into_owned();
        if app.starts_with('.') {
            continue;
        }
        let current = entry.path().join("current");
        let rev = fs::read_link(&current)
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| String::from("?"));
        let mounted = if is_mounted(&paths.mnt.join(&app).join(&rev)) {
            "mounted"
        } else {
            "lazy"
        };
        println!("{app} v{rev} ({mounted})");
    }
    Ok(())
}

fn cmd_remove(paths: &Paths, app: &str) -> io::Result<()> {
    let mnt_app = paths.mnt.join(app);
    if let Ok(entries) = fs::read_dir(&mnt_app) {
        for e in entries.flatten() {
            unmount_sqpkg(&e.path());
        }
    }
    let _ = fs::remove_dir_all(&mnt_app);
    let _ = fs::remove_dir_all(paths.apps.join(app));
    let _ = fs::remove_file(paths.bin.join(app));
    remove_desktop_entry(app);
    let prefix = format!("{app}-");
    for e in fs::read_dir(&paths.store)?.flatten() {
        if e.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = fs::remove_file(e.path());
        }
    }
    println!("removed {app}");
    Ok(())
}

fn cmd_doctor(paths: &Paths) {
    let host = detect_host_system();
    println!("Distro:          {}", host.distro);
    println!("Package manager: {}", host.pkg_manager);
    println!("Store path:      {}", paths.bin.display());
    let in_path = env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .any(|p| Path::new(p) == paths.bin);
    println!(
        "In $PATH:        {}",
        if in_path {
            "yes"
        } else {
            "no (add ~/.sqpkg/bin to PATH)"
        }
    );
    for tool in ["mksquashfs", "unsquashfs", "squashfuse", "ldd", "curl"] {
        println!(
            "Tool {:<11} {}",
            format!("{tool}:"),
            if tool_exists(tool) { "ok" } else { "MISSING" }
        );
    }
}

fn run_symlinked_app(paths: &Paths, app_name: &str, args: &[String]) -> io::Result<()> {
    let current_link = paths.apps.join(app_name).join("current");
    let target_mnt = fs::read_link(&current_link)?;
    let rev = target_mnt
        .file_name()
        .ok_or_else(|| io::Error::other("broken current symlink"))?
        .to_string_lossy();
    let stored_img = paths.store.join(format!("{app_name}-{rev}.sqpkg"));

    mount_sqpkg(&stored_img, &target_mnt)?;

    let meta = read_meta_from_dir(&target_mnt)?;
    check_root_requirement(&meta)?;

    let user_home = env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"));
    let snap_data = user_home.join("snap").join(&meta.name).join("current");
    let snap_common = user_home.join("snap").join(&meta.name).join("common");
    let _ = fs::create_dir_all(&snap_data);
    let _ = fs::create_dir_all(&snap_common);

    let bin_path = target_mnt.join(&meta.exec);
    let orig_path = env::var("PATH").unwrap_or_default();
    let orig_ld = env::var("LD_LIBRARY_PATH").unwrap_or_default();
    let shim_dir = ensure_snapctl_shim(paths)?;
    let new_path = format!(
        "{}:{}:{}:{orig_path}",
        shim_dir.display(),
        target_mnt.join("bin").display(),
        target_mnt.join("usr/bin").display()
    );
    let new_ld = build_ld_library_path(&target_mnt, &orig_ld);

    let err = Command::new(&bin_path)
        .args(args)
        .env("SNAP", &target_mnt)
        .env("SNAP_NAME", &meta.name)
        .env("SNAP_INSTANCE_NAME", &meta.name)
        .env("SNAP_VERSION", &meta.version)
        .env("SNAP_REVISION", "1")
        .env("SNAP_ARCH", host_snap_arch())
        .env("SNAP_USER_DATA", &snap_data)
        .env("SNAP_USER_COMMON", &snap_common)
        .env("SNAP_DATA", &snap_data)
        .env("SNAP_COMMON", &snap_common)
        .env("PATH", new_path)
        .env("LD_LIBRARY_PATH", new_ld)
        .exec();
    Err(err)
}
fn cmd_setup(paths: &Paths, shell_arg: Option<&str>) -> io::Result<()> {
    let home = env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"));

    let detected = env::var("SHELL").unwrap_or_default();
    let shell_name = shell_arg
        .unwrap_or_else(|| detected.rsplit('/').next().unwrap_or("sh"))
        .trim()
        .to_lowercase();

    let (rc_file, export_line) = match shell_name.as_str() {
        "zsh" => (
            home.join(".zshrc"),
            String::from(r#"export PATH="$HOME/.sqpkg/bin:$PATH""#),
        ),
        "fish" => {
            let fish_conf = home.join(".config/fish/config.fish");
            if let Some(parent) = fish_conf.parent() {
                fs::create_dir_all(parent)?;
            }
            (fish_conf, String::from("fish_add_path $HOME/.sqpkg/bin"))
        }
        "bash" => (
            home.join(".bashrc"),
            String::from(r#"export PATH="$HOME/.sqpkg/bin:$PATH""#),
        ),
        "sh" | "dash" | "ash" | "ksh" | "mksh" => (
            home.join(".profile"),
            String::from(r#"export PATH="$HOME/.sqpkg/bin:$PATH""#),
        ),
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported shell '{other}' (supported: bash, zsh, fish, sh)"),
            ));
        }
    };

    let existing = fs::read_to_string(&rc_file).unwrap_or_default();
    if existing.contains(".sqpkg/bin") {
        println!(
            "{} is already configured in {}",
            paths.bin.display(),
            rc_file.display()
        );
        return Ok(());
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str("\n# SquashPKG\n");
    updated.push_str(&export_line);
    updated.push('\n');

    fs::write(&rc_file, updated)?;
    println!("added {} to {}", paths.bin.display(), rc_file.display());
    println!("run: source {}", rc_file.display());
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let invoked = Path::new(&args[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("sqpkg");

    let Ok(paths) = Paths::new() else {
        eprintln!("sqpkg: failed to initialize ~/.sqpkg");
        std::process::exit(1);
    };

    let result = if invoked != "sqpkg" {
        run_symlinked_app(&paths, invoked, &args[1..])
    } else {
        match args.get(1).map(String::as_str) {
            Some("pack") => {
                let (bundle, dir, out) = match (
                    args.get(2).map(String::as_str),
                    args.get(3).map(String::as_str),
                    args.get(4).map(String::as_str),
                ) {
                    (Some("--bundle"), Some(d), Some(o)) => (true, d, o),
                    (Some(d), Some(o), _) if d != "--bundle" => (false, d, o),
                    _ => {
                        eprintln!("usage: sqpkg pack [--bundle] <dir> <out.sqpkg>");
                        std::process::exit(1);
                    }
                };
                cmd_pack(Path::new(dir), Path::new(out), bundle)
            }
            Some("install") => {
                let (is_snap, target) = match (
                    args.get(2).map(String::as_str),
                    args.get(3).map(String::as_str),
                ) {
                    (Some("--snap"), Some(t)) => (true, t),
                    (Some(t), _) if t != "--snap" => (false, t),
                    _ => {
                        eprintln!("usage: sqpkg install [--snap] <file|name>");
                        std::process::exit(1);
                    }
                };
                cmd_install(&paths, target, is_snap)
            }
            Some("try") => {
                let (is_snap, target, rest) = match args.get(2).map(String::as_str) {
                    Some("--snap") if args.len() >= 4 => (true, args[3].as_str(), &args[4..]),
                    Some(t) if t != "--snap" => (false, t, &args[3..]),
                    _ => {
                        eprintln!("usage: sqpkg try [--snap] <file|name> [args...]");
                        std::process::exit(1);
                    }
                };
                cmd_try(&paths, target, is_snap, rest)
            }
            Some("update") => cmd_update(&paths, args.get(2).map(String::as_str)),
            Some("list") => cmd_list(&paths),
            Some("remove") if args.len() >= 3 => cmd_remove(&paths, &args[2]),
            Some("setup") => cmd_setup(&paths, args.get(2).map(String::as_str)),
            Some("doctor") => {
                cmd_doctor(&paths);
                Ok(())
            }
            _ => {
                eprintln!(
                    "commands:\n  sqpkg pack [--bundle] <dir> <out.sqpkg>\n  sqpkg install [--snap] <file|name>\n  sqpkg try [--snap] <file|name> [args...]\n  sqpkg update [file|name]\n  sqpkg list\n  sqpkg remove <app>\n  sqpkg doctor\n  sqpkg setup [bash|zsh|fish|sh]"
                );
                std::process::exit(1);
            }
        }
    };

    if let Err(err) = result {
        eprintln!("sqpkg: {err}");
        std::process::exit(1);
    }
}
