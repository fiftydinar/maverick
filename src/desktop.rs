//! `.desktop` files.
//!
//! The launcher and the dock share this parser so that an application has one
//! name, command, icon and desktop id everywhere. Only the `[Desktop Entry]`
//! group describes the application; `[Desktop Action ...]` groups are
//! shortcuts belonging to that application and must never become launcher
//! entries themselves.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct DesktopEntry {
    /// File name without `.desktop`, which is what `StartupWMClass` and window
    /// instances usually match.
    pub id: String,
    pub name: String,
    /// A shell-quoted command, for the existing spawn path.
    pub exec: String,
    /// First Exec argument, used for matching a pinned app by executable.
    pub executable: String,
    pub icon: String,
    /// `StartupWMClass`, when the application publishes one.
    pub wm_class: Option<String>,
}

enum ParsedDesktop {
    Entry(DesktopEntry),
    /// A user desktop file with `Hidden=true` masks an entry with the same id
    /// in a lower-priority data directory.
    Hidden(String),
    Skip,
}

/// Every visible application advertised by the user, system or Flatpak.
pub fn all() -> Vec<DesktopEntry> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();

    for root in roots() {
        let Ok(dir) = std::fs::read_dir(&root) else {
            continue;
        };

        for file in dir.flatten() {
            let path = file.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("desktop") {
                continue;
            }

            match parse_file(&path) {
                ParsedDesktop::Entry(entry) => {
                    if seen.insert(entry.id.clone()) {
                        entries.push(entry);
                    }
                }
                ParsedDesktop::Hidden(id) => {
                    seen.insert(id);
                }
                ParsedDesktop::Skip => {}
            }
        }
    }

    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries
}

/// Resolve one application by desktop id, by name, or by executable.
///
/// An exact id wins, then a case-insensitive name, then an executable name,
/// then a partial name.
pub fn resolve(query: &str) -> Option<DesktopEntry> {
    let needle = query.to_lowercase();
    let entries = all();

    if let Some(found) = entries
        .iter()
        .find(|entry| entry.id.to_lowercase() == needle)
    {
        return Some(found.clone());
    }
    if let Some(found) = entries
        .iter()
        .find(|entry| entry.name.to_lowercase() == needle)
    {
        return Some(found.clone());
    }
    if let Some(found) = entries.iter().find(|entry| {
        Path::new(&entry.executable)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&entry.executable)
            .to_lowercase()
            == needle
    }) {
        return Some(found.clone());
    }

    entries
        .iter()
        .find(|entry| entry.name.to_lowercase().contains(&needle))
        .cloned()
}

fn roots() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".local/share")));
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .map(|dirs| std::env::split_paths(&dirs).collect::<Vec<_>>())
        .unwrap_or_else(|| {
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        });

    roots_for(home.as_deref(), data_home.as_deref(), &data_dirs)
}

fn roots_for(home: Option<&Path>, data_home: Option<&Path>, data_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(data_home) = data_home {
        roots.push(data_home.join("applications"));
        roots.push(data_home.join("flatpak/exports/share/applications"));
    }
    if let Some(home) = home {
        // Flatpak's per-user exports are normally below XDG_DATA_HOME, but
        // include the standard path explicitly when XDG_DATA_HOME is custom.
        roots.push(home.join(".local/share/applications"));
        roots.push(home.join(".local/share/flatpak/exports/share/applications"));
    }
    for dir in data_dirs {
        roots.push(dir.join("applications"));
    }
    roots.extend([
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from("/var/lib/snapd/desktop/applications"),
    ]);

    let mut unique = HashSet::new();
    roots.retain(|root| unique.insert(root.clone()));
    roots
}

fn parse_file(path: &Path) -> ParsedDesktop {
    let Ok(text) = std::fs::read_to_string(path) else {
        return ParsedDesktop::Skip;
    };
    parse_text(path, &text)
}

