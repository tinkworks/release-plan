//! A commit made through the GitHub git data API: the tree, commit and ref request bodies, the bump pull request's
//! title and words, and the answers read back. No I/O: the caller runs `gh` and hands the text over.
//!
//! The workflow made this commit in shell — a tree of the bump's files on `HEAD`'s tree, a commit on `HEAD`, the
//! `release-bump` branch moved or created, and the pull request opened or edited — across six copies of
//! `release.yml`. Here it is one place, and the sequence's steps are testable against a fake `gh`: a branch that
//! already exists, a pull request already open, a rerun after a half-done run.
//!
//! Only the command needs this, so the module comes with the `cli` feature, as [`crate::gather`] does.
//!
//! ```
//! use release_plan::Version;
//! use release_plan::apicommit::{File, pr_title, tree_body};
//!
//! let files = [File { path: "Cargo.toml", content: "[package]\nversion = \"0.4.1\"\n" }];
//! let body = tree_body("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &files).unwrap();
//! assert!(body.contains(r#""path":"Cargo.toml""#) && body.contains("0.4.1"));
//! assert_eq!(pr_title(&Version::new(0, 4, 1), &Version::new(0, 4, 0)), "Bump to 0.4.1 after v0.4.0");
//! ```

use semver::Version;
use serde_json::{Value, json};

use crate::Error;
use crate::gather::{is_sha, one};
use crate::tag::TagFormat;

/// A file the commit carries: its path in the tree, and what is in it now.
#[derive(Clone, Copy, Debug)]
pub struct File<'a> {
    /// The path, from the repository's top.
    pub path: &'a str,
    /// The file's content, exactly.
    pub content: &'a str,
}

/// The body of `POST git/trees`: `files` on top of `base_tree`, each as a whole-file `100644` blob, as the workflow
/// wrote them.
///
/// # Errors
///
/// When `base_tree` isn't a SHA, there are no files, or a path isn't one a tree can hold.
pub fn tree_body(base_tree: &str, files: &[File<'_>]) -> Result<String, Error> {
    checked_sha(base_tree, "the base tree")?;
    if files.is_empty() {
        return Err(Error("no files to commit".into()));
    }
    let mut tree = Vec::with_capacity(files.len());
    for file in files {
        checked_path(file.path)?;
        tree.push(json!({"path": file.path, "mode": "100644", "type": "blob", "content": file.content}));
    }
    body(json!({"base_tree": base_tree, "tree": tree}))
}

/// The body of `POST git/commits`: a commit with `message` on `parent`, with `tree`.
///
/// # Errors
///
/// When `tree` or `parent` isn't a SHA, or the message is empty.
pub fn commit_body(message: &str, tree: &str, parent: &str) -> Result<String, Error> {
    checked_sha(tree, "the tree")?;
    checked_sha(parent, "the parent")?;
    if message.trim().is_empty() {
        return Err(Error("the commit message is empty".into()));
    }
    body(json!({"message": message, "tree": tree, "parents": [parent]}))
}

/// The body of `POST git/refs`: create `refs/heads/<branch>` at `sha`.
///
/// # Errors
///
/// When `branch` isn't a branch name, or `sha` isn't a SHA.
pub fn ref_body(branch: &str, sha: &str) -> Result<String, Error> {
    checked_sha(sha, "the commit")?;
    body(json!({"ref": format!("refs/heads/{}", branch_name(branch)?), "sha": sha}))
}

/// The body of `PATCH git/refs/heads/<branch>`: move the branch to `sha`, forcefully — a rerun writes the bump on
/// main's new tip, and the old bump commit is superseded, as the workflow did it.
///
/// # Errors
///
/// When `sha` isn't a SHA.
pub fn ref_update_body(sha: &str) -> Result<String, Error> {
    checked_sha(sha, "the commit")?;
    body(json!({"sha": sha, "force": true}))
}

/// A branch name `gh` and the API can be handed without it meaning something else: no leading `-`, no whitespace or
/// refspec characters, no `..`, no empty or dotted segment.
///
/// # Errors
///
/// When it isn't one.
#[expect(clippy::case_sensitive_file_extension_comparisons, reason = "git refnames are case-sensitive, unlike file extensions")]
pub fn branch_name(name: &str) -> Result<String, Error> {
    let bad = || Error(format!("`{name}` isn't a branch name"));
    if name.is_empty()
        || name.starts_with('-')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.contains("..")
        || name
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || matches!(b, b'\\' | b'~' | b'^' | b':' | b'?' | b'*' | b'['))
    {
        return Err(bad());
    }
    if name.split('/').any(|s| s.is_empty() || s.starts_with('.') || s.ends_with(".lock")) {
        return Err(bad());
    }
    Ok(name.to_owned())
}

