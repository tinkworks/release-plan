//! The answers `gather` reads from the GitHub API, as the facts `lock` and `pick` take. No I/O: the caller runs `gh`
//! and `git`, and hands the text over.
//!
//! The workflow read these in shell, and a lenient read there became a wrong fact here: a tag that names no run, a run
//! whose status isn't one of GitHub's, a verdict at the wrong commit. So what isn't exactly the shape the API gives is
//! an error naming it, never a guess at the fact (`none`, `unknown` and `pending` are facts the API itself gives, and
//! are returned as such). The text is a stranger's, so it is bounded in size and depth before it is parsed, as with
//! [`crate::manifest`].
//!
//! Only the command needs this, so the module comes with the `cli` feature, and `serde_json` with it.
//!
//! ```
//! use release_plan::gather;
//! use release_plan::pick::Status;
//!
//! let runs = r#"{"workflow_runs":[{"status":"completed","conclusion":"timed_out"}]}"#;
//! assert_eq!(gather::verdict(runs).unwrap(), Status::Failure);
//! let tags = r#"[{"ref":"refs/tags/v1.9.0"},{"ref":"refs/tags/v1.10.0"},{"ref":"refs/tags/v-next"}]"#;
//! assert_eq!(gather::highest(tags).unwrap().unwrap().to_string(), "1.10.0");
//! ```

use semver::Version;
use serde_json::Value;

use crate::lock::{Owner, Tag};
use crate::pick::Status;
use crate::{Error, TagFormat};

/// Far above a real answer: the paginated tag list of a repository with thousands of tags. Past it, the fact isn't
/// read, so the caller can say so instead of spending the memory.
const MAX_BYTES: usize = 16 << 20;
/// Far above the API's own nesting.
const MAX_DEPTH: usize = 64;

/// A ref the API listed: its object's SHA, and whether that object is a commit or an annotated tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundRef {
    /// The object's SHA, in hexadecimal.
    pub sha: String,
    /// The object's type, as the API gives it (`commit`, `tag`, …).
    pub object_type: String,
}

/// The ref `want` in a `git/matching-refs` answer: `None` when the API lists no such ref. Several pages' answers
/// concatenated, as `gh --paginate` prints them, are read too.
///
/// # Errors
///
/// When the text isn't JSON of that shape, or a listed ref's object isn't a SHA in hexadecimal.
pub fn find_ref(text: &str, want: &str) -> Result<Option<FoundRef>, Error> {
    for page in many(text, "the list of refs")? {
        for entry in array(&page, "the list of refs")? {
            if req_str(entry, "ref", "a listed ref")? == want {
                let object = req(entry, "object", "a listed ref")?;
                return Ok(Some(FoundRef {
                    sha: req_sha(object, "sha", "a listed ref's object")?.to_owned(),
                    object_type: req_str(object, "type", "a listed ref's object")?.to_owned(),
                }));
            }
        }
    }
    Ok(None)
}

/// Who a lock commit names, and its parent: the commit C the lock was taken on. The message names the run as
/// `release lock: run <id>`, as the workflow writes it; anything else names nobody (`unknown`).
///
/// # Errors
///
/// When the text isn't a commit of that shape, its parent has no SHA, or the run id it names doesn't parse.
pub fn lock_commit(text: &str) -> Result<(Owner, String), Error> {
    let commit = one(text, "the lock commit")?;
    let message = req_str(&commit, "message", "the lock commit")?;
    let owner = lock_owner(message)?;
    let parents = array(req(&commit, "parents", "the lock commit")?, "the lock commit's parents")?;
    let parent = parents.first().ok_or_else(|| Error("the lock commit has no parent: it isn't a lock".into()))?;
    Ok((owner, req_sha(parent, "sha", "the lock commit's parent")?.to_owned()))
}

/// The run a lock commit's message names, from its first line.
fn lock_owner(message: &str) -> Result<Owner, Error> {
    let first = message.lines().next().unwrap_or_default();
    let Some(rest) = first.strip_prefix("release lock: run ") else { return Ok(Owner::Unknown) };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return Ok(Owner::Unknown);
    }
    digits.parse().map(Owner::Run).map_err(|_| Error(format!("the lock names run `{digits}`, which isn't one the API gives")))
}

