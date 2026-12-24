//! The bump pull request after a release: the version `main` moves to, and that version written into `Cargo.toml`,
//! `Cargo.lock` and the README's pins. A virtual workspace moves its `workspace.package.version`, its internal path
//! dependency pins and every own `Cargo.lock` entry together. When the root is a package, the `Cargo.lock` entries of the
//! crates that share its version move with it. No git, no files.
//!
//! Versions are read from the parsed TOML. The text is edited only on the version's own line, and every edit is then
//! checked as [`crate::scope`] checks a bump pull request: what it can't write as a bump is an error.

use std::collections::{BTreeMap, BTreeSet};

use semver::Version;
use toml::Value;

use crate::{Error, manifest, scope};

/// The version `main` moves to after `released` is out: the higher of `main`'s and the next patch of `released`, so a
/// version that `main` raised after the release is kept. It is never `released` or below it.
///
/// # Errors
///
/// When `released` isn't an X.Y.Z version, or its patch can't go up.
pub fn next_version(main: &Version, released: &Version) -> Result<Version, Error> {
    if !scope::is_release(&released.to_string()) {
        return Err(Error(format!("only X.Y.Z releases are bumped, not {released}: raise main's version by hand")));
    }
    let patch = released.patch.checked_add(1).ok_or_else(|| Error(format!("{released}'s patch can't go up")))?;
    Ok(main.clone().max(Version::new(released.major, released.minor, patch)))
}

/// Where the value of a `key = "<value>"` line is, without its quotes; `None` for any other line.
fn value_range(line: &str, key: &str) -> Option<std::ops::Range<usize>> {
    let rest = line.trim_start().strip_prefix(key)?;
    let rest = rest.trim_start().strip_prefix('=')?.trim_start();
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let start = line.len() - rest.len() + 1;
    Some(start..start + line[start..].find(quote)?)
}

/// Replaces a `key = "<value>"` line's value with `new`, keeping its quotes, spacing and comment. With `only`, only a
/// line whose value is exactly that.
fn set_value(line: &str, key: &str, only: Option<&str>, new: &str) -> Option<String> {
    let value = value_range(line, key)?;
    if only.is_some_and(|only| only != &line[value.clone()]) {
        return None;
    }
    Some([&line[..value.start], new, &line[value.end..]].concat())
}

/// The name of a `[header]` line, with the spaces around its dots dropped; `None` for any other line.
fn header(line: &str) -> Option<String> {
    let inner = line.trim_start().strip_prefix('[')?;
    let inner = inner.strip_prefix('[').unwrap_or(inner);
    let name = &inner[..inner.find(']')?];
    Some(name.split('.').map(str::trim).collect::<Vec<_>>().join("."))
}

/// The key before `=` on an inline-table line under `[workspace.dependencies]`, unquoted; `None` for any other line.
fn line_key(line: &str) -> Option<String> {
    if line.trim_start().starts_with('#') {
        return None;
    }
    let (key, _) = line.split_once('=')?;
    let key = key.trim();
    if key.is_empty() || key.contains(['[', ']', '{', '}']) || key.chars().any(char::is_whitespace) {
        return None;
    }
    Some(key.trim_matches(['"', '\'']).to_owned())
}

/// `line` with the quoted value of its `version` key replaced by `new`, when that value is `old`.
fn replace_version_literal(line: &str, old: &str, new: &str) -> Option<String> {
    let range = scope::version_literal_range(line)?;
    let quote = line.as_bytes()[range.start] as char;
    if &line[range.start + 1..range.end - 1] != old {
        return None;
    }
    Some(format!("{}{quote}{new}{quote}{}", &line[..range.start], &line[range.end..]))
}

/// The new requirement for an internal path dependency pinned at `pin`, keeping an exact `=` pin exact (and a plain
/// version plain).
fn bumped_requirement(pin: &str, version: &Version) -> Option<String> {
    if pin.starts_with('=') {
        Some(format!("={version}"))
    } else if pin.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        Some(version.to_string())
    } else {
        None
    }
}

