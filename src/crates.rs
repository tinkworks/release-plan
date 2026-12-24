//! The decision for every crate of a workspace, each by its own version and tags. No git, no files.
//!
//! [`members::packages`] finds the crates, [`previous`] what version each had before, and [`decide_all`] decides. A
//! crate that takes the workspace's version follows the root: it is released with the root's version, under its tag.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use semver::Version;
use toml::{Table, Value};

use crate::decide::{Decision, Event, Policy, decide_crate};
use crate::members::{self, Package, Written};
use crate::{CrateTagFormat, Error, TagFormat, manifest};

/// What a change did to a manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touch {
    /// It wasn't there before.
    Added,
    /// It was there, and still is.
    Changed,
    /// It is gone.
    Deleted,
}

/// The versions before a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Previous {
    /// The root's, if it had one; `None` too when no crate that can be published follows it now.
    pub root: Option<Version>,
    /// Each crate's, in the order they were given in; `None` for one that had none.
    pub crates: Vec<Option<Version>>,
}

/// The version each of `packages` had before the change: what its own manifest came to then, written out or taken from
/// the workspace it was in.
///
/// A crate is known by its name. It is looked for where it is now, then among the members the workspace had, then in
/// the manifests that are gone. So one that moved, or became the root package, keeps its version. A new crate has none,
/// and when it follows the root it gets the root's, whose release it is part of. A crate that can't be published isn't
/// looked up, and has none.
///
/// Paths are from the workspace root. `touched` has every `Cargo.toml` the change touched, those outside the root as
/// `../…`, and `read` gives the text one had before. The others are as they were: `now` gives a manifest's text in the
/// checkout, `None` when there is none, and `dirs` the names of the directories in one, none when it isn't there.
///
/// # Errors
///
/// When a version before can't be known: a manifest that can't be read, a version taken from a workspace that had none,
/// a crate at two versions, or a crate that isn't where it was while the members before can't be found; or what `read`,
/// `now` and `dirs` return.
pub fn previous<E: From<Error>>(
    packages: &[Package],
    touched: &BTreeMap<String, Touch>,
    mut read: impl FnMut(&str) -> Result<String, E>,
    mut now: impl FnMut(&str) -> Result<Option<String>, E>,
    mut dirs: impl FnMut(&str) -> Result<Vec<String>, E>,
) -> Result<Previous, E> {
    let up = touched.keys().map(|path| path.split('/').take_while(|part| *part == "..").count()).max().unwrap_or(0);
    let mut earlier = Earlier { touched, up, read: &mut read, now: &mut now, dirs: &mut dirs, tables: BTreeMap::new(), members: None };
    let mut root = None;
    if packages.iter().any(|p| p.publish && !p.own_version)
        && let Some(text) = earlier.text("Cargo.toml")?
    {
        root = manifest::find_version(&text).map_err(|e| before("Cargo.toml", e))?;
    }
    let mut crates = Vec::with_capacity(packages.len());
    for package in packages {
        let version = if package.publish { earlier.version_of(package)? } else { None };
        crates.push(if package.publish && !package.own_version { version.or_else(|| root.clone()) } else { version });
    }
    Ok(Previous { root, crates })
}

fn before(path: &str, e: Error) -> Error {
    Error(format!("{} before the change: {e}", path.escape_debug()))
}

/// The manifests as they were before the change.
struct Earlier<'a, E> {
    touched: &'a BTreeMap<String, Touch>,
    /// How many directories above the root the repository is known to reach. Nothing further up is read.
    up: usize,
    read: &'a mut dyn FnMut(&str) -> Result<String, E>,
    now: &'a mut dyn FnMut(&str) -> Result<Option<String>, E>,
    dirs: &'a mut dyn FnMut(&str) -> Result<Vec<String>, E>,
    /// Those parsed so far.
    tables: BTreeMap<String, Option<Rc<Table>>>,
    /// The path of each member the workspace had, and its package's name, once they were needed.
    members: Option<Vec<(String, String)>>,
}

/// What stopped the walk through the members before: their manifests, or the caller's own error.
enum Stopped<E> {
    Manifests(Error),
    Caller(E),
}

impl<E> From<Error> for Stopped<E> {
    fn from(e: Error) -> Self {
        Stopped::Manifests(e)
    }
}

