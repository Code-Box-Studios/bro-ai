//! Desktop application discovery and launching.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::RwLock;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::dispatch::AppLauncher;

/// Minimum Jaro-Winkler similarity for a fuzzy match.
const FUZZY_THRESHOLD: f64 = 0.85;
/// How long a scan stays fresh before `find` rescans.
const RESCAN_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// How long `launch` waits for `gio launch` to report a failure.
const LAUNCH_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub keywords: Vec<String>,
    pub path: PathBuf,
}

/// Parses one `.desktop` file. Only the `[Desktop Entry]` group is read and
/// localized keys (`Name[xx]`) are ignored. Returns `None` for anything that
/// is not a visible application with a name.
pub fn parse_desktop_entry(path: &Path, contents: &str) -> Option<AppEntry> {
    let mut in_entry = false;
    let mut kind = None;
    let mut name = None;
    let mut generic_name = None;
    let mut keywords = Vec::new();
    let mut hidden = false;

    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "Type" => kind = Some(value.to_string()),
            "Name" => name = Some(value.to_string()),
            "GenericName" => generic_name = Some(value.to_string()),
            "Keywords" => {
                keywords = value
                    .split(';')
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "NoDisplay" | "Hidden" => hidden |= value == "true",
            _ => {}
        }
    }

    if kind.as_deref() != Some("Application") || hidden {
        return None;
    }
    let name = name.filter(|n| !n.is_empty())?;
    let id = path.file_stem()?.to_str()?.to_string();
    Some(AppEntry {
        id,
        name,
        generic_name: generic_name.filter(|g| !g.is_empty()),
        keywords,
        path: path.to_path_buf(),
    })
}

/// Directories to scan for `.desktop` files, highest priority first.
pub fn application_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    application_dirs_from(
        &home,
        std::env::var("XDG_DATA_HOME").ok().as_deref(),
        std::env::var("XDG_DATA_DIRS").ok().as_deref(),
    )
}

pub fn application_dirs_from(
    home: &Path,
    xdg_data_home: Option<&str>,
    xdg_data_dirs: Option<&str>,
) -> Vec<PathBuf> {
    let data_home = match xdg_data_home.filter(|s| !s.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home.join(".local/share"),
    };
    let data_dirs = xdg_data_dirs
        .filter(|s| !s.is_empty())
        .unwrap_or("/usr/local/share:/usr/share");

    let roots = std::iter::once(data_home)
        .chain(
            data_dirs
                .split(':')
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
        )
        .chain([
            PathBuf::from("/var/lib/flatpak/exports/share"),
            PathBuf::from("/var/lib/snapd/desktop"),
        ]);

    let mut dirs: Vec<PathBuf> = Vec::new();
    for root in roots {
        let dir = root.join("applications");
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Lowercases and keeps only `[a-z0-9 ]`.
fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == ' ')
        .collect()
}

pub struct AppIndex {
    entries: Vec<AppEntry>,
    aliases: BTreeMap<String, String>,
}

impl AppIndex {
    /// Reads every `.desktop` file in `dirs`. The first entry per lowercased
    /// `Name` wins, in `dirs` order (files within a directory by file name).
    pub fn scan(dirs: &[PathBuf], aliases: &BTreeMap<String, String>) -> AppIndex {
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        for dir in dirs {
            let Ok(read) = std::fs::read_dir(dir) else {
                tracing::debug!(dir = %dir.display(), "skipping unreadable app dir");
                continue;
            };
            let mut paths: Vec<PathBuf> = read
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
                .collect();
            paths.sort();
            for path in paths {
                let Ok(contents) = std::fs::read_to_string(&path) else {
                    tracing::debug!(file = %path.display(), "skipping unreadable desktop file");
                    continue;
                };
                if let Some(entry) = parse_desktop_entry(&path, &contents)
                    && seen.insert(entry.name.to_lowercase())
                {
                    entries.push(entry);
                }
            }
        }
        let aliases = aliases
            .iter()
            .map(|(k, v)| (normalize(k), v.clone()))
            .collect();
        AppIndex { entries, aliases }
    }

    pub fn entries(&self) -> &[AppEntry] {
        &self.entries
    }