/// `Cargo.toml` with its version, `workspace.package.version` or `package.version`, set to `version`, and every
/// internal path dependency's pin in `[workspace.dependencies]` raised to it, keeping an exact `=` pin exact.
///
/// # Errors
///
/// When the manifest can't be read, its version isn't written as `version = "X.Y.Z"` on a line of its own in
/// `[workspace.package]` or `[package]`, an internal pin's style can't be kept, or the result would be more than a
/// bump.
pub fn manifest(text: &str, version: &Version) -> Result<String, Error> {
    let current = manifest::version(text)?;
    if current == *version {
        return Ok(text.to_owned());
    }
    let (current, new) = (current.to_string(), version.to_string());
    let mut pin_map = BTreeMap::new();
    for (name, pin) in manifest::pins(text)? {
        let Some(new_pin) = bumped_requirement(&pin, version) else {
            return Err(Error(format!("can't move Cargo.toml's pin {name} = {pin} to {version}, keeping its style")));
        };
        pin_map.insert(name, (pin, new_pin));
    }
    let mut table = None;
    let mut out = String::with_capacity(text.len() + 8);
    for line in text.split_inclusive('\n') {
        let mut edited = None;
        if let Some(name) = header(line) {
            table = Some(name);
        } else if let Some(current_table) = table.as_deref() {
            if matches!(current_table, "package" | "workspace.package") {
                edited = set_value(line, "version", Some(&current), &new);
            } else if current_table == "workspace.dependencies" {
                if let Some(key) = line_key(line)
                    && let Some((old_pin, new_pin)) = pin_map.get(&key)
                {
                    edited = replace_version_literal(line, old_pin, new_pin);
                }
            } else if let Some(dep) = current_table.strip_prefix("workspace.dependencies.")
                && let Some((old_pin, new_pin)) = pin_map.get(dep)
            {
                edited = set_value(line, "version", Some(old_pin), new_pin);
            }
        }
        out.push_str(edited.as_deref().unwrap_or(line));
    }
    if manifest::version(&out).ok().as_ref() != Some(version) || !scope::manifest_ok(text, &out) {
        return Err(Error(format!("can't move Cargo.toml's version from {current} to {new} on its own line")));
    }
    Ok(out)
}

/// `Cargo.toml` with its version (`workspace.package.version` or `package.version`) set to `version`, and every
/// internal path dependency in `[workspace.dependencies]` pinned to exactly `=<version>` (crates.io resolves a
/// published crate's siblings by that pin). Unlike [`manifest()`], `version` may be a prerelease: this is the
/// version a release PR sets, before anything is released.
///
/// # Errors
///
/// When the manifest can't be read, a version can't be written on its own line, or a path dependency has no
/// `version` pin to raise.
pub fn set_version(text: &str, version: &Version) -> Result<String, Error> {
    let parsed = manifest::parse_at_most(text, usize::MAX)?;
    let exact = format!("={version}");
    let internal = internal_dependencies(&parsed);
    let mut table = None;
    let mut out = String::with_capacity(text.len() + 8);
    for line in text.split_inclusive('\n') {
        let mut edited = None;
        if let Some(name) = header(line) {
            table = Some(name);
        } else if let Some(current) = table.as_deref() {
            if matches!(current, "package" | "workspace.package") {
                if line.split_once('=').is_some_and(|(key, _)| key.trim() == "version") {
                    edited = set_value(line, "version", None, &version.to_string());
                }
            } else if current == "workspace.dependencies" {
                if let Some(key) = line_key(line)
                    && let Some(pin) = internal.get(&key)
                {
                    edited = pin
                        .as_deref()
                        .and_then(|pin| replace_version_literal(line, pin, &exact))
                        .or_else(|| replace_version_literal(line, "", &exact).filter(|_| pin.is_none()));
                }
            } else if let Some(dep) = current.strip_prefix("workspace.dependencies.")
                && internal.contains_key(dep)
            {
                edited = set_value(line, "version", None, &exact);
            }
        }
        out.push_str(edited.as_deref().unwrap_or(line));
    }
    let problems = version_problems(&out, version);
    if !problems.is_empty() {
        return Err(Error(problems.join("\n")));
    }
    Ok(out)
}

