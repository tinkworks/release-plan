//! Runs the built binary on throwaway git repositories.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(root: &Path, args: &[&str]) {
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"];
    assert!(Command::new("git").args(id).args(args).current_dir(root).status().expect("git").success(), "{args:?}");
}

fn release_plan(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_release-plan")).arg("-C").arg(root).args(args).output().expect("run release-plan");
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
}

fn set_version(root: &Path, version: &str) {
    std::fs::write(root.join("Cargo.toml"), format!("[package]\nversion = \"{version}\"\n")).expect("write");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", version]);
}

/// Two commits: 1.0.0, tagged, then 1.1.0.
fn repo(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    git(&root, &["init", "-q"]);
    set_version(&root, "1.0.0");
    git(&root, &["tag", "v1.0.0"]);
    set_version(&root, "1.1.0");
    root
}

#[test]
fn a_push_is_decided_from_the_history_and_the_tags() {
    let root = repo("push");
    let want = "mode=release\nwhy=the version went from 1.0.0 to 1.1.0\nversion=1.1.0\ntag=v1.1.0\nprerelease=false\n";
    assert_eq!(release_plan(&root, &["push", "--before", "HEAD^"]), (Some(0), want.into()));
    // 1.1.0 was never released: the next push doesn't retry it, and says so.
    let unreleased = "why=the version is still 1.1.0, and there is no v1.1.0 tag here";
    let why = || release_plan(&root, &["push", "--before", "HEAD"]).1.lines().nth(1).map(str::to_owned);
    assert!(release_plan(&root, &["push", "--before", "HEAD"]).1.starts_with("mode=skip\n"));
    assert_eq!(why().as_deref(), Some(unreleased));
    git(&root, &["tag", "v1.1.0"]);
    assert_eq!(why().as_deref(), Some("why=the version is still 1.1.0"));
    assert!(release_plan(&root, &["push", "--before", "HEAD^"]).1.starts_with("mode=skip\n"));
    assert!(release_plan(&root, &["push", "--before", &"0".repeat(40)]).1.starts_with("mode=skip\n"));
    for missing in ["no-such-commit", ""] {
        assert_eq!(release_plan(&root, &["push", "--before", missing]), (Some(2), String::new()), "{missing:?}");
    }
}

#[test]
fn regression_129_a_version_raised_ahead_is_no_release() {
    let root = repo("raised-ahead");
    set_version(&root, "1.1.1");
    let first = |args: &[&str]| {
        let (code, out) = release_plan(&root, args);
        (code, out.lines().take(2).collect::<Vec<_>>().join(" "))
    };
    let push = ["push", "--raised-ahead", "--before", "HEAD^"];
    let pr = ["pr", "--raised-ahead", "--branch", "next", "--base", "HEAD^"];
    // 1.1.0 isn't out: 1.1.1 is a release that follows one that failed.
    assert_eq!(first(&push), (Some(0), "mode=release why=the version went from 1.1.0 to 1.1.1".into()));
    assert!(first(&pr).1.starts_with("mode=dry-run why=merging this releases"));
    git(&root, &["tag", "v1.1.0", "HEAD^"]);
    assert_eq!(first(&push), (Some(0), "mode=skip why=1.1.1 opens the next version: v1.1.0 is out".into()));
    assert!(first(&pr).1.starts_with("mode=skip "), "{:?}", first(&pr));
    assert!(first(&["push", "--before", "HEAD^"]).1.starts_with("mode=release "), "only when asked");
    // The release itself is another raise.
    set_version(&root, "1.2.0");
    assert_eq!(first(&push), (Some(0), "mode=release why=the version went from 1.1.1 to 1.2.0".into()));
    for other in ["--untagged", "--per-crate"] {
        assert_eq!(release_plan(&root, &["push", "--raised-ahead", other, "--before", "HEAD^"]).0, Some(2), "{other}");
    }
}

#[test]
fn untagged_releases_what_no_push_raised() {
    let root = repo("untagged");
    git(&root, &["tag", "v-next"]);
    let first = |args: &[&str]| {
        let (code, out) = release_plan(&root, args);
        (code, out.lines().take(2).collect::<Vec<_>>().join(" "))
    };
    let push = ["push", "--untagged", "--before", "HEAD"];
    let pr = ["pr", "--untagged", "--branch", "fix", "--base", "HEAD"];
    assert_eq!(first(&push), (Some(0), "mode=release why=1.1.0 has no tag yet".into()));
    assert_eq!(first(&pr), (Some(0), "mode=dry-run why=merging this releases: 1.1.0 has no tag yet".into()));
    git(&root, &["tag", "v1.1.0"]);
    assert_eq!(first(&push), (Some(0), "mode=skip why=the version is still 1.1.0".into()));
    assert_eq!(first(&pr).1.split(' ').next(), Some("mode=skip"));
    // The push that lowers it fails, and so does every one after it until it is above all that is out. As text, v1.9.0
    // comes after v1.10.0, and with this setting git prints several tags to a line.
    git(&root, &["config", "column.ui", "always"]);
    git(&root, &["tag", "v1.9.0"]);
    git(&root, &["tag", "v1.10.0"]);
    set_version(&root, "1.9.4");
    set_version(&root, "1.9.5");
    assert_eq!(first(&["push", "--untagged", "--before", "HEAD^"]), (Some(2), String::new()));
    assert_eq!(first(&push), (Some(2), String::new()));
    assert_eq!(first(&pr), (Some(2), String::new()));
    // Without every tag it can't tell, even while the version stays the same.
    let shallow = root.with_file_name("untagged-shallow");
    let _ = std::fs::remove_dir_all(&shallow);
    git(&root, &["clone", "-q", "--depth=2", &format!("file://{}", root.display()), shallow.to_str().expect("UTF-8")]);
    for args in [push.as_slice(), pr.as_slice()] {
        assert_eq!(release_plan(&shallow, args), (Some(2), String::new()), "{args:?}");
    }
    assert_eq!(release_plan(&shallow, &["pr", "--branch", "fix", "--base", "HEAD"]).0, Some(0));
}

