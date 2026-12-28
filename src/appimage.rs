//! AppImage and self-contained bundle discovery.
//!
//! AppImages carry their own icon and metadata in a standard root
//! (`.DirIcon`, `*.desktop`). A running AppImage already has that root mounted
//! at `APPDIR`; we read the icon and metadata from there and cache a copy by
//! the image's path. That lets the dock and launcher identify and draw the
//! application by its path and bundled icon instead of guessing from
//! `WM_CLASS`, and keeps the entry available after the process exits.
//!
//! Nothing here executes the image. When a process exposes `APPIMAGE`/`APPDIR`
//! we read the mount it already made; otherwise the process's mount table
//! still names the backing file for `mount_*` mounts.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::desktop::DesktopEntry;

const CACHE_DIR: &str = "maverick/appimages";
const META_FILE: &str = "meta.toml";
/// Refuse to copy an absurdly large file (or a mistaken `.DirIcon` symlink to
/// a huge asset) into the cache while handling a window map.
const MAX_ICON_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedMeta {
    path: String,
    name: String,
    /// File name inside this cache directory, not a full path.
    icon: String,
    mtime_ns: u128,
    size: u64,
}

fn cache_root() -> Option<PathBuf> {
    cache_root_from(
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

fn cache_root_from(xdg_cache_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(path) = xdg_cache_home {
        let path = Path::new(path);
        // XDG Base Directory says a relative value must be ignored.
        if !path.as_os_str().is_empty() && path.is_absolute() {
            return Some(path.join(CACHE_DIR));
        }
    }
    let home = Path::new(home?);
    if !home.is_absolute() {
        return None;
    }
    Some(home.join(".cache").join(CACHE_DIR))
}

/// Short, stable key for a canonical path. Cache directory names only need to
/// be collision-free in practice and safe on every filesystem.
fn cache_key(path: &Path) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in path.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn bytes_key(bytes: &[u8]) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn file_stamp(path: &Path) -> Option<(u128, u64)> {
    let metadata = fs::metadata(path).ok()?;
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    Some((mtime_ns, metadata.len()))
}

/// A readable human name for an image that has no embedded desktop metadata.
fn file_display_name(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("AppImage");
    if name.len() > ".appimage".len()
        && name[name.len() - ".appimage".len()..].eq_ignore_ascii_case(".appimage")
    {
        name[..name.len() - ".appimage".len()].to_string()
    } else {
        name.to_string()
    }
}

fn appdir_from_mount_point(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(".mount_"))
}

fn mount_root_for_path(path: &Path) -> Option<PathBuf> {
    let mut current = Some(path);
    while let Some(part) = current {
        if part
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".mount_"))
        {
            return Some(part.to_path_buf());
        }
        current = part.parent();
    }
    None
}

fn has_appimage_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("AppImage"))
}

/// AppImage type 1/2 files are ELF executables with the `AI\x01` / `AI\x02`
/// magic at offset 8. Reading the header avoids treating an unrelated file
/// with an `.AppImage` name (or an extensionless executable) as an image.
fn has_appimage_magic(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 12];
    if std::io::Read::read_exact(&mut file, &mut header).is_err() {
        return false;
    }
    &header[..4] == b"\x7fELF" && (&header[8..11] == b"AI\x01" || &header[8..11] == b"AI\x02")
}

/// A self-contained AppDir extracted on disk has these at its root; the
/// executable inside can be a script or a wrapper without AppImage magic.
fn parent_has_appdir_markers(parent: &Path) -> bool {
    parent.join(".DirIcon").is_file() || parent.join("AppRun").is_file()
}

/// Whether a path looks like an AppImage or an extracted AppDir executable.
fn is_bundle_path(path: &Path) -> bool {
    path.is_file()
        && (has_appimage_magic(path) || path.parent().is_some_and(parent_has_appdir_markers))
}

