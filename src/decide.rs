//! The decision itself: no git, no files, no clock.

use std::fmt;

use semver::Version;

use crate::{Error, TagFormat, changelog};

/// Which versions a push to the main branch releases.
#[derive(Clone, Debug)]
pub enum Policy {
    /// One that the push raised.
    Raised,
    /// Any without a tag.
    Untagged {
        /// The highest version with a tag, if there is one.
        newest: Option<Version>,
    },
}

/// What happened, with the facts that decide it.
#[derive(Clone, Debug)]
pub enum Event {
    /// Somebody started the workflow by hand.
    Manual,
    /// A tag was pushed.
    Tag {
        /// Its name, such as `v1.2.0`.
        name: String,
    },
    /// Commits were pushed to the main branch.
    Push {
        /// The version before the push, if there was one.
        before: Option<Version>,
        /// Whether the current version already has its tag; `None` when that isn't known.
        tagged: Option<bool>,
        /// Which versions such a push releases.
        policy: Policy,
    },
    /// A pull request into the main branch.
    PullRequest {
        /// Its branch is a release branch.
        release: bool,
        /// A changed file that decides how releases are built.
        build_change: Option<String>,
        /// The version where it branched from the base, if there was one.
        before: Option<Version>,
        /// Whether the current version already has its tag; `None` when that isn't known.
        tagged: Option<bool>,
        /// Which versions a push to the main branch releases.
        policy: Policy,
    },
}

/// What to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Build and publish.
    Release,
    /// Build, publish nothing.
    DryRun,
    /// Do nothing.
    Skip,
}

/// `release`, `dry-run` or `skip`.
impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Release => "release",
            Mode::DryRun => "dry-run",
            Mode::Skip => "skip",
        })
    }
}

/// The changelog that has to cover a release.
#[derive(Clone, Copy, Debug)]
pub struct Changelog<'a> {
    /// What to call it in an error, such as its path.
    pub name: &'a str,
    /// Its contents.
    pub text: &'a str,
    /// The package's name, which may come before the version in a heading.
    pub package: Option<&'a str>,
}

/// The answer, and why. Displayed, it is `key=value` lines, ready for `$GITHUB_OUTPUT`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Decision {
    /// What to do.
    pub mode: Mode,
    /// The reason, for people. It can hold a path from the event as it is, line breaks too; displayed, it is one line.
    pub why: String,
    /// The version it is about.
    pub version: Version,
    /// Its tag, in the tag format decided with.
    pub tag: String,
    /// Whether the version needs a changelog entry: it is released, now or once merged, or is on a release branch.
    pub needs_entry: bool,
}

/// Said of a version that stays the same.
fn unreleased(tag: &str, tagged: Option<bool>) -> String {
    if tagged == Some(false) { format!(", and there is no {tag} tag here") } else { String::new() }
}

/// What a push to the main branch decides; a pull request asks what its merge would.
fn push(
    version: &Version,
    before: Option<&Version>,
    tagged: Option<bool>,
    policy: &Policy,
    format: &TagFormat,
) -> Result<(Mode, String), Error> {
    let same = before == Some(version);
    let tag = format.name(version);
    if same && (tagged == Some(true) || matches!(policy, Policy::Raised)) {
        // A release that failed partway is finished by its own run, not by the next push.
        return Ok((Mode::Skip, format!("the version is still {version}{}", unreleased(&tag, tagged))));
    }
    if tagged.ok_or_else(|| Error(format!("can't decide without knowing whether {tag} has a tag")))? {
        return Ok((Mode::Skip, format!("{tag} already exists")));
    }
    if let Some(before) = before
        && before > version
    {
        return Err(Error(format!("the version went down, {before} to {version}")));
    }
    // The push that lowered the version failed. The ones after it see no change, or a raise from there.
    if let Policy::Untagged { newest: Some(newest) } = policy
        && newest >= version
    {
        return Err(Error(format!("{version} has no tag, but {} is already out", format.name(newest))));
    }
    let why = match before {
        _ if same => format!("{version} has no tag yet"),
        Some(before) => format!("the version went from {before} to {version}"),
        None => format!("{version} is the first version"),
    };
    Ok((Mode::Release, why))
}