fn parse_text(path: &Path, text: &str) -> ParsedDesktop {
    let id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_string();

    let mut group = String::new();
    let mut fields = HashMap::<String, String>::new();
    let mut localized_names = HashMap::<String, String>::new();
    let mut found_entry_group = false;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            group = line[1..line.len() - 1].to_string();
            found_entry_group |= group == "Desktop Entry";
            continue;
        }
        if group != "Desktop Entry" {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = unescape_value(value.trim());
        if let Some(locale) = key
            .strip_prefix("Name[")
            .and_then(|key| key.strip_suffix(']'))
        {
            localized_names.insert(locale.to_string(), value);
        } else {
            fields.insert(key.to_string(), value);
        }
    }

    if !found_entry_group {
        return ParsedDesktop::Skip;
    }
    if bool_field(&fields, "Hidden") || bool_field(&fields, "NoDisplay") {
        return ParsedDesktop::Hidden(id);
    }
    if !show_in_current_desktop(&fields) {
        return ParsedDesktop::Skip;
    }
    if fields
        .get("Type")
        .is_some_and(|kind| !kind.eq_ignore_ascii_case("Application"))
    {
        return ParsedDesktop::Skip;
    }

    let Some(name) = local_name(&fields, &localized_names) else {
        return ParsedDesktop::Skip;
    };
    let icon = fields.get("Icon").cloned().unwrap_or_default();
    let Some(exec_raw) = fields.get("Exec") else {
        return ParsedDesktop::Skip;
    };
    if fields
        .get("TryExec")
        .is_some_and(|try_exec| !command_exists(try_exec))
    {
        return ParsedDesktop::Skip;
    }

    let Some(mut args) = parse_exec(exec_raw, &name, &icon, path) else {
        return ParsedDesktop::Skip;
    };
    let Some(executable) = args.first().cloned() else {
        return ParsedDesktop::Skip;
    };
    pin_flatpak_to_x11(&mut args);
    let exec = args
        .iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let wm_class = fields
        .get("StartupWMClass")
        .filter(|value| !value.is_empty())
        .cloned();

    ParsedDesktop::Entry(DesktopEntry {
        id,
        name,
        exec,
        executable,
        icon,
        wm_class,
    })
}

fn bool_field(fields: &HashMap<String, String>, key: &str) -> bool {
    fields
        .get(key)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

fn show_in_current_desktop(fields: &HashMap<String, String>) -> bool {
    let current = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|name| !name.is_empty())
        .map(str::to_lowercase)
        .collect::<HashSet<_>>();

    if current.is_empty() {
        return true;
    }

    let parse_list = |key: &str| {
        fields
            .get(key)
            .into_iter()
            .flat_map(|value| value.split(';'))
            .filter(|name| !name.is_empty())
            .map(str::to_lowercase)
            .collect::<HashSet<_>>()
    };

    let only = parse_list("OnlyShowIn");
    if !only.is_empty() && only.is_disjoint(&current) {
        return false;
    }
    parse_list("NotShowIn").is_disjoint(&current)
}

fn local_name(
    fields: &HashMap<String, String>,
    localized: &HashMap<String, String>,
) -> Option<String> {
    local_name_for(fields, localized, &locale_candidates())
}

fn local_name_for(
    fields: &HashMap<String, String>,
    localized: &HashMap<String, String>,
    locales: &[String],
) -> Option<String> {
    for locale in locales {
        if let Some(name) = localized.get(locale) {
            return Some(name.clone());
        }
    }
    fields
        .get("Name")
        .cloned()
        .or_else(|| localized.values().next().cloned())
}

fn locale_candidates() -> Vec<String> {
    let locale = std::env::var("LC_ALL")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var("LC_MESSAGES")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .or_else(|| std::env::var("LANG").ok())
        .unwrap_or_default();
    locale_candidates_for(&locale)
}

