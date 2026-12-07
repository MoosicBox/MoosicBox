//! Finding the browser profiles yt-dlp can read cookies from.
//!
//! yt-dlp reads a profile it is told about but can't list them, so this
//! looks where yt-dlp looks (`yt_dlp.cookies`, yt-dlp 2026.11.23) and lists
//! every profile that has a cookie database:
//!
//! * Firefox: the profiles in each profile root's `profiles.ini`, and any
//!   other directory there with a `cookies.sqlite` (Linux: the XDG, classic,
//!   Flatpak, and Snap roots; macOS; Windows and its Store install)
//! * Chromium browsers (Brave, Chrome, Chromium, Edge, Opera, Vivaldi,
//!   Whale): the profiles in the user data directory's `Local State`
//!   (`profile.info_cache`, which names them), and any other `Default` or
//!   `Profile N` directory with a `Cookies` database. Opera has no profiles.
//! * Safari (macOS): its `Cookies.binarycookies`
//!
//! Nothing here opens a cookie database: only directory listings,
//! `profiles.ini`, and `Local State` are read.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use moosicbox_youtube_models::auth::BrowserCookies;
use serde_json::Value;

/// The operating system whose browser locations apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Linux and the other Unix systems (the XDG locations)
    Linux,
    /// macOS
    MacOs,
    /// Windows
    Windows,
}

impl Platform {
    /// The platform this was built for.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// Where a user's browsers keep their data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserDirs {
    /// The platform whose locations apply
    pub platform: Platform,
    /// The home directory
    pub home: PathBuf,
    /// The XDG config directory (`$XDG_CONFIG_HOME`, else `~/.config`)
    pub config_home: PathBuf,
    /// `%APPDATA%` (Windows)
    pub app_data: Option<PathBuf>,
    /// `%LOCALAPPDATA%` (Windows)
    pub local_app_data: Option<PathBuf>,
}

impl BrowserDirs {
    /// The current user's directories on this platform, or `None` without a
    /// home directory.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let home = home::home_dir()?;
        let env_dir = |name| {
            switchy_env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Some(Self {
            platform: Platform::current(),
            config_home: env_dir("XDG_CONFIG_HOME")
                .filter(|dir| dir.is_absolute())
                .unwrap_or_else(|| home.join(".config")),
            app_data: env_dir("APPDATA"),
            local_app_data: env_dir("LOCALAPPDATA"),
            home,
        })
    }

    /// Directories under `home` laid out like a Linux user's (for tests and
    /// a home elsewhere).
    #[must_use]
    pub fn linux(home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        Self {
            platform: Platform::Linux,
            config_home: home.join(".config"),
            app_data: None,
            local_app_data: None,
            home,
        }
    }

    /// Where Firefox keeps its profiles (yt-dlp's `_firefox_browser_dirs`).
    fn firefox_roots(&self) -> Vec<PathBuf> {
        match self.platform {
            Platform::Windows => [
                self.app_data
                    .as_ref()
                    .map(|dir| dir.join("Mozilla").join("Firefox").join("Profiles")),
                self.local_app_data.as_ref().map(|dir| {
                    dir.join("Packages")
                        .join("Mozilla.Firefox_n80bbvh6b1yt2")
                        .join("LocalCache")
                        .join("Roaming")
                        .join("Mozilla")
                        .join("Firefox")
                        .join("Profiles")
                }),
            ]
            .into_iter()
            .flatten()
            .collect(),
            Platform::MacOs => vec![
                self.home
                    .join("Library/Application Support/Firefox/Profiles"),
            ],
            Platform::Linux => vec![
                self.config_home.join("mozilla/firefox"),
                self.home.join(".mozilla/firefox"),
                self.home
                    .join(".var/app/org.mozilla.firefox/config/mozilla/firefox"),
                self.home
                    .join(".var/app/org.mozilla.firefox/.mozilla/firefox"),
                self.home.join("snap/firefox/common/.mozilla/firefox"),
            ],
        }
    }