/// Decides what `event` releases when the manifest has `version`, its tags named `v{version}`: [`decide_with`] the
/// default [`TagFormat`].
///
/// # Errors
///
/// As [`decide_with`].
pub fn decide(version: &Version, event: &Event, changelog: Option<&Changelog<'_>>) -> Result<Decision, Error> {
    decide_with(version, event, changelog, &TagFormat::default())
}

/// Decides what `event` releases when the manifest has `version` and tags are named as `format` says. A pushed tag
/// must be in the format, and the reasons and [`Decision::tag`] name tags in it.
///
/// With a `changelog`, a release and a pull request that would release need an entry in it for the version.
///
/// # Errors
///
/// When the facts contradict each other or a needed one is missing: a tag that isn't the version, a version that went
/// down, no entry in the changelog.
pub fn decide_with(version: &Version, event: &Event, changelog: Option<&Changelog<'_>>, format: &TagFormat) -> Result<Decision, Error> {
    // Whether a release, now or once merged, needs its changelog entry.
    let mut releases = false;
    let (mode, why) = match event {
        // Publishing takes a tag or a push to main, never a button.
        Event::Manual => (Mode::DryRun, "started by hand".into()),
        Event::Tag { name } => {
            let tag = format.version(name).ok_or_else(|| Error(format!("tag `{name}` isn't {}", format.shape())))?;
            if tag != *version {
                return Err(Error(format!("tag {name} doesn't match the version, {version}")));
            }
            releases = true;
            (Mode::Release, format!("tag {name} was pushed"))
        }
        Event::Push { before, tagged, policy } => {
            let decided = push(version, before.as_ref(), *tagged, policy, format)?;
            releases = decided.0 == Mode::Release;
            decided
        }
        Event::PullRequest { release, build_change, before, tagged, policy } => {
            let (merged, why) = push(version, before.as_ref(), *tagged, policy, format)?;
            releases = merged == Mode::Release || *release;
            // Past the first arm, a version without a tag is the same as before. A workflow that
            // releases any version without one would release it on the merge.
            let unreleased = unreleased(&format.name(version), *tagged);
            match build_change {
                _ if merged == Mode::Release => (Mode::DryRun, format!("merging this releases: {why}")),
                _ if *release => (Mode::DryRun, format!("a release pull request{unreleased}")),
                Some(path) => (Mode::DryRun, format!("{path} changes how releases are built{unreleased}")),
                None => (Mode::Skip, format!("the pull request doesn't touch the release build{unreleased}")),
            }
        }
    };
    // A release can't be fixed forward, and a pull request that releases is the last place to say so before main.
    if let Some(c) = changelog
        && releases
    {
        ensure_covered(version, c)?;
    }
    Ok(Decision { mode, why, version: version.clone(), tag: format.name(version), needs_entry: releases })
}

/// Refuses a changelog without an entry for `version`.
pub(crate) fn ensure_covered(version: &Version, c: &Changelog<'_>) -> Result<(), Error> {
    match changelog::coverage(c.text, version, c.package) {
        changelog::Coverage::Entry => Ok(()),
        changelog::Coverage::Empty => Err(Error(format!("{} has a section for {version}, but it is empty", c.name))),
        changelog::Coverage::Missing => Err(Error(format!("{} has no entry for {version}", c.name))),
    }
}

/// As [`decide_with`], for a repository that raises its version right after a release, to open the next version's
/// development: a push (or a pull request's merge) that raises the version from one that is out (`before_tagged`: the
/// version before has its tag) to exactly its next patch isn't a release. Any other raise is one, so a patch release
/// made by such a raise needs a tag instead.
///
/// # Errors
///
/// As [`decide_with`].
pub fn decide_raised_ahead(
    version: &Version,
    event: &Event,
    before_tagged: bool,
    changelog: Option<&Changelog<'_>>,
    format: &TagFormat,
) -> Result<Decision, Error> {
    let opened = match event {
        Event::Push { before: Some(before), tagged: Some(false), policy: Policy::Raised }
        | Event::PullRequest { before: Some(before), tagged: Some(false), policy: Policy::Raised, .. } => {
            before_tagged && before.pre.is_empty() && Some(version) == next_patch(before).as_ref()
        }
        _ => false,
    };
    if !opened {
        return decide_with(version, event, changelog, format);
    }
    // Decided as if the version had stayed the same.
    let mut event = event.clone();
    let mut why = None;
    match &mut event {
        Event::Push { before, .. } => {
            let out = before.replace(version.clone()).map_or_default(|b| format.name(&b));
            why = Some(format!("{version} opens the next version: {out} is out"));
        }
        Event::PullRequest { before, .. } => *before = Some(version.clone()),
        Event::Manual | Event::Tag { .. } => {}
    }
    let decided = decide_with(version, &event, changelog, format)?;
    Ok(Decision { why: why.unwrap_or(decided.why), ..decided })
}