    pub fn find(&self, spoken: &str) -> Option<&AppEntry> {
        let spoken = normalize(spoken);
        let spoken = spoken.trim();
        if spoken.is_empty() {
            return None;
        }

        if let Some(id) = self.aliases.get(spoken)
            && let Some(entry) = self.entries.iter().find(|e| &e.id == id)
        {
            return Some(entry);
        }

        if let Some(entry) = self.entries.iter().find(|e| normalize(&e.name) == spoken) {
            return Some(entry);
        }

        let mut best: Option<(f64, &AppEntry)> = None;
        for entry in &self.entries {
            let score = Self::score(entry, spoken);
            if score < FUZZY_THRESHOLD {
                continue;
            }
            let better = match best {
                None => true,
                Some((s, b)) => score > s || (score == s && entry.name.len() < b.name.len()),
            };
            if better {
                best = Some((score, entry));
            }
        }
        best.map(|(_, entry)| entry)
    }

    fn score(entry: &AppEntry, spoken: &str) -> f64 {
        let id_tail = entry.id.rsplit('.').next().unwrap_or(&entry.id);
        std::iter::once(entry.name.as_str())
            .chain(entry.generic_name.as_deref())
            .chain(entry.keywords.iter().map(String::as_str))
            .chain(std::iter::once(id_tail))
            .map(normalize)
            .filter(|c| !c.is_empty())
            .map(|c| strsim::jaro_winkler(&c, spoken))
            .fold(0.0, f64::max)
    }
}

/// argv that starts `entry` in its own transient scope, so it is not part of
/// the bro service's cgroup and survives a service restart.
pub fn launch_argv(entry: &AppEntry) -> Vec<String> {
    [
        "systemd-run",
        "--user",
        "--scope",
        "--collect",
        "--quiet",
        "--",
        "gio",
        "launch",
    ]
    .into_iter()
    .map(str::to_string)
    .chain(std::iter::once(entry.path.to_string_lossy().into_owned()))
    .collect()
}

struct Scanned {
    index: AppIndex,
    at: Instant,
}

/// The installed-application index, rescanned every five minutes on `find`.
pub struct DesktopApps {
    aliases: BTreeMap<String, String>,
    state: RwLock<Scanned>,
}

impl DesktopApps {
    pub fn new(aliases: BTreeMap<String, String>) -> Self {
        let state = RwLock::new(Self::scan_now(&aliases));
        DesktopApps { aliases, state }
    }

    /// Names of the installed applications, in index order.
    pub fn names(&self) -> Vec<String> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        state
            .index
            .entries()
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }

    fn scan_now(aliases: &BTreeMap<String, String>) -> Scanned {
        Scanned {
            index: AppIndex::scan(&application_dirs(), aliases),
            at: Instant::now(),
        }
    }
}

impl AppLauncher for DesktopApps {
    fn find(&self, spoken: &str) -> Option<AppEntry> {
        let stale = self
            .state
            .read()
            .map_or(true, |s| s.at.elapsed() >= RESCAN_INTERVAL);
        if stale {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            if state.at.elapsed() >= RESCAN_INTERVAL {
                *state = Self::scan_now(&self.aliases);
            }
        }
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        state.index.find(spoken).cloned()
    }

    fn launch(&self, app: &AppEntry) -> anyhow::Result<()> {
        run_launcher(&launch_argv(app), LAUNCH_WAIT)
    }
}