/// An owner run's status, as `lock --owner-status` takes it: its status, or its conclusion once it is `completed`.
/// A status that isn't one of GitHub's is an error, the same refusal `lock` makes of it.
///
/// # Errors
///
/// When the text isn't a run of that shape, or the status (or the conclusion of a completed run) isn't GitHub's.
pub fn run_status(text: &str) -> Result<String, Error> {
    let run = one(text, "the owner run")?;
    let status = req_str(&run, "status", "the owner run")?;
    let value = if status == "completed" { req_str(&run, "conclusion", "the owner run")? } else { status };
    value.parse::<crate::lock::RunStatus>().map_err(|e| Error(format!("the owner run's status isn't one of GitHub's: {e}")))?;
    Ok(value.to_owned())
}

/// The run an annotated tag's message names: its first line is `release: run <id>`, whole. Any other message names
/// none (`unknown`), as a lightweight tag does.
///
/// # Errors
///
/// When the text isn't an annotated tag of that shape, or the run id it names doesn't parse.
pub fn annotated_tag_run(text: &str) -> Result<Tag, Error> {
    Ok(annotated_tag(text)?.1)
}

/// An annotated tag's target commit, and the run its message names: its first line is `release: run <id>`, whole.
/// Any other message names none (`unknown`).
///
/// # Errors
///
/// When the text isn't an annotated tag of that shape, or the run id it names doesn't parse.
pub fn annotated_tag(text: &str) -> Result<(String, Tag), Error> {
    let tag = one(text, "the annotated tag")?;
    let commit = req_sha(req(&tag, "object", "the annotated tag")?, "sha", "the annotated tag's object")?.to_owned();
    let message = req_str(&tag, "message", "the annotated tag")?;
    let first = message.lines().next().unwrap_or_default();
    let Some(rest) = first.strip_prefix("release: run ") else { return Ok((commit, Tag::Unnamed)) };
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Ok((commit, Tag::Unnamed));
    }
    let run = rest.parse().map(Tag::Run).map_err(|_| Error(format!("the tag names run `{rest}`, which isn't one the API gives")))?;
    Ok((commit, run))
}

/// A commit's own CI push run, its newest: `none` when there is none, `pending` while it hasn't finished, `success`
/// and `cancelled` as themselves, and every other conclusion a `failure` — the mapping `pick` reads.
///
/// # Errors
///
/// When the text isn't a run list of that shape: no runs is a fact, a run without a status is not.
pub fn verdict(text: &str) -> Result<Status, Error> {
    let runs = one(text, "ci.yml's runs")?;
    let runs = array(req(&runs, "workflow_runs", "ci.yml's runs")?, "ci.yml's runs")?;
    let Some(run) = runs.first() else { return Ok(Status::None) };
    if req_str(run, "status", "ci.yml's newest run")? != "completed" {
        return Ok(Status::Pending);
    }
    // No conclusion on a completed run reads as the shell read it: a failure.
    Ok(match run.get("conclusion") {
        Some(Value::String(conclusion)) => match conclusion.as_str() {
            "success" => Status::Success,
            "cancelled" => Status::Cancelled,
            _ => Status::Failure,
        },
        Some(Value::Null) | None => Status::Failure,
        Some(_) => return Err(Error("ci.yml's newest run: its conclusion isn't text".into())),
    })
}

/// The highest `X.Y.Z` version that has a tag, from a paginated `matching-refs/tags/v` answer: `None` when no tag is
/// one. A tag that looks like a version but isn't one (a leading zero) is an error: `pick` would refuse it too, and
/// quietly skipping it could pick a release the tag already covers.
///
/// # Errors
///
/// When the text isn't a list of refs of that shape, or such a tag isn't a version.
pub fn highest(text: &str) -> Result<Option<Version>, Error> {
    highest_in(text, &TagFormat::default())
}

/// [`highest`], for tags named as `format` says, from a paginated `matching-refs/tags/<its prefix>` answer. Tags in
/// another format are passed over: `None` can mean that every tag is, which [`TagFormat::newest`] on [`tag_names`]
/// of every tag tells apart from there being none.
///
/// # Errors
///
/// As [`highest`].
pub fn highest_in(text: &str, format: &TagFormat) -> Result<Option<Version>, Error> {
    let mut best: Option<Version> = None;
    for name in tag_names(text)? {
        let Some(inner) = format.inner(&name) else { continue };
        let fields: Vec<&str> = inner.split('.').collect();
        if fields.len() != 3 || fields.iter().any(|f| f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let version = format.version(&name).ok_or_else(|| Error(format!("the tag `{name}` looks like a version and isn't one")))?;
        if best.as_ref().is_none_or(|b| version > *b) {
            best = Some(version);
        }
    }
    Ok(best)
}

/// The names of the tags in a paginated `matching-refs/tags/...` answer, without `refs/tags/`.
///
/// # Errors
///
/// When the text isn't a list of refs of that shape.
pub fn tag_names(text: &str) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    for page in many(text, "the list of tags")? {
        for entry in array(&page, "the list of tags")? {
            let reference = req_str(entry, "ref", "a listed tag")?;
            if let Some(name) = reference.strip_prefix("refs/tags/") {
                names.push(name.to_owned());
            }
        }
    }
    Ok(names)
}