impl<E: From<Error>> Earlier<'_, E> {
    fn text(&mut self, path: &str) -> Result<Option<String>, E> {
        match self.touched.get(path) {
            None => (self.now)(path),
            Some(Touch::Added) => Ok(None),
            Some(Touch::Changed | Touch::Deleted) => (self.read)(path).map(Some),
        }
    }

    fn table(&mut self, path: &str) -> Result<Option<Rc<Table>>, E> {
        if let Some(known) = self.tables.get(path) {
            return Ok(known.clone());
        }
        let table = match self.text(path)? {
            Some(text) => Some(Rc::new(manifest::parse(&text).map_err(|e| before(path, e))?)),
            None => None,
        };
        self.tables.insert(path.to_owned(), table.clone());
        Ok(table)
    }

    /// The version `package` had, `None` when it had none or wasn't there.
    fn version_of(&mut self, package: &Package) -> Result<Option<Version>, E> {
        let path = package.manifest();
        if let Some((name, version)) = self.package(&path)?
            && name == package.name
        {
            return Ok(version);
        }
        let mut places: Vec<String> =
            self.members()?.iter().filter(|(_, name)| *name == package.name).map(|(path, _)| path.clone()).collect();
        if places.is_empty() {
            // It may have been outside the workspace. A file that is gone and was no member can be anything, such as a
            // test's or a template, so one that can't be read is passed over.
            let gone = self.touched.iter().filter(|(_, touch)| **touch == Touch::Deleted).map(|(path, _)| path);
            for path in gone {
                let Ok(text) = (self.read)(path) else { continue };
                let Ok(table) = manifest::parse(&text) else { continue };
                if table.get("package").and_then(|p| p.get("name")).and_then(Value::as_str) == Some(&package.name) {
                    places.push(path.clone());
                }
            }
        }
        let mut found: Option<(String, Option<Version>)> = None;
        for place in places {
            let Some((_, version)) = self.package(&place)? else { continue };
            if let Some((other, earlier)) = &found
                && *earlier != version
            {
                let (other, place) = (other.escape_debug(), place.escape_debug());
                return Err(Error(format!("{} had different versions in {other} and {place} before the change", package.name)).into());
            }
            found = Some((place, version));
        }
        Ok(found.and_then(|(_, version)| version))
    }

    /// The package a manifest had: its name and version.
    fn package(&mut self, path: &str) -> Result<Option<(String, Option<Version>)>, E> {
        let Some(table) = self.table(path)? else { return Ok(None) };
        Ok(match members::identity(&table).map_err(|e| before(path, e))? {
            None => None,
            Some((name, Written::Own(version))) => Some((name, Some(version))),
            Some((name, Written::Missing)) => Some((name, None)),
            Some((name, Written::Workspace)) => Some((name, Some(self.workspace_version(path, &table)?))),
        })
    }

    /// The version of the workspace that the package at `path` was in: the one its `package.workspace` names, or the
    /// nearest at or above it. Members can keep their manifests while the workspace around them changes.
    fn workspace_version(&mut self, path: &str, table: &Table) -> Result<Version, E> {
        let mut dir = members::normal(path, &[]);
        dir.pop();
        let mut homes = Vec::new();
        if let Some(named) = table.get("package").and_then(|p| p.get("workspace")).and_then(Value::as_str) {
            homes.push(members::normal(named, &dir));
        } else {
            homes.push(dir.clone());
            while dir.last().is_some_and(|last| last != "..") {
                dir.pop();
                homes.push(dir.clone());
            }
            while dir.len() < self.up {
                dir.push("..".into());
                homes.push(dir.clone());
            }
        }
        for mut home in homes {
            if home.iter().take_while(|part| *part == "..").count() > self.up {
                break;
            }
            home.push("Cargo.toml".into());
            let home = home.join("/");
            let Some(manifest) = self.table(&home)? else { continue };
            let Some(workspace) = manifest.get("workspace") else { continue };
            let Some(version) = workspace.get("package").and_then(|p| p.get("version")).and_then(Value::as_str) else { break };
            return Ok(manifest::parse_version(version).map_err(|e| before(&home, e))?);
        }
        Err(before(path, Error("it took the workspace's version, and there was none".into())).into())
    }

    /// The members the workspace had, found as they are now, among the manifests and directories of then.
    fn members(&mut self) -> Result<&[(String, String)], E> {
        let found = match self.members.take() {
            Some(known) => known,
            None => self.find_members()?,
        };
        Ok(self.members.insert(found))
    }

    fn find_members(&mut self) -> Result<Vec<(String, String)>, E> {
        let mut found = Vec::new();
        let Some(root) = self.text("Cargo.toml")? else { return Ok(found) };
        let table = manifest::parse(&root).map_err(|e| before("Cargo.toml", e))?;
        let mut visit = |path: &str, member: &Table| {
            if let Some(name) = member.get("package").and_then(|p| p.get("name")).and_then(Value::as_str) {
                found.push((if path == "." { "Cargo.toml".into() } else { format!("{path}/Cargo.toml") }, name.to_owned()));
            }
            Ok(())
        };
        let Some(workspace) = table.get("workspace") else {
            visit(".", &table)?;
            return Ok(found);
        };
        let touched = self.touched;
        let (read, now, dirs) = (&mut *self.read, &mut *self.now, &mut *self.dirs);
        // A member that was named and had no manifest was no crate, so it is as good as an empty one, not an error.
        let text = |path: &str| {
            let text = match touched.get(path) {
                None => now(path).map_err(Stopped::Caller)?,
                Some(Touch::Added) => None,
                Some(Touch::Changed | Touch::Deleted) => Some(read(path).map_err(Stopped::Caller)?),
            };
            Ok(Some(text.unwrap_or_default()))
        };
        // The directories of today, and those of the manifests that were there. One that is new has no manifest then.
        let dirs = |dir: &str| {
            let mut names: BTreeSet<String> = dirs(dir).map_err(Stopped::Caller)?.into_iter().collect();
            let below = |path: &str| {
                let rest = if dir == "." { path } else { path.strip_prefix(dir)?.strip_prefix('/')? };
                rest.split_once('/').map(|(name, _)| name.to_owned())
            };
            names.extend(touched.iter().filter(|(_, touch)| **touch != Touch::Added).filter_map(|(path, _)| below(path)));
            Ok(names.into_iter().collect())
        };
        match members::walk(&root, &table, workspace, text, dirs, visit) {
            Ok(()) => Ok(found),
            Err(Stopped::Caller(e)) => Err(e),
            Err(Stopped::Manifests(e)) => Err(Error(format!("the members before the change: {e}")).into()),
        }
    }
}