#[test]
fn the_root_can_be_below_the_top_of_the_repository() {
    let top = repo("below");
    let root = top.join("tool");
    std::fs::create_dir(&root).expect("mkdir");
    set_version(&root, "0.1.0");
    set_version(&root, "0.2.0");
    let (code, out) = release_plan(&root, &["push", "--before", "HEAD^"]);
    assert_eq!((code, out.lines().nth(1)), (Some(0), Some("why=the version went from 0.1.0 to 0.2.0")));
    std::fs::write(root.join("build.sh"), "true\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "build"]);
    for (path, want) in [("tool/build.sh", Some("mode=dry-run")), ("tool/Cargo.toml", Some("mode=skip")), ("build.sh", None)] {
        let (code, out) = release_plan(&root, &["pr", "--branch", "fix", "--base", "HEAD^", "--build-path", path]);
        assert_eq!((code, out.lines().next()), (Some(if want.is_some() { 0 } else { 2 }), want), "{path}");
    }
}

#[test]
fn a_version_is_the_first_only_if_the_manifest_before_had_none() {
    let root = repo("first");
    let commit = |manifest: Option<&str>| {
        let path = root.join("Cargo.toml");
        match manifest {
            Some(text) => std::fs::write(path, text).expect("write"),
            None => std::fs::remove_file(path).expect("remove"),
        }
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", "manifest"]);
    };
    let first = "mode=release\nwhy=1.2.0 is the first version\n";
    for (before, want) in [
        (None, Some(first)),
        (Some("[workspace]\nmembers = []\n"), Some(first)),
        (Some("<<<<<<< HEAD\n[package]\nversion = \"1.2.0\"\n"), None),
        (Some("[package]\nversion = \"1.2\"\n"), None),
        (Some("[package]\nversion.workspace = true\n"), None),
    ] {
        commit(before);
        set_version(&root, "1.2.0");
        for args in [&["push", "--before", "HEAD^"][..], &["pr", "--branch", "fix", "--base", "HEAD^"]] {
            let (code, out) = release_plan(&root, args);
            match want {
                Some(_) if args[0] == "pr" => assert!(out.starts_with("mode=dry-run\n"), "{before:?}: {out}"),
                Some(want) => assert!(out.starts_with(want), "{before:?}: {out}"),
                None => assert_eq!((code, out), (Some(2), String::new()), "{before:?}"),
            }
        }
    }
    // The last one above can't be read. Once 1.2.0 is out that no longer matters.
    git(&root, &["tag", "v1.2.0"]);
    for args in [&["push", "--before", "HEAD^"][..], &["pr", "--branch", "fix", "--base", "HEAD^"]] {
        let (code, out) = release_plan(&root, args);
        assert_eq!((code, out.lines().next()), (Some(0), Some("mode=skip")), "{args:?}");
    }
}

#[test]
fn a_manual_run_needs_no_history() {
    let root = repo("manual");
    let want = "mode=dry-run\nwhy=started by hand\nversion=1.1.0\ntag=v1.1.0\nprerelease=false\n";
    assert_eq!(release_plan(&root, &["manual"]), (Some(0), want.into()));
    git(&root, &["tag", "v1.1.0"]);
    assert_eq!(release_plan(&root, &["manual"]), (Some(0), want.into()), "a version that is out can be rehearsed");
    // A `.git` that leads nowhere, or git would find this repository above the scratch one.
    std::fs::remove_dir_all(root.join(".git")).expect("remove");
    std::fs::write(root.join(".git"), "gitdir: nowhere\n").expect("write");
    assert_eq!(release_plan(&root, &["manual"]), (Some(0), want.into()));
    std::fs::remove_file(root.join("Cargo.toml")).expect("remove");
    assert_eq!(release_plan(&root, &["manual"]), (Some(2), String::new()), "no version");
}

#[test]
fn a_shallow_clone_cannot_decide_a_push() {
    let root = repo("full");
    let shallow = root.with_file_name("shallow");
    let _ = std::fs::remove_dir_all(&shallow);
    git(&root, &["clone", "-q", "--depth=1", &format!("file://{}", root.display()), shallow.to_str().expect("UTF-8")]);
    assert_eq!(release_plan(&shallow, &["push", "--before", "HEAD"]), (Some(2), String::new()));
}

#[test]
fn a_pull_request_rehearses_only_release_changes() {
    let root = repo("pr");
    std::fs::create_dir(root.join("ci")).expect("mkdir");
    std::fs::write(root.join("ci/Dockerfile"), "FROM scratch\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "build"]);
    // The version stays 1.1.0; only Cargo.toml changes.
    std::fs::write(root.join("Cargo.toml"), "[package]\nversion = \"1.1.0\"\n# touched\n").expect("write");
    git(&root, &["commit", "-qam", "touch"]);
    let mode = |branch: &str, path: &str| {
        let (code, out) = release_plan(&root, &["pr", "--branch", branch, "--base", "HEAD^", "--build-path", path]);
        assert_eq!(code, Some(0));
        out.lines().next().unwrap_or_default().to_owned()
    };
    assert_eq!(mode("release/1.1.0", "ci/"), "mode=dry-run");
    assert_eq!(mode("fix", "Cargo.toml"), "mode=dry-run");
    assert_eq!(mode("fix", "ci/"), "mode=skip");
    assert_eq!(mode("release-notes", "ci/"), "mode=skip", "the prefix ends in a slash");
    // 1.1.0 was never released, and some workflows would release it on the merge.
    let why = |root: &Path, branch: &str, path: &str| {
        let out = release_plan(root, &["pr", "--branch", branch, "--base", "HEAD^", "--build-path", path]).1;
        out.lines().nth(1).unwrap_or_default().to_owned()
    };
    let plain = [
        ("fix", "ci/", "why=the pull request doesn't touch the release build"),
        ("fix", "Cargo.toml", "why=Cargo.toml changes how releases are built"),
        ("release/1.1.0", "ci/", "why=a release pull request"),
    ];
    for (branch, path, want) in plain {
        assert_eq!(why(&root, branch, path), format!("{want}, and there is no v1.1.0 tag here"));
    }
    // A shallow clone may just lack the tag, so nothing is said there.
    let shallow = root.with_file_name("pr-unreleased-shallow");
    let _ = std::fs::remove_dir_all(&shallow);
    git(&root, &["clone", "-q", "--depth=2", &format!("file://{}", root.display()), shallow.to_str().expect("UTF-8")]);
    git(&root, &["tag", "v1.1.0"]);
    for (branch, path, want) in plain {
        assert_eq!(why(&shallow, branch, path), want, "shallow");
        assert_eq!(why(&root, branch, path), want, "tagged");
    }
}

#[test]
fn a_build_path_is_a_whole_file_or_a_directory() {
    let root = repo("build-path");
    std::fs::create_dir(root.join("ci")).expect("mkdir");
    std::fs::write(root.join("ci/Dockerfile"), "FROM scratch\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "build"]);
    let pr = |paths: &[&str]| {
        let mut args = vec!["pr", "--branch", "fix", "--base", "HEAD^"];
        args.extend(paths.iter().flat_map(|p| ["--build-path", p]));
        let (code, out) = release_plan(&root, &args);
        (code, out.lines().next().unwrap_or_default().to_owned())
    };
    let decided = |mode: &str| (Some(0), format!("mode={mode}"));
    let error = (Some(2), String::new());
    assert_eq!(pr(&["ci/"]), decided("dry-run"));
    assert_eq!(pr(&["ci/Dockerfile"]), decided("dry-run"));
    assert_eq!(pr(&["Cargo.toml"]), decided("skip"), "there, and unchanged");
    for typo in ["ci/Docker", "ci", "c/", "Cargo.toml/", "./ci/", "ci/*", "/ci/", ""] {
        assert_eq!(pr(&[typo]), error, "{typo:?}");
        assert_eq!(pr(&["ci/", typo]), error, "{typo:?} beside one that matches");
    }
    git(&root, &["mv", "ci/Dockerfile", "Dockerfile"]);
    git(&root, &["commit", "-qm", "move"]);
    assert_eq!(pr(&["ci/"]), decided("dry-run"), "a file moved out of a build path changes it");
    git(&root, &["commit", "-q", "--allow-empty", "-m", "later"]);
    assert_eq!(pr(&["ci/"]), error, "gone before this pull request");
    std::fs::create_dir_all(root.join("ci")).expect("mkdir");
    std::fs::write(root.join("ci/a"), "a\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "back"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "later"]);
    assert_eq!(pr(&["ci/", "Cargo.toml"]), decided("skip"), "a directory, unchanged");
}

/// The rehearsal was skipped, as if nothing below the build path had changed.
#[test]
fn regression_138_a_build_path_covers_a_submodule_that_git_is_told_to_ignore() {
    let root = repo("build-path-submodule");
    std::fs::write(root.join(".gitmodules"), ignored_submodule("ci/dep")).expect("write");
    git(&root, &["add", ".gitmodules"]);
    move_submodule(&root, "ci/dep", "1");
    move_submodule(&root, "ci/dep", "2");
    for path in ["ci/", "ci/dep"] {
        let (code, out) = release_plan(&root, &["pr", "--branch", "fix", "--base", "HEAD^", "--build-path", path]);
        assert_eq!((code, out.lines().next()), (Some(0), Some("mode=dry-run")), "{path}");
    }
}

#[test]
fn a_pull_request_that_raises_the_version_rehearses_whatever_its_branch() {
    let root = repo("pr-raised");
    let want =
        "mode=dry-run\nwhy=merging this releases: the version went from 1.0.0 to 1.1.0\nversion=1.1.0\ntag=v1.1.0\nprerelease=false\n";
    assert_eq!(release_plan(&root, &["pr", "--branch", "fix", "--base", "HEAD^"]), (Some(0), want.into()));
    git(&root, &["tag", "v1.1.0"]);
    assert!(release_plan(&root, &["pr", "--branch", "fix", "--base", "HEAD^"]).1.starts_with("mode=skip\n"), "already tagged");
}

#[test]
fn a_pull_request_that_lowers_the_version_fails_before_the_merge() {
    let root = repo("pr-lowered");
    set_version(&root, "0.9.0");
    assert_eq!(release_plan(&root, &["pr", "--branch", "fix", "--base", "HEAD^"]), (Some(2), String::new()));
    git(&root, &["tag", "v0.9.0"]);
    assert!(
        release_plan(&root, &["pr", "--branch", "fix", "--base", "HEAD^"]).1.starts_with("mode=skip\n"),
        "a revert to a released version"
    );
}

#[test]
fn a_stale_branch_is_compared_with_where_it_left_main() {
    let root = repo("pr-stale");
    std::fs::create_dir(root.join("ci")).expect("mkdir");
    std::fs::write(root.join("ci/Dockerfile"), "FROM scratch\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "build"]);
    git(&root, &["branch", "base"]);
    git(&root, &["checkout", "-q", "-b", "fix", "HEAD~2"]);
    std::fs::write(root.join("fix.txt"), "fix\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "fix"]);
    let args = ["pr", "--branch", "fix", "--base", "base", "--build-path", "ci/"];
    let (code, out) = release_plan(&root, &args);
    assert_eq!((code, out.lines().next()), (Some(0), Some("mode=skip")), "main's version bump and build file aren't the branch's");
}

/// GitHub checks out the pull request merged into main's tip, which can be newer than the event's base.
#[test]
fn on_a_merge_commit_the_first_parent_is_the_base() {
    let root = repo("pr-merge-commit");
    git(&root, &["checkout", "-q", "-b", "fix", "HEAD^"]);
    std::fs::write(root.join("fix.txt"), "fix\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "fix"]);
    git(&root, &["checkout", "-q", "--detach", "HEAD^"]);
    set_version(&root, "1.2.0");
    git(&root, &["merge", "-q", "--no-ff", "-m", "merge", "fix"]);
    let first_line = |base: &str| {
        let (code, out) = release_plan(&root, &["pr", "--branch", "fix", "--base", base]);
        assert_eq!(code, Some(0));
        out.lines().next().unwrap_or_default().to_owned()
    };
    assert_eq!(first_line("HEAD^1"), "mode=skip", "main raised the version, not the pull request");
    assert_eq!(first_line("v1.0.0"), "mode=dry-run", "an older base blames the pull request");
}

#[test]
fn a_pull_request_needs_a_base_it_shares_with_its_history() {
    let root = repo("pr-base");
    assert_eq!(release_plan(&root, &["pr", "--branch", "fix", "--base", "no-such-commit"]), (Some(2), String::new()));
    git(&root, &["branch", "base"]);
    git(&root, &["checkout", "-q", "--orphan", "other"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "unrelated"]);
    assert_eq!(release_plan(&root, &["pr", "--branch", "fix", "--base", "base"]), (Some(2), String::new()));
}

#[test]
fn a_shallow_clone_decides_a_pull_request_only_while_the_version_is_unchanged() {
    let root = repo("pr-full");
    let shallow = root.with_file_name("pr-shallow");
    let _ = std::fs::remove_dir_all(&shallow);
    git(&root, &["clone", "-q", "--depth=2", &format!("file://{}", root.display()), shallow.to_str().expect("UTF-8")]);
    let (code, out) = release_plan(&shallow, &["pr", "--branch", "fix", "--base", "HEAD"]);
    assert_eq!((code, out.lines().next()), (Some(0), Some("mode=skip")));
    assert_eq!(release_plan(&shallow, &["pr", "--branch", "fix", "--base", "HEAD^"]), (Some(2), String::new()));
}

#[test]
fn versions_that_disagree_fail_the_check() {
    let root = repo("check");
    std::fs::create_dir(root.join("desktop")).expect("mkdir");
    std::fs::write(root.join("desktop/Cargo.toml"), "[package]\nversion = \"1.0.0\"\n").expect("write");
    assert_eq!(release_plan(&root, &["check"]), (Some(2), String::new()), "nothing to compare");
    let (code, out) = release_plan(&root, &["check", "desktop/Cargo.toml"]);
    assert_eq!((code, out.as_str()), (Some(1), "desktop/Cargo.toml has version 1.0.0, not 1.1.0\n"));
    assert_eq!(release_plan(&root, &["tag", "v1.0.0"]).0, Some(2));
    assert_eq!(release_plan(&root, &["check", "missing/Cargo.toml"]).0, Some(2));
    std::fs::write(root.join("desktop/Cargo.toml"), "[package]\nversion = \"1.1.0\"\n").expect("write");
    assert_eq!(release_plan(&root, &["check", "desktop/Cargo.toml"]), (Some(0), String::new()));
    let pinned = |pin: &str| {
        let text =
            format!("[workspace.package]\nversion = \"1.1.0\"\n[workspace.dependencies]\na = {{ path = \"a\", version = \"{pin}\" }}\n");
        std::fs::write(root.join("Cargo.toml"), text).expect("write");
        release_plan(&root, &["check"])
    };
    assert_eq!(pinned("=1.1.0"), (Some(0), String::new()));
    assert_eq!(pinned("1.1.0"), (Some(0), String::new()));
    assert_eq!(pinned("=1.0.0"), (Some(1), "Cargo.toml pins a to =1.0.0, not 1.1.0\n".into()));
}

#[test]
fn a_release_needs_the_changelog_to_have_its_entry() {
    let root = repo("changelog");
    let push = |extra: &[&str]| release_plan(&root, &[&["push", "--before", "HEAD^"], extra].concat());
    let changelog = root.join("CHANGELOG.md");
    assert_eq!(push(&[]).0, Some(0), "without the flag nothing changes");
    std::fs::write(&changelog, "# Changelog\n\n## [1.0.0]\n\n- First.\n\n## [1.1.0]\n").expect("write");
    assert_eq!(push(&["--changelog", "CHANGELOG.md"]), (Some(2), String::new()));
    std::fs::write(&changelog, "# Changelog\n\n## [1.1.0] - 2026-12-12\n\n- Second.\n").expect("write");
    let (code, out) = push(&["--changelog", "CHANGELOG.md"]);
    assert_eq!((code, out.lines().next()), (Some(0), Some("mode=release")));
    assert_eq!(release_plan(&root, &["tag", "v1.1.0", "--changelog", "CHANGELOG.md"]).0, Some(0));
    // The package's own name may come before the version.
    std::fs::write(&changelog, "## Tool 1.1.0\n- Second.\n").expect("write");
    assert_eq!(release_plan(&root, &["tag", "v1.1.0", "--changelog", "CHANGELOG.md"]), (Some(2), String::new()), "no name yet");
    let unnamed = std::fs::read_to_string(root.join("Cargo.toml")).expect("read");
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"tool\"\nversion = \"1.1.0\"\n").expect("write");
    assert_eq!(release_plan(&root, &["tag", "v1.1.0", "--changelog", "CHANGELOG.md"]).0, Some(0));
    std::fs::write(root.join("Cargo.toml"), unnamed).expect("write");
    std::fs::write(&changelog, "## 1.0.0\n- First.\n").expect("write");
    assert_eq!(release_plan(&root, &["tag", "v1.1.0", "--changelog", "CHANGELOG.md"]), (Some(2), String::new()));
    let pr = |branch: &str, base: &str| release_plan(&root, &["pr", "--branch", branch, "--base", base, "--changelog", "CHANGELOG.md"]);
    assert_eq!(pr("release/1.1.0", "HEAD^"), (Some(2), String::new()));
    assert_eq!(pr("fix", "HEAD^"), (Some(2), String::new()), "merging it would release");
    assert_eq!(
        pr("fix", "HEAD"),
        (
            Some(0),
            "mode=skip\nwhy=the pull request doesn't touch the release build, and there is no v1.1.0 tag here\nversion=1.1.0\ntag=v1.1.0\nprerelease=false\n"
                .into()
        )
    );
}

#[test]
fn a_changelog_that_cannot_be_read_is_an_error_even_when_the_event_skips() {
    let root = repo("changelog-missing");
    let args = ["push", "--before", "HEAD", "--changelog", "CHANGELOG.md"];
    assert_eq!(release_plan(&root, &args), (Some(2), String::new()), "a skip");
    assert_eq!(release_plan(&root, &["pr", "--branch", "fix", "--base", "HEAD^", "--changelog", "CHANGELOG.md"]).0, Some(2));
    assert_eq!(release_plan(&root, &["push", "--before", "HEAD"]).0, Some(0));
}

fn release_plan_with_stdin(root: &Path, args: &[&str], stdin: &str) -> (Option<i32>, String) {
    use std::io::Write as _;
    let mut child = Command::new(env!("CARGO_BIN_EXE_release-plan"))
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("run release-plan");
    child.stdin.take().expect("stdin").write_all(stdin.as_bytes()).expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
}

fn head(root: &Path, rev: &str) -> String {
    let out = Command::new("git").arg("-C").arg(root).args(["rev-parse", rev]).output().expect("git");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn pick_tags_the_newest_commit_whose_own_run_passed() {
    let root = repo("pick");
    let (tip, c) = (head(&root, "HEAD"), head(&root, "HEAD^"));
    let list = format!("{tip} 7200 failure\n{c} 3600 success\n");
    let want = format!(
        "mode=release\nwhy={} is the newest commit whose own CI run passed, 1 behind the tip\nc={c}\nversion=1.0.0\ntag=v1.0.0\nbehind=1\nhours=1\nleft-out={tip}\n",
        &c[..12]
    );
    assert_eq!(release_plan_with_stdin(&root, &["pick", "--commits", "-", "--highest", "none"], &list), (Some(0), want.clone()));
    std::fs::write(root.join("commits.txt"), &list).expect("write");
    assert_eq!(release_plan(&root, &["pick", "--commits", "commits.txt", "--highest", "0.9.0"]).1, want);
    // The version is read at C, not at the tip: 1.0.0 is tagged, so it isn't above the highest tag.
    let (code, out) = release_plan(&root, &["pick", "--commits", "commits.txt", "--highest", "v1.0.0"]);
    assert_eq!(
        (code, out.lines().take(2).collect::<Vec<_>>()),
        (Some(0), vec!["mode=refuse", "why=1.0.0 isn't above the highest tag, v1.0.0: main must carry the next version"])
    );
    let pending = format!("{tip} 7200 pending\n{c} 3600 success\n");
    assert!(release_plan_with_stdin(&root, &["pick", "--commits", "-", "--highest", "none"], &pending).1.starts_with("mode=wait\n"));
    // GitHub's own words, as `lock` reads them: not finished waits, any conclusion but success and cancelled fails.
    for status in ["queued", "in_progress", "waiting", "requested"] {
        let list = format!("{tip} 7200 {status}\n{c} 3600 success\n");
        assert!(
            release_plan_with_stdin(&root, &["pick", "--commits", "-", "--highest", "none"], &list).1.starts_with("mode=wait\n"),
            "{status}"
        );
    }
    for status in ["startup_failure", "timed_out", "action_required", "neutral", "skipped", "stale"] {
        let list = format!("{tip} 7200 {status}\n{c} 3600 success\n");
        assert_eq!(
            release_plan_with_stdin(&root, &["pick", "--commits", "-", "--highest", "none"], &list),
            (Some(0), want.clone()),
            "{status}"
        );
    }
    let cancelled = format!("{tip} 7200 cancelled\n{c} 3600 success\n");
    assert_eq!(release_plan_with_stdin(&root, &["pick", "--commits", "-", "--highest", "none"], &cancelled), (Some(0), want.clone()));
    // What can't be right is an error.
    for (list, highest) in [
        ("", "none"),
        (&*format!("{tip} 1 done\n"), "none"),
        (&*format!("{tip} 1 completed\n"), "none"),
        (&*list, "latest"),
        (&*format!("{} 1 success\n", "f".repeat(40)), "none"),
    ] {
        assert_eq!(
            release_plan_with_stdin(&root, &["pick", "--commits", "-", "--highest", highest], list),
            (Some(2), String::new()),
            "{list:?}"
        );
    }
    assert_eq!(release_plan(&root, &["pick", "--commits", "missing.txt", "--highest", "none"]).0, Some(2));
    assert_eq!(release_plan_with_stdin(&root, &["pick", "--commits", "-", "--highest", "none", "--require", "HEAD"], &list).0, Some(2));
    let (code, out) = release_plan_with_stdin(&root, &["pick", "--commits", "-", "--highest", "none", "--require", &tip], &list);
    assert_eq!((code, out.lines().next()), (Some(0), Some("mode=refuse")), "the fix isn't in C");
}

#[test]
fn lock_decides_from_flags() {
    let root = repo("lock");
    let lock = |args: &[&str]| release_plan(&root, &[&["lock", "--run", "7"], args].concat());
    assert_eq!(lock(&["--owner", "none"]), (Some(0), "action=continue\nwhy=no release holds the lock\n".into()));
    assert_eq!(lock(&["--owner", "7"]).1.lines().next(), Some("action=continue"));
    assert_eq!(lock(&["--owner", "unknown"]).1.lines().next(), Some("action=refuse"));
    let other = |status: &str, tag_run: &str, past: &str| {
        lock(&["--owner", "3", "--owner-status", status, "--tag-run", tag_run, "--main-past", past]).1.lines().next().map(str::to_owned)
    };
    assert_eq!(other("running", "3", "true").as_deref(), Some("action=refuse"));
    assert_eq!(other("cancelled", "none", "false").as_deref(), Some("action=delete"));
    assert_eq!(other("cancelled", "3", "true").as_deref(), Some("action=rerun-failed"));
    assert_eq!(other("success", "3", "false").as_deref(), Some("action=rerun-bump"));
    assert_eq!(other("success", "3", "true").as_deref(), Some("action=delete"));
    // The tag names another run, or none: a person finishes it, unless main is past another run's.
    for status in ["success", "failure"] {
        assert_eq!(other(status, "5", "false").as_deref(), Some("action=refuse"), "{status}");
        assert_eq!(other(status, "5", "true").as_deref(), Some("action=delete"), "{status}");
        assert_eq!(other(status, "unknown", "true").as_deref(), Some("action=refuse"), "{status}");
    }
    // `--held` compares with main's version in Cargo.toml, 1.1.0.
    for (held, want) in [("1.0.0", "action=delete"), ("1.1.0", "action=rerun-bump")] {
        let (code, out) = lock(&["--owner", "3", "--owner-status", "success", "--tag-run", "3", "--held", held]);
        assert_eq!((code, out.lines().next()), (Some(0), Some(want)), "{held}");
    }
    // A fact the case needs, missing or wrong, is an error.
    assert_eq!(lock(&["--owner", "3", "--owner-status", "success", "--tag-run", "3"]), (Some(2), String::new()));
    assert_eq!(lock(&["--owner", "3", "--owner-status", "success"]), (Some(2), String::new()));
    assert_eq!(lock(&["--owner", "3"]), (Some(2), String::new()));
    assert_eq!(lock(&["--owner", "someone"]).0, Some(2));
    assert_eq!(lock(&["--owner", "3", "--owner-status", "done"]).0, Some(2));
    for bad in ["true", "", "-1", "run 3"] {
        assert_eq!(lock(&["--owner", "3", "--owner-status", "success", "--tag-run", bad, "--main-past", "true"]).0, Some(2), "{bad:?}");
    }
    assert_eq!(lock(&["--owner", "3", "--owner-status", "success", "--tagged", "true", "--main-past", "true"]).0, Some(2), "gone");
    // Every status and conclusion GitHub gives a run: not finished, or finished other than with success.
    for status in ["queued", "in_progress", "waiting", "requested", "pending"] {
        assert_eq!(other(status, "3", "true").as_deref(), Some("action=refuse"), "{status}");
    }
    for status in ["timed_out", "startup_failure", "neutral", "skipped", "stale", "action_required"] {
        assert_eq!(other(status, "none", "false").as_deref(), Some("action=delete"), "{status}");
        assert_eq!(other(status, "3", "true").as_deref(), Some("action=rerun-failed"), "{status}");
    }
    let (code, out) = lock(&["--owner", "3", "--owner-status", "unknown", "--tag-run", "3", "--main-past", "true"]);
    assert_eq!((code, out.lines().next()), (Some(0), Some("action=refuse")), "an owner that can't be read");
}

const MANIFEST: &str =
    "[package]\nname = \"my-tool\"\nversion = \"{}\"\nedition = \"2024\"\n\n[dependencies]\nclap = { version = \"4\" }\n";
const LOCK: &str = "version = 4\n\n[[package]]\nname = \"clap\"\nversion = \"4.5.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"my-tool\"\nversion = \"{}\"\ndependencies = [\n \"clap\",\n]\n";
const README: &str = "# my-tool\n\n    cargo binstall my-tool@{}\n\nAnswers in under a second.\n";

fn tool(name: &str, version: &str, pin: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    git(&root, &["init", "-q"]);
    for (path, text) in [
        ("Cargo.toml", MANIFEST.replace("{}", version)),
        ("Cargo.lock", LOCK.replace("{}", version)),
        ("README.md", README.replace("{}", pin)),
    ] {
        std::fs::write(root.join(path), text).expect("write");
    }
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    root
}

#[test]
fn bump_writes_the_next_version_and_scope_passes_it() {
    let root = tool("bump", "0.4.0", "0.3.0");
    assert_eq!(
        release_plan(&root, &["bump", "--released", "0.4.0"]),
        (Some(0), "version=0.4.1\nchanged=Cargo.toml Cargo.lock README.md\n".into())
    );
    let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("read");
    assert_eq!(read("Cargo.toml"), MANIFEST.replace("{}", "0.4.1"));
    assert_eq!(read("Cargo.lock"), LOCK.replace("{}", "0.4.1"));
    assert_eq!(read("README.md"), README.replace("{}", "0.4.0"));
    // Again: nothing more to do.
    assert_eq!(release_plan(&root, &["bump", "--released", "0.4.0"]), (Some(0), "version=0.4.1\nchanged=\n".into()));
    git(&root, &["commit", "-qam", "bump"]);
    assert_eq!(
        release_plan(&root, &["scope", "--base", "HEAD^", "--head", "HEAD"]),
        (Some(0), "only=true\nwhy=only versions move\n".into())
    );
    std::fs::write(root.join("src/main.rs"), "fn main() { evil() }\n").expect("write");
    git(&root, &["commit", "-qam", "more"]);
    let want = "only=false\nwhy=src/main.rs: a change that isn't a version\n";
    assert_eq!(release_plan(&root, &["scope", "--base", "HEAD~2", "--head", "HEAD"]), (Some(0), want.into()));
    assert_eq!(
        release_plan(&root, &["scope", "--base", "HEAD", "--head", "HEAD"]),
        (Some(0), "only=false\nwhy=it changes nothing\n".into())
    );
    assert_eq!(release_plan(&root, &["scope", "--base", "no-such-commit", "--head", "HEAD"]), (Some(2), String::new()));
}

#[test]
fn bump_keeps_a_version_main_raised_and_refuses_what_it_cant_write() {
    let root = tool("bump-raised", "0.5.0", "0.3.0");
    assert_eq!(release_plan(&root, &["bump", "--released", "0.4.0"]), (Some(0), "version=0.5.0\nchanged=README.md\n".into()));
    assert_eq!(release_plan(&root, &["bump", "--released", "0.4.0-rc.1"]), (Some(2), String::new()));
    // A version that isn't on a line of its own is left as it is, and nothing is written.
    std::fs::write(root.join("Cargo.toml"), "package = { name = \"my-tool\", version = \"0.5.0\" }\n").expect("write");
    let readme = std::fs::read_to_string(root.join("README.md")).expect("read");
    assert_eq!(release_plan(&root, &["bump", "--released", "0.5.0"]), (Some(2), String::new()));
    assert_eq!(std::fs::read_to_string(root.join("README.md")).expect("read"), readme);
}

/// An older release's bump, written after a newer one's merged: tinkworks/release-plan#48.
#[test]
fn bump_never_lowers_a_readme_pin() {
    let root = tool("bump-pins", "0.5.1", "0.5.0");
    assert_eq!(release_plan(&root, &["bump", "--released", "0.4.0"]), (Some(0), "version=0.5.1\nchanged=\n".into()));
    assert_eq!(std::fs::read_to_string(root.join("README.md")).expect("read"), README.replace("{}", "0.5.0"));
}

/// A virtual workspace (no root [package]) with internal `=X.Y.Z` pins and several own Cargo.lock entries:
/// tinkworks/release-plan#74.
#[test]
fn bump_moves_a_virtual_workspace_and_its_internal_pins() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("workspace-bump");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    git(&root, &["init", "-q"]);
    let manifest = "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\", \"apps/cli\"]\n\n[workspace.package]\nversion = \"0.2.0\"\nedition = \"2024\"\n\n[workspace.dependencies]\nws-core = { path = \"crates/ws-core\", version = \"=0.2.0\" }\nserde = { version = \"1\", default-features = false }\n";
    let lock = "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"ws-core\"\nversion = \"0.2.0\"\n\n[[package]]\nname = \"ws-cli\"\nversion = \"0.2.0\"\n";
    let readme = "# ws\n\n    cargo binstall ws-cli@0.1.0\n";
    let member = |name: &str| format!("[package]\nname = \"{name}\"\nversion.workspace = true\n");
    for (path, text) in [
        ("Cargo.toml", manifest),
        ("Cargo.lock", lock),
        ("README.md", readme),
        ("crates/ws-core/Cargo.toml", &member("ws-core")),
        ("apps/cli/Cargo.toml", &member("ws-cli")),
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "initial"]);
    assert_eq!(release_plan(&root, &["check"]).0, Some(0), "pins agree before the bump");
    assert_eq!(
        release_plan(&root, &["bump", "--released", "0.2.0"]),
        (Some(0), "version=0.2.1\nchanged=Cargo.toml Cargo.lock README.md\n".into())
    );
    let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("read");
    assert_eq!(read("Cargo.toml"), manifest.replace("0.2.0", "0.2.1"));
    assert_eq!(read("Cargo.lock"), lock.replace("version = \"0.2.0\"", "version = \"0.2.1\""));
    assert_eq!(read("README.md"), readme.replace("ws-cli@0.1.0", "ws-cli@0.2.0"), "README pins rise to the release");
    git(&root, &["commit", "-qam", "bump"]);
    assert_eq!(
        release_plan(&root, &["scope", "--base", "HEAD^", "--head", "HEAD"]),
        (Some(0), "only=true\nwhy=only versions move\n".into())
    );
    assert_eq!(release_plan(&root, &["check"]).0, Some(0), "pins agree after the bump");
}

/// A root package `a` that takes the workspace's 0.1.0, as `b` does; `c` has the same number written out, `d` another.
/// `Cargo.lock` is as Cargo writes it, with the versions of `a`, `b` and `c` given.
const SHARED_MANIFEST: &str = "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"0.1.0\"\n\n[package]\nname = \"a\"\nversion.workspace = true\nedition = \"2021\"\n\n[dependencies]\nb = { path = \"crates/b\" }\n";

fn shared_lock(a: &str, b: &str, c: &str) -> String {
    format!(
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"a\"\nversion = \"{a}\"\ndependencies = [\n \"b\",\n]\n\n[[package]]\nname = \"b\"\nversion = \"{b}\"\n\n[[package]]\nname = \"c\"\nversion = \"{c}\"\n\n[[package]]\nname = \"d\"\nversion = \"0.7.0\"\n"
    )
}

fn shared_workspace(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    let mut files = vec![
        ("Cargo.toml".to_owned(), SHARED_MANIFEST.to_owned()),
        ("Cargo.lock".to_owned(), shared_lock("0.1.0", "0.1.0", "0.1.0")),
        ("src/lib.rs".to_owned(), String::new()),
    ];
    for (member, version) in [("b", "version.workspace = true"), ("c", "version = \"0.1.0\""), ("d", "version = \"0.7.0\"")] {
        files.push((format!("crates/{member}/Cargo.toml"), format!("[package]\nname = \"{member}\"\n{version}\nedition = \"2021\"\n")));
        files.push((format!("crates/{member}/src/lib.rs"), String::new()));
    }
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    root
}

#[test]
fn regression_126_bump_moves_the_members_that_share_the_root_packages_version() {
    let root = shared_workspace("shared-bump");
    let locked = || {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let args = ["metadata", "--locked", "--offline", "--format-version", "1"];
        let out = Command::new(cargo).args(args).current_dir(&root).output().expect("run cargo");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    locked();
    let bump = ["bump", "--released", "0.1.0"];
    assert_eq!(release_plan(&root, &bump), (Some(0), "version=0.1.1\nchanged=Cargo.toml Cargo.lock\n".into()));
    let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("read");
    assert_eq!(read("Cargo.toml"), SHARED_MANIFEST.replace("0.1.0", "0.1.1"));
    // `c` has the same number, but its own: the bump doesn't touch its manifest, so its entry has to stay.
    assert_eq!(read("Cargo.lock"), shared_lock("0.1.1", "0.1.1", "0.1.0"));
    locked();
    assert_eq!(release_plan(&root, &bump), (Some(0), "version=0.1.1\nchanged=\n".into()), "again: nothing more to do");
    // What a bump before #126 left behind is made good.
    std::fs::write(root.join("Cargo.lock"), shared_lock("0.1.1", "0.1.0", "0.1.0")).expect("write");
    assert_eq!(release_plan(&root, &bump), (Some(0), "version=0.1.1\nchanged=Cargo.lock\n".into()));
    locked();
    // A member that can't be read: nothing is written.
    std::fs::write(root.join("crates/b/Cargo.toml"), "[package\n").expect("write");
    assert_eq!(release_plan(&root, &["bump", "--released", "0.1.1"]), (Some(2), String::new()));
    assert_eq!(read("Cargo.toml"), SHARED_MANIFEST.replace("0.1.0", "0.1.1"));
}

#[test]
fn regression_127_scope_passes_exactly_the_bump_of_a_shared_version() {
    let root = shared_workspace("shared-scope");
    git(&root, &["tag", "base"]);
    let manifest = SHARED_MANIFEST.replace("0.1.0", "0.1.1");
    // The answer to one commit on the base with these files.
    let scope = |files: &[(&str, &str)]| {
        git(&root, &["reset", "-q", "--hard", "base"]);
        for (path, text) in files {
            std::fs::write(root.join(path), text).expect("write");
        }
        git(&root, &["commit", "-qam", "change"]);
        let (code, out) = release_plan(&root, &["scope", "--base", "base", "--head", "HEAD"]);
        assert_eq!(code, Some(0));
        out
    };
    let bump = |lock: &str| scope(&[("Cargo.toml", &manifest), ("Cargo.lock", lock)]);
    assert_eq!(bump(&shared_lock("0.1.1", "0.1.1", "0.1.0")), "only=true\nwhy=only versions move\n");
    let refused = "only=false\nwhy=Cargo.lock: not what a bump to 0.1.1 writes\n";
    for (a, b, c, why) in [
        ("0.1.1", "0.1.0", "0.1.0", "`b` left behind, as `bump` did before #126"),
        ("0.1.0", "0.1.1", "0.1.0", "the root package left behind"),
        ("0.1.1", "0.1.1", "0.1.1", "`c` has a version of its own"),
        ("0.1.2", "0.1.2", "0.1.0", "not the version in Cargo.toml"),
    ] {
        assert_eq!(bump(&shared_lock(a, b, c)), refused, "{why}");
    }
    assert_eq!(bump(&shared_lock("0.1.1", "0.1.1", "0.1.0").replace("0.7.0", "0.7.1")), refused, "another crate's version");
    assert_eq!(scope(&[("Cargo.toml", &manifest)]), refused, "Cargo.lock left as it was");
    // A member's manifest is never part of a bump, whatever it says.
    let own = "[package]\nname = \"c\"\nversion = \"0.1.1\"\nedition = \"2021\"\n";
    let out = scope(&[("Cargo.toml", &manifest), ("Cargo.lock", &shared_lock("0.1.1", "0.1.1", "0.1.1")), ("crates/c/Cargo.toml", own)]);
    assert!(out.starts_with("only=false\n"), "{out}");
    // Members that can't be told are never a pass.
    let glob = manifest.replace("crates/*", "crates/**");
    git(&root, &["reset", "-q", "--hard", "base"]);
    std::fs::write(root.join("Cargo.toml"), SHARED_MANIFEST.replace("crates/*", "crates/**")).expect("write");
    git(&root, &["commit", "-qam", "another base"]);
    git(&root, &["tag", "-f", "base"]);
    let out = scope(&[("Cargo.toml", &glob), ("Cargo.lock", &shared_lock("0.1.1", "0.1.1", "0.1.0"))]);
    assert!(out.starts_with("only=false\nwhy=can't tell which crates share the version: "), "{out}");
}

/// A virtual workspace at `version`: `a` takes it, `b` has `own` written out. `Cargo.lock` is as Cargo writes it, with
/// the versions of `a` and `b` given.
const VIRTUAL_MANIFEST: &str = "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"{}\"\n";

fn virtual_lock(a: &str, b: &str) -> String {
    format!(
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"a\"\nversion = \"{a}\"\n\n[[package]]\nname = \"b\"\nversion = \"{b}\"\n"
    )
}

fn virtual_workspace(name: &str, own: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    let member = |name: &str, version: &str| format!("[package]\nname = \"{name}\"\n{version}\nedition = \"2021\"\n");
    for (path, text) in [
        ("Cargo.toml", VIRTUAL_MANIFEST.replace("{}", "0.1.0")),
        ("Cargo.lock", virtual_lock("0.1.0", own)),
        ("crates/a/Cargo.toml", member("a", "version.workspace = true")),
        ("crates/a/src/lib.rs", String::new()),
        ("crates/b/Cargo.toml", member("b", &format!("version = \"{own}\""))),
        ("crates/b/src/lib.rs", String::new()),
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    git(&root, &["tag", "base"]);
    root
}

#[test]
fn regression_137_bump_leaves_a_virtual_workspaces_members_with_their_own_version() {
    // Below the workspace's version, the same number, and above it.
    for own in ["0.0.9", "0.1.0", "0.7.0"] {
        let root = virtual_workspace(&format!("virtual-bump-{own}"), own);
        let bump = ["bump", "--released", "0.1.0"];
        assert_eq!(release_plan(&root, &bump), (Some(0), "version=0.1.1\nchanged=Cargo.toml Cargo.lock\n".into()), "{own}");
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("read");
        assert_eq!(read("Cargo.toml"), VIRTUAL_MANIFEST.replace("{}", "0.1.1"));
        assert_eq!(read("Cargo.lock"), virtual_lock("0.1.1", own));
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let args = ["metadata", "--locked", "--offline", "--format-version", "1"];
        let out = Command::new(cargo).args(args).current_dir(&root).output().expect("run cargo");
        assert!(out.status.success(), "{own}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(release_plan(&root, &bump), (Some(0), "version=0.1.1\nchanged=\n".into()), "again: nothing more to do");
        git(&root, &["commit", "-qam", "bump"]);
        assert_eq!(
            release_plan(&root, &["scope", "--base", "HEAD^", "--head", "HEAD"]),
            (Some(0), "only=true\nwhy=only versions move\n".into()),
            "{own}"
        );
        // A member that can't be read: nothing is written.
        std::fs::write(root.join("crates/b/Cargo.toml"), "[package\n").expect("write");
        assert_eq!(release_plan(&root, &["bump", "--released", "0.1.1"]), (Some(2), String::new()));
        assert_eq!(read("Cargo.toml"), VIRTUAL_MANIFEST.replace("{}", "0.1.1"));
    }
}

#[test]
fn regression_137_scope_passes_exactly_the_bump_of_a_virtual_workspace() {
    let root = virtual_workspace("virtual-scope", "0.0.9");
    // The answer to one commit on the base with these versions of the workspace, and of `a` and `b` in `Cargo.lock`.
    let scope = |version: &str, a: &str, b: &str| {
        git(&root, &["reset", "-q", "--hard", "base"]);
        std::fs::write(root.join("Cargo.toml"), VIRTUAL_MANIFEST.replace("{}", version)).expect("write");
        std::fs::write(root.join("Cargo.lock"), virtual_lock(a, b)).expect("write");
        git(&root, &["commit", "-qam", "change"]);
        let (code, out) = release_plan(&root, &["scope", "--base", "base", "--head", "HEAD"]);
        assert_eq!(code, Some(0));
        out
    };
    assert_eq!(scope("0.1.1", "0.1.1", "0.0.9"), "only=true\nwhy=only versions move\n");
    for (a, b, why) in [
        ("0.1.1", "0.1.1", "`b` has a version of its own, and `bump` moved it before #137"),
        ("0.1.0", "0.1.1", "`a` left behind"),
        ("0.1.0", "0.0.9", "Cargo.lock left as it was"),
        ("7.0.0", "8.0.0", "not the version in Cargo.toml"),
        ("7.0.0", "0.0.9", "not the version in Cargo.toml, for `a` alone"),
    ] {
        assert_eq!(scope("0.1.1", a, b), "only=false\nwhy=Cargo.lock: not what a bump to 0.1.1 writes\n", "{why}");
    }
    // Members that can't be told are never a pass.
    git(&root, &["reset", "-q", "--hard", "base"]);
    std::fs::write(root.join("crates/b/Cargo.toml"), "[package\n").expect("write");
    git(&root, &["commit", "-qam", "another base"]);
    git(&root, &["tag", "-f", "base"]);
    let out = scope("0.1.1", "0.1.1", "0.0.9");
    assert!(out.starts_with("only=false\nwhy=can't tell which crates share the version: "), "{out}");
}

/// `a`, the root package, and `d` share the workspace's 0.1.0; the member `b` has `version`. `workspace`, `a` and `d` are
/// more lines of the root manifest's end, of `a`'s dependencies and of `d`'s manifest.
fn pinned_workspace(name: &str, version: &str, [workspace, a, d]: [&str; 3], lock: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    write(
        &root,
        "Cargo.toml",
        &format!(
            "[workspace]\nmembers = [\"b\", \"d\"]\n\n[workspace.package]\nversion = \"0.1.0\"\n\n[package]\nname = \"a\"\nversion.workspace = true\nedition = \"2021\"\n\n[dependencies]\n{a}\n{workspace}\n"
        ),
    );
    write(&root, "b/Cargo.toml", &package("b", &format!("{version}\nedition = \"2021\"")));
    write(&root, "d/Cargo.toml", &package("d", &format!("version.workspace = true\nedition = \"2021\"\n{d}")));
    write(&root, "Cargo.lock", lock);
    for lib in ["src/lib.rs", "b/src/lib.rs", "d/src/lib.rs"] {
        write(&root, lib, "");
    }
    git(&root, &["init", "-q"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "base"]);
    git(&root, &["tag", "base"]);
    root
}

/// `Cargo.lock` in the format `version = N`, or the first one without; each package with the lines of its dependencies.
fn pinned_lock(format: &str, packages: [(&str, &str); 3]) -> String {
    let packages = packages.map(|(name, dependency)| {
        let list = if dependency.is_empty() { String::new() } else { format!("dependencies = [\n \"{dependency}\",\n]\n") };
        format!("[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\n{list}")
    });
    format!("{format}{}", packages.join("\n"))
}

#[test]
fn bump_and_scope_refuse_what_cargo_would() {
    let shares = "version.workspace = true";
    let exact = "[dependencies]\nb = { path = \"../b\", version = \"=0.1.0\" }";
    let v4 = "version = 4\n\n";
    let a_on_b = pinned_lock(v4, [("a", "b"), ("b", ""), ("d", "")]);
    let d_on_b = pinned_lock(v4, [("a", ""), ("b", ""), ("d", "b")]);
    let first = pinned_lock("", [("a", "b 0.1.0"), ("b", ""), ("d", "")]);
    let root_pin = "b = { path = \"b\", version = \"=0.1.0\" }";
    let shared_pin = "\n[workspace.dependencies]\nb = { path = \"b\", version = \"0.1.0\" }";
    let own = "version = \"0.1.0\"";
    let pin = |why: &str| format!("Cargo would refuse the workspace at 0.1.1: {why}. Change the pin first");
    let member = "d/Cargo.toml wants b \"=0.1.0\", and b is 0.1.1";
    let in_root = "Cargo.toml wants b \"=0.1.0\", and b is 0.1.1";
    let moved = "Cargo.toml wants b \"0.1.1\", and b is 0.1.0";
    let listed = "Cargo.lock has b's version in a list of dependencies too, so it isn't only on its own line: move it with `cargo update --workspace`";
    let in_lock = format!("Cargo.lock: a bump to 0.1.1 can't write it: {listed}");
    let cases = [
        ("pin-of-the-root", shares, ["", root_pin, ""], &a_on_b, pin(in_root), in_root),
        ("pin-of-a-member", shares, ["", "", exact], &d_on_b, pin(member), member),
        ("pin-of-the-workspace", own, [shared_pin, "b.workspace = true", ""], &a_on_b, pin(moved), moved),
        ("first-lock-format", shares, ["", "b = { path = \"b\" }", ""], &first, listed.to_owned(), &in_lock),
    ];
    for (name, version, extra, lock, refusal, why) in cases {
        let root = pinned_workspace(name, version, extra, lock);
        let cargo = || {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let args = ["metadata", "--locked", "--offline", "--format-version", "1"];
            Command::new(cargo).args(args).current_dir(&root).output().expect("run cargo").status.success()
        };
        assert!(cargo(), "{name}: Cargo takes it before the bump");
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("read");
        let before = read("Cargo.toml");
        let (code, out, err) = release_plan_err(&root, &["bump", "--released", "0.1.0"]);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{name}: {err}");
        assert!(err.contains(&refusal), "{name}: {err}");
        assert_eq!((read("Cargo.toml"), &read("Cargo.lock")), (before.clone(), lock), "{name}: nothing is written");
        // The change by hand, which Cargo refuses: `scope` doesn't pass it either.
        write(&root, "Cargo.toml", &before.replace("version = \"0.1.0\"", "version = \"0.1.1\""));
        let own_entry = "name = \"b\"\nversion = \"0.1.0\"";
        let mut moved = lock.replace("\nversion = \"0.1.0\"", "\nversion = \"0.1.1\"");
        if version == own {
            moved = moved.replace(&own_entry.replace("0.1.0", "0.1.1"), own_entry);
        }
        write(&root, "Cargo.lock", &moved);
        assert!(!cargo(), "{name}: Cargo refuses it after a bump");
        git(&root, &["commit", "-qam", "bump"]);
        assert_eq!(
            release_plan(&root, &["scope", "--base", "base", "--head", "HEAD"]),
            (Some(0), format!("only=false\nwhy={why}\n")),
            "{name}"
        );
    }
}

/// A root package with a version of its own, beside the workspace's: `bump` leaves it, so a change that moves it is no bump.
#[test]
fn scope_refuses_a_root_version_that_bump_would_not_write() {
    let root = shared_workspace("own-root-scope");
    let manifest = |workspace: &str, package: &str| {
        let text = SHARED_MANIFEST.replace("0.1.0", workspace);
        assert_eq!(text.matches("version.workspace = true").count(), 1, "{text}");
        text.replace("version.workspace = true", &format!("version = \"{package}\""))
    };
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).expect("write");
    write("Cargo.toml", &manifest("0.1.0", "0.0.9"));
    write("Cargo.lock", &shared_lock("0.0.9", "0.1.0", "0.1.0"));
    git(&root, &["commit", "-qam", "base"]);
    git(&root, &["tag", "base"]);
    let scope = |toml: &str, b: &str| {
        git(&root, &["reset", "-q", "--hard", "base"]);
        write("Cargo.toml", toml);
        write("Cargo.lock", &shared_lock("0.0.9", b, "0.1.0"));
        git(&root, &["commit", "-qam", "change"]);
        let (code, out) = release_plan(&root, &["scope", "--base", "base", "--head", "HEAD"]);
        assert_eq!(code, Some(0));
        out
    };
    assert_eq!(scope(&manifest("0.1.1", "0.0.9"), "0.1.1"), "only=true\nwhy=only versions move\n", "what `bump` writes");
    let refused = |version: &str| format!("only=false\nwhy=Cargo.toml: not what a bump to {version} writes\n");
    assert_eq!(scope(&manifest("0.1.1", "5.0.0"), "0.1.1"), refused("0.1.1"), "both versions move");
    assert_eq!(scope(&manifest("0.1.0", "5.0.0"), "0.1.0"), refused("0.1.0"), "only the root's own moves");
}

/// ci-setup's `index.js` reads binary.json to choose which binary to download: tinkworks/release-plan#48.
#[test]
fn scope_takes_binary_json_only_as_the_copy_given() {
    let root = tool("scope-binary", "0.4.0", "0.3.0");
    let write = |text: &str, message: &str| {
        std::fs::write(root.join("binary.json"), text).expect("write");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", message]);
    };
    let scope = |extra: &[&str]| release_plan(&root, &[&["scope", "--base", "HEAD^", "--head", "HEAD"], extra].concat());
    write("{\"version\": \"0.4.0\"}\n", "the release's binary.json");
    git(&root, &["tag", "v0.4.0"]);
    assert_eq!(scope(&["--binary-json", "v0.4.0:binary.json"]), (Some(0), "only=true\nwhy=only versions move\n".into()));
    let unchecked = "only=false\nwhy=binary.json: changed, and no copy was given that it must equal\n";
    assert_eq!(scope(&[]), (Some(0), unchecked.into()));
    write("{\"version\": \"0.4.0\", \"url\": \"https://example.invalid\"}\n", "another binary");
    assert_eq!(
        scope(&["--binary-json", "v0.4.0:binary.json"]),
        (Some(0), "only=false\nwhy=binary.json: not the copy it must equal\n".into())
    );
    // A copy that can't be read is an error, even when the diff doesn't need it.
    for bad in ["v0.4.0", "v0.4.0:missing.json", "no-such-tag:binary.json"] {
        assert_eq!(scope(&["--binary-json", bad]), (Some(2), String::new()), "{bad}");
    }
    assert_eq!(scope(&["--binary-json=-p:binary.json"]), (Some(2), String::new()), "never an option for git");
}

/// Compared byte for byte: read lossily, a byte that isn't UTF-8 would equal the copy's U+FFFD (tinkworks/release-plan#49).
#[test]
fn scope_compares_binary_json_and_versions_exactly() {
    let root = tool("scope-bytes", "0.4.0", "0.3.0");
    let write = |path: &str, bytes: &[u8], message: &str| {
        std::fs::write(root.join(path), bytes).expect("write");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", message]);
    };
    let scope = |extra: &[&str]| release_plan(&root, &[&["scope", "--base", "HEAD^", "--head", "HEAD"], extra].concat());
    write("binary.json", "{\"url\": \"\u{FFFD}\"}\n".as_bytes(), "the release's binary.json");
    git(&root, &["tag", "v0.4.0"]);
    assert_eq!(scope(&["--binary-json", "v0.4.0:binary.json"]).1.lines().next(), Some("only=true"));
    write("binary.json", b"{\"url\": \"\xff\"}\n", "a byte that isn't UTF-8");
    assert_eq!(scope(&["--binary-json", "v0.4.0:binary.json"]), (Some(0), "only=false\nwhy=binary.json: not UTF-8\n".into()));
    git(&root, &["tag", "bad"]);
    assert_eq!(scope(&["--binary-json", "bad:binary.json"]), (Some(2), String::new()), "a copy that isn't UTF-8");
    write("README.md", b"# my-tool \xfe\n", "base");
    write("README.md", b"# my-tool \xff\n", "another byte");
    assert_eq!(scope(&[]), (Some(0), "only=false\nwhy=README.md: not UTF-8\n".into()));
}

#[cfg(unix)]
#[test]
fn scope_refuses_a_symlink_and_a_mode_change() {
    let root = tool("scope-modes", "0.4.0", "0.3.0");
    std::os::unix::fs::symlink("src/main.rs", root.join("CHANGELOG.md")).expect("symlink");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "link"]);
    let (code, out) = release_plan(&root, &["scope", "--base", "HEAD^", "--head", "HEAD"]);
    assert_eq!((code, out.as_str()), (Some(0), "only=false\nwhy=CHANGELOG.md: a symbolic link\n"));
    git(&root, &["update-index", "--chmod=+x", "README.md"]);
    git(&root, &["commit", "-qm", "mode"]);
    let (code, out) = release_plan(&root, &["scope", "--base", "HEAD^", "--head", "HEAD"]);
    assert_eq!((code, out.as_str()), (Some(0), "only=false\nwhy=README.md: its mode changes, 100644 to 100755\n"));
}

/// Commits `path` as a submodule at a commit of `digit`s that isn't here; git needs none of it to compare two commits.
fn move_submodule(root: &Path, path: &str, digit: &str) {
    git(root, &["update-index", "--add", "--cacheinfo", &format!("160000,{},{path}", digit.repeat(40))]);
    git(root, &["commit", "-qm", "move the submodule"]);
}

/// `.gitmodules` telling git to leave the submodule at `path` out of a diff.
fn ignored_submodule(path: &str) -> String {
    format!("[submodule \"dep\"]\n\tpath = {path}\n\turl = https://example.invalid/dep.git\n\tignore = all\n")
}

/// A pull request could move a submodule to any commit and pass as a bump, once git was told to ignore it.
#[test]
fn regression_138_scope_sees_a_submodule_that_git_is_told_to_ignore() {
    let root = tool("scope-submodule", "0.4.0", "0.3.0");
    let scope = || release_plan(&root, &["scope", "--base", "HEAD^", "--head", "HEAD"]);
    let moved = (Some(0), "only=false\nwhy=dep: mode 160000 isn't a file's\n".to_owned());
    move_submodule(&root, "dep", "1");
    let bump = |released: &str| {
        assert_eq!(release_plan(&root, &["bump", "--released", released]).0, Some(0));
        git(&root, &["add", "Cargo.toml", "Cargo.lock", "README.md"]);
    };
    bump("0.4.0");
    move_submodule(&root, "dep", "2");
    assert_eq!(scope(), moved, "not ignored");

    std::fs::write(root.join(".gitmodules"), ignored_submodule("dep")).expect("write");
    git(&root, &["add", ".gitmodules"]);
    git(&root, &["commit", "-qm", "ignore it"]);
    bump("0.4.1");
    move_submodule(&root, "dep", "3");
    assert_eq!(scope(), moved, "ignored in .gitmodules");
    bump("0.4.2");
    git(&root, &["commit", "-qm", "bump"]);
    assert_eq!(scope(), (Some(0), "only=true\nwhy=only versions move\n".into()), "a bump that leaves it where it is");

    git(&root, &["rm", "-q", "--cached", ".gitmodules"]);
    std::fs::remove_file(root.join(".gitmodules")).expect("remove");
    git(&root, &["commit", "-qm", "no .gitmodules"]);
    git(&root, &["config", "diff.ignoreSubmodules", "all"]);
    bump("0.4.3");
    move_submodule(&root, "dep", "4");
    assert_eq!(scope(), moved, "ignored in git's configuration");
}

/// It judged the top's files whatever `--root` was, and blamed `Cargo.lock` for a pure bump of the package below.
#[test]
fn regression_128_scope_refuses_a_root_below_the_top() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scope-below");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("tool")).expect("mkdir");
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"tool\"]\n").expect("write");
    for version in ["0.1.0", "0.1.1"] {
        std::fs::write(root.join("tool/Cargo.toml"), format!("[package]\nname = \"tool\"\nversion = \"{version}\"\n")).expect("write");
        std::fs::write(root.join("Cargo.lock"), format!("version = 4\n\n[[package]]\nname = \"tool\"\nversion = \"{version}\"\n"))
            .expect("write");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", version]);
    }
    let scope = ["scope", "--base", "HEAD^", "--head", "HEAD"];
    let (code, out, err) = release_plan_err(&root.join("tool"), &scope);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("only the package at the top of the repository, and --root is below it, in tool/"), "{err}");
    // At the top it still answers, and a member's own version isn't the one it judges.
    let (code, out, err) = release_plan_err(&root, &scope);
    assert!(code == Some(0) && out.starts_with("only=false\n"), "{out}{err}");
}

/// Runs the binary in `root`; returns its exit code, stdout and stderr.
fn release_plan_err(root: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_release-plan")).arg("-C").arg(root).args(args).output().expect("run release-plan");
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// changelog.sh's own end-to-end test (rust-build `apps/rb/tests/e2e.rs`), on the binary.
#[test]
fn changelog_cut_folds_fragments_in_by_kind_and_deletes_them() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("changelog-fragments");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("changelog.d")).expect("mkdir");
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).expect("write");
    let run = |args: &[&str]| release_plan_err(&root, args);
    assert_eq!(run(&["changelog", "check"]).0, Some(0), "an empty changelog.d is fine");
    assert_eq!(run(&["changelog", "section", "0.1.0"]).0, Some(2), "no CHANGELOG.md");
    write("CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- the thing\n\n## [0.1.0] - 2026-01-01\n\n- first\n");
    write("changelog.d/README.md", "not a fragment\n");
    write("changelog.d/b-retry.fixed.md", "- retry \\[no longer\\] panics\n");
    write("changelog.d/a-cache.fixed.md", "- cache\n  keeps its entries\n");
    write("changelog.d/zz-api.added.md", "- a new API\n");
    assert_eq!(run(&["changelog", "check"]), (Some(0), String::new(), String::new()));
    assert_eq!(run(&["changelog", "cut", "0.2.0", "2026-12-12"]), (Some(0), String::new(), String::new()));
    let section = "### Added\n\n- a new API\n\n### Fixed\n\n- the thing\n- cache\n  keeps its entries\n- retry \\[no longer\\] panics\n";
    assert_eq!(run(&["changelog", "section", "0.2.0"]), (Some(0), section.into(), String::new()));
    assert_eq!(run(&["changelog", "section", "0.1.0"]).1, "- first\n");
    assert_eq!(run(&["changelog", "section", "9.9.9"]), (Some(0), String::new(), String::new()), "no such version");
    let left: Vec<_> = std::fs::read_dir(root.join("changelog.d")).expect("read").map(|e| e.expect("entry").file_name()).collect();
    assert_eq!(left, ["README.md"], "the fragments are folded in and deleted");

    // Nothing left to cut, and 0.2.0 is out.
    let (code, _, err) = run(&["changelog", "cut", "0.3.0", "2026-12-13"]);
    assert!(code == Some(1) && err.contains("nothing under '## [Unreleased]'"), "{err}");
    let (code, _, err) = run(&["changelog", "cut", "0.2.0", "2026-12-13"]);
    assert!(code == Some(1) && err.contains("already has a [0.2.0] section"), "{err}");

    // A bad fragment, or anything else in the directory, fails the check and stops the cut, which then changes nothing.
    let before = std::fs::read_to_string(root.join("CHANGELOG.md")).expect("read");
    write("changelog.d/x.misc.md", "- x\n");
    write("changelog.d/y.fixed.md", "prose\n");
    std::fs::create_dir(root.join("changelog.d/sub")).expect("mkdir");
    let (code, _, err) = run(&["changelog", "check"]);
    let want = "release-plan: changelog.d/x.misc.md: name it <slug>.<kind>.md, kind one of: added changed deprecated removed fixed security\n\
                release-plan: changelog.d/y.fixed.md: write '- ' bullets (continuation lines indented), nothing else\n\
                release-plan: changelog.d/sub: only changelog.d/<slug>.<kind>.md files belong here\n";
    assert_eq!((code, err.as_str()), (Some(1), want));
    let (code, _, err) = run(&["changelog", "cut", "0.3.0", "2026-12-14"]);
    assert_eq!((code, err.as_str()), (Some(1), want));
    assert_eq!(std::fs::read_to_string(root.join("CHANGELOG.md")).expect("read"), before);
    assert!(root.join("changelog.d/x.misc.md").exists());
    std::fs::remove_dir_all(root.join("changelog.d")).expect("rm");
    assert_eq!(run(&["changelog", "check"]), (Some(0), String::new(), String::new()), "CHANGELOG.md alone is checked");
    std::fs::remove_file(root.join("CHANGELOG.md")).expect("rm");
    let (code, _, err) = run(&["changelog", "check"]);
    assert!(code == Some(2) && err.contains("no changelog.d/ or CHANGELOG.md"), "nothing to check: {err}");
}

