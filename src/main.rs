//! Decides what a push, tag or pull request would release, before anything builds.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use clap::{Parser, Subcommand};
use semver::Version;

use release_plan::{
    Changelog, CrateTagFormat, Event, Policy, TagFormat, advance, apicommit, attest, binstall, brew, bump, crates, decide_raised_ahead,
    desktop, fragments, gather, init, license, lock, manifest, members, notes, package, pick, preflight, publish, release, scope,
};

#[derive(Parser)]
#[command(
    name = "release-plan",
    version,
    about,
    after_help = "Exit codes: 0 decided or in agreement, 1 the versions disagree, 2 can't decide."
)]
struct Cli {
    /// The repository, whose root Cargo.toml holds the version.
    #[arg(long, short = 'C', default_value = ".")]
    root: PathBuf,
    #[command(subcommand)]
    command: Cmd,
}

/// `brew`'s flags.
#[derive(clap::Args)]
struct BrewArgs {
    /// The release tag, `v1.2.3`; its version and URLs come from it. It must be in `--tag-format`.
    #[arg(long)]
    tag: String,
    #[command(flatten)]
    tag_format: TagFormatArg,
    /// The repository, `owner/name`.
    #[arg(long)]
    repo: String,
    /// Where the archives' checksums are: a SHA256SUMS file, an `<archive>.sha256`, or the directory with the
    /// release's files, whose SHA256SUMS and `*.sha256` are all read. In a directory, the archives that are there too
    /// are checked against their checksums, and for the files the formula installs. Repeatable; all must agree.
    #[arg(long, value_name = "PATH", required = true)]
    sums: Vec<PathBuf>,
    /// One line about the tool, for `desc`: what the tap's README says.
    #[arg(long)]
    desc: String,
    /// The formula's homepage; the repository's when unset.
    #[arg(long)]
    homepage: Option<String>,
    /// The binary the formula installs; the archives' names start with it.
    #[arg(long)]
    binary: String,
    /// The Ruby class; made from the repository name when unset.
    #[arg(long)]
    class: Option<String>,
    /// The archive label when it differs from the version (a dev build).
    #[arg(long)]
    label: Option<String>,
    /// The release has no archive for Intel Macs: a formula for Apple silicon and Linux.
    #[arg(long)]
    no_intel_mac: bool,
    /// The archives have no README.md to install.
    #[arg(long)]
    no_readme: bool,
    /// Write the formula here instead of stdout.
    #[arg(long, value_name = "PATH")]
    out: Option<PathBuf>,
}

/// `package`'s flags.
#[derive(clap::Args)]
struct PackageArgs {
    /// The release's version, or a dev label.
    #[arg(long)]
    label: String,
    /// The target triple.
    #[arg(long)]
    target: String,
    /// The built executable to put in it.
    #[arg(long, value_name = "PATH")]
    binary: PathBuf,
    /// A file to put beside it, by its own name. Repeatable.
    #[arg(long = "file", value_name = "PATH")]
    files: Vec<PathBuf>,
    /// Where the archive goes.
    #[arg(long, default_value = "dist")]
    out: PathBuf,
    /// The executable's name and the archive's first field.
    #[arg(long, default_value = "release-plan")]
    prefix: String,
    #[command(flatten)]
    app: AppArgs,
    /// With `--app`: the version in the bundle's Info.plist, as X.Y.Z without what follows (macOS takes no more).
    #[arg(long, value_name = "VERSION", requires = "app")]
    version: Option<Version>,
    /// With `--app`: the oldest macOS it runs on; `$MACOSX_DEPLOYMENT_TARGET` when unset, else 11.0.
    #[arg(long, value_name = "X.Y", requires = "app")]
    min_macos: Option<String>,
}

/// `smoke`'s flags.
#[derive(clap::Args)]
struct SmokeArgs {
    /// The directory holding the archive and SHA256SUMS.
    #[arg(long, default_value = "dist")]
    dist: PathBuf,
    /// The archive's label.
    #[arg(long)]
    label: String,
    /// The version its `--version` must print.
    #[arg(long, value_name = "VERSION", required_unless_present = "app", conflicts_with = "app")]
    version: Option<String>,
    /// The target triple.
    #[arg(long)]
    target: String,
    /// The executable's name and the archive's first field.
    #[arg(long, default_value = "release-plan")]
    prefix: String,
    /// Where it unpacks; removed first.
    #[arg(long, default_value = "target/smoke")]
    work: PathBuf,
    #[command(flatten)]
    app: AppArgs,
    /// With `--app`: how many seconds it has to get ready.
    #[arg(long, value_name = "SECONDS", default_value_t = 60, requires = "app")]
    timeout: u64,
}

/// The flags that make `package` and `smoke` about a desktop app.
#[derive(clap::Args)]
struct AppArgs {
    /// A desktop app by this name: `<name>.app` for an Apple target.
    #[arg(long, value_name = "NAME", requires = "bundle_id")]
    app: Option<String>,
    /// The app's bundle identifier on macOS, `com.example.app`.
    #[arg(long, value_name = "ID", requires = "app")]
    bundle_id: Option<String>,
}

