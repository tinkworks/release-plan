//! Whether a diff only moves versions: the bump pull request after a release, whose CI judges only its own diff. No git,
//! no files.
//!
//! It is only a bump when every change is one of these:
//!
//! - `Cargo.toml`: `package.version` or `workspace.package.version` goes up to an X.Y.Z version, and internal path
//!   dependency pins in `[workspace.dependencies]` go up with it to that version, keeping their exact `=` style. The
//!   file is read as TOML, every other key has to be equal, and the only lines that differ are those versions' own.
//! - `Cargo.lock`: the version of the package's own entry (its name, no `source`) goes up to an X.Y.Z version, on its
//!   own line; in a virtual workspace all its no-source entries go up together; every other entry and key is equal.
//!   [`why_not_shared`] and [`why_not_virtual`] know which crates share the root's version, and want exactly what a bump
//!   writes.
//! - `README.md`: lines that differ only in the package's `name@X.Y.Z` pins (a virtual workspace's own crates' pins),
//!   each going up.
//! - `binary.json`: added or changed to exactly the copy the caller gives, such as the release tag's. Without one, any
//!   change to it is not a bump: a tool can read it to choose what it downloads and runs.
//! - `CHANGELOG.md` and `changelog.d/*.md`: anything.
//!
//! No file may change its mode, and none that is added or changed may be a symbolic link. Anything else, nothing at
//! all included, is not a bump.

use std::collections::{BTreeMap, BTreeSet};

use semver::Version;
use toml::{Table, Value};

use crate::{bump, manifest};

/// A `Cargo.lock` can be larger than a manifest; this is still far above real ones.
pub(crate) const MAX_LOCK_BYTES: usize = 16 << 20;

const SYMLINK: &str = "120000";
const BINARY_JSON: &str = "binary.json";

/// A file the diff changes, as `git diff --raw` lists it.
#[derive(Clone, Debug, Default)]
pub struct Change {
    /// `A`, `M`, `D` or any other status letter git uses, such as `T` for a changed type.
    pub status: char,
    /// From the top of the repository.
    pub path: String,
    /// Such as `100644`; `000000` for a file that is added.
    pub old_mode: String,
    /// Such as `100644`; `000000` for a file that is deleted.
    pub new_mode: String,
    /// The text before. Only that of `Cargo.toml`, `Cargo.lock` and `README.md` is read.
    pub old: String,
    /// The text after. Only that of `Cargo.toml`, `Cargo.lock`, `README.md` and `binary.json` is read.
    pub new: String,
}

/// A virtual workspace, recognized from its `Cargo.toml` change: the names its own crates may be pinned by.
struct Workspace {
    names: Vec<String>,
}

/// `None` if `changes` only move versions, else the first reason they don't. `name` is the package's: without it, a
/// change to `Cargo.lock` or `README.md` is a bump only in a virtual workspace (recognized from the `Cargo.toml`
/// change), whose own crates move together; [`why_not_virtual`] also knows the members that don't. `binary_json` is the
/// text `binary.json` may be added or changed to, such as the release tag's copy: without it, a change to `binary.json`
/// is not a bump.
pub fn why_not(changes: &[Change], name: Option<&str>, binary_json: Option<&str>) -> Option<String> {
    if changes.is_empty() {
        return Some("it changes nothing".into());
    }
    let workspace = if name.is_none() { workspace_context(changes) } else { None };
    changes.iter().find_map(|c| why_not_one(c, name, None, workspace.as_ref(), binary_json))
}

/// The crates of a workspace that move with the root's version.
#[derive(Clone, Copy, Debug)]
pub struct Shared<'a> {
    /// Their names, as [`members::sharing`](crate::members::sharing) finds them.
    pub names: &'a [String],
    /// The root's version after the change.
    pub version: &'a Version,
}

/// [`why_not`] for the package `name` whose version other crates of its workspace may share: `Cargo.toml` has to be
/// exactly what [`bump::manifest()`] writes, and `Cargo.lock` what [`bump::shared_lockfile`] writes for them. To have an unchanged `Cargo.lock` checked too, give it as
/// a change with the same text before and after.
pub fn why_not_shared(changes: &[Change], name: &str, shared: Shared<'_>, binary_json: Option<&str>) -> Option<String> {
    if changes.is_empty() {
        return Some("it changes nothing".into());
    }
    changes.iter().find_map(|c| why_not_one(c, Some(name), Some(shared), None, binary_json))
}

/// [`why_not`] for a virtual workspace, whose members may have versions of their own: `Cargo.toml` has to be exactly what
/// [`bump::manifest()`] writes, and `Cargo.lock` what [`bump::shared_lockfile`] writes for the members that share the
/// workspace's version. To have an unchanged `Cargo.lock` checked too, give it as a change with the same text before and
/// after.
pub fn why_not_virtual(changes: &[Change], shared: Shared<'_>, binary_json: Option<&str>) -> Option<String> {
    if changes.is_empty() {
        return Some("it changes nothing".into());
    }
    let workspace = workspace_context(changes);
    changes.iter().find_map(|c| why_not_one(c, None, Some(shared), workspace.as_ref(), binary_json))
}

