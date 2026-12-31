# release-plan

Decides what a push, tag or pull request would release, before anything builds.

```console
$ release-plan push --before HEAD^
mode=release
why=the version went from 1.0.0 to 1.1.0
version=1.1.0
tag=v1.1.0
prerelease=false
```

## Install

```bash
cargo binstall release-plan            # a prebuilt binary
cargo install --locked release-plan    # from source
```

Or unpack `release-plan-<target>-v<version>.tar.gz` from the [releases](https://github.com/tinkworks/release-plan/releases):
Linux (x86-64 and ARM, static) and macOS (Apple silicon), each with a `.sha256`.

## Use

```bash
release-plan push --before "$BEFORE" >> "$GITHUB_OUTPUT"    # a push to main
release-plan tag "$TAG" >> "$GITHUB_OUTPUT"                 # a pushed tag
release-plan pr --branch "$HEAD_REF" --base HEAD^1 --build-path ci/Dockerfile --build-path scripts/release/
release-plan manual >> "$GITHUB_OUTPUT"                     # a workflow_dispatch run
release-plan push --before "$BEFORE" --changelog CHANGELOG.md   # refuse a release the changelog doesn't cover
release-plan check desktop/Cargo.toml                       # do all the versions agree?
```

The version is `workspace.package.version` in the root `Cargo.toml`, or `package.version`.

Only that version is judged. In a workspace whose members have versions of their own (`version = "0.91.0"`, not
`version.workspace = true`), `tag`, `push`, `pr` and `manual` name those that differ from it in a note on stderr, after
a decision. The output, the decision and the exit code stay the same:

```console
note: only the root's version, 0.62.0, was judged; 2 workspace members have versions of their own: gix 0.91.0, internal-tools 0.0.0 (publish = false)
```

The members are found as Cargo finds them: the root package, `[workspace] members` and its globs (`*`, `?`, `[a-z]`,
`[!a]` in one part of a path), and the path dependencies inside the workspace, less what an `exclude` path covers and
no `members` entry names outright. A member without a version can't be published and isn't named. When the members
can't be read (a manifest that can't be parsed, a named member without one, a `**` glob, more than 10,000 members), the
note says so instead, and the decision still stands.