/// Main's first-parent history from `git log --first-parent --format='%H %ct'`: each commit's SHA and commit time,
/// newest first.
///
/// # Errors
///
/// When a line isn't `<sha> <unix time>`, a SHA isn't hexadecimal, or there is no commit at all.
pub fn parse_log(text: &str) -> Result<Vec<(String, i64)>, Error> {
    let mut history = Vec::new();
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let bad = |what: &str| Error(format!("the history, line {}: {what}: `{line}`", n + 1));
        let [sha, time] = line.split_whitespace().collect::<Vec<_>>()[..] else { return Err(bad("not `<sha> <unix time>`")) };
        if !is_sha(sha) {
            return Err(bad("the SHA isn't hexadecimal"));
        }
        let time = time.parse().map_err(|_| bad("the time isn't seconds since 1970"))?;
        history.push((sha.to_owned(), time));
    }
    if history.is_empty() {
        return Err(Error("the history is empty: the tip names no commit".into()));
    }
    Ok(history)
}

/// The `--require` the walk must reach: the SHA itself, when it is a full one and one of `history`'s. Otherwise
/// `None`, and the walk stops at the first green one as usual; `pick` refuses a required commit it can't be shown
/// to contain, so nothing is hidden by not walking to it.
pub fn required(require: Option<&str>, history: &[(String, i64)]) -> Option<String> {
    let require = require.filter(|r| r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))?;
    history.iter().find(|(sha, _)| sha == require).map(|(sha, _)| sha.clone())
}

/// Whether the walk stops after `listed`: the first green one is listed and any required commit has been reached, or
/// — with no override — nothing past the limit can be C, so listing more says nothing `pick` would read differently.
/// `pick`'s window is the same one past the limit, so the list it gets is the list it judges.
pub fn stopped(listed: &[(String, Status)], require_pending: bool, max_commits: usize, overridden: bool) -> bool {
    let green = listed.iter().any(|(_, s)| *s == Status::Success);
    (green && !require_pending) || (!green && !overridden && listed.len() > max_commits)
}

/// A repository slug, `owner/repo`, as `GITHUB_REPOSITORY` gives it.
///
/// # Errors
///
/// When it isn't exactly that.
pub fn slug(text: &str) -> Result<String, Error> {
    let [owner, repo] = text.split('/').collect::<Vec<_>>()[..] else {
        return Err(Error(format!("`{text}` isn't <owner>/<repo>")));
    };
    if !part(owner) || !part(repo) {
        return Err(Error(format!("`{text}` isn't <owner>/<repo>")));
    }
    Ok(text.to_owned())
}

/// The slug in a remote's URL — `https://github.com/owner/repo`, `ssh://git@github.com/owner/repo` or
/// `git@github.com:owner/repo`, each with or without `.git` — never echoing the URL, which can carry a token.
///
/// # Errors
///
/// When the URL isn't one of those.
pub fn slug_from_remote(url: &str) -> Result<String, Error> {
    let path =
        if let Some(rest) = url.strip_prefix("ssh://").or_else(|| url.strip_prefix("https://")).or_else(|| url.strip_prefix("http://")) {
            rest.split_once('/').map(|(_, p)| p)
        } else if !url.contains("://") {
            url.split_once(':').filter(|(host, _)| host.contains('@')).map(|(_, p)| p)
        } else {
            None
        };
    let bad = || Error("the origin remote isn't a repository URL gather can read".into());
    let path = path.ok_or_else(bad)?.trim_end_matches('/');
    let segments: Vec<&str> = path.trim_end_matches(".git").split('/').filter(|s| !s.is_empty()).collect();
    let [owner, repo] = segments[..] else { return Err(bad()) };
    slug(&format!("{owner}/{repo}")).map_err(|_| bad())
}

fn part(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name != ".."
}

