//! The workspace members whose versions are their own, which the root's version doesn't decide. No files.
//!
//! The decision is about one version, the root manifest's. A workspace's members can each have a version of their own
//! (`version = "0.91.0"` rather than `version.workspace = true`): [`own_versions`] names those, for a decision about
//! the root's version only, and [`packages`] gives every member, for [`crate::crates`] to judge each.
//!
//! The members are found as Cargo finds them: the root package, the directories `[workspace] members` names, its
//! globs (`*`, `?`, `[a-z]`, `[!a]` in a part of the path) included, and the path dependencies inside the workspace
//! of every member, less those under an `exclude` path that no `members` entry names outright.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use semver::{Version, VersionReq};
use toml::{Table, Value};

use crate::{Error, manifest};

/// Far above real workspaces: gitoxide's has 75 (`cargo metadata --no-deps` at its commit df27410ad, 2026-12-22).
/// Also the most paths the globs may pass through on their way: with two links to `.`, each `*` doubles them.
const MAX_MEMBERS: usize = 10_000;
/// The most directory names the globs may be compared with, for many globs that match little.
const MAX_NAMES: usize = 100_000;
/// The most manifest text to read, in bytes: links can give one long manifest thousands of paths. All of gitoxide's
/// manifests together are 0.2 MB (same commit).
const MAX_TEXT: usize = 16 << 20;
/// Far above real paths, and soon reached by a path dependency through a link back up (`a/a` to `a`), which would
/// make longer paths without end.
const MAX_DEPTH: usize = 64;
/// The longest path a manifest may name, in bytes: as long as Linux opens.
const MAX_PATH: usize = 4096;
/// The longest glob for one part of a path, in bytes: as long as a file's name can be. Each name is compared with it.
const MAX_GLOB: usize = 255;

/// A workspace member whose version is its own and isn't the root's.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Member {
    /// Its directory, from the workspace root, `/` between the parts; `.` for the root package.
    pub path: String,
    /// Its package's name.
    pub name: String,
    /// Its own version.
    pub version: Version,
    /// Whether it may be published: not `publish = false` or `publish = []`.
    pub publish: bool,
}

/// The members of the workspace whose root manifest is `root` that have a version of their own other than `version`,
/// the one decided. In order of their paths; none when `root` has no `[workspace]`.
///
/// `read` gives a manifest's text by its path from the workspace root (`crates/a/Cargo.toml`), `None` when there is
/// none. `dirs` gives the names of the directories in one (`crates`, `.` for the root), for the globs.
///
/// # Errors
///
/// A manifest that can't be read or has a version that isn't one, a `members` or `exclude` that isn't a list of
/// paths, a glob with `**`, a missing manifest of a member that a `members` entry without a glob or a path dependency
/// names, a workspace past the limits (10,000 members or paths its globs pass through, 100,000 directory names they are
/// compared with, 64 parts in a path, 4,096 bytes in a path a manifest names, 255 in one part of a glob, 16 MiB of
/// manifests), or what `read` or `dirs` return.
pub fn own_versions<E: From<Error>>(
    root: &str,
    version: &Version,
    read: impl FnMut(&str) -> Result<Option<String>, E>,
    dirs: impl FnMut(&str) -> Result<Vec<String>, E>,
) -> Result<Vec<Member>, E> {
    let table = manifest::parse(root)?;
    let Some(workspace) = table.get("workspace") else { return Ok(Vec::new()) };
    let mut found = Vec::new();
    walk(root, &table, workspace, read, dirs, |path, member| {
        if let Some((name, own)) = own_version(member)?
            && own != *version
        {
            found.push(Member { path: path.to_owned(), name, version: own, publish: publishes(member) });
        }
        Ok(())
    })?;
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// Calls `visit` with the path and the manifest of each member of the workspace whose root manifest is `root`, read as
/// `table`. An error of `visit` gets the manifest's path in front.
pub(crate) fn walk<E: From<Error>>(
    root: &str,
    table: &Table,
    workspace: &Value,
    mut read: impl FnMut(&str) -> Result<Option<String>, E>,
    mut dirs: impl FnMut(&str) -> Result<Vec<String>, E>,
    mut visit: impl FnMut(&str, &Table) -> Result<(), Error>,
) -> Result<(), E> {
    let paths = |key: &str| -> Result<Vec<&str>, Error> {
        let Some(list) = workspace.get(key) else { return Ok(Vec::new()) };
        let list = list.as_array().ok_or_else(|| Error(format!("workspace.{key} isn't a list")))?;
        list.iter().map(|p| short(p.as_str().ok_or_else(|| Error(format!("workspace.{key} has an entry that isn't a path")))?)).collect()
    };
    let (members, exclude) = (paths("members")?, paths("exclude")?);
    let exclude = Directories::new(exclude.iter().copied());
    // An entry without a glob is named outright, and `exclude` doesn't take what is under it.
    let named = Directories::new(members.iter().copied().filter(|m| !is_glob(m)));
    let excluded = |dir: &[String]| exclude.hold(dir) && !named.hold(dir);

    let mut queue = Queue::default();
    if table.get("package").is_some() {
        queue.push(Vec::new(), true)?;
    }
    let mut globs = Globs::default();
    for pattern in &members {
        for dir in globs.expand(pattern, &mut dirs)? {
            if !excluded(&dir) {
                queue.push(dir, !is_glob(pattern))?;
            }
        }
    }
    let mut missing = Vec::new();
    let mut read_so_far = 0_usize;
    let mut shared = BTreeSet::new();
    while let Some(dir) = queue.next.pop_front() {
        let path = if dir.is_empty() { ".".to_owned() } else { dir.join("/") };
        let text = if dir.is_empty() {
            root.to_owned()
        } else if let Some(text) = read(&format!("{path}/Cargo.toml"))? {
            text
        } else {
            missing.push(dir);
            continue;
        };
        read_so_far = read_so_far.saturating_add(text.len());
        if read_so_far > MAX_TEXT {
            return Err(Error(format!("the members' manifests are more than {} MiB", MAX_TEXT >> 20)).into());
        }
        let member = manifest::parse(&text).map_err(|e| Error(format!("{path}/Cargo.toml: {e}")))?;
        for dep in path_dependencies(&member, workspace) {
            let dep = match dep {
                PathDependency::Own(path, _) => normal(short(path)?, &dir),
                // The same directory for every member that takes it: once is enough.
                PathDependency::Shared(path, _) if shared.insert(path) => normal(short(path)?, &[]),
                PathDependency::Shared(..) => continue,
            };
            if dep.first().is_none_or(|first| first != "..") && !excluded(&dep) {
                queue.push(dep, true)?;
            }
        }
        visit(&path, &member).map_err(|e| Error(format!("{path}/Cargo.toml: {e}")))?;
    }
    // Cargo refuses such a workspace. A directory that only a glob found may be anything.
    if let Some(dir) = missing.iter().find(|dir| queue.seen.get(*dir) == Some(&true)) {
        return Err(Error(format!("{}/Cargo.toml: not found, but a `members` entry or a path dependency names it", dir.join("/"))).into());
    }
    Ok(())
}

/// A crate of the workspace, to be judged by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Package {
    /// Its directory, from the workspace root, `/` between the parts; `.` for the root package.
    pub path: String,
    /// Its name: letters, digits, `-` and `_` only, and no `-` first.
    pub name: String,
    /// Its version, the workspace's when it takes that.
    pub version: Version,
    /// Whether the version is its own. Otherwise it is the root's: `version.workspace = true`, or the root package of
    /// a workspace without a version for its members.
    pub own_version: bool,
    /// Whether it may be published: it has a version, and `publish` isn't `false` or `[]`, here or in the workspace's
    /// `publish` that it takes.
    pub publish: bool,
}