fn locale_candidates_for(locale: &str) -> Vec<String> {
    if locale.is_empty() || locale == "C" || locale == "POSIX" {
        return Vec::new();
    }

    let (without_modifier, modifier) = locale
        .split_once('@')
        .map_or((locale, None), |(base, modifier)| (base, Some(modifier)));
    let without_encoding = without_modifier
        .split('.')
        .next()
        .unwrap_or(without_modifier);
    let mut candidates = Vec::new();

    if let Some(modifier) = modifier {
        candidates.push(format!("{without_encoding}@{modifier}"));
        // Serbian Latin locales conventionally spell the language tag `sr_Latn`
        // in desktop files, while the system locale is often `sr_RS@latin`.
        if modifier.eq_ignore_ascii_case("latin") && without_encoding.starts_with("sr") {
            candidates.push("sr_Latn".to_string());
        }
        if let Some(language) = without_encoding.split('_').next()
            && language != without_encoding
        {
            candidates.push(format!("{language}@{modifier}"));
        }
    }
    candidates.push(without_encoding.to_string());
    if let Some(language) = without_encoding.split('_').next() {
        if language != without_encoding {
            candidates.push(language.to_string());
        }
    }
    candidates
}

fn command_exists(command: &str) -> bool {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file();
    }

    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .any(|directory| directory.join(command).is_file())
}

/// Tokenize a desktop Exec line. This is the quoting subset of the desktop
/// entry grammar: double quotes group whitespace, and backslash quotes the
/// next character. It is not a shell parser; shell operators remain arguments.
fn tokenize_exec(exec: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut started = false;

    for ch in exec.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            started = true;
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                started = true;
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            ch if ch.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(ch);
                started = true;
            }
        }
    }

    if quoted {
        return None;
    }
    if escaped {
        current.push('\\');
    }
    if started {
        args.push(current);
    }
    Some(args)
}

/// Remove or expand the desktop-entry field codes that can occur without file
/// arguments. `%f/%u` families disappear, while `%c`, `%k`, `%i`, and `%%` are
/// expanded according to the desktop-entry specification.
fn parse_exec(exec: &str, name: &str, icon: &str, path: &Path) -> Option<Vec<String>> {
    let tokens = tokenize_exec(exec)?;
    let mut args = Vec::new();

    for token in tokens {
        if token == "%i" {
            if !icon.is_empty() {
                args.push("--icon".to_string());
                args.push(icon.to_string());
            }
            continue;
        }

        let mut expanded = String::new();
        let mut chars = token.chars();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                expanded.push(ch);
                continue;
            }

            let Some(code) = chars.next() else {
                expanded.push('%');
                break;
            };
            match code {
                '%' => expanded.push('%'),
                'c' => expanded.push_str(name),
                'k' => expanded.push_str(&path.to_string_lossy()),
                'i' => expanded.push_str(icon),
                // No files/URLs are supplied by the launcher.
                'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm' => {}
                _ => {}
            }
        }

        if !expanded.is_empty() {
            args.push(expanded);
        }
    }

    (!args.is_empty()).then_some(args)
}

