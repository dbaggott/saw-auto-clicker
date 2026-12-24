//! The settings file (R14): `%APPDATA%\saw-auto-clicker\config.toml` by
//! default, loaded at startup and written on the first run and whenever the
//! settings window applies a change.

use saw_core::{Apps, CPS_RANGE, ClickButtons, Settings};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::form::{self, Draft};
use crate::hotkey_text::{self, HotkeyText};

/// Where the settings live for this user, or `None` when `APPDATA` is unset.
pub fn default_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("saw-auto-clicker")
            .join("config.toml"),
    )
}

/// The file as read. Each field is any TOML value, checked on its own, so
/// that one bad or missing value falls back to its own default without
/// discarding the others.
#[derive(Deserialize)]
struct FileIn {
    cps: Option<toml::Value>,
    activation_delay_ms: Option<toml::Value>,
    jitter: Option<toml::Value>,
    /// What versions before 0.5.0 wrote for Jitter, read when `jitter` is
    /// absent: any percentage above zero, up to their limit of 50, means on.
    jitter_percent: Option<toml::Value>,
    buttons: Option<toml::Value>,
    /// Read when `buttons` is "key".
    held_key: Option<toml::Value>,
    hotkey: Option<toml::Value>,
    enable_on_startup: Option<toml::Value>,
    /// What versions before 0.5.0 wrote for `enable_on_startup`, read when it
    /// is absent.
    arm_on_startup: Option<toml::Value>,
    /// Absent in files from versions before 2.0.0, which read as no apps.
    apps: Option<toml::Value>,
}

/// The file as written.
#[derive(Serialize)]
struct FileOut {
    cps: u32,
    activation_delay_ms: u32,
    jitter: bool,
    buttons: &'static str,
    /// Empty unless `buttons` is "key".
    held_key: String,
    /// Empty for no hotkey.
    hotkey: String,
    enable_on_startup: bool,
    apps: Vec<String>,
}

fn button_name(buttons: ClickButtons) -> &'static str {
    match buttons {
        ClickButtons::Left => "left",
        ClickButtons::Both => "both",
        ClickButtons::Right => "right",
        ClickButtons::Key(_) => "key",
    }
}

/// The choice `buttons` and `held_key` make together, or why they make none.
fn buttons(buttons: &toml::Value, held_key: Option<&toml::Value>) -> Result<ClickButtons, String> {
    if buttons.as_str() == Some("key") {
        return held_key
            .and_then(toml::Value::as_str)
            .ok_or_else(|| "is \"key\", so held_key must be text such as \"E\"".to_string())
            .and_then(hotkey_text::parse)
            .map(ClickButtons::Key);
    }
    buttons
        .as_str()
        .and_then(mouse_buttons_named)
        .ok_or_else(|| format!("must be \"left\", \"both\", \"right\" or \"key\", got {buttons}"))
}

fn mouse_buttons_named(name: &str) -> Option<ClickButtons> {
    match name {
        "left" => Some(ClickButtons::Left),
        "both" => Some(ClickButtons::Both),
        "right" => Some(ClickButtons::Right),
        _ => None,
    }
}

/// What [`load`] read.
#[derive(Debug, PartialEq)]
pub struct Loaded {
    pub settings: Settings,
    /// Whether the app enables when it starts. Off when the file doesn't say.
    pub enable_on_startup: bool,
    /// Whether there was no file, as on the first run after the first
    /// install. An upgrade or reinstall keeps the file.
    pub first_run: bool,
    /// Why some or all of the file was replaced by defaults, for the settings
    /// window to show. `None` when the file was read in full, or is missing.
    pub problem: Option<String>,
}

impl Loaded {
    /// Every default, with why they replaced the file if they did.
    pub fn defaults(problem: Option<String>) -> Loaded {
        Loaded {
            settings: Settings::default(),
            enable_on_startup: false,
            first_run: false,
            problem,
        }
    }
}