impl Package {
    /// Its manifest's path from the workspace root.
    pub fn manifest(&self) -> String {
        if self.path == "." { "Cargo.toml".into() } else { format!("{}/Cargo.toml", self.path) }
    }
}

/// Every crate of the workspace whose root manifest is `root`, in order of their paths; the one package when `root` has
/// no `[workspace]`. `read` and `dirs` are as in [`own_versions`].
///
/// # Errors
///
/// As [`own_versions`]; also a name Cargo wouldn't take, which could mean something to a shell, two crates with one
/// name, a `version` or `publish` that is neither written out nor the workspace's, and a member outside the root.
pub fn packages<E: From<Error>>(
    root: &str,
    read: impl FnMut(&str) -> Result<Option<String>, E>,
    dirs: impl FnMut(&str) -> Result<Vec<String>, E>,
) -> Result<Vec<Package>, E> {
    let table = manifest::parse(root)?;
    let workspace = table.get("workspace");
    let shared = workspace.and_then(|w| w.get("package"));
    let mut found = Vec::new();
    let mut names = BTreeSet::new();
    let mut visit = |path: &str, member: &Table| {
        let Some((name, written)) = identity(member)? else { return Ok(()) };
        if path == ".." || path.starts_with("../") {
            return Err(Error("a member outside the workspace root can't be judged".into()));
        }
        let accepted = name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_') && !name.starts_with('-') && !name.is_empty();
        if !accepted {
            return Err(Error(format!("`{}` isn't a package name", name.escape_debug())));
        }
        if !names.insert(name.clone()) {
            return Err(Error(format!("another member is named `{name}` too")));
        }
        let of_workspace = |key: &str| shared.and_then(|p| p.get(key));
        let (version, own_version) = match written {
            Written::Own(version) => (Some(version), path != "." || of_workspace("version").is_some()),
            Written::Workspace => {
                let version = of_workspace("version").and_then(Value::as_str);
                let version = version.ok_or_else(|| Error("it takes the workspace's version, and there is none".into()))?;
                (Some(manifest::parse_version(version)?), false)
            }
            Written::Missing => (None, true),
        };
        let publish = match member.get("package").and_then(|p| p.get("publish")) {
            Some(own) if takes_workspaces(own) => {
                of_workspace("publish").ok_or_else(|| Error("it takes the workspace's `publish`, and there is none".into())).map(Some)?
            }
            own => own,
        };
        let publish = match publish {
            None => true,
            Some(Value::Boolean(publish)) => *publish,
            Some(Value::Array(registries)) => !registries.is_empty(),
            Some(_) => return Err(Error("`publish` is neither true, false nor a list of registries".into())),
        };
        // As Cargo does: a package without a version is 0.0.0 and can't be published.
        let publish = publish && version.is_some();
        let version = version.unwrap_or(Version::new(0, 0, 0));
        found.push(Package { path: path.to_owned(), name, version, own_version, publish });
        Ok(())
    };
    match workspace {
        Some(workspace) => walk(root, &table, workspace, read, dirs, visit)?,
        None => visit(".", &table).map_err(|e| Error(format!("Cargo.toml: {e}")))?,
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// A package's version, as its manifest writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Written {
    /// Written out.
    Own(Version),
    /// `version.workspace = true`.
    Workspace,
    /// None.
    Missing,
}

/// The package's name and version in a manifest, `None` when it has no `[package]`.
pub(crate) fn identity(manifest: &Table) -> Result<Option<(String, Written)>, Error> {
    let Some(package) = manifest.get("package") else { return Ok(None) };
    let name = package.get("name").and_then(Value::as_str).ok_or_else(|| Error("the package has no name".into()))?;
    let version = match package.get("version") {
        None => Written::Missing,
        Some(Value::String(text)) => Written::Own(manifest::parse_version(text)?),
        Some(value) if takes_workspaces(value) => Written::Workspace,
        Some(_) => return Err(Error("the version is neither written out nor the workspace's".into())),
    };
    Ok(Some((name.to_owned(), version)))
}

/// Whether a key's value is `{ workspace = true }`.
fn takes_workspaces(value: &Value) -> bool {
    value.get("workspace").and_then(Value::as_bool) == Some(true)
}

/// What `tag`, `push`, `pr` and `manual` say of `members` when `version` was decided: `None` when there are none.
pub fn note(version: &Version, members: &[Member]) -> Option<String> {
    if members.is_empty() {
        return None;
    }
    let named: Vec<String> =
        members.iter().map(|m| format!("{} {}{}", m.name, m.version, if m.publish { "" } else { " (publish = false)" })).collect();
    let own = match members.len() {
        1 => "1 workspace member has a version of its own".to_owned(),
        n => format!("{n} workspace members have versions of their own"),
    };
    // A name can hold a line break, and a workflow reads a line that starts with `::` as a command.
    Some(format!("only the root's version, {version}, was judged; {own}: {}", named.join(", ").replace(['\r', '\n'], " ")))
}

/// The names of the crates that share the root's version, in order, so that a bump of it moves them in `Cargo.lock`: the
/// members that take the workspace's (`version.workspace = true`), and the root package unless the version written in it
/// is another. A member with a version written out isn't one, even when the numbers are equal: a bump leaves its
/// manifest as it is, and Cargo wants the manifest's version in `Cargo.lock`. `read` and `dirs` are as in
/// [`own_versions`].
///
/// # Errors
///
/// As [`own_versions`]; also a root without a version, or a crate that takes the workspace's and has no name.
pub fn sharing<E: From<Error>>(
    root: &str,
    mut read: impl FnMut(&str) -> Result<Option<String>, E>,
    dirs: impl FnMut(&str) -> Result<Vec<String>, E>,
) -> Result<Vec<String>, E> {
    let version = manifest::version(root)?;
    // `own_versions` finds the members and reads each manifest once: keep what it reads.
    let mut manifests = Vec::new();
    let keep = |path: &str| {
        let text = read(path)?;
        manifests.extend(text.clone().map(|text| (path.to_owned(), text)));
        Ok::<_, E>(text)
    };
    own_versions(root, &version, keep, dirs)?;
    let mut names = BTreeSet::new();
    let mut add = |path: &str, text: &str, is_root: bool| -> Result<(), Error> {
        let member = manifest::parse(text).map_err(|e| Error(format!("{path}: {e}")))?;
        let Some(package) = member.get("package") else { return Ok(()) };
        let shares = match package.get("version") {
            Some(Value::String(own)) => is_root && *own == version.to_string(),
            Some(own) => own.get("workspace").and_then(Value::as_bool) == Some(true),
            None => false,
        };
        if shares {
            let name = package.get("name").and_then(Value::as_str).ok_or_else(|| Error(format!("{path}: the package has no name")))?;
            names.insert(name.to_owned());
        }
        Ok(())
    };
    add("Cargo.toml", root, true)?;
    for (path, text) in &manifests {
        add(path, text, false)?;
    }
    Ok(names.into_iter().collect())
}

/// The path dependencies that ask for a version their crate doesn't have, for which Cargo refuses the workspace whose
/// root manifest is `root`: `crates/a/Cargo.toml wants b "=0.1.0", and b is 0.1.1` each, in order. A bump changes no
/// member's manifest, and in the root's no pin but the workspace's own, so it can leave one behind, or move one whose
/// crate stays. `read` and `dirs` are as in [`own_versions`]; without a `[workspace]` there are none.
///
/// # Errors
///
/// As [`own_versions`]; also a `version` that isn't a requirement, or a crate that takes a workspace's version that
/// isn't there.
pub fn unmet_pins<E: From<Error>>(
    root: &str,
    read: impl FnMut(&str) -> Result<Option<String>, E>,
    dirs: impl FnMut(&str) -> Result<Vec<String>, E>,
) -> Result<Vec<String>, E> {
    let table = manifest::parse(root)?;
    let Some(workspace) = table.get("workspace") else { return Ok(Vec::new()) };
    let mut versions = BTreeMap::new();
    let mut pins = BTreeSet::new();
    walk(root, &table, workspace, read, dirs, |path, member| {
        let dir = normal(path, &[]);
        for dep in path_dependencies(member, workspace) {
            let (file, to, wanted) = match dep {
                PathDependency::Own(to, Some(wanted)) if path != "." => (format!("{path}/Cargo.toml"), normal(short(to)?, &dir), wanted),
                PathDependency::Own(to, Some(wanted)) | PathDependency::Shared(to, Some(wanted)) => {
                    ("Cargo.toml".into(), normal(short(to)?, &[]), wanted)
                }
                PathDependency::Own(_, None) | PathDependency::Shared(_, None) => continue,
            };
            pins.insert((file, to, wanted.to_owned()));
        }
        let Some((name, written)) = identity(member)? else { return Ok(()) };
        let version = match written {
            Written::Own(version) => version,
            Written::Workspace => {
                let version = workspace.get("package").and_then(|p| p.get("version")).and_then(Value::as_str);
                manifest::parse_version(version.ok_or_else(|| Error("it takes the workspace's version, and there is none".into()))?)?
            }
            Written::Missing => Version::new(0, 0, 0),
        };
        versions.insert(dir, (name, version));
        Ok(())
    })?;
    let mut unmet = Vec::new();
    for (file, to, wanted) in pins {
        // A path out of the workspace, or to a crate it excludes: no bump moves that.
        let Some((name, version)) = versions.get(&to) else { continue };
        let shown = wanted.escape_debug();
        let req = VersionReq::parse(&wanted).map_err(|_| Error(format!("{file}: `{shown}`, for {name}, isn't a version requirement")))?;
        if !req.matches(version) {
            unmet.push(format!("{file} wants {name} \"{shown}\", and {name} is {version}"));
        }
    }
    Ok(unmet)
}

/// `package.name` and `package.version`, when the version is written out here rather than taken from the workspace.
/// A package without one is 0.0.0 and can't be published, so it has none of its own.
fn own_version(member: &Table) -> Result<Option<(String, Version)>, Error> {
    let Some(package) = member.get("package") else { return Ok(None) };
    let Some(text) = package.get("version").and_then(Value::as_str) else { return Ok(None) };
    let name = package.get("name").and_then(Value::as_str).ok_or_else(|| Error("the package has no name".into()))?;
    Ok(Some((name.to_owned(), manifest::parse_version(text)?)))
}

/// Whether the package may be published: Cargo's `publish` is `true`, absent, or a list of registries that isn't empty.
fn publishes(member: &Table) -> bool {
    match member.get("package").and_then(|p| p.get("publish")) {
        Some(Value::Boolean(publish)) => *publish,
        Some(Value::Array(registries)) => !registries.is_empty(),
        _ => true,
    }
}

/// A path dependency's path, and the `version` beside it.
enum PathDependency<'m, 'w> {
    /// Written in the member's manifest, from its directory.
    Own(&'m str, Option<&'m str>),
    /// The workspace's (`{ workspace = true }`), from the root.
    Shared(&'w str, Option<&'w str>),
}

/// A key's text in a dependency's table.
fn text<'a>(dep: &'a Value, key: &str) -> Option<&'a str> {
    dep.get(key).and_then(Value::as_str)
}