/// A Flatpak sandbox can re-introduce the host's Wayland socket even though
/// the launcher child was pinned to X11. Put explicit backend overrides in
/// `flatpak run` itself so the sandbox uses the display the WM owns.
fn pin_flatpak_to_x11(args: &mut Vec<String>) {
    let Some(program) = args.first() else {
        return;
    };
    let is_flatpak = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("flatpak");
    let is_distrobox_shim = is_flatpak && flatpak_is_distrobox_shim(program);
    if !is_flatpak || args.get(1).map(String::as_str) != Some("run") {
        return;
    }

    let Some(app_index) = (2..args.len()).find(|&index| {
        let arg = &args[index];
        !arg.starts_with('-') && !arg.starts_with('@') && arg.contains('.') && !arg.contains('/')
    }) else {
        return;
    };

    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
    let overrides = [
        "--socket=x11".to_string(),
        format!("--env=DISPLAY={display}"),
        "--unset-env=WAYLAND_DISPLAY".to_string(),
        "--unset-env=WAYLAND_SOCKET".to_string(),
        "--env=GDK_BACKEND=x11".to_string(),
        "--env=QT_QPA_PLATFORM=xcb".to_string(),
        "--env=XDG_SESSION_TYPE=x11".to_string(),
        "--env=MOZ_ENABLE_WAYLAND=0".to_string(),
    ];
    args.splice(app_index..app_index, overrides);

    // Inside Distrobox, /usr/bin/flatpak is commonly a symlink to
    // `distrobox-host-exec`. The wrapper restores the host DISPLAY and
    // Wayland environment, so explicitly re-apply the WM's X display to the
    // host Flatpak CLI as well as to the sandbox. Nested sessions may have a
    // private D-Bus address that host-exec cannot reach; point the wrapper at
    // the original host session bus before it crosses the container boundary.
    if std::env::var_os("CONTAINER_ID").is_some() && is_distrobox_shim {
        let Some(host_bus) = host_session_bus_address() else {
            return;
        };
        let mut wrapped = vec![
            "env".to_string(),
            format!("DBUS_SESSION_BUS_ADDRESS={host_bus}"),
            "/usr/bin/distrobox-host-exec".to_string(),
            "env".to_string(),
            "-u".to_string(),
            "WAYLAND_DISPLAY".to_string(),
            "-u".to_string(),
            "WAYLAND_SOCKET".to_string(),
            format!("DISPLAY={display}"),
            "GDK_BACKEND=x11".to_string(),
            "QT_QPA_PLATFORM=xcb".to_string(),
            "XDG_SESSION_TYPE=x11".to_string(),
            "MOZ_ENABLE_WAYLAND=0".to_string(),
            "ELECTRON_OZONE_PLATFORM_HINT=x11".to_string(),
        ];

        for name in ["QT_SCALE_FACTOR", "QT_FONT_DPI", "XCURSOR_SIZE"] {
            if let Ok(value) = std::env::var(name) {
                wrapped.push(format!("{name}={value}"));
            }
        }

        wrapped.push("/usr/bin/flatpak".to_string());
        wrapped.extend(args.drain(1..));
        *args = wrapped;
    }
}

fn host_session_bus_address() -> Option<String> {
    if let Ok(address) = std::env::var("MAVERICK_HOST_DBUS_SESSION_BUS_ADDRESS")
        && !address.is_empty()
    {
        return Some(address);
    }

    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let bus = PathBuf::from(runtime_dir).join("bus");
    bus.exists()
        .then(|| format!("unix:path={}", bus.to_string_lossy()))
}

fn flatpak_is_distrobox_shim(program: &str) -> bool {
    if Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        != Some("flatpak")
    {
        return false;
    }

    std::fs::read_link("/usr/bin/flatpak")
        .ok()
        .and_then(|target| target.file_name().map(|name| name.to_os_string()))
        .is_some_and(|target| target == "distrobox-host-exec")
}

/// Quote one parsed Exec argument for `sh -c`. Desktop Exec is not shell code;
/// quoting here preserves its argument boundaries and prevents shell operators
/// or metacharacters in a desktop file from being executed.
fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./:=+-@%".contains(&byte))
    {
        return arg.to_string();
    }

    format!("'{}'", arg.replace('\'', "'\\''"))
}