    /// A Chromium browser's user data directory (yt-dlp's
    /// `_get_chromium_based_browser_settings`).
    fn chromium_dir(&self, browser: &Chromium) -> Option<PathBuf> {
        match self.platform {
            Platform::Windows => {
                let base = if browser.id == "opera" {
                    self.app_data.as_ref()
                } else {
                    self.local_app_data.as_ref()
                }?;
                Some(base.join(browser.windows))
            }
            Platform::MacOs => Some(
                self.home
                    .join("Library/Application Support")
                    .join(browser.macos),
            ),
            Platform::Linux => Some(self.config_home.join(browser.linux)),
        }
    }
}

/// A Chromium browser yt-dlp reads, and where it keeps its data.
struct Chromium {
    /// yt-dlp's name for it
    id: &'static str,
    /// Its name for the user
    name: &'static str,
    /// Its user data directory under the XDG config directory
    linux: &'static str,
    /// Under `~/Library/Application Support`
    macos: &'static str,
    /// Under `%LOCALAPPDATA%` (`%APPDATA%` for Opera)
    windows: &'static str,
}

/// The Chromium browsers yt-dlp reads cookies from.
const CHROMIUM_BROWSERS: [Chromium; 7] = [
    Chromium {
        id: "brave",
        name: "Brave",
        linux: "BraveSoftware/Brave-Browser",
        macos: "BraveSoftware/Brave-Browser",
        windows: "BraveSoftware\\Brave-Browser\\User Data",
    },
    Chromium {
        id: "chrome",
        name: "Google Chrome",
        linux: "google-chrome",
        macos: "Google/Chrome",
        windows: "Google\\Chrome\\User Data",
    },
    Chromium {
        id: "chromium",
        name: "Chromium",
        linux: "chromium",
        macos: "Chromium",
        windows: "Chromium\\User Data",
    },
    Chromium {
        id: "edge",
        name: "Microsoft Edge",
        linux: "microsoft-edge",
        macos: "Microsoft Edge",
        windows: "Microsoft\\Edge\\User Data",
    },
    Chromium {
        id: "opera",
        name: "Opera",
        linux: "opera",
        macos: "com.operasoftware.Opera",
        windows: "Opera Software\\Opera Stable",
    },
    Chromium {
        id: "vivaldi",
        name: "Vivaldi",
        linux: "vivaldi",
        macos: "Vivaldi",
        windows: "Vivaldi\\User Data",
    },
    Chromium {
        id: "whale",
        name: "Naver Whale",
        linux: "naver-whale",
        macos: "Naver/Whale",
        windows: "Naver\\Naver Whale\\User Data",
    },
];

/// A browser profile yt-dlp can read cookies from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserProfile {
    /// The profile as yt-dlp reads it: a Firefox profile by its path, a
    /// Chromium one by its directory's name
    pub browser: BrowserCookies,
    /// The browser's name, like "Firefox"
    pub browser_name: &'static str,
    /// The profile's name, like "default" or "Person 1" (`None` for a
    /// browser without profiles)
    pub profile_name: Option<String>,
    /// The profile's directory
    pub path: PathBuf,
    /// Whether the browser encrypts cookies with a key only it can use
    /// (Chromium's app-bound encryption on Windows: its `Local State` has an
    /// `os_crypt.app_bound_encrypted_key`)
    pub app_bound_encryption: bool,
}

/// Every browser profile under `dirs` that has a cookie database, Firefox
/// first, then the Chromium browsers, then Safari.
#[must_use]
pub fn find_profiles(dirs: &BrowserDirs) -> Vec<BrowserProfile> {
    let mut profiles = firefox_profiles(dirs);
    for browser in &CHROMIUM_BROWSERS {
        if let Some(dir) = dirs.chromium_dir(browser) {
            profiles.extend(chromium_profiles(browser, &dir, dirs.platform));
        }
    }
    profiles.extend(safari_profile(dirs));
    profiles
}