/// Lowercase or uppercase hexadecimal, a full SHA.
pub(crate) fn is_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn checked(text: &str, what: &str) -> Result<(), Error> {
    if text.len() > MAX_BYTES {
        return Err(Error(format!("{what} has {} bytes, and at most {MAX_BYTES} are read", text.len())));
    }
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for b in text.bytes() {
        if quoted {
            escaped = if b == b'\\' { !escaped } else { false };
            quoted = b != b'"' || escaped;
            continue;
        }
        match b {
            b'"' => quoted = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(Error(format!("{what} is nested more than {MAX_DEPTH} deep")));
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn one(text: &str, what: &str) -> Result<Value, Error> {
    checked(text, what)?;
    serde_json::from_str(text).map_err(|e| Error(format!("{what}: not JSON ({e})")))
}

/// One `gh --paginate` answer: several JSON texts, one per page, back to back.
fn many(text: &str, what: &str) -> Result<Vec<Value>, Error> {
    checked(text, what)?;
    let pages: Result<Vec<Value>, _> = serde_json::Deserializer::from_str(text).into_iter().collect();
    match pages {
        Ok(pages) if !pages.is_empty() => Ok(pages),
        Ok(_) => Err(Error(format!("{what}: no JSON in it"))),
        Err(e) => Err(Error(format!("{what}: not JSON ({e})"))),
    }
}

fn req<'a>(value: &'a Value, key: &str, what: &str) -> Result<&'a Value, Error> {
    value.get(key).ok_or_else(|| Error(format!("{what} has no `{key}`")))
}

fn req_str<'a>(value: &'a Value, key: &str, what: &str) -> Result<&'a str, Error> {
    req(value, key, what)?.as_str().ok_or_else(|| Error(format!("{what}'s `{key}` isn't text")))
}

fn req_sha<'a>(value: &'a Value, key: &str, what: &str) -> Result<&'a str, Error> {
    let sha = req_str(value, key, what)?;
    if !is_sha(sha) {
        return Err(Error(format!("{what}'s `{key}` `{sha}` isn't a SHA")));
    }
    Ok(sha)
}