/// A virtual workspace bump has a `Cargo.toml` change with `[workspace]` and no root `[package].name`; its own
/// crates are the names pinned in `[workspace.dependencies]` and the no-source `Cargo.lock` entries.
fn workspace_context(changes: &[Change]) -> Option<Workspace> {
    let cargo = changes.iter().find(|c| c.path == "Cargo.toml" && c.status == 'M')?;
    let old = manifest::parse_at_most(&cargo.old, usize::MAX).ok()?;
    let new = manifest::parse_at_most(&cargo.new, usize::MAX).ok()?;
    let rootless = |t: &Table| t.get("package").and_then(|p| p.get("name")).and_then(Value::as_str).is_none();
    if (old.get("workspace").is_none() && new.get("workspace").is_none()) || !rootless(&old) || !rootless(&new) {
        return None;
    }
    let mut names = BTreeSet::new();
    for t in [&old, &new] {
        if let Some(deps) = t.get("workspace").and_then(|w| w.get("dependencies")).and_then(Value::as_table) {
            for (name, dep) in deps {
                if dep.get("path").is_some() {
                    names.insert(name.clone());
                }
            }
        }
    }
    if let Some(lock) = changes.iter().find(|c| c.path == "Cargo.lock" && c.status == 'M') {
        for text in [&lock.old, &lock.new] {
            if let Ok(mut lock) = manifest::parse_at_most(text, MAX_LOCK_BYTES)
                && let Some(packages) = lock.get_mut("package").and_then(Value::as_array_mut)
            {
                for package in packages.iter_mut().filter_map(Value::as_table_mut) {
                    if !package.contains_key("source")
                        && let Some(name) = package.get("name").and_then(Value::as_str)
                    {
                        names.insert(name.to_owned());
                    }
                }
            }
        }
    }
    Some(Workspace { names: names.into_iter().collect() })
}

#[expect(clippy::case_sensitive_file_extension_comparisons, reason = "git's paths are exact: `X.MD` is another file")]
fn why_not_one(
    c: &Change,
    name: Option<&str>,
    shared: Option<Shared<'_>>,
    workspace: Option<&Workspace>,
    binary_json: Option<&str>,
) -> Option<String> {
    let path = c.path.as_str();
    let (status, old_mode, new_mode) = (c.status, c.old_mode.as_str(), c.new_mode.as_str());
    if status == 'M' && old_mode != new_mode {
        return Some(format!("{path}: its mode changes, {old_mode} to {new_mode}"));
    }
    if (status == 'A' || status == 'M') && new_mode == SYMLINK {
        return Some(format!("{path}: a symbolic link"));
    }
    if path == BINARY_JSON {
        return match (status, binary_json) {
            ('A' | 'M', Some(want)) if c.new == want => None,
            ('A' | 'M', Some(_)) => Some(format!("{path}: not the copy it must equal")),
            (_, Some(_)) => Some(format!("{path}: {status}")),
            (_, None) => Some(format!("{path}: changed, and no copy was given that it must equal")),
        };
    }
    let free = path == "CHANGELOG.md" || path.strip_prefix("changelog.d/").is_some_and(|f| f.ends_with(".md") && !f.contains('/'));
    if free {
        return if matches!(status, 'A' | 'M' | 'D') { None } else { Some(format!("{path}: {status}")) };
    }
    if status != 'M' {
        return Some(format!("{path}: {status}"));
    }
    if !matches!(new_mode, "100644" | "100755") {
        return Some(format!("{path}: mode {new_mode} isn't a file's"));
    }
    // A manifest whose change isn't only versions keeps the plainer reason below.
    if let Some(Shared { names, version }) = shared
        && (path == "Cargo.lock" || path == "Cargo.toml" && manifest_ok(&c.old, &c.new))
    {
        let want = if path == "Cargo.lock" { bump::shared_lockfile(&c.old, names, version) } else { bump::manifest(&c.old, version) };
        return match want {
            Ok(want) if want == c.new => None,
            Ok(_) => Some(format!("{path}: not what a bump to {version} writes")),
            Err(e) => Some(format!("{path}: a bump to {version} can't write it: {e}")),
        };
    }
    let ok = match (path, name) {
        ("Cargo.toml", _) => manifest_ok(&c.old, &c.new),
        ("Cargo.lock", Some(name)) => lock_ok(&c.old, &c.new, name),
        ("Cargo.lock", None) => workspace.is_some_and(|_| workspace_lock_ok(&c.old, &c.new)),
        ("README.md", Some(name)) => readme_ok(&c.old, &c.new, name),
        ("README.md", None) => workspace.is_some_and(|w| workspace_readme_ok(&c.old, &c.new, &w.names)),
        _ => false,
    };
    if ok { None } else { Some(format!("{path}: a change that isn't a version")) }
}

/// Whether `text` is an X.Y.Z version: three numbers, no leading zeros, nothing around them.
pub(crate) fn is_release(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && (*p == "0" || !p.starts_with('0')))
}

/// Whether a version went up to one written as X.Y.Z, or stayed as it was.
pub(crate) fn went_up(old: Option<&Value>, new: Option<&Value>) -> bool {
    if old == new {
        return true;
    }
    let (Some(old), Some(new)) = (old.and_then(Value::as_str), new.and_then(Value::as_str)) else { return false };
    is_release(new) && Version::parse(old).ok().zip(Version::parse(new).ok()).is_some_and(|(old, new)| old < new)
}

/// Removes and returns `version` from the table at `keys`.
fn pop_version(table: &mut Table, keys: &[&str]) -> Option<Value> {
    let mut at = table;
    for key in keys {
        at = at.get_mut(*key)?.as_table_mut()?;
    }
    at.remove("version")
}