/// The path dependencies of a manifest, normal, dev and build, for any target, as Cargo follows them to find members.
fn path_dependencies<'m, 'w>(member: &'m Table, workspace: &'w Value) -> Vec<PathDependency<'m, 'w>> {
    let kinds = ["dependencies", "dev-dependencies", "dev_dependencies", "build-dependencies", "build_dependencies"];
    let targets = member.get("target").and_then(Value::as_table).into_iter().flat_map(|t| t.values()).filter_map(Value::as_table);
    let tables = std::iter::once(member).chain(targets).flat_map(|t| kinds.iter().filter_map(move |k| t.get(*k)?.as_table()));
    let shared = workspace.get("dependencies").and_then(Value::as_table);
    let mut found = Vec::new();
    for (name, dep) in tables.flatten() {
        if let Some(path) = text(dep, "path") {
            found.push(PathDependency::Own(path, text(dep, "version")));
        } else if takes_workspaces(dep)
            && let Some(dep) = shared.and_then(|s| s.get(name))
            && let Some(path) = text(dep, "path")
        {
            found.push(PathDependency::Shared(path, text(dep, "version")));
        }
    }
    found
}

/// The members still to read, each once.
#[derive(Default)]
struct Queue {
    next: VecDeque<Vec<String>>,
    /// Every member queued so far, and whether something names it outright rather than only a glob.
    seen: BTreeMap<Vec<String>, bool>,
}