fn next_patch(version: &Version) -> Option<Version> {
    Some(Version::new(version.major, version.minor, version.patch.checked_add(1)?))
}

/// Decides what `event` releases of one crate of a workspace, by the crate's own facts: its `version`, the tags in its
/// `format`, and in `event` its version before. As [`decide_with`], and:
///
/// - A crate that may not be published (`publish` is false) is always skipped.
/// - On a release branch, a crate whose version stayed the same isn't part of the release, so the branch is no reason
///   to rehearse it.
///
/// # Errors
///
/// As [`decide_with`], for a crate that may be published.
pub fn decide_crate(version: &Version, publish: bool, event: &Event, format: &TagFormat) -> Result<Decision, Error> {
    if !publish {
        let why = "it can't be published (`publish = false` or no version), so it is never released".into();
        return Ok(Decision { mode: Mode::Skip, why, version: version.clone(), tag: format.name(version), needs_entry: false });
    }
    let mut event = event.clone();
    if let Event::PullRequest { release, before, .. } = &mut event {
        *release &= before.as_ref() != Some(version);
    }
    decide_with(version, &event, None, format)
}

impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "mode={}", self.mode)?;
        writeln!(f, "why={}", self.why.replace(['\r', '\n'], " "))?;
        writeln!(f, "version={}", self.version)?;
        writeln!(f, "tag={}", self.tag)?;
        writeln!(f, "prerelease={}", !self.version.pre.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn push(before: Option<&str>, tagged: bool) -> Event {
        Event::Push { before: before.map(v), tagged: Some(tagged), policy: Policy::Raised }
    }

    /// The same event where any version without a tag is released, and `newest` is the highest with one.
    fn untagged(event: Event, newest: Option<&str>) -> Event {
        let policy = Policy::Untagged { newest: newest.map(v) };
        match event {
            Event::Push { before, tagged, .. } => Event::Push { before, tagged, policy },
            Event::PullRequest { release, build_change, before, tagged, .. } => {
                Event::PullRequest { release, build_change, before, tagged, policy }
            }
            other => other,
        }
    }

    /// A pull request whose base had version `before`.
    fn pr(release: bool, path: Option<&str>, before: Option<&str>, tagged: bool) -> Event {
        Event::PullRequest {
            release,
            build_change: path.map(Into::into),
            before: before.map(v),
            tagged: Some(tagged),
            policy: Policy::Raised,
        }
    }

    fn mode(version: &str, event: Event) -> Option<Mode> {
        decide(&v(version), &event, None).ok().map(|d| d.mode)
    }

    /// The mode when the changelog does or doesn't have an entry for the version.
    fn with_changelog(version: &str, event: &Event, has_entry: bool) -> Option<Mode> {
        let text = if has_entry { format!("## {version}\n- Something\n") } else { String::new() };
        let changelog = Changelog { name: "CHANGELOG.md", text: &text, package: None };
        decide(&v(version), event, Some(&changelog)).ok().map(|d| d.mode)
    }

    #[test]
    fn a_raise_ahead_is_only_the_next_patch_of_a_version_that_is_out() {
        let ahead = |version: &str, event: &Event, before_tagged| {
            decide_raised_ahead(&v(version), event, before_tagged, None, &TagFormat::default()).map(|d| (d.mode, d.why)).unwrap()
        };
        assert_eq!(ahead("0.1.1", &push(Some("0.1.0"), false), true), (Mode::Skip, "0.1.1 opens the next version: v0.1.0 is out".into()));
        let merge = pr(false, None, Some("0.1.0"), false);
        assert_eq!(ahead("0.1.1", &merge, true).0, Mode::Skip);
        assert_eq!(ahead("0.1.1", &pr(true, None, Some("0.1.0"), false), true).0, Mode::DryRun, "a release branch is still rehearsed");
        // The version before isn't out, isn't a release, or isn't the one right before; or there is none.
        for (version, before, before_tagged) in [
            ("0.1.1", Some("0.1.0"), false),
            ("0.1.2", Some("0.1.0"), true),
            ("0.2.0", Some("0.1.1"), true),
            ("0.1.0", Some("0.1.0-rc.1"), true),
            ("0.1.1-rc.1", Some("0.1.0"), true),
            ("0.1.1", None, true),
        ] {
            assert_eq!(ahead(version, &push(before, false), before_tagged).0, Mode::Release, "{before:?} to {version}");
        }
        // Everything else is as without it.
        assert_eq!(ahead("0.1.1", &push(Some("0.1.1"), false), true).1, "the version is still 0.1.1, and there is no v0.1.1 tag here");
        assert_eq!(ahead("0.1.1", &push(Some("0.1.0"), true), true).1, "v0.1.1 already exists");
        let any = untagged(push(Some("0.1.0"), false), Some("0.1.0"));
        assert_eq!(ahead("0.1.1", &any, true).0, Mode::Release, "a workflow that releases any version without a tag");
    }

    #[test]
    fn a_crate_that_may_not_be_published_is_never_released() {
        let format = TagFormat::parse("a-v{version}").unwrap();
        let decided = |publish, event: &Event| decide_crate(&v("1.1.0"), publish, event, &format).map(|d| d.mode).ok();
        // Raised, the first version, lowered, and tags unknown; a pull request for each reason to rehearse.
        let unknown = Event::Push { before: None, tagged: None, policy: Policy::Raised };
        for (event, published) in [
            (push(Some("1.0.0"), false), Some(Mode::Release)),
            (push(None, false), Some(Mode::Release)),
            (push(Some("1.2.0"), false), None),
            (unknown, None),
            (pr(false, None, Some("1.0.0"), false), Some(Mode::DryRun)),
            (pr(true, None, Some("1.0.0"), true), Some(Mode::DryRun)),
            (pr(false, Some("ci/"), Some("1.1.0"), false), Some(Mode::DryRun)),
        ] {
            assert_eq!(decided(true, &event), published, "{event:?}");
            assert_eq!(decided(false, &event), Some(Mode::Skip), "{event:?}");
        }
        assert_eq!(decide_crate(&v("1.1.0"), true, &push(Some("1.0.0"), false), &format).unwrap().tag, "a-v1.1.0");
    }

    #[test]
    fn a_release_branch_rehearses_only_the_crates_it_changes() {
        let mode = |event: &Event| decide_crate(&v("1.1.0"), true, event, &TagFormat::default()).unwrap().mode;
        assert_eq!(mode(&pr(true, None, Some("1.1.0"), false)), Mode::Skip, "unchanged");
        assert_eq!(mode(&pr(true, None, Some("1.0.0"), true)), Mode::DryRun, "changed, its tag exists");
        assert_eq!(mode(&pr(false, None, Some("1.0.0"), true)), Mode::Skip, "the same on another branch");
        assert_eq!(mode(&pr(true, None, None, true)), Mode::DryRun, "new, its tag exists");
        assert_eq!(mode(&pr(true, Some("ci/"), Some("1.1.0"), false)), Mode::DryRun, "a build path is a reason for every crate");
    }

    #[test]
    fn a_tag_releases_only_its_own_version() {
        let tag = |name: &str| Event::Tag { name: name.into() };
        assert_eq!(mode("1.2.3", tag("v1.2.3")), Some(Mode::Release));
        assert_eq!(mode("1.2.3-rc.1", tag("v1.2.3-rc.1")), Some(Mode::Release));
        for wrong in ["v1.2.4", "1.2.3", "v1.2", "v1.2.3-rc.1", "latest", "v01.2.3"] {
            assert_eq!(mode("1.2.3", tag(wrong)), None, "{wrong}");
        }
    }

    #[test]
    fn the_tag_format_names_every_tag() {
        let nushell = TagFormat::parse("{version}").unwrap();
        let rustls = TagFormat::parse("v/{version}").unwrap();
        let tag = |name: &str| Event::Tag { name: name.into() };
        let with = |format: &TagFormat, version: &str, event: &Event| decide_with(&v(version), event, None, format);
        assert_eq!(with(&nushell, "0.118.0", &tag("0.118.0")).unwrap().tag, "0.118.0");
        assert_eq!(with(&rustls, "0.23.29", &tag("v/0.23.29")).unwrap().mode, Mode::Release);
        assert_eq!(with(&nushell, "0.118.0-rc.1", &tag("0.118.0-rc.1")).unwrap().mode, Mode::Release);
        assert_eq!(with(&nushell, "0.118.0", &tag("v0.118.0")).unwrap_err().to_string(), "tag `v0.118.0` isn't X.Y.Z");
        assert_eq!(with(&rustls, "0.23.29", &tag("0.23.29")).unwrap_err().to_string(), "tag `0.23.29` isn't v/X.Y.Z");
        assert_eq!(decide(&v("1.1.0"), &tag("1.1.0"), None).unwrap_err().to_string(), "tag `1.1.0` isn't vX.Y.Z");
        let printed = with(&rustls, "0.23.29", &push(Some("0.23.28"), false)).unwrap().to_string();
        assert!(printed.contains("\ntag=v/0.23.29\n"), "{printed}");
        assert_eq!(with(&rustls, "0.23.29", &push(Some("0.23.28"), true)).unwrap().why, "v/0.23.29 already exists");
        assert_eq!(
            with(&nushell, "1.0.0", &pr(false, None, Some("1.0.0"), false)).unwrap().why,
            "the pull request doesn't touch the release build, and there is no 1.0.0 tag here"
        );
        let err = with(&nushell, "1.1.0", &untagged(push(Some("1.1.0"), false), Some("1.2.0"))).unwrap_err();
        assert_eq!(err.to_string(), "1.1.0 has no tag, but 1.2.0 is already out");
        let unknown = Event::Push { before: Some(v("0.9.0")), tagged: None, policy: Policy::Raised };
        assert_eq!(with(&nushell, "1.0.0", &unknown).unwrap_err().to_string(), "can't decide without knowing whether 1.0.0 has a tag");
    }

    #[test]
    fn a_manual_run_only_rehearses() {
        assert_eq!(mode("1.0.0", Event::Manual), Some(Mode::DryRun));
        assert_eq!(mode("1.0.0-rc.1", Event::Manual), Some(Mode::DryRun));
    }

    #[test]
    fn only_a_prerelease_says_so() {
        for (version, want) in [("1.0.0", "false"), ("1.0.0-rc.1", "true"), ("1.0.0+build.1", "false")] {
            let printed = decide(&v(version), &push(None, false), None).unwrap().to_string();
            assert_eq!(printed.lines().last(), Some(format!("prerelease={want}").as_str()), "{version}");
        }
    }

    #[test]
    fn a_push_releases_a_higher_version_once() {
        assert_eq!(mode("1.1.0", push(Some("1.0.0"), false)), Some(Mode::Release));
        assert_eq!(mode("0.1.0", push(None, false)), Some(Mode::Release));
        assert_eq!(mode("1.0.0", push(Some("1.0.0"), false)), Some(Mode::Skip));
        assert_eq!(mode("1.1.0", push(Some("1.0.0"), true)), Some(Mode::Skip));
        assert_eq!(mode("1.0.0", push(None, true)), Some(Mode::Skip));
        assert_eq!(mode("1.0.0", push(Some("1.1.0"), false)), None, "going down is a mistake");
        assert_eq!(mode("1.0.0", push(Some("1.1.0"), true)), Some(Mode::Skip), "a revert to a released version");
    }

    #[test]
    fn untagged_releases_a_version_that_stayed_the_same_until_it_has_a_tag() {
        let still = |tagged, newest| untagged(push(Some("1.1.0"), tagged), newest);
        assert_eq!(mode("1.1.0", still(false, Some("1.0.0"))), Some(Mode::Release));
        assert_eq!(mode("1.1.0", still(false, Some("1.1.0-rc.1"))), Some(Mode::Release));
        assert_eq!(mode("1.1.0", still(false, None)), Some(Mode::Release), "nothing was ever released");
        assert_eq!(mode("1.1.0", still(true, Some("1.1.0"))), Some(Mode::Skip));
        assert_eq!(mode("1.1.0", still(true, Some("2.0.0"))), Some(Mode::Skip));
        assert_eq!(mode("1.1.0", still(false, Some("1.2.0"))), None, "an earlier push lowered it");
        let why = |newest| decide(&v("1.1.0"), &still(false, newest), None).map(|d| d.why).map_err(|e| e.to_string());
        assert_eq!(why(Some("1.0.0")), Ok("1.1.0 has no tag yet".into()));
        assert_eq!(why(Some("1.2.0")), Err("1.1.0 has no tag, but v1.2.0 is already out".into()));
    }

    #[test]
    fn untagged_changes_nothing_for_a_version_that_changed() {
        for (before, tagged) in
            [(Some("1.0.0"), false), (Some("1.0.0"), true), (Some("1.2.0"), false), (Some("1.2.0"), true), (None, false), (None, true)]
        {
            let want = mode("1.1.0", push(before, tagged));
            assert_eq!(mode("1.1.0", untagged(push(before, tagged), Some("1.0.0"))), want, "{before:?} {tagged}");
        }
    }

    #[test]
    fn untagged_never_goes_below_a_version_that_is_out() {
        // A push lowered 1.2.0 to 1.0.0 and failed. This one raises that, or the manifest had no version in between.
        for before in [Some("1.0.0"), None] {
            for (newest, want) in
                [("1.2.0", None), ("1.1.1-rc.1", None), ("1.1.0-rc.1", Some(Mode::Release)), ("1.0.9", Some(Mode::Release))]
            {
                assert_eq!(mode("1.1.0", untagged(push(before, false), Some(newest))), want, "{before:?} {newest}");
                let merge = untagged(pr(false, None, before, false), Some(newest));
                assert_eq!(mode("1.1.0", merge), want.map(|_| Mode::DryRun), "{before:?} {newest}");
            }
            assert_eq!(mode("1.1.0", untagged(push(before, true), Some("1.2.0"))), Some(Mode::Skip), "{before:?}");
        }
    }

    #[test]
    fn untagged_asks_the_same_of_a_merge() {
        let still = |release, path, tagged, newest| untagged(pr(release, path, Some("1.1.0"), tagged), newest);
        for (release, path) in [(false, None), (true, None), (false, Some("ci/"))] {
            let why = decide(&v("1.1.0"), &still(release, path, false, Some("1.0.0")), None).unwrap().why;
            assert_eq!(why, "merging this releases: 1.1.0 has no tag yet");
            assert_eq!(mode("1.1.0", still(release, path, false, Some("1.0.0"))), Some(Mode::DryRun));
            assert_eq!(mode("1.1.0", still(release, path, false, Some("1.2.0"))), None);
        }
        assert_eq!(mode("1.1.0", still(false, None, true, Some("1.1.0"))), Some(Mode::Skip));
        // Either way it releases, so it needs its entry.
        for (event, want) in [(still(false, None, false, None), Mode::DryRun), (untagged(push(Some("1.1.0"), false), None), Mode::Release)]
        {
            assert_eq!(with_changelog("1.1.0", &event, true), Some(want));
            assert_eq!(with_changelog("1.1.0", &event, false), None, "{event:?}");
        }
    }

    #[test]
    fn a_pull_request_rehearses_what_its_merge_would_release() {
        // Merging releases: a rehearsal, whatever the branch or the build paths.
        for (release, path) in [(false, None), (true, None), (false, Some("Dockerfile"))] {
            assert_eq!(mode("1.1.0", pr(release, path, Some("1.0.0"), false)), Some(Mode::DryRun));
        }
        assert_eq!(mode("0.1.0", pr(false, None, None, false)), Some(Mode::DryRun), "the first version");
        let why = decide(&v("1.1.0"), &pr(false, None, Some("1.0.0"), false), None).unwrap().why;
        assert_eq!(why, "merging this releases: the version went from 1.0.0 to 1.1.0");
        let why = decide(&v("0.1.0"), &pr(false, None, None, false), None).unwrap().why;
        assert_eq!(why, "merging this releases: 0.1.0 is the first version");
        // Merging would fail: so does the pull request, on any branch.
        assert_eq!(mode("1.0.0", pr(false, None, Some("1.1.0"), false)), None);
        assert_eq!(mode("1.0.0", pr(true, Some("ci/"), Some("1.1.0"), false)), None);
    }

    #[test]
    fn a_pull_request_whose_merge_skips_keeps_the_branch_and_build_path_rules() {
        // At 1.0.0: unchanged, or tagged whether raised, lowered or the first.
        for (before, tagged) in [(Some("1.0.0"), false), (Some("0.9.0"), true), (Some("1.1.0"), true), (None, true)] {
            assert_eq!(mode("1.0.0", pr(true, None, before, tagged)), Some(Mode::DryRun), "{before:?} {tagged}");
            assert_eq!(mode("1.0.0", pr(false, Some("Dockerfile"), before, tagged)), Some(Mode::DryRun), "{before:?} {tagged}");
            assert_eq!(mode("1.0.0", pr(false, None, before, tagged)), Some(Mode::Skip), "{before:?} {tagged}");
        }
        for (tagged, end) in [(true, ""), (false, ", and there is no v1.0.0 tag here")] {
            let why = |release, path| decide(&v("1.0.0"), &pr(release, path, Some("1.0.0"), tagged), None).unwrap().why;
            assert_eq!(why(true, None), format!("a release pull request{end}"));
            assert_eq!(why(false, Some("ci/a")), format!("ci/a changes how releases are built{end}"));
            assert_eq!(why(false, None), format!("the pull request doesn't touch the release build{end}"));
        }
    }

    #[test]
    fn an_unknown_tag_is_an_error_unless_it_only_adds_to_the_reason() {
        let facts = |before, policy| {
            let before = Some(v(before));
            [
                Event::Push { before: before.clone(), tagged: None, policy: Policy::clone(&policy) },
                Event::PullRequest { release: false, build_change: None, before, tagged: None, policy },
            ]
        };
        for event in facts("1.0.0", Policy::Raised) {
            let decision = decide(&v("1.0.0"), &event, None).unwrap();
            assert_eq!(decision.mode, Mode::Skip);
            assert!(!decision.why.contains("tag"), "{}", decision.why);
        }
        let untagged = || Policy::Untagged { newest: None };
        for event in [facts("0.9.0", Policy::Raised), facts("0.9.0", untagged()), facts("1.0.0", untagged())].into_iter().flatten() {
            let err = decide(&v("1.0.0"), &event, None).unwrap_err();
            assert_eq!(err.to_string(), "can't decide without knowing whether v1.0.0 has a tag", "{event:?}");
        }
    }

    #[test]
    fn a_file_name_cannot_add_an_output_line() {
        let event = pr(false, Some("ci/a\nmode=release"), Some("1.0.0"), false);
        let text = decide(&v("1.0.0"), &event, None).unwrap().to_string();
        assert_eq!(text.lines().filter(|l| l.starts_with("mode=")).collect::<Vec<_>>(), ["mode=dry-run"]);
    }

    #[test]
    fn a_release_needs_a_changelog_entry() {
        let tag = Event::Tag { name: "v1.1.0".into() };
        assert_eq!(with_changelog("1.1.0", &tag, true), Some(Mode::Release));
        assert_eq!(with_changelog("1.1.0", &tag, false), None);
        assert_eq!(with_changelog("1.1.0", &push(Some("1.0.0"), false), true), Some(Mode::Release));
        assert_eq!(with_changelog("1.1.0", &push(Some("1.0.0"), false), false), None);
        assert_eq!(with_changelog("0.1.0", &push(None, false), true), Some(Mode::Release));
        assert_eq!(with_changelog("0.1.0", &push(None, false), false), None, "the first version too");
    }

    #[test]
    fn a_pull_request_that_releases_needs_a_changelog_entry() {
        let raised = |release, path| pr(release, path, Some("1.0.0"), false);
        assert_eq!(with_changelog("1.1.0", &raised(true, None), true), Some(Mode::DryRun));
        assert_eq!(with_changelog("1.1.0", &raised(true, None), false), None);
        assert_eq!(with_changelog("1.1.0", &raised(true, Some("ci/")), false), None, "on a release branch whatever it changes");
        assert_eq!(with_changelog("1.1.0", &raised(false, None), true), Some(Mode::DryRun), "an ordinary branch");
        assert_eq!(with_changelog("1.1.0", &raised(false, None), false), None, "an ordinary branch");
        assert_eq!(with_changelog("0.1.0", &pr(false, None, None, false), false), None, "the first version");
        // On a release branch, whatever the merge would do.
        assert_eq!(with_changelog("1.0.0", &pr(true, None, Some("1.0.0"), false), false), None);
    }

    #[test]
    fn what_decides_skip_or_only_rehearses_a_build_needs_no_entry() {
        assert_eq!(with_changelog("1.0.0", &push(Some("1.0.0"), false), false), Some(Mode::Skip), "unchanged");
        assert_eq!(with_changelog("1.1.0", &push(Some("1.0.0"), true), false), Some(Mode::Skip), "already tagged");
        assert_eq!(with_changelog("1.0.0", &push(None, true), false), Some(Mode::Skip));
        assert_eq!(with_changelog("1.0.0", &pr(false, None, Some("1.0.0"), false), false), Some(Mode::Skip));
        assert_eq!(with_changelog("1.1.0", &pr(false, None, Some("1.0.0"), true), false), Some(Mode::Skip), "already tagged");
        let build = pr(false, Some("Dockerfile"), Some("1.0.0"), false);
        assert_eq!(with_changelog("1.0.0", &build, false), Some(Mode::DryRun), "only a --build-path");
        let tagged = pr(false, Some("Dockerfile"), Some("1.0.0"), true);
        assert_eq!(with_changelog("1.1.0", &tagged, false), Some(Mode::DryRun), "a --build-path, the version's tag exists");
    }

    #[test]
    fn the_changelog_error_names_the_file_and_the_version_and_comes_last() {
        let changelog = Changelog { name: "docs/CHANGELOG.md", text: "", package: None };
        let tag = |name: &str| Event::Tag { name: name.into() };
        let err = decide(&v("1.1.0"), &tag("v1.1.0"), Some(&changelog)).unwrap_err();
        assert_eq!(err.to_string(), "docs/CHANGELOG.md has no entry for 1.1.0");
        let err = decide(&v("1.1.0"), &tag("v1.2.0"), Some(&changelog)).unwrap_err();
        assert!(err.to_string().contains("doesn't match the version"), "{err}");
        let down = Event::Push { before: Some(v("1.2.0")), tagged: Some(false), policy: Policy::Raised };
        let err = decide(&v("1.1.0"), &down, Some(&changelog)).unwrap_err();
        assert!(err.to_string().contains("went down"), "{err}");
    }

    /// #110: a heading for the version with nothing under it is there, but empty.
    #[test]
    fn regression_110_an_empty_section_is_not_a_missing_one() {
        let refused = |text: &str| {
            let changelog = Changelog { name: "CHANGELOG.md", text, package: None };
            decide(&v("1.1.0"), &Event::Tag { name: "v1.1.0".into() }, Some(&changelog)).unwrap_err().to_string()
        };
        let empty = "CHANGELOG.md has a section for 1.1.0, but it is empty";
        assert_eq!(refused("## 1.1.0\n## 1.0.0\n- First.\n"), empty);
        assert_eq!(refused("## 1.1.0\n\n### Fixed\n\n## 1.0.0\n- First.\n"), empty, "only a subheading");
        assert_eq!(refused("## 1.1.0\n"), empty, "the last section");
        let missing = "CHANGELOG.md has no entry for 1.1.0";
        assert_eq!(refused("## 1.0.0\n- First.\n"), missing);
        assert_eq!(refused("```\n## 1.1.0\n- Template.\n```\n"), missing, "a heading in a fence is none");
        assert_eq!(refused("## 1.1.0-rc.1\n- Candidate.\n"), missing, "another version's section");
    }
}