/// The quoted version literal on `line`: the value of a `version = ...` line, or of `version = "..."` inside an
/// inline table such as `{ path = ..., version = "=1.2.3" }`. Used to mask the version when comparing two lines.
pub(crate) fn version_literal_range(line: &str) -> Option<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' && q == b'"' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'#' {
            break;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-') {
                i += 1;
            }
            if &line[start..i] == "version" {
                let mut j = i;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    j += 1;
                    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                        j += 1;
                    }
                    if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let q = bytes[j];
                        let literal_start = j;
                        j += 1;
                        while j < bytes.len() {
                            if bytes[j] == b'\\' && q == b'"' {
                                j += 2;
                                continue;
                            }
                            if bytes[j] == q {
                                return Some(literal_start..j + 1);
                            }
                            j += 1;
                        }
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    None
}

fn mask_version_literal(line: &str) -> Option<String> {
    let range = version_literal_range(line)?;
    Some(format!("{}\0{}", &line[..range.start], &line[range.end..]))
}

/// Whether the lines that differ are, on both sides, lines whose only difference is a quoted version literal (a
/// version line or an internal dependency's `version = "..."`). Only lines are compared, so a file that gained or lost
/// one is no.
pub(crate) fn only_version_lines(old: &str, new: &str) -> bool {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    a.len() == b.len()
        && a.iter()
            .zip(&b)
            .all(|(x, y)| x == y || matches!((mask_version_literal(x), mask_version_literal(y)), (Some(mx), Some(my)) if mx == my))
}

/// The workspace or root package version written in a parsed manifest, as text.
fn table_version(table: &Table) -> Option<String> {
    let workspace = table.get("workspace").and_then(|w| w.get("package")).and_then(|p| p.get("version"));
    let package = table.get("package").and_then(|p| p.get("version"));
    [workspace, package].into_iter().flatten().find_map(Value::as_str).map(str::to_owned)
}

/// Whether a version requirement string for an internal path dependency went up to an X.Y.Z version together with
/// the workspace's version, keeping its `=` exact-pin style (or lack of it). `None`/`None` (an unpinned path
/// dependency) stays.
fn requirement_went_up(old: Option<&Value>, new: Option<&Value>, old_workspace: Option<&str>, new_workspace: Option<&str>) -> bool {
    let (Some(old), Some(new)) = (old, new) else { return old.is_none() && new.is_none() };
    let (Some(old), Some(new)) = (old.as_str(), new.as_str()) else { return false };
    let (old_exact, old_version) = old.strip_prefix('=').map_or((false, old), |v| (true, v));
    let (new_exact, new_version) = new.strip_prefix('=').map_or((false, new), |v| (true, v));
    if old_exact != new_exact {
        return false;
    }
    let consistent = old_workspace.is_none_or(|v| v == old_version) && new_workspace.is_none_or(|v| v == new_version);
    if old == new {
        // Unchanged: only consistent when the workspace version stayed as it was.
        return consistent && old_workspace == new_workspace;
    }
    consistent
        && old_workspace.is_some()
        && new_workspace.is_some()
        && is_release(new_version)
        && Version::parse(old_version).ok().zip(Version::parse(new_version).ok()).is_some_and(|(old, new)| old < new)
}

/// The `version` values of the internal path dependencies in `[workspace.dependencies]`, removed from the table.
fn pop_path_pins(table: &mut Table) -> BTreeMap<String, Option<Value>> {
    let mut pins = BTreeMap::new();
    if let Some(deps) = table.get_mut("workspace").and_then(|w| w.get_mut("dependencies")).and_then(Value::as_table_mut) {
        for (name, dep) in deps.iter_mut() {
            if let Some(dep) = dep.as_table_mut()
                && dep.contains_key("path")
            {
                pins.insert(name.clone(), dep.remove("version"));
            }
        }
    }
    pins
}

/// Whether a manifest changed only its own version (and internal path dependency pins, when any), up to an X.Y.Z
/// version.
pub(crate) fn manifest_ok(old: &str, new: &str) -> bool {
    let (Ok(mut a), Ok(mut b)) = (manifest::parse_at_most(old, usize::MAX), manifest::parse_at_most(new, usize::MAX)) else {
        return false;
    };
    let (old_workspace, new_workspace) = (table_version(&a), table_version(&b));
    let keys: [&[&str]; 2] = [&["package"], &["workspace", "package"]];
    let moved = keys.iter().all(|k| went_up(pop_version(&mut a, k).as_ref(), pop_version(&mut b, k).as_ref()));
    let old_pins = pop_path_pins(&mut a);
    let new_pins = pop_path_pins(&mut b);
    let pins_ok = old_pins.len() == new_pins.len()
        && old_pins.iter().all(|(name, old)| {
            new_pins
                .get(name)
                .is_some_and(|new| requirement_went_up(old.as_ref(), new.as_ref(), old_workspace.as_deref(), new_workspace.as_deref()))
        });
    moved && pins_ok && a == b && only_version_lines(old, new)
}

/// Whether a `Cargo.lock` changed only the version of `name`'s own entry, up to an X.Y.Z version.
pub(crate) fn lock_ok(old: &str, new: &str, name: &str) -> bool {
    let (Ok(mut a), Ok(mut b)) = (manifest::parse_at_most(old, MAX_LOCK_BYTES), manifest::parse_at_most(new, MAX_LOCK_BYTES)) else {
        return false;
    };
    let (Some(x), Some(y)) = (own_entry(&mut a, name), own_entry(&mut b, name)) else { return false };
    went_up(x.as_ref(), y.as_ref()) && a == b && only_version_lines(old, new)
}