/// The sections of an INI file, in order: each name with its `key=value`
/// pairs.
fn ini_sections(contents: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut sections: Vec<(String, Vec<(String, String)>)> = vec![];
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            sections.push((name.trim().to_string(), vec![]));
        } else if let (Some((key, value)), Some((_, entries))) =
            (line.split_once('='), sections.last_mut())
        {
            entries.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    sections
}

/// The Firefox profiles `profiles.ini` in `dir` lists: each one's
/// directory and name.
fn firefox_ini_profiles(dir: &Path) -> Vec<(PathBuf, String)> {
    let Ok(contents) = std::fs::read_to_string(dir.join("profiles.ini")) else {
        return vec![];
    };
    ini_sections(&contents)
        .into_iter()
        .filter(|(section, _)| section.starts_with("Profile"))
        .filter_map(|(_, entries)| {
            let get = |key: &str| {
                entries
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.as_str())
            };
            let path = get("Path")?;
            let path = if get("IsRelative") == Some("0") {
                PathBuf::from(path)
            } else {
                dir.join(path)
            };
            let name = get("Name").map_or_else(|| dir_name(&path), ToString::to_string);
            Some((path, name))
        })
        .collect()
}

/// The last component of `path`.
fn dir_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// The directories in `dir`.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    dirs.sort();
    dirs
}

/// The Firefox profiles with a cookie database: the ones each root's (or
/// its parent's, as on Windows and macOS) `profiles.ini` names, then any
/// other directory in the root (or its `Profiles`) with a `cookies.sqlite`.
fn firefox_profiles(dirs: &BrowserDirs) -> Vec<BrowserProfile> {
    let mut seen = BTreeSet::new();
    let mut profiles = vec![];
    for root in dirs.firefox_roots() {
        if !root.is_dir() {
            continue;
        }
        let named = firefox_ini_profiles(&root)
            .into_iter()
            .chain(root.parent().map(firefox_ini_profiles).unwrap_or_default());
        let unnamed = subdirs(&root)
            .into_iter()
            .chain(subdirs(&root.join("Profiles")))
            .map(|path| {
                let name = dir_name(&path);
                (path, name)
            });
        for (path, name) in named.chain(unnamed) {
            if !path.join("cookies.sqlite").is_file() {
                continue;
            }
            let key = path.canonicalize().unwrap_or_else(|_| path.clone());
            if !seen.insert(key) {
                continue;
            }
            let mut browser = BrowserCookies::new("firefox");
            browser.profile = Some(path.display().to_string());
            profiles.push(BrowserProfile {
                browser,
                browser_name: "Firefox",
                profile_name: Some(name),
                path,
                app_bound_encryption: false,
            });
        }
    }
    profiles
}

/// Whether `dir` has a Chromium cookie database (`Cookies`, or
/// `Network/Cookies` since Chrome 96).
fn has_chromium_cookies(dir: &Path) -> bool {
    dir.join("Cookies").is_file() || dir.join("Network").join("Cookies").is_file()
}