impl Queue {
    fn push(&mut self, dir: Vec<String>, named: bool) -> Result<(), Error> {
        if let Some(already) = self.seen.get_mut(&dir) {
            *already |= named;
            return Ok(());
        }
        if dir.len() > MAX_DEPTH {
            return Err(too_deep(&dir));
        }
        if self.seen.len() >= MAX_MEMBERS {
            return Err(too_many());
        }
        self.seen.insert(dir.clone(), named);
        self.next.push_back(dir);
        Ok(())
    }
}

/// The directories a list of paths names, as a tree, so that looking one up takes time for its own parts only.
#[derive(Default)]
struct Directories {
    named: bool,
    below: BTreeMap<String, Directories>,
}

impl Directories {
    fn new<'a>(paths: impl Iterator<Item = &'a str>) -> Self {
        let mut root = Self::default();
        // A member's path is never deeper than the limit, so a deeper one holds none.
        for parts in paths.map(|p| normal(p, &[])).filter(|parts| parts.len() <= MAX_DEPTH) {
            parts.into_iter().fold(&mut root, |at, part| at.below.entry(part).or_default()).named = true;
        }
        root
    }

    /// Whether `dir` is one of them or under one.
    fn hold(&self, dir: &[String]) -> bool {
        let mut at = self;
        for part in dir {
            if at.named {
                return true;
            }
            let Some(next) = at.below.get(part) else { return false };
            at = next;
        }
        at.named
    }
}

/// `path`, when it isn't longer than a path can be.
fn short(path: &str) -> Result<&str, Error> {
    if path.len() > MAX_PATH {
        return Err(Error(format!("a path in a manifest has {} bytes, and at most {MAX_PATH} are read", path.len())));
    }
    Ok(path)
}

fn too_many() -> Error {
    Error(format!("more than {MAX_MEMBERS} members"))
}

fn too_deep(dir: &[String]) -> Error {
    Error(format!("a member's path has more than {MAX_DEPTH} parts: {}/...", dir[..3].join("/")))
}

fn is_glob(path: &str) -> bool {
    path.contains(['*', '?', '['])
}

/// What the globs of all `members` entries have cost so far.
#[derive(Default)]
struct Globs {
    /// Paths they passed through or ended at.
    paths: usize,
    /// Directory names they were compared with.
    names: usize,
}

impl Globs {
    /// The directories a `members` entry names, each as its parts from the workspace root. Stops at the limits while it
    /// expands: the paths can double with each part.
    fn expand<E: From<Error>>(
        &mut self,
        pattern: &str,
        dirs: &mut impl FnMut(&str) -> Result<Vec<String>, E>,
    ) -> Result<Vec<Vec<String>>, E> {
        let parts = normal(pattern, &[]);
        if parts.len() > MAX_DEPTH {
            return Err(too_deep(&parts).into());
        }
        if parts.iter().any(|p| p.contains("**")) {
            return Err(Error(format!("workspace.members `{pattern}`: a `**` glob isn't read")).into());
        }
        let mut found = vec![Vec::new()];
        for part in &parts {
            if !is_glob(part) {
                for dir in &mut found {
                    dir.push(part.clone());
                }
                continue;
            }
            if part.len() > MAX_GLOB {
                return Err(Error(format!(
                    "a glob in workspace.members has a part of {} bytes, and at most {MAX_GLOB} are read",
                    part.len()
                ))
                .into());
            }
            let glob = tokens(part);
            let mut next = Vec::new();
            for dir in found {
                let at = if dir.is_empty() { ".".to_owned() } else { dir.join("/") };
                let mut names = dirs(&at)?;
                self.names = self.names.saturating_add(names.len());
                if self.names > MAX_NAMES {
                    return Err(Error(format!("the globs in workspace.members look at more than {MAX_NAMES} directories")).into());
                }
                names.sort();
                for name in names.into_iter().filter(|name| matches(&glob, name)) {
                    if self.paths >= MAX_MEMBERS {
                        return Err(too_many().into());
                    }
                    self.paths += 1;
                    next.push([dir.as_slice(), &[name]].concat());
                }
            }
            found = next;
        }
        Ok(found)
    }
}

/// `path`'s parts below `from`, without `.` and with each `..` taking the part before it away. A `..` that goes above
/// the start stays.
pub(crate) fn normal(path: &str, from: &[String]) -> Vec<String> {
    let mut parts = from.to_vec();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| p != "..") => {
                parts.pop();
            }
            part => parts.push(part.to_owned()),
        }
    }
    parts
}

/// A part of a glob: one character, any one, any run, or one of a class.
enum Token {
    Char(char),
    One,
    Any,
    Class { negated: bool, ranges: Vec<(char, char)> },
}