/// The internal path dependencies of a parsed manifest, by name: their `version` requirement, `None` when they
/// have none.
fn internal_dependencies(table: &toml::Table) -> BTreeMap<String, Option<String>> {
    let mut internal = BTreeMap::new();
    if let Some(deps) = table.get("workspace").and_then(|w| w.get("dependencies")).and_then(Value::as_table) {
        for (name, dep) in deps {
            if dep.get("path").is_some() {
                internal.insert(name.clone(), dep.get("version").and_then(Value::as_str).map(str::to_owned));
            }
        }
    }
    internal
}

/// Every way `text` disagrees with `version`, as `set-version` checks its own work: the workspace (or package)
/// version, and each internal path dependency's exact `=<version>` pin.
pub fn version_problems(text: &str, version: &Version) -> Vec<String> {
    let mut problems = Vec::new();
    match manifest::version(text) {
        Ok(found) if found == *version => {}
        Ok(found) => problems.push(format!("Cargo.toml has version {found}, not {version}")),
        Err(e) => problems.push(format!("Cargo.toml: {e}")),
    }
    let exact = format!("={version}");
    match manifest::parse_at_most(text, usize::MAX) {
        Ok(table) => {
            for (name, pin) in internal_dependencies(&table) {
                if pin.as_deref() != Some(exact.as_str()) {
                    let got = pin.as_deref().unwrap_or("none");
                    problems.push(format!("{name}: internal dependency needs version = \"{exact}\" (got {got:?})"));
                }
            }
        }
        Err(e) => problems.push(format!("Cargo.toml: {e}")),
    }
    problems
}

/// `Cargo.lock` with the version of `name`'s own entry (no `source`) set to `version`: [`shared_lockfile`] for a package
/// whose version no other crate shares.
///
/// # Errors
///
/// As [`shared_lockfile`].
pub fn lockfile(text: &str, name: &str, version: &Version) -> Result<String, Error> {
    shared_lockfile(text, &[name.to_owned()], version)
}

/// `Cargo.lock` with the versions of the own entries (no `source`) of `names`, the crates that share the root's version
/// ([`members::sharing`](crate::members::sharing)), set to `version`. Every other entry stays as it is.
///
/// # Errors
///
/// When the lock file can't be read, has no one entry of a name's own, has another package of a name that moves (then
/// the version is also written where others depend on it), or the result would be more than a bump.
pub fn shared_lockfile(text: &str, names: &[String], version: &Version) -> Result<String, Error> {
    let names: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let new = version.to_string();
    let mut before = manifest::parse_at_most(text, scope::MAX_LOCK_BYTES)?;
    let old_versions = pop_versions(&mut before, &names)?;
    let is_new = |v: &Option<Value>| v.as_ref().and_then(Value::as_str) == Some(new.as_str());
    if old_versions.values().all(is_new) {
        return Ok(text.to_owned());
    }
    for package in before.get("package").and_then(Value::as_array).into_iter().flatten() {
        if package.get("source").is_some()
            && let Some(name) = package.get("name").and_then(Value::as_str)
            && old_versions.get(name).is_some_and(|v| !is_new(v))
        {
            return Err(Error(format!(
                "Cargo.lock has another package named {name}, so {name}'s version isn't only on its own line: move it with `cargo update --workspace`"
            )));
        }
    }
    // Each `[[package]]` entry, then its lines: edit the version line of those with one of the names and no source.
    let mut out = String::with_capacity(text.len() + 8);
    let mut entry: Vec<&str> = Vec::new();
    let flush = |entry: &mut Vec<&str>, out: &mut String| {
        let own = entry.iter().any(|l| value_range(l, "name").is_some_and(|name| names.contains(&l[name])))
            && !entry.iter().any(|l| l.trim_start().starts_with("source"));
        let mut done = false;
        for line in entry.drain(..) {
            match set_value(line, "version", None, &new).filter(|_| own && !done) {
                Some(edited) => {
                    out.push_str(&edited);
                    done = true;
                }
                None => out.push_str(line),
            }
        }
    };
    for line in text.split_inclusive('\n') {
        if header(line).is_some() {
            flush(&mut entry, &mut out);
        }
        entry.push(line);
    }
    flush(&mut entry, &mut out);
    let mut after = manifest::parse_at_most(&out, scope::MAX_LOCK_BYTES)?;
    let new_versions = pop_versions(&mut after, &names)?;
    if let Some((name, _)) = new_versions.iter().find(|(name, v)| !is_new(v) || !scope::went_up(old_versions[*name].as_ref(), v.as_ref())) {
        return Err(Error(format!("can't move {name}'s version in Cargo.lock up to {new} on its own line")));
    }
    if before != after || !scope::only_version_lines(text, &out) {
        return Err(Error(format!("can't move the version in Cargo.lock to {new} and nothing else")));
    }
    Ok(out)
}