fn decode_mountinfo_field(raw: &str) -> PathBuf {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && let (Some(a), Some(b), Some(c)) = (
                octal_digit(bytes[index + 1]),
                octal_digit(bytes[index + 2]),
                octal_digit(bytes[index + 3]),
            )
        {
            out.push((a << 6) | (b << 3) | c);
            index += 4;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    PathBuf::from(OsString::from_vec(out))
}

fn octal_digit(byte: u8) -> Option<u8> {
    (b'0'..=b'7').contains(&byte).then_some(byte - b'0')
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountInfo {
    mount_point: PathBuf,
    source: PathBuf,
}

fn parse_mountinfo(text: &str) -> Vec<MountInfo> {
    let mut mounts = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(mount_point) = fields.get(4) else {
            continue;
        };
        let Some(separator) = fields.iter().position(|field| *field == "-") else {
            continue;
        };
        let Some(source) = fields.get(separator + 2) else {
            continue;
        };
        mounts.push(MountInfo {
            mount_point: decode_mountinfo_field(mount_point),
            source: decode_mountinfo_field(source),
        });
    }
    mounts
}

fn read_environ(proc_dir: &Path, key: &str) -> Option<PathBuf> {
    let bytes = fs::read(proc_dir.join("environ")).ok()?;
    let prefix = format!("{key}=");
    for field in bytes.split(|byte| *byte == 0) {
        let Ok(text) = std::str::from_utf8(field) else {
            continue;
        };
        if let Some(value) = text.strip_prefix(&prefix)
            && !value.is_empty()
        {
            return Some(PathBuf::from(value));
        }
    }
    None
}

/// Find the AppImage backing file and its mounted root from the process's
/// environment, command line, or mount table.
fn process_image(pid: u32) -> Option<(PathBuf, Option<PathBuf>)> {
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    let mut appimage = read_environ(&proc_dir, "APPIMAGE");
    let mut appdir = read_environ(&proc_dir, "APPDIR").filter(|path| path.is_dir());

    if appdir.is_none()
        && let Ok(cmdline) = fs::read(proc_dir.join("cmdline"))
        && let Some(first) = cmdline.split(|byte| *byte == 0).next()
        && let Ok(text) = std::str::from_utf8(first)
    {
        let path = Path::new(text);
        if let Some(root) = mount_root_for_path(path) {
            appdir = Some(root);
        } else if has_appimage_extension(path) && path.is_file() && has_appimage_magic(path) {
            appimage.get_or_insert_with(|| path.to_path_buf());
        }
    }

    if let Ok(exe) = fs::read_link(proc_dir.join("exe")) {
        if appdir.is_none()
            && let Some(root) = mount_root_for_path(&exe)
        {
            appdir = Some(root);
        } else if appimage.is_none()
            && has_appimage_extension(&exe)
            && exe.is_file()
            && has_appimage_magic(&exe)
        {
            appimage = Some(exe);
        } else if appimage.is_none()
            && appdir.is_none()
            && let Some(parent) = exe.parent()
            && (has_appimage_magic(&exe) || parent_has_appdir_markers(parent))
        {
            appdir = Some(parent.to_path_buf());
            appimage = Some(exe);
        }
    }

    // A running AppImage already has its own mount. Use mountinfo only to
    // connect a known APPDIR mount to its backing image, or a known image path
    // to its mount — never to pick an arbitrary `mount_*` mount visible in the
    // process's namespace (container sessions see every mounted AppImage).
    if appdir.is_some() || appimage.is_some() {
        let target_appdir = appdir.clone();
        let target_image = appimage.as_ref().map(|path| canonical(path));
        if let Ok(mountinfo) = fs::read_to_string(proc_dir.join("mountinfo")) {
            for mount in parse_mountinfo(&mountinfo) {
                let matches_dir = target_appdir.as_deref() == Some(mount.mount_point.as_path());
                let matches_image = target_image.as_deref().is_some_and(|image| {
                    mount.source == *image
                        || (mount.source.file_name() == image.file_name()
                            && mount.source.is_file()
                            && canonical(&mount.source) == *image)
                });
                if !matches_dir && !matches_image {
                    continue;
                }
                if matches_dir && appimage.is_none() && mount.source.is_file() {
                    appimage = Some(mount.source);
                }
                if matches_image
                    && appdir
                        .as_deref()
                        .is_none_or(|dir| !appdir_from_mount_point(dir))
                {
                    appdir = Some(mount.mount_point);
                }
                if appdir.is_some() && appimage.is_some() {
                    break;
                }
            }
        }
    }

    let appimage = appimage?;
    let appimage = canonical(&appimage);
    let extracted_appdir = appdir
        .as_deref()
        .is_some_and(|dir| dir != appimage.as_path() && parent_has_appdir_markers(dir));
    if !appimage.is_file() || !(has_appimage_magic(&appimage) || extracted_appdir) {
        return None;
    }
    Some((appimage, appdir))
}

fn resolve_icon_name(root: &Path, icon: &str) -> Option<PathBuf> {
    let icon = icon.trim();
    if icon.is_empty() {
        return None;
    }
    let direct = Path::new(icon);
    if direct.is_absolute() {
        if direct.is_file() {
            return Some(direct.to_path_buf());
        }
    } else {
        for candidate in [
            root.join(icon),
            root.join(format!("{icon}.png")),
            root.join(format!("{icon}.svg")),
            root.join("icons").join(icon),
            root.join("icons").join(format!("{icon}.png")),
            root.join("icons").join(format!("{icon}.svg")),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn embedded_desktop(root: &Path) -> Option<(Option<String>, Option<String>)> {
    let mut files: Vec<PathBuf> = fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("desktop"))
        })
        .collect();
    files.sort();
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let (name, icon) = crate::desktop::desktop_name_and_icon(&text);
        if name.is_some() || icon.is_some() {
            return Some((name, icon));
        }
    }
    None
}