/// A Chromium browser's profiles with a cookie database in its user data
/// directory `dir`: the ones `Local State` names, then any other `Default`
/// or `Profile N` directory. Opera's directory is its only profile.
fn chromium_profiles(browser: &Chromium, dir: &Path, platform: Platform) -> Vec<BrowserProfile> {
    if !dir.is_dir() {
        return vec![];
    }
    let local_state = std::fs::read_to_string(dir.join("Local State"))
        .ok()
        .and_then(|contents| serde_json::from_str::<Value>(&contents).ok());
    let app_bound_encryption = platform == Platform::Windows
        && local_state
            .as_ref()
            .and_then(|state| state.get("os_crypt")?.get("app_bound_encrypted_key"))
            .is_some();
    let profile = |profile: Option<(String, String)>, path: PathBuf| {
        let mut cookies = BrowserCookies::new(browser.id);
        let profile_name = profile.map(|(dir_name, name)| {
            cookies.profile = Some(dir_name);
            name
        });
        BrowserProfile {
            browser: cookies,
            browser_name: browser.name,
            profile_name,
            path,
            app_bound_encryption,
        }
    };

    if browser.id == "opera" {
        let has_cookies = [dir.to_path_buf(), dir.join("Default")]
            .iter()
            .any(|dir| has_chromium_cookies(dir));
        return if has_cookies {
            vec![profile(None, dir.to_path_buf())]
        } else {
            vec![]
        };
    }

    let named = local_state
        .as_ref()
        .and_then(|state| state.get("profile")?.get("info_cache")?.as_object())
        .map(|cache| {
            cache
                .iter()
                .map(|(dir_name, info)| {
                    let name = info
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or(dir_name);
                    (dir_name.clone(), name.to_string())
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let unnamed = subdirs(dir)
        .into_iter()
        .map(|path| dir_name(&path))
        .filter(|name| name == "Default" || name.starts_with("Profile "))
        .map(|name| (name.clone(), name));

    let mut seen = BTreeSet::new();
    named
        .into_iter()
        .chain(unnamed)
        .filter(|(dir_name, _)| seen.insert(dir_name.clone()))
        .filter_map(|(dir_name, name)| {
            let path = dir.join(&dir_name);
            has_chromium_cookies(&path).then(|| profile(Some((dir_name, name)), path))
        })
        .collect()
}

/// Safari's cookies (macOS only): its sandboxed container's
/// `Cookies.binarycookies`, else the old location's.
fn safari_profile(dirs: &BrowserDirs) -> Option<BrowserProfile> {
    if dirs.platform != Platform::MacOs {
        return None;
    }
    [
        "Library/Containers/com.apple.Safari/Data/Library/Cookies",
        "Library/Cookies",
    ]
    .iter()
    .map(|dir| dirs.home.join(dir))
    .find(|dir| dir.join("Cookies.binarycookies").is_file())
    .map(|path| BrowserProfile {
        browser: BrowserCookies::new("safari"),
        browser_name: "Safari",
        profile_name: None,
        path,
        app_bound_encryption: false,
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// The profiles as `(browser, profile name)` pairs.
    fn listed(profiles: &[BrowserProfile]) -> Vec<(String, Option<String>)> {
        profiles
            .iter()
            .map(|profile| (profile.browser.to_string(), profile.profile_name.clone()))
            .collect()
    }

    #[test]
    fn ini_sections_parse_with_comments_and_blank_lines() {
        let sections = ini_sections(
            "; comment\n[Profile0]\nName = default \nPath=abc.default\n\n# x\n[General]\nVersion=2\n",
        );
        assert_eq!(
            sections,
            vec![
                (
                    "Profile0".to_string(),
                    vec![
                        ("Name".to_string(), "default".to_string()),
                        ("Path".to_string(), "abc.default".to_string()),
                    ]
                ),
                (
                    "General".to_string(),
                    vec![("Version".to_string(), "2".to_string())]
                ),
            ]
        );
    }

    #[test]
    fn firefox_profiles_come_from_profiles_ini_and_cookie_databases() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".mozilla/firefox");
        write(
            &root.join("profiles.ini"),
            "[Profile0]\nName=default\nIsRelative=1\nPath=abc.default\nDefault=1\n\n\
             [Profile1]\nName=work\nIsRelative=1\nPath=def.work\n\n\
             [Profile2]\nName=gone\nIsRelative=1\nPath=missing\n\n\
             [General]\nStartWithLastProfile=1\n",
        );
        touch(&root.join("abc.default/cookies.sqlite"));
        // Never used: no cookie database
        std::fs::create_dir_all(root.join("def.work")).unwrap();
        // Not in profiles.ini, but it has cookies
        touch(&root.join("xyz.stray/cookies.sqlite"));
        // An XDG install next to the classic one
        let xdg = home.path().join(".config/mozilla/firefox");
        write(
            &xdg.join("profiles.ini"),
            "[Profile0]\nName=new\nIsRelative=1\nPath=Profiles/n1.new\n",
        );
        touch(&xdg.join("Profiles/n1.new/cookies.sqlite"));
        // Flatpak
        touch(
            &home
                .path()
                .join(".var/app/org.mozilla.firefox/.mozilla/firefox/f1.flat/cookies.sqlite"),
        );

        let profiles = find_profiles(&BrowserDirs::linux(home.path()));
        let path = |relative: &str| home.path().join(relative).display().to_string();
        assert_eq!(
            listed(&profiles),
            vec![
                (
                    format!(
                        "firefox:{}",
                        path(".config/mozilla/firefox/Profiles/n1.new")
                    ),
                    Some("new".to_string())
                ),
                (
                    format!("firefox:{}", path(".mozilla/firefox/abc.default")),
                    Some("default".to_string())
                ),
                (
                    format!("firefox:{}", path(".mozilla/firefox/xyz.stray")),
                    Some("xyz.stray".to_string())
                ),
                (
                    format!(
                        "firefox:{}",
                        path(".var/app/org.mozilla.firefox/.mozilla/firefox/f1.flat")
                    ),
                    Some("f1.flat".to_string())
                ),
            ]
        );
        assert!(
            profiles
                .iter()
                .all(|profile| profile.browser_name == "Firefox")
        );
        assert!(profiles.iter().all(|profile| !profile.app_bound_encryption));
        // Every one is a path yt-dlp takes as it is
        for profile in &profiles {
            assert!(Path::new(profile.browser.profile.as_ref().unwrap()).is_absolute());
            assert_eq!(
                profile
                    .browser
                    .to_string()
                    .parse::<BrowserCookies>()
                    .unwrap(),
                profile.browser
            );
        }
    }

    #[test]
    fn an_absolute_firefox_profile_path_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let root = home.path().join(".mozilla/firefox");
        write(
            &root.join("profiles.ini"),
            &format!(
                "[Profile0]\nName=elsewhere\nIsRelative=0\nPath={}\n",
                elsewhere.path().display()
            ),
        );
        touch(&elsewhere.path().join("cookies.sqlite"));
        let profiles = find_profiles(&BrowserDirs::linux(home.path()));
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].path, elsewhere.path());
        assert_eq!(profiles[0].profile_name.as_deref(), Some("elsewhere"));
    }

    #[test]
    fn chromium_profiles_come_from_local_state_and_profile_directories() {
        let home = tempfile::tempdir().unwrap();
        let chromium = home.path().join(".config/chromium");
        write(
            &chromium.join("Local State"),
            r#"{"profile": {"info_cache": {
                "Default": {"name": "Person 1"},
                "Profile 2": {"name": "Work"},
                "Profile 3": {"name": " "}
            }}}"#,
        );
        touch(&chromium.join("Default/Network/Cookies"));
        touch(&chromium.join("Profile 2/Cookies"));
        touch(&chromium.join("Profile 3/Network/Cookies"));
        // Not in Local State, but a profile with cookies
        touch(&chromium.join("Profile 7/Network/Cookies"));
        // Not profiles
        touch(&chromium.join("System Profile/Network/Cookies"));
        std::fs::create_dir_all(chromium.join("Crash Reports")).unwrap();
        // Edge without Local State, and a Chrome that was never used
        touch(
            &home
                .path()
                .join(".config/microsoft-edge/Default/Network/Cookies"),
        );
        std::fs::create_dir_all(home.path().join(".config/google-chrome/Crash Reports")).unwrap();
        // Opera has no profiles
        touch(&home.path().join(".config/opera/Cookies"));

        let profiles = find_profiles(&BrowserDirs::linux(home.path()));
        assert_eq!(
            listed(&profiles),
            vec![
                ("chromium:Default".to_string(), Some("Person 1".to_string())),
                ("chromium:Profile 2".to_string(), Some("Work".to_string())),
                (
                    "chromium:Profile 3".to_string(),
                    Some("Profile 3".to_string())
                ),
                (
                    "chromium:Profile 7".to_string(),
                    Some("Profile 7".to_string())
                ),
                ("edge:Default".to_string(), Some("Default".to_string())),
                ("opera".to_string(), None),
            ]
        );
        assert_eq!(profiles[0].browser_name, "Chromium");
        assert_eq!(profiles[4].browser_name, "Microsoft Edge");
        assert_eq!(profiles[0].path, chromium.join("Default"));
        assert!(profiles.iter().all(|profile| !profile.app_bound_encryption));
    }

    #[test]
    fn windows_chrome_with_an_app_bound_key_is_listed_and_flagged() {
        let home = tempfile::tempdir().unwrap();
        let local = home.path().join("AppData/Local");
        let roaming = home.path().join("AppData/Roaming");
        let chrome = local.join("Google\\Chrome\\User Data");
        write(
            &chrome.join("Local State"),
            r#"{"os_crypt": {"encrypted_key": "x", "app_bound_encrypted_key": "y"},
                "profile": {"info_cache": {"Default": {"name": "Me"}}}}"#,
        );
        touch(&chrome.join("Default/Network/Cookies"));
        let brave = local.join("BraveSoftware\\Brave-Browser\\User Data");
        write(
            &brave.join("Local State"),
            r#"{"os_crypt": {"encrypted_key": "x"}}"#,
        );
        touch(&brave.join("Default/Network/Cookies"));
        touch(&roaming.join("Mozilla/Firefox/Profiles/abc.default-release/cookies.sqlite"));
        write(
            &roaming.join("Mozilla/Firefox/profiles.ini"),
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=Profiles/abc.default-release\n",
        );
        touch(&roaming.join("Opera Software\\Opera Stable/Network/Cookies"));

        let dirs = BrowserDirs {
            platform: Platform::Windows,
            home: home.path().to_path_buf(),
            config_home: home.path().join(".config"),
            app_data: Some(roaming.clone()),
            local_app_data: Some(local),
        };
        let profiles = find_profiles(&dirs);
        assert_eq!(
            profiles
                .iter()
                .map(|profile| (
                    profile.browser.browser.as_str(),
                    profile.profile_name.as_deref(),
                    profile.app_bound_encryption
                ))
                .collect::<Vec<_>>(),
            vec![
                ("firefox", Some("default-release"), false),
                ("brave", Some("Default"), false),
                ("chrome", Some("Me"), true),
                ("opera", None, false),
            ]
        );
        assert_eq!(
            profiles[0].path,
            roaming.join("Mozilla/Firefox/Profiles/abc.default-release")
        );
    }

    #[test]
    fn app_bound_keys_only_count_on_windows() {
        let home = tempfile::tempdir().unwrap();
        let chrome = home.path().join(".config/google-chrome");
        write(
            &chrome.join("Local State"),
            r#"{"os_crypt": {"app_bound_encrypted_key": "y"}}"#,
        );
        touch(&chrome.join("Default/Cookies"));
        let profiles = find_profiles(&BrowserDirs::linux(home.path()));
        assert_eq!(profiles.len(), 1);
        assert!(!profiles[0].app_bound_encryption);
    }

    #[test]
    fn macos_lists_safari_and_application_support_browsers() {
        let home = tempfile::tempdir().unwrap();
        touch(&home.path().join(
            "Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies",
        ));
        touch(
            &home
                .path()
                .join("Library/Application Support/Google/Chrome/Default/Cookies"),
        );
        touch(
            &home
                .path()
                .join("Library/Application Support/Firefox/Profiles/p.default/cookies.sqlite"),
        );
        let dirs = BrowserDirs {
            platform: Platform::MacOs,
            home: home.path().to_path_buf(),
            config_home: home.path().join(".config"),
            app_data: None,
            local_app_data: None,
        };
        assert_eq!(
            listed(&find_profiles(&dirs))
                .into_iter()
                .map(|(browser, name)| (browser.split(':').next().unwrap().to_string(), name))
                .collect::<Vec<_>>(),
            vec![
                ("firefox".to_string(), Some("p.default".to_string())),
                ("chrome".to_string(), Some("Default".to_string())),
                ("safari".to_string(), None),
            ]
        );
    }

    #[test]
    fn nothing_installed_lists_nothing() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(find_profiles(&BrowserDirs::linux(home.path())), vec![]);
    }
}