To judge the members too, pass `--per-crate` ([below](#a-decision-for-every-crate)).

| Event | `release` | `dry-run` | `skip` |
| --- | --- | --- | --- |
| Push | The version went up, or with `--untagged` stayed the same, and has no tag | | Its tag exists, or without `--untagged` it didn't change |
| Tag | The tag is the version | | |
| Pull request | | Merging it would release, its branch starts with `release/`, or it changes a `--build-path` | Anything else |
| Manual run | | Always | |

A push releases a version only when it raised it. If that release failed, rerun the failed run: the next push skips the
version, and its `why` says that this clone has no tag for it. So does a pull request's that keeps that version, unless
the clone is shallow.

If your workflow releases any version that has no tag, whichever push raised it, pass `--untagged` to both `push` and
`pr`. Then a release that failed goes out with the next push, and a version that was there before the workflow with the
first one. A version without a tag below the highest one that has one is an error, so this isn't for a branch that
maintains an old version. Pass it only where:

- a version can safely be published again: one whose release failed after some of its crates went out has no tag either.
- every tag is there, not only every commit. A clone made without tags would release the same version on every push.
- `pr` runs on the merge commit, with `--base HEAD^1`. On the branch itself, one that fell behind has a version that main
  has left.

If your repository raises its version right after a release, to open the next one's development, pass `--raised-ahead` to
both `push` and `pr`. Then a raise from a version that has its tag to exactly its next patch (0.1.0 to 0.1.1) is a `skip`:
`0.1.1 opens the next version: v0.1.0 is out`. Every other raise still releases, such as 0.1.1 to 0.2.0. A patch release
made by such a raise looks the same, so push a tag for it. When main always carries the next version and no raise means a
release, use [`pick`](#pick) instead.

### A decision for every crate

`tag`, `push`, `pr` and `manual` take `--per-crate`, for a workspace whose crates are released each at a version of its
own. It judges every crate by its own version and tags, and prints four lines instead of the five about the root's
version:

```console
$ release-plan push --before "$BEFORE" --per-crate
mode=release
why=release 1 of 2 crates: core 1.1.0
crates=[{"before":"1.0.0","mode":"release","name":"core","own_version":true,"path":"crates/core","prerelease":false,"tag":"core-v1.1.0","version":"1.1.0","why":"the version went from 1.0.0 to 1.1.0"},{"before":null,"mode":"skip",…}]
matrix={"include":[{"before":"1.0.0","mode":"release","name":"core",…}]}
```

- `mode` is `release` when any crate is, else `dry-run` when any is, else `skip`. `why` counts and names them.
- `crates` is a JSON list with every crate, in the order of their paths. `before` is `null` for a crate that had no
  version or can't be published, and for all of them with `tag` and `manual`, which compare nothing.
- `matrix` has the same entries for the crates that aren't skipped. GitHub refuses an empty matrix, so ask for `mode`.
  It also refuses one with more than 256 jobs, which a changed `--build-path` or `manual` reaches in a workspace with
  more crates.

Crates that follow the root (below) share one tag, so make each tag once, in a job of its own, not once a crate:

```yaml
  tag:
    needs: plan
    if: needs.plan.outputs.mode == 'release'
    steps:
      - run: jq -r '[.include[].tag] | unique[]' <<<"$MATRIX" | while read -r tag; do ./tag.sh "$tag"; done
        shell: bash # With pipefail.
        env:
          MATRIX: ${{ needs.plan.outputs.matrix }}
  publish:
    needs: [plan, tag]
    strategy:
      matrix: ${{ fromJSON(needs.plan.outputs.matrix) }}
    steps:
      - run: ./publish.sh "$NAME" "$VERSION"
        env:
          NAME: ${{ matrix.name }}
          VERSION: ${{ matrix.version }}
```

Each value is one line whatever is in it, and a crate name has only letters, digits, `-` and `_`, or it is an error.
`path` and `why` can hold any text from the change, so hand them to a script through `env`, never inside `run`.

The rules of the table above hold for each crate, and these:

- A crate that can't be published (`publish = false` or `[]`, its own or the workspace's, or no version) is always
  skipped.
- A crate that takes the workspace's version (`version.workspace = true`) follows the root: it is released with the
  root's version, under the root's tag, in `--tag-format`. So does the root package, unless `[workspace.package]` has a
  version and the package another of its own.
- A crate that starts to follow the root is judged from the version it had itself. At that same version it isn't
  released again. At another one, the change has to raise the root's version too: otherwise it is an error, because the
  root's release was made, or given up, without this crate.
- Any other crate has a tag of its own, `{name}-v{version}` unless `--crate-tag-format` says otherwise. That format has
  `{name}` once, then `{version}` once, and right before `{version}` something that isn't a digit. A crate's first
  release needs no earlier tag. But a tag that looks like the crate's in another format (`core/1.1.0`, `core@1.1.0`)
  is an error when it names the same version, or when the crate has no tag in the format.
- On a release branch, only crates whose version changed are rehearsed for the branch's name. A changed `--build-path`
  rehearses every crate that can be published.
- A pushed tag releases the crate whose tag it is, or for the root's tag every crate that follows the root, and skips the
  others. A tag that is no crate's, or that isn't the crate's version, is an error. The other tags aren't read, so the
  root's tag also releases a crate that is out at that version under a tag of its own.
- `manual` rehearses every crate that can be published.
- `--untagged` releases every crate whose version has no tag, also one that was never meant to go out: give that
  `publish = false`. A version without a tag below the highest one among the crate's own tags is an error, also for a
  crate that follows the root now. A crate that starts to
  follow the root goes out with the root's version as long as that has no tag, unless the crate has a tag of its own for
  that version: then it is out already, and is skipped. The other way round the tags can't tell: before a crate that
  followed the root gets a version of its own, tag the version it is out at in the crate format, or it is released again.
- `--changelog` is a path from the directory of each crate with a version of its own, `crates/core/CHANGELOG.md` for
  `--changelog CHANGELOG.md`. The crates that follow the root share one release, so their entry is in the root's. A path
  that leads out of the crate's directory is an error: one file for all can't say whose version a heading is. Only the
  changelogs of the crates that need an entry are read, so one that is missing elsewhere is no error yet. A root package
  with a version of its own shares the root's changelog with the crates that follow the workspace's version: when both go
  out at the same version, one entry stands for both.

The version before is what the crate's own manifest came to at `--before`, or at the merge base: the version written in
it, or the one of the workspace it was in. Only manifests that the change touched are read from there, as the others
are the same in the checkout. A crate is known by its name. One that moved to another directory, became the root package
or came from another workspace of the repository isn't new; one that was renamed is. A new crate that follows the root
has the root's version before as its `before`: it goes out with the root's next release.

Whatever can't be known is an error (exit 2), and nothing is printed for the other crates either: a member that can't
be found or read, a crate's manifest at `--before` that can't be read, a version that went down, a publishable member's manifest
that isn't a file in `HEAD` (behind a symbolic link, in a submodule, not committed), a shallow clone or a sparse
checkout. `tag` and `manual` compare nothing, so they need neither the tags nor every commit. The members are found in
the checkout as above, which reads each one's manifest.

### Tag names

Release tags are `vX.Y.Z` unless `--tag-format` says otherwise: `{version}` once, where the version goes, as in
`--tag-format '{version}'` for tags like `0.118.0` or `--tag-format 'v/{version}'` for `v/0.23.29`. Every command that
reads or makes a tag takes it: `tag`, `push`, `pr`, `manual`, `pick`, `gather`, `release`, `notes`, `brew` and
`init environments`, and `bump`, whose `--open-pr` names the released version's tag
without looking whether it exists. A tag names a version only when
it is the format with a version in it, as semver writes it, prerelease and build metadata too (`1.2.0-rc.1`). Other
tags, such as `nightly`, `v1.2`, or `1.2.0` under the default, are not read.

A format that doesn't fit the repository would make every released version look new. So a command that reads the tags
exits 2 when there are tags and none is in the format. One that looks for the version's tag (`push`, `pr`, `release`,
`gather lock` and `gather tag`) also exits 2 when that tag is missing but a tag named `X.Y.Z` or `vX.Y.Z` names the
same version: it may be out under another format. A `push` or `pr` that leaves the version as it was, without
`--untagged`, releases nothing and doesn't refuse. When you change the format, tag the newest release in the new one
too. A repository with no tags at all releases its first version in any format; one with only other tags, such as
`nightly`, needs a tag in the format on an earlier commit first, such as `v0.0.0`.

A format without `{version}`, with it twice or with another brace, one that makes tag names git refuses (a space,
`~ ^ : ? * [ \`, `..`, `@{`, a control character, a part that starts with `.` or ends with `.lock`, a `/` at either end
or doubled, a trailing `.`), or one that starts with `-`, is refused with exit 2. `bump --open-pr` also refuses, with
exit 2 and before it sends anything, a tag with a character other than an ASCII letter or digit, `.`, `-`, `_`, `+`
or `/`: its pull request's title and body go to GitHub as they are, and a workflow may read them.

A pull request is compared with its merge base with `--base`, not the base's tip, and asks what the push to main would
decide once it is merged: a version that went up and has no tag rehearses, whatever the branch is called, and one that
went down to a version with no tag is an error now, before the merge.

In GitHub Actions, pass `--base HEAD^1`: `actions/checkout` checks out the pull request merged into main, and its first
parent is the main it was merged into. Don't pass `github.event.pull_request.base.sha`. It can be older, and then what
main gained since counts as the pull request's. If you check out the branch itself, pass `origin/main`.

A `--build-path` is a whole file, or a directory when it ends in `/`. It starts at the top of the repository, like
`.github/workflows/release.yml`, even when `--root` is below it. One that matches nothing in the checkout or in `--base`
is an error, so a typo can't hide a change. When a pull request removes a build path, update the workflow in it too.

`tag`, `push` and `pr` take `--changelog <PATH>`, relative to `--root`. A `release`, or a pull request that would
release or is on a release branch, then needs an entry for the version: a heading of any level for exactly that
version (`## [1.2.0] - 2026-12-12`, `# 1.2.0`, `### v1.2.0`; `1.2.0-rc.1` is another version, `## [Unreleased]` is none)
with something under it before the next release's heading or a heading with fewer `#`. Only the package's own name may
come first (`## mdBook 0.5.4`). Blank lines, other headings, link definitions, HTML comments and `---` aren't
something. A heading for the version with nothing under it, such as `## 1.1.0` right above `## 1.0.0`, is refused as an
empty section, not a missing one. A `skip`, or a `dry-run` only because of a `--build-path`, needs none, but the file
must still be readable. With `--per-crate` [each crate has its own](#a-decision-for-every-crate).
It isn't part of `check`, which runs on every pull request, including before a version's first release.

`check` compares the exact versions the workspace pins its own crates to (`[workspace.dependencies]` with a `path` and a
`version`), and any other manifests you name. With neither, there is nothing to check, and that is an error.

## Changelog fragments

One file per user-visible change, `changelog.d/<slug>.<kind>.md`, so two pull requests never edit the same lines of
`CHANGELOG.md` ([Keep a Changelog](https://keepachangelog.com)). The kind is `added`, `changed`, `deprecated`,
`removed`, `fixed` or `security`; the file holds one or more `- ` bullets, continuation lines indented. `README.md` there
is not a fragment.

```bash
release-plan changelog check                    # the fragments and CHANGELOG.md's Unreleased pass what cut checks
release-plan changelog cut 1.2.0 2026-12-15     # at a release: fold them in under `## [1.2.0] - 2026-12-15`
release-plan changelog section 1.2.0            # that version's entries, for the release notes
```

`cut` moves the entries under `## [Unreleased]` and the fragments' under the new section, kind by kind (Unreleased's
first, then the fragments' in file-name order), leaves Unreleased empty and deletes the fragments. Entries move as they
are, blank lines and code blocks too; only the kind headings are written again. Nothing before Unreleased's first kind
or after its last entry changes: Unreleased ends at the next release's heading in any form `--changelog` reads, the
link definitions at the end of the file stay there, a byte order mark stays, and so do `\r\n` line ends. It refuses, and
changes nothing, when a fragment is malformed, something else is in `changelog.d/`, an Unreleased entry isn't under a
`### Added`-style heading for a kind (trailing spaces aside), a comment or code block there is never closed or hides a
release's heading, the version already has a section, or there is nothing to release.

`changelog check` covers Unreleased too: when there is a `CHANGELOG.md`, it refuses what `cut` would refuse in it, with
the same words, with or without a `changelog.d/` (with neither it exits 2). A repository's CI has to run it on every
pull request, as rust-build's template `changelog.yml` does: then a heading `cut` can't fold in fails there, not in the
release after the tag.

`section` reads the entry `--changelog` reads (`## [1.2.0] - date`, `# 1.2.0`, `### v1.2.0`, after the package's name
in `Cargo.toml` too), to the next release's heading or one with fewer `#`, without headings in fenced code or comments
and without the link definitions at the end of the file. It prints nothing for a version without an entry; with no
`CHANGELOG.md` it is an error. `notes` reads the section the same way.

`changelog need` asks the question a pull request's CI asks while the author has the context — does a change to
shipped code say what changed for users? It reads the changed paths from stdin (or `--changed`), as `fragment.sh`
did, and passes when no shipped code changed, a fragment that is in the checkout was added (or `CHANGELOG.md`
touched), the `no-changelog` label is on, the author is Dependabot, or the body has a `No changelog: <reason>` line:

```bash
git diff --name-only --no-renames --ignore-submodules=none HEAD^1 HEAD | release-plan changelog need \
  --shipped crates/ --shipped apps/ --not-shipped 'crates/my-tool-testkit/*' \
  --labels "$LABELS" --author "$AUTHOR" --body "$PR_BODY"   # exit 1, naming the shipped paths, when an entry is owed
```

Which paths are shipped is the repository's own list, as flags: `--shipped` prefixes replace the defaults
(`crates/`, `apps/`, `src/`), and `--not-shipped` `*` globs (any run of characters, `/` included) come on top of
`*/tests/*` and `*/benches/*` and win over `--shipped`.

## Release from green

A release dispatched by hand from `main` tags C, the newest `main` commit whose own CI run passed, as it is, under a
lock; then a pull request moves `main` past it ([tinkworks/rust-build#255](https://github.com/tinkworks/rust-build/issues/255)).
The workflow reads GitHub and writes to it; these four commands make its decisions, offline, and print `key=value` lines.

| Command | Decides | Prints |
| --- | --- | --- |
| `lock` | What to do about a release that holds the lock | `action=continue\|delete\|rerun-failed\|rerun-bump\|refuse`, `why=` |
| `pick` | Which commit to release | `mode=release\|wait\|refuse`, `why=`, `c=`, `version=`, `tag=`, `behind=`, `hours=`, `left-out=` |
| `bump` | The version `main` moves to, written into the files | `version=`, `changed=` |
| `scope` | Whether a diff only moves versions | `only=true\|false`, `why=` |
| `gather` | The workflow's reads from the GitHub API, for `lock` and `pick` | `owner=`…, or the commits file and `highest=` |

### lock

```bash
release-plan lock --run "$GITHUB_RUN_ID" --owner 1234 --owner-status failure --tag-run 1234 --held 0.4.0
```

The lock is a commit of its own, a child of C whose message names the run that made it: `--owner` is that run's id,
`none` without a lock, `unknown` for one that names no run. `--owner-status` is the run's status as GitHub gives it, or
its conclusion once it is `completed`, or `unknown` when it can't be read:

- Not finished: `queued`, `in_progress`, `waiting`, `requested`, `pending` (or `running`). A run whose runner died is
  still running until GitHub says it isn't.
- `success`.
- Finished other than with success, all taken as failed: `failure`, `cancelled`, `timed_out`, `startup_failure`,
  `neutral`, `skipped`, `stale`, `action_required`.

Anything else is an error. `--main-past` says whether `main`'s version is above the version at the lock's C, or
`--held <version>` compares it with `Cargo.toml`'s.

The release's tag must be annotated, and its message must name the run that made it, as the lock's does
(`git tag -a v0.4.0 -m "release: run $GITHUB_RUN_ID"`). On GitHub, pushing a tag and its job passing are two steps: a
job can fail, or its runner die, between them, so a run never knows from its own jobs whether it tagged; only the tag
says. `--tag-run` is the run the tag of the version at the lock's C names: a run id, `none` when there is no such tag,
or `unknown` when the tag names no run (a lightweight tag, or one made by hand).

| The lock | `action` |
| --- | --- |
| None, or this run's own (C is its parent) | `continue` |
| A run that hasn't finished, can't be read, or none named | `refuse` |
| A finished run, and its version has no tag | `delete` (compare-and-set), then `continue` |
| A finished run, and the tag names no run | `refuse`: a person finishes that release, then deletes the lock |
| A finished run, the tag names another run, and `main` isn't past the version | `refuse`, the same |
| A finished run, the tag names another run, and `main` is past the version | `delete` |
| A run the tag names, and it failed | `rerun-failed`: re-run its failed jobs, and release nothing now |
| A run the tag names, it succeeded, and `main` is past its version | `delete` |
| A run the tag names, it succeeded, and `main` isn't past it | `rerun-bump`: write its bump pull request again, and release nothing now |

A fact the case needs and doesn't have is an error that names it. One it doesn't need may be left out.

The workflow keeps to these rules, which `lock` relies on:

- A job's cleanup deletes the run's own lock (compare-and-set) only when `lock` would tell another run to: asked with
  another run's id (`--run 0`), `--owner` its own and `--owner-status failure`, it answers `delete`. That is when its
  version has no tag, or the tag names another run and `main` is past that version. A tag that names this run keeps the
  lock, even with `main` past the version: a run whose tag job pushed and then failed, or whose publish job failed, has
  a release to finish, and without the lock nothing would ever publish or bump it. A tag that names no run keeps it for
  a person.
- A re-run tag job, and the check under the lock in a run that holds it already, take the version's tag as done only
  when it names their own run. A tag that names another run, or none, stops the run.

### pick

```bash
release-plan pick --commits commits.txt --highest 0.4.0 [--max-commits 10] [--max-hours 24] [--override <reason>] [--require <sha>]
```

`--commits` lists `main`'s first-parent commits, the tip first, one a line: the SHA, the commit time in seconds since
1970, and the verdict of that commit's own CI push run, its latest attempt, as GitHub gives it: the run's status, or its conclusion once it is `completed`, or `none` for no
run. The words are `lock`'s (above), with `cancelled` kept apart: `success`; `cancelled`; not finished (`queued`,
`in_progress`, `waiting`, `requested`, `pending`, `running`) is pending; every other conclusion (`failure`,
`timed_out`, `startup_failure`, `neutral`, `skipped`, `stale`, `action_required`) is a failure. Anything else is an
error. `-` reads them from stdin. `--highest` is the highest version that has a tag, or `none`.

```text
0f3c…  1765700000  failure
9a1d…  1765690000  success
```

- A pending tip means `wait`: it may become C.
- Only a commit's own green run counts.
- C more than `--max-commits` commits or `--max-hours` hours behind the tip is refused, unless `--override` says why.
- `--require` takes a full SHA, such as a security fix's, that has to be C or older among the commits listed.
- C's version, read from its `Cargo.toml` with git, has to be above `--highest`. Under the lock, run `pick` again on
  C's line alone with the tags read then: a release that went out meanwhile refuses this one.

`left-out` lists the commits newer than C, which this release doesn't contain.

### advance

```bash
release-plan advance --branch green --commits commits.txt
```

Keeps a branch at C, the newest commit whose own CI run passed, for consumers that can follow only a branch tip: a deploy pipeline that builds a branch, a dev image rebuilt from one, or a contributor who wants the newest green commit without searching for it. `--commits` is the list `pick` reads (`gather pick` writes it: `<sha> <unix time> <status>`, the tip first), so a stricter tier is just a stricter list — for example only commits whose post-merge runs passed too.

It is fast-forward only: it prints `branch=`, `from=`, `to=`, `action=` and `why=`, and pushes `to` to `origin` without force only when `action=move` (the branch is behind C) or `action=create` (there is no branch yet). It refuses when the branch is already newer than C (it would go backwards), when the branch's commit isn't an ancestor of C (it could rewrite it), when git can't tell (a shallow clone, or a commit this clone doesn't have: fetch the full history, `fetch-depth: 0`), or when no commit has a green run; `action=none` when it is at C already. The list may end at C (a run on a green tip lists only the tip): a branch commit that isn't in it is checked with `git merge-base --is-ancestor`, and only a proper ancestor of C moves. C must also be on `origin/<default branch>`'s first-parent history (`git rev-list --first-parent`), for a move and for a create alike: after main is rewritten, a late green run of an abandoned commit is refused, as is a commit that only came in as a merge's second parent, and so is a main it can't read. Git runs with `--no-replace-objects`, and a branch ref that is there but garbage, empty or unreadable is an error (exit 2), not "no branch": only a missing ref is created. Right before the push it fetches `origin`'s default branch and checks C against that, and refuses if it can't. The push still follows the check by a moment: a main rewritten in exactly that gap leaves the branch on a commit main no longer has, and the next run then refuses. A hand-made `.git/info/grafts` isn't turned off (git 2.34 ignores `--no-replace-objects` for it); don't keep one on a runner. It never pushes to the repository's default branch. Protect the branch so only the release app may push and only fast-forward: `advance` never rewrites, and the protection is what makes that hold for everyone else too.

### bump

```bash
release-plan bump --released 0.4.0
```

After `v0.4.0` is out, it sets `main`'s version to the higher of its own and `0.4.1`, so a version a pull request
raised meanwhile is kept, in `Cargo.toml` (`workspace.package.version` or `package.version`) and in the package's own
entry in `Cargo.lock` (unless the package's version is written out and isn't the workspace's), and raises the README's
`name@X.Y.Z` pins below `0.4.0` to it. A pin already at or above it stays, so an older release's bump written after a
newer one's merged never lowers one. A file that isn't there is skipped.
`changed` lists what it wrote; empty means `main` carries it all already. The version is read from the parsed TOML and
edited only on its own `version = "…"` line; what can't be written so, or would be more than a bump by `scope`'s rules,
is an error, and then nothing is written.

A virtual workspace (root `Cargo.toml` has `[workspace]` and no `[package]`) moves as one release unit: its
`workspace.package.version`, every internal path dependency's `version` in `[workspace.dependencies]` (keeping an exact
`=` pin exact and a plain version plain), the `Cargo.lock` entries of the members that share the version, and the README
pins of any of its own crate names.

In every workspace, the members with `version.workspace = true` move in `Cargo.lock` with the root. A member with a
version written out in its own manifest stays, even when the number is the root's: `bump` doesn't change that manifest,
and `cargo --locked` wants the two to agree. It reads every member's manifest to tell, and one that can't be read is an
error.

`bump` writes nothing and exits 2 when Cargo would refuse the result: a path dependency whose `version` the bump leaves
behind (`b = { path = "../b", version = "=0.1.0" }` in a member, when `b` moves to 0.1.1) or moves away from a crate that
stays, and a `Cargo.lock` in Cargo's first format, which writes `b`'s version where others depend on it too.

With `--open-pr` it also makes the commit and pull request, through the git data API with `gh`:

```bash
release-plan bump --released 0.4.0 --open-pr [--branch release-bump] [--base main] [--include binary.json] [--tag-format 'v{version}']
```

The commit's tree is the bump's files (and any `--include`d file) that differ from `HEAD`, on `HEAD`'s tree; the
branch is created at it or moved to it forcefully, as a rerun on a new `main` tip supersedes the old bump; and the
pull request against `--base` is opened, or edited if one is already open on that branch. It prints `pr=<number>`
after `version=` and `changed=` (the committed files), or `pr=none` when nothing differs from `HEAD`. Any other
change in the working tree is refused before anything is sent — commit or stash it first — and an `--include` that
doesn't differ from `HEAD` is an error rather than quietly skipped. The commit and pull request are titled
`Bump to <next> after <tag>`, `<tag>` the released version's tag in `--tag-format` (`v0.4.0` by default, `0.4.0` with
`--tag-format '{version}'`), and the body starts `<tag> is out.` Taking or deleting the release lock stays the
workflow's, as with `gather`.

### scope

```bash
release-plan scope --base HEAD^1 --head HEAD --binary-json v0.4.0:binary.json
```

The bump pull request is judged by its own diff, so a red `main` can't hold the lock. It is only a bump when every
change is one of these, paths from the top of the repository. Only the package or workspace there is judged: with
`--root` below the top it is refused (exit 2).

- `Cargo.toml`: `package.version` or `workspace.package.version` goes up to an X.Y.Z version, and every internal path
  dependency's `version` in `[workspace.dependencies]` goes up with it to that version, keeping its exact `=` style.
  Read as TOML, every other key is equal, and the only lines that differ are those versions' own. It
  is exactly what `bump` writes: a root package's version that isn't the workspace's stays as it is.
- `Cargo.lock`: exactly what `bump` writes for the version in `Cargo.toml`: the entries (no `source`) of the package, if
  the root is one, and of the members that share the version go up to it, each on its own line. So a `Cargo.lock` that a
  new version in `Cargo.toml` left behind is `only=false`, and so are members at `--head` that can't be read. Every other
  entry and key is equal.
- `README.md`: lines that differ only in the package's `name@X.Y.Z` pins (in a virtual workspace, any of its own
  crates' pins), each going up.
- `binary.json`: added or changed to exactly the copy `--binary-json <rev>:<path>` names, byte for byte. A tool may
  read it to choose which binary to download and run, so without the option any change to it is `only=false`. The copy
  is read even when the diff doesn't touch `binary.json`, and one that can't be read, or isn't UTF-8, is an error.
  Name the released tag (`v0.4.0:binary.json`), never `HEAD`, the pull request's branch or the index (`:binary.json`):
  a copy from what is being judged always equals itself.
- `CHANGELOG.md` and `changelog.d/*.md`: anything.

No file may change its mode, and none added or changed may be a symbolic link. A file it reads that isn't UTF-8 is
`only=false`. Anything else, nothing at all included,
is `only=false`, and CI runs in full.

### gather

```bash
release-plan gather lock --run "$GITHUB_RUN_ID"   # lock=, owner=, then owner-status=/held=/tag-run= for another run's
release-plan gather pick --commits commits.txt [--require <sha>] [--max-commits 10] [--override <reason>] [--wait-minutes 45]
release-plan gather tag --version 0.4.3           # tag-run=none, or commit= and tag-run=<run id|unknown>
```

`gather` runs `gh` in the checkout — the repository `$GITHUB_REPOSITORY` names, else the `origin` remote — and
prints the facts `lock` and `pick` take, nothing more:

- `gather lock` reads the `release-in-progress` branch, the commit it is on, and, when that names a run, that
  commit's parent and, for another run, that run's status, the version at the parent (`held=`) and the tag of its
  version. It prints `owner=none` with no lock; otherwise `lock=<sha>` and `owner=`, with `owner=unknown` for a lock
  that names no run; for this run's own lock `parent=<sha>` and `held=<version>` (the version at C) after it; for
  another run `owner-status=`, `held=` and `tag-run=` — named as `lock`'s flags are: feed them straight back
  (`--owner … --owner-status … --held … --tag-run …`), and `--held` makes `lock` compare `main`'s version itself. An
  owner run that can't be read is `owner-status=unknown`, as the workflow read it; anything else that can't be read
  is exit 2, and nothing is printed.
- `gather pick` walks `main`'s first-parent history from `--tip` (default `HEAD`), asking `ci.yml` for its newest
  push run on `main` at each commit: no run is `none`, one that hasn't finished is `pending`, `success` and
  `cancelled` stay themselves, every other conclusion is `failure`. With `--wait-minutes`, it first polls the tip's
  verdict every `--poll-seconds` (default 60) — waiting while pending, and while there is no run for the first five
  checks — as the release workflow waited before walking. It stops at the first green one once a `--require`d commit
  has been listed, and, with no `--override`, one past `--max-commits` — `pick`'s window — so the list it writes is
  the list `pick` judges. The lines go to `--commits` (`-` is stdout, with `highest=` after them); `highest=` is the
  highest `X.Y.Z` version that has a tag in `--tag-format`, or `none`.
- `gather tag` reads the version's tag, `v<version>` unless `--tag-format` says otherwise: `tag-run=none` when there is
  no tag; otherwise `commit=<target sha>` and
  `tag-run=<run id>` when it is annotated with a first line `release: run <id>`, or `tag-run=unknown` for a
  lightweight tag or one that names no run.

When the version's tag isn't there (`gather lock`, `gather tag`), or `gather pick` finds no `X.Y.Z` tag in
`--tag-format` among the tags that start as the format does, `gather` reads every tag, and refuses as
[Tag names](#tag-names) says.

`gather` writes nothing to GitHub. Taking and deleting the lock, and re-running a run's jobs, stay the workflow's;
only the reads moved. A read that fails, or an answer that isn't the shape the API gives, is exit 2 naming what
couldn't be read — never a guess at the fact. So is there being no `gh` on the `PATH`.

## Publishing to crates.io

```bash
release-plan publish list         # name version of every publishable workspace crate
release-plan publish pending      # the ones whose version is not on the index yet
release-plan publish package      # cargo package --locked for every publishable crate
release-plan publish semver       # cargo semver-checks for pending crates that already have a release
release-plan publish released     # name version of every publishable crate with at least one release
release-plan publish api          # cargo semver-checks for every released crate (minor while unbumped)
release-plan publish publish      # one cargo publish --locked -p a -p b ... for every pending crate
release-plan publish unpublished  # names of publishable crates with no release on the index at all
```

A crate is publishable when it doesn't inherit or set `publish = false` (or name only other registries) — read from
`cargo metadata`, not parsed out of a manifest. With none publishable every command is a no-op, so a release
workflow runs this unconditionally. `--index` takes the sparse index's URL (default `https://index.crates.io`) or a
local directory laid out the same way, which is how the tests run it. A crate not on the index is pending, one
whose version is already there is skipped by name on stderr, and anything else the index or cargo answers is exit
2 naming it: an index error must never read as "unpublished". `package` and `publish` refuse a dirty tree by name
(and pass `--allow-dirty` on a clean one, as the shell did for git-ignored generated files); `semver` skips a
crate's first release, which has no baseline. `api` runs `cargo semver-checks check-release -p <crate>` for each
released crate — with `--release-type minor` while its current version is still the published one, so any break
fails, and as its bump once bumped — and `unpublished` is what `first-publish.sh` names as needing a first publish
by hand.

Publishing itself is `publish-crate`'s trusted-publishing step, not this one's: these commands decide and check.

```bash
release-plan publish-crate --name my-tool --version 0.4.0   # the workflow's OIDC token from its env, as below
```

It asks crates.io about the crate first: a version already there does nothing, and a crate that isn't there yet
warns and does nothing (trusted publishing can't create a crate — publish the first version by hand, then add the
trusted publisher). Otherwise it exchanges the workflow's OIDC JWT (`$ACTIONS_ID_TOKEN_REQUEST_TOKEN` requested at
`--token-url`, default `$ACTIONS_ID_TOKEN_REQUEST_URL`, with `audience=crates.io`) for a short-lived crates.io
token, runs `cargo publish --locked -p <name>` with the token in `CARGO_REGISTRY_TOKEN` only — never in a command line or a
log line — and revokes the token on every exit: a failed publish, and an interrupt (SIGINT/SIGTERM stop cargo and
exit 130, token revoked first). A mint crates.io refuses is exit 2 naming the trusted-publisher setting to check,
and revokes nothing, there being no token yet.

## Carrying a release out

The steps around `release-plan`'s decision, so the decision and the steps are one program instead of fifteen shell scripts copied into every repository:

```bash
release-plan license [--brew]                 # the SPDX license, or the Homebrew formula's license line
release-plan set-version 0.4.0-rc.1 [--package-manifest desktop/Cargo.toml]
release-plan preflight error|warning         # the setup a release needs, checked before anything builds
release-plan brew --tag v0.4.0 --repo o/r --sums dist --desc "…" --binary rb [--no-intel-mac] [--no-readme] [--out f.rb]
release-plan binstall --manifest apps/rb/Cargo.toml --dist dist --label 0.4.0 [--targets …]
release-plan notes --tag v0.4.0 [--rev <sha>] [--install install.md] [--changelog CHANGELOG.md]
release-plan init environments        # release and crates-io, deployable only from main and v* tags (--tag-format)
release-plan init first-publish       # the crates crates.io has never seen, then the trusted-publisher steps
release-plan package --label 0.4.0 --target x86_64-unknown-linux-gnu --binary target/release/release-plan --file README.md
release-plan smoke --label 0.4.0 --version 0.4.0 --target x86_64-unknown-linux-gnu
release-plan package --app My-App --bundle-id com.example.my-app --version 0.4.0 --prefix my-app --binary … --label … --target …
release-plan smoke --app My-App --bundle-id com.example.my-app --prefix my-app --label … --target … [--timeout 60]
release-plan attest check --base "$BASE_SHA" --head "$HEAD_SHA" --branch "$HEAD_REF"    # see "Pre-push attestations"
```

- `license` reads root `Cargo.toml`'s `[workspace.package]` (or `[package]`) license, the one place it is chosen. `--brew` writes `license "MIT"`, or `license any_of: [...]` for a choice.
- `set-version` writes the version (a prerelease too, unlike the bump after a release) into `[workspace.package]` or `[package]`, pins every internal path dependency exactly `=VERSION`, and does the same in each `--package-manifest`. It checks its own work and fails naming what disagrees.
- `preflight` fails (exit 1) at `error` for a publishable crate crates.io has never seen, and always warns for a missing `release` (or `crates-io`) environment: GitHub would create it without the deployment rules that keep it to `main` and `v*`. Secrets can't be read with the workflow token, so none are checked. `--index` as for `publish`.
- `brew` renders the Homebrew formula from a release's checksums, in the order `brew style` wants and without the `version` line that `brew audit --strict` calls redundant (a prerelease keeps the line). It writes the formula to stdout or `--out` and nothing else: it has no network access and takes no token, and pushing to a tap stays the workflow's. `--tag` must be in `--tag-format`, and the download URLs are under it.
  - `--sums` is a checksum file, or the directory with the release's files, where it reads `SHA256SUMS` and every `*.sha256`. Repeat it for more; two sources that disagree are refused. In a directory, the archives the formula names are also checked, if they are there: their SHA-256, and that they hold the binary and README.md.
  - The archives are `<binary>-<version>-<target>.tar.gz`, `<binary>-v<version>-<target>.tar.gz` or `<binary>-<target>-v<version>.tar.gz`. For Linux it takes the musl one, which runs whatever the glibc, and the glibc one if there is no other. A system without an archive, or with two that differ only in how they are named, is refused. `--no-intel-mac` says that the release has none for Intel Macs, `--no-readme` that the archives have no README.md.
  - The class defaults to the one Homebrew looks for in a formula named after the repository: `acme-tools` gives `AcmeTools`, and `AcmeTools` gives `Acmetools`, since Homebrew makes capitals small first (so name the file `acmetools.rb`). A name that gives no Ruby class (`acme--tools`, `7zip`) is refused; `--class` is for a formula with another name. The homepage defaults to the repository's URL. `--desc` has to pass `brew style`'s rules, all but the one against emojis, and the license has to be one SPDX id or a choice (`OR`) of ids.
- `binstall` checks each shipped target's `[package.metadata.binstall]` `pkg-url` archive is in `dist/` and holds the binary at `bin-dir`, catching a packaging rename that would send `cargo binstall` to a 404. Targets default to the workflow's seven.
- `notes` writes a release's notes: the changelog section for the version, the commits since the previous tag (`git describe` and `git log`), and the install text in `--install`, if given. In that text `{name}` (root `Cargo.toml`'s `[package]` name), `{version}` and `{tag}` are filled in, and `{{` and `}}` are the braces themselves: write a shell's `${version}` as `${{version}}`. A placeholder right after a `$`, any other placeholder or a lone brace is refused with exit 2 and its line, and nothing is printed. `--tag` and the previous tag are in `--tag-format`; a tag `git describe` finds that names no version is passed over.
- `init environments` creates (or completes) the `release` and `crates-io` environments with custom branch policies `branch main` and `tag v*` (with `--tag-format`, the format with `*` for the version), keeping any reviewers and wait timer they have; it never replaces an environment that already has custom policies. `init first-publish` publishes the crates crates.io has never seen (a new version of one already there waits for the release; on a 429 it quotes when to run it again), then prints each crate's trusted-publisher page and the values to enter.
- `package` stages `<prefix>-<label>-<target>` (the executable and each `--file`, sorted by name so the archive's order is the same every machine) and makes the archive: `.tar.gz`, or `.zip` on a Windows target. It prints `archive=<path>`. `smoke` then checks that archive's SHA-256 against `--dist/SHA256SUMS`, unpacks it and runs its `--version`, which must print `<prefix> <version>`.
- `package --app` packages a desktop app made with Rune. For an Apple target it makes `<name>.app`, with `--prefix` as the executable and an Info.plist from `--bundle-id`, `--version` (as X.Y.Z, without a prerelease) and `--min-macos` (else `$MACOSX_DEPLOYMENT_TARGET`, else 11.0), signs it ad hoc with `codesign`, and zips it and each `--file` with `ditto`, so it needs macOS. That signature is not a Developer ID, and the app is not notarized. For other targets the archive is the one without `--app`.
- `smoke --app` checks the archive's SHA-256, unpacks it, launches the app with `RUNE_READY_DIR` set, and waits up to `--timeout` seconds for the receipt Rune writes when the app is ready; a current Rune writes it for an app that shows no window too. It fails (exit 2, with the end of the app's output) if the app exits before that or within a second after, if it only handed over to a copy that already runs, or if the receipt's text disagrees with its name. Then it stops the app and what the app started in its process group, with SIGTERM and after five seconds SIGKILL, also when it is itself stopped by Ctrl-C, SIGTERM or a closed terminal. For a Linux target it launches through `xvfb-run -a` on Mesa's software Vulkan (lavapipe) for the target's architecture, unless `VK_ICD_FILENAMES` names a driver; it installs neither.
- `release X.Y.Z [--date D] [--base main] [--package-manifest PATH]...` opens the release pull request: it refuses a dirty tree, an existing tag or branch, branches `release/<tag>` (`release/vX.Y.Z` unless `--tag-format` says otherwise) from the base, sets the version (`set-version`), refreshes the lockfiles (`cargo update --workspace --offline`), cuts the changelog (`changelog cut`, today UTC by default), commits `Release <tag>`, pushes, and opens the pull request whose body is that section. It prints `pr=<url>`.

## Pre-push attestations

A repository's pre-push gate can sign what it checked on a commit, and a pull request's CI can verify that instead of
running the checks again. This is not the build provenance of released files: that is `gh attestation`'s.

```bash
release-plan attest keygen ~/.config/attest/key.pk8     # a new key; prints its public key
release-plan attest sign --key-file ~/.config/attest/key.pk8 --checks fmt,clippy,test --result pass > attestation
release-plan attest check --base "$BASE_SHA" --head "$HEAD_SHA" --branch "$HEAD_REF"
```

- `keygen` writes an Ed25519 key that only its owner can read, and never replaces a file. The key counts once
  `<public key> <name>` is a line of `ci/attest-signers.txt` on the pull request's base.
- `sign` prints the attestation of `--commit` (`HEAD`): the hash of its tree, the checks that ran, the hash of its tool
  pins (`ci/tools.txt` and `rust-toolchain.toml`), the result, and the signature. It runs no check itself, and reads the
  commit, not the working tree: run the gate in a clean checkout of it. The gate stores the text as the file
  `attestation` in a commit of its own, and pushes that as `refs/attest/<commit>`.
- `check` prints `attest=` and `why=`:

| `attest=` | Exit code | When |
| --- | --- | --- |
| `verified` | 0 | A listed key signed that every check this pull request needs passed on exactly the head's tree |
| `none` | 0 | GitHub has no `refs/attest/<head>` |
| `ineligible` | 0 | A release's pull request (`--release-prefix`, `release/`), or one that changes what the checks are (`.github/`, `ci/`, `scripts/ci/`, `ci-verdict.toml`, `deny.toml`, the gate, the list of signers) or how they are built (root `Cargo.toml` and `Cargo.lock`, `.cargo/`, `rust-toolchain`, `rust-toolchain.toml`), or that puts a link, a submodule or a file where a directory of one of these goes |
| `rejected` | 1 | The signer isn't listed at the base, the signature is wrong, it is for another tree, a check failed or a needed one didn't run |

Exit code 0 is not a pass: skip a check only on `attest=verified`. What a pull request needs is what its gate says:
`<gate> --plan`, with the base in `$PREPUSH_BASE`, prints a check a line (`--gate`, `scripts/prepush.sh` by default). A
gate that fails, or an API that doesn't answer, is exit code 2, never "nothing needed" or "not attested".

`check` runs the gate of the checkout, which must be at the head, with the base in its history: `fetch-depth: 0`. The
gate's own helpers have to be in the paths above, or a pull request could change what it plans. Don't run it for a pull
request from a fork. A holder of a listed key can sign without running anything, and the tree is the head's, not the
merge's.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Decided, or the versions agree; also `refuse`, `wait` and `only=false` |
| 1 | `check`: the versions disagree; `changelog check` or `cut`: a fragment or the changelog is refused; `attest check`: the attestation is rejected |
| 2 | Can't decide: a tag that isn't the version, a version that went down, with `--untagged` one below a version that is out, an earlier `Cargo.toml` that can't be read (unless the version now is already tagged), no merge base for `pr`, a `--build-path` that matches nothing, a shallow clone, a `--changelog` with no entry for the version or that can't be read, a `check` with nothing to compare, a commit list or a fact for `lock` that is missing or isn't right, a version at C that can't be read, a `bump` that can't be written, a `--binary-json` copy that can't be read, no `CHANGELOG.md` for `changelog cut` or `section`, neither `changelog.d/` nor `CHANGELOG.md` for `changelog check`, a fact `gather` reads from the API that can't be read or isn't right, a bump pull request `bump --open-pr` can't commit or open, a crates.io index lookup or cargo command `publish` runs that fails, a checksum, archive or name that `brew` misses or refuses, a `--tag-format` that is refused, tags that are there with none in `--tag-format`, a version's tag that is missing while `X.Y.Z` or `vX.Y.Z` names the version, with `--per-crate` [any crate](#a-decision-for-every-crate) that can't be decided |

A push needs every tag, or a version that is already out would look new. `release-plan` refuses a shallow clone;
in `actions/checkout`, set `fetch-depth: 0`. A pull request needs them only if its version differs from its merge
base's, or with `--untagged`; otherwise `fetch-depth: 2` is enough for `--base HEAD^1`.

## Library

```toml
release-plan = { version = "0.3", default-features = false }
```

`decide` takes the facts and returns the mode and the reason, and `manifest::version` reads a `Cargo.toml`'s text.
`lock::decide`, `pick::decide`, `bump` and `scope::why_not` are the release from green, and `fragments` the changelog's
fragments.
Neither runs git nor reads files: gathering the facts is the caller's. Without the default features it needs only
`semver` and `toml`; the `cli` feature the command uses adds `gather` and `apicommit`, which read and build the
GitHub API's JSON, `publish`, which reads the crates.io index over HTTPS (ureq on ring, so no C build), and
`serde_json` with them. [The docs](https://docs.rs/release-plan) have an example.

A manifest can be a stranger's: one over 1 MiB, with values nested more than 32 deep or with a version of more than 255
bytes is an error, for the command too. The TOML parser alone can run out of stack on 2 KB, which ends the process.

## Limits

- It decides and publishes nothing.
- [Tried on five public repositories](docs/trial.md) says where it fits, and where not: `push` takes every raised version
  for a release, also one raised to open the next version's development, unless `--raised-ahead` says so.

## License

Licensed under the [Functional Source License, Version 1.1, ALv2 Future License](LICENSE-FSL.md)
(FSL-1.1-ALv2): the source is available, you may use it for anything except a competing service, and
each version becomes Apache-2.0 two years after its release. Unless you explicitly state otherwise, any
contribution intentionally submitted for inclusion in this project by you is licensed the same way.