fn image_metadata(image: &Path, appdir: Option<&Path>) -> (String, Option<PathBuf>) {
    let mut name = None;
    let mut icon = None;

    if let Some(root) = appdir {
        if let Some((embedded_name, embedded_icon)) = embedded_desktop(root) {
            name = embedded_name;
            if let Some(icon_name) = embedded_icon {
                icon = resolve_icon_name(root, &icon_name);
            }
        }
        let dir_icon = root.join(".DirIcon");
        if dir_icon.is_file() {
            icon = Some(dir_icon);
        }
    }

    // Portable/extracted bundles sometimes keep the icon next to the
    // executable, in `icons/` or beside it.
    if icon.is_none() {
        let base = image
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("icon");
        if let Some(parent) = image.parent() {
            for candidate in [
                parent.join(".DirIcon"),
                parent.join("icons").join(base),
                parent.join("icons").join(format!("{base}.png")),
                parent.join("icons").join(format!("{base}.svg")),
                parent.join(format!("{base}.png")),
                parent.join(format!("{base}.svg")),
            ] {
                if candidate.is_file() {
                    icon = Some(candidate);
                    break;
                }
            }
        }
    }

    (name.unwrap_or_else(|| file_display_name(image)), icon)
}

fn read_meta(dir: &Path) -> Option<CachedMeta> {
    let text = fs::read_to_string(dir.join(META_FILE)).ok()?;
    toml::from_str(&text).ok()
}

fn entry_from_meta(dir: &Path, meta: CachedMeta) -> Option<DesktopEntry> {
    let path = PathBuf::from(&meta.path);
    if !path.is_file() {
        return None;
    }
    let icon_path = dir.join(&meta.icon);
    let icon = if icon_path.is_file() {
        icon_path.to_string_lossy().into_owned()
    } else {
        String::new()
    };
    Some(DesktopEntry {
        id: meta.path.clone(),
        name: meta.name,
        exec: crate::desktop::shell_quote(&meta.path),
        executable: meta.path,
        icon,
        wm_class: None,
        actions: Vec::new(),
        appimage: Some(path),
    })
}

