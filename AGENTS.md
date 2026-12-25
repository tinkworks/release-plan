# release-plan

Decides what a push, tag or pull request would release, before anything builds.

## Map

- `src/lib.rs`: the public API, for tools that call this crate. Facts and text in, answer out: no git, files or printing.
- `src/decide.rs`: the decision, from an event to `release`, `dry-run` or `skip`. No git, files or clock.
- `src/changelog.rs`: whether a changelog has an entry for a version. No files.
- `src/fragments.rs`: `changelog.d/` fragments, checked and cut into `CHANGELOG.md`, a version's section, and whether
  a change to shipped code needs a fragment. No files.
- `src/manifest.rs`: versions in `Cargo.toml`.
- `src/crates.rs`: the decision for every crate (`--per-crate`): each one's version before, from the manifests the
  change touched, its own tags, and the output. The rules are `decide_crate` in `decide.rs`. No git or files.
- `src/members.rs`: the workspace members, found as Cargo finds them: those with versions of their own, to name them
  when only the root's version is judged, and all of them for `crates.rs`. No files; `main.rs` reads them. One of two exceptions to "work grows with the change"
  below: it reads every member's manifest, up to the limits at its top.
- `src/advance.rs`: the branch kept at the newest green commit, fast-forward only (never backwards, never
  rewriting). No git.
- `src/license.rs`: the SPDX license from the manifest, and its Homebrew line. No files.
- `src/tag.rs`: how release tags are named (`--tag-format`, `v{version}` by default): a version's tag, a tag's
  version, a crate's (`--crate-tag-format`), and the refusal when there are tags and none is in the format. No git.
- `src/package.rs` (only with `cli`): the release archives' names and contents. No files.
- `src/desktop.rs` (only with `cli`): a Rune desktop app's macOS bundle, and the receipt that says it is ready. No files.
- `src/attest.rs` (only with `cli`): pre-push attestations, signed and verified, and which changes can't use one. No
  files or git; `main.rs` lists the trees, runs the gate's `--plan` and reads `refs/attest/<commit>`. The other
  exception to "work grows with the change": what is signed is the whole tree, so `main.rs` lists all of the commit's.
- `src/brew.rs`, `src/binstall.rs`, `src/preflight.rs`, `src/notes.rs`, `src/init.rs`, `src/release.rs` (only with
  `cli`): the Homebrew formula, the binstall metadata check, the release setup check, the release notes text, the
  one-time setup, the release pull request's guard and body, and the release archives' names. No I/O;
  `main.rs` runs the tools and reads the files.
- `src/lock.rs`, `src/pick.rs`, `src/bump.rs`, `src/scope.rs`: the release from green, each a decision from facts and
  text. `bump` and `scope` also read every member's manifest, for `members::sharing`.
  `src/model.rs` drives `lock` and `pick` through random sequences against the invariants (tests only).
- `src/gather.rs` (only with the `cli` feature): the GitHub API's answers `gather` reads, as the facts `lock` and
  `pick` take. No I/O; `main.rs` runs `gh` and `git` and hands the text over.
- `src/apicommit.rs` (only with the `cli` feature): the git-data-API tree, commit and ref bodies and the bump pull
  request's words that `bump --open-pr` sends. No I/O, as `gather`.
- `src/publish.rs` (only with the `cli` feature): which workspace crates are publishable and pending on crates.io,
  from `cargo metadata` and sparse-index text, and the trusted-publishing token answers. No I/O; `main.rs` runs
  cargo and reads the index.
- `src/main.rs`: the commands, a user of the library, and all that clap and anyhow are for. Gathers the facts from git.
- `docs/trial.md`: its answers for the releases of five public repositories; `scripts/replay.sh` prints them again.

A wrong release can't be fixed forward. If a fact is missing, exit 2 and say which; never guess. Every rule in
`decide` has a test for the case on each side of it.

## Rules

- Work on a branch and open a pull request. Never push to `main`.
- A check answers in under a second. Work grows with the change or the named target, never with the
  size of the repository.
- Never report success for work that didn't happen: no match, no input or an unreadable file is an
  error with its own exit code.
- A new dependency needs a reason: `default-features = false`, only the features used, one version
  of every crate (`deny.toml`).
- No `unsafe`.
- What is `pub` in the library is a promise. Breaking it needs the middle version number raised. CI compares a new
  version with the last release, but doesn't notice a changed type: look for that yourself.
- Unit tests live in the module. `tests/cli.rs` runs the built binary, `tests/library.rs` uses only the public API.
  Tests write only under `CARGO_TARGET_TMPDIR`.
- A number in the README names the machine, the date and the command that reproduces it.

## Validate

```bash
cargo fmt --check && cargo lint && cargo t
```

CI also runs the example in the library's docs (`cargo test --doc`), `cargo doc` with warnings denied, `cargo
semver-checks` on a version that isn't released yet, `cargo deny`, `lock-rules`, `repo-rules` (its rules are in
`repo-rules.toml`), `cargo shear`, actionlint, zizmor, shellcheck and typos. `ci` is the one check to require.

## Releasing

Dispatching the Release workflow publishes main's newest green commit, and its bump pull request moves main to the
next version. Do it without asking once the version is ready and has proven its value:
[RELEASING.md](RELEASING.md), which is the same in every tool, says what that takes. The workflow runs the released
release-plan that `ci/tools.txt` pins (`scripts/pinned-binary.sh`), never the one in the tree.

## Main is red

The run summary lists the merges it covers, and the `ci` job's last step (ci-verdict's `red-main`) adds the commands
that find the one to blame. Run the failed test alone at a commit in that range
until you find the one that broke it, then fix forward:

```bash
gh workflow run ci.yml -f job=rust -f ref=<full sha> -f test='test(=name)'
```

With [one-unit](https://github.com/tinkworks/one-unit) installed, one local command finds it, about 3 s a commit:

```bash
one-unit test release-plan::cli <name> --range <last green sha>..origin/main
```

## Next

rust-build's Release workflow runs the pinned release (its `scripts/release/plan.sh`). Left:

1. Take over the `plan` step of the release workflow every tool shares. That step releases any version without a tag,
   while `push` skips a version that the push didn't raise. The owner settles which is right first.