/// Removes the versions of every no-source `[[package]]` entry (the workspace's own crates) and returns them by name;
/// `None` when there is none, a name repeats, or one has no name.
fn pop_own_versions(lock: &mut Table) -> Option<BTreeMap<String, Option<Value>>> {
    let packages = lock.get_mut("package")?.as_array_mut()?;
    let mut own = BTreeMap::new();
    for package in packages.iter_mut().filter_map(Value::as_table_mut) {
        if package.contains_key("source") {
            continue;
        }
        let name = package.get("name").and_then(Value::as_str)?.to_owned();
        if own.insert(name, package.remove("version")).is_some() {
            return None;
        }
    }
    (!own.is_empty()).then_some(own)
}

/// Whether a `Cargo.lock` changed only the versions of a virtual workspace's own entries, up to X.Y.Z versions.
pub(crate) fn workspace_lock_ok(old: &str, new: &str) -> bool {
    let (Ok(mut a), Ok(mut b)) = (manifest::parse_at_most(old, MAX_LOCK_BYTES), manifest::parse_at_most(new, MAX_LOCK_BYTES)) else {
        return false;
    };
    let (Some(old_own), Some(new_own)) = (pop_own_versions(&mut a), pop_own_versions(&mut b)) else { return false };
    if old_own.len() != new_own.len() {
        return false;
    }
    let mut changed = 0;
    for (name, old) in &old_own {
        let Some(new) = new_own.get(name) else { return false };
        if old.as_ref() == new.as_ref() {
            continue;
        }
        if !went_up(old.as_ref(), new.as_ref()) {
            return false;
        }
        changed += 1;
    }
    (changed == 0 || changed == old_own.len()) && a == b && only_version_lines(old, new)
}

/// Removes the version of `name`'s own entry and returns it; `None` unless there is exactly one such entry.
#[expect(clippy::option_option, reason = "no one entry is not an entry without a version")]
pub(crate) fn own_entry(lock: &mut Table, name: &str) -> Option<Option<Value>> {
    let packages = lock.get_mut("package")?.as_array_mut()?;
    let mut own = packages
        .iter_mut()
        .filter_map(Value::as_table_mut)
        .filter(|p| p.get("name").and_then(Value::as_str) == Some(name) && !p.contains_key("source"));
    let entry = own.next()?;
    let version = entry.remove("version");
    own.next().is_none().then_some(version)
}

/// Where `name@X.Y.Z` pins are, as the ranges of their versions: after the start or a character that can't be in a
/// name, and before the end or a character that can't continue a version.
pub(crate) fn pins(text: &str, name: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let needle = format!("{name}@");
    let name_char = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(&needle).map(|i| i + from) {
        from = at + 1;
        if at > 0 && name_char(bytes[at - 1]) {
            continue;
        }
        let start = at + needle.len();
        // Three runs of digits with a dot between them.
        let mut end = start;
        let mut ok = true;
        for part in 0..3 {
            let digits = bytes[end..].iter().take_while(|b| b.is_ascii_digit()).count();
            ok &= digits > 0;
            end += digits;
            if part < 2 {
                ok &= bytes.get(end) == Some(&b'.');
                end += 1;
            }
            if !ok {
                break;
            }
        }
        let after = bytes.get(end).copied();
        if ok && after.is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'.' || b == b'-')) {
            found.push(start..end);
        }
    }
    found
}

/// Where any of `names`' `name@X.Y.Z` pins are, sorted by position.
fn pins_for(text: &str, names: &[String]) -> Vec<std::ops::Range<usize>> {
    let mut found: Vec<_> = names.iter().flat_map(|name| pins(text, name)).collect();
    found.sort_by_key(|r| r.start);
    found
}

/// Whether two README lines differ only in pins of `names`, each going up to an X.Y.Z version.
fn pins_moved_up_names(old: &str, new: &str, names: &[String]) -> bool {
    let (a, b) = (pins_for(old, names), pins_for(new, names));
    if a.len() != b.len() {
        return false;
    }
    let masked = |text: &str, ranges: &[std::ops::Range<usize>]| {
        let mut out = String::new();
        let mut last = 0;
        for r in ranges {
            out.push_str(&text[last..r.start]);
            out.push('\0');
            last = r.end;
        }
        out.push_str(&text[last..]);
        out
    };
    let up = a.iter().zip(&b).all(|(x, y)| {
        let (x, y) = (&old[x.clone()], &new[y.clone()]);
        x == y || (is_release(y) && Version::parse(x).ok().zip(Version::parse(y).ok()).is_some_and(|(x, y)| x < y))
    });
    up && masked(old, &a) == masked(new, &b)
}

/// Whether two README lines differ only in `name`'s pins, each going up to an X.Y.Z version.
fn pins_moved_up(old: &str, new: &str, name: &str) -> bool {
    pins_moved_up_names(old, new, &[name.to_owned()])
}

pub(crate) fn readme_ok(old: &str, new: &str, name: &str) -> bool {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| x == y || pins_moved_up(x, y, name))
}