/// Whether `name` matches the glob whose `tokens` these are, both one part of a path: `*` any run of characters, `?` any one,
/// `[a-z]` one in the class and `[!a-z]` one outside it. A `[` with no `]` after it is itself.
fn matches(tokens: &[Token], name: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    let one = |token: &Token, c: char| match token {
        Token::Char(want) => *want == c,
        Token::One => true,
        Token::Any => false,
        Token::Class { negated, ranges } => ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&c)) != *negated,
    };
    // The last `*` and where in the name it is up to, to go back to: each `*` only ever takes more.
    let (mut t, mut n, mut star) = (0, 0, None);
    while n < name.len() {
        match tokens.get(t) {
            Some(Token::Any) => {
                star = Some((t, n));
                t += 1;
            }
            Some(token) if one(token, name[n]) => (t, n) = (t + 1, n + 1),
            _ => match star {
                Some((at, from)) => (t, n, star) = (at + 1, from + 1, Some((at, from + 1))),
                None => return false,
            },
        }
    }
    tokens[t..].iter().all(|token| matches!(token, Token::Any))
}

fn tokens(pattern: &str) -> Vec<Token> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let token = match chars[i] {
            '*' => Token::Any,
            '?' => Token::One,
            '[' => match class(&chars[i + 1..]) {
                Some((token, len)) => {
                    i += len;
                    token
                }
                None => Token::Char('['),
            },
            c => Token::Char(c),
        };
        tokens.push(token);
        i += 1;
    }
    tokens
}

