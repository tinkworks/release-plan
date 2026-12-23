//! A desktop app made with Rune: its macOS bundle, and the receipt that says it is ready. No files: the caller writes
//! the bundle, launches the app and reads the receipt.
//!
//! With `RUNE_READY_DIR` set, a Rune app writes `<id>.<pid>` there once its first window is ready, one line of JSON.
//! The id is the bundle's on macOS and the executable's name elsewhere. The file is renamed into place, so it is
//! whole when it is there, and it is removed on a normal exit.

use crate::{Error, Version};

/// The names of a desktop app, each checked to be safe in a path and in Info.plist.
#[derive(Clone, Copy, Debug)]
pub struct App<'a> {
    name: &'a str,
    bundle_id: &'a str,
    executable: &'a str,
}

impl<'a> App<'a> {
    /// The app `name`, whose bundle runs `executable`. The error says which name can't be used.
    pub fn new(name: &'a str, bundle_id: &'a str, executable: &'a str) -> Result<Self, Error> {
        for (what, value) in [("app name", name), ("executable", executable)] {
            let fits = |c: char| c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_');
            if value.is_empty() || value.starts_with(['.', '-', ' ']) || value.ends_with(' ') || !value.chars().all(fits) {
                return Err(Error(format!(
                    "the {what} {value:?} isn't letters, digits, spaces and . - _, starting with a letter or digit"
                )));
            }
        }
        let part = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !bundle_id.contains('.') || !bundle_id.split('.').all(part) {
            return Err(Error(format!(
                "the bundle id {bundle_id:?} isn't like com.example.app: ASCII letters, digits and -, in parts with a . between"
            )));
        }
        Ok(Self { name, bundle_id, executable })
    }

    /// The bundle's identifier.
    pub fn bundle_id(&self) -> &'a str {
        self.bundle_id
    }

    /// The bundle's directory, `<name>.app`.
    pub fn bundle(&self) -> String {
        format!("{}.app", self.name)
    }

    /// The executable in the bundle, `<name>.app/Contents/MacOS/<executable>`.
    pub fn executable(&self) -> String {
        format!("{}/Contents/MacOS/{}", self.bundle(), self.executable)
    }

    /// The bundle's Info.plist. macOS takes only numbers for a version, so a prerelease has its release's. The error
    /// says what is wrong with `min_macos`.
    pub fn info_plist(&self, version: &Version, min_macos: &str) -> Result<String, Error> {
        if !min_macos.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())) {
            return Err(Error(format!("the oldest macOS {min_macos:?} isn't numbers with a . between, like 11.0")));
        }
        let Self { name, bundle_id, executable } = self;
        let short = format!("{}.{}.{}", version.major, version.minor, version.patch);
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>{executable}</string>
  <key>CFBundleIdentifier</key><string>{bundle_id}</string>
  <key>CFBundleName</key><string>{name}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>{short}</string>
  <key>CFBundleVersion</key><string>{short}</string>
  <key>LSMinimumSystemVersion</key><string>{min_macos}</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
"#
        ))
    }
}

/// What a receipt says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ready {
    /// The app's process.
    pub pid: u32,
    /// How long the app took, from its start.
    pub ready_ms: u64,
}

/// Whether a file in `RUNE_READY_DIR` is named as the receipt of the app `id`, and of its process `pid` when that is
/// known. Another app's receipt isn't, nor is the hidden file Rune writes first.
pub fn is_receipt(file: &str, id: &str, pid: Option<u32>) -> bool {
    pid_in(file, id).is_some_and(|named| pid.is_none_or(|pid| pid == named))
}

fn pid_in(file: &str, id: &str) -> Option<u32> {
    file.strip_prefix(id)?.strip_prefix('.')?.parse().ok()
}

/// Reads the receipt `file` of the app `id`. The error says how its text disagrees with its name, or that the app
/// only handed its launch over to a copy that already ran.
pub fn ready(file: &str, id: &str, text: &str) -> Result<Ready, Error> {
    let json: serde_json::Value = serde_json::from_str(text).map_err(|e| Error(format!("the receipt {file} isn't JSON: {e}")))?;
    let pid = pid_in(file, id).filter(|pid| json["pid"].as_u64() == Some(u64::from(*pid)) && json["bundle_id"].as_str() == Some(id));
    let Some(pid) = pid else {
        return Err(Error(format!("the receipt {file} is for process {}, {}", json["pid"], json["bundle_id"])));
    };
    // An older Rune doesn't say the source.
    if json["source"].as_str() == Some("forwarded") {
        return Err(Error(format!("the receipt {file} is from a launch handed over to a copy of the app that already runs")));
    }
    let ready_ms = json["ready_ms"].as_u64().ok_or_else(|| Error(format!("the receipt {file} has no ready_ms")))?;
    Ok(Ready { pid, ready_ms })
}