/// Starts `argv` and waits up to `wait` for it to exit. A failed exit in that
/// time is an error. One still running counts as started, and a thread reaps
/// it later so it never lingers as a zombie. stderr stays closed: the app
/// itself inherits it and would hold a pipe open.
fn run_launcher(argv: &[String], wait: Duration) -> anyhow::Result<()> {
    let (program, args) = argv.split_first().context("empty launch command")?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    let deadline = Instant::now() + wait;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                bail!("{program} failed: {status}");
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/apps")
    }

    #[test]
    fn parses_and_filters() {
        let idx = AppIndex::scan(&[fixtures()], &BTreeMap::new());
        assert!(idx.find("firefox").is_some());
        assert!(idx.find("hidden thing").is_none());
    }

    #[test]
    fn dedupes_spotify() {
        let idx = AppIndex::scan(&[fixtures()], &BTreeMap::new());
        assert_eq!(
            idx.entries().iter().filter(|e| e.name == "Spotify").count(),
            1
        );
    }

    #[test]
    fn fuzzy_and_keywords_and_alias() {
        let mut al = BTreeMap::new();
        al.insert("chrome".into(), "com.google.Chrome".into());
        let idx = AppIndex::scan(&[fixtures()], &al);
        assert_eq!(idx.find("chrome").unwrap().id, "com.google.Chrome");
        assert_eq!(idx.find("Obsidian").unwrap().name, "Obsidian");
        assert_eq!(idx.find("fire fox").unwrap().name, "Firefox");
        assert!(idx.find("photoshop").is_none());
    }

    #[test]
    fn launch_outside_service_cgroup() {
        let e = AppEntry {
            id: "firefox".into(),
            name: "Firefox".into(),
            generic_name: None,
            keywords: vec![],
            path: "/usr/share/applications/firefox.desktop".into(),
        };
        assert_eq!(
            launch_argv(&e),
            [
                "systemd-run",
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--",
                "gio",
                "launch",
                "/usr/share/applications/firefox.desktop"
            ]
        );
    }

    fn sh(script: &str) -> Vec<String> {
        ["sh", "-c", script].map(String::from).to_vec()
    }

    #[test]
    fn a_launcher_that_fails_quickly_is_an_error() {
        let err = run_launcher(&sh("exit 3"), LAUNCH_WAIT).unwrap_err();
        assert!(err.to_string().contains("exit status: 3"), "{err}");
        assert!(run_launcher(&sh("exit 0"), LAUNCH_WAIT).is_ok());
        assert!(run_launcher(&["/nonexistent/launcher".to_string()], LAUNCH_WAIT).is_err());
    }

    #[test]
    fn a_launcher_still_running_after_the_wait_counts_as_started() {
        let start = Instant::now();
        assert!(run_launcher(&sh("sleep 5; exit 1"), Duration::from_millis(200)).is_ok());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn parse_entry_details() {
        let src = "[Desktop Entry]\nType=Application\nName=Obsidian\nName[de]=Obs\n\
                   Keywords=notes;markdown;\n[Desktop Action new]\nName=New\n";
        let e = parse_desktop_entry(Path::new("/x/md.obsidian.Obsidian.desktop"), src).unwrap();
        assert_eq!(e.id, "md.obsidian.Obsidian");
        assert_eq!(e.name, "Obsidian");
        assert_eq!(e.keywords, ["notes", "markdown"]);
        assert_eq!(e.generic_name, None);
    }

    #[test]
    fn parse_entry_rejects() {
        let p = Path::new("/x/a.desktop");
        let h = "[Desktop Entry]\n";
        assert!(parse_desktop_entry(p, &format!("{h}Type=Link\nName=A\n")).is_none());
        assert!(parse_desktop_entry(p, &format!("{h}Type=Application\n")).is_none());
        let hidden = format!("{h}Type=Application\nName=A\nHidden=true\n");
        assert!(parse_desktop_entry(p, &hidden).is_none());
        let localized = format!("{h}Type=Application\nName[fr]=A\n");
        assert!(parse_desktop_entry(p, &localized).is_none());
        assert!(parse_desktop_entry(p, "\u{0}garbage\n=\n[[").is_none());
        let other_group = "[Other]\nType=Application\nName=A\n";
        assert!(parse_desktop_entry(p, other_group).is_none());
    }

    #[test]
    fn dirs_default_xdg() {
        let d = application_dirs_from(Path::new("/home/u"), None, None);
        assert_eq!(
            d,
            [
                "/home/u/.local/share/applications",
                "/usr/local/share/applications",
                "/usr/share/applications",
                "/var/lib/flatpak/exports/share/applications",
                "/var/lib/snapd/desktop/applications",
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn dirs_dedupe_and_normalise() {
        let d = application_dirs_from(
            Path::new("/home/u"),
            Some("/home/u/.local/share/"),
            Some(
                "/home/u/.local/share/flatpak/exports/share:/var/lib/flatpak/exports/share:\
                 /usr/local/share/:/usr/share/:/var/lib/snapd/desktop:/usr/share",
            ),
        );
        assert_eq!(
            d,
            [
                "/home/u/.local/share/applications",
                "/home/u/.local/share/flatpak/exports/share/applications",
                "/var/lib/flatpak/exports/share/applications",
                "/usr/local/share/applications",
                "/usr/share/applications",
                "/var/lib/snapd/desktop/applications",
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn dirs_empty_values_use_defaults() {
        let d = application_dirs_from(Path::new("/home/u"), Some(""), Some(""));
        assert_eq!(d[0], PathBuf::from("/home/u/.local/share/applications"));
        assert!(d.contains(&PathBuf::from("/usr/share/applications")));
    }
}