impl AppArgs {
    /// The app, its names checked; `None` for a command line tool.
    fn app<'a>(&'a self, executable: &'a str) -> anyhow::Result<Option<desktop::App<'a>>> {
        match (&self.app, &self.bundle_id) {
            (Some(name), Some(bundle_id)) => Ok(Some(desktop::App::new(name, bundle_id, executable)?)),
            _ => Ok(None),
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// A tag was pushed: release it if it matches the version.
    Tag {
        name: String,
        #[command(flatten)]
        tag_format: TagFormatArg,
        #[command(flatten)]
        changelog: ChangelogArg,
        #[command(flatten)]
        per_crate: PerCrateArgs,
    },
    /// Commits were pushed to the main branch: release if they raised the version, or with `--untagged` if it has no tag.
    Push {
        /// The commit the branch was at before.
        #[arg(long)]
        before: String,
        #[command(flatten)]
        untagged: UntaggedArg,
        #[command(flatten)]
        ahead: RaisedAheadArg,
        #[command(flatten)]
        tag_format: TagFormatArg,
        #[command(flatten)]
        changelog: ChangelogArg,
        #[command(flatten)]
        per_crate: PerCrateArgs,
    },
    /// A pull request: rehearse the release if it is one, if merging it would release, or if it changes how releases are built.
    Pr {
        /// The pull request's branch.
        #[arg(long)]
        branch: String,
        /// The commit it would be merged into, compared at their merge base. On GitHub's merge commit
        /// that is `HEAD^1`; the event's `base.sha` can be older.
        #[arg(long)]
        base: String,
        /// A path that decides how releases are built, from the top of the repository even when `--root` is
        /// below it; a directory ends in `/` (repeatable). One that matches nothing is an error.
        #[arg(long = "build-path", value_name = "PATH")]
        build_paths: Vec<String>,
        #[arg(long, default_value = "release/")]
        release_prefix: String,
        #[command(flatten)]
        untagged: UntaggedArg,
        #[command(flatten)]
        ahead: RaisedAheadArg,
        #[command(flatten)]
        tag_format: TagFormatArg,
        #[command(flatten)]
        changelog: ChangelogArg,
        #[command(flatten)]
        per_crate: PerCrateArgs,
    },
    /// The workflow was started by hand: rehearse, whatever the version and the tags are.
    Manual {
        #[command(flatten)]
        tag_format: TagFormatArg,
        #[command(flatten)]
        per_crate: PerCrateArgs,
    },
    /// Check that the versions the workspace pins its own crates to, and those of these other manifests, are its own.
    Check { manifests: Vec<PathBuf> },
    /// Keep `--branch` at the newest green commit (C), fast-forward only: for consumers that can follow only a
    /// branch tip. It never moves backwards and never rewrites the branch, and refuses `main`.
    Advance {
        /// The branch to keep at C, such as `green`. Pushed to `origin` without force.
        #[arg(long)]
        branch: String,
        /// Main's first-parent commits, the tip first, one a line: `<sha> <unix time> <status>`, as `pick` reads
        /// them (`gather pick` writes them). Relative to `--root`; `-` reads them from stdin. A stricter list (only
        /// commits whose post-merge runs passed too) makes a stricter tier.
        #[arg(long, value_name = "PATH")]
        commits: PathBuf,
    },
    /// A release dispatched from main: which commit to tag, the newest whose own CI run passed.
    Pick {
        /// The main branch's first-parent commits, the tip first, one a line: `<sha> <unix time> <status>`, the status
        /// being success, failure, cancelled, pending or none. Relative to `--root`; `-` reads them from stdin.
        #[arg(long, value_name = "PATH")]
        commits: PathBuf,
        /// The highest version that has a tag, or `none`.
        #[arg(long, value_name = "VERSION")]
        highest: String,
        /// How many commits C may be behind the tip.
        #[arg(long, default_value_t = 10)]
        max_commits: usize,
        /// How many hours C's commit time may be behind the tip's.
        #[arg(long, default_value_t = 24)]
        max_hours: u64,
        /// Why a C over the limits is fine.
        #[arg(long = "override", value_name = "REASON")]
        override_reason: Option<String>,
        /// A full SHA C must contain, one of the commits listed.
        #[arg(long, value_name = "SHA")]
        require: Option<String>,
        #[command(flatten)]
        tag_format: TagFormatArg,
    },
    /// A release dispatched from main: what to do about the lock another run may hold.
    Lock {
        /// This run's id.
        #[arg(long)]
        run: u64,
        /// The run id the lock names, `none` when there is no lock, `unknown` when it names none.
        #[arg(long)]
        owner: String,
        /// The owner run's status as GitHub gives it, or its conclusion once completed (queued, success, failure,
        /// cancelled and the rest); unknown when it can't be read.
        #[arg(long)]
        owner_status: Option<String>,
        /// The run that the annotation of the tag of the version at the lock's C names: a run id, `none` when there is
        /// no such tag, `unknown` when the tag names no run (lightweight, or made by hand).
        #[arg(long, value_name = "RUN")]
        tag_run: Option<String>,
        /// Whether main's version is above the version at the lock's C.
        #[arg(long)]
        main_past: Option<bool>,
        /// The version at the lock's C: main's is read from Cargo.toml and compared with it, in place of `--main-past`.
        #[arg(long, value_name = "VERSION", conflicts_with = "main_past")]
        held: Option<semver::Version>,
    },
    /// After a release: write main's next version into Cargo.toml and Cargo.lock, and the release into README pins.
    Bump {
        /// The version just released.
        #[arg(long, value_name = "VERSION")]
        released: semver::Version,
        /// Also commit those files through the git data API, move `--branch` to the commit, and open or update its
        /// pull request against `--base`. Reads and writes GitHub through `gh`; the repository is `$GITHUB_REPOSITORY`
        /// or the `origin` remote, as `gather` reads it. The title and body name the released version's tag in
        /// `--tag-format`.
        #[arg(long = "open-pr")]
        open_pr: bool,
        /// The branch the bump commit is put on.
        #[arg(long, default_value = "release-bump")]
        branch: String,
        /// The branch the pull request opens against.
        #[arg(long, default_value = "main")]
        base: String,
        /// A file the bump didn't write that the commit also carries when it differs from `HEAD`, such as the
        /// `binary.json` copied from the released version's tag. Repeatable.
        #[arg(long = "include", value_name = "PATH")]
        includes: Vec<String>,
        #[command(flatten)]
        tag_format: TagFormatArg,
    },
    /// Whether the diff between two revisions only moves versions, as the bump after a release does. It judges the
    /// package or workspace at the top of the repository, and refuses a `--root` below it.
    Scope {
        #[arg(long)]
        base: String,
        #[arg(long)]
        head: String,
        /// The copy binary.json must equal if the diff adds or changes it, as `<rev>:<path>`, such as
        /// `v0.4.0:binary.json`. Without it, a change to binary.json is not only versions.
        #[arg(long, value_name = "REV:PATH")]
        binary_json: Option<String>,
    },
    /// CHANGELOG.md and its fragments, `changelog.d/<slug>.<kind>.md`.
    Changelog {
        #[command(subcommand)]
        action: ChangelogCmd,
    },
    /// The release workflow's facts, read from the GitHub API through `gh`, in the form `lock` and `pick` take.
    Gather {
        #[command(subcommand)]
        action: GatherCmd,
        /// How release tags are named: `{version}` once, where the version goes, such as `{version}` or
        /// `v/{version}`. Only tags named so are read, and when there are tags and none is named so, it is refused.
        #[arg(long = "tag-format", value_name = "FORMAT", default_value = "v{version}", global = true)]
        tag_format: TagFormat,
    },
    /// Crates.io publishing, decided: which workspace crates are publishable and pending. With none publishable
    /// every command is a no-op, so a release workflow runs this unconditionally.
    Publish {
        #[command(subcommand)]
        action: PublishCmd,
        /// The sparse index: a URL (`https://index.crates.io`), or a local directory laid out the same way.
        #[arg(long = "index", value_name = "URL_OR_DIR", default_value = "https://index.crates.io", global = true)]
        index: String,
    },
    /// Publish one crate by crates.io trusted publishing: exchange the workflow's OIDC token for a short-lived
    /// crates.io token, publish with it, and revoke it on every exit — including a failed publish and an interrupt.
    /// A version already on crates.io does nothing.
    PublishCrate {
        /// The crate to publish.
        #[arg(long)]
        name: String,
        /// The version to publish.
        #[arg(long, value_name = "VERSION")]
        version: semver::Version,
        /// The crates.io API base.
        #[arg(long = "api", value_name = "URL", default_value = "https://crates.io/api/v1")]
        api: String,
        /// The OIDC token endpoint; `$ACTIONS_ID_TOKEN_REQUEST_URL` when unset. Its request token comes from
        /// `$ACTIONS_ID_TOKEN_REQUEST_TOKEN`, never a flag, so neither secret is in a process list.
        #[arg(long = "token-url", value_name = "URL")]
        token_url: Option<String>,
    },
    /// The project's license, from root Cargo.toml's [workspace.package] or [package]: the SPDX expression, or with
    /// `--brew` the Homebrew formula's license line.
    License {
        #[arg(long)]
        brew: bool,
    },
    /// Set a release version in the manifests: [workspace.package] version (or [package] version), every internal
    /// path dependency pinned exactly `=VERSION`, and with `--package-manifest` each of those too. Accepts a
    /// prerelease, unlike the bump after a release.
    SetVersion {
        version: semver::Version,
        /// Another manifest to set the [package] version in, such as desktop/Cargo.toml. Repeatable.
        #[arg(long = "package-manifest", value_name = "PATH")]
        package_manifests: Vec<PathBuf>,
    },
    /// Render the Homebrew formula from a release's checksums. It writes the formula and nothing else: no network, no
    /// token, no push.
    Brew(BrewArgs),
    /// Open the release pull request: branch `release/vX.Y.Z` from `--base`, set the version, refresh the lockfile,
    /// cut the changelog, commit, push and open the pull request whose body is that changelog section.
    Release {
        version: semver::Version,
        /// YYYY-MM-DD for the changelog section; today, UTC, when unset.
        #[arg(long)]
        date: Option<String>,
        /// The branch the pull request opens against, and the release branch starts from.
        #[arg(long, default_value = "main")]
        base: String,
        /// A manifest whose [package] version moves with the release, such as desktop/Cargo.toml. Repeatable.
        #[arg(long = "package-manifest", value_name = "PATH")]
        package_manifests: Vec<PathBuf>,
        #[command(flatten)]
        tag_format: TagFormatArg,
    },
    /// The one-time release setup: the workflow environments (instead of clicking through Settings), and the first
    /// crates.io publish (trusted publishing can't create a crate).
    Init {
        #[command(subcommand)]
        action: InitCmd,
    },
    /// The release setup checked before anything builds: unpublished crates (an error for a release) and missing
    /// environments (always a warning).
    Preflight {
        /// `error` for a release, `warning` for a dry run.
        level: String,
        /// The sparse index to read, as `publish --index`.
        #[arg(long = "index", value_name = "URL_OR_DIR", default_value = "https://index.crates.io")]
        index: String,
    },
    /// Check the `cargo binstall` metadata against a release's archives: each target's pkg-url archive is in dist,
    /// and holds the binary at bin-dir.
    Binstall {
        /// The manifest with [package.metadata.binstall].
        #[arg(long, value_name = "PATH")]
        manifest: PathBuf,
        /// The directory of packaged archives.
        #[arg(long, value_name = "PATH")]
        dist: PathBuf,
        /// The archive label, the release's version.
        #[arg(long)]
        label: String,
        /// The binary's name; the manifest's package name when unset.
        #[arg(long)]
        bin: Option<String>,
        /// A shipped target. Repeatable; the workflow's seven when none is given.
        #[arg(long)]
        targets: Vec<String>,
    },
    /// Stage a release archive and make it: `<prefix>-<label>-<target>` with the executable and files, tar.gz or
    /// zip on Windows. Files go in sorted by name, so the archive's order is the same every time. With `--app` it is a
    /// desktop app: for an Apple target a signed `.app` in a zip, elsewhere the same archive as without.
    Package(PackageArgs),
    /// Verify one release archive against SHA256SUMS, unpack it and run its `--version`, as a user would. With `--app`,
    /// launch the desktop app instead, wait until Rune says it is ready, and stop it.
    Smoke(SmokeArgs),
    /// Release notes: the changelog section, the commits since the previous tag, and the install text given.
    Notes {
        /// The release tag, `v1.2.3`. It must be in `--tag-format`, and the previous tag is the nearest one in it.
        #[arg(long)]
        tag: String,
        #[command(flatten)]
        tag_format: TagFormatArg,
        /// The commit the notes are for; the tag when unset (a release PR's tag exists only once published).
        #[arg(long)]
        rev: Option<String>,
        /// A file holding the install and verify text to append. `{name}` (the root package's), `{version}` and `{tag}`
        /// are filled in, `{{` and `}}` are braces, and any other brace is refused.
        #[arg(long, value_name = "PATH")]
        install: Option<PathBuf>,
        /// The changelog to take the version's section from; `CHANGELOG.md` when it is there.
        #[arg(long, value_name = "PATH")]
        changelog: Option<PathBuf>,
    },
    /// Pre-push attestations: sign what the pre-push gate checked, and verify it for a pull request.
    Attest {
        #[command(subcommand)]
        action: AttestCmd,
    },
}

#[derive(Subcommand)]
enum AttestCmd {
    /// Write a new signing key, and print the line that lists it in `ci/attest-signers.txt`, but for the name.
    Keygen {
        /// The file to write, readable only by its owner. One that is there is never replaced.
        #[arg(value_name = "PATH")]
        key_file: PathBuf,
    },
    /// Sign what the gate checked on a commit, and print the attestation.
    Sign {
        /// The signing key, from `keygen`.
        #[arg(long, value_name = "PATH")]
        key_file: PathBuf,
        /// The checks that ran, `fmt,clippy,test`.
        #[arg(long, value_name = "NAMES")]
        checks: String,
        /// Whether they all passed.
        #[arg(long, value_parser = ["pass", "fail"])]
        result: String,
        /// The commit they ran on.
        #[arg(long, default_value = "HEAD")]
        commit: String,
    },
    /// Whether a pull request's head has an attestation that holds: `attest=verified`, `none` or `ineligible`, or
    /// `rejected` with exit code 1. Not for a pull request from a fork: it runs the gate's `--plan` in the checkout.
    Check(AttestCheckArgs),
}

/// `attest check`'s flags.
#[derive(clap::Args)]
struct AttestCheckArgs {
    /// The pull request's base commit: its list of signers is the one that counts.
    #[arg(long)]
    base: String,
    /// The pull request's head commit, which must be the one checked out.
    #[arg(long)]
    head: String,
    /// The pull request's branch.
    #[arg(long)]
    branch: String,
    /// A branch that starts with this is a release's, and gets every check.
    #[arg(long, default_value = "release/")]
    release_prefix: String,
    /// The repository; `$GITHUB_REPOSITORY`, else `origin`.
    #[arg(long)]
    repo: Option<String>,
    /// The pre-push gate, from the top of the repository: `<gate> --plan`, with the base in `$PREPUSH_BASE`, prints
    /// the checks this pull request needs, one a line.
    #[arg(long, value_name = "PATH", default_value = "scripts/prepush.sh")]
    gate: String,
    /// The list of who may sign, from the top of the repository: `<public key> <name>` a line.
    #[arg(long, value_name = "PATH", default_value = "ci/attest-signers.txt")]
    signers: String,
}

impl Cmd {
    /// Whether it decides for every crate.
    fn per_crate(&self) -> bool {
        match self {
            Cmd::Tag { per_crate, .. } | Cmd::Push { per_crate, .. } | Cmd::Pr { per_crate, .. } | Cmd::Manual { per_crate, .. } => {
                per_crate.per_crate
            }
            _ => false,
        }
    }
}

#[derive(Subcommand)]
enum InitCmd {
    /// Create the `release` and `crates-io` environments, deployable only from `main` and tags in `--tag-format`
    /// (`v*` for the default), keeping any reviewers and wait timer they have. Needs admin on the repository.
    Environments {
        /// The repository; `$GITHUB_REPOSITORY`, else `origin`.
        #[arg(long)]
        repo: Option<String>,
        #[command(flatten)]
        tag_format: TagFormatArg,
    },
    /// The first crates.io publish: publish the crates crates.io has never seen (a new version of one already
    /// there waits for the release), then print each crate's trusted-publisher page and the values to enter.
    FirstPublish {
        /// The sparse index to read, as `publish --index`.
        #[arg(long = "index", value_name = "URL_OR_DIR", default_value = "https://index.crates.io")]
        index: String,
    },
}

#[derive(Subcommand)]
enum PublishCmd {
    /// `name version` of every publishable workspace crate.
    List,
    /// The publishable ones whose version is not on the index yet.
    Pending,
    /// `cargo package --locked` for every publishable crate, each built from its `.crate`.
    Package,
    /// `cargo semver-checks` for pending crates that already have a release, the baseline.
    Semver,
    /// `name version` of every publishable crate with at least one release on the index.
    Released,
    /// `cargo semver-checks` for every released crate: as a minor release while its version is still the published
    /// one, otherwise as its bump.
    Api,
    /// One `cargo publish --locked -p a -p b ...` for every pending crate. Refuses a dirty tree first.
    Publish,
    /// Names of publishable crates with no version on the index at all: trusted publishing can't create a crate.
    Unpublished,
}

#[derive(Subcommand)]
enum GatherCmd {
    /// What `lock` needs about the lock `release-in-progress`: `owner=none` with no lock; otherwise `lock=` and
    /// `owner=`, plus `parent=` and `held=` for this run's own lock, or `owner-status=`, `held=` and `tag-run=` for
    /// another run's. Nothing here writes to GitHub.
    Lock {
        /// This run's id.
        #[arg(long)]
        run: u64,
    },
    /// What `pick` needs: main's first-parent commits from `--tip`, each with its own CI push run's verdict, written
    /// to `--commits` (`-` for stdout), and `highest=`, the highest version that has a tag. Reads only.
    Pick {
        /// The commit to start from.
        #[arg(long, default_value = "HEAD")]
        tip: String,
        /// Where the commits go, one a line: `<sha> <unix time> <status>`. Relative to `--root`; `-` is stdout.
        #[arg(long, value_name = "PATH")]
        commits: PathBuf,
        /// A full SHA the walk must reach before it stops at the first green one.
        #[arg(long, value_name = "SHA")]
        require: Option<String>,
        /// How many commits C may be behind the tip, as `pick` reads it: without an override the walk stops one past.
        #[arg(long, default_value_t = 10)]
        max_commits: usize,
        /// Why a C over the limits is fine; its presence alone stops the walk's cap, as in the workflow.
        #[arg(long = "override", value_name = "REASON")]
        override_reason: Option<String>,
        /// Wait up to this many minutes for the tip's own CI run to finish before walking, as the release workflow
        /// waited (45): a pending run, or no run in its first five checks, is polled every `--poll-seconds`.
        #[arg(long, default_value_t = 0)]
        wait_minutes: u64,
        /// Seconds between the tip's verdict checks while waiting with `--wait-minutes`.
        #[arg(long, default_value_t = 60)]
        poll_seconds: u64,
    },
    /// A release's tag, `v<version>` in the default `--tag-format`: `tag-run=none` when there is none, else
    /// `commit=<target sha>` and `tag-run=<run id|unknown>` (the run its annotation names, or unknown for a
    /// lightweight tag or one naming none).
    Tag {
        /// The version whose tag is read, named as `--tag-format` says.
        #[arg(long, value_name = "VERSION")]
        version: semver::Version,
    },
}

#[derive(Subcommand)]
enum ChangelogCmd {
    /// Every fragment is named `<slug>.<kind>.md` and written as `- ` bullets, nothing else is in `changelog.d/`, and
    /// `CHANGELOG.md`, if there is one, has an Unreleased section `cut` can fold in. Either may be missing, not both.
    Check,
    /// Move Unreleased's entries and the fragments' under a new `## [VERSION] - DATE`, and delete the fragments.
    Cut {
        version: semver::Version,
        /// YYYY-MM-DD.
        date: String,
    },
    /// Print a version's entries, `Unreleased` too, without its heading: nothing if it has none.
    Section { version: String },
    /// Does a pull request that changes shipped code say what changed for users? The changed paths come from stdin
    /// (or `--changed`), one a line, as `fragment.sh` read them.
    Need {
        /// Code a user runs, by path prefix, such as `crates/`. Repeatable; with none, `crates/`, `apps/` and `src/`.
        #[arg(long = "shipped", value_name = "PREFIX")]
        shipped: Vec<String>,
        /// Paths that never need an entry, by `*` glob, such as `*/tests/*`. Repeatable, on top of `*/tests/*` and
        /// `*/benches/*`, and they win over `--shipped`.
        #[arg(long = "not-shipped", value_name = "GLOB")]
        not_shipped: Vec<String>,
        /// The pull request's labels, comma-separated as the workflow joins them.
        #[arg(long = "labels", value_name = "LIST")]
        labels: Option<String>,
        /// The pull request author's login.
        #[arg(long)]
        author: Option<String>,
        /// The pull request body.
        #[arg(long)]
        body: Option<String>,
        /// The changed paths, one a line, in this file (`-` is stdin). Without it they come from stdin.
        #[arg(long = "changed", value_name = "PATH")]
        changed: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct UntaggedArg {
    /// A push releases any version without a tag, not only one that it raised. Needs every tag.
    #[arg(long = "untagged")]
    on: bool,
}

#[derive(clap::Args)]
struct RaisedAheadArg {
    /// The version is raised right after a release, to open the next one's development: a raise from a version with a tag
    /// to exactly its next patch isn't a release.
    #[arg(long = "raised-ahead", conflicts_with_all = ["on", "per_crate"])]
    raised_ahead: bool,
}

#[derive(clap::Args)]
struct TagFormatArg {
    /// How release tags are named: `{version}` once, where the version goes, such as `{version}` or `v/{version}`.
    /// A command that reads the tags reads only those, and refuses when there are tags and none is named so.
    #[arg(long = "tag-format", value_name = "FORMAT", default_value = "v{version}")]
    format: TagFormat,
}

#[derive(clap::Args)]
struct PerCrateArgs {
    /// Decide for every crate of the workspace by its own version and tags, and print `mode=` and `why=` for them
    /// together, `crates=` (a JSON list) and `matrix=` (those to release or rehearse) instead of one version.
    #[arg(long = "per-crate")]
    per_crate: bool,
    /// How the tags of the crates with a version of their own are named: `{name}` once, then `{version}` once. The
    /// crates that take the workspace's version have the root's tag, in `--tag-format`.
    #[arg(long = "crate-tag-format", value_name = "FORMAT", default_value = "{name}-v{version}", requires = "per_crate")]
    crate_format: CrateTagFormat,
}

#[derive(clap::Args)]
struct ChangelogArg {
    /// Refuse a release, or a pull request that would release, whose changelog has no entry for the version. With
    /// `--per-crate`, the path is from the directory of each crate with a version of its own.
    #[arg(long = "changelog", value_name = "PATH")]
    path: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("release-plan: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let root = cli.root.as_path();
    match cli.command {
        Cmd::Pick { commits, highest, max_commits, max_hours, override_reason, require, tag_format } => {
            let text = if commits.as_os_str() == "-" {
                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text).context("read the commits from stdin")?;
                text
            } else {
                read(&root.join(&commits))?
            };
            let commits = pick::parse_commits(&text).context("--commits")?;
            let highest = match highest.as_str() {
                "none" => None,
                v => Some(Version::parse(v.strip_prefix('v').unwrap_or(v)).with_context(|| format!("--highest `{v}`"))?),
            };
            let facts = pick::Facts {
                commits: &commits,
                highest: highest.as_ref(),
                limits: pick::Limits { commits: max_commits, hours: max_hours },
                override_reason: override_reason.as_deref(),
                require: require.as_deref(),
            };
            let picked = pick::decide_with(&facts, &tag_format.format, |sha| -> anyhow::Result<Version> {
                version_at(root, sha)?.and_then(|v| v.context("no version")).with_context(|| format!("Cargo.toml at {sha}"))
            })?;
            print!("{picked}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Lock { run, owner, owner_status, tag_run, main_past, held } => {
            let owner = match owner.as_str() {
                "none" => lock::Owner::Nobody,
                "unknown" => lock::Owner::Unknown,
                id => lock::Owner::Run(id.parse().with_context(|| format!("--owner `{id}` isn't a run id, none or unknown"))?),
            };
            let tag = match tag_run.as_deref() {
                None => None,
                Some("none") => Some(lock::Tag::Missing),
                Some("unknown") => Some(lock::Tag::Unnamed),
                Some(id) => Some(lock::Tag::Run(id.parse().with_context(|| format!("--tag-run `{id}` isn't a run id, none or unknown"))?)),
            };
            let status = owner_status.map(|s| s.parse::<lock::RunStatus>()).transpose().context("--owner-status")?;
            let main_past = match held {
                Some(held) => Some(manifest::version(&read(&root.join("Cargo.toml"))?).context("Cargo.toml")? > held),
                None => main_past,
            };
            print!("{}", lock::decide(&lock::Facts { run, owner, status, tag, main_past })?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Advance { branch, commits } => advance_branch(root, &branch, &commits),
        Cmd::Bump { released, open_pr, branch, base, includes, tag_format } => {
            let bumped = bump_write(root, &released)?;
            let (mut changed, mut pr) = (bumped.changed.clone(), None);
            if open_pr
                && let Some((number, committed)) =
                    bump_open_pr(root, &released, &bumped.next, &branch, &base, &includes, &tag_format.format)?
            {
                changed = committed;
                pr = Some(number);
            }
            println!("version={}", bumped.next);
            println!("changed={}", changed.join(" "));
            if open_pr {
                println!("pr={}", pr.map_or_else(|| "none".to_owned(), |n| n.to_string()));
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Scope { base, head, binary_json } => only_versions(root, &base, &head, binary_json.as_deref()),
        Cmd::Changelog { action } => changelog(root, action),
        Cmd::Gather { action, tag_format } => gather_facts(root, action, &tag_format),
        Cmd::Publish { action, index } => publish_command(root, action, &index),
        Cmd::PublishCrate { name, version, api, token_url } => publish_crate(root, &name, &version, &api, token_url.as_deref()),
        Cmd::License { brew } => show_license(root, brew),
        Cmd::SetVersion { version, package_manifests } => set_version(root, &version, &package_manifests),
        Cmd::Brew(args) => render_brew(root, &args),
        Cmd::Release { version, date, base, package_manifests, tag_format } => {
            release_pr(root, &version, date.as_deref(), &base, &package_manifests, &tag_format.format)
        }
        Cmd::Init { action } => run_init(root, action),
        Cmd::Preflight { level, index } => run_preflight(root, &level, &index),
        Cmd::Binstall { manifest, dist, label, bin, targets } => check_binstall(root, &manifest, &dist, &label, bin.as_deref(), &targets),
        Cmd::Notes { tag, rev, install, changelog, tag_format } => {
            render_notes(root, &tag, rev.as_deref(), install.as_deref(), changelog.as_deref(), &tag_format.format)
        }
        Cmd::Attest { action } => run_attest(root, action),
        Cmd::Package(args) => run_package(root, &args),
        Cmd::Smoke(args) => run_smoke(root, &args),
        command if command.per_crate() => release_crates(root, command),
        command => release_event(root, command),
    }
}

/// `tag`, `push`, `pr` and `manual` with `--per-crate`.
fn release_crates(root: &Path, command: Cmd) -> anyhow::Result<ExitCode> {
    match command {
        Cmd::Tag { name, tag_format, changelog, per_crate } => {
            let decided = crates::decide_tag(&workspace_packages(root)?, &name, &tag_format.format, &per_crate.crate_format)?;
            print_crates(root, &decided, &changelog)
        }
        Cmd::Manual { tag_format, per_crate } => {
            let decided = crates::decide_manual(&workspace_packages(root)?, &tag_format.format, &per_crate.crate_format)?;
            print_crates(root, &decided, &ChangelogArg { path: None })
        }
        Cmd::Push { before, untagged, tag_format, changelog, per_crate, ahead: _ } => {
            let decided = decide_crates(root, &before, None, &tag_format.format, &per_crate.crate_format, untagged.on)?;
            print_crates(root, &decided, &changelog)
        }
        Cmd::Pr { branch, base, build_paths, release_prefix, untagged, tag_format, changelog, per_crate, ahead: _ } => {
            let fork = fork_from(root, &base)?;
            let build_change = build_change(root, &base, &fork, &build_paths)?;
            let pull_request = crates::PullRequest { release: branch.starts_with(&release_prefix), build_change };
            let decided = decide_crates(root, &fork, Some(&pull_request), &tag_format.format, &per_crate.crate_format, untagged.on)?;
            print_crates(root, &decided, &changelog)
        }
        _ => unreachable!("only these have `--per-crate`"),
    }
}

/// `tag`, `push`, `pr`, `manual` and `check`.
fn release_event(root: &Path, command: Cmd) -> anyhow::Result<ExitCode> {
    let text = read(&root.join("Cargo.toml"))?;
    let version = manifest::version(&text).context("Cargo.toml")?;
    let mut raised_ahead = false;
    let (event, changelog, format) = match command {
        Cmd::Check { manifests } => return check(root, &version, &text, &manifests),
        Cmd::Manual { tag_format, per_crate: _ } => (Event::Manual, ChangelogArg { path: None }, tag_format.format),
        Cmd::Tag { name, tag_format, changelog, per_crate: _ } => (Event::Tag { name }, changelog, tag_format.format),
        Cmd::Push { before, untagged, ahead, tag_format, changelog, per_crate: _ } => {
            let format = tag_format.format;
            raised_ahead = ahead.raised_ahead;
            ensure_all_tags(root)?;
            let policy = policy(root, &untagged, &format)?;
            let (before, tagged) = compare_with(root, &before, &version, &policy, &format)?;
            (Event::Push { before, tagged, policy }, changelog, format)
        }
        Cmd::Pr { branch, base, build_paths, release_prefix, untagged, ahead, tag_format, changelog, per_crate: _ } => {
            let format = tag_format.format;
            raised_ahead = ahead.raised_ahead;
            let policy = policy(root, &untagged, &format)?;
            let fork = fork_from(root, &base)?;
            let (before, tagged) = compare_with(root, &fork, &version, &policy, &format)?;
            let build_change = build_change(root, &base, &fork, &build_paths)?;
            let release = branch.starts_with(&release_prefix);
            (Event::PullRequest { release, build_change, before, tagged, policy }, changelog, format)
        }
        Cmd::Pick { .. }
        | Cmd::Advance { .. }
        | Cmd::Lock { .. }
        | Cmd::Bump { .. }
        | Cmd::Scope { .. }
        | Cmd::Changelog { .. }
        | Cmd::Gather { .. }
        | Cmd::Publish { .. }
        | Cmd::PublishCrate { .. }
        | Cmd::License { .. }
        | Cmd::SetVersion { .. }
        | Cmd::Brew(_)
        | Cmd::Preflight { .. }
        | Cmd::Binstall { .. }
        | Cmd::Notes { .. }
        | Cmd::Attest { .. }
        | Cmd::Package(_)
        | Cmd::Smoke(_)
        | Cmd::Init { .. }
        | Cmd::Release { .. } => {
            unreachable!("`run` decides these")
        }
    };
    let before_tagged = match &event {
        Event::Push { before: Some(before), .. } | Event::PullRequest { before: Some(before), .. }
            if raised_ahead && *before != version =>
        {
            tag_exists(root, before, &format)?
        }
        _ => false,
    };
    // Read whatever the event decides, so a file that can't be read is never hidden by a skip.
    let decision = match changelog.path {
        Some(path) => {
            let package = manifest::name(&text).context("Cargo.toml")?;
            let (name, text) = (path.display().to_string(), read(&root.join(&path))?);
            let changelog = Changelog { name: &name, text: &text, package: package.as_deref() };
            decide_raised_ahead(&version, &event, before_tagged, Some(&changelog), &format)?
        }
        // Without `--raised-ahead`, `before_tagged` is false and this is `decide_with`.
        None => decide_raised_ahead(&version, &event, before_tagged, None, &format)?,
    };
    print!("{decision}");
    // Only the root's version was decided. Say which members have their own, on stderr, so that the exit code and what
    // a workflow reads stay as they were.
    let mut listed = 0;
    let dirs = |dir: &str| directories(&root.join(dir), &mut listed);
    match members::own_versions(&text, &version, |path| read_if_there(&root.join(path)), dirs) {
        Ok(found) => {
            if let Some(note) = members::note(&version, &found) {
                eprintln!("note: {note}");
            }
        }
        Err(e) => eprintln!(
            "note: can't tell which workspace members have versions of their own: {}",
            format!("{e:#}").replace(['\r', '\n'], " ")
        ),
    }
    Ok(ExitCode::SUCCESS)
}

/// Where the checkout branched from `base`. Not the base's tip: a branch that fell behind would look as if it undid what
/// the base gained.
fn fork_from(root: &Path, base: &str) -> anyhow::Result<String> {
    let fork = git(root, &["merge-base", "--end-of-options", base, "HEAD"])
        .with_context(|| format!("can't find the merge base of `{base}` and HEAD"))?;
    Ok(fork.trim().to_owned())
}

/// For a `git diff` between two commits: a submodule that moved is a change, whatever `.gitmodules` (which a pull request
/// can write) or git's configuration says to ignore.
const SUBMODULES: &str = "--ignore-submodules=none";

/// The first file changed since `fork` that a build path covers. A build path that matches nothing is an error.
fn build_change(root: &Path, base: &str, fork: &str, build_paths: &[String]) -> anyhow::Result<Option<String>> {
    let changed = git(root, &["diff", SUBMODULES, "--name-only", "--no-renames", "-z", "--end-of-options", fork, "HEAD", "--"])?;
    let changed: Vec<&str> = changed.split_terminator('\0').collect();
    let build_change = changed.iter().find(|p| build_paths.iter().any(|b| covers(b, p))).map(|p| (*p).to_owned());
    // A typo would never match, and what it should rehearse would be skipped. One that changed is there.
    let mut unknown: Vec<&str> = build_paths.iter().map(String::as_str).collect();
    unknown.retain(|b| !changed.iter().any(|p| covers(b, p)));
    for rev in ["HEAD", base] {
        drop_existing(root, rev, &mut unknown)?;
    }
    ensure!(unknown.is_empty(), "--build-path matches nothing in HEAD or `{base}`: {} (a directory ends in `/`)", unknown.join(", "));
    Ok(build_change)
}

/// Every crate of the workspace, for `--per-crate`.
fn workspace_packages(root: &Path) -> anyhow::Result<Vec<members::Package>> {
    // A crate that isn't in the checkout would be missing from the answer, and nothing would say so.
    ensure!(
        git(root, &["config", "--type=bool", "--get", "core.sparseCheckout"]).unwrap_or_default().trim() != "true",
        "a sparse checkout may lack crates: check out everything first"
    );
    let text = read(&root.join("Cargo.toml"))?;
    let mut listed = 0;
    let dirs = |dir: &str| directories(&root.join(dir), &mut listed);
    members::packages(&text, |path| read_if_there(&root.join(path)), dirs)
}

/// Prints every crate's decision, once the changelogs cover those that need it.
fn print_crates(root: &Path, decided: &[crates::CrateDecision], changelog: &ChangelogArg) -> anyhow::Result<ExitCode> {
    if let Some(path) = &changelog.path {
        let path = path.to_str().context("--changelog isn't UTF-8")?;
        crates::check_changelogs(decided, path, |path| read(&root.join(path)))?;
    }
    print!("{}", crates::output(decided));
    Ok(ExitCode::SUCCESS)
}

/// `push --per-crate` and `pr --per-crate`: every crate's decision, against the commit `before`.
fn decide_crates(
    root: &Path,
    before: &str,
    pull_request: Option<&crates::PullRequest>,
    root_format: &TagFormat,
    crate_format: &CrateTagFormat,
    untagged: bool,
) -> anyhow::Result<Vec<crates::CrateDecision>> {
    ensure_all_tags(root)?;
    let packages = workspace_packages(root)?;
    let manifests: Vec<String> = std::iter::once("Cargo.toml".to_owned())
        .chain(packages.iter().filter(|p| p.publish && p.path != ".").map(members::Package::manifest))
        .collect();
    ensure_committed(root, &manifests)?;

    let (touched, blobs) = if is_no_commit(before) {
        (manifests.into_iter().map(|path| (path, crates::Touch::Added)).collect(), BTreeMap::new())
    } else {
        ensure_commit(root, before)?;
        touched_manifests(root, before)?
    };
    let texts = blob_bytes(root, blobs)?;
    let earlier = |path: &str| -> anyhow::Result<String> {
        let bytes = texts.get(path).with_context(|| format!("{path} wasn't a file at {before}"))?;
        String::from_utf8(bytes.clone()).ok().with_context(|| format!("{path} at {before} isn't UTF-8"))
    };
    let mut listed = 0;
    let dirs = |dir: &str| if root.join(dir).is_dir() { directories(&root.join(dir), &mut listed) } else { Ok(Vec::new()) };
    let previous = crates::previous(&packages, &touched, earlier, |path| read_if_there(&root.join(path)), dirs)?;
    Ok(crates::decide_all(&packages, &previous, &local_tags(root)?, root_format, crate_format, pull_request, untagged)?)
}

/// Every one of `manifests` has to be a file in HEAD under that very path. Git names a change by the path it has there,
/// so one reached through a symbolic link, in a submodule or never committed would look unchanged.
fn ensure_committed(root: &Path, manifests: &[String]) -> anyhow::Result<()> {
    let paths: Vec<&str> = manifests.iter().map(String::as_str).collect();
    let listed = git(root, &[&["ls-tree", "-z", "--end-of-options", "HEAD", "--"], paths.as_slice()].concat())?;
    // `<mode> <type> <object>\t<path>`; a symbolic link has the mode 120000.
    let files: BTreeSet<&str> = listed
        .split_terminator('\0')
        .filter_map(|l| l.split_once('\t'))
        .filter(|(kind, _)| kind.starts_with("100"))
        .map(|(_, p)| p)
        .collect();
    match paths.iter().find(|p| !files.contains(*p)) {
        None => Ok(()),
        Some(path) => bail!(
            "{} isn't a file in HEAD (is it behind a symbolic link, in a submodule or not committed?), so what changed in it can't be known",
            path.escape_debug()
        ),
    }
}

/// What happened to each manifest, and the blob of each that was a file before, by their paths.
type TouchedManifests = (BTreeMap<String, crates::Touch>, BTreeMap<String, String>);

/// `path`, from the top of the repository, as a path from the directory `root` below it: `../a` for `a` and `sub/`.
fn from_root(root: &str, path: &str) -> String {
    let (mut root, mut path) = (root, path);
    while let (Some((a, root_rest)), Some((b, path_rest))) = (root.split_once('/'), path.split_once('/'))
        && a == b
    {
        (root, path) = (root_rest, path_rest);
    }
    "../".repeat(root.matches('/').count()) + path
}

/// The `Cargo.toml` files of the repository that differ between the commit `before` and the checkout, by their paths
/// from `root`: a crate, or the whole workspace, can come from outside it.
fn touched_manifests(root: &Path, before: &str) -> anyhow::Result<TouchedManifests> {
    let args = ["diff", "--raw", "--no-renames", "--no-abbrev", "--no-relative", "-z", "--end-of-options", before, "--"];
    let raw = git(root, &[args.as_slice(), &[":(top,glob)**/Cargo.toml"]].concat())?;
    let below = git(root, &["rev-parse", "--show-prefix"])?;
    let below = below.strip_suffix('\n').unwrap_or(&below);
    let fields: Vec<&str> = raw.split_terminator('\0').collect();
    let (mut touched, mut blobs) = (BTreeMap::new(), BTreeMap::new());
    for pair in fields.chunks(2) {
        let [meta, path] = pair else { bail!("git diff --raw: an entry without a path") };
        let meta: Vec<&str> = meta.trim_start_matches(':').split_whitespace().collect();
        let [old_mode, _, old_blob, _, status] = meta[..] else { bail!("git diff --raw: `{}`", meta.join(" ")) };
        let touch = match status {
            "A" => crates::Touch::Added,
            "D" => crates::Touch::Deleted,
            "M" | "T" => crates::Touch::Changed,
            _ => bail!("git diff --raw: {} has the status `{status}`", path.escape_debug()),
        };
        let path = from_root(below, path);
        if old_mode.starts_with("100") {
            blobs.insert(path.clone(), old_blob.to_owned());
        }
        touched.insert(path, touch);
    }
    Ok((touched, blobs))
}

/// The contents of `blobs`, each a path and its blob, from one git: a release can touch every manifest, and starting
/// a git for each is most of the time.
fn blob_bytes(root: &Path, blobs: BTreeMap<String, String>) -> anyhow::Result<BTreeMap<String, Vec<u8>>> {
    if blobs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut git = Command::new("git");
    git.arg("-C").arg(root).args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut git = git.spawn().context("start git")?;
    let mut stdin = git.stdin.take().context("git cat-file: no stdin")?;
    let asked: String = blobs.values().flat_map(|blob| [blob.as_str(), "\n"]).collect();
    // From a thread: git answers while it is asked, and either pipe can fill up.
    let asking = std::thread::spawn(move || stdin.write_all(asked.as_bytes()));
    let out = git.wait_with_output().context("git cat-file")?;
    ensure!(out.status.success(), "git cat-file: {}", out.status);
    asking.join().ok().context("git cat-file: the thread that asks it stopped")?.context("git cat-file: ask")?;
    // For each, in order: `<blob> blob <size>`, a line break, the contents, a line break.
    let mut rest = out.stdout.as_slice();
    let mut found = BTreeMap::new();
    for (path, blob) in blobs {
        let end = rest.iter().position(|b| *b == b'\n').with_context(|| format!("git cat-file: no answer for {path}"))?;
        let header = String::from_utf8_lossy(&rest[..end]);
        let size = header.strip_prefix(&format!("{blob} blob ")).and_then(|size| size.parse::<usize>().ok());
        let size = size.with_context(|| format!("git cat-file: `{header}` for {path}"))?;
        let contents = rest[end + 1..].get(..size).with_context(|| format!("git cat-file: {path} is cut short"))?;
        found.insert(path, contents.to_vec());
        rest = rest[end + 1 + size..].strip_prefix(b"\n").context("git cat-file: no line break after a blob")?;
    }
    Ok(found)
}

/// The most directory entries to list for the members, files too: links can give one full directory thousands of paths.
const MAX_LISTED: usize = 1_000_000;

/// The names of the directories in `dir`, symbolic links to one too. `listed` counts the entries of every call.
fn directories(dir: &Path, listed: &mut usize) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry.with_context(|| format!("read {}", dir.display()))?;
        *listed += 1;
        anyhow::ensure!(*listed <= MAX_LISTED, "the directories the globs in workspace.members list have more than {MAX_LISTED} entries");
        let kind = entry.file_type().with_context(|| format!("read {}", entry.path().display()))?;
        if (kind.is_dir() || kind.is_symlink() && entry.path().is_dir())
            && let Ok(name) = entry.file_name().into_string()
        {
            names.push(name);
        }
    }
    Ok(names)
}

/// The files a bump writes, and so the ones its commit carries.
const BUMP_FILES: [&str; 3] = ["Cargo.toml", "Cargo.lock", "README.md"];

/// What a bump wrote: main's next version, and the files it changed to carry it.
struct Bumped {
    next: Version,
    changed: Vec<String>,
}

/// Writes main's next version after `released` into Cargo.toml and Cargo.lock, and `released` into the README's pins
/// that are below it.
fn bump_write(root: &Path, released: &Version) -> anyhow::Result<Bumped> {
    let text = read(&root.join("Cargo.toml"))?;
    let main = manifest::version(&text).context("Cargo.toml")?;
    let name = manifest::name(&text).context("Cargo.toml")?;
    let next = bump::next_version(&main, released)?;
    let lock = read_if_there(&root.join("Cargo.lock"))?;
    let readme_names: Vec<String> = if let Some(name) = &name {
        vec![name.clone()]
    } else {
        let mut names: Vec<String> = manifest::pins(&text).context("Cargo.toml")?.into_iter().map(|(name, _)| name).collect();
        if let Some(lock) = &lock {
            names.extend(bump::own_names(lock).context("Cargo.lock")?);
        }
        names.sort();
        names.dedup();
        names
    };
    let bumped = bump::manifest(&text, &next).context("Cargo.toml")?;
    let mut listed = 0;
    let dirs = |dir: &str| directories(&root.join(dir), &mut listed);
    let unmet = members::unmet_pins(&bumped, |path| read_if_there(&root.join(path)), dirs)?;
    ensure!(unmet.is_empty(), "Cargo would refuse the workspace at {next}: {}. Change the pin first", unmet.join("; "));
    let mut files = vec![("Cargo.toml", text.clone(), bumped)];
    if let Some(lock) = lock {
        let mut listed = 0;
        let dirs = |dir: &str| directories(&root.join(dir), &mut listed);
        let shared = members::sharing(&text, |path| read_if_there(&root.join(path)), dirs)
            .context("can't tell which workspace members share the version")?;
        let new = bump::shared_lockfile(&lock, &shared, &next).context("Cargo.lock")?;
        files.push(("Cargo.lock", lock, new));
    }
    if let Some(readme) = read_if_there(&root.join("README.md"))? {
        let mut new = readme.clone();
        for name in &readme_names {
            new = bump::readme(&new, name, released).context("README.md")?;
        }
        files.push(("README.md", readme, new));
    }
    // Everything is worked out before anything is written.
    files.retain(|(_, old, new)| old != new);
    for (path, _, new) in &files {
        std::fs::write(root.join(path), new).with_context(|| format!("write {path}"))?;
    }
    Ok(Bumped { next, changed: files.iter().map(|(p, _, _)| (*p).to_owned()).collect() })
}

/// `bump --open-pr`'s commit and pull request, through the git data API: the tree of what differs from `HEAD` among
/// the bump's files and `--include`d ones, a commit on `HEAD`, `--branch` moved or created there, and the pull
/// request against `--base` opened or edited. `None` when nothing differs — main already carries the bump, and the
/// lock's cleanup is the workflow's to make then, as it was in shell. A rerun after a half-done run finds the same
/// files still differing from `HEAD` and already-written files are not rewritten by `bump`, so it finishes the same
/// commit, moves the branch, and edits the pull request that is open.
fn bump_open_pr(
    root: &Path,
    released: &Version,
    next: &Version,
    branch: &str,
    base: &str,
    includes: &[String],
    format: &TagFormat,
) -> anyhow::Result<Option<(u64, Vec<String>)>> {
    let branch = apicommit::branch_name(branch).context("--branch")?;
    let base = apicommit::branch_name(base).context("--base")?;
    let title = apicommit::pr_title_with(next, released, format).context("--tag-format")?;
    let dirty = git(root, &["diff", "--name-only", "-z", "--"])?;
    let dirty: Vec<String> = dirty.split_terminator('\0').filter(|p| !p.is_empty()).map(ToOwned::to_owned).collect();
    for include in includes {
        ensure!(dirty.contains(include), "--include `{include}` doesn't differ from HEAD, so there is nothing to carry for it");
    }
    let unexpected: Vec<&str> = dirty
        .iter()
        .map(String::as_str)
        .filter(|p| !BUMP_FILES.contains(p) && !includes.iter().map(String::as_str).any(|i| i == *p))
        .collect();
    ensure!(
        unexpected.is_empty(),
        "the working tree also changes {}: bump --open-pr commits only the bump's files{}; commit or stash the rest first",
        unexpected.join(", "),
        if includes.is_empty() { "" } else { " and --include files" }
    );
    let mut paths: Vec<String> = BUMP_FILES.iter().filter(|p| dirty.contains(&p.to_string())).copied().map(str::to_owned).collect();
    for include in includes {
        if !paths.contains(include) {
            paths.push(include.clone());
        }
    }
    if paths.is_empty() {
        return Ok(None);
    }
    let slug = repo_slug(root)?;
    let api = format!("repos/{slug}");
    let texts: Vec<String> = paths.iter().map(|p| read(&root.join(p))).collect::<anyhow::Result<Vec<_>>>()?;
    let files: Vec<apicommit::File<'_>> = paths.iter().zip(&texts).map(|(path, content)| apicommit::File { path, content }).collect();
    let tip = git(root, &["rev-parse", "HEAD"])?.trim().to_owned();
    let base_tree = git(root, &["rev-parse", "HEAD^{tree}"])?.trim().to_owned();
    let body = apicommit::pr_body_with(next, released, &paths, format).context("--tag-format")?;
    let tree_text = gh_input(
        root,
        &["api", "--method", "POST", &format!("{api}/git/trees"), "--input", "-"],
        &apicommit::tree_body(&base_tree, &files)?,
    )
    .context("create the bump commit's tree")?;
    let tree = apicommit::created_sha(&tree_text, "the created tree").context("create the bump commit's tree")?;
    let commit_text = gh_input(
        root,
        &["api", "--method", "POST", &format!("{api}/git/commits"), "--input", "-"],
        &apicommit::commit_body(&title, &tree, &tip)?,
    )
    .context("create the bump commit")?;
    let commit = apicommit::created_sha(&commit_text, "the created commit").context("create the bump commit")?;
    move_branch(root, &api, &branch, &commit)?;
    let number = open_or_edit_pr(root, &slug, &branch, &base, &title, &body)?;
    Ok(Some((number, paths)))
}

/// Moves `branch` to `commit` when it is there — forcefully, a rerun on a new tip superseding the old bump — and
/// creates it there when it isn't.
fn move_branch(root: &Path, api: &str, branch: &str, commit: &str) -> anyhow::Result<()> {
    if gh_succeeds(root, &["api", &format!("{api}/git/ref/heads/{branch}")]) {
        gh_input(
            root,
            &["api", "--method", "PATCH", &format!("{api}/git/refs/heads/{branch}"), "--input", "-"],
            &apicommit::ref_update_body(commit)?,
        )
        .with_context(|| format!("move {branch} to the bump commit"))?;
    } else {
        gh_input(root, &["api", "--method", "POST", &format!("{api}/git/refs"), "--input", "-"], &apicommit::ref_body(branch, commit)?)
            .with_context(|| format!("create {branch} at the bump commit"))?;
    }
    Ok(())
}

/// The bump pull request against `base` on `branch`: edited when one is open, opened when none is.
fn open_or_edit_pr(root: &Path, slug: &str, branch: &str, base: &str, title: &str, body: &str) -> anyhow::Result<u64> {
    let listed = gh(root, &["pr", "list", "--repo", slug, "--head", branch, "--base", base, "--state", "open", "--json", "number"])
        .context("list the bump pull request")?;
    if let Some(number) = apicommit::first_pr_number(&listed).context("list the bump pull request")? {
        gh(root, &["pr", "edit", &number.to_string(), "--repo", slug, "--title", title, "--body", body])
            .context("update the bump pull request")?;
        return Ok(number);
    }
    let created = gh(root, &["pr", "create", "--repo", slug, "--head", branch, "--base", base, "--title", title, "--body", body])
        .context("open the bump pull request")?;
    apicommit::pr_number_from_url(&created).context("open the bump pull request")
}

/// `changelog check`, `cut`, `section` and `need`. Problems with the fragments or the changelog go to stderr and exit 1.
fn changelog(root: &Path, action: ChangelogCmd) -> anyhow::Result<ExitCode> {
    let problems = |lines: &str| {
        for line in lines.lines() {
            eprintln!("release-plan: {line}");
        }
        ExitCode::from(1)
    };
    match action {
        ChangelogCmd::Check => {
            // A repository that keeps only `CHANGELOG.md` gets the Unreleased check alone; one with neither has
            // nothing to check, which is no pass.
            let dir = fragment_dir(root)?;
            let changelog = read_if_there(&root.join("CHANGELOG.md"))?;
            ensure!(dir.is_some() || changelog.is_some(), "no changelog.d/ or CHANGELOG.md in {}", root.display());
            let mut found = dir.map_or_else(Vec::new, |dir| fragments::check(&dir.fragments(), &dir.others()));
            // What `cut` would refuse in Unreleased, refused now rather than after the tag.
            if let Some(text) = changelog {
                found.extend(fragments::check_unreleased(&text));
            }
            Ok(if found.is_empty() { ExitCode::SUCCESS } else { problems(&found.join("\n")) })
        }
        ChangelogCmd::Cut { version, date } => {
            let path = root.join("CHANGELOG.md");
            let text = read(&path)?;
            let dir = fragment_dir(root)?.unwrap_or_default();
            let new = match fragments::cut(&text, &dir.fragments(), &dir.others(), &version, &date) {
                Ok(new) => new,
                Err(e) => return Ok(problems(&e.to_string())),
            };
            std::fs::write(&path, new).with_context(|| format!("write {}", path.display()))?;
            for (name, _) in &dir.files {
                let file = root.join("changelog.d").join(name);
                std::fs::remove_file(&file).with_context(|| format!("delete {}", file.display()))?;
            }
            Ok(ExitCode::SUCCESS)
        }
        ChangelogCmd::Section { version } => {
            let text = read(&root.join("CHANGELOG.md"))?;
            print!("{}", fragments::package_section(&text, &version, package_name(root)?.as_deref()));
            Ok(ExitCode::SUCCESS)
        }
        ChangelogCmd::Need { shipped, not_shipped, labels, author, body, changed } => {
            let text = match &changed {
                Some(path) if path.as_os_str() == "-" => stdin_text()?,
                Some(path) => read(&root.join(path))?,
                None => stdin_text()?,
            };
            let changed: Vec<String> = text.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
            // A fragment the pull request deleted or moved away isn't there, and doesn't count.
            let present: Vec<&str> =
                changed.iter().map(String::as_str).filter(|p| fragments::counts_as_entry(p) && root.join(p).exists()).collect();
            let shipped: Vec<&str> =
                if shipped.is_empty() { vec!["crates/", "apps/", "src/"] } else { shipped.iter().map(String::as_str).collect() };
            let mut globs: Vec<&str> = vec!["*/tests/*", "*/benches/*"];
            globs.extend(not_shipped.iter().map(String::as_str));
            let labels: Vec<&str> = labels.as_deref().map_or_else(Vec::new, |list| list.split(',').collect());
            let answer = fragments::need(
                &changed.iter().map(String::as_str).collect::<Vec<_>>(),
                &present,
                &shipped,
                &globs,
                &labels,
                author.as_deref(),
                body.as_deref().unwrap_or_default(),
            );
            if answer.satisfied {
                println!("{}", answer.why);
                Ok(ExitCode::SUCCESS)
            } else {
                eprintln!("{}", answer.why);
                Ok(ExitCode::from(1))
            }
        }
    }
}

/// What `changelog.d/` holds: its fragments, read, and the names of everything else in it.
#[derive(Default)]
struct FragmentDir {
    files: Vec<(String, String)>,
    others: Vec<String>,
}

impl FragmentDir {
    fn fragments(&self) -> Vec<fragments::Fragment<'_>> {
        self.files.iter().map(|(name, text)| fragments::Fragment { name, text }).collect()
    }

    fn others(&self) -> Vec<&str> {
        self.others.iter().map(String::as_str).collect()
    }
}

/// `changelog.d/` under `root`, `None` if there is none. A link is never followed: it is one of the others.
fn fragment_dir(root: &Path) -> anyhow::Result<Option<FragmentDir>> {
    let path = root.join("changelog.d");
    let entries = match std::fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let mut dir = FragmentDir::default();
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", path.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().with_context(|| format!("read {}", entry.path().display()))?;
        // `x.MD` isn't one: `check` names it, where a case-insensitive match would pass a name `cut` can't read.
        let fragment = name.strip_suffix(".md").is_some();
        if kind.is_file() && fragment && entry.file_name().to_str().is_some() {
            if name != "README.md" {
                let text = read(&entry.path())?;
                dir.files.push((name, text));
            }
        } else {
            dir.others.push(name);
        }
    }
    Ok(Some(dir))
}

/// `gather lock` and `gather pick`: the workflow's reads, through `gh`. Every read succeeds before anything is
/// printed or written, so a failed read leaves no half-answer behind; what can't be read is exit 2 naming it. The
/// one exception is the owner run's status, which the workflow read as `unknown` when the run couldn't be read, and
/// `lock` refuses on `unknown` either way.
fn gather_facts(root: &Path, action: GatherCmd, format: &TagFormat) -> anyhow::Result<ExitCode> {
    let slug = repo_slug(root)?;
    let api = format!("repos/{slug}");
    match action {
        GatherCmd::Lock { run } => gather_lock(root, &api, run, format),
        GatherCmd::Pick { tip, commits, require, max_commits, override_reason, wait_minutes, poll_seconds } => {
            let log = git(root, &["log", "--first-parent", "--max-count=200", "--format=%H %ct", "--end-of-options", &tip])
                .with_context(|| format!("read main's history from `{tip}`"))?;
            let history = gather::parse_log(&log)?;
            let tip_sha = history[0].0.clone();
            for i in 1..=wait_minutes {
                let status = ci_verdict(root, &api, &tip_sha)?;
                let waiting = status == pick::Status::Pending || (status == pick::Status::None && i <= 5);
                if !waiting {
                    break;
                }
                if poll_seconds > 0 {
                    #[expect(clippy::disallowed_methods, reason = "wait for the tip's CI run, as the release workflow did")]
                    std::thread::sleep(std::time::Duration::from_secs(poll_seconds));
                }
            }
            let mut need = gather::required(require.as_deref(), &history);
            let mut listed: Vec<(String, pick::Status)> = Vec::new();
            let mut lines: Vec<String> = Vec::new();
            for (sha, time) in &history {
                let status = ci_verdict(root, &api, sha)?;
                let word = match status {
                    pick::Status::Success => "success",
                    pick::Status::Failure => "failure",
                    pick::Status::Cancelled => "cancelled",
                    pick::Status::Pending => "pending",
                    pick::Status::None => "none",
                };
                listed.push((sha.clone(), status));
                lines.push(format!("{sha} {time} {word}"));
                if need.as_deref() == Some(sha.as_str()) {
                    need = None;
                }
                if gather::stopped(&listed, need.is_some(), max_commits, override_reason.is_some()) {
                    break;
                }
            }
            let tags = gh(root, &["api", "--paginate", &tags_path(&api, format.prefix())]).context("read the tags")?;
            let highest = gather::highest_in(&tags, format).context("read the tags")?;
            if highest.is_none() {
                // None in the format among those with its prefix: are there tags in another, or none at all?
                format.newest(api_tags(root, &api)?.iter().map(String::as_str)).with_context(|| tag_format_hint(format))?;
            }
            let highest = highest.map_or_else(|| "none".to_owned(), |v| v.to_string());
            let body = format!("{}\n", lines.join("\n"));
            if commits.as_os_str() == "-" {
                println!("{body}highest={highest}");
            } else {
                std::fs::write(root.join(&commits), body).with_context(|| format!("write {}", commits.display()))?;
                println!("highest={highest}");
            }
            Ok(ExitCode::SUCCESS)
        }
        GatherCmd::Tag { version } => gather_tag(root, &api, &version, format),
    }
}

/// `gather lock`: the facts `lock` decides from, and what the pick job needs to resume or release a lock.
fn gather_lock(root: &Path, api: &str, run: u64, format: &TagFormat) -> anyhow::Result<ExitCode> {
    let refs =
        gh(root, &["api", &format!("{api}/git/matching-refs/heads/release-in-progress")]).context("read the release-in-progress branch")?;
    let found = gather::find_ref(&refs, "refs/heads/release-in-progress").context("read the release-in-progress branch")?;
    let Some(found) = found else {
        println!("owner=none");
        return Ok(ExitCode::SUCCESS);
    };
    let lock_sha = found.sha.clone();
    let commit = gh(root, &["api", &format!("{api}/git/commits/{}", found.sha)]).context("read the lock commit")?;
    let (lock_owner, parent) = gather::lock_commit(&commit).context("read the lock commit")?;
    // `lock_commit` names a run or nobody; a lock that names none is that.
    let lock::Owner::Run(owner) = lock_owner else {
        println!("lock={lock_sha}\nowner=unknown");
        return Ok(ExitCode::SUCCESS);
    };
    let held_text = gh(root, &["api", &format!("{api}/contents/Cargo.toml?ref={parent}"), "-H", "Accept: application/vnd.github.raw"])
        .with_context(|| format!("read Cargo.toml at the lock's parent, {parent}"))?;
    let held = manifest::version(&held_text).with_context(|| format!("Cargo.toml at the lock's parent, {parent}"))?;
    if owner == run {
        println!("lock={lock_sha}\nowner={owner}\nparent={parent}\nheld={held}");
        return Ok(ExitCode::SUCCESS);
    }
    let status = match gh(root, &["api", &format!("{api}/actions/runs/{owner}")]) {
        Ok(text) => gather::run_status(&text).context("read the lock owner's run")?,
        Err(_) => "unknown".to_owned(),
    };
    let tag = match find_tag(root, api, &held, format)? {
        None => lock::Tag::Missing,
        Some(found) if found.object_type != "tag" => lock::Tag::Unnamed,
        Some(found) => {
            let annotated = gh(root, &["api", &format!("{api}/git/tags/{}", found.sha)]).context("read the version's tag")?;
            gather::annotated_tag_run(&annotated).context("read the version's tag")?
        }
    };
    let tag_run = match tag {
        lock::Tag::Missing => "none".to_owned(),
        lock::Tag::Unnamed => "unknown".to_owned(),
        lock::Tag::Run(id) => id.to_string(),
    };
    println!("lock={lock_sha}\nowner={owner}\nowner-status={status}\nheld={held}\ntag-run={tag_run}");
    Ok(ExitCode::SUCCESS)
}

/// The ref of `version`'s tag on GitHub, named as `format` says. `None` only when it isn't there and the tags say it
/// isn't out: there are none, or some in the format and no other format's tag for it ([`TagFormat::tagged`]).
fn find_tag(root: &Path, api: &str, version: &Version, format: &TagFormat) -> anyhow::Result<Option<gather::FoundRef>> {
    let tag = format.name(version);
    let refs = gh(root, &["api", &tags_path(api, &tag)]).context("read the version's tag")?;
    if let Some(found) = gather::find_ref(&refs, &format!("refs/tags/{tag}")).context("read the version's tag")? {
        return Ok(Some(found));
    }
    let all = api_tags(root, api)?;
    let listed = format.tagged(version, all.iter().map(String::as_str)).with_context(|| tag_format_hint(format))?;
    ensure!(!listed, "{tag} is among the tags, but reading it alone found nothing: run again");
    Ok(None)
}

/// Every tag's name on GitHub, read when the tags with a format's prefix don't settle a question.
fn api_tags(root: &Path, api: &str) -> anyhow::Result<Vec<String>> {
    let text = gh(root, &["api", "--paginate", &tags_path(api, "")]).context("read the tags")?;
    gather::tag_names(&text).context("read the tags")
}

/// The API path of the tags whose names start with `prefix`; with none, every tag. Bytes that a URL path would
/// read otherwise are escaped.
fn tags_path(api: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        return format!("{api}/git/matching-refs/tags");
    }
    let mut path = format!("{api}/git/matching-refs/tags/");
    for b in prefix.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/+".contains(&b) {
            path.push(char::from(b));
        } else {
            path.push_str(&format!("%{b:02X}"));
        }
    }
    path
}

/// `gather tag`: the version's tag's target commit and the run its annotation names.
fn gather_tag(root: &Path, api: &str, version: &Version, format: &TagFormat) -> anyhow::Result<ExitCode> {
    let Some(found) = find_tag(root, api, version, format)? else {
        println!("tag-run=none");
        return Ok(ExitCode::SUCCESS);
    };
    if found.object_type != "tag" {
        println!("commit={}\ntag-run=unknown", found.sha);
        return Ok(ExitCode::SUCCESS);
    }
    let annotated = gh(root, &["api", &format!("{api}/git/tags/{}", found.sha)]).context("read the version's tag")?;
    let (commit, tag_run) = gather::annotated_tag(&annotated).context("read the version's tag")?;
    let tag_run = match tag_run {
        lock::Tag::Run(id) => id.to_string(),
        lock::Tag::Unnamed => "unknown".to_owned(),
        lock::Tag::Missing => "none".to_owned(),
    };
    println!("commit={commit}\ntag-run={tag_run}");
    Ok(ExitCode::SUCCESS)
}

/// ci.yml's verdict at `sha`: our own read for the tip wait and the walk, never a guess.
fn ci_verdict(root: &Path, api: &str, sha: &str) -> anyhow::Result<pick::Status> {
    let runs = gh(root, &["api", &format!("{api}/actions/workflows/ci.yml/runs?event=push&branch=main&head_sha={sha}&per_page=1")])
        .with_context(|| format!("read ci.yml's run at {sha}"))?;
    gather::verdict(&runs).with_context(|| format!("ci.yml's run at {sha}"))
}

/// Which repository `gh` reads: `$GITHUB_REPOSITORY` in the workflow, else the `origin` remote of this checkout.
fn repo_slug(root: &Path) -> anyhow::Result<String> {
    if let Ok(slug) = std::env::var("GITHUB_REPOSITORY")
        && !slug.trim().is_empty()
    {
        return gather::slug(&slug).context("GITHUB_REPOSITORY");
    }
    let url = git(root, &["remote", "get-url", "origin"]).context("no origin remote, and GITHUB_REPOSITORY isn't set")?;
    gather::slug_from_remote(url.trim()).context("the origin remote")
}

/// What `gh` prints, as UTF-8. It runs in `root`, so it reads the repository that checkout's remote names.
fn gh(root: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("gh").args(args).current_dir(root).output().context("start gh: is gh installed and on PATH?")?;
    gh_checked(out, args)
}

/// What `gh` prints when `body` is fed to its stdin (`gh api --input -`): the request bodies `apicommit` builds.
fn gh_input(root: &Path, args: &[&str], body: &str) -> anyhow::Result<String> {
    let mut child = Command::new("gh")
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("start gh: is gh installed and on PATH?")?;
    let mut stdin = child.stdin.take().context("gh's stdin")?;
    stdin.write_all(body.as_bytes()).context("write to gh")?;
    drop(stdin);
    gh_checked(child.wait_with_output().context("run gh")?, args)
}

/// Whether `gh` succeeds — the branch read that decides create against move. A `gh` that can't start is also not
/// success; the write that follows names it.
fn gh_succeeds(root: &Path, args: &[&str]) -> bool {
    matches!(Command::new("gh").args(args).current_dir(root).output(), Ok(out) if out.status.success())
}

fn gh_checked(out: std::process::Output, args: &[&str]) -> anyhow::Result<String> {
    if !out.status.success() {
        bail!("gh {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    String::from_utf8(out.stdout).with_context(|| format!("gh {}: not UTF-8", args.join(" ")))
}

/// `publish list|pending|package|semver`: the workspace's publishable crates from `cargo metadata`, and for the
/// last three, what the sparse index already has. An index error stops the run — never a guess that a crate is
/// unpublished — and a 404 is the one fact that reads as "not there".
fn publish_command(root: &Path, action: PublishCmd, index: &str) -> anyhow::Result<ExitCode> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let crates = workspace_crates(root, &cargo)?;
    let print = |krate: &publish::Crate| println!("{} {}", krate.name, krate.version);
    match action {
        PublishCmd::List => crates.iter().for_each(print),
        PublishCmd::Pending => {
            for pending in pending_crates(root, &crates, index)? {
                println!("{} {}", pending.name, pending.version);
            }
        }
        PublishCmd::Package => {
            if crates.is_empty() {
                println!("no publishable crates; nothing to package");
                return Ok(ExitCode::SUCCESS);
            }
            let mut args: Vec<String> = vec!["package".into(), "--locked".into()];
            if let Some(flag) = dirty_flag(root)? {
                args.push(flag);
            }
            for krate in &crates {
                args.extend(["-p".into(), krate.name.clone()]);
            }
            cargo_run(root, &cargo, &args, "cargo package")?;
        }
        PublishCmd::Semver => {
            let selected: Vec<_> = pending_crates(root, &crates, index)?.into_iter().filter(|p| p.has_earlier).collect();
            if selected.is_empty() {
                println!("no pending crate has an earlier release; nothing to check");
                return Ok(ExitCode::SUCCESS);
            }
            for pending in &selected {
                cargo_run(
                    root,
                    &cargo,
                    &["semver-checks".into(), "check-release".into(), "-p".into(), pending.name.clone()],
                    &format!("cargo semver-checks for {}", pending.name),
                )?;
            }
        }
        PublishCmd::Released => {
            for (krate, published) in index_versions(root, &crates, index)? {
                if publish::released(&published) {
                    print(krate);
                }
            }
        }
        PublishCmd::Api => {
            let mut any = false;
            for (krate, published) in index_versions(root, &crates, index)? {
                if publish::released(&published) {
                    any = true;
                    cargo_run(
                        root,
                        &cargo,
                        &publish::semver_args(&krate.name, &published, &krate.version),
                        &format!("cargo semver-checks for {}", krate.name),
                    )?;
                }
            }
            if !any {
                println!("no publishable crate has a release; nothing to check");
            }
        }
        PublishCmd::Publish => {
            let pending = pending_crates(root, &crates, index)?;
            if pending.is_empty() {
                println!("nothing to publish: every publishable crate is on the index");
                return Ok(ExitCode::SUCCESS);
            }
            let mut args: Vec<String> = vec!["publish".into(), "--locked".into()];
            if let Some(flag) = dirty_flag(root)? {
                args.push(flag);
            }
            for pending in &pending {
                args.extend(["-p".into(), pending.name.clone()]);
            }
            cargo_run(root, &cargo, &args, "cargo publish")?;
        }
        PublishCmd::Unpublished => {
            let pending = pending_crates(root, &crates, index)?;
            for name in publish::unpublished(&pending) {
                println!("{name}");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The workspace's publishable crates, from `cargo metadata` run in `root`.
fn workspace_crates(root: &Path, cargo: &str) -> anyhow::Result<Vec<publish::Crate>> {
    let manifest = root.join("Cargo.toml");
    let out = run_cargo(root, cargo, &["metadata", "--no-deps", "--format-version", "1", "--manifest-path", &manifest.to_string_lossy()])
        .context("read the workspace with cargo metadata")?;
    ensure!(out.status.success(), "cargo metadata: {}", String::from_utf8_lossy(&out.stderr).trim());
    publish::metadata(&String::from_utf8_lossy(&out.stdout)).context("cargo metadata")
}

/// Each publishable crate with the versions the index has of it.
fn index_versions<'a>(root: &Path, crates: &'a [publish::Crate], index: &str) -> anyhow::Result<Vec<(&'a publish::Crate, Vec<Version>)>> {
    let agent = index.contains("://").then(http_agent);
    let mut found = Vec::with_capacity(crates.len());
    for krate in crates {
        let text = index_text(root, index, &krate.name, agent.as_ref()).with_context(|| format!("look up {} on the index", krate.name))?;
        let published = publish::published_versions(&text).with_context(|| format!("look up {} on the index", krate.name))?;
        found.push((krate, published));
    }
    Ok(found)
}

/// The pending crates, naming each already-published one as it is skipped, as the shell did.
fn pending_crates(root: &Path, crates: &[publish::Crate], index: &str) -> anyhow::Result<Vec<publish::Pending>> {
    let mut pending = Vec::new();
    for (krate, published) in index_versions(root, crates, index)? {
        match publish::pending(krate, &published) {
            Some(pending_crate) => pending.push(pending_crate),
            None => eprintln!("{} {} is already on the index; skipping", krate.name, krate.version),
        }
    }
    Ok(pending)
}

/// A crate's index file: from a local directory laid out like the index, or over HTTPS. A missing file and a 404
/// are both empty — not on the index — and everything else is an error.
fn index_text(root: &Path, index: &str, name: &str, agent: Option<&ureq::Agent>) -> anyhow::Result<String> {
    let path = publish::index_path(name);
    let Some(agent) = agent else {
        return Ok(read_if_there(&root.join(index).join(&path))?.unwrap_or_default());
    };
    let url = format!("{}/{path}", index.trim_end_matches('/'));
    let mut last = String::new();
    for attempt in 1..=3 {
        match agent.get(&url).call() {
            Ok(mut res) if res.status().as_u16() == 200 => {
                return res
                    .body_mut()
                    .with_config()
                    .limit(16 << 20)
                    .read_to_string()
                    .map_err(|e| anyhow::anyhow!("index lookup for {name}: {e}"));
            }
            Ok(res) if res.status().as_u16() == 404 => return Ok(String::new()),
            Ok(res) => last = format!("index lookup for {name} returned HTTP {}", res.status().as_u16()),
            Err(e) => last = format!("index lookup for {name}: {e}"),
        }
        if attempt < 3 {
            #[expect(clippy::disallowed_methods, reason = "a server that just failed needs a moment")]
            std::thread::sleep(std::time::Duration::from_millis(100 * u64::try_from(attempt * attempt).unwrap_or(1)));
        }
    }
    bail!("{last}")
}

/// An HTTP client whose TLS is ring's, answering every status to look at, as ci-setup's does.
fn http_agent() -> ureq::Agent {
    use std::sync::Arc;
    use ureq::tls::{RootCerts, TlsConfig};
    #[expect(deprecated, reason = "ring has no post-quantum key exchange; the provider that does is a large C build")]
    let ring = Arc::new(rustls::crypto::ring::default_provider());
    ureq::Agent::config_builder()
        .tls_config(TlsConfig::builder().root_certs(RootCerts::WebPki).unversioned_rustls_crypto_provider(ring).build())
        .http_status_as_error(false)
        .timeout_connect(Some(std::time::Duration::from_secs(10)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
        .timeout_per_read(Some(std::time::Duration::from_secs(30)))
        .user_agent(concat!("release-plan/", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent()
}

/// `--allow-dirty` when the tree is clean, an error naming the changes when it isn't — `cargo package` counts a
/// git-ignored file a crate includes as uncommitted, so the tree is judged here, as the shell judged it. Outside a
/// git work tree, nothing: cargo decides.
fn dirty_flag(root: &Path) -> anyhow::Result<Option<String>> {
    match git(root, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(_) => {}
        Err(_) => return Ok(None),
    }
    let changes = git(root, &["status", "--porcelain", "--untracked-files=all"])?;
    if changes.trim().is_empty() {
        Ok(Some("--allow-dirty".into()))
    } else {
        bail!("uncommitted changes; commit or remove them first:\n{}", changes.trim_end())
    }
}

fn run_cargo(root: &Path, cargo: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new(cargo).args(args).current_dir(root).output().with_context(|| format!("start {cargo}: is cargo installed and on PATH?"))
}

/// Runs cargo, showing what it prints, and fails in its name when it does.
fn cargo_run(root: &Path, cargo: &str, args: &[String], what: &str) -> anyhow::Result<()> {
    let out = run_cargo(root, cargo, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    ensure!(out.status.success(), "{what} failed with {}", out.status);
    Ok(())
}

/// Revokes a minted crates.io token when it goes out of scope, whatever the scope ends by: the workflow's exit
/// trap, with the same warning when the revoke itself fails (the token expires on its own within 30 minutes).
struct Revoke {
    agent: ureq::Agent,
    api: String,
    token: String,
    armed: bool,
}

impl Revoke {
    fn fire(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let revoked = self
            .agent
            .delete(format!("{}/trusted_publishing/tokens", self.api.trim_end_matches('/')))
            .header("authorization", format!("Bearer {}", self.token))
            .call()
            .map(|res| res.status().is_success());
        if !revoked.unwrap_or(false) {
            eprintln!("warning: could not revoke the crates.io token; it expires on its own within 30 minutes");
        }
    }
}

impl Drop for Revoke {
    fn drop(&mut self) {
        self.fire();
    }
}

/// One crates.io/OIDC API call: `(status, body)`, the body bounded, every status handed back to look at. The
/// authorization value is a header here and in no error: errors name the call's purpose only.
fn api_call(what: &str, call: impl FnOnce() -> Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> anyhow::Result<(u16, String)> {
    let mut res = call().with_context(|| format!("{what}: is the network and the address right?"))?;
    let status = res.status().as_u16();
    let body =
        res.body_mut().with_config().limit(16 << 20).read_to_string().with_context(|| format!("{what}: its answer can't be read"))?;
    Ok((status, body))
}

/// `publish-crate`: skip what's out (or not on crates.io at all — trusted publishing can't create a crate), mint a
/// token from the workflow's OIDC JWT, publish with it in the environment only, and revoke it on every exit.
fn publish_crate(root: &Path, name: &str, version: &Version, api: &str, token_url: Option<&str>) -> anyhow::Result<ExitCode> {
    // Registered before anything is minted: a signal in the exchange window still stops cargo below (the loop's
    // first check) with the token revoked, instead of stranding it.
    let interrupted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, interrupted.clone())
        .and(signal_hook::flag::register(signal_hook::consts::SIGTERM, interrupted.clone()))
        .context("register the interrupt flag")?;
    let agent = http_agent();
    let api = api.trim_end_matches('/');
    let (status, body) = api_call("ask crates.io about the crate", || agent.get(format!("{api}/crates/{name}")).call())?;
    match status {
        404 => {
            println!("::warning::{name} isn't on crates.io yet: publish the first version by hand, then add the trusted publisher");
            return Ok(ExitCode::SUCCESS);
        }
        200 => {}
        code => bail!("crates.io answered {code} for {name}"),
    }
    if publish::crate_has_version(&body, version).with_context(|| format!("read {name} from crates.io"))? {
        println!("{name} {version} is already on crates.io");
        return Ok(ExitCode::SUCCESS);
    }
    let oidc_token = std::env::var("ACTIONS_ID_TOKEN_REQUEST_TOKEN").unwrap_or_default();
    ensure!(
        !oidc_token.is_empty(),
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN isn't set: publish-crate needs the workflow's OIDC token (id-token: write)"
    );
    let oidc_base = token_url.map(str::to_owned).or_else(|| std::env::var("ACTIONS_ID_TOKEN_REQUEST_URL").ok()).filter(|u| !u.is_empty());
    let Some(oidc_base) = oidc_base else {
        bail!("no OIDC token URL: pass --token-url or set ACTIONS_ID_TOKEN_REQUEST_URL");
    };
    let (status, body) = api_call("ask the OIDC provider for a token", || {
        agent.get(publish::oidc_url(&oidc_base)).header("authorization", format!("bearer {oidc_token}")).call()
    })?;
    ensure!(status == 200, "the OIDC provider answered {status}: is id-token: write granted?");
    let jwt = publish::oidc_value(&body).context("read the OIDC token")?;
    let request_body = publish::token_request(&jwt)?;
    let (status, body) = api_call("exchange the OIDC token with crates.io", || {
        agent.post(format!("{api}/trusted_publishing/tokens")).header("content-type", "application/json").send(request_body.as_str())
    })?;
    drop(jwt);
    ensure!(status == 200, "crates.io issued no token (HTTP {status}): is the trusted publisher (this repo, release.yml, crates-io) set?");
    let token = publish::trusted_token(&body).context("crates.io issued no token: is the trusted publisher set?")?;
    let mut revoke = Revoke { agent: agent.clone(), api: api.to_owned(), token, armed: true };

    // A signal also stops cargo: whoever sent it (Ctrl-C to the process group, a timeout to this process) must
    // not strand the token, which only the revoke on the way out spends.
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut child = Command::new(&cargo)
        // Named: without it cargo takes the root's crate, or every default member's.
        .args(["publish", "--locked", "-p", name])
        .current_dir(root)
        .env("CARGO_REGISTRY_TOKEN", &revoke.token)
        .stdin(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("start {cargo} publish"))?;
    let outcome = loop {
        if interrupted.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            break Err(anyhow::anyhow!("interrupted"));
        }
        match child.try_wait().context("wait for cargo publish")? {
            Some(status) => break Ok(status),
            None => {
                #[expect(clippy::disallowed_methods, reason = "polling a child a signal may cut short")]
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    };
    revoke.fire();
    if interrupted.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("release-plan: interrupted: cargo publish stopped, the token is revoked");
        return Ok(ExitCode::from(130));
    }
    match outcome {
        Ok(status) if status.success() => Ok(ExitCode::SUCCESS),
        Ok(status) => bail!("cargo publish failed with {status}"),
        Err(e) => Err(e),
    }
}

/// `advance`: keeps a branch at C, fast-forward only. Reads the branch from `origin`, pushes to it without force,
/// and refuses the repository's default branch (never push to `main`).
fn advance_branch(root: &Path, branch: &str, commits: &Path) -> anyhow::Result<ExitCode> {
    let branch = apicommit::branch_name(branch).context("--branch")?;
    let default = default_branch(root);
    ensure!(branch != default, "`{branch}` is the default branch: advance keeps a branch like `green`, and never pushes to {default}");
    let text = if commits.as_os_str() == "-" { stdin_text()? } else { read(&root.join(commits))? };
    let commits = pick::parse_commits(&text).context("--commits")?;
    let tip = match (branch_ref(root, &format!("refs/remotes/origin/{branch}"))?, branch_ref(root, &format!("refs/heads/{branch}"))?) {
        (Some(sha), _) | (None, Some(sha)) => Some(sha),
        (None, None) => None,
    };
    // The list ends at the first green commit, so the branch's commit is often not in it: ask git, never guess.
    let ancestry = match (tip.as_deref(), advance::target(&commits)) {
        (Some(tip), Some(c)) if tip != c.sha && !commits.iter().any(|o| o.sha == tip) => Some(ancestry(root, tip, &c.sha)),
        _ => None,
    };
    let mut answer = advance::decide_with(&commits, tip.as_deref(), ancestry.as_ref())?;
    if matches!(answer.action, advance::Action::Move | advance::Action::Create)
        && let Some(to) = answer.to.clone()
    {
        let on_main = fetch_main(root, &default).and_then(|()| on_first_parent_of_main(root, &default, &to));
        answer = advance::require_on_main(answer, on_main);
    }
    if matches!(answer.action, advance::Action::Move | advance::Action::Create)
        && let Some(to) = &answer.to
    {
        // No --force: a branch that moved under us makes this fail rather than rewrite it.
        git(root, &["--no-replace-objects", "push", "origin", &format!("{to}:refs/heads/{branch}")])
            .with_context(|| format!("push {branch} to {to}"))?;
    }
    println!("branch={branch}");
    println!("from={}", tip.as_deref().unwrap_or("none"));
    println!("to={}", answer.to.as_deref().unwrap_or("none"));
    print!("{answer}");
    Ok(ExitCode::SUCCESS)
}

/// The commit a ref names, `None` if the ref is absent. `rev-parse --verify --quiet` exits 1 for a missing ref and for
/// a ref file that is garbage, empty or unreadable alike (`show-ref --exists` tells them apart, but needs git 2.43).
/// So after an exit 1 a loose ref file that is there makes it an error: only no file, and no packed ref (that would
/// have answered), is "no branch".
fn branch_ref(root: &Path, name: &str) -> anyhow::Result<Option<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["--no-replace-objects", "rev-parse", "--verify", "--quiet", name])
        .output()
        .context("start git")?;
    match out.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())),
        Some(1) => {
            let path = git(root, &["rev-parse", "--git-path", name])?;
            match std::fs::symlink_metadata(root.join(path.trim())) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Ok(_) => bail!("{name} is there but git can't read it: fix or delete it, then run again"),
                Err(e) => bail!("{name}: {e}"),
            }
        }
        _ => bail!("git rev-parse {name}: {}", String::from_utf8_lossy(&out.stderr).trim()),
    }
}

/// Fetches `origin`'s default branch into `refs/remotes/origin/<default>`, so the check that C is on main reads
/// main as it is now, not as the run's checkout had it. Why not, if it can't.
fn fetch_main(root: &Path, default: &str) -> Result<(), String> {
    git(root, &["--no-replace-objects", "fetch", "-q", "origin", &format!("+refs/heads/{default}:refs/remotes/origin/{default}")])
        .map(drop)
        .map_err(|e| format!("{e:#}"))
}

/// Whether `c` is in `git rev-list --first-parent origin/<default>`, read from the tip and stopped at `c`, so a `c`
/// near the tip costs a few commits. Why not, if that can't be read.
fn on_first_parent_of_main(root: &Path, default: &str, c: &str) -> Result<bool, String> {
    use std::io::BufRead;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["--no-replace-objects", "rev-list", "--first-parent", &format!("refs/remotes/origin/{default}"), "--"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("start git: {e}"))?;
    let stdout = child.stdout.take().ok_or("no git output")?;
    let mut found = false;
    for line in std::io::BufReader::new(stdout).lines() {
        if line.map_err(|e| format!("read git: {e}"))?.trim() == c {
            found = true;
            break;
        }
    }
    if found {
        // Enough read: stop git rather than let it walk the rest.
        let _ = child.kill();
        let _ = child.wait();
        return Ok(true);
    }
    let out = child.wait_with_output().map_err(|e| format!("wait for git: {e}"))?;
    if out.status.success() {
        Ok(false)
    } else {
        Err(format!("git rev-list origin/{default}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// How `branch` stands to `c` in this clone's history. A shallow clone, or a commit that isn't here, is `Unknown`:
/// there, "not an ancestor" can't be told from "the history is cut off".
fn ancestry(root: &Path, branch: &str, c: &str) -> advance::Ancestry {
    use advance::Ancestry::{Ahead, Behind, Diverged, Unknown};
    match git(root, &["rev-parse", "--is-shallow-repository"]) {
        Ok(out) if out.trim() == "false" => {}
        Ok(_) => return Unknown("this is a shallow clone: fetch the full history (fetch-depth: 0)".into()),
        Err(e) => return Unknown(format!("{e:#}")),
    }
    let is_ancestor = |a: &str, b: &str| -> Result<bool, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["--no-replace-objects", "merge-base", "--is-ancestor", a, b])
            .output()
            .map_err(|e| format!("start git: {e}"))?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(format!("git merge-base: {}", String::from_utf8_lossy(&out.stderr).trim())),
        }
    };
    match (is_ancestor(branch, c), is_ancestor(c, branch)) {
        (Ok(true), _) => Behind,
        (Ok(false), Ok(true)) => Ahead,
        (Ok(false), Ok(false)) => Diverged,
        (Err(e), _) | (_, Err(e)) => Unknown(e),
    }
}

/// The repository's default branch, from `origin/HEAD`, else `main` or `master` if one is there.
fn default_branch(root: &Path) -> String {
    if let Ok(head) = git(root, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]) {
        return head.trim().trim_start_matches("origin/").to_owned();
    }
    for name in ["main", "master"] {
        if git(root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_ok() {
            return name.to_owned();
        }
    }
    "main".to_owned()
}

/// `license`: the SPDX expression, or the Homebrew formula's license line.
fn show_license(root: &Path, brew: bool) -> anyhow::Result<ExitCode> {
    let spdx = license::spdx(&read(&root.join("Cargo.toml"))?).context("Cargo.toml")?;
    if brew {
        println!("{}", license::brew_line(&spdx));
    } else {
        println!("{spdx}");
    }
    Ok(ExitCode::SUCCESS)
}

/// `set-version`: the manifests, rewritten and checked.
fn set_version(root: &Path, version: &Version, others: &[PathBuf]) -> anyhow::Result<ExitCode> {
    write_versions(root, version, others)?;
    Ok(ExitCode::SUCCESS)
}

/// Writes `version` into root `Cargo.toml` and each of `others`, only the files that change.
fn write_versions(root: &Path, version: &Version, others: &[PathBuf]) -> anyhow::Result<()> {
    let paths = std::iter::once(PathBuf::from("Cargo.toml")).chain(others.iter().cloned());
    for path in paths {
        let full = root.join(&path);
        let text = read(&full)?;
        let new = bump::set_version(&text, version).with_context(|| format!("{}", path.display()))?;
        if new != text {
            std::fs::write(&full, new).with_context(|| format!("write {}", path.display()))?;
        }
    }
    Ok(())
}

/// Runs `command` to completion, showing what it printed, and fails in its name when it does.
fn run_tool(command: &mut Command, what: &str) -> anyhow::Result<()> {
    let out = command.output().with_context(|| format!("start {what}"))?;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    ensure!(out.status.success(), "{what} failed with {}", out.status);
    Ok(())
}

/// `attest`: a key, a signature, or whether a pull request's head has one that holds.
fn run_attest(root: &Path, action: AttestCmd) -> anyhow::Result<ExitCode> {
    match action {
        AttestCmd::Keygen { key_file } => {
            let key = attest::generate()?;
            let public = attest::public_key(&key)?;
            write_private(&key_file, &key).with_context(|| format!("write {}", key_file.display()))?;
            println!("{public}");
            eprintln!("wrote {}; to sign for a repository, list `{public} <your name>` in its signers", key_file.display());
        }
        AttestCmd::Sign { key_file, checks, result, commit } => {
            let key = std::fs::read(&key_file).with_context(|| format!("read {}", key_file.display()))?;
            let checks = attest::parse_checks(&checks).context("--checks")?;
            let entries = tree_of(root, &commit)?;
            let (tree, tools) = (attest::tree_key(&entries), attest::tools_hash(&entries));
            let statement = attest::Statement { key: tree, checks, tools, pass: result == "pass" };
            print!("{}", attest::sign(&key, statement).with_context(|| key_file.display().to_string())?);
        }
        AttestCmd::Check(args) => return check_attestation(root, &args),
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes a new file that only its owner can read; one that is there stays.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

/// Every entry of a commit's tree. A path that isn't UTF-8 is an error: read lossily, two trees could look the same.
fn tree_of(root: &Path, commit: &str) -> anyhow::Result<Vec<attest::Entry>> {
    let listed = git_bytes(root, &["ls-tree", "-r", "-z", "--full-tree", "--end-of-options", commit])?;
    Ok(attest::parse_tree(&String::from_utf8(listed).with_context(|| format!("a path in {commit} isn't UTF-8"))?)?)
}

/// `attest check`: the answer and its reason, and exit code 1 only for an attestation that doesn't hold.
fn check_attestation(root: &Path, args: &AttestCheckArgs) -> anyhow::Result<ExitCode> {
    let below = git(root, &["rev-parse", "--show-prefix"])?;
    ensure!(below.trim_end_matches('\n').is_empty(), "`attest check` needs the top of the repository as --root");
    // Written another way, a change to one of them wouldn't be noticed.
    for path in [&args.gate, &args.signers] {
        let plain = path.split('/').all(|part| !matches!(part, "" | "." | ".."));
        ensure!(plain, "`{path}` isn't a plain path from the top of the repository");
    }
    let commit = |rev: &str| -> anyhow::Result<String> {
        ensure_commit(root, rev)?;
        Ok(git(root, &["rev-parse", "--verify", "--end-of-options", &format!("{rev}^{{commit}}")])?.trim().to_owned())
    };
    let (base, head) = (commit(&args.base)?, commit(&args.head)?);
    // The gate plans for what is checked out.
    ensure!(commit("HEAD")? == head, "--head {head} isn't what is checked out");
    let answer = |attest: &str, why: &str| {
        println!("attest={attest}\nwhy={}", why.replace(['\r', '\n'], " "));
        Ok(ExitCode::from(u8::from(attest == "rejected")))
    };
    if args.branch.starts_with(&args.release_prefix) {
        return answer("ineligible", "a release's pull request gets every check");
    }
    // A moved file is listed at its old path too.
    let range = format!("{base}...{head}");
    let changed = git(root, &["diff", SUBMODULES, "--name-only", "--no-renames", "--no-relative", "-z", "--end-of-options", &range, "--"])?;
    if let Some(why) = attest::ineligible(changed.split_terminator('\0'), &[&args.gate, &args.signers]) {
        return answer("ineligible", &why);
    }
    let slug = match &args.repo {
        Some(slug) => gather::slug(slug).context("--repo")?,
        None => repo_slug(root)?,
    };
    let refs = gh(root, &["api", &format!("repos/{slug}/git/matching-refs/attest/{head}")]).context("read the attestation's ref")?;
    let Some(found) = gather::find_ref(&refs, &format!("refs/attest/{head}")).context("read the attestation's ref")? else {
        return answer("none", &format!("there is no refs/attest/{head}"));
    };
    let path = format!("repos/{slug}/contents/attestation?ref={}", found.sha);
    let text = gh(root, &["api", "-H", "Accept: application/vnd.github.raw", &path]).context("read the attestation")?;
    // The base's list, so that a pull request can't add its own key.
    let Some(signers) = text_at(root, &base, &args.signers)? else {
        return answer("rejected", &format!("the base has no {}", args.signers));
    };
    let signers: attest::Signers = signers.parse().with_context(|| format!("{} at the base", args.signers))?;
    let required = gate_plan(root, &args.gate, &base)?;
    let entries = tree_of(root, &head)?;
    let verified = text.parse::<attest::Attestation>().and_then(|attestation| {
        let name = attest::verify(&attestation, &entries, &signers, &required)?;
        Ok(format!("{name} signed {}; required: {}", attestation.statement.checks.join(","), required.join(",")))
    });
    match verified {
        Ok(why) => answer("verified", &why),
        Err(e) => answer("rejected", &e.to_string()),
    }
}

/// The checks the gate plans for what changed since `base`. A gate that fails is an error, never a plan without checks.
fn gate_plan(root: &Path, gate: &str, base: &str) -> anyhow::Result<Vec<String>> {
    let program = root.canonicalize().with_context(|| format!("find {}", root.display()))?.join(gate);
    let out = Command::new(program).arg("--plan").env("PREPUSH_BASE", base).current_dir(root).output();
    let out = out.with_context(|| format!("start {gate}"))?;
    ensure!(out.status.success(), "{gate} --plan failed with {}: {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
    let plan = String::from_utf8(out.stdout).with_context(|| format!("{gate} --plan: not UTF-8"))?;
    let plan: Vec<&str> = plan.lines().collect();
    if plan.is_empty() {
        return Ok(Vec::new());
    }
    attest::parse_checks(&plan.join(",")).with_context(|| format!("{gate} --plan"))
}

/// `package`, for a command line tool or a desktop app.
fn run_package(root: &Path, args: &PackageArgs) -> anyhow::Result<ExitCode> {
    let archive = package::Archive { prefix: &args.prefix, label: &args.label, target: &args.target };
    archive.check()?;
    let Some(app) = args.app.app(&args.prefix)? else {
        return pack(root, &archive, &args.binary, &args.files, &args.out);
    };
    // Checked on every target, so a workflow's one command line fails on all of them, not on macOS only.
    let version = args.version.as_ref().context("--app needs --version")?;
    let from_env = || std::env::var("MACOSX_DEPLOYMENT_TARGET").ok().filter(|v| !v.is_empty());
    let min_macos = args.min_macos.clone().or_else(from_env).unwrap_or_else(|| "11.0".to_owned());
    let plist = app.info_plist(version, &min_macos)?;
    if archive.is_apple() {
        pack_app(root, &archive, &app, &plist, &args.binary, &args.files, &args.out)
    } else {
        pack(root, &archive, &args.binary, &args.files, &args.out)
    }
}

/// `smoke`, for a command line tool or a desktop app.
fn run_smoke(root: &Path, args: &SmokeArgs) -> anyhow::Result<ExitCode> {
    let archive = package::Archive { prefix: &args.prefix, label: &args.label, target: &args.target };
    archive.check()?;
    match (args.app.app(&args.prefix)?, &args.version) {
        (Some(app), _) => smoke_app(root, &args.dist, &archive, &app, &args.work, Duration::from_secs(args.timeout)),
        (None, Some(version)) => smoke(root, &args.dist, &archive, version, &args.work),
        (None, None) => bail!("smoke needs --version, or --app"),
    }
}

/// An empty directory at `path`: what was there is removed first.
fn fresh_dir(path: &Path) -> anyhow::Result<()> {
    if path.exists() {
        std::fs::remove_dir_all(path).with_context(|| format!("remove {}", path.display()))?;
    }
    std::fs::create_dir_all(path).with_context(|| format!("create {}", path.display()))
}

/// Copies `files` into `stage`, each by its own name, and gives the names sorted, so the archive's order is the same
/// every time. A name that is in `stage` already, the executable's or another file's, is refused, not overwritten.
fn stage_files(root: &Path, stage: &Path, files: &[PathBuf]) -> anyhow::Result<Vec<String>> {
    let mut named: Vec<(String, PathBuf)> =
        files.iter().map(|file| (file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()), file.clone())).collect();
    named.sort();
    for (n, file) in &named {
        ensure!(!n.is_empty(), "{} has no file name to go in the archive by", file.display());
        ensure!(!stage.join(n).exists(), "{} would overwrite another {n} in the archive", file.display());
        std::fs::copy(root.join(file), stage.join(n)).with_context(|| format!("copy {} into the archive", file.display()))?;
    }
    Ok(named.into_iter().map(|(n, _)| n).collect())
}

/// `package`: the staged archive and the archive tool.
fn pack(root: &Path, archive: &package::Archive, binary: &Path, files: &[PathBuf], out: &Path) -> anyhow::Result<ExitCode> {
    let name = archive.name();
    let out_dir = root.join(out);
    let stage_root = out_dir.join("stage");
    let stage = stage_root.join(&name);
    fresh_dir(&stage_root)?;
    std::fs::create_dir_all(&stage).with_context(|| format!("create {}", stage.display()))?;
    let executable = package::executable(archive.prefix, archive.target);
    std::fs::copy(root.join(binary), stage.join(&executable)).with_context(|| format!("copy {} into the archive", binary.display()))?;
    let named = stage_files(root, &stage, files)?;
    // The entries are listed, sorted, rather than the directory handed over whole: a directory's order is the
    // filesystem's, and the archive's order should be the same on every machine.
    let mut entries: Vec<String> = std::iter::once(executable).chain(named).map(|f| format!("{name}/{f}")).collect();
    entries.sort();
    let dest = out_dir.join(archive.file());
    if archive.extension() == "zip" {
        run_tool(Command::new("7z").args(["a", "-tzip", "-bso0"]).arg(&dest).args(&entries).current_dir(&stage_root), "7z")?;
    } else {
        let mut tar = Command::new("tar");
        tar.arg("-czf").arg(&dest).arg("-C").arg(&stage_root).args(&entries);
        if cfg!(target_os = "macos") {
            tar.env("COPYFILE_DISABLE", "1"); // no AppleDouble ._ files from macOS tar
        }
        run_tool(&mut tar, "tar")?;
    }
    packed(root, &stage_root, &dest)
}

/// `package --app` for an Apple target: the `.app` beside the files, signed ad hoc, in a zip made by `ditto`, which
/// keeps what a bundle needs. `codesign` and `ditto` are macOS's own, so it runs only there.
fn pack_app(
    root: &Path,
    archive: &package::Archive,
    app: &desktop::App,
    plist: &str,
    binary: &Path,
    files: &[PathBuf],
    out: &Path,
) -> anyhow::Result<ExitCode> {
    let name = archive.name();
    let out_dir = root.join(out);
    let stage_root = out_dir.join("stage");
    let stage = stage_root.join(&name);
    fresh_dir(&stage_root)?;
    let executable = stage.join(app.executable());
    let macos = executable.parent().context("the executable has no directory")?;
    std::fs::create_dir_all(macos).with_context(|| format!("create {}", macos.display()))?;
    std::fs::copy(root.join(binary), &executable).with_context(|| format!("copy {} into the app", binary.display()))?;
    let info = stage.join(app.bundle()).join("Contents/Info.plist");
    std::fs::write(&info, plist).with_context(|| format!("write {}", info.display()))?;
    stage_files(root, &stage, files)?;
    // Ad hoc: enough to run on Apple silicon, not a Developer ID and not notarized.
    run_tool(Command::new("codesign").args(["--force", "--sign", "-"]).arg(stage.join(app.bundle())), "codesign")?;
    let dest = out_dir.join(archive.app_file());
    run_tool(Command::new("ditto").args(["-c", "-k", "--keepParent"]).arg(&stage).arg(&dest), "ditto")?;
    packed(root, &stage_root, &dest)
}

/// The archive is made: the stage goes, and its path is printed.
fn packed(root: &Path, stage_root: &Path, dest: &Path) -> anyhow::Result<ExitCode> {
    std::fs::remove_dir_all(stage_root).with_context(|| format!("remove {}", stage_root.display()))?;
    println!("archive={}", dest.strip_prefix(root).unwrap_or(dest).display());
    Ok(ExitCode::SUCCESS)
}

/// The archive `file` in `dist`, once its SHA-256 is the one `SHA256SUMS` has.
fn checked_archive(root: &Path, dist: &Path, file: &str) -> anyhow::Result<PathBuf> {
    let dist_dir = root.join(dist);
    let want = brew::sha_for(&read(&dist_dir.join("SHA256SUMS"))?, file)?;
    let path = dist_dir.join(file);
    let got = sha256_of(&path)?;
    ensure!(got == want, "{file}: SHA-256 {got}, expected {want}");
    Ok(path)
}

/// Unpacks a `.zip` with 7z or a `.tar.gz` with tar.
fn unpack(archive: &Path, into: &Path) -> anyhow::Result<()> {
    if archive.extension().is_some_and(|e| e == "zip") {
        run_tool(Command::new("7z").args(["x", "-bso0"]).arg(format!("-o{}", into.display())).arg(archive), "7z")
    } else {
        run_tool(Command::new("tar").arg("-xzf").arg(archive).arg("-C").arg(into), "tar")
    }
}

/// `smoke`: the archive's checksum, its contents, and the executable's `--version`, from where it unpacked.
fn smoke(root: &Path, dist: &Path, archive: &package::Archive, version: &str, work: &Path) -> anyhow::Result<ExitCode> {
    let file = archive.file();
    let path = checked_archive(root, dist, &file)?;
    let work = root.join(work);
    fresh_dir(&work)?;
    unpack(&path, &work)?;
    let cli = work.join(archive.name()).join(package::executable(archive.prefix, archive.target));
    let out = Command::new(&cli).arg("--version").output().with_context(|| format!("run {}", cli.display()))?;
    ensure!(out.status.success(), "{} --version failed with {}", cli.display(), out.status);
    let got = String::from_utf8_lossy(&out.stdout).trim().replace('\r', "");
    let want = format!("{} {version}", archive.prefix);
    ensure!(got == want, "{} printed {got:?}, expected {want:?}", cli.display());
    println!("smoke OK: {file}");
    Ok(ExitCode::SUCCESS)
}

/// `smoke --app`: the archive's checksum, then the app launched from where it unpacked until Rune's ready receipt.
fn smoke_app(
    root: &Path,
    dist: &Path,
    archive: &package::Archive,
    app: &desktop::App,
    work: &Path,
    timeout: Duration,
) -> anyhow::Result<ExitCode> {
    let file = archive.app_file();
    let path = checked_archive(root, dist, &file)?;
    // Absolute: the app gets the receipt's directory by name, wherever it runs.
    let work = std::path::absolute(root.join(work)).context("--work")?;
    fresh_dir(&work)?;
    let unpacked = work.join(archive.name());
    let ready_dir = work.join("ready");
    ensure!(unpacked != ready_dir, "the archive can't be named {}", archive.name());
    let executable = package::executable(archive.prefix, archive.target);
    // Rune names the receipt after the bundle on macOS, and after the executable elsewhere.
    let (mut command, id) = if archive.is_apple() {
        run_tool(Command::new("ditto").args(["-x", "-k"]).arg(&path).arg(&work), "ditto")?;
        (Command::new(unpacked.join(app.executable())), app.bundle_id().to_owned())
    } else {
        unpack(&path, &work)?;
        let exe = unpacked.join(&executable);
        if archive.target.contains("linux") {
            // A display and a Vulkan without a GPU: neither is there on a CI runner.
            let mut xvfb = Command::new("xvfb-run");
            xvfb.arg("-a").arg(exe);
            if std::env::var_os("VK_ICD_FILENAMES").is_none_or(|v| v.is_empty()) {
                xvfb.env("VK_ICD_FILENAMES", lavapipe(Path::new("/usr/share/vulkan/icd.d"), archive.target)?);
            }
            (xvfb, executable)
        } else {
            (Command::new(exe), executable)
        }
    };
    // Not there yet: an archive can't bring a receipt of its own.
    std::fs::create_dir(&ready_dir).with_context(|| format!("create {}", ready_dir.display()))?;
    let log = work.join("app.log");
    let output = std::fs::File::create(&log).with_context(|| format!("create {}", log.display()))?;
    command.env("RUNE_READY_DIR", &ready_dir).stdin(std::process::Stdio::null());
    command.stdout(output.try_clone().context("the app's log")?).stderr(output);
    let direct = !archive.target.contains("linux");
    match wait_ready(command, &ready_dir, &id, direct, timeout) {
        Ok(ready) => {
            println!("smoke OK: {file} was ready after {} ms", ready.ready_ms);
            Ok(ExitCode::SUCCESS)
        }
        Err(why) => {
            eprintln!("{}", log_tail(&log).unwrap_or_else(|e| format!("can't read the app's output: {e:#}")));
            Err(why.context(file))
        }
    }
}

/// Launches the app and waits for its receipt, `<id>.<pid>` in `ready_dir`; the app is stopped however this ends.
/// `direct` when the process started is the app itself, whose PID the receipt must then name.
fn wait_ready(mut command: Command, ready_dir: &Path, id: &str, direct: bool, timeout: Duration) -> anyhow::Result<desktop::Ready> {
    // Its own process group isn't stopped by a Ctrl-C here, so notice one and stop it.
    let interrupted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, interrupted.clone())
        .and(signal_hook::flag::register(signal_hook::consts::SIGTERM, interrupted.clone()))
        .context("can't watch for an interrupt")?;
    // A closed terminal.
    #[cfg(unix)]
    signal_hook::flag::register(signal_hook::consts::SIGHUP, interrupted.clone()).context("can't watch for a hangup")?;
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let what = command.get_program().to_string_lossy().into_owned();
    let mut app = Launched(command.spawn().with_context(|| format!("start {what}"))?);
    let started = Instant::now();
    loop {
        // Asked before the receipt is looked for: a crashed app leaves its receipt behind, which doesn't count.
        if let Some(status) = app.0.try_wait().context("wait for the app")? {
            bail!("the app exited before it was seen ready and running, with {status}");
        }
        let mut others = Vec::new();
        for entry in std::fs::read_dir(ready_dir).with_context(|| format!("read {}", ready_dir.display()))? {
            let entry = entry.with_context(|| format!("read {}", ready_dir.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if desktop::is_receipt(&name, id, direct.then(|| app.0.id())) {
                let ready = desktop::ready(&name, id, &read(&entry.path())?)?;
                return stays(&mut app, &ready, &interrupted).map(|()| ready);
            }
            others.push(name);
        }
        ensure!(!interrupted.load(std::sync::atomic::Ordering::Relaxed), "interrupted");
        if started.elapsed() >= timeout {
            let others = if others.is_empty() { String::new() } else { format!("; there is {}", others.join(", ")) };
            bail!("no ready receipt for {id} within {} s{others}", timeout.as_secs());
        }
        poll();
    }
}

/// Fails unless the app still runs a second after its receipt: one that crashes on its first frame, or hands over to a
/// copy that already runs, writes a receipt too.
fn stays(app: &mut Launched, ready: &desktop::Ready, interrupted: &std::sync::atomic::AtomicBool) -> anyhow::Result<()> {
    let seen = Instant::now();
    while seen.elapsed() < Duration::from_secs(1) {
        poll();
        if let Some(status) = app.0.try_wait().context("wait for the app")? {
            bail!("the app exited right after it was ready, with {status}");
        }
        ensure!(!interrupted.load(std::sync::atomic::Ordering::Relaxed), "interrupted");
    }
    // `xvfb-run` can outlive the app it started, so ask about the process in the receipt too.
    #[cfg(unix)]
    ensure!(sends("0", &ready.pid.to_string()), "the app, process {}, exited right after it was ready", ready.pid);
    Ok(())
}

/// Sends `signal` to a process, or to a group when `to` starts with `-`; whether there was one to send it to. By the
/// shell's own `kill`: always there, and `--` before a group is understood by it on Linux and macOS.
#[cfg(unix)]
fn sends(signal: &str, to: &str) -> bool {
    let kill = ["-c", "kill -s \"$1\" -- \"$2\" 2>/dev/null", "sh", signal, to];
    Command::new("sh").args(kill).status().is_ok_and(|status| status.success())
}

/// Between two looks at what another process does.
#[expect(clippy::disallowed_methods, reason = "another process's file and exit: std has no event for them")]
fn poll() {
    std::thread::sleep(Duration::from_millis(50));
}

/// A process this command started, in a group of its own on Unix; it and its group are stopped when this goes.
struct Launched(std::process::Child);

impl Launched {
    /// Sends `signal` to the whole group, whose number no stranger gets while a process is in it. Once the last one is
    /// gone the number is free again, but this runs within moments of that, and numbers are given out in turn.
    #[cfg(unix)]
    fn signal(&mut self, signal: &str) -> bool {
        sends(signal, &format!("-{}", self.0.id()))
    }

    #[cfg(windows)]
    fn signal(&mut self, signal: &str) -> bool {
        // No groups there: the process and its children are stopped at once, and nobody is left to ask about.
        signal != "0" && Command::new("taskkill").args(["/T", "/F", "/PID", &self.0.id().to_string()]).output().is_ok()
    }

    /// Whether it exited within five seconds, and with `all` its whole group.
    fn exits(&mut self, all: bool) -> bool {
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_secs(5) {
            if matches!(self.0.try_wait(), Ok(Some(_))) && !(all && self.signal("0")) {
                return true;
            }
            poll();
        }
        false
    }
}

impl Drop for Launched {
    fn drop(&mut self) {
        self.signal("TERM");
        // `xvfb-run` ends at once, and the app may still be tidying up.
        self.exits(true);
        // Who is left didn't listen.
        self.signal("KILL");
        let _ = self.0.kill();
        if !self.exits(false) {
            eprintln!("warning: process {} didn't stop", self.0.id());
        }
    }
}

/// Mesa's Vulkan driver without a GPU, from the directory where drivers are listed.
fn lavapipe(dir: &Path, target: &str) -> anyhow::Result<PathBuf> {
    let missing = || format!("no lavapipe driver for {target} in {}: install mesa-vulkan-drivers, or set VK_ICD_FILENAMES", dir.display());
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(missing)? {
        names.push(entry.with_context(missing)?.file_name().to_string_lossy().into_owned());
    }
    desktop::lavapipe(&names, target).map(|name| dir.join(name)).with_context(missing)
}

/// The end of the app's output, for the log of a run that failed.
fn log_tail(path: &Path) -> anyhow::Result<String> {
    use std::io::Seek as _;
    let mut file = std::fs::File::open(path)?;
    let from = file.metadata()?.len().saturating_sub(8 * 1024);
    file.seek(std::io::SeekFrom::Start(from))?;
    let mut tail = Vec::new();
    file.take(8 * 1024).read_to_end(&mut tail)?;
    Ok(String::from_utf8_lossy(&tail).trim_end().to_owned())
}

/// A file's SHA-256, by `sha256sum` or macOS's `shasum -a 256`.
fn sha256_of(path: &Path) -> anyhow::Result<String> {
    let out = match Command::new("sha256sum").arg(path).output() {
        Ok(out) => out,
        Err(_) => Command::new("shasum").args(["-a", "256"]).arg(path).output().context("start shasum")?,
    };
    ensure!(out.status.success(), "hashing {} failed with {}", path.display(), out.status);
    Ok(String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap_or_default().to_owned())
}

/// `init environments` and `init first-publish`: the one-time release setup.
fn run_init(root: &Path, action: InitCmd) -> anyhow::Result<ExitCode> {
    match action {
        InitCmd::Environments { repo, tag_format } => {
            let slug = match repo.as_deref() {
                Some(repo) => gather::slug(repo).context("--repo")?,
                None => repo_slug(root)?,
            };
            for environment in ["release", "crates-io"] {
                let path = format!("repos/{slug}/environments/{environment}");
                let current = gh(root, &["api", &path]).ok();
                let body = init::environment_body(current.as_deref()).with_context(|| format!("read environment {environment}"))?;
                if let Some(body) = body {
                    gh_input(root, &["api", "--method", "PUT", &path, "--input", "-"], &body)
                        .with_context(|| format!("write environment {environment}"))?;
                }
                let listed = gh(root, &["api", &format!("{path}/deployment-branch-policies")])?;
                let listed: serde_json::Value = serde_json::from_str(&listed).context("read the branch policies")?;
                let mut have: Vec<String> =
                    listed.get("branch_policies").and_then(serde_json::Value::as_array).map_or_else(Vec::new, |list| {
                        list.iter()
                            .filter_map(|p| {
                                Some(format!(
                                    "{} {}",
                                    p.get("type").and_then(serde_json::Value::as_str).unwrap_or("branch"),
                                    p.get("name")?.as_str()?
                                ))
                            })
                            .collect()
                    });
                for want in init::missing_policies_with(&have, &tag_format.format) {
                    let (kind, name) = want.split_once(' ').unwrap_or((want.as_str(), ""));
                    gh(
                        root,
                        &[
                            "api",
                            "--method",
                            "POST",
                            &format!("{path}/deployment-branch-policies"),
                            "-f",
                            &format!("type={kind}"),
                            "-f",
                            &format!("name={name}"),
                        ],
                    )
                    .with_context(|| format!("add the `{want}` policy to {environment}"))?;
                    have.push(want);
                }
                println!("{environment}: {}", have.join(", "));
            }
            Ok(ExitCode::SUCCESS)
        }
        InitCmd::FirstPublish { index } => {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let crates = workspace_crates(root, &cargo)?;
            let pending = pending_crates(root, &crates, &index)?;
            let new = publish::unpublished(&pending);
            let slug = std::env::var("GITHUB_REPOSITORY")
                .ok()
                .filter(|slug| !slug.trim().is_empty())
                .map(|slug| gather::slug(&slug))
                .transpose()?
                .or_else(|| {
                    gh(root, &["repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"]).ok().map(|s| s.trim().to_owned())
                })
                .unwrap_or_else(|| "OWNER/REPO".to_owned());
            if new.is_empty() {
                println!("Every publishable crate is already on crates.io.");
            } else {
                println!("Never published ({}): {}", new.len(), new.join(" "));
                if new.len() > 5 {
                    println!("crates.io allows 5 new crates at once, then about 1 every 10 minutes. On a 429, wait");
                    println!("until the time it names and run this again: published crates are skipped.");
                }
                let mut args: Vec<String> = vec!["publish".into(), "--locked".into()];
                for name in &new {
                    args.extend(["-p".into(), (*name).to_owned()]);
                }
                let out = run_cargo(root, &cargo, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
                print!("{}", String::from_utf8_lossy(&out.stdout));
                eprint!("{}", String::from_utf8_lossy(&out.stderr));
                if !out.status.success() {
                    let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                    if let Some(when) = init::rate_limited(&log) {
                        eprintln!("\nRate limited: {when}. Run this again then.");
                    }
                    bail!("cargo publish failed with {}", out.status);
                }
            }
            let names: Vec<String> = crates.iter().map(|krate| krate.name.clone()).collect();
            println!();
            print!("{}", init::trusted_publishers(&slug, &names));
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// `release`: the release pull request, step by step, in the order the shell did it.
fn release_pr(
    root: &Path,
    version: &Version,
    date: Option<&str>,
    base: &str,
    package_manifests: &[PathBuf],
    format: &TagFormat,
) -> anyhow::Result<ExitCode> {
    ensure!(release::clean(&git(root, &["status", "--porcelain"])?), "working tree is not clean");
    git(root, &["fetch", "--quiet", "origin", base, "--tags"])?;
    let tag = format.name(version);
    let tag_ref = format!("refs/tags/{tag}");
    let branch = format!("release/{tag}");
    let tag_exists = tag_exists(root, version, format)? || !git(root, &["ls-remote", "--tags", "origin", &tag_ref])?.trim().is_empty();
    let branch_exists = !git(root, &["ls-remote", "--heads", "origin", &format!("refs/heads/{branch}")])?.trim().is_empty();
    let plan = release::plan_with(version, format, tag_exists, branch_exists)?;
    git(root, &["switch", "--quiet", "-c", &plan.branch, &format!("origin/{base}")])?;
    write_versions(root, version, package_manifests)?;
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // Refresh the lockfiles (workspace and path-crate versions) without upgrading anything.
    cargo_run(root, &cargo, &["update".into(), "--workspace".into(), "--offline".into()], "cargo update")?;
    for manifest in package_manifests {
        let dir = manifest.parent().unwrap_or(Path::new("."));
        cargo_run(
            root,
            &cargo,
            &["metadata".into(), "--format-version".into(), "1".into(), "--manifest-path".into(), manifest.to_string_lossy().into_owned()],
            &format!("cargo metadata for {}", dir.display()),
        )?;
    }
    let date = date.map_or_else(today_utc, str::to_owned);
    cut_changelog(root, version, &date)?;
    let section = fragments::section(&read(&root.join("CHANGELOG.md"))?, &version.to_string());
    let body = release::body(&section, &plan.tag);
    git(root, &["commit", "-qam", &format!("Release {}", plan.tag)])?;
    git(root, &["push", "-q", "-u", "origin", &plan.branch])?;
    let pr =
        gh(root, &["pr", "create", "--base", base, "--head", &plan.branch, "--title", &format!("Release {}", plan.tag), "--body", &body])?;
    println!("pr={}", pr.trim());
    Ok(ExitCode::SUCCESS)
}

/// Today, UTC, as `YYYY-MM-DD`: the changelog section's date when none is given.
fn today_utc() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", if m <= 2 { y + 1 } else { y })
}

/// Folds `changelog.d/` and Unreleased into a new `## [<version>] - <date>` section, writes it, and deletes the
/// fragments: what `changelog cut` does, shared with `release`.
fn cut_changelog(root: &Path, version: &Version, date: &str) -> anyhow::Result<()> {
    let path = root.join("CHANGELOG.md");
    let text = read(&path)?;
    let dir = fragment_dir(root)?.unwrap_or_default();
    let new = fragments::cut(&text, &dir.fragments(), &dir.others(), version, date)?;
    std::fs::write(&path, new).with_context(|| format!("write {}", path.display()))?;
    for (name, _) in &dir.files {
        let file = root.join("changelog.d").join(name);
        std::fs::remove_file(&file).with_context(|| format!("delete {}", file.display()))?;
    }
    Ok(())
}

/// `brew`: render the formula from a release's checksums, and the manifest's license.
fn render_brew(root: &Path, args: &BrewArgs) -> anyhow::Result<ExitCode> {
    let format = &args.tag_format.format;
    let version = format.version(&args.tag).with_context(|| format!("--tag `{}` isn't {}", args.tag, format.shape()))?.to_string();
    let version = version.as_str();
    let spdx = license::spdx(&read(&root.join("Cargo.toml"))?).context("Cargo.toml")?;
    let license_line = license::brew_line(&spdx);
    let class = args.class.clone().unwrap_or_else(|| brew::class_name(&args.repo));
    let homepage = args.homepage.clone().unwrap_or_else(|| format!("https://github.com/{}", args.repo));
    let formula = brew::Formula {
        version,
        label: args.label.as_deref(),
        repo: &args.repo,
        desc: &args.desc,
        homepage: &homepage,
        class: &class,
        binary: &args.binary,
        license: &license_line,
    };
    let mut sums = brew::Sums::default();
    let mut dirs = Vec::new();
    for path in args.sums.iter().map(|path| root.join(path)) {
        if path.is_dir() {
            let files = add_sums_in(&path, &mut sums)?;
            dirs.push((path, files));
        } else {
            sums.add(&path.display().to_string(), &read(&path)?)?;
        }
    }
    let archives = brew::Archives::find(&formula, &sums, !args.no_intel_mac)?;
    for (dir, files) in &dirs {
        if let Some(file) = files.iter().find(|file| brew::Archives::is_candidate(&formula, file) && sums.get(file).is_none()) {
            bail!("{} has {file}, but no checksum for it", dir.display());
        }
        for (file, want) in archives.files().filter(|(file, _)| files.iter().any(|f| f == file)) {
            let got = sha256_of(&dir.join(file))?;
            ensure!(got == want, "{file}: SHA-256 {got}, its checksum says {want}");
            let entries = archive_entries(&dir.join(file))?;
            ensure!(brew::holds(&entries, &args.binary), "{file} doesn't hold {}", args.binary);
            ensure!(args.no_readme || brew::holds(&entries, "README.md"), "{file} doesn't hold README.md: pass --no-readme if none does");
        }
    }
    let text = brew::render_with(&formula, &archives, !args.no_readme, format)?;
    match &args.out {
        Some(path) => std::fs::write(root.join(path), text).with_context(|| format!("write {}", path.display()))?,
        None => print!("{text}"),
    }
    Ok(ExitCode::SUCCESS)
}

/// Adds `dir`'s SHA256SUMS and every `<file>.sha256`, which may name only that file, and gives the names of all its files.
fn add_sums_in(dir: &Path, sums: &mut brew::Sums) -> anyhow::Result<Vec<String>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        files.push(entry.with_context(|| format!("read {}", dir.display()))?.file_name().to_string_lossy().into_owned());
    }
    files.sort();
    let mut found = false;
    for file in &files {
        let path = dir.join(file);
        let source = path.display().to_string();
        if let Some(archive) = file.strip_suffix(".sha256") {
            sums.add_one(&source, archive, &read(&path)?)?;
        } else if file == "SHA256SUMS" {
            sums.add(&source, &read(&path)?)?;
        } else {
            continue;
        }
        found = true;
    }
    ensure!(found, "{} has no SHA256SUMS and no *.sha256", dir.display());
    Ok(files)
}

/// `preflight`: the setup a release needs, from crates.io and GitHub.
fn run_preflight(root: &Path, level: &str, index: &str) -> anyhow::Result<ExitCode> {
    let level = match level {
        "error" => preflight::Level::Error,
        "warning" => preflight::Level::Warning,
        other => bail!("`{other}` isn't error or warning: usage: preflight error|warning"),
    };
    let slug = repo_slug(root)?;
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let crates = workspace_crates(root, &cargo)?;
    let publishable: Vec<String> = crates.iter().map(|krate| krate.name.clone()).collect();
    let pending = pending_crates(root, &crates, index)?;
    let unpublished: Vec<String> = publish::unpublished(&pending).iter().map(|n| (*n).to_owned()).collect();
    let mut environments = vec![("release".to_owned(), environment(root, &slug, "release"))];
    if !crates.is_empty() {
        environments.push(("crates-io".to_owned(), environment(root, &slug, "crates-io")));
    }
    let answer =
        preflight::decide(level, &preflight::Facts { publishable: &publishable, unpublished: &unpublished, environments: &environments });
    for line in &answer.lines {
        println!("{line}");
    }
    if let Some(ok) = &answer.ok {
        println!("{ok}");
    }
    Ok(if answer.failed { ExitCode::from(1) } else { ExitCode::SUCCESS })
}

/// One environment, as GitHub answers for it: present, missing (a 404), or unreadable for another reason.
fn environment(root: &Path, slug: &str, name: &str) -> preflight::Environment {
    match gh(root, &["api", &format!("repos/{slug}/environments/{name}")]) {
        Ok(_) => preflight::Environment::Present,
        Err(e) => {
            let why = format!("{e:#}");
            if why.contains("HTTP 404") { preflight::Environment::Missing } else { preflight::Environment::Unreadable(why) }
        }
    }
}

/// `binstall`: the metadata against the archives in `dist`.
fn check_binstall(
    root: &Path,
    manifest_path: &Path,
    dist: &Path,
    label: &str,
    bin: Option<&str>,
    targets: &[String],
) -> anyhow::Result<ExitCode> {
    let text = read(&root.join(manifest_path))?;
    let bin = match bin {
        Some(bin) => bin.to_owned(),
        None => manifest::name(&text)?.context("the manifest has no [package] name: pass --bin")?,
    };
    let default = [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "x86_64-pc-windows-msvc",
    ];
    let targets: Vec<&str> = if targets.is_empty() { default.to_vec() } else { targets.iter().map(String::as_str).collect() };
    let plan = binstall::plan(&text, label, &targets, &bin).with_context(|| format!("{}", manifest_path.display()))?;
    let dir = root.join(dist);
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry.with_context(|| format!("read {}", dir.display()))?;
        if entry.file_type().with_context(|| format!("read {}", entry.path().display()))?.is_file() {
            files.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    let checked = binstall::check(&plan, &files, |file| archive_entries(&dir.join(file)).map_err(|e| format!("{e:#}")));
    for line in &checked.lines {
        println!("{line}");
    }
    for problem in &checked.problems {
        eprintln!("{problem}");
    }
    Ok(if checked.problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

/// The entries of a `.tar.gz` (`tar -tzf`) or `.zip` (`unzip -Z1`), as the shell listed them.
fn archive_entries(path: &Path) -> anyhow::Result<Vec<String>> {
    let out = if path.extension().is_some_and(|e| e == "zip") {
        Command::new("unzip").arg("-Z1").arg(path).output()
    } else {
        Command::new("tar").arg("-tzf").arg(path).output()
    }
    .with_context(|| format!("can't list {}", path.display()))?;
    if !out.status.success() {
        bail!("can't list {}: {}", path.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect())
}

/// `notes`: the changelog section, the commits since the previous tag, and the install text given.
fn render_notes(
    root: &Path,
    tag: &str,
    rev: Option<&str>,
    install: Option<&Path>,
    changelog: Option<&Path>,
    format: &TagFormat,
) -> anyhow::Result<ExitCode> {
    let version = format.version(tag).with_context(|| format!("--tag `{tag}` isn't {}", format.shape()))?.to_string();
    let version = version.as_str();
    // Tags in another format would leave the notes without the previous release: refused, not guessed.
    let tags = local_tags(root)?;
    format.newest(tags.iter().map(String::as_str)).with_context(|| tag_format_hint(format))?;
    let rev = rev.unwrap_or(tag);
    let prev = previous_tag(root, &format!("{rev}^"), &tags, format);
    let range = prev.as_ref().map_or_else(|| rev.to_owned(), |prev| format!("{prev}..{rev}"));
    let log = git(root, &["log", "--no-merges", "--format=%h%x09%s", &range])?;
    let commits: Vec<(String, String)> =
        log.lines().filter_map(|line| line.split_once('\t')).map(|(short, subject)| (short.to_owned(), subject.to_owned())).collect();
    let changelog = changelog.map_or_else(|| PathBuf::from("CHANGELOG.md"), Path::to_path_buf);
    let package = package_name(root)?;
    let section = read_if_there(&root.join(&changelog))?
        .map_or_else(String::new, |text| fragments::package_section(&text, version, package.as_deref()));
    let install = install
        .map(|path| notes::fill(&read(&root.join(path))?, package.as_deref(), version, tag).with_context(|| path.display().to_string()))
        .transpose()?;
    print!("{}", notes::render(&notes::Notes { section: &section, prev: prev.as_deref(), commits: &commits, install: install.as_deref() }));
    Ok(ExitCode::SUCCESS)
}

/// The nearest of `tags` in `format` that `rev` contains, as `git describe` finds it; `None` when there is none. It is given
/// each version's tag by name, not the format's glob, so a tag that names no version (`vnext` for `v*`) isn't found.
fn previous_tag(root: &Path, rev: &str, tags: &[String], format: &TagFormat) -> Option<String> {
    let mut args = vec!["describe", "--tags", "--abbrev=0"];
    for tag in tags.iter().filter(|tag| format.version(tag).is_some()) {
        args.extend(["--match", tag.as_str()]);
    }
    // Without `--match`, git would take any tag.
    if args.len() == 3 {
        return None;
    }
    args.push(rev);
    Some(git(root, &args).ok()?.trim().to_owned())
}

fn stdin_text() -> anyhow::Result<String> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).context("read stdin")?;
    Ok(text)
}

/// The package's name in `Cargo.toml`, which a changelog heading may put before the version, as `--changelog` reads it:
/// `None` without a manifest or a `[package]` name.
fn package_name(root: &Path) -> anyhow::Result<Option<String>> {
    let Some(text) = read_if_there(&root.join("Cargo.toml"))? else { return Ok(None) };
    manifest::name(&text).context("Cargo.toml")
}

fn read_if_there(path: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Prints whether the diff from `base` to `head` only moves versions, `binary.json` changing only to the copy at
/// `binary_json`, a `<rev>:<path>`.
fn only_versions(root: &Path, base: &str, head: &str, binary_json: Option<&str>) -> anyhow::Result<ExitCode> {
    // The paths it judges are the top's: below it, the answer would be about another package.
    let below = git(root, &["rev-parse", "--show-prefix"])?;
    let below = below.trim_end_matches('\n');
    ensure!(
        below.is_empty(),
        "`scope` judges only the package at the top of the repository, and --root is below it, in {}",
        below.escape_debug()
    );
    // Read whether or not the diff needs it, so a copy that isn't there is never hidden.
    let binary_json = match binary_json {
        Some(spec) => {
            ensure!(spec.contains(':') && !spec.starts_with('-'), "--binary-json `{spec}` isn't `<rev>:<path>`");
            let text = blob_text(root, spec).with_context(|| format!("--binary-json `{spec}`"))?;
            Some(text.with_context(|| format!("--binary-json `{spec}` isn't UTF-8"))?)
        }
        None => None,
    };
    let raw = git(root, &["diff", SUBMODULES, "--raw", "--no-renames", "--no-abbrev", "-z", "--end-of-options", base, head, "--"])?;
    let fields: Vec<&str> = raw.split_terminator('\0').collect();
    let mut changes = Vec::new();
    // A file read that isn't UTF-8 is never only a version: compared as text, it would be compared lossily.
    let mut not_text = None;
    for pair in fields.chunks(2) {
        let [meta, path] = pair else { bail!("git diff --raw: an entry without a path") };
        let meta: Vec<&str> = meta.trim_start_matches(':').split_whitespace().collect();
        let [old_mode, new_mode, old_blob, new_blob, status] = meta[..] else { bail!("git diff --raw: `{}`", meta.join(" ")) };
        let status = status.chars().next().context("git diff --raw: no status")?;
        let mut change =
            scope::Change { status, path: (*path).to_owned(), old_mode: old_mode.into(), new_mode: new_mode.into(), ..Default::default() };
        // Only these are read, and only when they change in place; binary.json also when it is added.
        let mut text = |blob: &str| -> anyhow::Result<String> {
            let read = blob_text(root, blob)?;
            if read.is_none() && not_text.is_none() {
                not_text = Some(format!("{path}: not UTF-8"));
            }
            Ok(read.unwrap_or_default())
        };
        if status == 'M' && ["Cargo.toml", "Cargo.lock", "README.md"].contains(path) {
            change.old = text(old_blob)?;
            change.new = text(new_blob)?;
        }
        if matches!(status, 'A' | 'M') && *path == "binary.json" && binary_json.is_some() {
            change.new = text(new_blob)?;
        }
        changes.push(change);
    }
    let manifest = git(root, &["show", "--end-of-options", &format!("{head}:Cargo.toml")]).unwrap_or_default();
    let name = manifest::name(&manifest).ok().flatten();
    let binary_json = binary_json.as_deref();
    let why = not_text.or_else(|| {
        why_not_bump(root, head, &manifest, name.as_deref(), &mut changes, binary_json)
            .unwrap_or_else(|e| Some(format!("can't tell which crates share the version: {e:#}")))
    });
    println!("only={}", why.is_none());
    println!("why={}", why.as_deref().unwrap_or("only versions move").replace(['\r', '\n'], " "));
    Ok(ExitCode::SUCCESS)
}

/// Why `changes` aren't only a bump of the root package `name`, or without one of the virtual workspace, whose manifest at
/// `head` is `manifest`, with the workspace's crates that share its version.
fn why_not_bump(
    root: &Path,
    head: &str,
    manifest: &str,
    name: Option<&str>,
    changes: &mut Vec<scope::Change>,
    binary_json: Option<&str>,
) -> anyhow::Result<Option<String>> {
    let has = |path: &str| changes.iter().any(|c| c.path == path);
    let (moves, mut locked) = (has("Cargo.toml"), has("Cargo.lock"));
    // A new version belongs in Cargo.lock too: one that the diff leaves as it is has to have it already.
    if moves
        && !locked
        && let Some(lock) = text_at(root, head, "Cargo.lock")?
    {
        let mode = || "100644".to_owned();
        changes.push(scope::Change {
            status: 'M',
            path: "Cargo.lock".into(),
            old_mode: mode(),
            new_mode: mode(),
            old: lock.clone(),
            new: lock,
        });
        locked = true;
    }
    // A bump changes no member's manifest, so those at `head` say what they said before it.
    let read = |path: &str| text_at(root, head, path);
    let dirs = |dir: &str| -> anyhow::Result<Vec<String>> {
        let tree = format!("{head}:{}", if dir == "." { "" } else { dir });
        let names = git(root, &["ls-tree", "-d", "-z", "--name-only", "--full-tree", "--end-of-options", &tree])?;
        Ok(names.split_terminator('\0').map(str::to_owned).collect())
    };
    let why = if locked {
        let shared = members::sharing(manifest, read, dirs)?;
        let version = manifest::version(manifest)?;
        let shared = scope::Shared { names: &shared, version: &version };
        match name {
            Some(name) => scope::why_not_shared(changes, name, shared, binary_json),
            None => scope::why_not_virtual(changes, shared, binary_json),
        }
    } else {
        scope::why_not(changes, name, binary_json)
    };
    if why.is_some() || !moves {
        return Ok(why);
    }
    // Only versions move, but Cargo has to take the result.
    Ok(members::unmet_pins(manifest, read, dirs)?.into_iter().next())
}

/// The text of the file at `path`, from the top of the repository, in the commit `rev`; `None` when it isn't there.
fn text_at(root: &Path, rev: &str, path: &str) -> anyhow::Result<Option<String>> {
    match blob_text(root, &format!("{rev}:{path}")) {
        Ok(text) => Ok(Some(text.with_context(|| format!("{path} isn't UTF-8"))?)),
        Err(_) if git(root, &["ls-tree", "--name-only", "--full-tree", "--end-of-options", rev, path])?.is_empty() => Ok(None),
        Err(e) => Err(e).with_context(|| path.to_owned()),
    }
}

/// Whether a `--build-path` covers this file: a whole path, or a directory ending in `/`.
fn covers(build_path: &str, file: &str) -> bool {
    if build_path.ends_with('/') { file.starts_with(build_path) } else { file == build_path }
}

/// Drops the build paths that cover something at `rev`.
fn drop_existing(root: &Path, rev: &str, build_paths: &mut Vec<&str>) -> anyhow::Result<()> {
    if build_paths.is_empty() {
        return Ok(());
    }
    let args = [&["ls-tree", "-z", "--full-tree", "--end-of-options", rev, "--"], build_paths.as_slice()].concat();
    let listed = git(root, &args)?;
    // `<mode> <type> <object>\t<path>`. A directory named without its `/` is listed, and never matches a change.
    let there: Vec<(&str, &str)> = listed.split_terminator('\0').filter_map(|l| l.split_once('\t')).collect();
    build_paths.retain(|b| !there.iter().any(|(kind, path)| covers(b, path) && (b.ends_with('/') || !kind.contains(" tree "))));
    Ok(())
}

fn check(root: &Path, version: &Version, text: &str, manifests: &[PathBuf]) -> anyhow::Result<ExitCode> {
    let pins = manifest::pins(text)?;
    ensure!(
        !pins.is_empty() || !manifests.is_empty(),
        "nothing to check: the workspace pins none of its own crates, and no manifest was named"
    );
    let want = [version.to_string(), format!("={version}")];
    let stale = pins.iter().filter(|(_, pin)| !want.contains(pin));
    let mut problems: Vec<String> = stale.map(|(name, pin)| format!("Cargo.toml pins {name} to {pin}, not {version}")).collect();
    for path in manifests {
        let other = manifest::version(&read(&root.join(path))?).with_context(|| format!("{}", path.display()))?;
        if other != *version {
            problems.push(format!("{} has version {other}, not {version}", path.display()));
        }
    }
    for p in &problems {
        println!("{p}");
    }
    Ok(if problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

fn policy(root: &Path, untagged: &UntaggedArg, format: &TagFormat) -> anyhow::Result<Policy> {
    if !untagged.on {
        return Ok(Policy::Raised);
    }
    // Here the tag decides even while the version stays the same.
    ensure_all_tags(root)?;
    let tags = local_tags(root)?;
    Ok(Policy::Untagged { newest: format.newest(tags.iter().map(String::as_str)).with_context(|| tag_format_hint(format))? })
}

/// The version at `before`, and whether the current one has its tag. Without `--untagged`, which makes sure of the tags
/// itself, they matter only to a version that changed, so one that didn't may have them unknown.
fn compare_with(
    root: &Path,
    before: &str,
    version: &Version,
    policy: &Policy,
    format: &TagFormat,
) -> anyhow::Result<(Option<Version>, Option<bool>)> {
    let found = version_at(root, before)?;
    if let Ok(Some(same)) = &found
        && same == version
    {
        // Without `--untagged`, only the reason mentions the tag here: nothing is released, so tags in another format are no
        // error. A shallow clone may lack the tag, so don't call it missing there.
        let tagged = match policy {
            _ if ensure_all_tags(root).is_err() => None,
            Policy::Raised => Some(local_tags(root)?.contains(&format.name(version))),
            Policy::Untagged { .. } => Some(tag_exists(root, version, format)?),
        };
        return Ok((found?, tagged));
    }
    ensure_all_tags(root)?;
    let tagged = tag_exists(root, version, format)?;
    // A version that is out is never released again, so what came before it doesn't matter.
    Ok((if tagged { found.unwrap_or(None) } else { found? }, Some(tagged)))
}

/// The version at `before`; `None` when there is nothing to compare with: the branch's first push
/// (GitHub sends zeros), or a commit from before the manifest had a version. The outer error is a
/// commit that isn't here, the inner one a manifest that is there but can't be read.
fn version_at(root: &Path, before: &str) -> anyhow::Result<anyhow::Result<Option<Version>>> {
    if is_no_commit(before) {
        return Ok(Ok(None));
    }
    ensure_commit(root, before)?;
    if git(root, &["ls-tree", "--name-only", "--end-of-options", before, "./Cargo.toml"])?.is_empty() {
        return Ok(Ok(None));
    }
    let path = format!("{before}:./Cargo.toml");
    Ok(git(root, &["show", "--end-of-options", &path]).and_then(|text| Ok(manifest::find_version(&text)?)).context(path))
}

/// Whether `before` is GitHub's zeros, for a branch's first push.
fn is_no_commit(before: &str) -> bool {
    !before.is_empty() && before.bytes().all(|b| b == b'0')
}

fn ensure_commit(root: &Path, before: &str) -> anyhow::Result<()> {
    // Git says nothing more with --quiet, so neither does the error.
    git(root, &["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{before}^{{commit}}")])
        .ok()
        .with_context(|| format!("no commit `{before}` here"))?;
    Ok(())
}

/// Without every tag, a version that is already out would look new and be released twice.
fn ensure_all_tags(root: &Path) -> anyhow::Result<()> {
    ensure!(
        git(root, &["rev-parse", "--is-shallow-repository"])?.trim() == "false",
        "a shallow clone may lack tags: fetch everything first"
    );
    Ok(())
}

/// Whether `version` has its tag here, refused when there are tags and none is in `format`, or when another format's
/// tag names the version ([`TagFormat::tagged`]).
fn tag_exists(root: &Path, version: &Version, format: &TagFormat) -> anyhow::Result<bool> {
    let tags = local_tags(root)?;
    format.tagged(version, tags.iter().map(String::as_str)).with_context(|| tag_format_hint(format))
}

/// Every tag's name here. `for-each-ref`, not `tag --list`, which `column.ui` may print several to a line.
fn local_tags(root: &Path) -> anyhow::Result<Vec<String>> {
    Ok(git(root, &["for-each-ref", "--format=%(refname:lstrip=2)", "refs/tags/"])?.lines().map(str::to_owned).collect())
}

/// The context of an error about the tags: the format they were read in.
fn tag_format_hint(format: &TagFormat) -> String {
    format!("--tag-format `{format}`")
}

fn read(path: &Path) -> anyhow::Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))
}

fn git(root: &Path, args: &[&str]) -> anyhow::Result<String> {
    Ok(String::from_utf8_lossy(&git_bytes(root, args)?).into_owned())
}

/// What git prints, byte for byte.
fn git_bytes(root: &Path, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().context("start git")?;
    if !out.status.success() {
        bail!("git {}: {}", args[0], String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// A blob's text, exactly: `None` if it isn't UTF-8, never a lossy copy in which two different files could look equal.
fn blob_text(root: &Path, blob: &str) -> anyhow::Result<Option<String>> {
    Ok(String::from_utf8(git_bytes(root, &["cat-file", "blob", blob])?).ok())
}