/// #103: `changelog check`, on every pull request, refuses the Unreleased heading `cut` would refuse after the tag.
#[test]
fn regression_103_changelog_check_refuses_what_cut_refuses_in_unreleased() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("changelog-check-unreleased");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("changelog.d")).expect("mkdir");
    let write = |path: &str, text: &str| std::fs::write(root.join(path), text).expect("write");
    let run = |args: &[&str]| release_plan_err(&root, args);
    write("changelog.d/a.fixed.md", "- a fix\n");
    write("CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n\n### Notes for users\n\n- pgmig moved\n\n## [0.2.1] - 2026-12-01\n\n- old\n");
    let (code, _, cut) = run(&["changelog", "cut", "0.2.2", "2026-12-21"]);
    assert_eq!(code, Some(1), "{cut}");
    assert_eq!(run(&["changelog", "check"]), (Some(1), String::new(), cut.clone()), "the same refusal, before the tag");
    assert_eq!(cut, "release-plan: unknown heading under Unreleased: \"### Notes for users\"\n");
    write("CHANGELOG.md", "# Changelog\n\n## [0.2.1] - 2026-12-01\n\n- old\n");
    let (code, _, err) = run(&["changelog", "check"]);
    assert_eq!((code, err.as_str()), (Some(1), "release-plan: CHANGELOG.md has no '## [Unreleased]' heading\n"));
    write("CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n\n### Changed \n\n- pgmig moved\n");
    assert_eq!(run(&["changelog", "check"]), (Some(0), String::new(), String::new()), "a trailing space is no other heading");
    // A repository with only CHANGELOG.md (pgmem's shape) gets the same refusal, not "no changelog.d/".
    std::fs::remove_dir_all(root.join("changelog.d")).expect("rm");
    write("CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n\n### License\n\n- FSL\n\n## [0.2.1] - 2026-12-01\n\n- old\n");
    let (code, _, cut) = run(&["changelog", "cut", "0.2.2", "2026-12-21"]);
    assert_eq!((code, cut.as_str()), (Some(1), "release-plan: unknown heading under Unreleased: \"### License\"\n"));
    assert_eq!(run(&["changelog", "check"]), (Some(1), String::new(), cut), "without changelog.d/ too");
    std::fs::remove_dir_all(&root).expect("rm");
}

/// A fake `cargo` for `publish`: `metadata` prints the fixture, anything else is logged in `fake-cargo/calls.log`
/// and succeeds, unless a `fail` fixture asks it not to. Returns the cargo script's path, for `$CARGO`.
#[cfg(unix)]
fn fake_cargo(root: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.join("fakecargo");
    std::fs::create_dir_all(&bin).expect("mkdir");
    std::fs::create_dir_all(root.join("fake-cargo")).expect("mkdir");
    let exclude = root.join(".git/info/exclude");
    if exclude.parent().is_some_and(Path::is_dir) {
        std::fs::write(&exclude, "fakebin/\nfake-gh/\nfakecargo/\nfake-cargo/\nfake-index/\n").expect("write git exclude");
    }
    let script = "#!/bin/sh\n\
        here=$(dirname \"$0\")\n\
        fx=\"$here/../fake-cargo\"\n\
        case \"$1\" in\n\
        metadata) cat \"$fx/metadata.json\" ;;\n\
        *) printf '%s\\n' \"$*\" >> \"$fx/calls.log\"; if [ \"$1\" = publish ]; then printf 'publish token-env=%s\\n' \"${CARGO_REGISTRY_TOKEN:+set}\" >> \"$fx/calls.log\"; if [ -f \"$fx/sleep\" ]; then echo $$ > \"$fx/sleep.pid\"; exec sleep 30; fi; fi; if [ -f \"$fx/fail\" ]; then echo \"fake cargo: failing as asked\" >&2; exit 101; fi ;;\n\
        esac\n";
    let cargo = bin.join("cargo");
    std::fs::write(&cargo, script).expect("write fake cargo");
    std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).expect("chmod fake cargo");
    cargo
}

/// The workspace `publish` tests decide from: alpha and zeta pending (alpha with an earlier release), gamma out.
#[cfg(unix)]
fn write_publish_metadata(root: &Path) {
    let meta = r#"{"packages":[
        {"id":"gamma-id","name":"gamma","version":"0.3.0","publish":["crates-io"]},
        {"id":"alpha-id","name":"alpha","version":"0.2.0","publish":null},
        {"id":"beta-id","name":"beta","version":"0.1.0","publish":[]},
        {"id":"delta-id","name":"delta","version":"0.4.0","publish":["other"]},
        {"id":"epsilon-id","name":"epsilon","version":"0.5.0"},
        {"id":"zeta-id","name":"zeta","version":"0.6.0","publish":["crates-io"]}
    ],"workspace_members":["alpha-id","beta-id","gamma-id","delta-id","zeta-id"]}"#;
    std::fs::write(root.join("fake-cargo/metadata.json"), meta).expect("write metadata");
}