/// The pull request's title, as the workflow wrote it, naming the released version's tag `v<released>`.
pub fn pr_title(next: &Version, released: &Version) -> String {
    title(next, &TagFormat::default().name(released))
}

/// [`pr_title`], naming the released version's tag as `format` says.
///
/// # Errors
///
/// When the tag has a character other than an ASCII letter or digit, `.`, `-`, `_`, `+` or `/` (see [`pr_body_with`]).
pub fn pr_title_with(next: &Version, released: &Version, format: &TagFormat) -> Result<String, Error> {
    Ok(title(next, &plain_tag(released, format)?))
}

/// The pull request's body, the workflow's words: what moved, and that the release lock stays until it merges.
pub fn pr_body(next: &Version, released: &Version, files: &[String]) -> String {
    body_text(next, &TagFormat::default().name(released), files)
}

/// [`pr_body`], naming the released version's tag as `format` says.
///
/// # Errors
///
/// When the tag has a character other than an ASCII letter or digit, `.`, `-`, `_`, `+` or `/`. The title and body
/// go to GitHub as they are, and a workflow may read them: `$`, a backtick or a quote could mean something to a shell
/// that a workflow pastes the title into, `@` and `#` mention people and link issues in a body, and `<` starts HTML.
pub fn pr_body_with(next: &Version, released: &Version, files: &[String], format: &TagFormat) -> Result<String, Error> {
    Ok(body_text(next, &plain_tag(released, format)?, files))
}

fn title(next: &Version, tag: &str) -> String {
    format!("Bump to {next} after {tag}")
}

fn body_text(next: &Version, tag: &str, files: &[String]) -> String {
    format!(
        "{tag} is out. This moves main to {next} ({}), so main carries the next version again.\n\nUntil it \
         merges, the release lock (release-in-progress) stays and a new release is refused. Merge it, then dispatch \
         Release. Its `ci` checks only that this diff moves versions; if main moved under it, re-run this run's bump job.",
        files.join(", ")
    )
}

/// The released version's tag, refused when it has a character the title and body shouldn't carry as it is.
fn plain_tag(released: &Version, format: &TagFormat) -> Result<String, Error> {
    let tag = format.name(released);
    if tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._+/".contains(&b)) {
        Ok(tag)
    } else {
        Err(Error(format!(
            "the tag `{}` can't stand in the bump pull request's title and body as it is: only ASCII letters and digits, \
             `.`, `-`, `_`, `+` and `/`",
            tag.escape_debug()
        )))
    }
}

/// The SHA a created tree or commit answers with.
///
/// # Errors
///
/// When the text isn't that answer, or the SHA it names isn't one.
pub fn created_sha(text: &str, what: &str) -> Result<String, Error> {
    let value = one(text, what)?;
    let sha = value.get("sha").and_then(Value::as_str).ok_or_else(|| Error(format!("{what} has no `sha`")))?;
    if !is_sha(sha) {
        return Err(Error(format!("{what} named {}, which isn't a SHA", short(sha))));
    }
    Ok(sha.to_owned())
}

/// The first open pull request in a `gh pr list --json number` answer: `None` when there is none.
///
/// # Errors
///
/// When the text isn't that answer.
pub fn first_pr_number(text: &str) -> Result<Option<u64>, Error> {
    let value = one(text, "the pull request list")?;
    let list = value.as_array().ok_or_else(|| Error("the pull request list isn't a list".into()))?;
    list.first().map_or(Ok(None), |pr| {
        pr.get("number").and_then(Value::as_u64).map(Some).ok_or_else(|| Error("a listed pull request has no `number`".into()))
    })
}