/// Cache entries for AppImages this session (or a previous one) has seen.
pub fn entries() -> Vec<DesktopEntry> {
    cache_root().map_or_else(Vec::new, |root| entries_in(&root))
}

fn entries_in(root: &Path) -> Vec<DesktopEntry> {
    let Ok(dirs) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut entries: Vec<DesktopEntry> = dirs
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            let meta = read_meta(&dir)?;
            entry_from_meta(&dir, meta)
        })
        .collect();
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries
}

/// Resolve an AppImage or extensionless bundle path that has not necessarily
/// run yet. Arbitrary files are rejected unless they are a cached bundle or
/// carry the standard bundle markers next to them.
pub fn entry_for_path(path: &Path) -> Option<DesktopEntry> {
    entry_for_path_in(path, cache_root().as_deref())
}

fn entry_for_path_in(path: &Path, cache_root: Option<&Path>) -> Option<DesktopEntry> {
    if !path.is_file() {
        return None;
    }
    let path = canonical(path);
    let path_string = path.to_string_lossy().into_owned();
    let (mtime_ns, size) = file_stamp(&path)?;

    let mut known_bundle = false;
    if let Some(root) = cache_root {
        let dir = root.join(cache_key(&path));
        if let Some(meta) = read_meta(&dir)
            && meta.path == path_string
        {
            if meta.mtime_ns == mtime_ns
                && meta.size == size
                && let Some(entry) = entry_from_meta(&dir, meta)
            {
                return Some(entry);
            }
            // The path was previously detected as an AppImage even if its file
            // name has no extension and its parent carries no bundle markers;
            // keep resolving it as a bundle across updates.
            known_bundle = true;
        }
    }

    if !known_bundle && !is_bundle_path(&path) {
        return None;
    }

    let (name, icon) = image_metadata(&path, None);
    let icon_string = icon
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(DesktopEntry {
        id: path_string.clone(),
        name,
        exec: crate::desktop::shell_quote(&path_string),
        executable: path_string,
        icon: icon_string,
        wm_class: None,
        actions: Vec::new(),
        appimage: Some(path),
    })
}

fn write_cache(
    root: &Path,
    path: &Path,
    name: &str,
    icon_source: Option<&Path>,
) -> Option<DesktopEntry> {
    let dir = root.join(cache_key(path));
    let (mtime_ns, size) = file_stamp(path)?;
    let path_string = path.to_string_lossy().into_owned();

    if let Some(meta) = read_meta(&dir)
        && meta.path == path_string
        && meta.mtime_ns == mtime_ns
        && meta.size == size
        && dir.join(&meta.icon).is_file()
    {
        return entry_from_meta(&dir, meta);
    }

    fs::create_dir_all(&dir).ok()?;
    let icon_bytes = icon_source.and_then(|source| {
        let metadata = fs::metadata(source).ok()?;
        (metadata.len() > 0 && metadata.len() <= MAX_ICON_BYTES)
            .then(|| fs::read(source).ok())
            .flatten()
    });
    let icon_file = match icon_bytes {
        Some(bytes) if !bytes.is_empty() => {
            let name = format!("icon-{}", bytes_key(&bytes));
            let icon_path = dir.join(&name);
            let temp = dir.join(format!("{name}.tmp"));
            fs::write(&temp, &bytes).ok()?;
            fs::rename(&temp, &icon_path).ok()?;
            // Drop older icon revisions for the same AppImage path.
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path != icon_path
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with("icon-"))
                    {
                        let _ = fs::remove_file(path);
                    }
                }
            }
            name
        }
        _ => read_meta(&dir)
            .map(|meta| meta.icon)
            .filter(|name| dir.join(name).is_file())
            .unwrap_or_default(),
    };

    let meta = CachedMeta {
        path: path_string,
        name: name.to_string(),
        icon: icon_file,
        mtime_ns,
        size,
    };
    let text = toml::to_string(&meta).ok()?;
    let temp = dir.join(format!("{META_FILE}.tmp"));
    fs::write(&temp, text).ok()?;
    fs::rename(&temp, dir.join(META_FILE)).ok()?;
    entry_from_meta(&dir, meta)
}