/// What a pull request brings besides versions.
#[derive(Clone, Debug)]
pub struct PullRequest {
    /// Its branch is a release branch.
    pub release: bool,
    /// A changed file that decides how releases are built.
    pub build_change: Option<String>,
}

/// One crate, and what is decided for it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CrateDecision {
    /// The crate.
    pub package: Package,
    /// The version it had before, if it had one and can be published.
    pub before: Option<Version>,
    /// What to do, why, and its tag.
    pub decision: Decision,
}

/// Decides for each of `packages`, whose versions were `previous`, in the same order: what a push to the main branch
/// releases, or with `pull_request` what to rehearse of one. Only a version that the change raised is released.
///
/// `tags` are every tag's names. The crates that follow the root have tags in `root_format`, the others in
/// `crate_format`.
///
/// # Errors
///
/// When there is no crate, or as [`decide_crate`], [`TagFormat::tagged`] and [`CrateTagFormat::tagged`] for any one of
/// them: then nothing is decided for the others either. Also when a crate takes the root's version at another version
/// than it had, and the root's stayed the same: that release is made already or was given up, without this crate.
pub fn decide_all(
    packages: &[Package],
    previous: &Previous,
    tags: &[String],
    root_format: &TagFormat,
    crate_format: &CrateTagFormat,
    pull_request: Option<&PullRequest>,
) -> Result<Vec<CrateDecision>, Error> {
    if packages.is_empty() {
        return Err(Error("the workspace has no crate".into()));
    }
    let Previous { root, crates: before } = previous;
    if packages.len() != before.len() {
        return Err(Error(format!("{} crates, but {} versions before", packages.len(), before.len())));
    }
    let names: BTreeSet<&str> = tags.iter().map(String::as_str).collect();
    let own = packages.iter().filter(|p| p.own_version).map(|p| crate_format.of(&p.name)).collect::<Result<Vec<_>, _>>()?;
    let follows = packages.iter().any(|p| p.publish && !p.own_version);
    if follows && own.contains(root_format) {
        return Err(Error(format!("the tag format `{root_format}` is also one of a crate with its own version")));
    }
    let mut root_tagged = None;
    let mut decided = Vec::with_capacity(packages.len());
    for (package, before) in packages.iter().zip(before) {
        let Package { name, version, .. } = package;
        let at = |e: Error| Error(format!("{name} ({}): {e}", package.manifest().escape_debug()));
        if let Some(before) = before
            && !package.own_version
            && package.publish
            && before != version
            && root.as_ref() == Some(version)
        {
            let why = format!("it went from {before} to the root's version, {version}, which stayed the same: raise the root's too");
            return Err(at(Error(why)));
        }
        let format = if package.own_version { crate_format.of(name).map_err(at)? } else { root_format.clone() };
        let tagged = if !package.publish {
            None
        } else if before.as_ref() == Some(version) {
            // Nothing is released, so the tag only adds to the reason.
            Some(names.contains(format.name(version).as_str()))
        } else if package.own_version {
            Some(crate_format.tagged(name, version, names.iter().copied()).map_err(at)?)
        } else if let Some(known) = root_tagged {
            Some(known)
        } else {
            // The crates' own tags say nothing about the root's format.
            let others: Vec<&str> = names.iter().copied().filter(|tag| !own.iter().any(|f| f.version(tag).is_some())).collect();
            root_tagged = Some(root_format.tagged(version, others).map_err(at)?);
            root_tagged
        };
        let (before_, policy) = (before.clone(), Policy::Raised);
        let event = match pull_request {
            None => Event::Push { before: before_, tagged, policy },
            Some(PullRequest { release, build_change }) => {
                Event::PullRequest { release: *release, build_change: build_change.clone(), before: before_, tagged, policy }
            }
        };
        let decision = decide_crate(version, package.publish, &event, &format).map_err(at)?;
        decided.push(CrateDecision { package: package.clone(), before: before.clone(), decision });
    }
    Ok(decided)
}