/// The number in the URL `gh pr create` prints, its last path segment.
///
/// # Errors
///
/// When nothing `gh` printed ends in a pull request number.
pub fn pr_number_from_url(text: &str) -> Result<u64, Error> {
    let last = text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or_default().trim();
    last.rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| Error(format!("nothing printed ends in a pull request number: `{}`", short(last))))
}

fn body(value: serde_json::Value) -> Result<String, Error> {
    serde_json::to_string(&value).map_err(|e| Error(format!("the request body can't be written: {e}")))
}

fn checked_sha(sha: &str, what: &str) -> Result<(), Error> {
    if is_sha(sha) { Ok(()) } else { Err(Error(format!("{what} `{}` isn't a SHA", short(sha)))) }
}

fn checked_path(path: &str) -> Result<(), Error> {
    let bad = || Error(format!("`{}` isn't a path in a tree", short(path)));
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.bytes().any(|b| b.is_ascii_control()) {
        return Err(bad());
    }
    if path.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err(bad());
    }
    Ok(())
}

/// A value for an error message, cut down: an answer's text is a stranger's, and an error is printed whole.
fn short(text: &str) -> String {
    if text.len() <= 80 { format!("`{text}`") } else { "a long value".to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn a_tree_body_carries_each_file_whole() {
        let files = [
            File { path: "Cargo.toml", content: "[package]\nversion = \"0.4.1\"\n" },
            File { path: "weird \"name\".md", content: "tab\tand \"quotes\" and \\ slash" },
        ];
        let body = tree_body(SHA_A, &files).unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["base_tree"], SHA_A);
        assert_eq!(parsed["tree"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["tree"][0]["mode"], "100644");
        assert_eq!(parsed["tree"][0]["content"], files[0].content);
        assert_eq!(parsed["tree"][1]["content"], files[1].content, "content round-trips, escapes and all");
        assert!(tree_body(SHA_A, &[]).is_err(), "no files");
        assert!(tree_body("soon", &files).is_err(), "a base tree that isn't a SHA");
        for bad in ["", "/abs.md", "../up.md", "a/../b.md", "a//b.md", "a/./b.md", "a\\b.md"] {
            assert!(tree_body(SHA_A, &[File { path: bad, content: "x" }]).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_commit_body_names_its_tree_and_parent() {
        let body = commit_body("Bump to 0.4.1 after v0.4.0", SHA_A, SHA_B).unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["message"], "Bump to 0.4.1 after v0.4.0");
        assert_eq!(parsed["tree"], SHA_A);
        assert_eq!(parsed["parents"], json!([SHA_B]));
        assert!(commit_body(" ", SHA_A, SHA_B).is_err(), "an empty message");
        assert!(commit_body("x", "soon", SHA_B).is_err());
        assert!(commit_body("x", SHA_A, "soon").is_err());
    }

    #[test]
    fn a_ref_is_created_or_moved_forcefully() {
        let created: Value = serde_json::from_str(&ref_body("release-bump", SHA_A).unwrap()).unwrap();
        assert_eq!(created, json!({"ref": "refs/heads/release-bump", "sha": SHA_A}));
        let moved: Value = serde_json::from_str(&ref_update_body(SHA_A).unwrap()).unwrap();
        assert_eq!(moved, json!({"sha": SHA_A, "force": true}));
        assert!(ref_body("release-bump", "soon").is_err());
        assert!(ref_update_body("soon").is_err());
    }

    #[test]
    fn a_branch_name_is_one_a_command_line_can_carry() {
        for good in ["release-bump", "main", "work/58-gather", "release/0.1.1"] {
            assert_eq!(branch_name(good).unwrap(), good);
        }
        for bad in ["", "-x", "a b", "a..b", "a/", "a.", "a//b", ".hidden", "a.lock", "a/b.lock", "a:b", "a\\b", "a\nb"] {
            assert!(branch_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_pull_requests_words_are_the_workflows() {
        let (next, released) = (Version::new(0, 4, 1), Version::new(0, 4, 0));
        assert_eq!(pr_title(&next, &released), "Bump to 0.4.1 after v0.4.0");
        let body = pr_body(&next, &released, &["Cargo.toml".into(), "Cargo.lock".into(), "README.md".into()]);
        assert_eq!(
            body,
            "v0.4.0 is out. This moves main to 0.4.1 (Cargo.toml, Cargo.lock, README.md), so main carries the next \
             version again.\n\nUntil it merges, the release lock (release-in-progress) stays and a new release is \
             refused. Merge it, then dispatch Release. Its `ci` checks only that this diff moves versions; if main \
             moved under it, re-run this run's bump job."
        );
    }

    #[test]
    fn the_pull_requests_words_name_the_tag_in_the_format() {
        let (next, released) = (Version::new(0, 4, 1), Version::new(0, 4, 0));
        let files = ["Cargo.toml".to_owned(), "Cargo.lock".to_owned()];
        let default = TagFormat::default();
        assert_eq!(pr_title_with(&next, &released, &default).unwrap(), pr_title(&next, &released), "byte for byte");
        assert_eq!(pr_body_with(&next, &released, &files, &default).unwrap(), pr_body(&next, &released, &files), "byte for byte");
        for (format, tag) in [("{version}", "0.4.0"), ("v/{version}", "v/0.4.0"), ("tool_v{version}-final", "tool_v0.4.0-final")] {
            let format = TagFormat::parse(format).unwrap();
            assert_eq!(pr_title_with(&next, &released, &format).unwrap(), format!("Bump to 0.4.1 after {tag}"));
            let body = pr_body_with(&next, &released, &files, &format).unwrap();
            assert!(body.starts_with(&format!("{tag} is out. This moves main to 0.4.1 (Cargo.toml, Cargo.lock),")), "{body}");
            assert_eq!(body.replacen(tag, "v0.4.0", 1), pr_body(&next, &released, &files), "only the tag differs");
        }
    }

    #[test]
    fn a_tag_the_words_cant_carry_as_it_is_is_refused() {
        let (next, released) = (Version::new(0, 4, 1), Version::new(0, 4, 0));
        // Each is a tag git accepts, so `TagFormat::parse` takes it; the title and body don't.
        for format in [
            "$(id){version}",
            "`id`{version}",
            "v{version};x",
            "a&b{version}",
            "a|{version}",
            "<b>{version}",
            "'{version}'",
            "\"{version}\"",
        ]
        .into_iter()
        .chain(["@team-{version}", "#1-{version}", "v{version}!", "é{version}", "v{version}%0A", "(v){version}", "a=b{version}"])
        {
            let format = TagFormat::parse(format).unwrap();
            let err = pr_title_with(&next, &released, &format).unwrap_err().to_string();
            assert!(err.contains("can't stand in the bump pull request's title and body"), "{format}: {err}");
            assert!(pr_body_with(&next, &released, &[], &format).is_err(), "{format}");
        }
    }

    #[test]
    fn a_created_sha_and_a_pull_request_number_are_read_strictly() {
        assert_eq!(created_sha(&format!(r#"{{"sha":"{SHA_A}"}}"#), "the tree").unwrap(), SHA_A);
        for bad in ["{}", r#"{"sha":3}"#, r#"{"sha":"soon"}"#, "not json"] {
            assert!(created_sha(bad, "the tree").is_err(), "{bad:?}");
        }
        assert_eq!(first_pr_number("[]").unwrap(), None);
        assert_eq!(first_pr_number(r#"[{"number":77},{"number":78}]"#).unwrap(), Some(77));
        for bad in ["{}", r#"[{"number":"77"}]"#, r#"[{"n":77}]"#, "not json"] {
            assert!(first_pr_number(bad).is_err(), "{bad:?}");
        }
        assert_eq!(pr_number_from_url("https://github.com/example/repo/pull/77\n").unwrap(), 77);
        assert_eq!(pr_number_from_url("creating...\nhttps://github.com/example/repo/pull/77\n").unwrap(), 77);
        for bad in ["", "https://github.com/example/repo/pull/", "done"] {
            assert!(pr_number_from_url(bad).is_err(), "{bad:?}");
        }
    }
}
