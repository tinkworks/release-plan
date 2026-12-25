//! Decides what a push, tag or pull request would release, before anything builds.
//!
//! This is the library behind the `release-plan` command. It takes facts and text and returns its answer: it doesn't run
//! git, read files, print or exit. Turn the default features off to leave out what only the command needs.
//!
//! The caller gathers the facts, and a wrong one can release by mistake. One that you don't have is `None` or an error,
//! never a guess.
//!
//! [`advance`] keeps a branch at the newest green commit, for consumers that can follow only a branch tip.
//!
//! A release from green, dispatched by hand, is decided in steps: [`lock`] says what to do about a release that holds
//! the lock, [`pick`] which commit to release, [`bump`] what the pull request after it writes, and [`scope`] whether a
//! pull request only moves versions.
//!
//! [`fragments`] checks the changelog fragments in `changelog.d/` and folds them into `CHANGELOG.md` at a release.
//! With the `cli` feature, `gather` reads the facts `lock` and `pick` take out of the GitHub API's answers,
//! `apicommit` builds the commit and pull request `bump --open-pr` makes through that API, `publish` decides
//! which workspace crates are pending on crates.io, and `attest` signs and verifies what a pre-push gate checked.
//!
//! [`decide()`] is about one version, the root manifest's, and [`members`] names the workspace members whose versions
//! are their own. [`crates`] decides for every crate of a workspace.
//!
//! [`TagFormat`] says how release tags are named, `v{version}` unless told otherwise; [`decide_with`] decides with one.
//!
//! Manifests, changelogs and tags can come from strangers. The work grows in proportion to their length, so limit that for
//! a changelog; [`manifest`] has limits of its own. A reason or an error can repeat a tag or a path from the event.
//!
//! ```
//! use release_plan::{Changelog, Event, Mode, Policy, decide, manifest};
//!
//! let now = manifest::version("[package]\nversion = '1.1.0'")?;
//! let before = manifest::find_version("[package]\nversion = '1.0.0'")?;
//! let push = Event::Push { before, tagged: Some(false), policy: Policy::Raised };
//!
//! let decision = decide(&now, &push, None)?;
//! assert_eq!(decision.mode, Mode::Release);
//! assert_eq!(decision.why, "the version went from 1.0.0 to 1.1.0");
//!
//! // The same, unless the changelog doesn't cover it.
//! let changelog = Changelog { name: "CHANGELOG.md", text: "## 1.0.0\n- First", package: None };
//! let refused = decide(&now, &push, Some(&changelog)).unwrap_err();
//! assert_eq!(refused.to_string(), "CHANGELOG.md has no entry for 1.1.0");
//! # Ok::<(), release_plan::Error>(())
//! ```

#![warn(missing_docs)]
#![warn(clippy::print_stdout, clippy::print_stderr, clippy::exit)]

pub mod advance;
#[cfg(feature = "cli")]
pub mod apicommit;
#[cfg(feature = "cli")]
pub mod attest;
#[cfg(feature = "cli")]
pub mod binstall;
#[cfg(feature = "cli")]
pub mod brew;
pub mod bump;
mod changelog;
pub mod crates;
mod decide;
#[cfg(feature = "cli")]
pub mod desktop;
pub mod fragments;
#[cfg(feature = "cli")]
pub mod gather;
#[cfg(feature = "cli")]
pub mod init;
pub mod license;
pub mod lock;
pub mod manifest;
pub mod members;
#[cfg(test)]
mod model;
#[cfg(feature = "cli")]
pub mod notes;
#[cfg(feature = "cli")]
pub mod package;
pub mod pick;
#[cfg(feature = "cli")]
pub mod preflight;
#[cfg(feature = "cli")]
pub mod publish;
#[cfg(feature = "cli")]
pub mod release;
pub mod scope;
pub mod tag;

pub use decide::{Changelog, Decision, Event, Mode, Policy, decide, decide_crate, decide_raised_ahead, decide_with};
pub use semver::Version;
pub use tag::{CrateTagFormat, TagFormat};

/// Why nothing can be decided, or a manifest can't be read.
///
/// Its text can quote the caller's facts and files, line breaks too, so escape it before you print it in a log.
#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}