fn unescape_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }

        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_action_groups_are_not_launcher_entries() {
        let path = Path::new("/tmp/example.desktop");
        let parsed = parse_text(
            path,
            "[Desktop Entry]\nType=Application\nName=Main App\nExec=/usr/bin/example %U\nActions=About;\n\n[Desktop Action About]\nName=About\nExec=/usr/bin/example --about\n",
        );

        let ParsedDesktop::Entry(entry) = parsed else {
            panic!("main group should be an application");
        };
        assert_eq!(entry.name, "Main App");
        assert_eq!(entry.executable, "/usr/bin/example");
        assert_eq!(entry.exec, "/usr/bin/example");
    }

    #[test]
    fn quoted_exec_arguments_keep_their_boundaries_and_field_codes_expand() {
        let path = Path::new("/tmp/example.desktop");
        let parsed = parse_text(
            path,
            "[Desktop Entry]\nType=Application\nName=My App\nIcon=my-icon\nExec=/usr/bin/example --title=\"%c\" %i %U\n",
        );

        let ParsedDesktop::Entry(entry) = parsed else {
            panic!("entry should parse");
        };
        assert_eq!(entry.executable, "/usr/bin/example");
        assert!(entry.exec.contains("'--title=My App'"));
        assert!(entry.exec.ends_with("--icon my-icon"));
    }

    #[test]
    fn flatpak_exec_is_pinned_to_the_managed_x11_display() {
        let parsed = parse_text(
            Path::new("/tmp/org.example.App.desktop"),
            "[Desktop Entry]\nType=Application\nName=Example\nExec=/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=example --file-forwarding org.example.App @@u %U @@\n",
        );

        let ParsedDesktop::Entry(entry) = parsed else {
            panic!("Flatpak app should parse");
        };
        assert!(entry.exec.contains("--socket=x11"));
        assert!(entry.exec.contains("--env=DISPLAY="));
        assert!(entry.exec.contains("--unset-env=WAYLAND_DISPLAY"));
        assert!(entry.exec.contains("--env=GDK_BACKEND=x11"));
        assert!(entry.exec.contains("--env=QT_QPA_PLATFORM=xcb"));
        assert!(entry.exec.contains("org.example.App"));
    }

    #[test]
    fn hidden_entries_mask_lower_priority_copies() {
        let parsed = parse_text(
            Path::new("/tmp/example.desktop"),
            "[Desktop Entry]\nHidden=true\nName=Hidden\nExec=example\n",
        );
        assert!(matches!(parsed, ParsedDesktop::Hidden(id) if id == "example"));
    }

    #[test]
    fn flatpak_export_directories_are_searched() {
        let home = Path::new("/home/test");
        let data_home = Path::new("/home/test/custom-data");
        let roots = roots_for(Some(home), Some(data_home), &[PathBuf::from("/usr/share")]);

        assert!(roots.contains(&data_home.join("flatpak/exports/share/applications")));
        assert!(roots.contains(&home.join(".local/share/flatpak/exports/share/applications")));
        assert!(roots.contains(&PathBuf::from(
            "/var/lib/flatpak/exports/share/applications"
        )));
    }

    #[test]
    fn localized_name_uses_the_current_locale_before_the_base_name() {
        let mut fields = HashMap::new();
        fields.insert("Name".into(), "Base".into());
        let mut localized = HashMap::new();
        localized.insert("sr_RS@latin".into(), "Lokalizovano".into());
        assert_eq!(
            local_name_for(&fields, &localized, &["sr_RS@latin".into()]),
            Some("Lokalizovano".into())
        );
    }

    #[test]
    fn serbian_latin_locale_matches_standard_desktop_locale_tags() {
        assert_eq!(
            locale_candidates_for("sr_RS.UTF-8@latin"),
            vec!["sr_RS@latin", "sr_Latn", "sr@latin", "sr_RS", "sr"]
        );
    }

    #[test]
    fn serbian_latin_locale_prefers_language_modifier_name() {
        let mut fields = HashMap::new();
        fields.insert("Name".into(), "Calculator".into());
        let mut localized = HashMap::new();
        localized.insert("sr@latin".into(), "Kalkulator".into());

        assert_eq!(
            local_name_for(
                &fields,
                &localized,
                &locale_candidates_for("sr_RS.UTF-8@latin")
            ),
            Some("Kalkulator".into())
        );
    }
}