/// Removes the versions of the own entries (no `source`) of `names` and returns them by name.
fn pop_versions(lock: &mut toml::Table, names: &BTreeSet<&str>) -> Result<BTreeMap<String, Option<Value>>, Error> {
    let mut versions = BTreeMap::new();
    let packages = lock.get_mut("package").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_table_mut);
    for package in packages.filter(|p| !p.contains_key("source")) {
        if let Some(name) = package.get("name").and_then(Value::as_str).filter(|name| names.contains(name)).map(str::to_owned) {
            let version = package.remove("version");
            if versions.insert(name.clone(), version).is_some() {
                return Err(Error(format!("Cargo.lock has more than one entry of {name}'s own")));
            }
        }
    }
    match names.iter().find(|name| !versions.contains_key(**name)) {
        Some(name) => Err(Error(format!("Cargo.lock has no entry of {name}'s own"))),
        None => Ok(versions),
    }
}

/// The names of the workspace's own crates in `Cargo.lock`: every `[[package]]` entry with no `source`.
///
/// # Errors
///
/// When the lock file can't be read or has no `[[package]]` entries.
pub fn own_names(text: &str) -> Result<Vec<String>, Error> {
    let lock = manifest::parse_at_most(text, scope::MAX_LOCK_BYTES)?;
    let packages = lock.get("package").and_then(Value::as_array).ok_or_else(|| Error("Cargo.lock has no packages".into()))?;
    let mut names: Vec<String> = Vec::new();
    for package in packages.iter().filter_map(Value::as_table) {
        if !package.contains_key("source")
            && let Some(name) = package.get("name").and_then(Value::as_str)
            && !names.iter().any(|n| n == name)
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// `Cargo.lock` with every no-source `[[package]]` entry's version (a virtual workspace's own crates) set to
/// `version`.
///
/// # Errors
///
/// When the lock file can't be read, has no own entry, an own entry's version isn't on its own line, or the result
/// would be more than a bump.
pub fn workspace_lockfile(text: &str, version: &Version) -> Result<String, Error> {
    let own_versions = |text: &str| -> Result<BTreeMap<String, String>, Error> {
        let lock = manifest::parse_at_most(text, scope::MAX_LOCK_BYTES)?;
        let packages = lock.get("package").and_then(Value::as_array).ok_or_else(|| Error("Cargo.lock has no packages".into()))?;
        let mut own = BTreeMap::new();
        for package in packages.iter().filter_map(Value::as_table) {
            if package.contains_key("source") {
                continue;
            }
            let name =
                package.get("name").and_then(Value::as_str).ok_or_else(|| Error("Cargo.lock has an own entry without a name".into()))?;
            let entry_version = package
                .get("version")
                .and_then(Value::as_str)
                .ok_or_else(|| Error(format!("Cargo.lock's own entry {name} has no version")))?;
            if own.insert(name.to_owned(), entry_version.to_owned()).is_some() {
                return Err(Error(format!("Cargo.lock has more than one own entry of {name}")));
            }
        }
        if own.is_empty() {
            return Err(Error("Cargo.lock has no entries of the workspace's own".into()));
        }
        Ok(own)
    };
    let new = version.to_string();
    if own_versions(text)?.values().all(|v| v == &new) {
        return Ok(text.to_owned());
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut entry: Vec<&str> = Vec::new();
    let flush = |entry: &mut Vec<&str>, out: &mut String| {
        let own = entry.iter().any(|l| set_value(l, "name", None, "name").is_some())
            && !entry.iter().any(|l| l.trim_start().starts_with("source"));
        let mut done = false;
        for line in entry.drain(..) {
            match set_value(line, "version", None, &new).filter(|_| own && !done) {
                Some(edited) => {
                    out.push_str(&edited);
                    done = true;
                }
                None => out.push_str(line),
            }
        }
    };
    for line in text.split_inclusive('\n') {
        if header(line).is_some() {
            flush(&mut entry, &mut out);
        }
        entry.push(line);
    }
    flush(&mut entry, &mut out);
    let before = own_versions(text)?;
    let after = own_versions(&out)?;
    if after.len() != before.len()
        || !after.iter().all(|(name, v)| v == &new && before.contains_key(name))
        || !scope::workspace_lock_ok(text, &out)
    {
        return Err(Error(format!("can't move the workspace's versions in Cargo.lock to {new} on their own lines")));
    }
    Ok(out)
}

/// The README with every `name@X.Y.Z` pin below `version`, the one just released, set to it. A pin that is already at
/// or above it stays: an older release's bump, written after a newer one's merged, never lowers one.
///
/// # Errors
///
/// When the result would be more than a bump, such as when `version` isn't X.Y.Z.
pub fn readme(text: &str, name: &str, version: &Version) -> Result<String, Error> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for pin in scope::pins(text, name) {
        out.push_str(&text[last..pin.start]);
        let old = &text[pin.clone()];
        match Version::parse(old) {
            Ok(old) if old < *version => out.push_str(&version.to_string()),
            _ => out.push_str(old),
        }
        last = pin.end;
    }
    out.push_str(&text[last..]);
    if !scope::readme_ok(text, &out, name) {
        return Err(Error(format!("can't move the README's {name} pins up to {version}")));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::{Change, why_not};

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    const MANIFEST: &str = "[package]\nname = \"my-tool\"\nversion = \"{}\"   # the version\nedition = \"2024\"\n\n[dependencies]\nclap = { version = \"4\" }\n";
    const LOCK: &str = "version = 4\n\n[[package]]\nname = \"clap\"\nversion = \"4.5.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"my-tool\"\nversion = \"{}\"\ndependencies = [\n \"clap\",\n]\n";

    #[test]
    fn the_next_version_keeps_a_raise_on_main() {
        assert_eq!(next_version(&v("0.4.0"), &v("0.4.0")).unwrap(), v("0.4.1"));
        assert_eq!(next_version(&v("0.5.0"), &v("0.4.0")).unwrap(), v("0.5.0"), "a pull request raised main after C");
        assert_eq!(next_version(&v("0.4.1"), &v("0.4.0")).unwrap(), v("0.4.1"));
        assert_eq!(next_version(&v("0.3.0"), &v("0.4.0")).unwrap(), v("0.4.1"));
        assert_eq!(next_version(&v("0.4.1-rc.1"), &v("0.4.0")).unwrap(), v("0.4.1"));
        for released in ["0.4.0-rc.1", "0.4.0+build"] {
            assert!(next_version(&v("0.4.0"), &v(released)).is_err(), "{released}");
        }
        assert!(next_version(&v("0.4.0"), &Version::new(0, 4, u64::MAX)).is_err());
    }

    #[test]
    fn a_manifest_moves_only_its_version_line() {
        let old = MANIFEST.replace("{}", "0.4.0");
        assert_eq!(manifest(&old, &v("0.4.1")).unwrap(), MANIFEST.replace("{}", "0.4.1"));
        assert_eq!(manifest(&old, &v("0.4.0")).unwrap(), old, "already there");
        let workspace = "[workspace]\nmembers = [\".\"]\n[ workspace . package ]\nversion = '0.4.0'\n[package]\nname = \"a\"\nversion.workspace = true\n";
        assert_eq!(manifest(workspace, &v("1.0.0")).unwrap(), workspace.replace("'0.4.0'", "'1.0.0'"));
        // Both written out and equal: both move.
        let both = "[workspace.package]\nversion = \"0.4.0\"\n[package]\nname = \"a\"\nversion = \"0.4.0\"\n";
        assert_eq!(manifest(both, &v("0.4.1")).unwrap(), both.replace("0.4.0", "0.4.1"));
    }

    #[test]
    fn a_version_that_isnt_on_a_line_of_its_own_is_an_error() {
        for text in [
            "package = { name = \"a\", version = \"0.4.0\" }\n",
            "[package]\nname = \"a\"\nversion = \"\"\"0.4.0\"\"\"\n",
            "[package]\nname = \"a\"\n  [dependencies.serde]\nversion = \"0.4.0\"\n",
        ] {
            assert!(manifest(text, &v("0.4.1")).is_err(), "{text}");
        }
        // Read from the parsed TOML: a version line outside [package] is never taken for it.
        let tricky = "[package]\nname = \"a\"\nversion = \"0.4.0\"\n[dependencies.b]\nversion = \"0.4.0\"\n";
        assert_eq!(manifest(tricky, &v("0.4.1")).unwrap(), tricky.replacen("0.4.0", "0.4.1", 1));
    }

    #[test]
    fn the_lock_file_moves_only_its_own_entry() {
        let old = LOCK.replace("{}", "0.4.0");
        assert_eq!(lockfile(&old, "my-tool", &v("0.4.1")).unwrap(), LOCK.replace("{}", "0.4.1"));
        assert_eq!(lockfile(&old, "my-tool", &v("0.4.0")).unwrap(), old);
        assert!(lockfile(&old, "clap", &v("4.6.0")).is_err(), "not its own: it has a source");
        assert!(lockfile(&old, "other", &v("0.4.1")).is_err());
        let twice = format!("{old}\n[[package]]\nname = \"my-tool\"\nversion = \"0.1.0\"\n");
        assert!(lockfile(&twice, "my-tool", &v("0.4.1")).is_err());
    }

    #[test]
    fn a_shared_version_moves_in_the_entries_named_and_no_other() {
        let lock = |a: &str, b: &str| {
            format!(
                "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"{a}\"\ndependencies = [\n \"b\",\n]\n\n[[package]]\nname = \"b\"\nversion = \"{b}\"\n\n[[package]]\nname = \"c\"\nversion = \"0.4.0\"\n\n[[package]]\nname = \"serde\"\nversion = \"0.4.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
            )
        };
        let names = ["a".to_owned(), "b".to_owned()];
        let shared = |text: &str, version: &str| shared_lockfile(text, &names, &v(version)).map_err(|e| e.to_string());
        assert_eq!(shared(&lock("0.4.0", "0.4.0"), "0.4.1").unwrap(), lock("0.4.1", "0.4.1"));
        assert_eq!(shared(&lock("0.4.1", "0.4.0"), "0.4.1").unwrap(), lock("0.4.1", "0.4.1"), "one was left behind");
        assert_eq!(shared_lockfile(&lock("0.4.0", "0.4.0"), &[], &v("0.4.1")).unwrap(), lock("0.4.0", "0.4.0"));
        assert_eq!(
            shared(&lock("0.4.0", "0.5.0"), "0.4.1").unwrap_err(),
            "can't move b's version in Cargo.lock up to 0.4.1 on its own line"
        );
        let without = lock("0.4.0", "0.4.0").replace("name = \"b\"", "name = \"x\"");
        assert_eq!(shared(&without, "0.4.1").unwrap_err(), "Cargo.lock has no entry of b's own");
        // With two packages of one name, others depend on `b 0.4.0`: that would be left behind.
        let published = lock("0.4.0", "0.4.0").replace(" \"b\",", " \"b 0.4.0\",").replace("name = \"serde\"", "name = \"b\"");
        let why = shared(&published, "0.4.1").unwrap_err();
        assert!(why.starts_with("Cargo.lock has another package named b"), "{why}");
    }

    const WORKSPACE_MANIFEST: &str = "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"{}\"\nedition = \"2024\"\n\n[workspace.dependencies]\nalpha = { path = \"crates/alpha\", version = \"={}\" }\nbeta = { path = \"crates/beta\", version = \"={}\" }\nserde = { version = \"1\" }\n\n[workspace.lints.rust]\nunsafe_code = \"forbid\"\n";
    const WORKSPACE_LOCK: &str = "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"alpha\"\nversion = \"{}\"\n\n[[package]]\nname = \"beta\"\nversion = \"{}\"\n";

    fn workspace_fill(template: &str, version: &str) -> String {
        template.replace("{}", version)
    }

    #[test]
    fn a_virtual_workspace_moves_its_version_and_internal_pins_together() {
        let old = workspace_fill(WORKSPACE_MANIFEST, "0.2.0");
        let new = workspace_fill(WORKSPACE_MANIFEST, "0.2.1");
        assert_eq!(manifest(&old, &v("0.2.1")).unwrap(), new);
        assert!(scope::manifest_ok(&old, &new));
        // A plain pin stays plain; a table of its own is moved on its version line.
        let plain = old.replace("version = \"=0.2.0\"", "version = \"0.2.0\"");
        let plain_new = plain.replace("0.2.0", "0.2.1");
        assert_eq!(manifest(&plain, &v("0.2.1")).unwrap(), plain_new);
        let table = "[workspace]\n[workspace.package]\nversion = \"0.2.0\"\n[workspace.dependencies.alpha]\npath = \"crates/alpha\"\nversion = \"=0.2.0\"\n";
        let moved = manifest(table, &v("0.2.1")).unwrap();
        assert!(moved.contains("version = \"=0.2.1\""), "{moved}");
        assert!(scope::manifest_ok(table, &moved));
        // An unrelated dependency's version is not moved, even with the same string.
        let other = "[workspace]\n[workspace.package]\nversion = \"0.2.0\"\n[workspace.dependencies]\nalpha = { path = \"a\", version = \"=0.2.0\" }\nserde = { version = \"0.2.0\" }\n";
        let moved = manifest(other, &v("0.2.1")).unwrap();
        assert!(moved.contains("alpha = { path = \"a\", version = \"=0.2.1\" }"), "{moved}");
        assert!(moved.contains("serde = { version = \"0.2.0\" }"), "{moved}");
        assert!(scope::manifest_ok(other, &moved));
        // An unsupported pin style is refused rather than rewritten.
        let weird = other.replace("\"=0.2.0\"", "\"^0.2.0\"");
        assert!(manifest(&weird, &v("0.2.1")).is_err());
    }

    #[test]
    fn a_workspace_lockfile_moves_every_own_entry() {
        let old = WORKSPACE_LOCK.replace("{}", "0.2.0");
        let new = WORKSPACE_LOCK.replace("{}", "0.2.1");
        assert_eq!(workspace_lockfile(&old, &v("0.2.1")).unwrap(), new);
        assert_eq!(own_names(&old).unwrap(), ["alpha", "beta"]);
        assert_eq!(workspace_lockfile(&new, &v("0.2.1")).unwrap(), new, "already there");
        assert!(scope::workspace_lock_ok(&old, &new));
        assert!(
            !scope::workspace_lock_ok(&old, &new.replace("alpha\"\nversion = \"0.2.1", "alpha\"\nversion = \"0.2.0")),
            "one own entry left behind"
        );
        assert!(workspace_lockfile("version = 4\n", &v("0.2.1")).is_err(), "no own entry");
        let registry = "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        assert!(workspace_lockfile(registry, &v("0.2.1")).is_err());
        assert_eq!(own_names(registry).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn the_readme_pins_the_release() {
        let text = "cargo binstall my-tool@0.3.0\n`my-tool@0.3.0`, other-my-tool@0.1.0, my-tool@0.3.0-rc.1\n";
        assert_eq!(
            readme(text, "my-tool", &v("0.4.0")).unwrap(),
            "cargo binstall my-tool@0.4.0\n`my-tool@0.4.0`, other-my-tool@0.1.0, my-tool@0.3.0-rc.1\n"
        );
    }

    /// An older release's bump, written again after a newer one's merged: tinkworks/release-plan#48.
    #[test]
    fn a_readme_pin_never_goes_down() {
        let text = "cargo binstall my-tool@0.5.0\nmy-tool@0.3.0 and my-tool@0.4.0\n";
        assert_eq!(readme(text, "my-tool", &v("0.4.0")).unwrap(), "cargo binstall my-tool@0.5.0\nmy-tool@0.4.0 and my-tool@0.4.0\n");
        assert_eq!(readme(text, "my-tool", &v("0.3.0")).unwrap(), text);
        // A pin that isn't a version semver reads stays as it is.
        assert_eq!(readme("my-tool@01.0.0\n", "my-tool", &v("0.4.0")).unwrap(), "my-tool@01.0.0\n");
    }

    #[test]
    fn a_readme_edit_that_isnt_a_bump_is_an_error() {
        assert!(readme("cargo binstall my-tool@0.3.0\n", "my-tool", &v("0.4.0-rc.1")).is_err());
        assert!(readme("cargo binstall my-tool@0.3.0\n", "my-tool", &v("0.4.0+build")).is_err());
    }

    /// The bump's result is above both inputs and never the release, README pins never go down, and the files it writes
    /// pass `scope`.
    #[test]
    fn a_bump_is_above_both_and_passes_scope() {
        let mut rng = crate::model::Rng::new(7);
        for _ in 0..2000 {
            let mut version = || Version::new(rng.below(4), rng.below(6), rng.below(6));
            let (main, released) = (version(), version());
            let next = next_version(&main, &released).unwrap();
            assert!(next >= main && next > released, "{main} {released} -> {next}");
            assert_ne!(next, released);

            let old = [MANIFEST.replace("{}", &main.to_string()), LOCK.replace("{}", &main.to_string())];
            let pinned = version();
            let pin = format!("cargo install my-tool@{pinned}\n");
            let new = [manifest(&old[0], &next).unwrap(), lockfile(&old[1], "my-tool", &next).unwrap()];
            let new_pin = readme(&pin, "my-tool", &released).unwrap();
            assert_eq!(new_pin, format!("cargo install my-tool@{}\n", pinned.clone().max(released.clone())), "pins only go up");
            let mut changes: Vec<Change> = ["Cargo.toml", "Cargo.lock"]
                .iter()
                .zip(old.iter().zip(&new))
                .filter(|(_, (o, n))| o != n)
                .map(|(p, (o, n))| Change {
                    status: 'M',
                    path: (*p).into(),
                    old_mode: "100644".into(),
                    new_mode: "100644".into(),
                    old: o.clone(),
                    new: n.clone(),
                })
                .collect();
            if new_pin != pin {
                changes.push(Change {
                    status: 'M',
                    path: "README.md".into(),
                    old_mode: "100644".into(),
                    new_mode: "100644".into(),
                    old: pin,
                    new: new_pin,
                });
            }
            if !changes.is_empty() {
                assert_eq!(why_not(&changes, Some("my-tool"), None), None, "{main} {released}");
            }
        }
    }
}