/// Lavapipe's file among the Vulkan drivers `names`: the one for the target's architecture, or the one that names none.
/// Another architecture's can't be loaded.
pub fn lavapipe<'a>(names: &'a [String], target: &str) -> Option<&'a str> {
    let arch = target.split('-').next()?;
    let find = |want: String| names.iter().find(|name| **name == want).map(String::as_str);
    find(format!("lvp_icd.{arch}.json")).or_else(|| find("lvp_icd.json".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundle_is_named_after_the_app_and_runs_the_executable() {
        let app = App::new("rust-build", "com.example.rust-build.desktop", "rb-desktop").expect("names");
        assert_eq!(app.bundle(), "rust-build.app");
        assert_eq!(app.executable(), "rust-build.app/Contents/MacOS/rb-desktop");
        let plist = app.info_plist(&"0.4.0-rc.1+b2".parse().expect("version"), "11.0").expect("plist");
        for line in [
            "<key>CFBundleExecutable</key><string>rb-desktop</string>",
            "<key>CFBundleIdentifier</key><string>com.example.rust-build.desktop</string>",
            "<key>CFBundleName</key><string>rust-build</string>",
            "<key>CFBundleShortVersionString</key><string>0.4.0</string>",
            "<key>CFBundleVersion</key><string>0.4.0</string>",
            "<key>LSMinimumSystemVersion</key><string>11.0</string>",
        ] {
            assert!(plist.contains(line), "{line} in {plist}");
        }
    }

    #[test]
    fn names_that_leave_the_bundle_or_break_the_plist_are_refused() {
        for name in ["", "../x", "a/b", ".hidden", "-x", "a<b", "a&b", "a\nb", " a", "a "] {
            assert!(App::new(name, "com.example.app", "app").is_err(), "app {name:?}");
            assert!(App::new("App", "com.example.app", name).is_err(), "executable {name:?}");
        }
        for id in ["", "app", "com..app", "com.example.", "com.example/app", "com.ex ample", "com.<b>"] {
            assert!(App::new("App", id, "app").is_err(), "{id:?}");
        }
        let app = App::new("My App_2", "com.example.app", "my.app").expect("names");
        for min in ["", "11.", "eleven", "11.0</string>"] {
            assert!(app.info_plist(&Version::new(1, 0, 0), min).is_err(), "{min:?}");
        }
    }

    #[test]
    fn a_receipt_is_the_apps_own() {
        assert!(is_receipt("com.example.app.12", "com.example.app", None));
        assert!(is_receipt("com.example.app.12", "com.example.app", Some(12)));
        assert!(!is_receipt("com.example.app.12", "com.example.app", Some(13)));
        for other in ["com.example.app", "com.example.app.", "com.example.app.helper.12", "com.example.apps.12", ".com.example.app.12.tmp"]
        {
            assert!(!is_receipt(other, "com.example.app", None), "{other}");
        }
        let text = r#"{"pid":12,"bundle_id":"com.example.app","ready_ms":412,"rune":"0.1.0"}"#;
        assert_eq!(ready("com.example.app.12", "com.example.app", text).expect("a receipt"), Ready { pid: 12, ready_ms: 412 });
        assert!(ready("com.example.app.13", "com.example.app", text).is_err());
        assert!(ready("com.example.app.12", "com.example.app", &text.replace("app\"", "other\"")).is_err());
        assert!(ready("com.example.app.12", "com.example.app", &text.replace("ready_ms", "ms")).is_err());
        assert!(ready("com.example.app.12", "com.example.app", "").is_err());
        let source = |source: &str| text.replace("\"pid\"", &format!("\"source\":\"{source}\",\"pid\""));
        assert!(ready("com.example.app.12", "com.example.app", &source("window")).is_ok());
        assert!(ready("com.example.app.12", "com.example.app", &source("forwarded")).is_err());
    }

    #[test]
    fn lavapipe_is_the_targets_own() {
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let both = names(&["intel_icd.x86_64.json", "lvp_icd.i686.json", "lvp_icd.x86_64.json"]);
        assert_eq!(lavapipe(&both, "x86_64-unknown-linux-gnu"), Some("lvp_icd.x86_64.json"));
        assert_eq!(lavapipe(&both, "i686-unknown-linux-gnu"), Some("lvp_icd.i686.json"));
        assert_eq!(lavapipe(&both, "aarch64-unknown-linux-gnu"), None);
        assert_eq!(lavapipe(&names(&["lvp_icd.json"]), "aarch64-unknown-linux-gnu"), Some("lvp_icd.json"));
        assert_eq!(lavapipe(&names(&["intel_icd.json"]), "x86_64-unknown-linux-gnu"), None);
    }
}