/// Detect a running AppImage from its process id, read its mounted root and
/// cache the metadata and icon by canonical image path.
pub fn detect(pid: u32) -> Option<DesktopEntry> {
    let (image, appdir) = process_image(pid)?;
    let (name, icon) = image_metadata(&image, appdir.as_deref());
    let root = cache_root()?;
    write_cache(&root, &image, &name, icon.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_is_stable_and_path_specific() {
        let a = cache_key(Path::new("/home/user/Downloads/Foo.AppImage"));
        let b = cache_key(Path::new("/home/user/Downloads/Foo.AppImage"));
        let c = cache_key(Path::new("/home/user/Apps/Foo.AppImage"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn display_name_strips_appimage_extension_case_insensitively() {
        assert_eq!(file_display_name(Path::new("/x/Foo.AppImage")), "Foo");
        assert_eq!(file_display_name(Path::new("/x/Bar.appimage")), "Bar");
        assert_eq!(file_display_name(Path::new("/x/baz")), "baz");
    }

    #[test]
    fn mount_root_is_derived_from_mounted_binary() {
        let path = Path::new("/tmp/.mount_foo123/usr/bin/foo");
        assert_eq!(
            mount_root_for_path(path).as_deref(),
            Some(Path::new("/tmp/.mount_foo123"))
        );
        assert_eq!(mount_root_for_path(Path::new("/usr/bin/foo")), None);
    }

    #[test]
    fn appimage_magic_accepts_type_1_and_2_only() {
        let base = temp_base("magic");
        let type1 = base.join("type1");
        fs::write(&type1, b"\x7fELF\x01\x01\x01\0AI\x01\0\0\0\0").unwrap();
        let type2 = base.join("type2");
        fs::write(&type2, b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0").unwrap();
        let elf = base.join("elf");
        fs::write(&elf, b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0").unwrap();
        let short = base.join("short");
        fs::write(&short, b"\x7fELF").unwrap();
        assert!(has_appimage_magic(&type1));
        assert!(has_appimage_magic(&type2));
        assert!(!has_appimage_magic(&elf));
        assert!(!has_appimage_magic(&short));
        assert!(!has_appimage_magic(&base.join("missing")));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mountinfo_fields_decode_octal_escapes() {
        assert_eq!(
            decode_mountinfo_field(r"/tmp/sp\040ace\134dir"),
            PathBuf::from("/tmp/sp ace\\dir")
        );
        let line =
            r"1 0 0:1 / /tmp/my\040mount rw - fuse.appimage /home/user/My\040Apps/Foo.AppImage ro";
        let mounts = parse_mountinfo(line);
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].mount_point, PathBuf::from("/tmp/my mount"));
        assert_eq!(
            mounts[0].source,
            PathBuf::from("/home/user/My Apps/Foo.AppImage")
        );
    }

    #[test]
    fn relative_xdg_cache_home_is_ignored() {
        let root = cache_root_from(
            Some(OsStr::new("relative/cache")),
            Some(OsStr::new("/home/user")),
        );
        assert_eq!(
            root.as_deref(),
            Some(Path::new("/home/user/.cache/maverick/appimages"))
        );
        let root = cache_root_from(
            Some(OsStr::new("/var/cache/user")),
            Some(OsStr::new("/home/user")),
        );
        assert_eq!(
            root.as_deref(),
            Some(Path::new("/var/cache/user/maverick/appimages"))
        );
    }

    fn temp_base(tag: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("maverick-appimage-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn extensionless_bundle_can_resolve_before_first_run_and_stale_cache_refreshes() {
        let base = temp_base("entry");
        let bundle_dir = base.join("bundle");
        fs::create_dir_all(bundle_dir.join("icons")).unwrap();
        let image = bundle_dir.join("blue-dove");
        fs::write(&image, b"\x7fELF\x02\x01\x01\x00AI\x02\0\0\0\0").unwrap();
        fs::write(bundle_dir.join("icons").join("blue-dove"), b"icon").unwrap();
        let plain = base.join("plain");
        fs::create_dir_all(&plain).unwrap();
        let other = plain.join("notes");
        fs::write(&other, b"not a bundle").unwrap();
        let fake = plain.join("Fake.AppImage");
        fs::write(&fake, b"not an elf").unwrap();
        let root = base.join("cache");

        let entry = entry_for_path_in(&image, Some(&root)).expect("extensionless AppImage");
        assert_eq!(entry.name, "blue-dove");
        assert_eq!(entry.appimage.as_deref(), Some(image.as_path()));
        assert!(entry.icon.ends_with("icons/blue-dove"));
        assert!(
            entry_for_path_in(&other, Some(&root)).is_none(),
            "an ordinary extensionless file is not a bundle"
        );
        assert!(
            entry_for_path_in(&fake, Some(&root)).is_none(),
            "a non-ELF file named .AppImage is rejected"
        );

        write_cache(&root, &image, "Cached Name", None).unwrap();
        let cached = entry_for_path_in(&image, Some(&root)).unwrap();
        assert_eq!(cached.name, "Cached Name");
        fs::write(&image, b"\x7fELF\x02\x01\x01\x00AI\x02updated").unwrap();
        let refreshed = entry_for_path_in(&image, Some(&root)).unwrap();
        assert_eq!(
            refreshed.name, "blue-dove",
            "updated stamp must not reuse the old cached name"
        );

        // An AppImage detected from APPIMAGE may live under an extensionless
        // name with no parent markers. Once cached, an update must still
        // resolve as a bundle rather than disappearing.
        let env_bundle = base.join("env-bundle");
        fs::write(&env_bundle, b"first").unwrap();
        write_cache(&root, &env_bundle, "Env Bundle", None).unwrap();
        fs::write(&env_bundle, b"second, longer").unwrap();
        let resolved = entry_for_path_in(&env_bundle, Some(&root))
            .expect("a cached bundle without markers stays resolvable");
        assert_eq!(resolved.name, "env-bundle");
        assert_eq!(resolved.appimage.as_deref(), Some(env_bundle.as_path()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cache_keeps_path_identity_and_copies_the_icon() {
        let base = std::env::temp_dir().join(format!(
            "maverick-appimage-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let source = base.join("Foo.AppImage");
        let other = base.join("Other").join("Foo.AppImage");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&source, b"one").unwrap();
        fs::write(&other, b"two").unwrap();
        let icon = base.join("icon.svg");
        fs::write(
            &icon,
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"/>",
        )
        .unwrap();
        let root = base.join("cache");

        let first = write_cache(&root, &source, "Foo", Some(&icon)).unwrap();
        let second = write_cache(&root, &other, "Foo", Some(&icon)).unwrap();
        assert_eq!(first.name, "Foo");
        assert_eq!(first.appimage.as_deref(), Some(source.as_path()));
        assert_eq!(second.appimage.as_deref(), Some(other.as_path()));
        assert_ne!(first.id, second.id);
        assert!(Path::new(&first.icon).is_file());
        assert!(Path::new(&second.icon).is_file());
        let mut icons = crate::icons::IconCache::new();
        assert!(
            icons.themed(None, &first.icon, 32).is_some(),
            "the copied .DirIcon must load without an extension"
        );
        // Same path returns the cached entry without needing another icon copy.
        let again = write_cache(&root, &source, "Foo", Some(&icon)).unwrap();
        assert_eq!(first.icon, again.icon);
        // Both paths are exposed to the launcher/dock, with their own identities.
        let cached = entries_in(&root);
        assert_eq!(cached.len(), 2);
        assert!(
            cached
                .iter()
                .any(|entry| entry.appimage.as_deref() == Some(source.as_path()))
        );
        assert!(
            cached
                .iter()
                .any(|entry| entry.appimage.as_deref() == Some(other.as_path()))
        );
        let _ = fs::remove_dir_all(&base);
    }
}
