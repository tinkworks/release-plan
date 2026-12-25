# Tried on five public repositories

release-plan's answers for the last 20 releases of five Rust repositories it wasn't written for, beside what each
repository did. Run on 2026-12-23 on an Apple M3 Max with release-plan built from c33028e (main after 0.4.9), on
local clones: nothing was pushed to or opened on those repositories, and none of their code was built or run.

Run again on 2026-12-25 on a 4-core Linux x86-64 cloud machine with release-plan built from 5334838 (main after 0.5.0),
at the same commits. Every number in the table came out the same, except that `scope` now refuses rustls and gix, whose
package is below the top of the repository.

| Repository | At | Shape | Version judged | Tags |
| --- | --- | --- | --- | --- |
| [sharkdp/fd](https://github.com/sharkdp/fd) | d5e5384 | a single crate | the root's | `v{version}` |
| [sharkdp/bat](https://github.com/sharkdp/bat) | 61398f0 | a build script | the root's | `v{version}` |
| [rustls/rustls](https://github.com/rustls/rustls) | e3b09ee | two `Cargo.lock` files, no version in the root | `rustls`, with `--root rustls` | `v/{version}` |
| [GitoxideLabs/gitoxide](https://github.com/GitoxideLabs/gitoxide) | 3f41593 | 101 manifests, a version per crate | the root's, and `gix` with `--root gix` | `v{version}`, `gix/v{version}` |
| [nushell/nushell](https://github.com/nushell/nushell) | b943278 | 48 manifests, one version; a git dependency between releases | the root's | `{version}` |

## Results

For each release tag, the replay checks out the commit that set the version, with only the tags older than it, and
compares it with its first parent. gitoxide counts twice, for its root and for `gix`: 120 releases in all. A tag whose
manifest names another package is left out: gitoxide's `v0.2.0` is a release of imara-diff, whose history it took in.

| | fd | bat | rustls | gitoxide | gix | nushell |
| --- | --- | --- | --- | --- | --- | --- |
| `push` says `release` | 20 | 20 | 19 of 20 | 20 | 20 | 20 |
| `pr` says `dry-run` | 20 | 20 | 19 of 20 | 20 | 20 | 20 |
| `tag` says `release` at the tag | 20 | 20 | 19 of 20 | 20 | 20 | 20 |
| `push` says `skip` once the tag is there | 20 | 20 | 19 of 20 | 20 | 20 | 20 |
| `push --changelog CHANGELOG.md` finds the entry | 18 | 16 | not run | 4 | 3 | not run |
| `scope` says `only=true` | 5 | 5 | 0 | 2 | 0 | 0 |
| Versions raised without a tag: `push` says `release` | 0 | 0 | 1 | 0 | 2 | 13 |
| Other changes to the manifest: `push` says `skip` | 196 | 276 | 22 | 51 | 80 | 257 |

No command crashed. The median of 11 runs of `push`, `pr` and `scope` in each repository was 0.05 to 0.19 s, and the
slowest run 0.49 s (`push` in gitoxide).

## Where the answer differs from what was released

- **nushell, 13 versions: `release`, and nothing was released.** After a release, nushell raises its version to the next
  patch (0.118.0 to 0.118.1, "bump to dev version") and mostly releases another one later. `push` takes every raise for a
  release. None of the 13 is on crates.io. nushell can't use `push` on its main branch as it is
  ([#129](https://github.com/tinkworks/release-plan/issues/129), open). The commits:
  a08acc2ce7 (0.118.1), 565fee23a9 (0.117.1), 7e36e4a148 (0.116.2), 4d9d0c0778 (0.115.2), 9068e97fc8 (0.114.2),
  56f172cd25 (0.113.2), ccf89a41b5 (0.112.3), fc98395215 (0.111.1), 530d15cf53 (0.110.1), c08fcb8867 (0.109.2),
  ddafef92ad (0.108.1), 45e6f828da (0.107.1) and 7203138880 (0.106.2).
- **rustls, `v/0.24.0-alpha.1`: refused, rightly.** The tag is on a commit whose manifest says 0.24.0-dev.0, and crates.io
  has no 0.24.0-alpha.1.
- **rustls 0.24.0-dev.1 (bd9f7f59aa), gix 0.79.0 (9327b73785) and gix 0.74.1 (fbf9c39c3c): `release`, rightly.** They have
  no tag, but all three are on crates.io.

`--changelog` is a check these repositories never asked for. It refused 39 of 80 releases, and in each the changelog had
no heading for the version, or nothing under it, at the commit that set the version:

- fd 10.5.0 and bat 0.18.0 and 0.15.4 were tagged with the section still called "Unreleased", and fd 10.3.0 with a first
  line that isn't a heading.
- bat 0.21.0 and 0.19.0 renamed the section in a later commit, before the tag.
- gitoxide (16) and gix (17) had no heading for the version yet, except gitoxide 0.55.0, 0.53.0, 0.52.0 and 0.48.0,
  which had one with nothing under it.

`scope` is made for a pull request that only moves versions, which most of these release commits aren't. In the 12 it
passed, the only changes besides `CHANGELOG.md` are the version's lines in `Cargo.toml` and `Cargo.lock`. Most of
the others also change other files or dependencies, or README lines that aren't `name@X.Y.Z` pins, such as fd's
`fd_8.7.0_amd64.deb`. Two shapes could never pass in the first run, even when only versions move:

- a root package whose workspace members share its version, as in nushell: `scope` wanted only the root package's entry
  in `Cargo.lock` to move. Fixed since ([#127](https://github.com/tinkworks/release-plan/issues/127)): it passes the
  bump that `bump` writes for nushell 0.118.0. nushell's own 20 releases still don't pass, rightly: each also changes
  files that `scope` never accepts, such as the version in `default_config.nu`.
- a package below the top of the repository, as in rustls: `scope` read only the top's `Cargo.toml`, whatever `--root`
  was. It now refuses such a `--root` with exit 2 ([#128](https://github.com/tinkworks/release-plan/issues/128)).

## Found beside the replay

`bump --released 0.118.0` on nushell's 0.118.0 raised `Cargo.toml` and one entry in `Cargo.lock`, and left the 45 other
crates that share the version at 0.118.0 there. On a two-crate workspace of the same shape, `cargo metadata --locked` then
failed: the lockfile no longer fit. Fixed since ([#126](https://github.com/tinkworks/release-plan/issues/126)): in the
second run all 46 entries moved to 0.118.1, and `cargo metadata --locked` passed.

`push --per-crate`, added since, was tried on gitoxide at the 20 commits that set `gix`'s version, with
`--crate-tag-format '{name}/v{version}'` and only the tags older than each commit. It said `release` for 956 versions of
its crates, and gitoxide has a tag for every one. 76 more versions were tagged together with those `gix` releases and
not named: each was raised in another commit, which a push of its own would have judged.

## Would it fit?

- **fd, bat and rustls:** yes, with `--root` and `--tag-format` for rustls.
- **gitoxide:** yes, with `--per-crate`: it releases dozens of crates together. Without it, one crate at a time.
  `--changelog` with `--per-crate` came after these runs and wasn't tried on it
  ([#119](https://github.com/tinkworks/release-plan/issues/119)).
- **nushell:** `tag` and `pr` fit. `push` doesn't while the version is raised ahead of a release. Since then there is
  `--raised-ahead` for that ([#129](https://github.com/tinkworks/release-plan/issues/129)); nushell wasn't replayed with it.

## Run it again

[`scripts/replay.sh`](../scripts/replay.sh) prints one line for each release, from a full clone and into a new directory.
Later releases move the window of 20. `scope` now refuses a `--root` below the top of the repository
([#128](https://github.com/tinkworks/release-plan/issues/128)), so it is an error for rustls and gix.

```bash
cargo build --release
export RELEASE_PLAN=$PWD/target/release/release-plan
git clone --bare https://github.com/sharkdp/fd /tmp/fd.git
scripts/replay.sh /tmp/fd.git . 'v{version}' /tmp/fd-replay 20 CHANGELOG.md
```

The others: bat as fd; rustls `rustls 'v/{version}'`; gitoxide `. 'v{version}'` and `gix 'gix/v{version}'`, both with
`CHANGELOG.md`; nushell `. '{version}'`.