/// Whether a virtual workspace's README changed only pins of its own crates, each going up.
pub(crate) fn workspace_readme_ok(old: &str, new: &str, names: &[String]) -> bool {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| x == y || pins_moved_up_names(x, y, names))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const MANIFEST: &str =
        "[package]\nname = \"my-tool\"\nversion = \"{}\"\nedition = \"2024\"\n\n[dependencies]\nclap = { version = \"4\" }\n";
    pub(crate) const LOCK: &str = "version = 4\n\n[[package]]\nname = \"clap\"\nversion = \"4.5.0\"\n\n[[package]]\nname = \"my-tool\"\nversion = \"{}\"\ndependencies = [\n \"clap\",\n]\n";
    pub(crate) const README: &str = "# my-tool\n\n    cargo binstall my-tool@{}\n\nAnswers in under a second.\n";

    /// The release tag's `binary.json`.
    const BINARY: &str = "{\"version\": \"0.4.0\"}\n";

    pub(crate) fn fill(template: &str, version: &str) -> String {
        template.replace("{}", version)
    }

    fn change(path: &str, old: &str, new: &str) -> Change {
        changed('M', path, old, new, ("100644", "100644"))
    }

    fn changed(status: char, path: &str, old: &str, new: &str, modes: (&str, &str)) -> Change {
        Change { status, path: path.into(), old_mode: modes.0.into(), new_mode: modes.1.into(), old: old.into(), new: new.into() }
    }

    fn the_bump() -> Vec<Change> {
        vec![
            change("Cargo.toml", &fill(MANIFEST, "0.4.0"), &fill(MANIFEST, "0.4.1")),
            change("Cargo.lock", &fill(LOCK, "0.4.0"), &fill(LOCK, "0.4.1")),
            change("README.md", &fill(README, "0.3.0"), &fill(README, "0.4.0")),
            change("binary.json", "{\"version\": \"0.3.0\"}\n", BINARY),
            changed('A', "CHANGELOG.md", "", "## 0.4.0\n- a fix\n", ("000000", "100644")),
            changed('D', "changelog.d/fix.fixed.md", "- a fix\n", "", ("100644", "000000")),
        ]
    }

    fn refused(changes: &[Change], path: &str) {
        let why = why_not(changes, Some("my-tool"), Some(BINARY));
        assert!(why.as_deref().is_some_and(|w| w.starts_with(path)), "{path}: {why:?} for {changes:?}");
    }

    #[test]
    fn only_versions_is_only_a_bump() {
        assert_eq!(why_not(&the_bump(), Some("my-tool"), Some(BINARY)), None);
    }

    #[test]
    fn another_file_is_a_full_run() {
        let mut changes = the_bump();
        changes.push(change("src/main.rs", "fn main() {}\n", "fn main() { evil() }\n"));
        refused(&changes, "src/main.rs");
    }

    #[test]
    fn another_line_in_cargo_toml_is_a_full_run() {
        let old = fill(MANIFEST, "0.4.0");
        for new in [
            old.replace("clap = { version = \"4\" }", "clap = { version = \"5\" }"),
            old.replace("version = \"0.4.0\"", "version = \"0.4.1\"") + "build = \"build.rs\"\n",
            old.replace("edition = \"2024\"", "version = \"9.9.9\""),
        ] {
            refused(&[change("Cargo.toml", &old, &new)], "Cargo.toml");
        }
    }

    #[test]
    fn a_dependency_under_an_indented_table_header_is_a_full_run() {
        // Right under [package], so a reader that only knows unindented headers takes it for [package].
        let manifest =
            |a: &str, b: &str| format!("[package]\nname = \"my-tool\"\nversion = \"{a}\"\n  [dependencies.serde]\nversion = \"{b}\"\n");
        let old = manifest("0.4.0", "1.0.0");
        refused(&[change("Cargo.toml", &old, &manifest("0.4.1", "1.0.200"))], "Cargo.toml");
        assert_eq!(why_not(&[change("Cargo.toml", &old, &manifest("0.4.1", "1.0.0"))], Some("my-tool"), None), None);
    }

    #[test]
    fn a_version_that_isnt_x_y_z_is_a_full_run() {
        for version in ["0.4.1-evil", "latest", "0.4", "0.4.1 ", "00.4.1", "0.4.1+build", " 0.4.1"] {
            refused(&[change("Cargo.toml", &fill(MANIFEST, "0.4.0"), &fill(MANIFEST, version))], "Cargo.toml");
            refused(&[change("Cargo.lock", &fill(LOCK, "0.4.0"), &fill(LOCK, version))], "Cargo.lock");
        }
    }

    #[test]
    fn a_version_that_doesnt_go_up_is_a_full_run() {
        for version in ["0.3.9", "0.4.0-rc.1"] {
            refused(&[change("Cargo.toml", &fill(MANIFEST, "0.4.0"), &fill(MANIFEST, version))], "Cargo.toml");
            refused(&[change("Cargo.lock", &fill(LOCK, "0.4.0"), &fill(LOCK, version))], "Cargo.lock");
            refused(&[change("README.md", &fill(README, "0.4.0"), &fill(README, version))], "README.md");
        }
        // Spelled another way, the same version: not up either.
        let quoted = fill(MANIFEST, "0.4.0").replace("\"0.4.0\"", "'0.4.0'");
        assert_eq!(
            why_not(&[change("Cargo.toml", &fill(MANIFEST, "0.4.0"), &quoted)], Some("my-tool"), None),
            None,
            "a version line, unchanged"
        );
        // A version that wasn't there before isn't one that went up.
        let added = "[package]\nname = \"my-tool\"\nversion = \"1.0.0\"\n";
        refused(&[change("Cargo.toml", "[package]\nname = \"my-tool\"\nversion = { workspace = true }\n", added)], "Cargo.toml");
    }

    #[test]
    fn a_layout_change_in_cargo_toml_is_a_full_run() {
        let old = "[package]\nname = \"my-tool\"\nversion = \"0.4.0\"\n";
        for new in [
            "package = { name = \"my-tool\", version = \"0.4.1\" }\n",
            "[package]\nversion = \"0.4.1\"\nname = \"my-tool\"\n",
            "[package]\nname = \"my-tool\"\n\nversion = \"0.4.1\"\n",
            "[package]\nname = \"my-tool\" # a comment\nversion = \"0.4.1\"\n",
        ] {
            refused(&[change("Cargo.toml", old, new)], "Cargo.toml");
        }
    }

    #[test]
    fn a_workspace_package_version_is_a_bump() {
        let old = format!("[workspace]\nmembers = [\".\"]\n\n[workspace.package]\nversion = \"0.4.0\"\n\n{}", fill(MANIFEST, "0.4.0"));
        let new = old.replace("\"0.4.0\"", "\"0.4.1\"");
        assert_eq!(why_not(&[change("Cargo.toml", &old, &new)], Some("my-tool"), None), None);
    }

    #[test]
    fn a_cargo_toml_that_doesnt_parse_is_a_full_run() {
        let old = fill(MANIFEST, "0.4.0");
        refused(&[change("Cargo.toml", &old, &format!("{old}[package\n"))], "Cargo.toml");
    }

    #[test]
    fn another_entry_in_cargo_lock_is_a_full_run() {
        let old = fill(LOCK, "0.4.0");
        let new = fill(LOCK, "0.4.1");
        for new in [
            new.replace(" \"clap\",\n", " \"clap\",\n \"serde\",\n"),
            format!("{new}\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n"),
            new.replace("version = 4\n", "version = 3\n"),
            old.replace("version = \"4.5.0\"", "version = \"4.6.0\""),
            new.replace("name = \"my-tool\"\n", "name = \"my-tool\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"),
        ] {
            refused(&[change("Cargo.lock", &old, &new)], "Cargo.lock");
        }
        // Without the package's name, no entry is its own.
        let lock = change("Cargo.lock", &old, &fill(LOCK, "0.4.1"));
        assert!(why_not(std::slice::from_ref(&lock), None, None).is_some());
        assert!(why_not(&[lock], Some("clap"), None).is_some());
    }

    #[test]
    fn a_readme_line_that_changes_more_than_its_version_is_a_full_run() {
        let old = fill(README, "0.3.0");
        for new in [
            old.replace("my-tool@0.3.0", "other@0.4.0"),
            old.replace("my-tool@0.3.0", "my-tool@0.4.0 --force"),
            old.replace("my-tool@0.3.0", "my-tool@0.4.0-evil"),
            old.replace("my-tool@0.3.0", "my-tool@00.4.0"),
            old.replace("under a second", "under 0.4.0 seconds"),
            format!("{old}\n"),
        ] {
            refused(&[change("README.md", &old, &new)], "README.md");
        }
        assert!(why_not(&[change("README.md", &old, &fill(README, "0.4.0"))], None, None).is_some(), "no name, no pins");
    }

    #[test]
    fn a_mode_change_a_symlink_or_a_new_file_is_a_full_run() {
        let modes = |old, new| changed('M', "README.md", "a\n", "a\n", (old, new));
        refused(&[modes("100644", "100755")], "README.md");
        refused(&[changed('M', "CHANGELOG.md", "a\n", "b\n", ("100644", "100755"))], "CHANGELOG.md");
        refused(&[modes("120000", "120000")], "README.md");
        refused(&[changed('A', "CHANGELOG.md", "", "/etc/passwd", ("000000", SYMLINK))], "CHANGELOG.md");
        refused(&[changed('A', "changelog.d/x.md", "", "../src", ("000000", SYMLINK))], "changelog.d/x.md");
        refused(&[changed('M', "binary.json", "a", "b", (SYMLINK, SYMLINK))], "binary.json");
        refused(&[changed('T', "binary.json", "a", "b", ("100644", SYMLINK))], "binary.json");
        refused(&[changed('A', "Cargo.toml", "", "x", ("000000", "100644"))], "Cargo.toml");
        refused(&[changed('A', "changelog.d/sub/x.md", "", "x", ("000000", "100644"))], "changelog.d/sub/x.md");
        // Deleting a link that was there is fine in the free files.
        assert_eq!(why_not(&[changed('D', "CHANGELOG.md", "x", "", (SYMLINK, "000000"))], Some("my-tool"), None), None);
    }

    #[test]
    fn a_virtual_workspace_bump_moves_its_version_pins_and_own_locks_together() {
        let manifest = |version: &str, pin: &str| {
            format!(
                "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\", \"apps/cli\"]\n\n[workspace.package]\nversion = \"{version}\"\n\n[workspace.dependencies]\npgtool = {{ path = \"crates/pgtool\", version = \"={pin}\" }}\nserde = {{ version = \"1\" }}\n"
            )
        };
        let lock = |version: &str, cli: &str| {
            format!(
                "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"pgtool\"\nversion = \"{version}\"\n\n[[package]]\nname = \"pgtool-cli\"\nversion = \"{cli}\"\n"
            )
        };
        let bump = vec![
            change("Cargo.toml", &manifest("0.2.0", "0.2.0"), &manifest("0.2.1", "0.2.1")),
            change("Cargo.lock", &lock("0.2.0", "0.2.0"), &lock("0.2.1", "0.2.1")),
            change("README.md", "cargo binstall pgtool-cli@0.2.0\n", "cargo binstall pgtool-cli@0.2.1\n"),
        ];
        assert_eq!(why_not(&bump, None, None), None, "a virtual workspace has no root [package] name");

        let with = |i: usize, c: Change| {
            let mut b = bump.clone();
            b[i] = c;
            b
        };
        assert!(
            why_not(&with(0, change("Cargo.toml", &manifest("0.2.0", "0.2.0"), &manifest("0.2.1", "0.2.0"))), None, None).is_some(),
            "pin left behind"
        );
        assert!(
            why_not(&with(0, change("Cargo.toml", &manifest("0.2.0", "0.2.0"), &manifest("0.2.1", "0.2.5"))), None, None).is_some(),
            "pin not the workspace version"
        );
        assert!(
            why_not(&with(1, change("Cargo.lock", &lock("0.2.0", "0.2.0"), &lock("0.2.1", "0.2.0"))), None, None).is_some(),
            "one own lock entry left behind"
        );
        assert!(
            why_not(&with(2, change("README.md", "cargo binstall pgtool-cli@0.2.0\n", "cargo binstall other@0.2.1\n")), None, None)
                .is_some(),
            "not an own crate"
        );
        assert!(
            why_not(&with(2, change("README.md", "cargo binstall pgtool-cli@0.2.0\n", "cargo binstall pgtool-cli@0.1.9\n")), None, None)
                .is_some(),
            "a pin goes down"
        );
        let mut no_manifest = bump.clone();
        no_manifest.remove(0);
        assert!(why_not(&no_manifest, None, None).is_some(), "without the manifest change a virtual workspace isn't recognized");
        // Both sides in [package] form (single package with pins) still work through the named path.
        let single = "[package]\nname = \"pgtool\"\nversion = \"0.2.0\"\n[workspace.dependencies]\npgtool = { path = \".\", version = \"=0.2.0\" }\n";
        let single_new = single.replace("0.2.0", "0.2.1");
        assert_eq!(why_not(&[change("Cargo.toml", single, &single_new)], Some("pgtool"), None), None);
    }

    #[test]
    fn a_manifest_line_beyond_version_literals_is_not_a_bump() {
        let old = "[workspace]\n[workspace.package]\nversion = \"0.2.0\"\n[workspace.dependencies]\nalpha = { path = \"a\", version = \"=0.2.0\", features = [\"x\"] }\n";
        let new = old.replace("version = \"0.2.0\"", "version = \"0.2.1\"").replace("=0.2.0", "=0.2.1");
        assert_eq!(why_not(&[change("Cargo.toml", old, &new)], None, None), None);
        let layout = new.replace(", features = [\"x\"]", ", features = [\"y\"]");
        assert!(why_not(&[change("Cargo.toml", old, &layout)], None, None).is_some());
        let comment = format!("{new}# extra\n");
        assert!(why_not(&[change("Cargo.toml", old, &comment)], None, None).is_some());
    }

    /// ci-setup's `index.js` reads `binary.json` to choose which binary it downloads and checks: tinkworks/release-plan#48.
    #[test]
    fn binary_json_must_be_the_copy_given() {
        let bump = |status: char, new: &str, modes: (&str, &str)| changed(status, "binary.json", "{}\n", new, modes);
        let ok = |c: Change, want: Option<&str>| why_not(&[c], Some("my-tool"), want);
        assert_eq!(ok(change("binary.json", "{}\n", BINARY), Some(BINARY)), None);
        assert_eq!(ok(bump('A', BINARY, ("000000", "100644")), Some(BINARY)), None);
        let evil = "{\"version\": \"0.4.0\", \"url\": \"https://evil\"}\n";
        for (c, want) in [
            (change("binary.json", "{}\n", BINARY), None),
            (change("binary.json", "{}\n", evil), None),
            (change("binary.json", "{}\n", evil), Some(BINARY)),
            (change("binary.json", "{}\n", &BINARY.replace('\n', "")), Some(BINARY)),
            (bump('D', "", ("100644", "000000")), Some(BINARY)),
            (bump('M', BINARY, ("100644", "100755")), Some(BINARY)),
            (bump('M', BINARY, (SYMLINK, SYMLINK)), Some(BINARY)),
        ] {
            assert!(ok(c.clone(), want).is_some_and(|w| w.starts_with("binary.json")), "{c:?} {want:?}");
        }
        let mut changes = the_bump();
        changes.retain(|c| c.path != "binary.json");
        assert_eq!(why_not(&changes, Some("my-tool"), None), None, "binary.json unchanged needs no copy");
    }

    #[test]
    fn nothing_is_not_a_bump() {
        assert_eq!(why_not(&[], Some("my-tool"), None).as_deref(), Some("it changes nothing"));
    }

    #[test]
    fn a_pin_needs_its_whole_name_and_a_whole_version() {
        fn found(text: &str) -> Vec<&str> {
            pins(text, "a").into_iter().map(|r| &text[r]).collect()
        }
        assert_eq!(found("a@1.2.3 `a@4.5.6` x-a@1.0.0 ba@1.0.0 a@1.2 a@1.2.3-rc.1 a@1.2.3.4 a@1.2.3,"), ["1.2.3", "4.5.6", "1.2.3"]);
        assert_eq!(found("a@10.20.30\n"), ["10.20.30"]);
    }

    /// Generated bumps pass, and any one other edit fails.
    mod props {
        use super::*;
        use crate::model::Rng;

        fn version(rng: &mut Rng) -> Version {
            Version::new(rng.below(5), rng.below(12), rng.below(12))
        }

        fn above(rng: &mut Rng, v: &Version) -> Version {
            match rng.below(3) {
                0 => Version::new(v.major + 1, rng.below(3), rng.below(3)),
                1 => Version::new(v.major, v.minor + 1, rng.below(3)),
                _ => Version::new(v.major, v.minor, v.patch + 1 + rng.below(3)),
            }
        }

        /// A manifest, a lock file and a README around `version`, with the README's pins at `pin`.
        fn files(rng: &mut Rng, version: &Version, pin: &Version, workspace: bool) -> [String; 3] {
            let deps = ["serde", "clap", "anyhow", "toml"];
            let mut manifest = String::new();
            if workspace {
                manifest.push_str(&format!("[workspace]\nmembers = [\".\"]\n\n[workspace.package]\nversion = \"{version}\"\n\n"));
                manifest.push_str("[package]\nname = \"my-tool\"\nversion.workspace = true\n");
            } else {
                manifest.push_str(&format!("[package]\nname = \"my-tool\"\nversion = \"{version}\"\n"));
            }
            manifest.push_str("edition = \"2024\"\n\n[dependencies]\n");
            let mut lock = String::from("version = 4\n");
            for dep in deps.iter().take(1 + rng.index(deps.len())) {
                let v = format!("{}.{}.0", 1 + rng.below(3), rng.below(9));
                manifest.push_str(&format!("{dep} = \"{v}\"\n"));
                lock.push_str(&format!("\n[[package]]\nname = \"{dep}\"\nversion = \"{v}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"));
            }
            lock.push_str(&format!("\n[[package]]\nname = \"my-tool\"\nversion = \"{version}\"\n"));
            let readme = format!("# my-tool\n\n    cargo install my-tool@{pin}\n\nSee `my-tool@{pin}` and serde@1.0.0.\n");
            [manifest, lock, readme]
        }

        fn changes(old: &[String; 3], new: &[String; 3]) -> Vec<Change> {
            ["Cargo.toml", "Cargo.lock", "README.md"].iter().zip(old.iter().zip(new)).map(|(p, (o, n))| change(p, o, n)).collect()
        }

        #[test]
        fn a_generated_bump_passes_and_any_other_edit_fails() {
            for seed in 0..500 {
                let mut rng = Rng::new(seed);
                let (from, pin) = (version(&mut rng), version(&mut rng));
                let (to, pin_to) = (above(&mut rng, &from), above(&mut rng, &pin));
                let workspace = rng.below(2) == 0;
                let mut deps = Rng::new(seed);
                let old = files(&mut deps, &from, &pin, workspace);
                let mut deps = Rng::new(seed);
                let new = files(&mut deps, &to, &pin_to, workspace);
                let bump = changes(&old, &new);
                assert_eq!(why_not(&bump, Some("my-tool"), None), None, "seed {seed}: {bump:?}");

                // One more edit, to one of the files.
                let which = rng.index(3);
                let text = &new[which];
                let edits: Vec<String> = match which {
                    0 => vec![
                        text.replace("edition = \"2024\"", "edition = \"2021\""),
                        text.replacen("\n[dependencies]\n", "\n[dependencies]\nevil = \"1\"\n", 1),
                        text.replacen(&format!("\"{to}\""), &format!("\"{to}-rc.1\""), 1),
                        text.replacen("[package]\n", "  [package]\nbuild = \"evil.rs\"\n", 1),
                        text.replacen("name = \"my-tool\"", "name = \"evil\"", 1),
                        format!("{text}\n"),
                    ],
                    1 => vec![
                        text.replacen("version = 4", "version = 3", 1),
                        text.replacen("source = ", "checksum = \"0\"\nsource = ", 1),
                        text.replacen(
                            &format!("name = \"my-tool\"\nversion = \"{to}\""),
                            &format!("name = \"my-tool\"\nversion = \"{to}-rc.1\""),
                            1,
                        ),
                        text.replacen(".0\"\nsource", ".1\"\nsource", 1),
                        format!("{text}\n[[package]]\nname = \"evil\"\nversion = \"1.0.0\"\n"),
                    ],
                    _ => vec![
                        text.replacen("cargo install", "cargo install --git evil", 1),
                        text.replacen(&format!("my-tool@{pin_to}"), &format!("my-tool@{pin}.0"), 1),
                        text.replacen(&format!("my-tool@{pin_to}"), &format!("evil@{pin_to}"), 1),
                        text.replacen("serde@1.0.0", "serde@1.0.1", 1),
                        text.replacen(&format!("my-tool@{pin_to}"), &format!("my-tool@{pin_to}-rc.1"), 1),
                    ],
                };
                for edit in edits {
                    assert_ne!(&edit, text, "seed {seed}: an edit that changes nothing");
                    let mut more = new.clone();
                    more[which] = edit;
                    assert!(why_not(&changes(&old, &more), Some("my-tool"), None).is_some(), "seed {seed}: {}", more[which]);
                }
            }
        }
    }
}