#[cfg(unix)]
#[test]
fn publish_lists_pending_packages_and_checks_semver() {
    let root = repo("publish");
    let cargo = fake_cargo(&root);
    write_publish_metadata(&root);
    let fx = root.join("fake-cargo");
    let run =
        |args: &[&str]| release_plan_with_path(&root, args, Path::new("/usr/bin:/bin"), &[("CARGO", cargo.to_str().expect("cargo path"))]);
    let calls = || std::fs::read_to_string(fx.join("calls.log")).unwrap_or_default();
    let clear = || std::fs::write(fx.join("calls.log"), "").expect("clear calls");

    assert_eq!(run(&["publish", "list"]), (Some(0), "alpha 0.2.0\ngamma 0.3.0\nzeta 0.6.0\n".into(), String::new()));

    // The local index directory: alpha has 0.1.0 there, gamma's 0.3.0 is out, zeta has no file at all.
    let index = root.join("fake-index");
    for (crate_path, vers) in [("al/ph/alpha", "0.1.0"), ("ga/mm/gamma", "0.3.0")] {
        let file = index.join(crate_path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&file, format!("{{\"name\":\"x\",\"vers\":\"{vers}\"}}\n")).expect("write index");
    }
    let pending_args = ["publish", "pending", "--index", index.to_str().expect("index path")];
    let (code, out, err) = run(&pending_args);
    assert_eq!((code, out.as_str()), (Some(0), "alpha 0.2.0\nzeta 0.6.0\n"), "{err}");
    assert!(err.contains("gamma 0.3.0 is already on the index; skipping"), "{err}");

    // A dirty tree stops packaging before cargo is asked; clean, it packages every publishable crate.
    std::fs::write(root.join("dirty.txt"), "x").expect("write dirty");
    clear();
    let (code, _, err) = run(&["publish", "package", "--index", index.to_str().expect("index path")]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("uncommitted changes") && err.contains("dirty.txt"), "{err}");
    assert_eq!(calls(), "");
    std::fs::remove_file(root.join("dirty.txt")).expect("rm dirty");
    assert_eq!(run(&["publish", "package", "--index", index.to_str().expect("index path")]).0, Some(0));
    assert!(calls().contains("package --locked --allow-dirty -p alpha -p gamma -p zeta"), "{}", calls());

    // Semver-checks only the pending crate with an earlier release, and a cargo failure is exit 2 in its name.
    clear();
    assert_eq!(run(&["publish", "semver", "--index", index.to_str().expect("index path")]).0, Some(0));
    assert!(calls().contains("semver-checks check-release -p alpha") && !calls().contains("zeta"), "{}", calls());
    std::fs::write(fx.join("fail"), "").expect("write fail");
    let (code, _, err) = run(&["publish", "semver", "--index", index.to_str().expect("index path")]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("cargo semver-checks for alpha"), "{err}");
    std::fs::remove_file(fx.join("fail")).expect("rm fail");

    // released lists crates with at least one index version; api checks them, minor while unbumped; unpublished
    // names never-published pending crates; publish sends all pending in one cargo call after refusing a dirty tree.
    clear();
    assert_eq!(
        run(&["publish", "released", "--index", index.to_str().expect("index path")]),
        (Some(0), "alpha 0.2.0\ngamma 0.3.0\n".into(), String::new())
    );
    clear();
    assert_eq!(run(&["publish", "api", "--index", index.to_str().expect("index path")]).0, Some(0));
    let api_calls = calls();
    assert!(
        api_calls.contains("semver-checks check-release -p alpha\n")
            && api_calls.contains("semver-checks check-release -p gamma --release-type minor\n"),
        "{api_calls}"
    );
    clear();
    let (code, out, err) = run(&["publish", "unpublished", "--index", index.to_str().expect("index path")]);
    assert_eq!((code, out.as_str()), (Some(0), "zeta\n"), "{err}");
    assert!(err.contains("gamma 0.3.0 is already on the index; skipping"), "{err}");
    clear();
    std::fs::write(root.join("dirty.txt"), "x").expect("write dirty");
    let (code, _, err) = run(&["publish", "publish", "--index", index.to_str().expect("index path")]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("uncommitted changes") && err.contains("dirty.txt"), "{err}");
    assert_eq!(calls(), "");
    std::fs::remove_file(root.join("dirty.txt")).expect("rm dirty");
    assert_eq!(run(&["publish", "publish", "--index", index.to_str().expect("index path")]).0, Some(0));
    assert!(calls().contains("publish --locked --allow-dirty -p alpha -p zeta"), "{}", calls());

    // With nothing publishable every command is the no-op the workflow runs unconditionally.
    let none = repo("publish-none");
    let cargo = fake_cargo(&none);
    std::fs::write(none.join("fake-cargo/metadata.json"), r#"{"packages":[],"workspace_members":[]}"#).expect("write metadata");
    let run_none =
        |args: &[&str]| release_plan_with_path(&none, args, Path::new("/usr/bin:/bin"), &[("CARGO", cargo.to_str().expect("cargo path"))]);
    assert_eq!(run_none(&["publish", "list"]), (Some(0), String::new(), String::new()));
    assert_eq!(run_none(&["publish", "pending"]).1, "");
    assert_eq!(run_none(&["publish", "package"]).1, "no publishable crates; nothing to package\n");
    assert_eq!(run_none(&["publish", "semver"]).1, "no pending crate has an earlier release; nothing to check\n");
    assert_eq!(run_none(&["publish", "released"]).1, "");
    assert_eq!(run_none(&["publish", "api"]).1, "no publishable crate has a release; nothing to check\n");
    assert_eq!(run_none(&["publish", "unpublished"]).1, "");
    assert_eq!(run_none(&["publish", "publish"]).1, "nothing to publish: every publishable crate is on the index\n");
}

/// A tiny HTTP server for `publish`'s index reads: answers each of `conns` connections from `routes` by matching
/// the crate name in the request path, then ends. Returns its port and the server thread.
#[cfg(unix)]
fn serve_index(routes: Vec<(String, u16, String)>, conns: usize) -> (u16, std::thread::JoinHandle<()>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = std::thread::spawn(move || {
        for _ in 0..conns {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut buf: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 1024];
            while !String::from_utf8_lossy(&buf).contains("\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let request = String::from_utf8_lossy(&buf).into_owned();
            let (code, body) = routes
                .iter()
                .find(|(name, _, _)| request.contains(&format!("/{name}")))
                .map_or((404, String::new()), |(_, code, body)| (*code, body.clone()));
            let reason = if code == 200 { "OK" } else { "Nope" };
            let _ = write!(stream, "HTTP/1.1 {code} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    (port, handle)
}

/// A fake crates.io and OIDC provider for `publish-crate`: answers by path, records `METHOD path auth=…` lines, and
/// serves until the test process ends. `fail_mint` makes the token exchange refuse.
#[cfg(unix)]
fn serve_crates(fail_mint: bool) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let served = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
            let mut buf: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let request = String::from_utf8_lossy(&buf).into_owned();
            let mut head = request.split("\r\n\r\n");
            let first = head.next().unwrap_or_default().to_owned();
            let method_path: Vec<&str> = first.split_whitespace().collect();
            let (method, path) = (method_path.first().copied().unwrap_or_default(), method_path.get(1).copied().unwrap_or_default());
            let auth = request
                .lines()
                .find_map(|l| l.to_lowercase().strip_prefix("authorization:").map(|v| v.trim().to_owned()))
                .unwrap_or_default();
            served.lock().expect("log").push(format!("{method} {path} auth={auth}"));
            let (code, body): (u16, String) = match (method, path) {
                ("GET", "/crates/gamma") => (200, r#"{"versions":[{"num":"0.3.0"}]}"#.into()),
                ("GET", "/crates/ghost") => (404, "{}".into()),
                ("GET", p) if p.starts_with("/crates/") => (200, r#"{"versions":[{"num":"0.1.0"}]}"#.into()),
                ("GET", p) if p.starts_with("/oidc") => {
                    if auth == "bearer test-oidc" {
                        (200, r#"{"value":"jwt-123"}"#.into())
                    } else {
                        (401, "{}".into())
                    }
                }
                ("POST", "/trusted_publishing/tokens") => {
                    if fail_mint || !request.contains("jwt-123") {
                        (401, "{}".into())
                    } else {
                        (200, r#"{"token":"tok-123"}"#.into())
                    }
                }
                ("DELETE", "/trusted_publishing/tokens") => (200, "{}".into()),
                _ => (404, "{}".into()),
            };
            let _ = write!(stream, "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    (port, log)
}

#[cfg(unix)]
#[test]
fn publish_pending_reads_the_index_over_http_and_stops_on_an_error() {
    let root = repo("publish-http");
    let cargo = fake_cargo(&root);
    write_publish_metadata(&root);
    let run =
        |args: &[&str]| release_plan_with_path(&root, args, Path::new("/usr/bin:/bin"), &[("CARGO", cargo.to_str().expect("cargo path"))]);

    let line = |name: &str, vers: &str| format!("{{\"name\":\"{name}\",\"vers\":\"{vers}\"}}\n");
    let (port, server) = serve_index(
        vec![
            ("alpha".into(), 200, line("alpha", "0.1.0")),
            ("gamma".into(), 200, line("gamma", "0.3.0")),
            ("zeta".into(), 200, line("zeta", "0.5.0")),
        ],
        3,
    );
    let (code, out, err) = run(&["publish", "pending", "--index", &format!("http://127.0.0.1:{port}")]);
    assert_eq!((code, out.as_str()), (Some(0), "alpha 0.2.0\nzeta 0.6.0\n"), "{err}");
    assert!(err.contains("gamma 0.3.0 is already on the index; skipping"), "{err}");
    server.join().expect("server");

    // A 500 is not "unpublished": three tries, then exit 2 naming the lookup.
    let (port, server) = serve_index(vec![("alpha".into(), 500, "boom".into())], 3);
    let (code, out, err) = run(&["publish", "pending", "--index", &format!("http://127.0.0.1:{port}")]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("index lookup for alpha returned HTTP 500"), "{err}");
    server.join().expect("server");
}

#[cfg(unix)]
#[test]
#[expect(clippy::disallowed_methods, reason = "waiting for the fake cargo to start publishing")]
fn publish_crate_mints_publishes_and_revokes_on_every_exit() {
    use std::io::Write as _;
    let root = repo("publish-crate");
    let cargo = fake_cargo(&root);
    let fx = root.join("fake-cargo");
    let (port, log) = serve_crates(false);
    let api = format!("http://127.0.0.1:{port}");
    let oidc = format!("http://127.0.0.1:{port}/oidc");
    let lines = || log.lock().expect("log").clone();
    let deletes = || lines().iter().filter(|l| l.starts_with("DELETE")).count();
    let run = |name: &str, version: &str| {
        release_plan_with_path(
            &root,
            &["publish-crate", "--name", name, "--version", version, "--api", &api, "--token-url", &oidc],
            Path::new("/usr/bin:/bin"),
            &[("CARGO", cargo.to_str().expect("cargo path")), ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "test-oidc")],
        )
    };

    // The whole exchange, in order, with the token only in cargo's environment and the revoke last.
    assert_eq!(run("alpha", "0.2.0").0, Some(0));
    let seen = lines();
    let at = |needle: &str| seen.iter().position(|l| l.contains(needle)).expect(needle);
    assert!(
        at("GET /crates/alpha") < at("GET /oidc")
            && at("GET /oidc") < at("POST /trusted_publishing/tokens")
            && at("POST /trusted_publishing/tokens") < at("DELETE /trusted_publishing/tokens"),
        "{seen:?}"
    );
    assert!(seen.iter().any(|l| l.contains("DELETE /trusted_publishing/tokens auth=bearer tok-123")), "{seen:?}");
    let calls = std::fs::read_to_string(fx.join("calls.log")).expect("calls");
    assert!(calls.contains("publish --locked -p alpha\n") && calls.contains("publish token-env=set"), "{calls}");
    assert!(!calls.contains("tok-123"), "the token is never in a command line: {calls}");

    // Already out, and not on crates.io at all: nothing is minted.
    let (code, out, _) = run("gamma", "0.3.0");
    assert_eq!((code, out.as_str()), (Some(0), "gamma 0.3.0 is already on crates.io\n"));
    let (code, out, _) = run("ghost", "1.0.0");
    assert_eq!(code, Some(0));
    assert!(out.contains("::warning::ghost isn't on crates.io yet"), "{out}");
    assert_eq!(lines().iter().filter(|l| l.contains("trusted_publishing")).count(), 2, "only alpha's POST and DELETE so far");

    // A failed publish still revokes.
    std::fs::write(fx.join("fail"), "").expect("write fail");
    let before = deletes();
    let (code, _, err) = run("alpha", "0.2.0");
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("cargo publish failed"), "{err}");
    assert_eq!(deletes(), before + 1);
    std::fs::remove_file(fx.join("fail")).expect("rm fail");

    // An interrupt stops cargo and revokes too, exiting 130.
    std::fs::write(fx.join("sleep"), "").expect("write sleep");
    let mut child = Command::new(env!("CARGO_BIN_EXE_release-plan"))
        .arg("-C")
        .arg(&root)
        .args(["publish-crate", "--name", "alpha", "--version", "0.2.0", "--api", &api, "--token-url", &oidc])
        .env("PATH", "/usr/bin:/bin")
        .env("CARGO", cargo.to_str().expect("cargo path"))
        .env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "test-oidc")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn publish-crate");
    let parent = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = child.stdin.take();
        let _ = tx.send(child.wait_with_output().expect("wait").status.code());
    });
    let pid_file = fx.join("sleep.pid");
    for _ in 0..200 {
        if pid_file.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(pid_file.exists(), "cargo publish is running");
    assert!(Command::new("kill").args(["-INT", &parent.to_string()]).status().expect("kill").success());
    let code = rx.recv_timeout(std::time::Duration::from_secs(15)).expect("publish-crate exits after the interrupt");
    assert_eq!(code, Some(130));
    assert_eq!(deletes(), before + 2, "revoked on interrupt too: {:?}", lines());
    std::fs::remove_file(fx.join("sleep")).expect("rm sleep");
    let _ = std::io::stdout().flush();

    // A refused mint publishes nothing and revokes nothing — there is no token to revoke.
    let (port, log) = serve_crates(true);
    let before_calls = std::fs::read_to_string(fx.join("calls.log")).expect("calls");
    let (code, _, err) = release_plan_with_path(
        &root,
        &[
            "publish-crate",
            "--name",
            "alpha",
            "--version",
            "0.2.0",
            "--api",
            &format!("http://127.0.0.1:{port}"),
            "--token-url",
            &format!("http://127.0.0.1:{port}/oidc"),
        ],
        Path::new("/usr/bin:/bin"),
        &[("CARGO", cargo.to_str().expect("cargo path")), ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "test-oidc")],
    );
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("issued no token"), "{err}");
    let seen = log.lock().expect("log").clone();
    assert!(!seen.iter().any(|l| l.starts_with("DELETE")), "{seen:?}");
    assert_eq!(std::fs::read_to_string(fx.join("calls.log")).expect("calls"), before_calls);
}

/// A fake `gh` for `gather`: prints the fixture named for the endpoint it was asked for, from `fake-gh/` beside its
/// bin directory, and fails when there is none. Returns the bin directory to put first on `PATH`.
#[cfg(unix)]
fn fake_gh(root: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.join("fakebin");
    std::fs::create_dir_all(&bin).expect("mkdir");
    std::fs::create_dir_all(root.join("fake-gh")).expect("mkdir");
    // The fixtures live in the repo but aren't its changes: `bump --open-pr` judges the working tree's diff.
    let exclude = root.join(".git/info/exclude");
    if exclude.parent().is_some_and(Path::is_dir) {
        std::fs::write(&exclude, "fakebin/\nfake-gh/\nfakecargo/\nfake-cargo/\nfake-index/\n").expect("write git exclude");
    }
    let script = "#!/bin/sh\n\
        here=$(dirname \"$0\")\n\
        fx=\"$here/../fake-gh\"\n\
        printf '%s\\n' \"$*\" >> \"$fx/calls.log\"\n\
        show() { if [ -f \"$fx/$1\" ]; then cat \"$fx/$1\"; else echo \"fake gh: no fixture $1\" >&2; exit 1; fi; }\n\
        case \"$*\" in\n\
        *\"--input -\"*) ep=$(printf %s \"$*\" | sed -n 's/.*\\(repos\\/[^ ]*\\).*/\\1/p'); cat > \"$fx/body-$(printf %s \"$ep\" | tr '/' '_').json\" ;;\n\
        esac\n\
        case \"$*\" in\n\
        *--method*POST*git/trees*) show tree.json ;;\n\
        *--method*PATCH*git/refs*) echo '{}' ;;\n\
        *--method*POST*git/refs*) show ref-created.json ;;\n\
        *--method*POST*git/commits*) show commit-create.json ;;\n\
        *\"pr list\"*) if [ -f \"$fx/prlist.json\" ]; then cat \"$fx/prlist.json\"; else echo '[]'; fi ;;\n\
        *\"pr edit\"*) printf '%s' \"$*\" > \"$fx/pr-edit.txt\" ;;\n\
        *\"pr create\"*) printf '%s' \"$*\" > \"$fx/pr-create.txt\"; show prcreate.txt ;;\n\
        *actions/workflows/ci.yml/runs*) sha=$(printf %s \"$*\" | sed -n 's/.*head_sha=\\([0-9a-f]*\\).*/\\1/p'); n=$(cat \"$fx/verdict-count-$sha\" 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > \"$fx/verdict-count-$sha\"; if [ -f \"$fx/verdict-$sha-$n.json\" ]; then show \"verdict-$sha-$n.json\"; else show \"verdict-$sha.json\"; fi ;;\n        *--method*PUT*environments*) echo '{}' ;;\n\
        *--method*POST*deployment-branch-policies*) echo '{}' ;;\n\
        *deployment-branch-policies*) show branch-policies.json ;;\n\
        *environments/*) if [ -f \"$fx/env-404\" ]; then echo 'gh api: HTTP 404: Not Found (https://api.github.com)' >&2; exit 1; else cat \"$fx/environment.json\" 2>/dev/null || echo '{}'; fi ;;\n\
        *actions/runs/*) show run.json ;;\n\
        *contents/Cargo.toml*) show cargo.toml ;;\n\
        *git/tags/*) show tagobj.json ;;\n\
        *git/ref/heads/*) show ref.json ;;\n\
        *git/commits/*) show commit.json ;;\n\
        *matching-refs/heads/release-in-progress*) show refs-lock.json ;;\n\
        *matching-refs/attest/*) show refs-attest.json ;;\n\
        *contents/attestation*) show attestation ;;\n\
        *matching-refs/tags) show refs-all-tags.json ;;\n\
        *matching-refs/tags/v1.0.0*) show refs-tag.json ;;\n\
        *matching-refs/tags/*) show refs-tags.json ;;\n\
        *) echo \"fake gh: unmatched: $*\" >&2; exit 1 ;;\n\
        esac\n";
    let gh = bin.join("gh");
    std::fs::write(&gh, script).expect("write fake gh");
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).expect("chmod fake gh");
    bin
}

/// Runs the binary in `root` with `path` as its `PATH` and these extra environment variables.
#[cfg(unix)]
fn release_plan_with_path(root: &Path, args: &[&str], path: &Path, envs: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_release-plan"))
        .arg("-C")
        .arg(root)
        .args(args)
        .env("PATH", path)
        .envs(envs.iter().copied())
        .output()
        .expect("run release-plan");
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[cfg(unix)]
#[test]
fn gather_lock_reads_the_facts_lock_decides_from() {
    let root = repo("gather-lock");
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let bin = fake_gh(&root);
    let path = PathBuf::from(format!("{}:/usr/bin:/bin", bin.display()));
    let fx = root.join("fake-gh");
    let write = |name: &str, text: &str| std::fs::write(fx.join(name), text).expect("write fixture");
    let run = |args: &[&str]| release_plan_with_path(&root, args, &path, &[]);
    let lock_at = |owner_status: &str, tag_run: &str| {
        release_plan(
            &root,
            &["lock", "--run", "999", "--owner", "111", "--owner-status", owner_status, "--held", "1.0.0", "--tag-run", tag_run],
        )
        .1
    };

    write("refs-lock.json", "[]\n");
    assert_eq!(run(&["gather", "lock", "--run", "999"]), (Some(0), "owner=none\n".into(), String::new()));

    let (lock_sha, parent, tagobj, tag_commit) = ("a".repeat(40), "b".repeat(40), "c".repeat(40), "d".repeat(40));
    write("refs-lock.json", &format!(r#"[{{"ref":"refs/heads/release-in-progress","object":{{"sha":"{lock_sha}","type":"commit"}}}}]"#));
    write("commit.json", &format!(r#"{{"message":"release lock: run 111\n","parents":[{{"sha":"{parent}"}}]}}"#));
    write("cargo.toml", "[package]\nversion = \"1.0.0\"\n");
    // This run's own lock: parent and the version at C, so the pick job can resume C and cleanup knows `held`.
    assert_eq!(
        run(&["gather", "lock", "--run", "111"]),
        (Some(0), format!("lock={lock_sha}\nowner=111\nparent={parent}\nheld=1.0.0\n"), String::new())
    );

    write("run.json", r#"{"status":"completed","conclusion":"success"}"#);
    write("refs-tag.json", &format!(r#"[{{"ref":"refs/tags/v1.0.0","object":{{"sha":"{tagobj}","type":"tag"}}}}]"#));
    write("tagobj.json", &format!(r#"{{"object":{{"sha":"{tag_commit}","type":"commit"}},"message":"release: run 111\n"}}"#));
    let want = format!("lock={lock_sha}\nowner=111\nowner-status=success\nheld=1.0.0\ntag-run=111\n");
    assert_eq!(run(&["gather", "lock", "--run", "999"]), (Some(0), want, String::new()));
    assert!(lock_at("success", "111").starts_with("action=delete\n"), "main is past 1.0.0 and the tag names the owner");

    // `gather tag` reads the same annotated tag: its target commit and the run the annotation names.
    assert_eq!(run(&["gather", "tag", "--version", "1.0.0"]), (Some(0), format!("commit={tag_commit}\ntag-run=111\n"), String::new()));
    write("refs-tags.json", "[]\n");
    // Missing, and every tag is read to tell that from a tag format that doesn't fit.
    write("refs-all-tags.json", r#"[{"ref":"refs/tags/v1.0.0","object":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","type":"tag"}}]"#);
    assert_eq!(run(&["gather", "tag", "--version", "1.0.1"]), (Some(0), "tag-run=none\n".into(), String::new()));

    // An owner still running is refused by `lock`, and so is one that can't be read.
    write("run.json", r#"{"status":"in_progress","conclusion":null}"#);
    assert_eq!(
        run(&["gather", "lock", "--run", "999"]).1,
        format!("lock={lock_sha}\nowner=111\nowner-status=in_progress\nheld=1.0.0\ntag-run=111\n")
    );
    assert!(lock_at("in_progress", "111").starts_with("action=refuse\n"));
    std::fs::remove_file(fx.join("run.json")).expect("rm");
    assert_eq!(
        run(&["gather", "lock", "--run", "999"]).1,
        format!("lock={lock_sha}\nowner=111\nowner-status=unknown\nheld=1.0.0\ntag-run=111\n")
    );
    assert!(lock_at("unknown", "111").starts_with("action=refuse\n"));

    // A lightweight tag names no run, and `lock` leaves that release to a person.
    write("refs-tag.json", &format!(r#"[{{"ref":"refs/tags/v1.0.0","object":{{"sha":"{tag_commit}","type":"commit"}}}}]"#));
    assert_eq!(run(&["gather", "tag", "--version", "1.0.0"]), (Some(0), format!("commit={tag_commit}\ntag-run=unknown\n"), String::new()));
    assert_eq!(
        run(&["gather", "lock", "--run", "999"]).1,
        format!("lock={lock_sha}\nowner=111\nowner-status=unknown\nheld=1.0.0\ntag-run=unknown\n")
    );
    assert!(lock_at("unknown", "unknown").starts_with("action=refuse\n"));

    // A lock that names no run stops at `owner=unknown`.
    write("commit.json", &format!(r#"{{"message":"an ordinary commit","parents":[{{"sha":"{parent}"}}]}}"#));
    assert_eq!(run(&["gather", "lock", "--run", "999"]), (Some(0), format!("lock={lock_sha}\nowner=unknown\n"), String::new()));

    // What can't be read is exit 2, prints nothing, and names what it was reading.
    write("commit.json", &format!(r#"{{"message":"release lock: run 111\n","parents":[{{"sha":"{parent}"}}]}}"#));
    write("refs-lock.json", "not json");
    let (code, out, err) = run(&["gather", "lock", "--run", "999"]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("release-in-progress"), "{err}");
    std::fs::remove_file(fx.join("refs-lock.json")).expect("rm");
    let (code, out, err) = run(&["gather", "lock", "--run", "999"]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("gh api"), "{err}");

    // Without `gh` on the PATH there is nothing to read with.
    let empty = root.join("emptybin");
    std::fs::create_dir_all(&empty).expect("mkdir");
    let (code, out, err) =
        release_plan_with_path(&root, &["gather", "lock", "--run", "999"], &empty, &[("GITHUB_REPOSITORY", "example/repo")]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("gh"), "{err}");
}

#[cfg(unix)]
#[test]
fn gather_pick_lists_the_verdicts_pick_decides_from() {
    let root = repo("gather-pick");
    set_version(&root, "1.2.0");
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let bin = fake_gh(&root);
    let path = PathBuf::from(format!("{}:/usr/bin:/bin", bin.display()));
    let fx = root.join("fake-gh");
    let (tip, mid, old) = (head(&root, "HEAD"), head(&root, "HEAD^"), head(&root, "HEAD^^"));
    let verdict = |sha: &str, status: &str, conclusion: &str| {
        std::fs::write(
            fx.join(format!("verdict-{sha}.json")),
            format!(r#"{{"workflow_runs":[{{"status":{status:?},"conclusion":{conclusion}}}]}}"#),
        )
        .expect("write verdict");
    };
    let run = |args: &[&str]| release_plan_with_path(&root, args, &path, &[]);
    let lines = |name: &str| std::fs::read_to_string(root.join(name)).expect("read commits").lines().map(str::to_owned).collect::<Vec<_>>();
    let words = |name: &str| lines(name).iter().map(|l| l.rsplit(' ').next().unwrap_or_default().to_owned()).collect::<Vec<_>>();

    // The tip is pending, the commit behind it green: two lines, and the third is never asked for.
    verdict(&tip, "in_progress", "null");
    verdict(&mid, "completed", r#""success""#);
    write_refs_tags(&fx);
    assert_eq!(run(&["gather", "pick", "--commits", "commits.txt"]), (Some(0), "highest=1.1.0\n".into(), String::new()));
    assert_eq!(lines("commits.txt").len(), 2);
    assert!(lines("commits.txt")[0].starts_with(&tip) && lines("commits.txt")[1].starts_with(&mid));
    assert_eq!(words("commits.txt"), ["pending", "success"]);
    let (code, out) = release_plan(&root, &["pick", "--commits", "commits.txt", "--highest", "1.1.0"]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("mode=wait\n"), "{out}");

    // A required commit below the first green one is walked to, and `pick` then releases what contains it.
    verdict(&tip, "completed", r#""failure""#);
    verdict(&old, "completed", r#""failure""#);
    assert_eq!(run(&["gather", "pick", "--commits", "required.txt", "--require", &old]).0, Some(0));
    assert_eq!(words("required.txt"), ["failure", "success", "failure"]);
    let (code, out) = release_plan(&root, &["pick", "--commits", "required.txt", "--highest", "none", "--require", &old]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("mode=release\n"), "{out}");

    // Past the limit nothing can be C: the walk stops one past it, and says there are no tags.
    verdict(&mid, "completed", r#""failure""#);
    std::fs::remove_file(fx.join(format!("verdict-{old}.json"))).expect("rm");
    write_refs_tags_empty(&fx);
    assert_eq!(
        run(&["gather", "pick", "--commits", "capped.txt", "--max-commits", "1"]),
        (Some(0), "highest=none\n".into(), String::new())
    );
    assert_eq!(words("capped.txt"), ["failure", "failure"], "and the oldest commit's run was never asked for");
    let (code, out, _) = run(&["gather", "pick", "--commits", "-", "--max-commits", "1"]);
    assert_eq!(code, Some(0));
    assert_eq!(out.lines().count(), 3, "two commits and the highest line, on stdout together: {out}");
    assert!(out.ends_with("highest=none\n"), "{out}");
}

#[cfg(unix)]
#[test]
fn gather_pick_waits_for_the_tip_when_asked() {
    let root = repo("gather-pick-wait");
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let bin = fake_gh(&root);
    let path = PathBuf::from(format!("{}:/usr/bin:/bin", bin.display()));
    let fx = root.join("fake-gh");
    let tip = head(&root, "HEAD");
    let verdict_text =
        |status: &str, conclusion: &str| format!(r#"{{"workflow_runs":[{{"status":{status:?},"conclusion":{conclusion}}}]}}"#);
    // The first check is pending, the second green; the walk's own read (the third) is the default fixture.
    std::fs::write(fx.join(format!("verdict-{tip}-1.json")), verdict_text("in_progress", "null")).expect("write");
    std::fs::write(fx.join(format!("verdict-{tip}-2.json")), verdict_text("completed", r#""success""#)).expect("write");
    std::fs::write(fx.join(format!("verdict-{tip}.json")), verdict_text("completed", r#""success""#)).expect("write");
    write_refs_tags_empty(&fx);
    let (code, out, err) = release_plan_with_path(
        &root,
        &["gather", "pick", "--commits", "waited.txt", "--wait-minutes", "3", "--poll-seconds", "0"],
        &path,
        &[],
    );
    assert_eq!((code, out.as_str()), (Some(0), "highest=none\n"), "{err}");
    let lines: Vec<String> = std::fs::read_to_string(root.join("waited.txt")).expect("read commits").lines().map(str::to_owned).collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with(&tip) && lines[0].ends_with(" success"), "{lines:?}");
    let calls = std::fs::read_to_string(fx.join("calls.log")).expect("read calls");
    assert_eq!(calls.matches(&format!("head_sha={tip}")).count(), 3, "two waited checks and the walk's read: {calls}");
}

/// The fixtures and PATH for `bump --open-pr` against a fake `gh`: a tree and a commit are created, the branch is
/// not there yet, and no pull request is open.
#[cfg(unix)]
fn bump_pr_fixtures(root: &Path) -> PathBuf {
    let bin = fake_gh(root);
    let fx = root.join("fake-gh");
    let (tree, commit) = ("e".repeat(40), "f".repeat(40));
    for (name, text) in [
        ("tree.json", format!(r#"{{"sha":"{tree}"}}"#)),
        ("commit-create.json", format!(r#"{{"sha":"{commit}"}}"#)),
        ("ref-created.json", format!(r#"{{"ref":"refs/heads/release-bump","object":{{"sha":"{commit}","type":"commit"}}}}"#)),
        ("prcreate.txt", "https://github.com/example/repo/pull/77\n".to_owned()),
    ] {
        std::fs::write(fx.join(name), text).expect("write fixture");
    }
    PathBuf::from(format!("{}:/usr/bin:/bin", bin.display()))
}

#[cfg(unix)]
#[test]
fn bump_open_pr_makes_the_commit_and_pull_request_through_the_api() {
    let root = tool("bump-open-pr", "0.4.0", "0.3.0");
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let path = bump_pr_fixtures(&root);
    let fx = root.join("fake-gh");
    // Pinned, because Actions itself sets GITHUB_REPOSITORY and it would name this repository, not the fixture's.
    let run = |args: &[&str]| release_plan_with_path(&root, args, &path, &[("GITHUB_REPOSITORY", "example/repo")]);
    let body =
        |endpoint: &str| std::fs::read_to_string(fx.join(format!("body-repos_example_repo_{endpoint}.json"))).expect("read request body");

    // First run: the tree and commit are made, the branch created, the pull request opened.
    let (code, out, err) = run(&["bump", "--released", "0.4.0", "--open-pr"]);
    assert_eq!((code, out.as_str()), (Some(0), "version=0.4.1\nchanged=Cargo.toml Cargo.lock README.md\npr=77\n"), "{err}");
    let tree = body("git_trees");
    assert!(tree.contains("\"base_tree\"") && tree.contains("\"path\":\"Cargo.toml\"") && tree.contains("0.4.1"), "{tree}");
    let commit = body("git_commits");
    assert!(commit.contains("Bump to 0.4.1 after v0.4.0") && commit.contains(&head(&root, "HEAD")), "{commit}");
    let created = body("git_refs");
    assert!(created.contains("refs/heads/release-bump"), "{created}");
    let calls = std::fs::read_to_string(fx.join("calls.log")).expect("read calls");
    assert!(
        calls.contains("pr create") && calls.contains("--head release-bump") && calls.contains("Bump to 0.4.1 after v0.4.0"),
        "{calls}"
    );

    // A rerun after a half-done run: the branch is there and the pull request is open, so both are moved/edited,
    // and the files still differing from HEAD are the commit's even though this run wrote none of them.
    std::fs::write(fx.join("ref.json"), format!(r#"{{"ref":"refs/heads/release-bump","object":{{"sha":"{}"}}}}"#, "f".repeat(40)))
        .expect("write ref");
    std::fs::write(fx.join("prlist.json"), "[{\"number\":77}]\n").expect("write pr list");
    std::fs::write(fx.join("calls.log"), "").expect("clear calls");
    let (code, out, err) = run(&["bump", "--released", "0.4.0", "--open-pr"]);
    assert_eq!((code, out.as_str()), (Some(0), "version=0.4.1\nchanged=Cargo.toml Cargo.lock README.md\npr=77\n"), "{err}");
    let moved = body("git_refs_heads_release-bump");
    assert!(moved.contains("\"force\":true"), "{moved}");
    let calls = std::fs::read_to_string(fx.join("calls.log")).expect("read calls");
    assert!(calls.contains("pr edit 77") && !calls.contains("pr create"), "{calls}");
    assert!(std::fs::read_to_string(fx.join("pr-edit.txt")).expect("read edit").contains("Bump to 0.4.1 after v0.4.0"));

    // And with the branch gone again behind an open pull request, the rerun creates the branch and edits the pull
    // request rather than opening a second one.
    std::fs::remove_file(fx.join("ref.json")).expect("rm ref");
    std::fs::write(fx.join("calls.log"), "").expect("clear calls");
    let (code, _, err) = run(&["bump", "--released", "0.4.0", "--open-pr"]);
    assert_eq!(code, Some(0), "{err}");
    let calls = std::fs::read_to_string(fx.join("calls.log")).expect("read calls");
    assert!(calls.contains("POST") && calls.contains("pr edit 77") && !calls.contains("pr create"), "{calls}");

    // Nothing left differing from HEAD: no pull request, and no API is called.
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "bump"]);
    std::fs::write(fx.join("calls.log"), "").expect("clear calls");
    assert_eq!(run(&["bump", "--released", "0.4.0", "--open-pr"]), (Some(0), "version=0.4.1\nchanged=\npr=none\n".into(), String::new()));
    assert_eq!(std::fs::read_to_string(fx.join("calls.log")).expect("read calls"), "");
}

#[cfg(unix)]
#[test]
fn bump_open_pr_names_the_tag_in_the_tag_format() {
    let root = tool("bump-open-pr-format", "0.4.0", "0.3.0");
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let path = bump_pr_fixtures(&root);
    let fx = root.join("fake-gh");
    let run = |args: &[&str]| release_plan_with_path(&root, args, &path, &[("GITHUB_REPOSITORY", "example/repo")]);

    for (format, tag) in [("{version}", "0.4.0"), ("v/{version}", "v/0.4.0")] {
        std::fs::write(fx.join("calls.log"), "").expect("clear calls");
        let (code, out, err) = run(&["bump", "--released", "0.4.0", "--open-pr", "--tag-format", format]);
        assert_eq!((code, out.as_str()), (Some(0), "version=0.4.1\nchanged=Cargo.toml Cargo.lock README.md\npr=77\n"), "{format}: {err}");
        let commit = std::fs::read_to_string(fx.join("body-repos_example_repo_git_commits.json")).expect("read commit");
        assert!(commit.contains(&format!("\"Bump to 0.4.1 after {tag}\"")), "{format}: {commit}");
        let calls = std::fs::read_to_string(fx.join("calls.log")).expect("read calls");
        assert!(calls.contains(&format!("Bump to 0.4.1 after {tag} --body {tag} is out.")), "{format}: {calls}");
        assert!(!calls.contains("v0.4.0"), "{format}: {calls}");
    }
    // A pull request that is open already gets the same words.
    std::fs::write(fx.join("prlist.json"), "[{\"number\":77}]\n").expect("write pr list");
    let (code, _, err) = run(&["bump", "--released", "0.4.0", "--open-pr", "--tag-format", "{version}"]);
    assert_eq!(code, Some(0), "{err}");
    let edit = std::fs::read_to_string(fx.join("pr-edit.txt")).expect("read edit");
    assert!(edit.contains("--title Bump to 0.4.1 after 0.4.0 --body 0.4.0 is out."), "{edit}");

    // A tag git takes but the title and body shouldn't carry: refused before anything is sent.
    std::fs::write(fx.join("calls.log"), "").expect("clear calls");
    let (code, out, err) = run(&["bump", "--released", "0.4.0", "--open-pr", "--tag-format", "$(id){version}"]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("--tag-format") && err.contains("the tag `$(id)0.4.0` can't stand in the bump pull request's title"), "{err}");
    assert_eq!(std::fs::read_to_string(fx.join("calls.log")).expect("read calls"), "");
    // A format `parse` refuses is clap's error, as for every command that takes the flag.
    let (code, _, err) = run(&["bump", "--released", "0.4.0", "--tag-format", "v"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("has no `{version}`"), "{err}");
}

#[cfg(unix)]
#[test]
fn bump_open_pr_refuses_other_changes_and_commits_the_included_ones() {
    let root = tool("bump-open-pr-dirty", "0.4.0", "0.3.0");
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let path = bump_pr_fixtures(&root);
    let fx = root.join("fake-gh");
    let run = |args: &[&str]| release_plan_with_path(&root, args, &path, &[("GITHUB_REPOSITORY", "example/repo")]);

    // Another change in the tree is refused before any API call, and nothing is printed.
    std::fs::write(root.join("src/main.rs"), "fn main() { evil() }\n").expect("write");
    let (code, out, err) = run(&["bump", "--released", "0.4.0", "--open-pr"]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("src/main.rs") && err.contains("bump --open-pr commits only"), "{err}");
    assert!(!fx.join("body-repos_example_repo_git_trees.json").exists(), "no tree was made");

    // binary.json, changed to the released tag's copy as the workflow changes it, needs `--include` to ride along.
    git(&root, &["checkout", "--", "Cargo.toml", "Cargo.lock", "README.md", "src/main.rs"]);
    std::fs::write(root.join("binary.json"), "{\"v\":\"0.4.0\"}\n").expect("write binary.json");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "binary"]);
    std::fs::write(root.join("binary.json"), "{\"v\":\"0.4.1\"}\n").expect("write binary.json");
    let (code, _, err) = run(&["bump", "--released", "0.4.0", "--open-pr"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("binary.json"), "{err}");
    let (code, out, err) = run(&["bump", "--released", "0.4.0", "--open-pr", "--include", "binary.json"]);
    assert_eq!((code, out.as_str()), (Some(0), "version=0.4.1\nchanged=Cargo.toml Cargo.lock README.md binary.json\npr=77\n"), "{err}");
    let tree = std::fs::read_to_string(fx.join("body-repos_example_repo_git_trees.json")).expect("read tree body");
    assert!(tree.contains("\"path\":\"binary.json\"") && tree.contains("0.4.1"), "{tree}");

    // An --include that doesn't differ from HEAD is refused rather than quietly skipped.
    git(&root, &["checkout", "--", "binary.json"]);
    let (code, out, err) = run(&["bump", "--released", "0.4.0", "--open-pr", "--include", "binary.json"]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("doesn't differ from HEAD"), "{err}");
}

#[cfg(unix)]
fn write_refs_tags(fx: &Path) {
    let sha = "e".repeat(40);
    let tags = format!(
        r#"[{{"ref":"refs/tags/v1.0.0","object":{{"sha":"{sha}","type":"commit"}}}},{{"ref":"refs/tags/v1.1.0","object":{{"sha":"{sha}","type":"commit"}}}},{{"ref":"refs/tags/v-next","object":{{"sha":"{sha}","type":"commit"}}}}]"#
    );
    for name in ["refs-tags.json", "refs-all-tags.json"] {
        std::fs::write(fx.join(name), &tags).expect("write tags");
    }
}

#[cfg(unix)]
fn write_refs_tags_empty(fx: &Path) {
    for name in ["refs-tags.json", "refs-all-tags.json"] {
        std::fs::write(fx.join(name), "[]\n").expect("write tags");
    }
}

/// Runs the binary in `root` with `stdin` piped in; returns its exit code, stdout and stderr.
fn release_plan_stdin(root: &Path, args: &[&str], stdin: &str) -> (Option<i32>, String, String) {
    use std::io::Write as _;
    let mut child = Command::new(env!("CARGO_BIN_EXE_release-plan"))
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run release-plan");
    child.stdin.take().expect("stdin").write_all(stdin.as_bytes()).expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// fragment.sh's judgments, on the binary: shipped code needs an entry that is there, a label, Dependabot, or a
/// `No changelog: <reason>` line.
#[test]
fn changelog_need_is_satisfied_by_an_entry_a_label_dependabot_or_the_body() {
    let root = repo("changelog-need");
    let run = |args: &[&str], stdin: &str| release_plan_stdin(&root, args, stdin);
    let shipped = "src/main.rs\n";

    let (code, out, err) = run(&["changelog", "need"], shipped);
    assert_eq!((code, out.as_str()), (Some(1), ""), "{err}");
    assert!(err.contains("src/main.rs") && err.contains("Add changelog.d/"), "{err}");

    // A fragment that is there satisfies it; one only named in the diff does not — it was deleted or moved away.
    let (code, _, _) = run(&["changelog", "need"], "src/main.rs\nchangelog.d/x.added.md\n");
    assert_eq!(code, Some(1));
    std::fs::create_dir_all(root.join("changelog.d")).expect("mkdir");
    std::fs::write(root.join("changelog.d/x.added.md"), "- x\n").expect("write fragment");
    assert_eq!(
        run(&["changelog", "need"], "src/main.rs\nchangelog.d/x.added.md\n"),
        (Some(0), "changelog: fragment present\n".into(), String::new())
    );
    // The directory's README is not an entry.
    assert_eq!(run(&["changelog", "need"], "src/main.rs\n").0, Some(1));

    assert_eq!(run(&["changelog", "need", "--labels", "bug,no-changelog"], shipped).1, "changelog: labeled no-changelog\n");
    assert_eq!(run(&["changelog", "need", "--author", "dependabot[bot]"], shipped).1, "changelog: Dependabot bump\n");
    assert_eq!(
        run(&["changelog", "need", "--body", "why\nNo changelog: internal"], shipped).1,
        "changelog: the PR body says why there is no entry\n"
    );
    assert_eq!(run(&["changelog", "need", "--body", "No changelog:"], shipped).0, Some(1), "a reason is owed");

    // Nothing shipped, nothing owed; and the path list may come from a file.
    assert_eq!(run(&["changelog", "need"], "docs/guide.md\n").1, "changelog: no shipped code changed\n");
    std::fs::write(root.join("changed.txt"), "src/main.rs\n").expect("write list");
    assert_eq!(run(&["changelog", "need", "--changed", "changed.txt"], "").0, Some(1));
    assert_eq!(run(&["changelog", "need", "--changed", "-"], shipped).0, Some(1));

    // The repository's path list is flags: --shipped replaces the defaults, --not-shipped adds to tests/benches.
    assert_eq!(run(&["changelog", "need", "--shipped", "crates/"], shipped).1, "changelog: no shipped code changed\n");
    assert_eq!(run(&["changelog", "need"], "crates/tot/tests/e2e.rs\n").1, "changelog: no shipped code changed\n");
    assert_eq!(run(&["changelog", "need"], "crates/tot-testkit/src/lib.rs\n").0, Some(1));
    assert_eq!(
        run(&["changelog", "need", "--not-shipped", "crates/tot-testkit/*"], "crates/tot-testkit/src/lib.rs\n").1,
        "changelog: no shipped code changed\n"
    );
    // And tests/benches are still excluded alongside a repository's own glob.
    assert_eq!(
        run(&["changelog", "need", "--not-shipped", "crates/tot-testkit/*"], "crates/tot/tests/e2e.rs\n").1,
        "changelog: no shipped code changed\n"
    );
}

/// The release helpers: license, set-version, brew and notes, on the binary.
#[cfg(unix)]
#[test]
fn the_release_helpers_answer_from_the_tree() {
    let root = tool("carry", "0.4.0", "0.3.0");
    let manifest = "[workspace]\nmembers = [\"crates/*\"]\n[workspace.package]\nversion = \"0.4.0\"\nlicense = \"MIT OR Apache-2.0\"\n[workspace.dependencies]\ninner = { path = \"crates/inner\", version = \"=0.4.0\" }\nserde = { version = \"1\" }\n";
    std::fs::write(root.join("Cargo.toml"), manifest).expect("write");
    std::fs::create_dir_all(root.join("crates/inner")).expect("mkdir");
    std::fs::write(root.join("crates/inner/Cargo.toml"), "[package]\nname = \"inner\"\nversion.workspace = true\n").expect("write");
    std::fs::write(root.join("desktop.toml"), "[package]\nname = \"d\"\nversion = \"0.4.0\"\n").expect("write");
    let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("read");

    assert_eq!(release_plan(&root, &["license"]), (Some(0), "MIT OR Apache-2.0\n".into()));
    assert_eq!(release_plan(&root, &["license", "--brew"]), (Some(0), "license any_of: [\"MIT\", \"Apache-2.0\"]\n".into()));

    // A prerelease is set too, unlike the bump after a release, and every internal pin follows it.
    assert_eq!(release_plan(&root, &["set-version", "0.5.0-rc.1", "--package-manifest", "desktop.toml"]), (Some(0), String::new()));
    let moved = read("Cargo.toml");
    assert!(moved.contains("version = \"0.5.0-rc.1\"") && moved.contains("version = \"=0.5.0-rc.1\""), "{moved}");
    assert!(moved.contains("serde = { version = \"1\" }"), "an outside dependency stays: {moved}");
    assert!(read("desktop.toml").contains("version = \"0.5.0-rc.1\""));
    // A path dependency with no pin is refused, and nothing is written.
    std::fs::write(root.join("Cargo.toml"), manifest.replace(", version = \"=0.4.0\"", "")).expect("write");
    let (code, out) = release_plan(&root, &["set-version", "0.5.0"]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(read("Cargo.toml").contains("version = \"0.4.0\""), "unchanged after the refusal");

    // The formula: the class from the repository, its license from the manifest, its checksums from SHA256SUMS.
    let sums = ["1", "2", "3", "4"]
        .iter()
        .zip(["aarch64-apple-darwin", "x86_64-apple-darwin", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"])
        .map(|(digit, target)| format!("{}  my-tool-0.4.0-{target}.tar.gz", digit.repeat(64)))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(root.join("SHA256SUMS"), format!("{sums}\n")).expect("write");
    let (code, out) = release_plan(
        &root,
        &["brew", "--tag", "v0.4.0", "--repo", "example/my-tool", "--sums", "SHA256SUMS", "--desc", "Do things", "--binary", "my-tool"],
    );
    assert_eq!(code, Some(0));
    assert!(
        out.contains("class MyTool < Formula")
            && out.contains("homepage \"https://github.com/example/my-tool\"")
            && out.contains("license any_of"),
        "{out}"
    );
    assert!(out.contains(&format!("sha256 \"{}\"", "1".repeat(64))) && out.contains("bin.install \"my-tool\""), "{out}");

    // The class is the one Homebrew looks for, and a name that gives none is refused, unless `--class` has another.
    let brew = |repo: &str, more: &[&str]| {
        let args = ["brew", "--tag", "v0.4.0", "--repo", repo, "--sums", "SHA256SUMS", "--desc", "Do things", "--binary", "my-tool"];
        release_plan_err(&root, &[&args[..], more].concat())
    };
    let (code, out, err) = brew("example/MyTool", &[]);
    assert!(code == Some(0) && out.starts_with("class Mytool < Formula\n"), "{out}{err}");
    let (code, out, err) = brew("example/my--tool", &[]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("\"my--tool\"") && err.contains("\"My-Tool\""), "{err}");
    let (code, out, err) = brew("example/my--tool", &["--class", "MyTool"]);
    assert!(code == Some(0) && out.starts_with("class MyTool < Formula\n"), "{out}{err}");

    // The notes: the version's section, the commits since the previous tag, and the install text.
    let notes = tool("carry-notes", "0.1.0", "0.0.1");
    git(&notes, &["tag", "v0.1.0"]);
    std::fs::write(
        notes.join("CHANGELOG.md"),
        "# Changelog\n\n## [0.2.0] - 2026-12-17\n\n### Added\n\n- a thing\n\n## [0.1.0] - 2026-01-01\n\n- first\n",
    )
    .expect("write");
    std::fs::write(notes.join("install.md"), "## Install\n\nrun it\n").expect("write");
    std::fs::write(notes.join("src/main.rs"), "fn main() { println!(); }\n").expect("write");
    git(&notes, &["add", "-A"]);
    git(&notes, &["commit", "-qm", "Add a thing"]);
    let (code, out) = release_plan(&notes, &["notes", "--tag", "v0.2.0", "--rev", "HEAD", "--install", "install.md"]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("### Added\n\n- a thing\n\n## Changes since v0.1.0\n\n"), "{out}");
    assert!(out.contains("- Add a thing (") && out.ends_with("## Install\n\nrun it\n"), "{out}");
}

/// The install text was published as it is, `{version}` and all.
#[test]
fn regression_130_notes_fill_in_the_install_text() {
    let root = tool("notes-placeholders", "0.1.0", "0.0.1");
    git(&root, &["tag", "v0.1.0"]);
    let notes = |install: &str| {
        std::fs::write(root.join("install.md"), install).expect("write");
        release_plan_err(&root, &["notes", "--tag", "v0.1.0", "--install", "install.md"])
    };
    let (code, out, err) = notes("curl -LO https://example.com/{tag}/{name}-{version}.tar.gz\necho ${{HOME}}\n");
    assert_eq!(code, Some(0), "{err}");
    assert!(out.ends_with("\ncurl -LO https://example.com/v0.1.0/my-tool-0.1.0.tar.gz\necho ${HOME}\n"), "{out}");
    let (code, out, err) = notes("## Install\n\ngh attestation verify --repo {repo}\n");
    assert_eq!((code, out.as_str()), (Some(2), ""), "nothing is printed");
    assert!(err.contains("install.md: line 3: {repo} isn't a placeholder"), "{err}");
    // The issue's own example: filled in, it would be `a-$0.1.0.tar.gz`.
    let (code, out, err) = notes("curl -LO https://example.com/{version}/a-${version}.tar.gz\n");
    assert_eq!((code, out.as_str()), (Some(2), ""), "nothing is printed");
    assert!(err.contains("install.md: line 1: `${version}`: write `{version}` for the value"), "{err}");
}

/// `brew --sums <dir>`: every checksum file in it is read, and the archives that are there are checked too.
#[cfg(unix)]
#[test]
fn brew_reads_a_release_directory_and_refuses_one_that_disagrees() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("brew-dir");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("dist")).expect("mkdir");
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"my-tool\"\nversion = \"0.4.0\"\nlicense = \"MIT\"\n").expect("write");
    std::fs::write(root.join("my-tool"), "binary").expect("write");
    let archive = |target: &str| format!("my-tool-{target}-v0.4.0.tar.gz");
    let mac = archive("aarch64-apple-darwin");
    let tar = Command::new("tar").arg("-czf").arg(root.join("dist").join(&mac)).arg("-C").arg(&root).arg("my-tool").status();
    assert!(tar.expect("run tar").success());
    let sha = |file: &str| {
        let path = root.join("dist").join(file);
        let out = Command::new("sha256sum").arg(&path).output().or_else(|_| Command::new("shasum").args(["-a", "256"]).arg(&path).output());
        String::from_utf8(out.expect("hash").stdout).expect("utf-8").split_whitespace().next().expect("a hash").to_owned()
    };
    let write = |file: &str, text: &str| std::fs::write(root.join("dist").join(file), text).expect("write");
    let run = |more: &[&str]| {
        let args = ["brew", "--tag", "v0.4.0", "--repo", "example/my-tool", "--sums", "dist", "--desc", "Do things", "--binary", "my-tool"];
        release_plan_err(&root, &[&args[..], more].concat())
    };
    let refused = |more: &[&str], why: &str| {
        let (code, out, err) = run(more);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
        assert!(err.contains(why), "no {why:?} in: {err}");
    };
    let flags = ["--no-intel-mac", "--no-readme"];

    refused(&flags, "no SHA256SUMS and no *.sha256");
    let mac_sum = format!("{}  {mac}\n", sha(&mac));
    write(&format!("{mac}.sha256"), &mac_sum);
    refused(&flags, "no checksum for");
    for (digit, target) in [("2", "aarch64-unknown-linux-musl"), ("3", "x86_64-unknown-linux-musl")] {
        write(&format!("{}.sha256", archive(target)), &format!("{}  {}\n", digit.repeat(64), archive(target)));
    }
    refused(&["--no-readme"], "--no-intel-mac");
    refused(&["--no-intel-mac"], "--no-readme");
    let (code, out, err) = run(&flags);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(&format!("{mac}\"\n  sha256 \"{}\"", sha(&mac))) && !out.contains("README"), "{out}");
    // `--out` writes the same, and a refusal leaves the file that is there.
    assert_eq!(run(&[&flags[..], &["--out", "my-tool.rb"]].concat()), (Some(0), String::new(), String::new()));
    let written = || std::fs::read_to_string(root.join("my-tool.rb")).expect("read");
    assert_eq!(written(), out);

    // A second source that agrees is fine; one that doesn't is refused.
    write("SHA256SUMS", &mac_sum);
    assert_eq!(run(&flags).0, Some(0));
    write("SHA256SUMS", &format!("{}  {mac}\n", "4".repeat(64)));
    refused(&[&flags[..], &["--out", "my-tool.rb"]].concat(), "says");
    assert_eq!(written(), out);
    std::fs::remove_file(root.join("dist/SHA256SUMS")).expect("remove");
    // A checksum file that names another file than its own.
    write("other.tar.gz.sha256", &mac_sum);
    refused(&flags, "not other.tar.gz");
    std::fs::remove_file(root.join("dist/other.tar.gz.sha256")).expect("remove");
    // An archive without its checksum could be the one to take.
    let gnu = archive("x86_64-unknown-linux-gnu");
    write(&gnu, "");
    refused(&flags, "but no checksum for it");
    std::fs::remove_file(root.join("dist").join(&gnu)).expect("remove");
    // The archive isn't what its checksum says, or doesn't hold the binary.
    write(&format!("{mac}.sha256"), &format!("{}  {mac}\n", "4".repeat(64)));
    refused(&flags, "its checksum says");
    std::fs::rename(root.join("my-tool"), root.join("other")).expect("rename");
    let tar = Command::new("tar").arg("-czf").arg(root.join("dist").join(&mac)).arg("-C").arg(&root).arg("other").status();
    assert!(tar.expect("run tar").success());
    write(&format!("{mac}.sha256"), &format!("{}  {mac}\n", sha(&mac)));
    refused(&flags, "doesn't hold my-tool");
}

/// `notes` gives a version's section whole: a fence, a comment and a heading that names no release are body, and
/// whatever they hold, headings too, is not read as the section's end.
#[cfg(unix)]
#[test]
fn notes_keeps_fences_comments_and_other_headings_in_the_section() {
    let root = tool("notes-body", "0.1.0", "0.0.1");
    git(&root, &["tag", "v0.1.0"]);
    let changelog = "# Changelog\n\n## [Unreleased]\n\n- soon\n\n## [0.2.0] - 2026-12-17\n\n### Added\n\n- a thing\n\n\
                     ```sh\n# 1.1\n## [0.0.1]\n```\n\n   ~~~\n## [0.0.2]\n   ~~~\n\n<!--\n## [0.0.3]\n-->\n\n\
                     ## Notes\n\nsee below\n\n## [0.1.0] - 2026-01-01\n\n- first\n";
    std::fs::write(root.join("CHANGELOG.md"), changelog).expect("write");
    std::fs::write(root.join("src/main.rs"), "fn main() { println!(); }\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "Add a thing"]);
    let (code, out) = release_plan(&root, &["notes", "--tag", "v0.2.0", "--rev", "HEAD"]);
    assert_eq!(code, Some(0));
    let section = "### Added\n\n- a thing\n\n```sh\n# 1.1\n## [0.0.1]\n```\n\n   ~~~\n## [0.0.2]\n   ~~~\n\n<!--\n## [0.0.3]\n-->\n\n\
                   ## Notes\n\nsee below\n";
    assert!(out.starts_with(&format!("{section}\n## Changes since v0.1.0\n\n")), "{out}");
    assert!(!out.contains("- first") && !out.contains("- soon"), "{out}");
}

/// `init environments` keeps an environment's rules, turns on custom branch policies, and adds only the missing
/// ones; `init first-publish` publishes only never-published crates and prints the trusted-publisher steps.
#[cfg(unix)]
#[test]
fn init_sets_up_the_environments_and_the_first_publish() {
    let root = repo("init");
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let bin = fake_gh(&root);
    let path = PathBuf::from(format!("{}:/usr/bin:/bin", bin.display()));
    let fx = root.join("fake-gh");
    let write = |name: &str, text: &str| std::fs::write(fx.join(name), text).expect("write fixture");
    let run = |args: &[&str], envs: &[(&str, &str)]| release_plan_with_path(&root, args, &path, envs);
    let calls = || std::fs::read_to_string(fx.join("calls.log")).unwrap_or_default();

    // An environment with a wait timer and a reviewer, no custom policies, and only the `main` policy.
    write(
        "environment.json",
        r#"{"protection_rules":[{"type":"wait_timer","wait_timer":5},{"type":"required_reviewers","prevent_self_review":true,"reviewers":[{"reviewer":{"type":"User","id":9}}]}],"deployment_branch_policy":{"custom_branch_policies":false}}"#,
    );
    write("branch-policies.json", r#"{"branch_policies":[{"type":"branch","name":"main"}]}"#);
    // Pinned: Actions sets GITHUB_REPOSITORY, which would name this repository rather than the fixture's.
    let (code, out, err) = run(&["init", "environments"], &[("GITHUB_REPOSITORY", "example/repo")]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "release: branch main, tag v*\ncrates-io: branch main, tag v*\n");
    let put = std::fs::read_to_string(fx.join("body-repos_example_repo_environments_release.json")).expect("read PUT body");
    assert!(put.contains("\"wait_timer\":5") && put.contains("\"prevent_self_review\":true") && put.contains("\"id\":9"), "{put}");
    assert!(put.contains("\"custom_branch_policies\":true"), "{put}");
    assert!(calls().contains("-f name=v*") && !calls().contains("-f name=main"), "only the missing policy is posted: {}", calls());

    // Custom policies already: no PUT again (the PUT would replace its rules).
    write("environment.json", r#"{"deployment_branch_policy":{"custom_branch_policies":true}}"#);
    std::fs::remove_file(fx.join("body-repos_example_repo_environments_release.json")).expect("rm");
    std::fs::write(fx.join("calls.log"), "").expect("clear");
    let (code, _, err) = run(&["init", "environments"], &[("GITHUB_REPOSITORY", "example/repo")]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!fx.join("body-repos_example_repo_environments_release.json").exists(), "no PUT");
    assert!(!calls().contains("--method PUT"), "{}", calls());

    // The first crates.io publish: only the crates the index has never seen, then where to add each publisher.
    let cargo = fake_cargo(&root);
    write_publish_metadata(&root);
    let index = root.join("fake-index");
    for (path, vers) in [("al/ph/alpha", "0.2.0"), ("ga/mm/gamma", "0.3.0")] {
        let file = index.join(path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(file, format!("{{\"name\":\"x\",\"vers\":\"{vers}\"}}\n")).expect("write index");
    }
    let envs = [("CARGO", cargo.to_str().expect("cargo path")), ("GITHUB_REPOSITORY", "example/repo")];
    let index = index.to_str().expect("index path");
    std::fs::write(root.join("fake-cargo/calls.log"), "").expect("clear");
    let (code, out, err) = run(&["init", "first-publish", "--index", index], &envs);
    assert_eq!(code, Some(0), "{err}");
    let calls = std::fs::read_to_string(root.join("fake-cargo/calls.log")).expect("calls");
    assert!(calls.contains("publish --locked -p zeta"), "only the never-published one: {calls}");
    assert!(!calls.contains("-p alpha"), "{calls}");
    assert!(out.contains("Never published (1): zeta"), "{out}");
    assert!(out.contains("Repository owner: example   Repository name: repo"), "{out}");
    assert!(out.contains("https://crates.io/crates/zeta/settings/new-trusted-publisher"), "{out}");
    // Everything published: nothing to publish, the instructions still print.
    std::fs::create_dir_all(index_root(&root).join("ze/ta")).expect("mkdir");
    std::fs::write(index_root(&root).join("ze/ta/zeta"), "{\"name\":\"zeta\",\"vers\":\"0.6.0\"}\n").expect("write index");
    let (code, out, _) = run(&["init", "first-publish", "--index", index], &envs);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("Every publishable crate is already on crates.io."), "{out}");
}

/// The local index directory `init`'s test reads (`repo` is in `CARGO_TARGET_TMPDIR`).
#[cfg(unix)]
fn index_root(root: &Path) -> PathBuf {
    root.join("fake-index")
}

/// `package` makes the archive this binary goes in, and `smoke` verifies, unpacks and runs it, as a user would.
#[cfg(unix)]
#[test]
fn package_makes_an_archive_smoke_verifies_and_runs_it() {
    let root = tool("package-smoke", "0.4.0", "0.3.0");
    let bin = env!("CARGO_BIN_EXE_release-plan");
    let printed = Command::new(bin).arg("--version").output().expect("version");
    let number = String::from_utf8_lossy(&printed.stdout).split_whitespace().nth(1).expect("a version").to_owned();
    let target = "x86_64-unknown-linux-gnu";
    let name = format!("release-plan-{number}-{target}");
    let file = format!("{name}.tar.gz");

    let (code, out) = release_plan(
        &root,
        &[
            "package",
            "--label",
            &number,
            "--target",
            target,
            "--binary",
            bin,
            "--file",
            "README.md",
            "--file",
            "Cargo.toml",
            "--prefix",
            "release-plan",
        ],
    );
    assert_eq!((code, out.as_str()), (Some(0), format!("archive=dist/{file}\n").as_str()));
    let listed = Command::new("tar").arg("-tzf").arg(root.join("dist").join(&file)).output().expect("tar");
    let entries: Vec<String> = String::from_utf8_lossy(&listed.stdout).lines().map(str::to_owned).collect();
    // One top-level directory, its entries in sorted order whatever the filesystem's is.
    assert_eq!(entries, [format!("{name}/Cargo.toml"), format!("{name}/README.md"), format!("{name}/release-plan")]);

    // SHA256SUMS as the release writes it, then the smoke check of the archive.
    let hashed = Command::new("sha256sum").arg(root.join("dist").join(&file)).output();
    let hashed = match hashed {
        Ok(out) if out.status.success() => out,
        _ => Command::new("shasum").args(["-a", "256"]).arg(root.join("dist").join(&file)).output().expect("shasum"),
    };
    let sha = String::from_utf8_lossy(&hashed.stdout).split_whitespace().next().expect("a sha").to_owned();
    std::fs::write(root.join("dist/SHA256SUMS"), format!("{sha}  {file}\n")).expect("write");
    let smoke_args = ["smoke", "--dist", "dist", "--label", &number, "--version", &number, "--target", target, "--prefix", "release-plan"];
    assert_eq!(release_plan(&root, &smoke_args), (Some(0), format!("smoke OK: {file}\n")));
    // A version the archive doesn't print is refused, and so is a checksum that isn't its own.
    let mut wrong = smoke_args;
    wrong[5] = "9.9.9";
    assert_eq!(release_plan(&root, &wrong).0, Some(2));
    std::fs::write(root.join("dist/SHA256SUMS"), format!("{}  {file}\n", "0".repeat(64))).expect("write");
    assert_eq!(release_plan(&root, &smoke_args).0, Some(2));
}

/// Two files of one name would be one file in the archive, so they are refused.
#[test]
fn package_refuses_two_files_of_one_name() {
    let root = tool("package-twice", "0.4.0", "0.3.0");
    std::fs::create_dir_all(root.join("docs")).expect("mkdir");
    std::fs::write(root.join("docs/README.md"), "another\n").expect("write");
    let args = ["package", "--label", "1", "--target", "x86_64-unknown-linux-gnu", "--binary", "Cargo.toml", "--file", "README.md"];
    assert_eq!(release_plan(&root, &args).0, Some(0));
    assert_eq!(release_plan(&root, &[&args[..], &["--file", "docs/README.md"]].concat()).0, Some(2));
}

/// Writes `SHA256SUMS` in `dist` for `file`, as the release does.
#[cfg(unix)]
fn write_sums(dist: &Path, file: &str) {
    let hash = |tool: &str, args: &[&str]| Command::new(tool).args(args).arg(dist.join(file)).output().ok().filter(|o| o.status.success());
    let out = hash("sha256sum", &[]).or_else(|| hash("shasum", &["-a", "256"])).expect("a SHA-256 tool");
    let sha = String::from_utf8_lossy(&out.stdout).split_whitespace().next().expect("a sha").to_owned();
    std::fs::write(dist.join("SHA256SUMS"), format!("{sha}  {file}\n")).expect("write");
}

/// What a stand-in for a Rune app does to say it is ready: the receipt `$1`, by its own process.
#[cfg(unix)]
const RECEIPT: &str = r#"receipt() { printf '{"pid":%s,"bundle_id":"%s","ready_ms":412,"rune":"0.1.0"}\n' "$$" "$1" > "$RUNE_READY_DIR/.t"; mv "$RUNE_READY_DIR/.t" "$RUNE_READY_DIR/$1.$$"; }
"#;

/// A stand-in for a desktop app, which is a script, packaged for `target` and smoke tested.
#[cfg(unix)]
struct DesktopSmoke {
    root: PathBuf,
    path: PathBuf,
    target: &'static str,
}

#[cfg(unix)]
impl DesktopSmoke {
    /// `xvfb-run` is a script too, that starts the app as a child and takes its time after it, as the real one does.
    fn new(name: &str, target: &'static str) -> Self {
        let root = tool(name, "0.4.0", "0.3.0");
        std::fs::create_dir_all(root.join("bin")).expect("mkdir");
        let path = PathBuf::from(format!("{}:{}", root.join("bin").display(), std::env::var("PATH").unwrap_or_default()));
        let new = Self { root, path, target };
        new.script("bin/xvfb-run", "[ \"$1\" = -a ] || exit 9\nshift\n\"$@\"\nstatus=$?\nsleep 1.5\nexit $status\n");
        new
    }

    fn script(&self, path: &str, text: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let path = self.root.join(path);
        std::fs::write(&path, format!("#!/bin/sh\n{text}")).expect("write");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn args<'a>(&self, own: &[&'a str]) -> Vec<&'a str> {
        let app = ["--label", "0.4.0", "--target", self.target, "--prefix", "demo-app", "--app", "Demo", "--bundle-id", "com.example.demo"];
        [own, &app].concat()
    }

    fn file(&self) -> String {
        format!("demo-app-0.4.0-{}.tar.gz", self.target)
    }

    /// The exit code, stdout and stderr for an app that does `body`, which must not run any more afterwards.
    fn run(&self, body: &str, timeout: &str) -> (Option<i32>, String, String) {
        let pid_file = self.root.join("pid");
        self.script("app", &format!("{RECEIPT}echo $$ > '{}'\n{body}\n", pid_file.display()));
        let package = self.args(&["package", "--binary", "app", "--version", "0.4.0"]);
        assert_eq!(release_plan(&self.root, &package), (Some(0), format!("archive=dist/{}\n", self.file())));
        write_sums(&self.root.join("dist"), &self.file());
        let smoke = self.args(&["smoke", "--timeout", timeout]);
        let result = release_plan_with_path(&self.root, &smoke, &self.path, &[("VK_ICD_FILENAMES", "/none.json")]);
        let pid = std::fs::read_to_string(&pid_file).expect("the app ran").trim().to_owned();
        let running = Command::new("ps").args(["-p", &pid, "-o", "stat="]).output().expect("ps");
        let stat = String::from_utf8_lossy(&running.stdout).trim().to_owned();
        assert!(stat.is_empty() || stat.starts_with('Z'), "the app still runs ({stat}) after: {body}");
        result
    }

    fn passes(&self, body: &str) {
        let (code, out, err) = self.run(body, "60");
        assert_eq!((code, out), (Some(0), format!("smoke OK: {} was ready after 412 ms\n", self.file())), "{body}: {err}");
    }

    fn fails(&self, body: &str, timeout: &str, why: &str) {
        let (code, out, err) = self.run(body, timeout);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{body}: {err}");
        assert!(err.contains(why), "{body}: {err}");
    }
}

/// A desktop app for Linux: packaged like a tool, launched through `xvfb-run` until its receipt is there.
#[cfg(unix)]
#[test]
fn smoke_launches_a_desktop_app_until_it_is_ready_and_stops_it() {
    let smoke = DesktopSmoke::new("desktop-smoke", "x86_64-unknown-linux-gnu");
    smoke.passes("receipt demo-app; exec sleep 100");
    smoke.fails("echo boom >&2; exit 3", "60", "boom");
    smoke.fails("exit 3", "60", "exited before it was seen ready");
    smoke.fails("exec sleep 100", "1", "no ready receipt for demo-app within 1 s");
    smoke.fails("receipt another-app; exec sleep 100", "1", "there is another-app.");
    smoke.fails("echo '{}' > \"$RUNE_READY_DIR/demo-app.$$\"; exec sleep 100", "60", "is for process null");

    // Nothing is launched from an archive that isn't the one listed.
    std::fs::write(smoke.root.join("dist/SHA256SUMS"), format!("{}  {}\n", "0".repeat(64), smoke.file())).expect("write");
    std::fs::remove_file(smoke.root.join("pid")).expect("remove");
    assert_eq!(release_plan(&smoke.root, &smoke.args(&["smoke"])).0, Some(2));
    assert!(!smoke.root.join("pid").exists());
}

/// A receipt isn't enough: the app has to stay, whether it is launched directly or `xvfb-run` outlives it.
#[cfg(unix)]
#[test]
fn smoke_fails_an_app_that_exits_right_after_its_receipt() {
    for (name, target) in [("desktop-exits-x", "x86_64-unknown-linux-gnu"), ("desktop-exits-direct", "x86_64-unknown-freebsd")] {
        let smoke = DesktopSmoke::new(name, target);
        smoke.fails("receipt demo-app; sleep 0.3; exit 1", "60", "exited right after it was ready");
        smoke.fails("receipt demo-app; sleep 0.3; exit 0", "60", "exited right after it was ready");
        smoke.passes("receipt demo-app; exec sleep 100");
    }
}

/// The app gets TERM and the time to act on it, and KILL if it doesn't listen.
#[cfg(unix)]
#[test]
fn smoke_lets_the_app_tidy_up_before_it_is_killed() {
    let smoke = DesktopSmoke::new("desktop-stop", "x86_64-unknown-linux-gnu");
    let tidied = smoke.root.join("tidied");
    let body = format!("trap 'sleep 0.3; echo > \"{}\"; exit' TERM\nreceipt demo-app; while :; do sleep 0.1; done", tidied.display());
    smoke.passes(&body);
    assert!(tidied.exists());
    smoke.passes("trap '' TERM; receipt demo-app; while :; do sleep 1; done");
}

/// An app for macOS: a signed `.app` with its Info.plist in a zip, launched from there. macOS only, as `codesign` is.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_app_is_bundled_signed_and_launched() {
    let root = tool("desktop-mac", "0.4.0", "0.3.0");
    let names = ["--label", "0.4.0-rc.1", "--target", "aarch64-apple-darwin", "--prefix", "demo-app"];
    let app = ["--app", "Demo", "--bundle-id", "com.example.demo"];
    let name = "demo-app-0.4.0-rc.1-aarch64-apple-darwin";
    let package = |binary: &str| {
        let own = ["package", "--binary", binary, "--version", "0.4.0-rc.1", "--min-macos", "12.0", "--file", "README.md"];
        assert_eq!(release_plan(&root, &[&own[..], &names, &app].concat()), (Some(0), format!("archive=dist/{name}.zip\n")));
        write_sums(&root.join("dist"), &format!("{name}.zip"));
    };
    let ok = |tool: &str, args: &[&str]| {
        let out = Command::new(tool).args(args).current_dir(&root).output().expect(tool);
        assert!(out.status.success(), "{tool} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    // A real executable: the bundle's signature and Info.plist hold after the way through the zip.
    package(env!("CARGO_BIN_EXE_release-plan"));
    ok("ditto", &["-x", "-k", &format!("dist/{name}.zip"), "out"]);
    let bundle = format!("out/{name}/Demo.app");
    assert!(root.join("out").join(name).join("README.md").is_file());
    ok("codesign", &["--verify", "--strict", &bundle]);
    let plist = |key: &str| ok("plutil", &["-extract", key, "raw", &format!("{bundle}/Contents/Info.plist")]);
    assert_eq!(plist("CFBundleIdentifier"), "com.example.demo");
    assert_eq!((plist("CFBundleShortVersionString"), plist("LSMinimumSystemVersion")), ("0.4.0".into(), "12.0".into()));

    // A file by the bundle's name has no place beside it.
    std::fs::write(root.join("Demo.app"), "").expect("write");
    let own = ["package", "--binary", "README.md", "--version", "0.4.0", "--file", "Demo.app"];
    assert_eq!(release_plan(&root, &[&own[..], &names, &app].concat()).0, Some(2));

    // The receipt has to be the launched process's own.
    let smoke = |body: &str, timeout: &str| {
        std::fs::write(root.join("app"), format!("#!/bin/sh\n{RECEIPT}{body}\n")).expect("write");
        ok("chmod", &["755", "app"]);
        package("app");
        release_plan(&root, &[&["smoke", "--timeout", timeout][..], &names, &app].concat())
    };
    assert_eq!(
        smoke("receipt com.example.demo; exec sleep 100", "60"),
        (Some(0), format!("smoke OK: {name}.zip was ready after 412 ms\n"))
    );
    assert_eq!(
        smoke(
            r#"echo '{"pid":1,"bundle_id":"com.example.demo","ready_ms":1}' > "$RUNE_READY_DIR/com.example.demo.1"; exec sleep 100"#,
            "1"
        ),
        (Some(2), String::new())
    );
}

/// Stopping `smoke` stops the app too, though it is in a process group of its own.
#[cfg(unix)]
#[test]
fn an_interrupted_smoke_stops_the_app() {
    let smoke = DesktopSmoke::new("desktop-interrupt", "x86_64-unknown-linux-gnu");
    // The app stops the smoke test that waits for it, whose PID the stand-in for xvfb-run has as its parent.
    smoke.script("bin/xvfb-run", "shift\nSMOKE=$PPID \"$@\"\n");
    smoke.fails("kill -TERM $SMOKE; exec sleep 100", "60", "interrupted");
    smoke.fails("kill -HUP $SMOKE; exec sleep 100", "60", "interrupted");
}

/// `release` opens the release pull request: guard first, then the version, the changelog and the branch, against
/// a real origin and a fake gh.
#[cfg(unix)]
#[test]
fn release_opens_the_release_pull_request() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("release-pr");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    git(&root, &["init", "-q"]);
    // The binary commits, and a CI runner has no git identity of its own.
    git(&root, &["config", "user.name", "t"]);
    git(&root, &["config", "user.email", "t@example.invalid"]);
    let write = |path: &str, text: &str| {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(full, text).expect("write");
    };
    write("Cargo.toml", "[package]\nname = \"my-tool\"\nversion = \"0.4.0\"\nedition = \"2024\"\n");
    write("Cargo.lock", "version = 4\n\n[[package]]\nname = \"my-tool\"\nversion = \"0.4.0\"\n");
    write("src/main.rs", "fn main() {}\n");
    write("CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- an unreleased fix\n\n## [0.3.0] - 2026-01-01\n\n- first\n");
    write("changelog.d/x.added.md", "- a fragment\n");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "initial"]);
    git(&root, &["checkout", "-q", "-B", "main"]);
    let bare = root.with_file_name("release-pr-origin.git");
    let _ = std::fs::remove_dir_all(&bare);
    std::fs::create_dir_all(&bare).expect("mkdir");
    git(&bare, &["init", "-q", "--bare"]);
    git(&root, &["remote", "add", "origin", bare.to_str().expect("UTF-8")]);
    git(&root, &["push", "-q", "origin", "main"]);
    let bin = fake_gh(&root);
    // The real PATH after the fake gh: this test runs real cargo and git.
    let path = PathBuf::from(format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));
    let fx = root.join("fake-gh");
    std::fs::write(fx.join("prcreate.txt"), "https://github.com/example/repo/pull/77\n").expect("write");
    let run = |args: &[&str]| release_plan_with_path(&root, args, &path, &[("GITHUB_REPOSITORY", "example/repo")]);
    let read = |path: &str| std::fs::read_to_string(root.join(path)).expect("read");
    let remote_branch = |name: &str| {
        let out =
            Command::new("git").args(["ls-remote", bare.to_str().expect("UTF-8"), &format!("refs/heads/{name}")]).output().expect("git");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    // A dirty tree is refused before anything else.
    write("dirty.txt", "x");
    let (code, out, err) = run(&["release", "0.5.0"]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(err.contains("working tree is not clean"), "{err}");
    std::fs::remove_file(root.join("dirty.txt")).expect("rm");

    // The release: the version and the changelog on release/v0.5.0, pushed, and the pull request opened.
    let (code, out, err) = run(&["release", "0.5.0", "--date", "2026-12-17"]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, "pr=https://github.com/example/repo/pull/77\n");
    assert!(read("Cargo.toml").contains("version = \"0.5.0\""));
    assert!(read("Cargo.lock").contains("version = \"0.5.0\""), "the lockfile is refreshed");
    let changelog = read("CHANGELOG.md");
    assert!(changelog.contains("## [0.5.0] - 2026-12-17"), "{changelog}");
    assert!(changelog.contains("- an unreleased fix") && changelog.contains("- a fragment"), "{changelog}");
    assert!(!root.join("changelog.d/x.added.md").exists(), "the fragments are folded in and deleted");
    assert!(!remote_branch("release/v0.5.0").is_empty(), "the branch is pushed");
    let created = read("fake-gh/pr-create.txt");
    assert!(
        created.contains("Release v0.5.0") && created.contains("--base main") && created.contains("--head release/v0.5.0"),
        "{created}"
    );
    assert!(created.contains("Merge once the Release workflow"), "the body carries the note: {created}");

    // A tag that exists is refused: tags never move.
    git(&root, &["tag", "v0.6.0"]);
    let (code, _, err) = run(&["release", "0.6.0"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("tags are immutable"), "{err}");
}

/// `preflight` names unpublished crates as an error for a release and a warning for a dry run, and a missing
/// environment always as a warning.
#[cfg(unix)]
#[test]
fn preflight_checks_the_release_setup() {
    let root = repo("preflight");
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let bin = fake_gh(&root);
    let path = PathBuf::from(format!("{}:/usr/bin:/bin", bin.display()));
    let fx = root.join("fake-gh");
    let cargo = fake_cargo(&root);
    std::fs::write(
        root.join("fake-cargo/metadata.json"),
        r#"{"packages":[{"id":"a","name":"alpha","version":"0.2.0","publish":null}],"workspace_members":["a"]}"#,
    )
    .expect("write");
    let index = root.join("fake-index");
    std::fs::create_dir_all(index.join("al/ph")).expect("mkdir");
    let envs = [("CARGO", cargo.to_str().expect("cargo path"))];
    let run = |args: &[&str]| release_plan_with_path(&root, args, &path, &envs);
    let index_arg = index.to_str().expect("index path");
    std::fs::write(fx.join("environment.json"), "{}").expect("write");

    // Never published: an error for a release, a warning for a dry run.
    let (code, out, _) = run(&["preflight", "error", "--index", index_arg]);
    assert_eq!(code, Some(1));
    assert!(out.contains("::error::crates never published: alpha - "), "{out}");
    let (code, out, _) = run(&["preflight", "warning", "--index", index_arg]);
    assert_eq!(code, Some(0));
    assert!(out.contains("::warning::crates never published: alpha"), "{out}");

    // Published, environments present: all is well.
    std::fs::write(index.join("al/ph/alpha"), "{\"name\":\"alpha\",\"vers\":\"0.1.0\"}\n").expect("write");
    let (code, out, _) = run(&["preflight", "error", "--index", index_arg]);
    assert_eq!(code, Some(0));
    assert_eq!(out, "release setup: ok (release crates-io; every publishable crate is on crates.io)\n");

    // A missing environment is a warning, and never fails the run.
    std::fs::write(fx.join("env-404"), "").expect("write");
    let (code, out, _) = run(&["preflight", "error", "--index", index_arg]);
    assert_eq!(code, Some(0));
    assert!(out.contains("::warning::environment 'release' is missing"), "{out}");
    assert!(out.contains("::warning::environment 'crates-io' is missing"), "{out}");

    // Not error or warning is a usage error.
    assert_eq!(run(&["preflight", "loud", "--index", index_arg]).0, Some(2));
}

/// `advance` keeps a branch at C, fast-forward only, against a real origin.
#[test]
fn advance_moves_a_branch_forward_only() {
    let root = repo("advance");
    let bare = root.with_file_name("advance-origin.git");
    let _ = std::fs::remove_dir_all(&bare);
    std::fs::create_dir_all(&bare).expect("mkdir");
    git(&bare, &["init", "-q", "--bare"]);
    git(&root, &["remote", "add", "origin", bare.to_str().expect("UTF-8")]);
    // The runner's git may start on `master`: name the branch, so the default-branch case below is tested.
    git(&root, &["checkout", "-q", "-B", "main"]);
    git(&root, &["push", "-q", "origin", "main"]);
    let (tip, mid) = (head(&root, "HEAD"), head(&root, "HEAD^"));
    let remote_tip = |branch: &str| {
        let out =
            Command::new("git").args(["ls-remote", bare.to_str().expect("UTF-8"), &format!("refs/heads/{branch}")]).output().expect("git");
        let text = String::from_utf8_lossy(&out.stdout);
        text.split_whitespace().next().map(str::to_owned)
    };
    let list = format!("{tip} 3 failure\n{mid} 2 success\n");
    std::fs::write(root.join("commits.txt"), &list).expect("write commits");
    let run = |branch: &str| release_plan(&root, &["advance", "--branch", branch, "--commits", "commits.txt"]);

    // No branch: made at C.
    let (code, out) = run("green");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=create") && out.contains(&format!("to={mid}")), "{out}");
    assert_eq!(remote_tip("green").as_deref(), Some(mid.as_str()));

    // Again: nothing.
    let (code, out) = run("green");
    assert_eq!(code, Some(0));
    assert!(out.contains("action=none"), "{out}");
    assert_eq!(remote_tip("green").as_deref(), Some(mid.as_str()));

    // A branch ahead of C (on the tip): refused, never moved backwards.
    git(&root, &["checkout", "-q", "-B", "ahead", &tip]);
    git(&root, &["push", "-q", "origin", "ahead"]);
    git(&root, &["checkout", "-q", "main"]);
    let (code, out) = run("ahead");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=refuse") && out.contains("backwards"), "{out}");
    assert_eq!(remote_tip("ahead").as_deref(), Some(tip.as_str()));

    // Another branch that is not on this history: refused, it could be a rewrite.
    git(&root, &["checkout", "-q", "-b", "side", &mid]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "side"]);
    git(&root, &["push", "-q", "origin", "side"]);
    git(&root, &["checkout", "-q", "main"]);
    let (code, out) = run("side");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=refuse"), "{out}");

    // The default branch is never pushed to.
    let (code, out) = run("main");
    assert_eq!((code, out.as_str()), (Some(2), ""));

    // No green commit at all: refused.
    std::fs::write(root.join("red.txt"), format!("{tip} 3 failure\n{mid} 2 failure\n")).expect("write");
    let (code, out) = release_plan(&root, &["advance", "--branch", "green", "--commits", "red.txt"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("action=refuse"), "{out}");
    assert_eq!(remote_tip("green").as_deref(), Some(mid.as_str()), "left where it was");
}

/// A Green run lists only the green tip, so the branch's commit is found with git instead of in the list.
#[test]
fn advance_finds_the_branch_in_git_when_the_list_is_only_the_tip() {
    let root = repo("advance-ancestry");
    let bare = root.with_file_name("advance-ancestry-origin.git");
    let _ = std::fs::remove_dir_all(&bare);
    std::fs::create_dir_all(&bare).expect("mkdir");
    git(&bare, &["init", "-q", "--bare"]);
    git(&root, &["remote", "add", "origin", bare.to_str().expect("UTF-8")]);
    git(&root, &["checkout", "-q", "-B", "main"]);
    for n in 0..4 {
        git(&root, &["commit", "-q", "--allow-empty", "-m", &format!("c{n}")]);
    }
    git(&root, &["push", "-q", "origin", "main"]);
    let (tip, behind2, behind1) = (head(&root, "HEAD"), head(&root, "HEAD~2"), head(&root, "HEAD~1"));
    let remote_tip = |branch: &str| {
        let out =
            Command::new("git").args(["ls-remote", bare.to_str().expect("UTF-8"), &format!("refs/heads/{branch}")]).output().expect("git");
        String::from_utf8_lossy(&out.stdout).split_whitespace().next().map(str::to_owned)
    };
    let publish = |branch: &str, sha: &str| git(&root, &["push", "-q", "-f", "origin", &format!("{sha}:refs/heads/{branch}")]);
    let list = |dir: &Path, text: &str| std::fs::write(dir.join("commits.txt"), text).expect("write");
    let run = |dir: &Path, branch: &str| release_plan(dir, &["advance", "--branch", branch, "--commits", "commits.txt"]);
    list(&root, &format!("{tip} 9 success\n"));

    // Two first-parent commits behind the only listed, green tip: moves.
    publish("green", &behind2);
    git(&root, &["fetch", "-q", "origin"]);
    let (code, out) = run(&root, "green");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=move") && out.contains(&format!("to={tip}")), "{out}");
    assert_eq!(remote_tip("green").as_deref(), Some(tip.as_str()));
    // Already on the tip: nothing.
    let (_, out) = run(&root, "green");
    assert!(out.contains("action=none"), "{out}");

    // Diverged: refused, left alone.
    git(&root, &["checkout", "-q", "-b", "side", &behind1]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "side"]);
    let side = head(&root, "HEAD");
    git(&root, &["checkout", "-q", "main"]);
    publish("side", &side);
    // Ahead of the target: refused.
    publish("ahead", &tip);
    for (branch, word, was, target) in [("side", "rewrite", &side, &tip), ("ahead", "backwards", &tip, &behind1)] {
        list(&root, &format!("{target} 9 success\n"));
        git(&root, &["fetch", "-q", "origin"]);
        let (code, out) = run(&root, branch);
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("action=refuse") && out.contains(word), "{out}");
        assert_eq!(remote_tip(branch).as_deref(), Some(was.as_str()));
    }

    // A shallow clone can't tell, so it refuses, with the reason.
    let shallow = root.with_file_name("advance-ancestry-shallow");
    let _ = std::fs::remove_dir_all(&shallow);
    let url = format!("file://{}", bare.to_str().expect("UTF-8"));
    git(&root, &["clone", "-q", "--depth=1", "--branch", "main", &url, shallow.to_str().expect("UTF-8")]);
    git(&shallow, &["fetch", "-q", "--depth=1", "origin", "+refs/heads/side:refs/remotes/origin/side"]);
    publish("old", &behind2);
    git(&shallow, &["fetch", "-q", "--depth=1", "origin", "+refs/heads/old:refs/remotes/origin/old"]);
    list(&shallow, &format!("{tip} 9 success\n"));
    let (code, out) = run(&shallow, "old");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=refuse") && out.contains("shallow"), "{out}");
    assert_eq!(remote_tip("old").as_deref(), Some(behind2.as_str()));
}

/// The branch only moves to a C on main's first-parent history, as origin has it.
#[test]
fn advance_refuses_a_c_that_is_not_on_mains_first_parent_history() {
    let root = repo("advance-main");
    let bare = root.with_file_name("advance-main-origin.git");
    let _ = std::fs::remove_dir_all(&bare);
    std::fs::create_dir_all(&bare).expect("mkdir");
    git(&bare, &["init", "-q", "--bare"]);
    git(&root, &["remote", "add", "origin", bare.to_str().expect("UTF-8")]);
    git(&root, &["checkout", "-q", "-B", "main"]);
    for n in 0..4 {
        git(&root, &["commit", "-q", "--allow-empty", "-m", &format!("c{n}")]);
    }
    git(&root, &["push", "-q", "origin", "main"]);
    let (c3, c1) = (head(&root, "HEAD"), head(&root, "HEAD~2"));
    let remote_tip = |branch: &str| {
        let out =
            Command::new("git").args(["ls-remote", bare.to_str().expect("UTF-8"), &format!("refs/heads/{branch}")]).output().expect("git");
        String::from_utf8_lossy(&out.stdout).split_whitespace().next().map(str::to_owned)
    };
    let list = |text: &str| std::fs::write(root.join("commits.txt"), text).expect("write");
    let run = |branch: &str| release_plan(&root, &["advance", "--branch", branch, "--commits", "commits.txt"]);
    git(&root, &["push", "-q", "origin", &format!("{c1}:refs/heads/green")]);

    // Main is rewritten to c1 plus a new commit; a late green run of the old c3 must not pull `green` onto it.
    git(&root, &["checkout", "-q", "-B", "rewritten", &c1]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "new1"]);
    git(&root, &["push", "-q", "-f", "origin", "rewritten:main"]);
    git(&root, &["fetch", "-q", "origin"]);
    git(&root, &["checkout", "-q", "main"]);
    list(&format!("{c3} 9 success\n"));
    let (code, out) = run("green");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=refuse") && out.contains("first-parent"), "{out}");
    assert_eq!(remote_tip("green").as_deref(), Some(c1.as_str()), "left where it was");
    // No branch yet: not created at it either.
    let (_, out) = run("fresh");
    assert!(out.contains("action=refuse") && out.contains("first-parent"), "{out}");
    assert_eq!(remote_tip("fresh"), None);

    // A C that is only a merge's second parent is on main's history, but not on its first-parent line.
    let new1 = head(&root, "rewritten");
    git(&root, &["checkout", "-q", "-B", "topic", &c1]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "topic"]);
    let topic = head(&root, "HEAD");
    git(&root, &["checkout", "-q", "-B", "merged", &new1]);
    git(&root, &["merge", "-q", "--no-ff", "-m", "merge topic", &topic]);
    git(&root, &["push", "-q", "-f", "origin", "merged:main"]);
    git(&root, &["fetch", "-q", "origin"]);
    list(&format!("{topic} 9 success\n"));
    let (code, out) = run("green");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=refuse") && out.contains("first-parent"), "{out}");
    assert_eq!(remote_tip("green").as_deref(), Some(c1.as_str()));
    // The merge itself is on the first-parent line: moves.
    list(&format!("{} 9 success\n", head(&root, "merged")));
    let (_, out) = run("green");
    assert!(out.contains("action=move"), "{out}");
    assert_eq!(remote_tip("green"), Some(head(&root, "merged")));

    // Main unreadable (gone from origin, and from here): can't tell, so refused.
    git(&bare, &["config", "receive.denyDeleteCurrent", "ignore"]);
    git(&root, &["push", "-q", "origin", ":main"]);
    git(&root, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let (_, out) = run("fresh");
    assert!(out.contains("action=refuse") && out.contains("can't tell"), "{out}");
    assert_eq!(remote_tip("fresh"), None);
}

/// A branch ref that is there but unreadable is an error, never "no branch": only a missing one is made.
#[test]
fn advance_does_not_take_an_unreadable_branch_for_no_branch() {
    let root = repo("advance-unreadable");
    let bare = root.with_file_name("advance-unreadable-origin.git");
    let _ = std::fs::remove_dir_all(&bare);
    std::fs::create_dir_all(&bare).expect("mkdir");
    git(&bare, &["init", "-q", "--bare"]);
    git(&root, &["remote", "add", "origin", bare.to_str().expect("UTF-8")]);
    git(&root, &["checkout", "-q", "-B", "main"]);
    git(&root, &["push", "-q", "origin", "main"]);
    let tip = head(&root, "HEAD");
    std::fs::write(root.join("commits.txt"), format!("{tip} 9 success\n")).expect("write");
    let run = |branch: &str| release_plan(&root, &["advance", "--branch", branch, "--commits", "commits.txt"]);
    let remote_has = |branch: &str| {
        let out =
            Command::new("git").args(["ls-remote", bare.to_str().expect("UTF-8"), &format!("refs/heads/{branch}")]).output().expect("git");
        !out.stdout.is_empty()
    };
    let loose = |branch: &str| root.join(".git/refs/remotes/origin").join(branch);
    std::fs::create_dir_all(loose("x").parent().expect("dir")).expect("mkdir");

    // Garbage and empty: an error, nothing pushed.
    for (branch, content) in [("garbage", "not a sha\n"), ("empty", "")] {
        std::fs::write(loose(branch), content).expect("write ref");
        let (code, out) = run(branch);
        assert_eq!(code, Some(2), "{branch}: {out}");
        assert!(!out.contains("action=create") && !remote_has(branch), "{branch}: {out}");
        std::fs::remove_file(loose(branch)).expect("remove ref");
    }
    // Missing: made at C.
    let (code, out) = run("fresh");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=create") && remote_has("fresh"), "{out}");
    // Packed (no loose file) and at C: read, nothing to do.
    git(&root, &["fetch", "-q", "origin"]);
    git(&root, &["pack-refs", "--all"]);
    assert!(!loose("fresh").exists());
    let (code, out) = run("fresh");
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("action=none"), "{out}");
}

/// The commands there were before `changelog`, unchanged, and `changelog`'s own.
#[test]
fn the_commands_are_listed() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let commands = |args: &[&str]| -> Vec<String> {
        let help = release_plan(root, args).1;
        let list = help.split("Commands:\n").nth(1).expect("a command list").to_owned();
        list.lines().take_while(|l| l.starts_with("  ")).filter_map(|l| l.split_whitespace().next()).map(str::to_owned).collect()
    };
    let top = [
        "tag",
        "push",
        "pr",
        "manual",
        "check",
        "advance",
        "pick",
        "lock",
        "bump",
        "scope",
        "changelog",
        "gather",
        "publish",
        "publish-crate",
        "license",
        "set-version",
        "brew",
        "release",
        "init",
        "preflight",
        "binstall",
        "package",
        "smoke",
        "notes",
        "attest",
        "help",
    ];
    assert_eq!(commands(&["--help"]), top);
    assert_eq!(
        commands(&["publish", "--help"]),
        ["list", "pending", "package", "semver", "released", "api", "publish", "unpublished", "help"]
    );
    assert_eq!(commands(&["changelog", "--help"]), ["check", "cut", "section", "need", "help"]);
    assert_eq!(commands(&["gather", "--help"]), ["lock", "pick", "tag", "help"]);
    assert_eq!(commands(&["attest", "--help"]), ["keygen", "sign", "check", "help"]);
}

/// A repository with a gate and a list of signers on its base, a pull request that changed `src.rs` checked out, and
/// a key outside it.
#[cfg(unix)]
struct Attested {
    root: PathBuf,
    path: PathBuf,
    key: String,
    base: String,
}

#[cfg(unix)]
impl Attested {
    /// The gate plans `fmt` and `test`, once it has seen the base.
    fn new(name: &str) -> Self {
        let root = repo(name);
        let path = PathBuf::from(format!("{}:/usr/bin:/bin", fake_gh(&root).display()));
        let key = root.with_file_name(format!("{name}.pk8"));
        let _ = std::fs::remove_file(&key);
        let key = key.to_str().expect("UTF-8").to_owned();
        let (code, public) = release_plan(&root, &["attest", "keygen", &key]);
        assert_eq!((code, public.trim().len()), (Some(0), 64), "{public}");
        std::fs::create_dir_all(root.join("ci")).expect("mkdir");
        write(&root, "ci/attest-signers.txt", &format!("# who may sign\n{} Ada\n", public.trim()));
        let this = Self { root, path, key, base: String::new() };
        this.gate("git diff --quiet \"$PREPUSH_BASE\" -- src.rs || printf 'fmt\\ntest\\n'");
        this.commit("base");
        let this = Self { base: head(&this.root, "HEAD"), ..this };
        write(&this.root, "src.rs", "fn a() {}\n");
        this.commit("change");
        this
    }

    fn gate(&self, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(self.root.join("scripts")).expect("mkdir");
        let gate = self.root.join("scripts/prepush.sh");
        std::fs::write(&gate, format!("#!/bin/sh\n[ \"$1\" = --plan ] || exit 9\n{body}\n")).expect("write");
        std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn commit(&self, message: &str) {
        git(&self.root, &["add", "-A"]);
        git(&self.root, &["commit", "-qm", message]);
    }

    /// Signs HEAD, and has the API answer with that for it.
    fn publish(&self, checks: &str, result: &str) {
        let args = ["attest", "sign", "--key-file", &self.key, "--checks", checks, "--result", result];
        let (code, text, err) = release_plan_err(&self.root, &args);
        assert_eq!(code, Some(0), "{err}");
        self.answer("attestation", &text);
        self.name_ref();
    }

    fn name_ref(&self) {
        let (head, stored) = (head(&self.root, "HEAD"), "c".repeat(40));
        let refs = format!(r#"[{{"ref":"refs/attest/{head}","object":{{"sha":"{stored}","type":"commit"}}}}]"#);
        self.answer("refs-attest.json", &refs);
    }

    fn answer(&self, fixture: &str, text: &str) {
        std::fs::write(self.root.join("fake-gh").join(fixture), text).expect("write fixture");
    }

    fn check(&self, more: &[&str]) -> (Option<i32>, String, String) {
        let args = ["attest", "check", "--repo", "o/r", "--base", &self.base, "--head", "HEAD"];
        let branch: &[&str] = if more.contains(&"--branch") { &[] } else { &["--branch", "fix"] };
        release_plan_with_path(&self.root, &[&args, branch, more].concat(), &self.path, &[])
    }

    /// The answer, for one that is given.
    fn says(&self, code: i32, want: &str) {
        let (got, out, err) = self.check(&[]);
        assert_eq!((got, out.as_str()), (Some(code), want), "{err}");
    }

    /// No answer: nothing on stdout, and `why` on stderr.
    fn cannot_say(&self, more: &[&str], why: &str) {
        let (code, out, err) = self.check(more);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
        assert!(err.contains(why), "{err}");
    }
}

#[cfg(unix)]
#[test]
fn attest_check_verifies_what_the_gate_signed_for_the_head() {
    let pr = Attested::new("attest-verify");
    pr.answer("refs-attest.json", "[]");
    pr.says(0, &format!("attest=none\nwhy=there is no refs/attest/{}\n", head(&pr.root, "HEAD")));
    pr.publish("fmt,clippy,test", "pass");
    pr.says(0, "attest=verified\nwhy=Ada signed fmt,clippy,test; required: fmt,test\n");
    let calls = std::fs::read_to_string(pr.root.join("fake-gh/calls.log")).expect("calls");
    assert!(calls.contains(&format!("repos/o/r/contents/attestation?ref={}", "c".repeat(40))), "{calls}");

    pr.publish("fmt,clippy", "pass");
    pr.says(1, "attest=rejected\nwhy=required checks didn't run: test\n");
    pr.publish("fmt,test", "fail");
    pr.says(1, "attest=rejected\nwhy=a check failed when it was signed\n");
    // Signed for the commit before, and stored under this one.
    pr.publish("fmt,test", "pass");
    write(&pr.root, "src.rs", "fn b() {}\n");
    pr.commit("another change");
    pr.name_ref();
    pr.says(1, "attest=rejected\nwhy=it was signed for another tree\n");
    pr.answer("attestation", "garbage\n");
    pr.says(1, "attest=rejected\nwhy=the attestation isn't the 7 lines of `attest v1`\n");
}

#[cfg(unix)]
#[test]
fn attest_check_reads_who_may_sign_from_the_base() {
    let mut pr = Attested::new("attest-signers");
    pr.publish("fmt,test", "pass");
    let signed = head(&pr.root, "HEAD");
    // A base without this key, or without any list: the head's own list has it, and doesn't count.
    git(&pr.root, &["checkout", "-q", "--detach", &pr.base]);
    write(&pr.root, "ci/attest-signers.txt", "# none yet\n");
    pr.commit("no signers");
    let empty = head(&pr.root, "HEAD");
    git(&pr.root, &["rm", "-q", "ci/attest-signers.txt"]);
    pr.commit("no list");
    let without = head(&pr.root, "HEAD");
    git(&pr.root, &["checkout", "-q", "--detach", &signed]);
    pr.base = empty;
    let (code, out, err) = pr.check(&[]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(out.starts_with("attest=rejected\nwhy=the signer ") && out.ends_with(" isn't listed\n"), "{out}");
    pr.base = without;
    pr.says(1, "attest=rejected\nwhy=the base has no ci/attest-signers.txt\n");
}

/// Git lists the link as `.cargo`, not as something in `.cargo/`, and cargo reads its configuration through it.
#[cfg(unix)]
#[test]
fn regression_89_attest_check_sees_a_link_in_place_of_a_listed_directory() {
    let pr = Attested::new("attest-link");
    std::os::unix::fs::symlink("elsewhere", pr.root.join(".cargo")).expect("symlink");
    pr.commit("link");
    pr.publish("fmt,test", "pass");
    pr.says(0, "attest=ineligible\nwhy=it changes .cargo (how the checks are built)\n");
}

#[cfg(unix)]
#[test]
fn attest_check_gives_no_pass_to_a_change_of_what_a_green_means() {
    let pr = Attested::new("attest-eligible");
    pr.publish("fmt,test", "pass");
    let (code, out, _) = pr.check(&["--branch", "release/v1.2.0"]);
    assert_eq!((code, out.as_str()), (Some(0), "attest=ineligible\nwhy=a release's pull request gets every check\n"));
    // A file moved away from a listed path, with a name that git would quote.
    let moved = "ci/\u{e9}.txt";
    write(&pr.root, moved, "pins\n");
    pr.commit("before");
    let pr = Attested { base: head(&pr.root, "HEAD"), ..pr };
    git(&pr.root, &["mv", moved, "docs.txt"]);
    pr.commit("after");
    pr.says(0, &format!("attest=ineligible\nwhy=it changes {moved} (what the checks are)\n"));
    // The gate and the list of signers count wherever they are.
    let pr = Attested { base: head(&pr.root, "HEAD"), ..pr };
    write(&pr.root, "gate.sh", "true\n");
    pr.commit("gate");
    let ineligible = "attest=ineligible\nwhy=it changes gate.sh (what the checks are)\n";
    for flag in ["--gate", "--signers"] {
        assert_eq!(pr.check(&[flag, "gate.sh"]).1, ineligible, "{flag}");
        pr.cannot_say(&[flag, "./gate.sh"], "isn't a plain path");
    }
    // A submodule that git is told to leave out of a diff.
    write(&pr.root, ".gitmodules", &ignored_submodule("ci/dep"));
    pr.commit("ignore it");
    let pr = Attested { base: head(&pr.root, "HEAD"), ..pr };
    move_submodule(&pr.root, "ci/dep", "1");
    pr.says(0, "attest=ineligible\nwhy=it changes ci/dep (what the checks are)\n");
}

#[cfg(unix)]
#[test]
fn attest_check_never_takes_a_failure_for_an_answer() {
    let pr = Attested::new("attest-fails");
    // The API doesn't answer: that isn't \"not attested\".
    pr.cannot_say(&[], "read the attestation's ref");
    pr.name_ref();
    pr.cannot_say(&[], "read the attestation");
    pr.publish("fmt,test", "pass");
    let without_commit = Attested { base: "no-such-commit".into(), root: pr.root.clone(), path: pr.path.clone(), key: String::new() };
    without_commit.cannot_say(&[], "no commit `no-such-commit` here");
    // A gate that fails requires nothing on stdout, and that isn't a pass. Neither is a plan that isn't names.
    pr.gate("echo broken >&2; exit 3");
    pr.cannot_say(&[], "scripts/prepush.sh --plan failed");
    pr.gate("echo 'Not A Check'");
    pr.cannot_say(&[], "isn't a check's name");
    // What the gate would plan for is another commit.
    git(&pr.root, &["checkout", "-q", "--force", "--detach", "HEAD^"]);
    let args = ["attest", "check", "--repo", "o/r", "--base", &pr.base, "--branch", "fix", "--head", "HEAD@{1}"];
    let (code, out, err) = release_plan_with_path(&pr.root, &args, &pr.path, &[]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert!(err.contains("isn't what is checked out"), "{err}");
}

#[cfg(unix)]
#[test]
fn attest_keygen_writes_a_private_key_once() {
    use std::os::unix::fs::PermissionsExt;
    let pr = Attested::new("attest-keygen");
    let key = std::fs::read(&pr.key).expect("key");
    assert_eq!(std::fs::metadata(&pr.key).expect("key").permissions().mode() & 0o777, 0o600);
    assert_eq!(release_plan(&pr.root, &["attest", "keygen", &pr.key]), (Some(2), String::new()));
    assert_eq!(std::fs::read(&pr.key).expect("key"), key, "an existing key stays");
    let sign = |file: &str, checks: &str, commit: &str| {
        release_plan(&pr.root, &["attest", "sign", "--key-file", file, "--result", "pass", "--checks", checks, "--commit", commit]).0
    };
    assert_eq!(sign(&pr.key, "fmt", "HEAD"), Some(0));
    for (file, checks, commit) in [("Cargo.toml", "fmt", "HEAD"), (&pr.key, "", "HEAD"), (&pr.key, "fmt", "no-such-commit")] {
        assert_eq!(sign(file, checks, commit), Some(2), "{file} {checks} {commit}");
    }
}

/// Two commits, 1.0.0 then 1.1.0, each tagged with the names given (none for an empty list).
fn tagged_repo(name: &str, first: &[&str], second: &[&str]) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    git(&root, &["init", "-q"]);
    for (version, tags) in [("1.0.0", first), ("1.1.0", second)] {
        set_version(&root, version);
        for tag in tags {
            git(&root, &["tag", tag]);
        }
    }
    root
}

/// The exit code, the first two lines of stdout and stderr.
fn decided(root: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let (code, out, err) = release_plan_err(root, args);
    (code, out.lines().take(2).collect::<Vec<_>>().join(" "), err)
}

#[test]
fn regression_109_a_release_tagged_in_another_format_is_not_released_again() {
    // 1.1.0 is out, tagged `1.1.0` as nushell tags.
    let root = tagged_repo("tag-format-nushell", &["1.0.0"], &["1.1.0"]);
    let refused = |args: &[&str]| {
        let (code, out, err) = decided(&root, args);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{args:?}: {err}");
        assert!(err.contains("none is named `v{version}` (vX.Y.Z)") && err.contains("`1.0.0`"), "{args:?}: {err}");
    };
    // The default format reads no tag here: an error, never a second release.
    refused(&["push", "--before", "HEAD^"]);
    refused(&["push", "--untagged", "--before", "HEAD"]);
    refused(&["pr", "--branch", "fix", "--base", "HEAD^"]);
    refused(&["pr", "--untagged", "--branch", "fix", "--base", "HEAD"]);
    let (code, _, err) = decided(&root, &["tag", "1.1.0"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("tag `1.1.0` isn't vX.Y.Z"), "{err}");
    // In its own format, it is released.
    let nushell = |args: &[&str]| decided(&root, &[args, &["--tag-format", "{version}"]].concat());
    assert_eq!(nushell(&["push", "--before", "HEAD^"]).1, "mode=skip why=1.1.0 already exists");
    assert_eq!(nushell(&["push", "--untagged", "--before", "HEAD"]).1, "mode=skip why=the version is still 1.1.0");
    assert_eq!(nushell(&["pr", "--untagged", "--branch", "fix", "--base", "HEAD"]).1.split(' ').next(), Some("mode=skip"));
    let (code, out, err) = release_plan_err(&root, &["tag", "1.1.0", "--tag-format", "{version}"]);
    assert_eq!(
        (code, out.as_str()),
        (Some(0), "mode=release\nwhy=tag 1.1.0 was pushed\nversion=1.1.0\ntag=1.1.0\nprerelease=false\n"),
        "{err}"
    );
    // The next version is released under its tag in the format.
    set_version(&root, "1.2.0");
    let (code, out, _) = release_plan_err(&root, &["push", "--before", "HEAD^", "--tag-format", "{version}"]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("mode=release\n") && out.contains("\ntag=1.2.0\n"), "{out}");
}

#[test]
fn a_tag_format_with_a_directory_reads_rustls_tags() {
    let root = tagged_repo("tag-format-rustls", &["v/1.0.0"], &[]);
    let rustls = |args: &[&str]| decided(&root, &[args, &["--tag-format", "v/{version}"]].concat());
    assert_eq!(rustls(&["push", "--before", "HEAD^"]).1, "mode=release why=the version went from 1.0.0 to 1.1.0");
    assert_eq!(rustls(&["push", "--before", "HEAD"]).1, "mode=skip why=the version is still 1.1.0, and there is no v/1.1.0 tag here");
    assert_eq!(rustls(&["tag", "v/1.1.0"]).1, "mode=release why=tag v/1.1.0 was pushed");
    assert_eq!(rustls(&["tag", "v1.1.0"]).0, Some(2));
    git(&root, &["tag", "v/1.1.0"]);
    assert_eq!(rustls(&["push", "--before", "HEAD^"]).1, "mode=skip why=v/1.1.0 already exists");
    assert_eq!(decided(&root, &["push", "--before", "HEAD^"]).0, Some(2), "the default reads none of these");
}

#[test]
fn a_repository_without_tags_releases_its_first_version_in_any_format() {
    for format in ["v{version}", "{version}", "v/{version}"] {
        let root = tagged_repo("tag-format-none", &[], &[]);
        let (code, out, err) = release_plan_err(&root, &["push", "--before", "HEAD^", "--tag-format", format]);
        assert_eq!(code, Some(0), "{format}: {err}");
        let tag = format.replace("{version}", "1.1.0");
        assert!(out.starts_with("mode=release\n") && out.contains(&format!("\ntag={tag}\n")), "{format}: {out}");
        let (code, out, _) = decided(&root, &["push", "--untagged", "--before", "HEAD", "--tag-format", format]);
        assert_eq!((code, out.as_str()), (Some(0), "mode=release why=1.1.0 has no tag yet"), "{format}");
    }
}

#[test]
fn tags_that_are_not_versions_are_not_read_and_alone_are_an_error() {
    // Beside a tag in the format they change nothing.
    let root = tagged_repo("tag-format-others", &["v1.0.0", "nightly", "vnext", "v01.0.0"], &[]);
    for tag in ["latest", "v1.1"] {
        git(&root, &["tag", tag]);
    }
    assert_eq!(decided(&root, &["push", "--before", "HEAD^"]).1, "mode=release why=the version went from 1.0.0 to 1.1.0");
    assert_eq!(decided(&root, &["push", "--untagged", "--before", "HEAD"]).1, "mode=release why=1.1.0 has no tag yet");
    // Alone they say nothing about what is out: refused, never taken for no release at all.
    let root = tagged_repo("tag-format-only-others", &["nightly"], &[]);
    let (code, out, err) = decided(&root, &["push", "--before", "HEAD^"]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(err.contains("there are tags, such as `nightly`, but none is named `v{version}`"), "{err}");
    // A push or a pull request that leaves the version alone releases nothing, so it doesn't need them.
    assert_eq!(
        decided(&root, &["push", "--before", "HEAD"]).1,
        "mode=skip why=the version is still 1.1.0, and there is no v1.1.0 tag here"
    );
    assert_eq!(decided(&root, &["pr", "--branch", "x", "--base", "HEAD"]).0, Some(0));
    // The way to a first release: a tag in the format on an earlier commit.
    git(&root, &["tag", "v0.0.0", "HEAD^"]);
    assert_eq!(decided(&root, &["push", "--before", "HEAD^"]).1, "mode=release why=the version went from 1.0.0 to 1.1.0");
}

#[test]
fn two_formats_in_one_history_read_only_the_one_given() {
    // v1.0.0 and v1.1.0 were released before the format became `{version}`.
    let root = tagged_repo("tag-format-two", &["v1.0.0"], &["v1.1.0"]);
    let nushell = |args: &[&str]| decided(&root, &[args, &["--tag-format", "{version}"]].concat());
    // None in the new format yet. A version that stays the same releases nothing, whatever the tags are.
    assert_eq!(nushell(&["push", "--before", "HEAD"]).1, "mode=skip why=the version is still 1.1.0, and there is no 1.1.0 tag here");
    assert_eq!(nushell(&["push", "--before", "HEAD^"]).0, Some(2));
    assert_eq!(nushell(&["push", "--untagged", "--before", "HEAD"]).0, Some(2));
    // One in each: the version that is out under the old one alone is refused, not released again.
    git(&root, &["tag", "1.0.0", "HEAD^"]);
    let (code, out, err) = nushell(&["push", "--before", "HEAD^"]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(err.contains("there is no tag `1.1.0` here, but `v1.1.0` names 1.1.0 too"), "{err}");
    assert_eq!(nushell(&["push", "--untagged", "--before", "HEAD"]).0, Some(2));
    // Tagged in the new format too, it is out; and the next version is released in it.
    git(&root, &["tag", "1.1.0"]);
    assert_eq!(nushell(&["push", "--before", "HEAD^"]).1, "mode=skip why=1.1.0 already exists");
    set_version(&root, "1.2.0");
    assert_eq!(nushell(&["push", "--before", "HEAD^"]).1, "mode=release why=the version went from 1.1.0 to 1.2.0");
    assert_eq!(nushell(&["push", "--untagged", "--before", "HEAD"]).1, "mode=release why=1.2.0 has no tag yet");
}

#[test]
fn a_prerelease_has_its_tag_in_the_format() {
    let root = tagged_repo("tag-format-pre", &["1.0.0"], &[]);
    set_version(&root, "1.2.0-rc.1");
    let args = ["push", "--before", "HEAD^", "--tag-format", "{version}"];
    let (code, out, _) = release_plan_err(&root, &args);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("mode=release\n") && out.ends_with("tag=1.2.0-rc.1\nprerelease=true\n"), "{out}");
    git(&root, &["tag", "1.2.0-rc.1"]);
    assert_eq!(decided(&root, &args).1, "mode=skip why=1.2.0-rc.1 already exists");
    let (_, out, _) = release_plan_err(&root, &["manual", "--tag-format", "{version}"]);
    assert!(out.ends_with("tag=1.2.0-rc.1\nprerelease=true\n"), "{out}");
    set_version(&root, "1.2.0");
    let untagged = ["push", "--untagged", "--before", "HEAD", "--tag-format", "{version}"];
    assert_eq!(decided(&root, &untagged).1, "mode=release why=1.2.0 has no tag yet", "above its prerelease");
}

#[test]
fn a_tag_format_git_would_refuse_is_refused() {
    let root = tagged_repo("tag-format-bad", &["v1.0.0"], &[]);
    for format in ["v{version}", "{version}", "v/{version}", "tool-v{version}", "{version}-final", "rel/{version}/x"] {
        let name = format.replace("{version}", "1.1.0-rc.1+b.1");
        let git_ok = Command::new("git").args(["check-ref-format", &format!("refs/tags/{name}")]).status().expect("git").success();
        assert!(git_ok, "{format}");
        assert_eq!(release_plan_err(&root, &["manual", "--tag-format", format]).0, Some(0), "{format}");
    }
    for (format, why) in [
        ("release", "has no `{version}`"),
        ("{version}-{version}", "more than once"),
        ("v{ver}{version}", "a brace"),
        ("v {version}", "a space"),
        ("v..{version}", "`..`"),
        ("v:{version}", "`:`"),
        ("v~{version}", "`~`"),
        ("v^{version}", "`^`"),
        ("v?{version}", "`?`"),
        ("v*{version}", "`*`"),
        ("v[{version}", "`[`"),
        ("v\\{version}", "`\\`"),
        ("{version}.lock", "`.lock`"),
        ("{version}/", "`/`"),
        ("/{version}", "`/`"),
        ("v//{version}", "`/`"),
        ("{version}.", "a trailing `.`"),
        (".{version}", "starts with `.`"),
        ("-{version}", "starts with `-`"),
    ] {
        let name = format.replace("{version}", "1.1.0");
        if !format.contains("{ver}") && format.matches("{version}").count() == 1 && format != "-{version}" {
            let git_ok = Command::new("git").args(["check-ref-format", &format!("refs/tags/{name}")]).status().expect("git").success();
            assert!(!git_ok, "git takes {name}, and so should release-plan");
        }
        let tag = format!("--tag={name}");
        for args in [&["manual"][..], &["push", "--before", "HEAD^"], &["gather", "tag", "--version", "1.0.0"], &["notes", &tag]] {
            let flag = format!("--tag-format={format}");
            let (code, out, err) = release_plan_err(&root, &[args, &[flag.as_str()]].concat());
            assert_eq!((code, out.as_str()), (Some(2), ""), "{format} {args:?}");
            assert!(err.contains(why), "{format}: no {why:?} in {err}");
        }
    }
}

#[test]
fn notes_find_the_previous_tag_in_the_format() {
    let root = tagged_repo("tag-format-notes", &["1.0.0", "v9.0.0"], &["latest"]);
    std::fs::write(root.join("x"), "x\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "Add x"]);
    let (code, out, err) = release_plan_err(&root, &["notes", "--tag", "1.1.0", "--rev", "HEAD", "--tag-format", "{version}"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.starts_with("## Changes since 1.0.0\n\n- Add x ("), "`latest` is nearer and isn't a version: {out}");
    assert!(out.contains("- 1.1.0 (") && !out.contains("- 1.0.0 ("), "{out}");
    let (code, _, err) = release_plan_err(&root, &["notes", "--tag", "1.1.0", "--rev", "HEAD"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("--tag `1.1.0` isn't vX.Y.Z"), "{err}");
    let only = tagged_repo("tag-format-notes-other", &["1.0.0"], &[]);
    let (code, _, err) = release_plan_err(&only, &["notes", "--tag", "v1.1.0", "--rev", "HEAD"]);
    assert_eq!(code, Some(2), "1.0.0 is in another format: the previous release can't be found");
    assert!(err.contains("none is named `v{version}`"), "{err}");
}

#[test]
fn pick_names_the_tag_in_the_format() {
    let root = tagged_repo("tag-format-pick", &["1.0.0"], &[]);
    std::fs::write(root.join("commits.txt"), format!("{} 100 success\n", head(&root, "HEAD"))).expect("write");
    let tag = |args: &[&str]| {
        let out = release_plan(&root, &[&["pick", "--commits", "commits.txt", "--highest", "1.0.0"], args].concat()).1;
        out.lines().find(|l| l.starts_with("tag=")).map(str::to_owned)
    };
    assert_eq!(tag(&[]).as_deref(), Some("tag=v1.1.0"));
    assert_eq!(tag(&["--tag-format", "{version}"]).as_deref(), Some("tag=1.1.0"));
}

#[cfg(unix)]
#[test]
fn gather_reads_the_tags_in_the_format() {
    let root = tagged_repo("tag-format-gather", &[], &[]);
    git(&root, &["remote", "add", "origin", "https://github.com/example/repo.git"]);
    let bin = fake_gh(&root);
    let path = PathBuf::from(format!("{}:/usr/bin:/bin", bin.display()));
    let fx = root.join("fake-gh");
    let run = |args: &[&str]| release_plan_with_path(&root, args, &path, &[]);
    let sha = "e".repeat(40);
    let refs = |names: &[&str]| {
        let list: Vec<String> =
            names.iter().map(|n| format!(r#"{{"ref":"refs/tags/{n}","object":{{"sha":"{sha}","type":"commit"}}}}"#)).collect();
        format!("[{}]", list.join(","))
    };
    let write = |name: &str, text: &str| std::fs::write(fx.join(name), text).expect("write fixture");
    std::fs::write(
        fx.join(format!("verdict-{}.json", head(&root, "HEAD"))),
        r#"{"workflow_runs":[{"status":"completed","conclusion":"success"}]}"#,
    )
    .expect("write verdict");
    // GitHub has nushell's tags. With `{version}` the tags are all listed, with `v{version}` those starting with `v`.
    write("refs-all-tags.json", &refs(&["0.117.0", "0.118.0", "latest"]));
    write("refs-tags.json", "[]");
    let pick = ["gather", "pick", "--commits", "-"];
    let (code, out, err) = run(&[&pick[..], &["--tag-format", "{version}"]].concat());
    assert_eq!(code, Some(0), "{err}");
    assert!(out.ends_with("highest=0.118.0\n"), "{out}");
    let (code, out, err) = run(&pick);
    assert_eq!((code, out.as_str()), (Some(2), ""), "a release out under another format is never `highest=none`");
    assert!(err.contains("none is named `v{version}`"), "{err}");
    // A missing tag is missing only when the tags say so.
    let (code, out, err) = run(&["gather", "tag", "--version", "0.119.0", "--tag-format", "{version}"]);
    assert_eq!((code, out.as_str()), (Some(0), "tag-run=none\n"), "{err}");
    let (code, out, err) = run(&["gather", "tag", "--version", "1.0.0"]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "v1.0.0 isn't there, and no tag is in the format: {err}");
    // No tags at all: the first release.
    write("refs-all-tags.json", "[]");
    write("refs-tag.json", "[]");
    assert_eq!(run(&pick).1.lines().last(), Some("highest=none"));
    assert_eq!(run(&["gather", "tag", "--version", "1.0.0"]).1, "tag-run=none\n");
}

/// #110: only the root's version is decided. Members with their own are named on stderr; the output and the exit code
/// stay as they were.
#[test]
fn regression_110_members_with_their_own_versions_are_named_not_judged() {
    let root = repo("members");
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    };
    let decided = "mode=release\nwhy=the version went from 1.0.0 to 1.1.0\nversion=1.1.0\ntag=v1.1.0\nprerelease=false\n";
    let push = ["push", "--before", "HEAD^"];
    assert_eq!(release_plan_err(&root, &push), (Some(0), decided.into(), String::new()), "a single crate");

    write(
        "Cargo.toml",
        "[workspace]\nmembers = ['crates/*']\nexclude = ['crates/old']\n[workspace.package]\nversion = '1.1.0'\n\
         [package]\nname = 'tool'\nversion.workspace = true\n[dependencies]\nhelper = { path = 'helper' }\n",
    );
    write("crates/gix/Cargo.toml", "[package]\nname = 'gix'\nversion = '0.91.0'\n");
    write("crates/same/Cargo.toml", "[package]\nname = 'same'\nversion.workspace = true\n");
    write("crates/tests/Cargo.toml", "[package]\nname = 'tests'\nversion = '0.0.1'\npublish = false\n");
    write("crates/old/Cargo.toml", "[package]\nname = 'old'\nversion = '0.1.0'\n");
    write("helper/Cargo.toml", "[package]\nname = 'helper'\nversion = '2.0.0'\n");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "workspace"]);
    let note = "note: only the root's version, 1.1.0, was judged; 3 workspace members have versions of their own: gix 0.91.0, \
                tests 0.0.1 (publish = false), helper 2.0.0\n";
    assert_eq!(release_plan_err(&root, &["push", "--before", "HEAD~2"]), (Some(0), decided.into(), note.into()));
    for args in [&["pr", "--branch", "fix", "--base", "HEAD~2"][..], &["tag", "v1.1.0"], &["manual"]] {
        let (code, out, err) = release_plan_err(&root, args);
        assert_eq!((code, err.as_str()), (Some(0), note), "{args:?}: {out}");
    }
    // A member that can't be read leaves the decision as it was, and says it couldn't tell.
    write("crates/gix/Cargo.toml", "[package]\nname = 'gix'\nversion = '0.91'\n");
    let (code, out, err) = release_plan_err(&root, &["push", "--before", "HEAD~2"]);
    assert_eq!((code, out.as_str()), (Some(0), decided));
    assert!(
        err.starts_with("note: can't tell which workspace members have versions of their own: crates/gix/Cargo.toml: version `0.91`"),
        "{err}"
    );
    // One line each, whatever a member holds: a workflow reads a line that starts with `::` as a command.
    for text in ["[package]\nname = \"a\\n::error::b\"\nversion = '0.91.0'\n", "::error::b"] {
        write("crates/gix/Cargo.toml", text);
        let (code, out, err) = release_plan_err(&root, &["push", "--before", "HEAD~2"]);
        assert_eq!((code, out.as_str(), err.lines().count()), (Some(0), decided, 1), "{err}");
    }
    // No note when the decision fails: the error is what a workflow shows.
    let (code, out, err) = release_plan_err(&root, &["tag", "v9.9.9"]);
    assert_eq!((code, out.as_str(), err.as_str()), (Some(2), "", "release-plan: tag v9.9.9 doesn't match the version, 1.1.0\n"));
}

/// #110: a section with nothing under it is there, but empty.
#[test]
fn regression_110_an_empty_changelog_section_is_not_a_missing_one() {
    let root = repo("empty-section");
    let tag = ["tag", "v1.1.0", "--changelog", "CHANGELOG.md"];
    std::fs::write(root.join("CHANGELOG.md"), "## 1.1.0\n## 1.0.0\n- First.\n").expect("write");
    let empty = "release-plan: CHANGELOG.md has a section for 1.1.0, but it is empty\n";
    assert_eq!(release_plan_err(&root, &tag), (Some(2), String::new(), empty.into()));
    std::fs::write(root.join("CHANGELOG.md"), "## 1.0.0\n- First.\n").expect("write");
    let missing = "release-plan: CHANGELOG.md has no entry for 1.1.0\n";
    assert_eq!(release_plan_err(&root, &tag), (Some(2), String::new(), missing.into()));
}

/// #110: `*/*/...` through two links to `.` doubles the paths with each star. The run ends, and the decision stands.
#[cfg(unix)]
#[test]
fn regression_110_globs_through_links_end() {
    let root = repo("member-links");
    // 20 stars, not more, so that a run without the limit ends too.
    let members = ["*"; 20].join("/");
    let manifest = format!("[workspace]\nmembers = ['{members}']\n[workspace.package]\nversion = '1.1.0'\n");
    std::fs::write(root.join("Cargo.toml"), manifest).expect("write");
    for link in ["l1", "l2"] {
        std::os::unix::fs::symlink(".", root.join(link)).expect("symlink");
    }
    let (code, out, err) = release_plan_err(&root, &["push", "--before", "HEAD^"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.starts_with("mode=release\n"), "{out}");
    assert_eq!(err, "note: can't tell which workspace members have versions of their own: more than 10000 members\n");
}

/// A file of a workspace, committed with the rest by `commit`.
fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().expect("a directory")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn commit(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "x"]);
}

fn package(name: &str, rest: &str) -> String {
    format!("[package]\nname = \"{name}\"\n{rest}\n")
}

/// A virtual workspace, its members following it at 2.0.0 (`f`), at 1.0.0 (`a`, `b`) and never published (`p`), each
/// released; then `a` goes to 1.1.0 and `p` to 0.2.0.
fn crates_repo(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    git(&root, &["init", "-q"]);
    write(&root, "Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n[workspace.package]\nversion = \"2.0.0\"\n");
    write(&root, "crates/a/Cargo.toml", &package("a", "version = \"1.0.0\""));
    write(&root, "crates/b/Cargo.toml", &package("b", "version = \"1.0.0\""));
    write(&root, "crates/f/Cargo.toml", &package("f", "version.workspace = true"));
    write(&root, "crates/p/Cargo.toml", &package("p", "version = \"0.1.0\"\npublish = false"));
    commit(&root);
    for tag in ["v2.0.0", "a-v1.0.0", "b-v1.0.0"] {
        git(&root, &["tag", tag]);
    }
    write(&root, "crates/a/Cargo.toml", &package("a", "version = \"1.1.0\""));
    write(&root, "crates/p/Cargo.toml", &package("p", "version = \"0.2.0\"\npublish = false"));
    commit(&root);
    root
}

const PER_CRATE: [&str; 4] = ["push", "--before", "HEAD^", "--per-crate"];

/// The exit code, what stderr says, and `name mode tag` of each crate.
fn per_crate(root: &Path, args: &[&str]) -> (Option<i32>, String, Vec<String>) {
    let out = Command::new(env!("CARGO_BIN_EXE_release-plan")).arg("-C").arg(root).args(args).output().expect("run release-plan");
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr).into_owned());
    let crates = stdout.lines().find_map(|l| l.strip_prefix("crates=")).map_or_else(Vec::new, |json| {
        let list: serde_json::Value = serde_json::from_str(json).expect("JSON");
        let text = |c: &serde_json::Value, key: &str| c[key].as_str().expect("text").to_owned();
        let list = list.as_array().expect("a list");
        list.iter().map(|c| format!("{} {} {}", text(c, "name"), text(c, "mode"), text(c, "tag"))).collect()
    });
    assert_eq!(out.status.success(), !crates.is_empty(), "nothing on stdout with an error: {stdout}{stderr}");
    (out.status.code(), stderr, crates)
}

#[test]
fn per_crate_decides_for_every_crate_in_one_output() {
    let root = crates_repo("per_crate");
    let (code, out) = release_plan(&root, &PER_CRATE);
    let a = r#"{"before":"1.0.0","mode":"release","name":"a","own_version":true,"path":"crates/a","prerelease":false,"tag":"a-v1.1.0","version":"1.1.0","why":"the version went from 1.0.0 to 1.1.0"}"#;
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!((code, lines.len()), (Some(0), 4), "{out}");
    assert_eq!(lines[..2], ["mode=release", "why=release 1 of 4 crates: a 1.1.0"]);
    assert!(lines[2].starts_with(&format!("crates=[{a},{{")), "{out}");
    assert_eq!(lines[3], format!("matrix={{\"include\":[{a}]}}"));

    let same = ["b skip b-v1.0.0", "f skip v2.0.0", "p skip p-v0.2.0"];
    let with = |first: &str| [&[first], same.as_slice()].concat().iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(per_crate(&root, &PER_CRATE), (Some(0), String::new(), with("a release a-v1.1.0")), "no note: every crate was judged");
    assert_eq!(per_crate(&root, &["push", "--before", "HEAD", "--per-crate"]).2, with("a skip a-v1.1.0"));
    let pr = |branch, more: &[&str]| per_crate(&root, &[&["pr", "--branch", branch, "--base", "HEAD^", "--per-crate"], more].concat());
    assert_eq!(pr("x", &[]).2, with("a dry-run a-v1.1.0"));
    assert_eq!(pr("release/a", &[]).2, with("a dry-run a-v1.1.0"), "the branch rehearses only what it changes");
    let every = ["a dry-run a-v1.1.0", "b dry-run b-v1.0.0", "f dry-run v2.0.0", "p skip p-v0.2.0"];
    assert_eq!(pr("x", &["--build-path", "crates/p/"]).2, every);
    assert_eq!(pr("x", &["--build-path", "nowhere/"]).0, Some(2));
    git(&root, &["tag", "a-v1.1.0"]);
    assert_eq!(per_crate(&root, &PER_CRATE).2, with("a skip a-v1.1.0"));
    // The branch's first push: nothing before, and only `a` and the root's followers are asked for their tags.
    let zeros = "0".repeat(40);
    assert_eq!(per_crate(&root, &["push", "--before", &zeros, "--per-crate"]).2, with("a skip a-v1.1.0"));

    // The root's version goes up: its follower is released under the root's tag.
    write(&root, "Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n[workspace.package]\nversion = \"2.1.0\"\n");
    commit(&root);
    assert_eq!(per_crate(&root, &PER_CRATE).2, ["a skip a-v1.1.0", "b skip b-v1.0.0", "f release v2.1.0", "p skip p-v0.2.0"]);
    // Without the flag, the output is what it was.
    let want = "mode=release\nwhy=the version went from 2.0.0 to 2.1.0\nversion=2.1.0\ntag=v2.1.0\nprerelease=false\n";
    assert_eq!(release_plan(&root, &["push", "--before", "HEAD^"]), (Some(0), want.into()));
}

#[test]
fn per_crate_takes_a_tag_and_a_run_by_hand() {
    let root = crates_repo("per_crate_tag");
    let crates = |args: &[&str]| per_crate(&root, args);
    let want = |modes: [&str; 4]| {
        let tags = ["a-v1.1.0", "b-v1.0.0", "v2.0.0", "p-v0.2.0"];
        let line = |(i, name): (usize, &str)| format!("{name} {} {}", modes[i], tags[i]);
        (Some(0), String::new(), ["a", "b", "f", "p"].into_iter().enumerate().map(line).collect::<Vec<_>>())
    };
    assert_eq!(crates(&["tag", "a-v1.1.0", "--per-crate"]), want(["release", "skip", "skip", "skip"]));
    assert_eq!(crates(&["tag", "v2.0.0", "--per-crate"]), want(["skip", "skip", "release", "skip"]));
    assert_eq!(crates(&["manual", "--per-crate"]), want(["dry-run", "dry-run", "dry-run", "skip"]));
    let (_, out) = release_plan(&root, &["tag", "a/1.1.0", "--per-crate", "--crate-tag-format", "{name}/{version}"]);
    assert!(out.starts_with("mode=release\nwhy=release 1 of 4 crates: a 1.1.0\ncrates=[{\"before\":null,"), "{out}");
}

#[test]
fn per_crate_untagged_releases_what_an_earlier_push_left() {
    let root = crates_repo("per_crate_untagged");
    write(&root, "README.md", "later\n");
    commit(&root);
    let left = |mode: &str| [&format!("a {mode} a-v1.1.0"), "b skip b-v1.0.0", "f skip v2.0.0", "p skip p-v0.2.0"].map(str::to_owned);
    assert_eq!(per_crate(&root, &PER_CRATE).2, left("skip"));
    let push = [PER_CRATE.as_slice(), &["--untagged"]].concat();
    assert_eq!(per_crate(&root, &push).2, left("release"));
    let pr = ["pr", "--branch", "x", "--base", "HEAD^", "--per-crate", "--untagged"];
    assert_eq!(per_crate(&root, &pr).2, left("dry-run"));
    git(&root, &["tag", "a-v1.1.0"]);
    assert_eq!(per_crate(&root, &push).2, left("skip"));
}

#[test]
fn per_crate_reads_the_changelog_of_each_crate_it_releases() {
    let root = crates_repo("per_crate_changelog");
    let with = |args: &[&str]| per_crate(&root, &[args, &["--per-crate", "--changelog", "CHANGELOG.md"]].concat());
    let push = ["push", "--before", "HEAD^"];
    write(&root, "crates/a/CHANGELOG.md", "## 1.0.0\n- First\n");
    for args in [push.as_slice(), &["pr", "--branch", "x", "--base", "HEAD^"], &["tag", "a-v1.1.0"]] {
        let (code, stderr, _) = with(args);
        assert_eq!(code, Some(2), "{args:?}");
        assert!(stderr.contains("a (crates/a/Cargo.toml): crates/a/CHANGELOG.md has no entry for 1.1.0"), "{stderr}");
    }
    write(&root, "crates/a/CHANGELOG.md", "## a 1.1.0\n- New\n");
    assert_eq!(with(&push).2[0], "a release a-v1.1.0", "the others need no changelog");
    // The crate that follows the root has its entry in the root's.
    assert!(with(&["tag", "v2.0.0"]).1.contains("CHANGELOG.md"));
    write(&root, "CHANGELOG.md", "## 2.0.0\n- New\n");
    assert_eq!(with(&["tag", "v2.0.0"]).2[2], "f release v2.0.0");
}

#[test]
fn per_crate_needs_no_version_in_the_root_and_works_below_the_top() {
    let top = crates_repo("per_crate_below");
    std::fs::create_dir(top.join("sub")).expect("mkdir");
    git(&top, &["mv", "Cargo.toml", "crates", "sub/"]);
    write(&top, "sub/Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
    std::fs::remove_dir_all(top.join("sub/crates/f")).expect("rm");
    commit(&top);
    write(&top, "sub/crates/b/Cargo.toml", &package("b", "version = \"1.0.1\""));
    commit(&top);
    let root = top.join("sub");
    assert_eq!(per_crate(&root, &PER_CRATE).2, ["a skip a-v1.1.0", "b release b-v1.0.1", "p skip p-v0.2.0"]);
    assert_eq!(release_plan(&root, &["push", "--before", "HEAD^"]).0, Some(2), "without the flag the root needs one");
}

#[test]
fn per_crate_knows_a_crate_that_moved() {
    let root = crates_repo("per_crate_moved");
    git(&root, &["mv", "crates/b", "crates/z"]);
    git(&root, &["tag", "-d", "b-v1.0.0"]);
    commit(&root);
    let (code, _, crates) = per_crate(&root, &PER_CRATE);
    assert_eq!((code, crates.last().map(String::as_str)), (Some(0), Some("b skip b-v1.0.0")), "not a first version");
}

/// What a push says of the change from the files `before`, tagged with `tags`, to `after`: `name before mode tag` of
/// each crate, or the error.
fn per_crate_change(name: &str, before: &[(&str, &str)], tags: &[&str], after: &[(&str, &str)]) -> Result<Vec<String>, String> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    git(&root, &["init", "-q"]);
    for (path, text) in before {
        write(&root, path, text);
    }
    commit(&root);
    for tag in tags {
        git(&root, &["tag", tag]);
    }
    for (path, _) in before {
        std::fs::remove_file(root.join(path)).expect("rm");
    }
    for (path, text) in after {
        write(&root, path, text);
    }
    commit(&root);
    let out = Command::new(env!("CARGO_BIN_EXE_release-plan")).arg("-C").arg(&root).args(PER_CRATE).output().expect("run release-plan");
    if !out.status.success() {
        assert_eq!((out.status.code(), out.stdout.len()), (Some(2), 0));
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let stdout = String::from_utf8(out.stdout).expect("UTF-8");
    let crates = stdout.lines().find_map(|l| l.strip_prefix("crates=")).expect("crates");
    let crates: serde_json::Value = serde_json::from_str(crates).expect("JSON");
    let text = |c: &serde_json::Value, key: &str| c[key].as_str().unwrap_or("none").to_owned();
    let row = |c| format!("{} {} {} {}", text(c, "name"), text(c, "before"), text(c, "mode"), text(c, "tag"));
    Ok(crates.as_array().expect("a list").iter().map(row).collect())
}

/// `crates/a` and `crates/b`, and the version they can take.
fn root_at(version: &str) -> String {
    format!("[workspace]\nmembers = [\"crates/*\"]\n[workspace.package]\n{version}\n")
}

#[test]
fn regression_131_a_crate_that_takes_the_workspaces_new_version_at_its_own_is_not_released() {
    let (own, follows) = (package("a", "version = \"1.0.0\""), package("a", "version.workspace = true"));
    let b = package("b", "version = \"1.0.0\"");
    let (before, after) = (root_at(""), root_at("version = \"1.0.0\""));
    let change = |name: &str, tags: &[&str]| {
        let before = [("Cargo.toml", before.as_str()), ("crates/a/Cargo.toml", &own), ("crates/b/Cargo.toml", &b)];
        let after = [("Cargo.toml", after.as_str()), ("crates/a/Cargo.toml", &follows), ("crates/b/Cargo.toml", &b)];
        per_crate_change(name, &before, tags, &after)
    };
    let want = ["a 1.0.0 skip v1.0.0", "b 1.0.0 skip b-v1.0.0"].map(str::to_owned).to_vec();
    assert_eq!(change("follow_same", &["v0.5.0", "a-v1.0.0", "b-v1.0.0"]).as_ref(), Ok(&want));
    assert_eq!(change("follow_same_no_root_tag", &["a-v1.0.0", "b-v1.0.0"]).as_ref(), Ok(&want));
    assert_eq!(change("follow_same_no_tag", &[]).as_ref(), Ok(&want));
}

#[test]
fn regression_131_a_crate_raised_to_a_workspace_version_that_is_out_is_refused() {
    let root = root_at("version = \"2.0.0\"");
    let (own, follows) = (package("a", "version = \"0.5.0\""), package("a", "version.workspace = true"));
    let b = package("b", "version.workspace = true");
    let before = [("Cargo.toml", root.as_str()), ("crates/a/Cargo.toml", &own), ("crates/b/Cargo.toml", &b)];
    let after = [("Cargo.toml", root.as_str()), ("crates/a/Cargo.toml", &follows), ("crates/b/Cargo.toml", &b)];
    let err = per_crate_change("follow_up", &before, &["v2.0.0", "a-v0.5.0"], &after).unwrap_err();
    assert!(err.contains("a (crates/a/Cargo.toml): it went from 0.5.0 to the root's version, 2.0.0, which stayed the same"), "{err}");
    // Raised with it, it is part of the root's release.
    let raised = root_at("version = \"2.1.0\"");
    let after = [("Cargo.toml", raised.as_str()), ("crates/a/Cargo.toml", &follows), ("crates/b/Cargo.toml", &b)];
    let decided = per_crate_change("follow_up_raised", &before, &["v2.0.0", "a-v0.5.0"], &after);
    assert_eq!(decided, Ok(vec!["a 0.5.0 release v2.1.0".into(), "b 2.0.0 release v2.1.0".into()]));
}

#[test]
fn regression_131_a_crate_that_goes_down_to_the_workspaces_version_is_refused() {
    let (old, new) = (root_at("version = \"2.0.0\""), root_at("version = \"2.1.0\""));
    let (own, follows) = (package("a", "version = \"3.0.0\""), package("a", "version.workspace = true"));
    let before = [("Cargo.toml", old.as_str()), ("crates/a/Cargo.toml", &own)];
    let after = [("Cargo.toml", new.as_str()), ("crates/a/Cargo.toml", &follows)];
    let err = per_crate_change("follow_down", &before, &["v2.0.0", "a-v3.0.0"], &after).unwrap_err();
    assert!(err.contains("a (crates/a/Cargo.toml): the version went down, 3.0.0 to 2.1.0"), "{err}");
}

#[test]
fn regression_131_a_member_that_becomes_the_root_package_is_not_new() {
    let r = package("r", "version = \"1.0.0\"");
    let before = [("Cargo.toml", "[workspace]\nmembers = [\"r\"]\n"), ("r/Cargo.toml", &r)];
    let root = format!("[workspace]\n{r}");
    let decided = per_crate_change("member_to_root", &before, &["r-v1.0.0", "v0.1.0"], &[("Cargo.toml", &root)]);
    assert_eq!(decided, Ok(vec!["r 1.0.0 skip v1.0.0".into()]));
}

#[test]
fn per_crate_knows_a_workspace_that_moved_with_its_crates() {
    let root = crates_repo("per_crate_moved_root");
    git(&root, &["tag", "-d", "v2.0.0"]);
    git(&root, &["tag", "-d", "b-v1.0.0"]);
    write(&root, "deep/er/x", "");
    git(&root, &["mv", "Cargo.toml", "crates", "deep/er/"]);
    commit(&root);
    let (code, stderr, crates) = per_crate(&root.join("deep/er"), &PER_CRATE);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(crates, ["a skip a-v1.1.0", "b skip b-v1.0.0", "f skip v2.0.0", "p skip p-v0.2.0"]);
}

#[test]
fn per_crate_passes_over_a_deleted_template_when_a_crate_is_new() {
    let root = root_at("");
    let (a, b) = (package("a", "version = \"1.0.0\""), package("b", "version = \"0.1.0\""));
    let before = [("Cargo.toml", root.as_str()), ("crates/a/Cargo.toml", &a), ("tpl/Cargo.toml", "{{x}}")];
    let after = [("Cargo.toml", root.as_str()), ("crates/a/Cargo.toml", &a), ("crates/b/Cargo.toml", &b)];
    let want = vec!["a 1.0.0 skip a-v1.0.0".to_owned(), "b none release b-v0.1.0".to_owned()];
    assert_eq!(per_crate_change("template", &before, &[], &after), Ok(want));
}

#[test]
fn per_crate_reads_only_the_touched_manifests_before() {
    let root = crates_repo("per_crate_touched");
    // Broken before and still a problem of nobody: a test's manifest, touched, that no member names.
    write(&root, "tests/x/Cargo.toml", "not toml");
    // Broken before, for the crate the next commit mends.
    write(&root, "crates/b/Cargo.toml", "not toml");
    commit(&root);
    write(&root, "tests/x/Cargo.toml", "not toml either");
    write(&root, "crates/a/Cargo.toml", &package("a", "version = \"1.2.0\""));
    let (code, stderr, _) = per_crate(&root, &PER_CRATE);
    assert_eq!(code, Some(2), "a member that can't be read now");
    assert!(stderr.contains("crates/b/Cargo.toml: TOML parse error"), "{stderr}");
    write(&root, "crates/b/Cargo.toml", &package("b", "version = \"1.0.0\""));
    commit(&root);
    let (code, stderr, _) = per_crate(&root, &PER_CRATE);
    assert_eq!(code, Some(2), "its version before isn't known");
    assert!(stderr.contains("crates/b/Cargo.toml before the change: TOML parse error"), "{stderr}");
    write(&root, "crates/a/Cargo.toml", &package("a", "version = \"1.3.0\""));
    write(&root, "tests/x/Cargo.toml", "nor this");
    commit(&root);
    assert_eq!(per_crate(&root, &PER_CRATE).2[0], "a release a-v1.3.0", "nothing broken is touched but the test's");
}

#[test]
fn per_crate_refuses_what_it_could_miss() {
    let refused = |root: &Path, args: &[&str], why: &str| {
        let (code, stderr, _) = per_crate(root, args);
        assert_eq!(code, Some(2), "{stderr}");
        assert!(stderr.contains(why), "{why}: {stderr}");
    };
    let root = crates_repo("per_crate_refused");
    refused(&root, &["push", "--before", "HEAD^", "--per-crate", "--changelog", "x"], "crates/a/x");
    refused(&root, &["push", "--before", "HEAD^", "--per-crate", "--changelog", "../x"], "isn't a path inside each crate's directory");
    refused(&root, &["tag", "v1.1.0", "--per-crate"], "tag v1.1.0 doesn't match the version, 2.0.0");
    refused(&root, &["tag", "nightly", "--per-crate"], "tag `nightly` is no crate's");
    refused(&root, &["push", "--before", "HEAD^", "--crate-tag-format", "{name}/{version}"], "--per-crate");
    refused(&root, &["push", "--before", "HEAD^", "--per-crate", "--crate-tag-format", "v{version}"], "has no `{name}`");
    refused(
        &root,
        &["push", "--before", "HEAD^", "--per-crate", "--crate-tag-format", "{name}/{version}"],
        "`a-v1.0.0` looks like a's too",
    );
    refused(&root, &["push", "--before", "nowhere", "--per-crate"], "no commit `nowhere` here");
    git(&root, &["config", "core.sparseCheckout", "true"]);
    for args in [PER_CRATE.as_slice(), &["tag", "a-v1.1.0", "--per-crate"], &["manual", "--per-crate"]] {
        refused(&root, args, "a sparse checkout may lack crates");
    }
    git(&root, &["config", "core.sparseCheckout", "false"]);
    assert_eq!(per_crate(&root, &PER_CRATE).0, Some(0));

    let clone = root.with_file_name("per_crate_shallow");
    let _ = std::fs::remove_dir_all(&clone);
    let from = format!("file://{}", root.display());
    git(&root, &["clone", "-q", "--depth", "1", &from, clone.to_str().expect("UTF-8")]);
    refused(&clone, &["push", "--before", "HEAD", "--per-crate"], "a shallow clone may lack tags");

    write(&root, "crates/new/Cargo.toml", &package("new", "version = \"0.1.0\""));
    refused(&root, &PER_CRATE, "crates/new/Cargo.toml isn't a file in HEAD");
    write(&root, "crates/new/Cargo.toml", &package("new\\nmode=release", "version = \"0.1.0\""));
    refused(&root, &PER_CRATE, "`new\\nmode=release` isn't a package name");
}

/// Git names the change by the real path, so a crate behind a link would look as if it stayed the same.
#[cfg(unix)]
#[test]
fn per_crate_refuses_a_crate_behind_a_symbolic_link() {
    let root = crates_repo("per_crate_link");
    write(&root, "real/l/Cargo.toml", &package("l", "version = \"0.1.0\""));
    std::os::unix::fs::symlink("../real/l", root.join("crates/l")).expect("link");
    commit(&root);
    let (code, stderr, _) = per_crate(&root, &PER_CRATE);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("crates/l/Cargo.toml isn't a file in HEAD"), "{stderr}");
    // The manifest itself is the link.
    std::fs::remove_file(root.join("crates/l")).expect("rm");
    std::fs::create_dir(root.join("crates/l")).expect("mkdir");
    std::os::unix::fs::symlink("../../real/l/Cargo.toml", root.join("crates/l/Cargo.toml")).expect("link");
    commit(&root);
    write(&root, "real/l/Cargo.toml", &package("l", "version = \"0.2.0\""));
    commit(&root);
    let (code, stderr, _) = per_crate(&root, &PER_CRATE);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("crates/l/Cargo.toml isn't a file in HEAD"), "{stderr}");
    // One that is never released can be anywhere.
    write(&root, "real/l/Cargo.toml", &package("l", "version = \"0.1.0\"\npublish = false"));
    commit(&root);
    assert_eq!(per_crate(&root, &PER_CRATE).0, Some(0));
}