fn array<'a>(value: &'a Value, what: &str) -> Result<Vec<&'a Value>, Error> {
    value.as_array().map(|a| a.iter().collect()).ok_or_else(|| Error(format!("{what} isn't a list")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn a_lock_commit_names_its_run_and_its_parent() {
        let text = format!(r#"{{"message":"release lock: run 111\n","parents":[{{"sha":"{SHA_B}"}}]}}"#);
        assert_eq!(lock_commit(&text).unwrap(), (Owner::Run(111), SHA_B.to_owned()));
        // Trailing text after the id is the shell's capture too.
        let text = format!(r#"{{"message":"release lock: run 111 (by hand)\nmore","parents":[{{"sha":"{SHA_B}"}}]}}"#);
        assert_eq!(lock_commit(&text).unwrap().0, Owner::Run(111));
        for message in ["made by hand", "release lock: run", "release lock: run x", ""] {
            let text = format!(r#"{{"message":{message:?},"parents":[{{"sha":"{SHA_B}"}}]}}"#);
            assert_eq!(lock_commit(&text).unwrap().0, Owner::Unknown, "{message}");
        }
        let text = format!(r#"{{"message":"release lock: run 99999999999999999999999999","parents":[{{"sha":"{SHA_B}"}}]}}"#);
        assert!(lock_commit(&text).is_err(), "a run id the API never gives");
        let text = r#"{"message":"release lock: run 1","parents":[]}"#;
        assert!(lock_commit(text).is_err(), "no parent: {text} isn't a lock");
        assert!(lock_commit("not json").is_err());
        assert!(lock_commit("{}").is_err(), "no message");
    }

    #[test]
    fn a_run_status_is_its_conclusion_once_completed() {
        assert_eq!(run_status(r#"{"status":"completed","conclusion":"failure"}"#).unwrap(), "failure");
        assert_eq!(run_status(r#"{"status":"completed","conclusion":"cancelled"}"#).unwrap(), "cancelled");
        assert_eq!(run_status(r#"{"status":"in_progress","conclusion":null}"#).unwrap(), "in_progress");
        assert_eq!(run_status(r#"{"status":"queued"}"#).unwrap(), "queued");
        assert!(run_status(r#"{"status":"completed"}"#).is_err(), "completed with no conclusion");
        assert!(run_status(r#"{"status":"banana"}"#).is_err(), "not one of GitHub's");
        assert!(run_status("[]").is_err());
    }

    #[test]
    fn only_a_tag_whose_first_line_names_a_run_names_one() {
        let tag = |message: &str| format!(r#"{{"object":{{"sha":"{SHA_A}"}},"message":{message:?}}}"#);
        assert_eq!(annotated_tag_run(&tag("release: run 42\n")).unwrap(), Tag::Run(42));
        assert_eq!(annotated_tag(&tag("release: run 42\n")).unwrap(), (SHA_A.to_owned(), Tag::Run(42)));
        for message in ["release: run 42 extra", "release: run ", "v1.0.0", ""] {
            assert_eq!(annotated_tag_run(&tag(message)).unwrap(), Tag::Unnamed, "{message:?}");
        }
        assert!(annotated_tag_run(&tag("release: run 99999999999999999999999999")).is_err());
        assert!(annotated_tag_run("{}").is_err(), "no object");
    }

    #[test]
    fn a_ref_is_found_by_its_whole_name_in_any_page() {
        let page = format!(r#"[{{"ref":"refs/heads/release-in-progress-old","object":{{"sha":"{SHA_B}","type":"commit"}}}}]"#);
        let text = format!("{page}\n{page}");
        assert_eq!(find_ref(&text, "refs/heads/release-in-progress").unwrap(), None);
        let text = format!(r#"[{{"ref":"refs/tags/v1.0.0","object":{{"sha":"{SHA_A}","type":"tag"}}}}]"#);
        assert_eq!(find_ref(&text, "refs/tags/v1.0.0").unwrap(), Some(FoundRef { sha: SHA_A.to_owned(), object_type: "tag".into() }));
        let text = r#"[{"ref":"refs/tags/v1.0.0","object":{"sha":"soon","type":"tag"}}]"#;
        assert!(find_ref(text, "refs/tags/v1.0.0").is_err(), "a SHA that isn't one, refused before it is used in a path");
        assert!(find_ref("{}", "refs/tags/v1.0.0").is_err(), "not a list");
    }

    #[test]
    fn a_commit_verdict_is_its_newest_runs() {
        let runs = |status: &str, conclusion: &str| format!(r#"{{"workflow_runs":[{{"status":{status:?},"conclusion":{conclusion}}}]}}"#);
        assert_eq!(verdict(&runs("completed", r#""success""#)).unwrap(), Status::Success);
        assert_eq!(verdict(&runs("completed", r#""cancelled""#)).unwrap(), Status::Cancelled);
        for conclusion in [r#""failure""#, r#""timed_out""#, r#""neutral""#, "null"] {
            assert_eq!(verdict(&runs("completed", conclusion)).unwrap(), Status::Failure, "{conclusion}");
        }
        for status in ["in_progress", "queued", "waiting"] {
            assert_eq!(verdict(&runs(status, "null")).unwrap(), Status::Pending, "{status}");
        }
        assert_eq!(verdict(r#"{"workflow_runs":[]}"#).unwrap(), Status::None);
        assert!(verdict(r#"{"workflow_runs":[{}]}"#).is_err(), "a run with no status");
        assert!(verdict(r#"{"workflow_runs":[{"status":"completed","conclusion":3}]}"#).is_err(), "a conclusion that isn't text");
        assert!(verdict("{}").is_err(), "no runs at all");
    }

    #[test]
    fn the_highest_tag_is_a_version_not_text() {
        let tags = r#"[{"ref":"refs/tags/v1.9.0"},{"ref":"refs/tags/v1.10.0"},{"ref":"refs/tags/v1.10.0-rc.1"},{"ref":"refs/tags/v-next"},{"ref":"refs/tags/velocity"}]"#;
        assert_eq!(highest(tags).unwrap().unwrap().to_string(), "1.10.0");
        assert_eq!(highest("[]").unwrap(), None);
        assert_eq!(highest("").unwrap_err().to_string(), "the list of tags: no JSON in it");
        assert!(highest(r#"[{"ref":"refs/tags/v01.2.3"}]"#).is_err(), "looks like a version and isn't one");
        let nushell = TagFormat::parse("{version}").unwrap();
        let tags = r#"[{"ref":"refs/tags/0.117.0"},{"ref":"refs/tags/0.118.0"},{"ref":"refs/tags/v9.0.0"},{"ref":"refs/tags/latest"}]"#;
        assert_eq!(highest_in(tags, &nushell).unwrap().unwrap().to_string(), "0.118.0", "v9.0.0 is another format");
        assert_eq!(highest(tags).unwrap().unwrap().to_string(), "9.0.0");
        assert!(highest_in(r#"[{"ref":"refs/tags/01.2.3"}]"#, &nushell).is_err(), "looks like a version and isn't one");
        let rustls = TagFormat::parse("v/{version}").unwrap();
        assert_eq!(highest_in(r#"[{"ref":"refs/tags/v/0.23.29"}]"#, &rustls).unwrap().unwrap().to_string(), "0.23.29");
        assert_eq!(tag_names(tags).unwrap(), ["0.117.0", "0.118.0", "v9.0.0", "latest"]);
        assert_eq!(tag_names("[]").unwrap(), Vec::<String>::new());
        assert!(tag_names("{}").is_err(), "not a list");
        assert!(highest(r#"[{"ref":3}]"#).is_err());
    }

    #[test]
    fn the_history_is_sha_and_time_each_line() {
        let text = format!("{SHA_A} 1760000000\n\n{SHA_B} 1760000100\n");
        assert_eq!(parse_log(&text).unwrap(), [(SHA_A.to_owned(), 1_760_000_000), (SHA_B.to_owned(), 1_760_000_100)]);
        for bad in ["", "soon 1", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa soon"] {
            assert!(parse_log(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_walk_stops_at_the_first_green_once_the_required_commit_is_listed() {
        let listed = |statuses: &[Status]| statuses.iter().enumerate().map(|(i, s)| (format!("{i:040}"), *s)).collect::<Vec<_>>();
        let history: Vec<(String, i64)> = (0..5).map(|i| (format!("{i:040}"), i)).collect();
        // Both sides of the green rule.
        assert!(!stopped(&listed(&[Status::Failure]), false, 10, false));
        assert!(stopped(&listed(&[Status::Success]), false, 10, false));
        assert!(!stopped(&listed(&[Status::Success]), true, 10, false), "the required commit isn't listed yet");
        assert!(stopped(&listed(&[Status::Failure, Status::Success]), false, 10, false));
        // Both sides of the cap, and an override past it.
        assert!(!stopped(&listed(&[Status::Failure; 2]), false, 2, false));
        assert!(stopped(&listed(&[Status::Failure; 3]), false, 2, false), "one past the limit is `pick`'s window");
        assert!(!stopped(&listed(&[Status::Failure; 3]), false, 2, true), "an override walks on");
        assert!(stopped(&listed(&[Status::Failure; 3]), true, 2, false), "the cap stops even awaiting the required one");

        assert_eq!(required(Some(&history[3].0), &history).as_deref(), Some(history[3].0.as_str()));
        for none in [None, Some("short"), Some("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"), Some(&"f".repeat(40))] {
            assert_eq!(required(none, &history), None, "{none:?}");
        }
    }

    #[test]
    fn a_slug_is_owner_and_repo_and_a_remote_gives_one() {
        assert_eq!(slug("tinkworks/release-plan").unwrap(), "tinkworks/release-plan");
        for bad in ["release-plan", "a/b/c", "/repo", "owner/", "own er/repo", "../repo", "owner/repo\nx"] {
            assert!(slug(bad).is_err(), "{bad:?}");
        }
        for (url, want) in [
            ("https://github.com/tinkworks/release-plan.git", "tinkworks/release-plan"),
            ("https://github.com/tinkworks/release-plan", "tinkworks/release-plan"),
            ("ssh://git@github.com/tinkworks/release-plan.git", "tinkworks/release-plan"),
            ("git@github.com:tinkworks/release-plan.git", "tinkworks/release-plan"),
        ] {
            assert_eq!(slug_from_remote(url).unwrap(), want, "{url}");
        }
        for bad in ["https://github.com/onlyowner", "not a url", "https://github.com/a/b/c"] {
            assert!(slug_from_remote(bad).is_err(), "{bad:?}");
        }
        assert!(!slug_from_remote("https://x-access-token:secret@github.com/a").unwrap_err().to_string().contains("secret"));
    }

    #[test]
    fn text_deeper_than_the_api_nests_is_refused_before_it_is_parsed() {
        let deep = "[".repeat(200);
        assert!(verdict(&deep).is_err(), "a stack, not JSON to recurse over");
        let bracket_in_a_string = r#"{"workflow_runs":[],"note":"[[[["}"#;
        assert_eq!(verdict(bracket_in_a_string).unwrap(), Status::None, "brackets in a string aren't nesting");
    }
}