/// Reads the settings and whether to enable on startup, using the default for
/// each value that is missing or invalid (Q1–Q3's for the settings, off for
/// enabling), and for all of them when the file is missing or isn't TOML.
pub fn load(path: &Path) -> Loaded {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Loaded {
                first_run: true,
                ..Loaded::defaults(None)
            };
        }
        Err(e) => return defaults_because(format!("{} could not be read: {e}", path.display())),
    };
    match toml::from_str::<FileIn>(&text) {
        Ok(file) => from_file(file),
        Err(e) => defaults_because(format!("{} is not valid TOML: {e}", path.display())),
    }
}

fn defaults_because(problem: String) -> Loaded {
    Loaded::defaults(Some(format!("{problem}; using the defaults")))
}

fn from_file(file: FileIn) -> Loaded {
    let defaults = Draft::from(&Settings::default());
    let mut problems = Vec::new();
    let mut whole = |name, value: Option<toml::Value>, range, default| {
        pick(
            &mut problems,
            name,
            value.map(|v| whole_in(&v, range)),
            default,
        )
    };
    let cps = whole("cps", file.cps, CPS_RANGE, defaults.cps);
    let delay_ms = whole(
        "activation_delay_ms",
        file.activation_delay_ms,
        form::delay_ms_range(),
        defaults.delay_ms,
    );
    let jitter = match (file.jitter, file.jitter_percent) {
        (None, Some(percent)) => pick(
            &mut problems,
            "jitter_percent",
            Some(whole_in(&percent, 0..=50).map(|p| p > 0)),
            defaults.jitter,
        ),
        (jitter, _) => pick(
            &mut problems,
            "jitter",
            jitter.map(|v| boolean(&v)),
            defaults.jitter,
        ),
    };
    let buttons = pick(
        &mut problems,
        "buttons",
        file.buttons
            .map(|v| self::buttons(&v, file.held_key.as_ref())),
        defaults.buttons,
    );
    let hotkey = pick(
        &mut problems,
        "hotkey",
        file.hotkey.map(|v| {
            let text = v.as_str().ok_or_else(|| {
                format!("must be text such as \"Ctrl+Alt+F8\", or \"\" for none, got {v}")
            })?;
            if text.trim().is_empty() {
                return Ok(None);
            }
            let hotkey = hotkey_text::parse(text).and_then(hotkey_text::usable)?;
            if buttons
                .key()
                .is_some_and(|held| hotkey_text::conflicts(hotkey, held))
            {
                return Err(format!(
                    "{text} can't use the key that auto-clicks, held_key"
                ));
            }
            Ok(Some(hotkey))
        }),
        defaults.hotkey,
    );
    let (name, value) = match (file.enable_on_startup, file.arm_on_startup) {
        (None, Some(old)) => ("arm_on_startup", Some(old)),
        (value, _) => ("enable_on_startup", value),
    };
    let enable_on_startup = pick(&mut problems, name, value.map(|v| boolean(&v)), false);
    let mut left_out = Vec::new();
    let apps = pick(
        &mut problems,
        "apps",
        file.apps.map(|v| apps(&v, &mut left_out)),
        defaults.apps,
    );
    let draft = Draft {
        cps,
        delay_ms,
        jitter,
        buttons,
        hotkey,
        apps,
    };
    let settings = draft
        .into_settings()
        .expect("each value was checked against its range");
    let mut sentences = Vec::new();
    if !problems.is_empty() {
        sentences.push(format!(
            "in the settings file, {}; using the default for each",
            problems.join(", ")
        ));
    }
    if !left_out.is_empty() {
        sentences.push(format!(
            "in the settings file's apps, {}; leaving those out",
            left_out.join(", ")
        ));
    }
    let problem = (!sentences.is_empty()).then(|| sentences.join(". "));
    Loaded {
        settings,
        enable_on_startup,
        first_run: false,
        problem,
    }
}

/// A whole number within `range`.
fn whole_in(value: &toml::Value, range: std::ops::RangeInclusive<u32>) -> Result<u32, String> {
    let n = value
        .as_integer()
        .ok_or_else(|| format!("must be a whole number, got {value}"))?;
    u32::try_from(n)
        .ok()
        .filter(|n| range.contains(n))
        .ok_or_else(|| format!("must be {}–{}, got {n}", range.start(), range.end()))
}