/// The decisions as four `key=value` lines, ready for `$GITHUB_OUTPUT`:
///
/// - `mode`: `release` when any crate is, else `dry-run` when any is, else `skip`.
/// - `why`: how many and which, for people.
/// - `crates`: a JSON list with every crate.
/// - `matrix`: `{"include": […]}` with the crates that aren't skipped, for `strategy.matrix`. GitHub refuses an empty
///   one, so the job needs an `if` on `mode`.
#[cfg(feature = "cli")]
pub fn output(decided: &[CrateDecision]) -> String {
    use crate::Mode;
    use serde_json::{Value, json};

    let row = |c: &CrateDecision| {
        json!({
            "name": c.package.name,
            "path": c.package.path,
            "own_version": c.package.own_version,
            "mode": c.decision.mode.to_string(),
            "why": c.decision.why,
            "before": c.before.as_ref().map(Version::to_string),
            "version": c.decision.version.to_string(),
            "tag": c.decision.tag,
            "prerelease": !c.decision.version.pre.is_empty(),
        })
    };
    let acting: Vec<&CrateDecision> = decided.iter().filter(|c| c.decision.mode != Mode::Skip).collect();
    let mode = [Mode::Release, Mode::DryRun].into_iter().find(|m| acting.iter().any(|c| c.decision.mode == *m)).unwrap_or(Mode::Skip);
    let named: Vec<String> = acting.iter().map(|c| format!("{} {}", c.package.name, c.decision.version)).collect();
    let of = format!("{} {}", decided.len(), if decided.len() == 1 { "crate" } else { "crates" });
    let why = match mode {
        Mode::Skip => format!("nothing to release or rehearse in {of}"),
        Mode::Release => format!("release {} of {of}: {}", acting.len(), named.join(", ")),
        Mode::DryRun => format!("rehearse {} of {of}: {}", acting.len(), named.join(", ")),
    };
    let all: Vec<Value> = decided.iter().map(row).collect();
    let matrix = json!({ "include": acting.into_iter().map(row).collect::<Vec<_>>() });
    // JSON has every line break in a string escaped, so each value is one line.
    format!("mode={mode}\nwhy={why}\ncrates={}\nmatrix={matrix}\n", Value::Array(all))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mode;

    const ROOT: &str = "[workspace]\nmembers = ['crates/*']\n[workspace.package]\nversion = '2.0.0'\n";

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn package(name: &str, version: &str, own_version: bool, publish: bool) -> Package {
        // `Package` is built from a manifest everywhere else.
        let path = format!("crates/{name}");
        Package { path, name: name.into(), version: v(version), own_version, publish }
    }

    fn own(name: &str, version: &str) -> Package {
        package(name, version, true, true)
    }

    fn manifest(name: &str, version: &str) -> String {
        format!("[package]\nname = '{name}'\nversion = '{version}'")
    }

    /// The versions before, where each touched path has the text it had. The root is `ROOT` unless it was touched.
    fn before(packages: &[Package], touched: &[(&str, Touch, &str)]) -> Result<Vec<Option<String>>, String> {
        let map = touched.iter().map(|(path, touch, _)| ((*path).to_owned(), *touch)).collect();
        let read = |path: &str| {
            let (_, touch, text) = touched.iter().find(|(p, ..)| *p == path).expect("only touched manifests are read");
            assert_ne!(*touch, Touch::Added, "{path} had no text");
            Ok((*text).to_owned())
        };
        let now = |path: &str| {
            assert!(!touched.iter().any(|(p, ..)| *p == path), "{path} isn't as it was");
            let package = packages.iter().find(|p| p.manifest() == path);
            Ok(match package {
                _ if path == "Cargo.toml" => Some(ROOT.to_owned()),
                Some(p) if p.own_version => Some(manifest(&p.name, &p.version.to_string())),
                Some(p) => Some(inherits(&p.name)),
                None => None,
            })
        };
        let dirs = |dir: &str| Ok(if dir == "crates" { packages.iter().map(|p| p.name.clone()).collect() } else { Vec::new() });
        let found = previous::<Error>(packages, &map, read, now, dirs).map_err(|e| e.to_string())?;
        Ok(found.crates.into_iter().map(|v| v.map(|v| v.to_string())).collect())
    }

    fn inherits(name: &str) -> String {
        format!("[package]\nname = '{name}'\nversion.workspace = true")
    }

    fn one(package: Package, touched: &[(&str, Touch, &str)]) -> Result<Option<String>, String> {
        before(&[package], touched).map(|mut found| found.remove(0))
    }

    #[test]
    fn only_touched_manifests_are_read_for_the_version_before() {
        assert_eq!(one(own("a", "1.1.0"), &[]), Ok(Some("1.1.0".into())), "untouched: the same");
        let a = manifest("a", "1.0.0");
        assert_eq!(one(own("a", "1.1.0"), &[("crates/a/Cargo.toml", Touch::Changed, &a)]), Ok(Some("1.0.0".into())));
        assert_eq!(one(own("a", "1.1.0"), &[("crates/a/Cargo.toml", Touch::Added, "")]), Ok(None), "new");
        let none = "[package]\nname = 'a'";
        assert_eq!(one(own("a", "1.1.0"), &[("crates/a/Cargo.toml", Touch::Changed, none)]), Ok(None), "it had no version");
        // Another file with the crate's name that is no member isn't read, whatever is in it.
        let fixture = ("tests/x/Cargo.toml", Touch::Changed, "not toml");
        assert_eq!(one(own("a", "1.1.0"), &[("crates/a/Cargo.toml", Touch::Added, ""), fixture]), Ok(None));
    }

    #[test]
    fn a_follower_has_the_roots_version_before() {
        let follower = || package("f", "2.0.0", false, true);
        assert_eq!(one(follower(), &[]), Ok(Some("2.0.0".into())));
        let root = |text| ("Cargo.toml", Touch::Changed, text);
        assert_eq!(one(follower(), &[root("[workspace.package]\nversion = '1.9.0'")]), Ok(Some("1.9.0".into())));
        // It took a version, and there was none it could have been.
        let none = "crates/f/Cargo.toml before the change: it took the workspace's version, and there was none";
        assert_eq!(one(follower(), &[root("[workspace]")]).unwrap_err(), none);
        assert_eq!(one(follower(), &[("Cargo.toml", Touch::Added, "")]).unwrap_err(), none);
        assert_eq!(
            one(follower(), &[root("[workspace]\n[package]\nname = 'r'\nversion = '1.0.0'")]).unwrap_err(),
            none,
            "not the members'"
        );
        // A new one gets the root's, whose release it is part of.
        let new = ("crates/f/Cargo.toml", Touch::Added, "");
        assert_eq!(one(follower(), &[new]), Ok(Some("2.0.0".into())));
        assert_eq!(one(follower(), &[new, root("[workspace.package]\nversion = '1.9.0'")]), Ok(Some("1.9.0".into())));
        assert_eq!(one(follower(), &[new, root("[workspace]")]), Ok(None), "the root had no version");
        assert_eq!(one(follower(), &[new, ("Cargo.toml", Touch::Added, "")]), Ok(None));
        assert!(one(follower(), &[root("not toml")]).unwrap_err().starts_with("Cargo.toml before the change: "));
        // One that took the workspace's version and now has its own.
        let took = ("crates/a/Cargo.toml", Touch::Changed, "[package]\nname = 'a'\nversion.workspace = true");
        assert_eq!(one(own("a", "2.1.0"), &[took]), Ok(Some("2.0.0".into())));
        assert_eq!(one(own("a", "2.1.0"), &[took, root("[workspace.package]\nversion = '1.9.0'")]), Ok(Some("1.9.0".into())));
        let err = one(own("a", "2.1.0"), &[took, root("[workspace]")]).unwrap_err();
        assert_eq!(err, "crates/a/Cargo.toml before the change: it took the workspace's version, and there was none");
    }

    #[test]
    fn a_crate_that_starts_to_follow_had_its_own_version() {
        let follower = || package("a", "2.0.0", false, true);
        let was = manifest("a", "0.5.0");
        let root = ("Cargo.toml", Touch::Changed, "[workspace.package]\nversion = '1.9.0'");
        assert_eq!(one(follower(), &[("crates/a/Cargo.toml", Touch::Changed, &was)]), Ok(Some("0.5.0".into())));
        assert_eq!(one(follower(), &[("crates/a/Cargo.toml", Touch::Changed, &was), root]), Ok(Some("0.5.0".into())));
        // It moved too.
        let moved = [("crates/a/Cargo.toml", Touch::Added, ""), ("crates/old/Cargo.toml", Touch::Deleted, was.as_str())];
        assert_eq!(one(follower(), &moved), Ok(Some("0.5.0".into())));
        // Without a version it couldn't be published: as good as new.
        let none = ("crates/a/Cargo.toml", Touch::Changed, "[package]\nname = 'a'");
        assert_eq!(one(follower(), &[none]), Ok(Some("2.0.0".into())));
        // The root package has the version its manifest had, not the one its members took.
        let at_root = Package { path: ".".into(), ..follower() };
        let both = "[workspace.package]\nversion = '1.9.0'\n[package]\nname = 'a'\nversion = '0.5.0'";
        assert_eq!(one(at_root.clone(), &[("Cargo.toml", Touch::Changed, both)]), Ok(Some("0.5.0".into())));
        let member = ("crates/a/Cargo.toml", Touch::Deleted, was.as_str());
        assert_eq!(one(at_root, &[("Cargo.toml", Touch::Changed, ROOT), member]), Ok(Some("0.5.0".into())), "it was a member");
    }

    #[test]
    fn a_version_taken_from_a_workspace_is_the_one_the_crate_was_in() {
        let inherited = inherits("a");
        let nested = "[workspace]\nmembers = ['a']\n[workspace.package]\nversion = '0.3.0'";
        // A workspace in a directory of this one was taken apart. The crate's own manifest is as it was.
        let below = Package { path: "crates/x/a".into(), ..package("a", "2.0.0", false, true) };
        assert_eq!(one(below, &[("crates/x/Cargo.toml", Touch::Deleted, nested)]), Ok(Some("0.3.0".into())));
        // It came from another workspace, below the root or beside it.
        let came = |path, home, text| {
            one(
                own("a", "1.0.0"),
                &[("crates/a/Cargo.toml", Touch::Added, ""), (path, Touch::Deleted, &inherited), (home, Touch::Changed, text)],
            )
        };
        assert_eq!(came("old/a/Cargo.toml", "old/Cargo.toml", nested), Ok(Some("0.3.0".into())));
        assert_eq!(came("../old/a/Cargo.toml", "../old/Cargo.toml", nested), Ok(Some("0.3.0".into())));
        assert_eq!(came("../old/a/Cargo.toml", "../Cargo.toml", nested), Ok(Some("0.3.0".into())));
        assert!(came("../old/a/Cargo.toml", "../old/Cargo.toml", "[workspace]").unwrap_err().ends_with("and there was none"));
        // The whole workspace was one directory up.
        let up = [
            ("Cargo.toml", Touch::Added, ""),
            ("crates/a/Cargo.toml", Touch::Added, ""),
            ("../crates/a/Cargo.toml", Touch::Deleted, inherited.as_str()),
            ("../Cargo.toml", Touch::Deleted, nested),
        ];
        assert_eq!(one(package("a", "2.0.0", false, true), &up), Ok(Some("0.3.0".into())));
        // `package.workspace` names it.
        let named = "[package]\nname = 'a'\nversion.workspace = true\nworkspace = '../../ws'";
        let named = [("crates/a/Cargo.toml", Touch::Changed, named), ("ws/Cargo.toml", Touch::Changed, nested)];
        assert_eq!(one(own("a", "1.0.0"), &named), Ok(Some("0.3.0".into())));
    }

    #[test]
    fn a_manifest_that_is_gone_and_was_no_member_does_not_stop_a_new_crate() {
        let new = ("crates/a/Cargo.toml", Touch::Added, "");
        for text in ["{{x}}", "[package]\nname = 'a", "[package]", "[package]\nname = 'b'\nversion = 1"] {
            assert_eq!(one(own("a", "1.0.0"), &[new, ("tpl/Cargo.toml", Touch::Deleted, text)]), Ok(None), "{text}");
        }
        // One that was a member may have been this crate.
        let err = one(own("a", "1.0.0"), &[new, ("crates/x/Cargo.toml", Touch::Deleted, "{{x}}")]).unwrap_err();
        assert!(err.starts_with("the members before the change: crates/x/Cargo.toml: TOML parse error"), "{err}");
        // One that was named and had no manifest wasn't.
        let named = ("Cargo.toml", Touch::Changed, "[workspace]\nmembers = ['crates/a', 'crates/b']");
        assert_eq!(one(own("a", "1.0.0"), &[new, named]), Ok(None));
        // One that is still there, and no member any more, may have been it.
        let left = [
            new,
            ("Cargo.toml", Touch::Changed, "[workspace]\nmembers = ['b']"),
            ("b/Cargo.toml", Touch::Changed, "[package]\nname = 'a'\nversion = '0.9.0'"),
        ];
        assert_eq!(one(own("a", "1.0.0"), &left), Ok(Some("0.9.0".into())));
    }

    #[test]
    fn a_crate_that_moved_keeps_its_version_and_a_new_name_is_a_new_crate() {
        let (a, a2, b) = (manifest("a", "1.0.0"), manifest("a", "0.9.0"), manifest("b", "1.0.0"));
        let added = ("crates/a/Cargo.toml", Touch::Added, "");
        assert_eq!(one(own("a", "1.0.0"), &[added, ("old/a/Cargo.toml", Touch::Deleted, &a)]), Ok(Some("1.0.0".into())));
        assert_eq!(
            one(own("a", "1.0.0"), &[added, ("Cargo.toml", Touch::Changed, &a)]),
            Ok(Some("1.0.0".into())),
            "it was the root package"
        );
        assert_eq!(one(own("a", "1.0.0"), &[added, ("old/b/Cargo.toml", Touch::Deleted, &b)]), Ok(None));
        assert_eq!(one(own("a", "1.0.0"), &[("crates/a/Cargo.toml", Touch::Changed, &b)]), Ok(None), "renamed in place");
        // Two crates that swapped their directories.
        let swapped = [("crates/a/Cargo.toml", Touch::Changed, manifest("b", "3.0.0")), ("crates/b/Cargo.toml", Touch::Changed, a.clone())];
        let swapped: Vec<_> = swapped.iter().map(|(p, t, text)| (*p, *t, text.as_str())).collect();
        assert_eq!(before(&[own("a", "1.0.0"), own("b", "3.0.0")], &swapped), Ok(vec![Some("1.0.0".into()), Some("3.0.0".into())]));
        // Which one it was can't be told.
        let gone = |text| ("old/x/Cargo.toml", Touch::Deleted, text);
        let (a, a2) = (a.as_str(), a2.as_str());
        let err = one(own("a", "1.0.0"), &[added, gone(a2), ("old/a/Cargo.toml", Touch::Deleted, a)]).unwrap_err();
        assert_eq!(err, "a had different versions in old/a/Cargo.toml and old/x/Cargo.toml before the change");
        assert_eq!(one(own("a", "1.0.0"), &[added, gone(a), ("old/a/Cargo.toml", Touch::Deleted, a)]), Ok(Some("1.0.0".into())));
    }

    #[test]
    fn an_unreadable_version_before_is_an_error_unless_the_crate_is_never_released() {
        for bad in
            ["not toml", "[package]\nname = 'a'\nversion = '1'", "[package]\nname = 'a'\nversion = 1", "[package]\nversion = '1.0.0'"]
        {
            let touched = [("crates/a/Cargo.toml", Touch::Changed, bad)];
            let err = one(own("a", "1.1.0"), &touched).unwrap_err();
            assert!(err.starts_with("crates/a/Cargo.toml before the change: "), "{bad}: {err}");
            assert_eq!(one(package("a", "1.1.0", true, false), &touched), Ok(None), "{bad}");
        }
    }

    /// The modes and tags, for crates with these versions before.
    fn decided(
        crates: &[(Package, Option<&str>)],
        tags: &[&str],
        pull_request: Option<&PullRequest>,
    ) -> Result<Vec<(Mode, String)>, String> {
        let packages: Vec<_> = crates.iter().map(|(p, _)| p.clone()).collect();
        let root = crates.iter().find(|(p, _)| !p.own_version).and_then(|(_, b)| b.map(v));
        let before = Previous { root, crates: crates.iter().map(|(_, b)| b.map(v)).collect() };
        let tags: Vec<_> = tags.iter().map(|t| (*t).to_owned()).collect();
        let all = decide_all(&packages, &before, &tags, &TagFormat::default(), &CrateTagFormat::default(), pull_request);
        Ok(all.map_err(|e| e.to_string())?.into_iter().map(|c| (c.decision.mode, c.decision.tag)).collect())
    }

    #[test]
    fn each_crate_is_decided_by_its_own_version_and_tags() {
        let crates = [
            (own("raised", "1.1.0"), Some("1.0.0")),
            (own("same", "1.1.0"), Some("1.1.0")),
            (own("new", "0.1.0"), None),
            (own("out", "1.1.0"), Some("1.0.0")),
            (package("private", "1.1.0", true, false), None),
            (package("follower", "2.0.0", false, true), Some("1.9.0")),
            (package("second", "2.0.0", false, true), Some("1.9.0")),
        ];
        let tags = ["raised-v1.0.0", "out-v1.1.0", "v1.9.0"];
        let want = |act: Mode| {
            [
                (act, "raised-v1.1.0"),
                (Mode::Skip, "same-v1.1.0"),
                (act, "new-v0.1.0"),
                (Mode::Skip, "out-v1.1.0"),
                (Mode::Skip, "private-v1.1.0"),
                (act, "v2.0.0"),
                (act, "v2.0.0"),
            ]
            .map(|(mode, tag)| (mode, tag.to_owned()))
            .to_vec()
        };
        assert_eq!(decided(&crates, &tags, None), Ok(want(Mode::Release)));
        let pull = PullRequest { release: false, build_change: None };
        assert_eq!(decided(&crates, &tags, Some(&pull)), Ok(want(Mode::DryRun)));
    }

    #[test]
    fn the_roots_tags_and_the_crates_tags_are_told_apart() {
        let follower = [(package("f", "2.0.0", false, true), Some("1.9.0")), (own("a", "1.0.0"), Some("1.0.0"))];
        let mode = |tags: &[&str]| decided(&follower, tags, None).map(|d| d[0].0);
        assert_eq!(mode(&["v2.0.0"]), Ok(Mode::Skip));
        assert_eq!(mode(&["a-v1.0.0", "a-v2.0.0"]), Ok(Mode::Release), "only a crate's tags: the root's first release");
        assert!(mode(&["f-v1.9.0"]).unwrap_err().contains("none is named `v{version}`"), "no crate with its own version has it");
        // A crate that follows the root doesn't take a tag from one that doesn't.
        let format = TagFormat::parse("a-v{version}").unwrap();
        let packages: Vec<_> = follower.iter().map(|(p, _)| p.clone()).collect();
        let all = |packages: &[Package]| {
            let before = Previous { root: None, crates: vec![Some(v("1.0.0")); packages.len()] };
            decide_all(packages, &before, &[], &format, &CrateTagFormat::default(), None)
        };
        assert!(all(&packages).unwrap_err().to_string().contains("also one of a crate with its own version"));
        assert!(all(&packages[1..]).is_ok(), "nothing follows the root, whose format isn't used");
    }

    #[test]
    fn a_crate_joins_the_roots_release_only_when_there_is_one() {
        let joined = |root: &str, before: &str, tags: &[&str], publish| {
            let packages = [package("a", "2.0.0", false, publish), package("f", "2.0.0", false, true)];
            let before = Previous { root: Some(v(root)), crates: vec![publish.then(|| v(before)), Some(v(root))] };
            let tags: Vec<_> = tags.iter().map(|t| (*t).to_owned()).collect();
            let all = decide_all(&packages, &before, &tags, &TagFormat::default(), &CrateTagFormat::default(), None);
            all.map(|all| all.iter().map(|c| c.decision.mode).collect::<Vec<_>>()).map_err(|e| e.to_string())
        };
        let (release, skip) = (Mode::Release, Mode::Skip);
        assert_eq!(joined("1.9.0", "0.5.0", &["v1.9.0"], true), Ok(vec![release, release]), "the root's went up too");
        assert_eq!(joined("1.9.0", "0.5.0", &["v2.0.0"], true), Ok(vec![skip, skip]), "the same run again, after its tag");
        assert_eq!(joined("1.9.0", "2.0.0", &["v1.9.0"], true), Ok(vec![skip, release]), "it had the version already");
        assert_eq!(joined("2.0.0", "2.0.0", &["v2.0.0"], true), Ok(vec![skip, skip]));
        assert_eq!(joined("2.0.0", "0.5.0", &["v2.0.0"], false), Ok(vec![skip, skip]), "never released");
        for (before, tags) in [("0.5.0", ["v2.0.0"].as_slice()), ("0.5.0", &["v1.9.0"]), ("3.0.0", &["v2.0.0"])] {
            let err = joined("2.0.0", before, tags, true).unwrap_err();
            let why = format!("it went from {before} to the root's version, 2.0.0, which stayed the same: raise the root's too");
            assert_eq!(err, format!("a (crates/a/Cargo.toml): {why}"));
        }
        assert!(joined("1.9.0", "3.0.0", &["v1.9.0"], true).unwrap_err().contains("the version went down, 3.0.0 to 2.0.0"));
    }

    #[test]
    fn one_crate_that_cannot_be_decided_is_an_error_for_all() {
        let good = (own("good", "1.1.0"), Some("1.0.0"));
        let err = |bad, tags: &[&str]| decided(&[good.clone(), bad], tags, None).unwrap_err();
        let down = "bad (crates/bad/Cargo.toml): the version went down, 1.1.0 to 1.0.0";
        assert_eq!(err((own("bad", "1.0.0"), Some("1.1.0")), &[]), down);
        assert!(err((own("bad", "1.0.0"), Some("0.9.0")), &["bad/0.9.0"]).contains("is the crate tag format"));
        assert_eq!(decided(&[], &[], None).unwrap_err(), "the workspace has no crate");
        let none = Previous { root: None, crates: Vec::new() };
        let short = decide_all(&[good.0], &none, &[], &TagFormat::default(), &CrateTagFormat::default(), None);
        assert!(short.is_err(), "a crate without its version before");
    }

    #[cfg(feature = "cli")]
    #[test]
    fn the_output_is_one_line_a_key_and_the_matrix_has_only_what_acts() {
        let packages = [own("a", "1.1.0-rc.1"), own("b", "1.0.0"), own("c", "1.0.0")];
        let build = PullRequest { release: false, build_change: Some("ci/x\nmode=release\r\"'<<EOF".into()) };
        let text = |before: &[Option<Version>], pull: Option<&PullRequest>| {
            let before = Previous { root: None, crates: before.to_vec() };
            output(&decide_all(&packages, &before, &[], &TagFormat::default(), &CrateTagFormat::default(), pull).unwrap())
        };
        let keys = |text: &str| text.split(['\n', '\r']).map(|l| l.split('=').next().unwrap().to_owned()).collect::<Vec<_>>();
        let json = |text: &str, line: usize, key: &str| -> serde_json::Value {
            serde_json::from_str(text.lines().nth(line).unwrap().strip_prefix(key).unwrap()).unwrap()
        };
        let released = text(&[Some(v("1.0.0")), None, Some(v("1.0.0"))], None);
        assert!(released.starts_with("mode=release\nwhy=release 2 of 3 crates: a 1.1.0-rc.1, b 1.0.0\ncrates=["), "{released}");
        assert_eq!(json(&released, 2, "crates=").as_array().unwrap().len(), 3);
        let include = json(&released, 3, "matrix=")["include"].clone();
        assert_eq!(include.as_array().unwrap().len(), 2);
        assert_eq!((&include[0]["prerelease"], &include[0]["before"]), (&true.into(), &"1.0.0".into()));
        assert_eq!((&include[1]["prerelease"], &include[1]["before"]), (&false.into(), &serde_json::Value::Null));

        let same = [Some(v("1.1.0-rc.1")), Some(v("1.0.0")), Some(v("1.0.0"))];
        let skipped = text(&same, None);
        assert!(skipped.starts_with("mode=skip\nwhy=nothing to release or rehearse in 3 crates\n"), "{skipped}");
        assert!(skipped.ends_with("\nmatrix={\"include\":[]}\n"), "{skipped}");
        // A path from a stranger is in the reasons.
        let rehearsed = text(&same, Some(&build));
        assert!(rehearsed.starts_with("mode=dry-run\nwhy=rehearse 3 of 3 crates: "), "{rehearsed}");
        assert_eq!(keys(&rehearsed), ["mode", "why", "crates", "matrix", ""]);
        assert!(json(&rehearsed, 2, "crates=")[0]["why"].as_str().unwrap().starts_with("ci/x\nmode=release\r\"'<<EOF changes"));
    }
}
