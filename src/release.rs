//! The release pull request: the version set, the changelog cut, and the branch and pull request that carry
//! them. No git, files or clock: the caller runs the commands and hands the facts over.
//!
//! It is the guard first: a dirty tree, a tag that exists (tags are immutable), or a release branch already on
//! origin is refused before anything is written. Then the steps in order, so a failure leaves the branch unpushed
//! rather than half a release.

use semver::Version;

use crate::{Error, TagFormat};

/// What the release is called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The tag, `vX.Y.Z` in the default tag format.
    pub tag: String,
    /// The branch, `release/` and the tag.
    pub branch: String,
}

/// The plan for `version`, refused when its tag or branch is there already: a tag never moves, and an existing
/// branch may be an open release pull request.
///
/// # Errors
///
/// When `tag_exists` or `branch_exists`. `version` is a semver one already, prerelease allowed.
pub fn plan(version: &Version, tag_exists: bool, branch_exists: bool) -> Result<Plan, Error> {
    plan_with(version, &TagFormat::default(), tag_exists, branch_exists)
}

/// [`plan`], the tag named as `format` says and the branch `release/<tag>`.
///
/// # Errors
///
/// As [`plan`].
pub fn plan_with(version: &Version, format: &TagFormat, tag_exists: bool, branch_exists: bool) -> Result<Plan, Error> {
    let tag = format.name(version);
    let plan = Plan { branch: format!("release/{tag}"), tag };
    if tag_exists {
        return Err(Error(format!("{} exists (tags are immutable)", plan.tag)));
    }
    if branch_exists {
        return Err(Error(format!("{} is already on origin: is its PR open?", plan.branch)));
    }
    Ok(plan)
}

/// Whether the tree can start a release: nothing changed.
pub fn clean(changes: &str) -> bool {
    changes.trim().is_empty()
}

/// The pull request body: the changelog section, then what merging publishes.
pub fn body(section: &str, tag: &str) -> String {
    let section = section.trim_end();
    let mut body = String::new();
    if !section.is_empty() {
        body.push_str(section);
        body.push_str("\n\n");
    }
    body.push_str(&format!("---\n\nMerge once the Release workflow's dry run on this PR passes: merging publishes {tag}.\n"));
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn a_release_names_its_tag_and_branch_and_refuses_ones_that_exist() {
        assert_eq!(plan(&v("0.4.0"), false, false).unwrap(), Plan { tag: "v0.4.0".into(), branch: "release/v0.4.0".into() });
        assert_eq!(plan(&v("0.4.0-rc.1"), false, false).unwrap().tag, "v0.4.0-rc.1");
        assert!(plan(&v("0.4.0"), true, false).unwrap_err().to_string().contains("tags are immutable"));
        let nushell = TagFormat::parse("{version}").unwrap();
        assert_eq!(
            plan_with(&v("0.118.0"), &nushell, false, false).unwrap(),
            Plan { tag: "0.118.0".into(), branch: "release/0.118.0".into() }
        );
        let rustls = TagFormat::parse("v/{version}").unwrap();
        assert_eq!(plan_with(&v("0.23.29"), &rustls, false, false).unwrap().branch, "release/v/0.23.29");
        assert!(plan_with(&v("0.118.0"), &nushell, true, false).unwrap_err().to_string().starts_with("0.118.0 exists"));
        assert!(plan(&v("0.4.0"), false, true).unwrap_err().to_string().contains("already on origin"));
    }

    #[test]
    fn a_clean_tree_is_one_with_nothing_changed() {
        assert!(clean(""));
        assert!(clean(" \n"));
        assert!(!clean(" M src/main.rs\n"));
        assert!(!clean("?? new.rs\n"));
    }

    #[test]
    fn the_body_is_the_section_then_the_merge_note() {
        let got = body("### Added\n\n- a thing\n", "v0.4.0");
        assert_eq!(
            got,
            "### Added\n\n- a thing\n\n---\n\nMerge once the Release workflow's dry run on this PR passes: merging publishes v0.4.0.\n"
        );
        assert_eq!(body("", "v0.4.0"), "---\n\nMerge once the Release workflow's dry run on this PR passes: merging publishes v0.4.0.\n");
    }
}