/// An array of file names. An entry that isn't one is left out, noting why
/// in `left_out`, and the others stand.
fn apps(value: &toml::Value, left_out: &mut Vec<String>) -> Result<Apps, String> {
    let entries = value
        .as_array()
        .ok_or_else(|| format!("must be a list such as [\"app.exe\"], got {value}"))?;
    let mut apps = Apps::default();
    for entry in entries {
        let added = match entry.as_str() {
            Some(name) => apps.add(name).map_err(|e| e.to_string()),
            None => Err(format!("an entry must be text, got {entry}")),
        };
        if let Err(why) = added {
            left_out.push(why);
        }
    }
    Ok(apps)
}

fn boolean(value: &toml::Value) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| format!("must be true or false, got {value}"))
}

/// A value read from the file if it is present and valid, else `default`,
/// noting in `problems` why a present value was not used.
fn pick<T>(
    problems: &mut Vec<String>,
    name: &str,
    value: Option<Result<T, String>>,
    default: T,
) -> T {
    match value {
        None => default,
        Some(Ok(v)) => v,
        Some(Err(why)) => {
            problems.push(format!("{name} {why}"));
            default
        }
    }
}

/// Writes the settings and whether to enable on startup, creating the directory
/// if needed. The file is replaced in one step, so a failed write leaves the
/// previous one intact.
pub fn save(path: &Path, settings: &Settings, enable_on_startup: bool) -> io::Result<()> {
    let draft = Draft::from(settings);
    let file = FileOut {
        cps: draft.cps,
        activation_delay_ms: draft.delay_ms,
        jitter: draft.jitter,
        buttons: button_name(draft.buttons),
        held_key: draft
            .buttons
            .key()
            .map_or_else(String::new, |k| HotkeyText(k).to_string()),
        hotkey: draft
            .hotkey
            .map_or_else(String::new, |h| HotkeyText(h).to_string()),
        enable_on_startup,
        apps: draft.apps.names().to_vec(),
    };
    let text = toml::to_string(&file).map_err(io::Error::other)?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("toml.tmp");
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use saw_core::{Apps, ClickButtons, Hotkey, Key, Modifiers};

    use super::*;

    /// A fresh directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir =
                std::env::temp_dir().join(format!("saw-app-config-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("saw-auto-clicker").join("config.toml")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn custom() -> Settings {
        let hotkey = Hotkey {
            modifiers: Modifiers {
                shift: true,
                meta: true,
                ..Modifiers::default()
            },
            key: Key::K,
        };
        Settings::new(
            37,
            Duration::from_millis(600),
            true,
            ClickButtons::Right,
            Some(hotkey),
        )
        .unwrap()
        .with_apps(apps(&["Game.exe", "éditeur.exe"]))
    }

    fn apps(names: &[&str]) -> Apps {
        let mut apps = Apps::default();
        for name in names {
            apps.add(name).unwrap();
        }
        apps
    }

    #[test]
    fn a_missing_file_is_a_first_run_with_the_defaults_quietly() {
        let dir = TempDir::new("missing");
        assert_eq!(
            load(&dir.file()),
            Loaded {
                settings: Settings::default(),
                enable_on_startup: false,
                first_run: true,
                problem: None
            }
        );
    }

    #[test]
    fn saved_settings_load_back_and_the_directory_is_created() {
        let dir = TempDir::new("round-trip");
        save(&dir.file(), &custom(), true).unwrap();
        assert_eq!(
            load(&dir.file()),
            Loaded {
                settings: custom(),
                enable_on_startup: true,
                first_run: false,
                problem: None
            }
        );
        save(&dir.file(), &Settings::default(), false).unwrap();
        assert_eq!(
            load(&dir.file()),
            Loaded {
                settings: Settings::default(),
                enable_on_startup: false,
                first_run: false,
                problem: None
            }
        );
    }

    #[test]
    fn no_hotkey_is_written_as_empty_text() {
        let dir = TempDir::new("no-hotkey");
        save(&dir.file(), &Settings::default(), false).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("hotkey = \"\""), "{text}");
        write(&dir.file(), "hotkey = \"  \"\n");
        let loaded = load(&dir.file());
        assert_eq!(loaded.settings.hotkey(), None);
        assert_eq!(loaded.problem, None);
    }

    #[test]
    fn a_missing_enable_on_startup_value_means_off() {
        let dir = TempDir::new("enable-missing");
        write(&dir.file(), "cps = 20\n");
        let loaded = load(&dir.file());
        assert!(!loaded.enable_on_startup);
        assert!(!loaded.first_run);
        assert_eq!(loaded.problem, None);
    }

    #[test]
    fn the_on_off_state_an_older_version_saved_is_ignored() {
        let dir = TempDir::new("old-armed");
        write(&dir.file(), "hotkey = \"Ctrl+Alt+F8\"\narmed = true\n");
        let loaded = load(&dir.file());
        assert!(!loaded.enable_on_startup);
        assert!(loaded.settings.hotkey().is_some());
        assert_eq!(loaded.problem, None);
    }

    #[test]
    fn an_enable_on_startup_value_that_is_not_a_boolean_means_off_with_a_reason() {
        let dir = TempDir::new("enable-wrong-type");
        write(&dir.file(), "cps = 20\nenable_on_startup = \"yes\"\n");
        let loaded = load(&dir.file());
        assert!(!loaded.enable_on_startup);
        assert_eq!(loaded.settings.cps(), 20);
        let problem = loaded.problem.unwrap();
        assert!(
            problem.contains("enable_on_startup must be true or false"),
            "{problem:?}"
        );
    }

    #[test]
    fn values_older_versions_wrote_are_read_when_the_new_ones_are_absent() {
        let dir = TempDir::new("legacy");
        write(&dir.file(), "jitter_percent = 30\narm_on_startup = true\n");
        let loaded = load(&dir.file());
        assert!(loaded.settings.jitter());
        assert!(loaded.enable_on_startup);
        assert_eq!(loaded.problem, None);

        write(&dir.file(), "jitter_percent = 0\n");
        assert!(!load(&dir.file()).settings.jitter());

        write(
            &dir.file(),
            "jitter = false\njitter_percent = 30\nenable_on_startup = false\narm_on_startup = true\n",
        );
        let loaded = load(&dir.file());
        assert!(!loaded.settings.jitter());
        assert!(!loaded.enable_on_startup);
    }

    #[test]
    fn a_bad_old_value_is_named_as_written() {
        let dir = TempDir::new("legacy-bad");
        write(
            &dir.file(),
            "jitter_percent = \"lots\"\narm_on_startup = 1\n",
        );
        let problem = load(&dir.file()).problem.unwrap();
        for name in ["jitter_percent", "arm_on_startup"] {
            assert!(problem.contains(name), "{name} not named in {problem:?}");
        }
    }

    #[test]
    fn each_button_choice_round_trips() {
        let dir = TempDir::new("buttons");
        for (buttons, name) in [
            (ClickButtons::Left, "left"),
            (ClickButtons::Both, "both"),
            (ClickButtons::Right, "right"),
        ] {
            let d = Settings::default();
            let settings =
                Settings::new(d.cps(), d.activation_delay(), d.jitter(), buttons, None).unwrap();
            save(&dir.file(), &settings, false).unwrap();
            let text = fs::read_to_string(dir.file()).unwrap();
            assert!(text.contains(&format!("buttons = \"{name}\"")), "{text}");
            assert_eq!(load(&dir.file()).settings, settings);
        }
    }

    fn key(modifiers: Modifiers, key: Key) -> Hotkey {
        Hotkey { modifiers, key }
    }

    #[test]
    fn a_held_key_round_trips_alone_and_with_modifiers() {
        let dir = TempDir::new("held-key");
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        for (held, text) in [
            (key(Modifiers::default(), Key::Space), "Space"),
            (key(shift, Key::E), "Shift+E"),
            (key(Modifiers::default(), Key::LeftCtrl), "Left Ctrl"),
            (key(Modifiers::default(), Key::Code(186)), "Key 186"),
        ] {
            let d = Settings::default();
            let settings = Settings::new(
                d.cps(),
                d.activation_delay(),
                d.jitter(),
                ClickButtons::Key(held),
                None,
            )
            .unwrap();
            save(&dir.file(), &settings, false).unwrap();
            let file = fs::read_to_string(dir.file()).unwrap();
            assert!(file.contains("buttons = \"key\""), "{file}");
            assert!(file.contains(&format!("held_key = \"{text}\"")), "{file}");
            let loaded = load(&dir.file());
            assert_eq!(loaded.settings, settings);
            assert_eq!(loaded.problem, None);
        }
    }

    #[test]
    fn a_missing_or_bad_held_key_falls_back_to_the_default_buttons() {
        let dir = TempDir::new("held-key-bad");
        for held in ["", "held_key = 5\n", "held_key = \"Nope\"\n"] {
            write(&dir.file(), &format!("buttons = \"key\"\n{held}"));
            let loaded = load(&dir.file());
            assert_eq!(loaded.settings.buttons(), ClickButtons::Both);
            let problem = loaded.problem.unwrap();
            assert!(problem.contains("buttons"), "{problem:?}");
        }
    }

    #[test]
    fn a_hotkey_that_needs_the_held_key_is_dropped_with_a_reason() {
        let dir = TempDir::new("held-key-conflict");
        for (held, name) in [(Key::E, "E"), (Key::LeftCtrl, "Left Ctrl")] {
            write(
                &dir.file(),
                &format!("buttons = \"key\"\nheld_key = \"{name}\"\nhotkey = \"Ctrl+E\"\n"),
            );
            let loaded = load(&dir.file());
            assert_eq!(loaded.settings.hotkey(), None);
            assert_eq!(
                loaded.settings.buttons().key(),
                Some(key(Modifiers::default(), held))
            );
            assert!(loaded.problem.unwrap().contains("held_key"));
        }
    }

    #[test]
    fn a_file_that_is_not_toml_is_not_a_first_run() {
        let dir = TempDir::new("garbage-not-first");
        write(&dir.file(), "[[[");
        assert!(!load(&dir.file()).first_run);
    }

    #[test]
    fn the_file_is_readable_toml() {
        let dir = TempDir::new("format");
        save(&dir.file(), &custom(), true).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        for line in [
            "cps = 37",
            "activation_delay_ms = 600",
            "jitter = true",
            "buttons = \"right\"",
            "hotkey = \"Shift+Win+K\"",
            "enable_on_startup = true",
            "apps = [\"Game.exe\", \"éditeur.exe\"]",
        ] {
            assert!(text.contains(line), "{line:?} missing from:\n{text}");
        }
    }

    #[test]
    fn a_file_that_is_not_toml_gives_the_defaults_with_a_reason() {
        let dir = TempDir::new("garbage");
        write(&dir.file(), "cps = = 3\n[[[");
        let loaded = load(&dir.file());
        assert_eq!(loaded.settings, Settings::default());
        assert!(loaded.problem.unwrap().contains("not valid TOML"));
    }

    #[test]
    fn a_value_of_the_wrong_type_falls_back_alone() {
        let dir = TempDir::new("wrong-type");
        write(
            &dir.file(),
            "cps = \"fast\"\nactivation_delay_ms = 600\njitter = 1\nbuttons = 2\nhotkey = 8\n",
        );
        let loaded = load(&dir.file());
        let d = Settings::default();
        assert_eq!(
            loaded.settings,
            Settings::new(
                d.cps(),
                Duration::from_millis(600),
                d.jitter(),
                d.buttons(),
                d.hotkey()
            )
            .unwrap()
        );
        let problem = loaded.problem.unwrap();
        for name in ["cps", "jitter", "buttons", "hotkey"] {
            assert!(problem.contains(name), "{name} not named in {problem:?}");
        }
    }

    #[test]
    fn a_negative_value_falls_back_alone() {
        let dir = TempDir::new("negative");
        write(&dir.file(), "cps = -1\nactivation_delay_ms = 600\n");
        let loaded = load(&dir.file());
        assert_eq!(loaded.settings.cps(), Settings::default().cps());
        assert_eq!(
            loaded.settings.activation_delay(),
            Duration::from_millis(600)
        );
        assert!(
            loaded
                .problem
                .unwrap()
                .contains("cps must be 1–100, got -1")
        );
    }

    #[test]
    fn each_bad_value_falls_back_alone() {
        let dir = TempDir::new("partial");
        write(
            &dir.file(),
            "cps = 101\nactivation_delay_ms = 600\nbuttons = \"middle\"\nhotkey = \"Ctrl+Nope\"\n",
        );
        let loaded = load(&dir.file());
        let d = Settings::default();
        assert_eq!(
            loaded.settings,
            Settings::new(
                d.cps(),
                Duration::from_millis(600),
                d.jitter(),
                d.buttons(),
                d.hotkey()
            )
            .unwrap()
        );
        let problem = loaded.problem.unwrap();
        for name in ["cps", "buttons", "hotkey"] {
            assert!(problem.contains(name), "{name} not named in {problem:?}");
        }
        assert!(!problem.contains("activation_delay_ms"), "{problem:?}");
    }

    #[test]
    fn missing_values_take_their_defaults_and_unknown_ones_are_ignored() {
        let dir = TempDir::new("sparse");
        write(&dir.file(), "cps = 20\ncolour = \"red\"\n");
        let d = Settings::default();
        assert_eq!(
            load(&dir.file()),
            Loaded {
                settings: Settings::new(20, d.activation_delay(), d.jitter(), d.buttons(), None)
                    .unwrap(),
                enable_on_startup: false,
                first_run: false,
                problem: None
            }
        );
    }

    #[test]
    fn range_ends_are_accepted() {
        let dir = TempDir::new("ends");
        write(&dir.file(), "cps = 100\nactivation_delay_ms = 50\n");
        let loaded = load(&dir.file());
        assert_eq!(loaded.problem, None);
        assert_eq!(
            (loaded.settings.cps(), loaded.settings.activation_delay()),
            (100, Duration::from_millis(50))
        );
    }

    #[test]
    fn a_file_without_apps_loads_with_none_quietly() {
        let dir = TempDir::new("apps-missing");
        write(&dir.file(), "cps = 20\n");
        let loaded = load(&dir.file());
        assert!(loaded.settings.apps().is_empty());
        assert_eq!(loaded.problem, None);
    }

    #[test]
    fn apps_that_are_not_a_list_load_as_none_with_a_reason() {
        let dir = TempDir::new("apps-not-a-list");
        write(&dir.file(), "cps = 20\napps = \"app.exe\"\n");
        let loaded = load(&dir.file());
        assert!(loaded.settings.apps().is_empty());
        assert_eq!(loaded.settings.cps(), 20);
        let problem = loaded.problem.unwrap();
        assert!(problem.contains("apps must be a list"), "{problem:?}");
    }

    #[test]
    fn a_bad_app_entry_is_left_out_alone_with_a_reason() {
        let dir = TempDir::new("apps-bad-entry");
        write(
            &dir.file(),
            "cps = 101\napps = [\"a.exe\", 3, \"\", \"C:\\\\Games\\\\b.exe\", \"A.EXE\", \"b.exe\"]\n",
        );
        let loaded = load(&dir.file());
        assert_eq!(loaded.settings.apps(), &apps(&["a.exe", "b.exe"]));
        let problem = loaded.problem.unwrap();
        for part in [
            "cps must be 1–100",
            "an entry must be text, got 3",
            "can't be empty",
            "C:\\Games\\b.exe",
        ] {
            assert!(problem.contains(part), "{part:?} not in {problem:?}");
        }
    }
}
