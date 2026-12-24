//! The decision for every crate of a workspace, each by its own version and tags. No git, no files.
//!
//! [`members::packages`] finds the crates, [`previous`] what version each had before from the
//! manifests the change touched, and [`decide_all`] decides. A crate that takes the workspace's version follows the
//! root: it has the root's decision and the root's tag.

use std::collections::{BTreeMap, BTreeSet};

use semver::Version;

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

/// The version each of `packages` had before the change, in their order, `None` for one that had none.
///
/// `root` is the root manifest now. `touched` has every `Cargo.toml` the change touched, by its path from the workspace
/// root, and `read` gives the text one had before; only those are read. A crate is known by its name, so one that moved
/// to another directory keeps the version it had there. One that can't be published isn't looked up, and is `None`.
///
/// # Errors
///
/// When a version before can't be known: a manifest that can't be read, a version taken from a workspace that had none,
/// or two manifests that both had the crate, at different versions; or what `read` returns.
pub fn previous<E: From<Error>>(
    root: &str,
    packages: &[Package],
    touched: &BTreeMap<String, Touch>,
    mut read: impl FnMut(&str) -> Result<String, E>,
) -> Result<Vec<Option<Version>>, E> {
    let before = |path: &str, e: Error| Error(format!("{} before the change: {e}", path.escape_debug()));
    let of_root = match touched.get("Cargo.toml") {
        None => manifest::find_version(root).map_err(|e| Error(format!("Cargo.toml: {e}")))?,
        Some(Touch::Added) => None,
        Some(_) => manifest::find_version(&read("Cargo.toml")?).map_err(|e| before("Cargo.toml", e))?,
    };
    // The package a touched manifest had before: its name and version. Each is read once.
    let mut had: BTreeMap<String, Option<(String, Option<Version>)>> = BTreeMap::new();
    let mut package_at = |path: &str| -> Result<Option<(String, Option<Version>)>, E> {
        if let Some(known) = had.get(path) {
            return Ok(known.clone());
        }
        let text = read(path)?;
        let found = manifest::parse(&text).and_then(|t| members::identity(&t)).map_err(|e| before(path, e))?;
        let found = match found {
            None => None,
            Some((name, Written::Own(version))) => Some((name, Some(version))),
            Some((name, Written::Missing)) => Some((name, None)),
            Some((name, Written::Workspace)) => {
                let version =
                    of_root.clone().ok_or_else(|| before(path, Error("it took the workspace's version, and there was none".into())))?;
                Some((name, Some(version)))
            }
        };
        had.insert(path.to_owned(), found.clone());
        Ok(found)
    };
    // Where a crate may have been: a manifest that is gone, or one that has another package now. A file that is no
    // member, such as a test's, may have any name in it, or not be TOML.
    let mut places: BTreeSet<String> = packages.iter().map(Package::manifest).collect();
    places.insert("Cargo.toml".into());
    let places: Vec<&String> = touched
        .iter()
        .filter(|(path, touch)| match touch {
            Touch::Added => false,
            Touch::Changed => places.contains(*path),
            Touch::Deleted => true,
        })
        .map(|(path, _)| path)
        .collect();

    let mut versions = Vec::with_capacity(packages.len());
    for package in packages {
        let path = package.manifest();
        versions.push(match touched.get(&path) {
            _ if !package.publish => None,
            _ if !package.own_version => of_root.clone(),
            None => Some(package.version.clone()),
            Some(touch) => {
                let here = if *touch == Touch::Added { None } else { package_at(&path)? };
                match here {
                    Some((name, version)) if name == package.name => version,
                    _ => {
                        let mut found: Option<(&String, Option<Version>)> = None;
                        for place in &places {
                            let Some((_, version)) = package_at(place)?.filter(|(name, _)| *name == package.name) else { continue };
                            if let Some((other, earlier)) = &found
                                && *earlier != version
                            {
                                let (other, place) = (other.escape_debug(), place.escape_debug());
                                let why = format!("{} had different versions in {other} and {place} before the change", package.name);
                                return Err(Error(why).into());
                            }
                            found = Some((place, version));
                        }
                        found.and_then(|(_, version)| version)
                    }
                }
            }
        });
    }
    Ok(versions)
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

/// Decides for each of `packages`, whose versions before are `before`, in the same order: what a push to the main
/// branch releases, or with `pull_request` what to rehearse of one. Only a version that the change raised is released.
///
/// `tags` are every tag's names. The crates that follow the root have tags in `root_format`, the others in
/// `crate_format`.
///
/// # Errors
///
/// When there is no crate, or as [`decide_crate`], [`TagFormat::tagged`] and [`CrateTagFormat::tagged`] for any one of
/// them: then nothing is decided for the others either.
pub fn decide_all(
    packages: &[Package],
    before: &[Option<Version>],
    tags: &[String],
    root_format: &TagFormat,
    crate_format: &CrateTagFormat,
    pull_request: Option<&PullRequest>,
) -> Result<Vec<CrateDecision>, Error> {
    if packages.is_empty() {
        return Err(Error("the workspace has no crate".into()));
    }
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

    const ROOT: &str = "[workspace.package]\nversion = '2.0.0'\n";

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

    /// The versions before, where each touched path has the text it had, `None` for one that was added.
    fn before(packages: &[Package], touched: &[(&str, Touch, &str)]) -> Result<Vec<Option<String>>, String> {
        let map = touched.iter().map(|(path, touch, _)| ((*path).to_owned(), *touch)).collect();
        let read = |path: &str| {
            let (_, touch, text) = touched.iter().find(|(p, ..)| *p == path).expect("only touched manifests are read");
            assert_ne!(*touch, Touch::Added, "{path} had no text");
            Ok((*text).to_owned())
        };
        let found = previous::<Error>(ROOT, packages, &map, read).map_err(|e| e.to_string())?;
        Ok(found.into_iter().map(|v| v.map(|v| v.to_string())).collect())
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
        assert_eq!(one(follower(), &[root("[workspace]")]), Ok(None), "the root had no version");
        assert_eq!(one(follower(), &[("Cargo.toml", Touch::Added, "")]), Ok(None));
        assert!(one(follower(), &[root("not toml")]).unwrap_err().starts_with("Cargo.toml before the change: "));
        // One that took the workspace's version and now has its own.
        let took = ("crates/a/Cargo.toml", Touch::Changed, "[package]\nname = 'a'\nversion.workspace = true");
        assert_eq!(one(own("a", "2.1.0"), &[took]), Ok(Some("2.0.0".into())));
        assert_eq!(one(own("a", "2.1.0"), &[took, root("[workspace.package]\nversion = '1.9.0'")]), Ok(Some("1.9.0".into())));
        let err = one(own("a", "2.1.0"), &[took, root("[workspace]")]).unwrap_err();
        assert_eq!(err, "crates/a/Cargo.toml before the change: it took the workspace's version, and there was none");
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
        // Where it was can't be told.
        let gone = |text| ("old/x/Cargo.toml", Touch::Deleted, text);
        assert!(one(own("a", "1.0.0"), &[added, gone("not toml")]).unwrap_err().starts_with("old/x/Cargo.toml before the change: "));
        let err = one(own("a", "1.0.0"), &[added, gone(&a2), ("old/a/Cargo.toml", Touch::Deleted, &a)]).unwrap_err();
        assert_eq!(err, "a had different versions in old/a/Cargo.toml and old/x/Cargo.toml before the change");
        assert_eq!(one(own("a", "1.0.0"), &[added, gone(&a), ("old/a/Cargo.toml", Touch::Deleted, &a)]), Ok(Some("1.0.0".into())));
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
        let before: Vec<_> = crates.iter().map(|(_, b)| b.map(v)).collect();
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
            decide_all(packages, &vec![Some(v("1.0.0")); packages.len()], &[], &format, &CrateTagFormat::default(), None)
        };
        assert!(all(&packages).unwrap_err().to_string().contains("also one of a crate with its own version"));
        assert!(all(&packages[1..]).is_ok(), "nothing follows the root, whose format isn't used");
    }

    #[test]
    fn one_crate_that_cannot_be_decided_is_an_error_for_all() {
        let good = (own("good", "1.1.0"), Some("1.0.0"));
        let err = |bad, tags: &[&str]| decided(&[good.clone(), bad], tags, None).unwrap_err();
        let down = "bad (crates/bad/Cargo.toml): the version went down, 1.1.0 to 1.0.0";
        assert_eq!(err((own("bad", "1.0.0"), Some("1.1.0")), &[]), down);
        assert!(err((own("bad", "1.0.0"), Some("0.9.0")), &["bad/0.9.0"]).contains("is the crate tag format"));
        assert_eq!(decided(&[], &[], None).unwrap_err(), "the workspace has no crate");
        let short = decide_all(&[good.0], &[], &[], &TagFormat::default(), &CrateTagFormat::default(), None);
        assert!(short.is_err(), "a crate without its version before");
    }

    #[cfg(feature = "cli")]
    #[test]
    fn the_output_is_one_line_a_key_and_the_matrix_has_only_what_acts() {
        let packages = [own("a", "1.1.0-rc.1"), own("b", "1.0.0"), own("c", "1.0.0")];
        let build = PullRequest { release: false, build_change: Some("ci/x\nmode=release\r\"'<<EOF".into()) };
        let text = |before: &[Option<Version>], pull: Option<&PullRequest>| {
            output(&decide_all(&packages, before, &[], &TagFormat::default(), &CrateTagFormat::default(), pull).unwrap())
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