/// The class after a `[`, and how many characters it takes with its `]`: a `]` right after `[` or `[!` is in it.
fn class(chars: &[char]) -> Option<(Token, usize)> {
    let negated = chars.first() == Some(&'!');
    let start = usize::from(negated);
    let end = start + 1 + chars.get(start + 1..)?.iter().position(|c| *c == ']')?;
    let inside = &chars[start..end];
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < inside.len() {
        if i + 2 < inside.len() && inside[i + 1] == '-' {
            ranges.push((inside[i], inside[i + 2]));
            i += 3;
        } else {
            ranges.push((inside[i], inside[i]));
            i += 1;
        }
    }
    Some((Token::Class { negated, ranges }, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree of manifests by path, and the directories in it.
    fn find(root: &str, files: &[(&str, &str)]) -> Result<Vec<String>, Error> {
        let files: BTreeMap<&str, &str> = files.iter().copied().collect();
        let read = |path: &str| -> Result<Option<String>, Error> { Ok(files.get(path).map(|t| (*t).to_owned())) };
        let dirs = |dir: &str| -> Result<Vec<String>, Error> {
            let prefix = if dir == "." { String::new() } else { format!("{dir}/") };
            let names = files.keys().filter_map(|p| p.strip_prefix(&prefix)?.split_once('/').map(|(d, _)| d.to_owned()));
            Ok(names.collect::<BTreeSet<_>>().into_iter().collect())
        };
        let found = own_versions(root, &Version::new(0, 62, 0), read, dirs)?;
        Ok(found.iter().map(|m| format!("{} {} {}{}", m.path, m.name, m.version, if m.publish { "" } else { " unpublished" })).collect())
    }

    fn package(name: &str, version: &str) -> String {
        format!("[package]\nname = '{name}'\n{version}\n")
    }

    fn unmet(root: &str, files: &[(&str, &str)]) -> Result<Vec<String>, Error> {
        let read =
            |path: &str| -> Result<Option<String>, Error> { Ok(files.iter().find(|(p, _)| *p == path).map(|(_, t)| (*t).to_owned())) };
        unmet_pins(root, read, |_| -> Result<Vec<String>, Error> { Ok(Vec::new()) })
    }

    #[test]
    fn a_pin_that_its_crate_does_not_meet_is_named() {
        let root = "[workspace]\nmembers = ['a', 'b', 'c']\n[workspace.package]\nversion = '0.2.0'\n\
            [workspace.dependencies]\nb = { path = 'b', version = '0.2.0' }\nc = { path = 'c', version = '=0.2.0' }\n";
        let b = package("b", "version.workspace = true");
        let c = package("c", "version = '0.1.5'");
        let a = |deps: &str| package("a", &format!("version.workspace = true\n{deps}"));
        let check = |deps: &str| unmet(root, &[("a/Cargo.toml", &a(deps)), ("b/Cargo.toml", &b), ("c/Cargo.toml", &c)]);
        // A pin of the workspace's that no member takes means nothing to Cargo.
        for fine in [
            "",
            "[dependencies]\nb.workspace = true",
            "[dependencies]\nb = { path = '../b' }",
            "[dependencies]\nb = { path = '../b', version = '0.2' }\nc = { path = '../c', version = '0.1.2' }",
            "[dependencies]\nx = { path = '../../x', version = '9' }\ny = '1'",
        ] {
            assert_eq!(check(fine).unwrap(), Vec::<String>::new(), "{fine}");
        }
        for (deps, want) in [
            ("[dependencies]\nc.workspace = true", "Cargo.toml wants c \"=0.2.0\", and c is 0.1.5"),
            ("[dev-dependencies]\nb = { path = '../b', version = '=0.1.0' }", "a/Cargo.toml wants b \"=0.1.0\", and b is 0.2.0"),
            (
                "[target.'cfg(unix)'.build-dependencies]\nz = { path = '../b', package = 'b', version = '0.1' }",
                "a/Cargo.toml wants b \"0.1\", and b is 0.2.0",
            ),
        ] {
            assert_eq!(check(deps).unwrap(), [want], "{deps}");
        }
        let error = check("[dependencies]\nb = { path = '../b', version = 'new' }").unwrap_err();
        assert_eq!(error.to_string(), "a/Cargo.toml: `new`, for b, isn't a version requirement");
        assert_eq!(unmet("[package]\nname = 'a'\nversion = '1.0.0'\n", &[]).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn a_single_crate_has_no_members_to_name() {
        assert_eq!(find("[package]\nname = 'a'\nversion = '1.0.0'\n", &[]).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn only_members_with_a_version_of_their_own_that_differs_are_named() {
        let root = "[workspace]\nmembers = ['crates/*']\n[workspace.package]\nversion = '0.62.0'\n";
        let (own, inherited, same, none) = (
            package("gix", "version = '0.91.0'"),
            package("gix-a", "version.workspace = true"),
            package("gix-b", "version = '0.62.0'"),
            package("gix-c", ""),
        );
        let files = [
            ("crates/gix/Cargo.toml", own.as_str()),
            ("crates/a/Cargo.toml", inherited.as_str()),
            ("crates/b/Cargo.toml", same.as_str()),
            ("crates/c/Cargo.toml", none.as_str()),
            ("crates/d/README.md", "no manifest"),
        ];
        assert_eq!(find(root, &files).unwrap(), ["crates/gix gix 0.91.0"]);
    }

    #[test]
    fn only_crates_that_a_bump_of_the_root_moves_share_its_version() {
        let (b, c, d) = (package("b", "version.workspace = true"), package("c", "version = '1.0.0'"), package("d", ""));
        let files = [("b/Cargo.toml", b.as_str()), ("c/Cargo.toml", c.as_str()), ("d/Cargo.toml", d.as_str())];
        let read = |path: &str| -> Result<Option<String>, Error> {
            Ok(files.iter().find(|(p, _)| *p == path).map(|(_, text)| (*text).to_owned()))
        };
        let share = |root: &str| sharing(root, read, |_| Ok(Vec::new())).map_err(|e| e.to_string());
        let root = |version: &str| {
            format!("[workspace]\nmembers = ['b', 'c', 'd']\n[workspace.package]\nversion = '1.0.0'\n[package]\nname = 'a'\n{version}\n")
        };
        // `c` has the same number, written in its own manifest, which a bump leaves as it is.
        assert_eq!(share(&root("version.workspace = true")).unwrap(), ["a", "b"]);
        assert_eq!(share(&root("version = '1.0.0'")).unwrap(), ["a", "b"], "a bump moves both lines of the root manifest");
        assert_eq!(share(&root("version = '0.9.0'")).unwrap(), ["b"], "the root package's is another");
        assert_eq!(share("[package]\nname = 'a'\nversion = '1.0.0'\n").unwrap(), ["a"]);
        assert!(share("[package]\nname = 'a'\n").is_err(), "no version to share");
        assert!(share("[workspace]\nmembers = ['x']\n[package]\nname = 'a'\nversion = '1.0.0'\n").unwrap_err().contains("not found"));
    }

    #[test]
    fn the_root_package_is_a_member_whose_own_version_may_not_be_the_workspaces() {
        let root = "[workspace]\n[workspace.package]\nversion = '0.62.0'\n[package]\nname = 'gitoxide'\nversion = '0.50.0'\n";
        assert_eq!(find(root, &[]).unwrap(), [". gitoxide 0.50.0"]);
        let judged = "[workspace]\n[package]\nname = 'gitoxide'\nversion = '0.62.0'\n";
        assert_eq!(find(judged, &[]).unwrap(), Vec::<String>::new(), "its version is the one judged");
    }

    #[test]
    fn publish_false_is_said() {
        let root = "[workspace]\nmembers = ['a', 'b', 'c']\n[workspace.package]\nversion = '0.62.0'\n";
        let (a, b, c) = (
            package("a", "version = '1.0.0'\npublish = false"),
            package("b", "version = '1.0.0'\npublish = []"),
            package("c", "version = '1.0.0'\npublish = ['crates-io']"),
        );
        let files = [("a/Cargo.toml", a.as_str()), ("b/Cargo.toml", b.as_str()), ("c/Cargo.toml", c.as_str())];
        assert_eq!(find(root, &files).unwrap(), ["a a 1.0.0 unpublished", "b b 1.0.0 unpublished", "c c 1.0.0"]);
    }

    #[test]
    fn exclude_takes_what_a_glob_found_but_not_what_is_named() {
        let root = "[workspace]\nmembers = ['crates/*', 'tools/x']\nexclude = ['crates/old', 'tools']\n";
        let (old, new, x) = (package("old", "version = '1.0.0'"), package("new", "version = '1.0.0'"), package("x", "version = '1.0.0'"));
        let files = [("crates/old/Cargo.toml", old.as_str()), ("crates/new/Cargo.toml", new.as_str()), ("tools/x/Cargo.toml", x.as_str())];
        assert_eq!(find(root, &files).unwrap(), ["crates/new new 1.0.0", "tools/x x 1.0.0"]);
    }

    #[test]
    fn path_dependencies_inside_the_workspace_are_members() {
        let root = "[workspace]\nmembers = ['app']\n[workspace.dependencies]\nshared = { path = 'libs/shared' }\n";
        let app = package(
            "app",
            "version = '1.0.0'\n[dependencies]\nlocal = { path = '../libs/local' }\nshared = { workspace = true }\noutside = { path = '../../elsewhere' }\n\
             [target.'cfg(unix)'.dev-dependencies]\nunix = { path = 'unix' }\n",
        );
        let (local, shared, unix) =
            (package("local", "version = '2.0.0'"), package("shared", "version = '3.0.0'"), package("unix", "version = '4.0.0'"));
        let files = [
            ("app/Cargo.toml", app.as_str()),
            ("libs/local/Cargo.toml", local.as_str()),
            ("libs/shared/Cargo.toml", shared.as_str()),
            ("app/unix/Cargo.toml", unix.as_str()),
        ];
        assert_eq!(
            find(root, &files).unwrap(),
            ["app app 1.0.0", "app/unix unix 4.0.0", "libs/local local 2.0.0", "libs/shared shared 3.0.0"]
        );
    }

    #[test]
    fn a_virtual_workspace_without_a_version_names_every_member_with_one() {
        let root = "[workspace]\nmembers = ['./rustls', 'examples/../bogo']\n";
        let (rustls, bogo) = (package("rustls", "version = '0.23.29'"), package("bogo", "version = '0.1.0'\npublish = false"));
        let files = [("rustls/Cargo.toml", rustls.as_str()), ("bogo/Cargo.toml", bogo.as_str())];
        assert_eq!(find(root, &files).unwrap(), ["bogo bogo 0.1.0 unpublished", "rustls rustls 0.23.29"]);
    }

    #[test]
    fn what_cannot_be_read_is_an_error() {
        let err = |root: &str, files: &[(&str, &str)]| find(root, files).unwrap_err().to_string();
        assert_eq!(err("[workspace]\nmembers = 'a'\n", &[]), "workspace.members isn't a list");
        assert_eq!(err("[workspace]\nexclude = [1]\n", &[]), "workspace.exclude has an entry that isn't a path");
        assert_eq!(err("[workspace]\nmembers = ['crates/**']\n", &[]), "workspace.members `crates/**`: a `**` glob isn't read");
        let bad = package("a", "version = '1.0'");
        assert_eq!(
            err("[workspace]\nmembers = ['a']\n", &[("a/Cargo.toml", &bad)]),
            "a/Cargo.toml: version `1.0`: unexpected end of input while parsing minor version number"
        );
        assert_eq!(
            err("[workspace]\nmembers = ['a']\n", &[("a/Cargo.toml", "not toml")]).lines().next(),
            Some("a/Cargo.toml: TOML parse error at line 1, column 5")
        );
        assert_eq!(
            err("[workspace]\nmembers = ['a']\n", &[("a/Cargo.toml", "[package]\nversion = '1.0.0'")]),
            "a/Cargo.toml: the package has no name"
        );
    }

    #[test]
    fn a_link_back_up_ends() {
        // `a/a` links to `a`: every path under it reads the same manifest.
        let read =
            |_: &str| -> Result<Option<String>, Error> { Ok(Some("[package]\nname = 'a'\n[dependencies]\na = { path = 'a' }\n".into())) };
        let dirs = |_: &str| -> Result<Vec<String>, Error> { Ok(Vec::new()) };
        let err = own_versions("[workspace]\nmembers = ['a']\n", &Version::new(1, 0, 0), read, dirs).unwrap_err().to_string();
        assert_eq!(err, "a member's path has more than 64 parts: a/a/a/...");
    }

    /// The error for `members`, when every directory holds the directories `names` and every manifest is `manifest`.
    fn everywhere(members: &[String], names: &[String], manifest: Option<&str>) -> String {
        let root = format!("[workspace]\nmembers = {members:?}\n");
        let read = |_: &str| -> Result<Option<String>, Error> { Ok(manifest.map(str::to_owned)) };
        let dirs = |_: &str| -> Result<Vec<String>, Error> { Ok(names.to_vec()) };
        own_versions(&root, &Version::new(1, 0, 0), read, dirs).unwrap_err().to_string()
    }

    #[test]
    fn globs_through_links_back_up_stop_at_the_limit() {
        // Two links to `.` double the paths with each star: 2^20 here.
        let links = ["l1".to_owned(), "l2".to_owned()];
        assert_eq!(everywhere(&[["*"; 20].join("/")], &links, None), "more than 10000 members");
        // What the globs pass through counts too: nothing is at the end of this one.
        assert_eq!(everywhere(&[format!("{}/x*", ["l*"; 20].join("/"))], &links, None), "more than 10000 members");
        assert_eq!(everywhere(&[["*"; 65].join("/")], &links, None), "a member's path has more than 64 parts: */*/*/...");
    }

    #[test]
    fn the_limits_are_on_all_globs_together() {
        let names: Vec<String> = (0..100).map(|i| format!("d{i}")).collect();
        assert_eq!(everywhere(&vec!["*".to_owned(); 200], &names, None), "more than 10000 members");
        assert_eq!(
            everywhere(&vec!["x*".to_owned(); 1001], &names, None),
            "the globs in workspace.members look at more than 100000 directories"
        );
    }

    #[test]
    fn a_long_manifest_at_many_paths_stops_at_the_limit() {
        let names: Vec<String> = (0..40).map(|i| format!("d{i}")).collect();
        let manifest = format!("[package]\nname = 'a'\n# {}\n", "x".repeat(1 << 19));
        assert_eq!(everywhere(&["*".to_owned()], &names, Some(&manifest)), "the members' manifests are more than 16 MiB");
    }

    #[test]
    fn long_paths_and_globs_are_refused_before_they_cost_anything() {
        let too_long = "a path in a manifest has 5000 bytes, and at most 4096 are read";
        // Each `[` without a `]` was looked for to the end of the entry.
        assert_eq!(everywhere(&["[".repeat(5000)], &[], None), too_long);
        assert_eq!(
            everywhere(&["[".repeat(256)], &[], None),
            "a glob in workspace.members has a part of 256 bytes, and at most 255 are read"
        );
        let root = |exclude: &str, shared: &str| {
            format!("[workspace]\nmembers = ['a']\nexclude = ['{exclude}']\n[workspace.dependencies]\nv = {{ path = '{shared}' }}\n")
        };
        let long = "x".repeat(5000);
        let (inherits, own) = (
            package("a", "version = '1.0.0'\n[dependencies]\nv.workspace = true"),
            package("a", &format!("version = '1.0.0'\n[dependencies]\nv = {{ path = '{long}' }}")),
        );
        let err = |root: &str, a: &str| find(root, &[("a/Cargo.toml", a)]).unwrap_err().to_string();
        assert_eq!(err(&root("e", &long), &inherits), too_long);
        assert_eq!(err(&root("e", "v"), &own), too_long);
        assert_eq!(err(&root(&long, "v"), &inherits), too_long);
    }

    #[test]
    fn a_path_dependency_too_deep_is_refused_unless_excluded() {
        let a = package("a", &format!("version = '1.0.0'\n[dependencies]\nv = {{ path = '../v/{}' }}", ["d"; 64].join("/")));
        let files = [("a/Cargo.toml", a.as_str())];
        let deep = find("[workspace]\nmembers = ['a']\n", &files).unwrap_err().to_string();
        assert_eq!(deep, "a member's path has more than 64 parts: v/d/d/...");
        assert_eq!(find("[workspace]\nmembers = ['a']\nexclude = ['v']\n", &files).unwrap(), ["a a 1.0.0"]);
    }

    #[test]
    fn a_member_named_outright_needs_a_manifest() {
        let missing = |path: &str| format!("{path}/Cargo.toml: not found, but a `members` entry or a path dependency names it");
        assert_eq!(find("[workspace]\nmembers = ['gone']\n", &[]).unwrap_err().to_string(), missing("gone"));
        // Also when a glob found the directory first.
        let a = package("a", "version = '1.0.0'\n[dependencies]\nb = { path = '../b' }");
        let files = [("c/a/Cargo.toml", a.as_str()), ("c/b/README.md", "no manifest")];
        assert_eq!(find("[workspace]\nmembers = ['c/*']\n", &files).unwrap_err().to_string(), missing("c/b"));
        assert_eq!(find("[workspace]\nmembers = ['c/*']\nexclude = ['c/b']\n", &files).unwrap(), ["c/a a 1.0.0"]);
    }

    #[test]
    fn a_glob_matches_one_part_as_cargos_does() {
        for (pattern, name) in [
            ("*", "gix"),
            ("gix-*", "gix-actor"),
            ("gix-?", "gix-a"),
            ("[a-c]x", "bx"),
            ("[!a]x", "bx"),
            ("*-*-*", "a-b-c"),
            ("[]]", "]"),
            ("a[", "a["),
        ] {
            assert!(matches(&tokens(pattern), name), "{pattern} {name}");
        }
        for (pattern, name) in [("gix-*", "gix"), ("?", "ab"), ("[a-c]x", "dx"), ("[!a]x", "ax"), ("*x", "xa"), ("a*b*c", "abcb")] {
            assert!(!matches(&tokens(pattern), name), "{pattern} {name}");
        }
        assert!(!matches(&tokens(&"*a".repeat(50)), &"a".repeat(49)), "many `*` take time in proportion, not more");
    }

    #[test]
    fn the_note_names_each_member() {
        let member = |name: &str, version: &str, publish| Member {
            path: name.into(),
            name: name.into(),
            version: Version::parse(version).unwrap(),
            publish,
        };
        let v = Version::new(0, 62, 0);
        assert_eq!(note(&v, &[]), None);
        assert_eq!(
            note(&v, &[member("gix", "0.91.0", true)]).unwrap(),
            "only the root's version, 0.62.0, was judged; 1 workspace member has a version of its own: gix 0.91.0"
        );
        assert_eq!(
            note(&v, &[member("gix", "0.91.0", true), member("tests", "0.0.1", false)]).unwrap(),
            "only the root's version, 0.62.0, was judged; 2 workspace members have versions of their own: gix 0.91.0, \
             tests 0.0.1 (publish = false)"
        );
    }

    /// The packages of `root` with these other manifests, each a path and its text.
    fn crates(root: &str, files: &[(&str, &str)]) -> Result<Vec<Package>, String> {
        let read = |path: &str| Ok(files.iter().find(|(p, _)| *p == path).map(|(_, text)| (*text).to_owned()));
        packages::<Error>(root, read, |_| Ok(Vec::new())).map_err(|e| e.to_string())
    }

    #[test]
    fn a_package_has_its_own_version_or_the_roots() {
        let root = "[workspace]\nmembers = ['a', 'b', 'c']\n[workspace.package]\nversion = '2.0.0'\npublish = false\n\
                    [package]\nname = 'root'\nversion.workspace = true\n";
        let files = [
            // The same number as the root's, and still its own.
            ("a/Cargo.toml", "[package]\nname = 'a'\nversion = '2.0.0'"),
            ("b/Cargo.toml", "[package]\nname = 'b'\nversion.workspace = true\npublish.workspace = true"),
            ("c/Cargo.toml", "[package]\nname = 'c'"),
        ];
        let found = crates(root, &files).unwrap();
        let found: Vec<_> = found.iter().map(|p| (p.manifest(), p.version.to_string(), p.own_version, p.publish)).collect();
        assert_eq!(
            found,
            [
                ("Cargo.toml".into(), "2.0.0".into(), false, true),
                ("a/Cargo.toml".into(), "2.0.0".into(), true, true),
                ("b/Cargo.toml".into(), "2.0.0".into(), false, false),
                ("c/Cargo.toml".into(), "0.0.0".into(), true, false),
            ]
        );
        // The root package's version is the root's, unless the members have one apart from it.
        let own = |root: &str| crates(root, &[]).unwrap()[0].own_version;
        assert!(!own("[package]\nname = 'r'\nversion = '1.0.0'"), "no workspace");
        assert!(!own("[workspace]\n[package]\nname = 'r'\nversion = '1.0.0'"));
        assert!(own("[workspace.package]\nversion = '2.0.0'\n[package]\nname = 'r'\nversion = '1.0.0'"));
        assert_eq!(crates("[workspace]", &[]).unwrap(), []);
    }

    #[test]
    fn publish_is_read_in_every_form() {
        let publish = |line: &str| {
            crates(&format!("[workspace.package]\npublish = []\n[package]\nname = 'r'\nversion = '1.0.0'\n{line}"), &[])
                .map(|p| p[0].publish)
        };
        for yes in ["", "publish = true", "publish = ['crates-io']"] {
            assert_eq!(publish(yes), Ok(true), "{yes}");
        }
        for no in ["publish = false", "publish = []", "publish.workspace = true"] {
            assert_eq!(publish(no), Ok(false), "{no}");
        }
        assert!(publish("publish = 'false'").is_err());
        assert!(crates("[package]\nname = 'r'\nversion = '1.0.0'\npublish.workspace = true", &[]).is_err());
    }

    #[test]
    fn a_package_that_cannot_be_judged_is_an_error() {
        let refused = |member: &str| crates("[workspace]\nmembers = ['a']", &[("a/Cargo.toml", member)]).unwrap_err();
        for (member, why) in [
            ("[package]\nname = 'a'\nversion.workspace = true", "a/Cargo.toml: it takes the workspace's version, and there is none"),
            ("[package]\nname = 'a'\nversion = 1", "a/Cargo.toml: the version is neither written out nor the workspace's"),
            ("[package]\nname = 'a'\nversion = '1'", "a/Cargo.toml: version `1`"),
            ("[package]\nversion = '1.0.0'", "a/Cargo.toml: the package has no name"),
            ("[package", "a/Cargo.toml: TOML parse error"),
        ] {
            assert!(refused(member).starts_with(why), "{member}: {}", refused(member));
        }
        for name in ["", "-a", "a b", "a;b", "$(a)", "a\\nmode=release", "a/b", "a.b", "{version}"] {
            assert!(refused(&format!("[package]\nname = \"{name}\"\nversion = '1.0.0'")).contains("isn't a package name"), "{name}");
        }
        let a = "[package]\nname = 'a'\nversion = '1.0.0'";
        let twice = crates("[workspace]\nmembers = ['a', 'b']", &[("a/Cargo.toml", a), ("b/Cargo.toml", a)]).unwrap_err();
        assert_eq!(twice, "b/Cargo.toml: another member is named `a` too");
        let outside = crates("[workspace]\nmembers = ['../a']", &[("../a/Cargo.toml", a)]).unwrap_err();
        assert_eq!(outside, "../a/Cargo.toml: a member outside the workspace root can't be judged");
    }
}
