//! Which commit a release dispatched from the main branch tags: C, the newest whose own CI run passed. No git, files or
//! clock.

use std::fmt;

use semver::Version;

use crate::lock::{FAILED, RUNNING};
use crate::{Error, TagFormat};

/// The verdict of a commit's own CI push run, its latest attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// It passed.
    Success,
    /// It failed.
    Failure,
    /// It was cancelled, such as when a newer push replaced it.
    Cancelled,
    /// It hasn't finished, or hasn't started.
    Pending,
    /// There is none.
    None,
}

impl std::str::FromStr for Status {
    type Err = Error;

    /// A GitHub run's status, or its conclusion once it is `completed`, as `lock` reads it (`none` for no run):
    /// not finished is `pending`, `cancelled` stays itself, every other conclusion but `success` is a `failure`.
    fn from_str(s: &str) -> Result<Self, Error> {
        Ok(match s {
            "success" => Status::Success,
            "cancelled" => Status::Cancelled,
            "none" => Status::None,
            s if RUNNING.contains(&s) => Status::Pending,
            s if FAILED.contains(&s) => Status::Failure,
            other => {
                return Err(Error(format!(
                    "status `{other}` isn't one of GitHub's ({}, success, {}) or none",
                    RUNNING.join(", "),
                    FAILED.join(", ")
                )));
            }
        })
    }
}

/// A commit of the main branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    /// Its SHA, in hexadecimal.
    pub sha: String,
    /// Its commit time, in seconds since 1970.
    pub time: i64,
    /// Its own CI run's verdict.
    pub status: Status,
}

/// Reads the commits, one a line: `<sha> <unix time> <status>`, newest first. Blank lines are skipped.
///
/// # Errors
///
/// A line that isn't three such fields, a SHA that isn't hexadecimal, or no commit at all.
pub fn parse_commits(text: &str) -> Result<Vec<Commit>, Error> {
    let mut commits = Vec::new();
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let bad = |what: &str| Error(format!("line {}: {what}: `{line}`", n + 1));
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [sha, time, status] = fields[..] else { return Err(bad("not `<sha> <unix time> <status>`")) };
        if !is_sha(sha, 4) {
            return Err(bad("the SHA isn't hexadecimal"));
        }
        let time = time.parse().map_err(|_| bad("the time isn't seconds since 1970"))?;
        commits.push(Commit { sha: sha.to_owned(), time, status: status.parse().map_err(|e: Error| bad(&e.0))? });
    }
    if commits.is_empty() {
        return Err(Error("no commits: the list is empty".into()));
    }
    Ok(commits)
}

/// Lowercase hexadecimal, from `min` to 64 digits.
fn is_sha(text: &str, min: usize) -> bool {
    (min..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// How far behind the tip a release may be without an override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Commits between C and the tip.
    pub commits: usize,
    /// Hours between their commit times.
    pub hours: u64,
}

/// What `pick` decides from.
#[derive(Clone, Debug)]
pub struct Facts<'a> {
    /// The main branch's first-parent commits, the tip first.
    pub commits: &'a [Commit],
    /// The highest version that has a tag; `None` when none has.
    pub highest: Option<&'a Version>,
    /// How far behind the tip C may be.
    pub limits: Limits,
    /// Why a C over the limits is fine; `None` refuses it.
    pub override_reason: Option<&'a str>,
    /// A full SHA that C must contain, such as a security fix's. It has to be one of `commits`, at C or older.
    pub require: Option<&'a str>,
}

/// What to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Release C.
    Release,
    /// The tip's own run hasn't finished: ask again once it has.
    Wait,
    /// Release nothing.
    Refuse,
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Release => "release",
            Mode::Wait => "wait",
            Mode::Refuse => "refuse",
        })
    }
}

/// The answer. Displayed, it is `key=value` lines, ready for `$GITHUB_OUTPUT`; what isn't known is empty.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Pick {
    /// What to do.
    pub mode: Mode,
    /// Why, for people.
    pub why: String,
    /// C's SHA, once one is found.
    pub c: Option<String>,
    /// C's version, once read.
    pub version: Option<Version>,
    /// The commits between C and the tip.
    pub behind: Option<usize>,
    /// Whole hours between C's and the tip's commit times.
    pub hours: Option<u64>,
    /// The commits newer than C, which this release leaves out, the tip first.
    pub left_out: Vec<String>,
    /// C's version's tag, in the tag format picked with, once its version is read.
    pub tag: Option<String>,
}

impl Pick {
    fn new(mode: Mode, why: String) -> Pick {
        Pick { mode, why, c: None, version: None, behind: None, hours: None, left_out: Vec::new(), tag: None }
    }
}

impl fmt::Display for Pick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let show = |o: Option<String>| o.unwrap_or_default();
        writeln!(f, "mode={}", self.mode)?;
        writeln!(f, "why={}", self.why.replace(['\r', '\n'], " "))?;
        writeln!(f, "c={}", show(self.c.clone()))?;
        writeln!(f, "version={}", show(self.version.as_ref().map(Version::to_string)))?;
        writeln!(f, "tag={}", show(self.tag.clone()))?;
        writeln!(f, "behind={}", show(self.behind.map(|n| n.to_string())))?;
        writeln!(f, "hours={}", show(self.hours.map(|n| n.to_string())))?;
        writeln!(f, "left-out={}", self.left_out.join(" "))
    }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

/// Picks C: the newest commit whose own CI run passed, within the limits, containing `require`, and with a version
/// above every tag. `version_at` reads a commit's version; it is asked only for C.
///
/// A pending tip is waited for, since it may become C. Only a commit's own green run counts: a red commit after a
/// green one doesn't make the green one red, and a green one after a red one doesn't make it green.
///
/// # Errors
///
/// When the facts can't be right: no commits, one listed twice, a `require` that isn't a full SHA. And whatever
/// `version_at` returns.
pub fn decide<E: From<Error>>(facts: &Facts<'_>, version_at: impl FnOnce(&str) -> Result<Version, E>) -> Result<Pick, E> {
    decide_with(facts, &TagFormat::default(), version_at)
}

/// [`decide`], with tags named as `format` says: [`Pick::tag`] and the reasons name tags in it.
///
/// # Errors
///
/// As [`decide`].
pub fn decide_with<E: From<Error>>(
    facts: &Facts<'_>,
    format: &TagFormat,
    version_at: impl FnOnce(&str) -> Result<Version, E>,
) -> Result<Pick, E> {
    let commits = facts.commits;
    let tip = commits.first().ok_or_else(|| Error("no commits: the list is empty".into()))?;
    for (n, c) in commits.iter().enumerate() {
        if commits[..n].iter().any(|o| o.sha == c.sha) {
            return Err(Error(format!("commit {} is listed twice", c.sha)).into());
        }
    }
    if let Some(require) = facts.require
        && !(is_sha(require, 40) && matches!(require.len(), 40 | 64))
    {
        return Err(Error(format!("--require wants a full commit SHA, not `{require}`")).into());
    }
    if tip.status == Status::Pending {
        return Ok(Pick::new(Mode::Wait, format!("the tip {}'s own CI run hasn't finished", short(&tip.sha))));
    }
    let overridden = facts.override_reason.filter(|r| !r.trim().is_empty());
    // Without an override, nothing past the limit can be C, so there is no need to look further.
    let window = if overridden.is_some() { commits.len() } else { commits.len().min(facts.limits.commits.saturating_add(1)) };
    let Some(behind) = commits[..window].iter().position(|c| c.status == Status::Success) else {
        return Ok(Pick::new(Mode::Refuse, format!("no commit among the {window} nearest the tip has a green CI run of its own")));
    };
    let c = &commits[behind];
    let seconds = u64::try_from(tip.time.saturating_sub(c.time)).unwrap_or(0);
    let mut pick = Pick::new(Mode::Release, String::new());
    pick.c = Some(c.sha.clone());
    pick.behind = Some(behind);
    pick.hours = Some(seconds / 3600);
    pick.left_out = commits[..behind].iter().map(|c| c.sha.clone()).collect();
    let limits = facts.limits;
    let over = behind > limits.commits || seconds > limits.hours.saturating_mul(3600);
    let mut why = format!("{} is the newest commit whose own CI run passed, {behind} behind the tip", short(&c.sha));
    if over {
        let distance = format!(
            "{} is {behind} commits and {} hours behind the tip, over the limits of {} commits and {} hours",
            short(&c.sha),
            seconds / 3600,
            limits.commits,
            limits.hours
        );
        let Some(reason) = overridden else {
            return Ok(Pick { mode: Mode::Refuse, why: format!("{distance}: fix main, or override with a reason"), ..pick });
        };
        why = format!("{distance}, by override: {reason}");
    }
    if let Some(require) = facts.require {
        let at = commits.iter().position(|c| c.sha == require);
        let refused = match at {
            Some(at) if at >= behind => None,
            Some(_) => Some(format!("C {} doesn't contain {}: it needs a green run at or after it", short(&c.sha), short(require))),
            None => Some(format!("{} isn't among the {} commits given: C can't be shown to contain it", short(require), commits.len())),
        };
        if let Some(why) = refused {
            return Ok(Pick { mode: Mode::Refuse, why, ..pick });
        }
        why.push_str(&format!(", and contains {}", short(require)));
    }
    let version = version_at(&c.sha)?;
    pick.tag = Some(format.name(&version));
    pick.version = Some(version.clone());
    if let Some(highest) = facts.highest
        && version <= *highest
    {
        let why = format!("{version} isn't above the highest tag, {}: main must carry the next version", format.name(highest));
        return Ok(Pick { mode: Mode::Refuse, why, ..pick });
    }
    Ok(Pick { why, ..pick })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3600;

    fn sha(n: usize) -> String {
        format!("{n:040x}")
    }

    /// Commits from the tip back, an hour apart, with these statuses.
    fn commits(statuses: &[Status]) -> Vec<Commit> {
        let n = statuses.len();
        statuses
            .iter()
            .enumerate()
            .map(|(i, s)| Commit { sha: sha(n - i), time: i64::try_from(n - i).unwrap() * HOUR, status: *s })
            .collect()
    }

    fn facts(commits: &[Commit]) -> Facts<'_> {
        Facts { commits, highest: None, limits: Limits { commits: 10, hours: 24 }, override_reason: None, require: None }
    }

    #[expect(clippy::unnecessary_wraps, reason = "what `decide` takes")]
    fn version(_: &str) -> Result<Version, Error> {
        Ok(Version::new(1, 0, 0))
    }

    use Status::{Cancelled, Failure, None as Nothing, Pending, Success};

    #[test]
    fn every_github_status_and_conclusion_is_read() {
        for s in ["pending", "queued", "in_progress", "waiting", "requested", "running"] {
            assert_eq!(s.parse::<Status>().unwrap(), Pending, "{s}");
        }
        for s in ["failure", "timed_out", "startup_failure", "neutral", "skipped", "stale", "action_required"] {
            assert_eq!(s.parse::<Status>().unwrap(), Failure, "{s}");
        }
        assert_eq!("success".parse::<Status>().unwrap(), Success);
        assert_eq!("cancelled".parse::<Status>().unwrap(), Cancelled);
        assert_eq!("none".parse::<Status>().unwrap(), Nothing);
        for s in ["", "completed", "Success", "done", "unknown", " success"] {
            assert!(s.parse::<Status>().is_err(), "{s:?}");
        }
    }

    #[test]
    fn a_pending_tip_is_waited_for() {
        let list = commits(&[Pending, Success]);
        assert_eq!(decide(&facts(&list), version).unwrap().mode, Mode::Wait);
        // An older pending one is not.
        let list = commits(&[Failure, Pending, Success]);
        let pick = decide(&facts(&list), version).unwrap();
        assert_eq!((pick.mode, pick.behind), (Mode::Release, Some(2)));
    }

    #[test]
    fn only_a_commits_own_green_run_counts() {
        for statuses in [[Failure, Success], [Cancelled, Success], [Nothing, Success]] {
            let list = commits(&statuses);
            let pick = decide(&facts(&list), version).unwrap();
            assert_eq!(pick.c.as_deref(), Some(list[1].sha.as_str()), "{statuses:?}");
            assert_eq!(pick.left_out, [list[0].sha.clone()]);
        }
        let list = commits(&[Failure, Cancelled, Nothing]);
        assert_eq!(decide(&facts(&list), version).unwrap().mode, Mode::Refuse);
    }

    #[test]
    fn too_far_behind_is_refused_unless_overridden() {
        let mut statuses = vec![Failure; 10];
        statuses.push(Success);
        let list = commits(&statuses);
        assert_eq!(decide(&facts(&list), version).unwrap().behind, Some(10), "at the limit");
        statuses.insert(0, Failure);
        let list = commits(&statuses);
        let pick = decide(&facts(&list), version).unwrap();
        assert_eq!(pick.mode, Mode::Refuse);
        assert_eq!(pick.why, "no commit among the 11 nearest the tip has a green CI run of its own");
        let overridden = Facts { override_reason: Some("main is red for a known flake"), ..facts(&list) };
        let pick = decide(&overridden, version).unwrap();
        assert_eq!((pick.mode, pick.behind), (Mode::Release, Some(11)));
        assert!(pick.why.ends_with("by override: main is red for a known flake"), "{}", pick.why);
        let blank = Facts { override_reason: Some(" "), ..facts(&list) };
        assert_eq!(decide(&blank, version).unwrap().mode, Mode::Refuse, "an override needs a reason");

        // Hours: more than the limit, not as many.
        let mut list = commits(&[Failure, Success]);
        list[0].time = list[1].time + 24 * HOUR;
        assert_eq!(decide(&facts(&list), version).unwrap().mode, Mode::Release);
        list[0].time += 1;
        let pick = decide(&facts(&list), version).unwrap();
        assert_eq!((pick.mode, pick.hours), (Mode::Refuse, Some(24)));
        assert!(pick.why.contains("over the limits of 10 commits and 24 hours"), "{}", pick.why);
        // A clock that went backwards is no distance.
        list[0].time = 0;
        assert_eq!(decide(&facts(&list), version).unwrap().hours, Some(0));
    }

    #[test]
    fn a_required_commit_must_be_in_c() {
        let list = commits(&[Failure, Success, Success]);
        let require = |at: usize| Facts { require: Some(&list[at].sha), ..facts(&list) };
        assert_eq!(decide(&require(1), version).unwrap().mode, Mode::Release, "at C");
        assert_eq!(decide(&require(2), version).unwrap().mode, Mode::Release, "older than C");
        let pick = decide(&require(0), version).unwrap();
        assert_eq!(pick.mode, Mode::Refuse, "newer than C");
        assert!(pick.why.contains("doesn't contain"), "{}", pick.why);
        let missing = sha(99);
        let pick = decide(&Facts { require: Some(&missing), ..facts(&list) }, version).unwrap();
        assert_eq!(pick.mode, Mode::Refuse);
        for bad in ["abc", "HEAD", &"A".repeat(40), &sha(1)[..39]] {
            assert!(decide(&Facts { require: Some(bad), ..facts(&list) }, version).is_err(), "{bad}");
        }
    }

    #[test]
    fn cs_version_must_be_above_the_highest_tag() {
        let list = commits(&[Success]);
        for (highest, want) in [("0.9.0", Mode::Release), ("1.0.0-rc.1", Mode::Release), ("1.0.0", Mode::Refuse), ("1.1.0", Mode::Refuse)] {
            let highest = Version::parse(highest).unwrap();
            let pick = decide(&Facts { highest: Some(&highest), ..facts(&list) }, version).unwrap();
            assert_eq!(pick.mode, want, "{highest}");
        }
        // The version is read only for C, and an error reading it is the answer.
        let pick = decide(&facts(&commits(&[Pending])), |_| -> Result<Version, Error> { unreachable!("no C") }).unwrap();
        assert_eq!(pick.mode, Mode::Wait);
        assert!(decide(&facts(&list), |_| Err(Error("unreadable".into()))).is_err());
    }

    #[test]
    fn the_tag_is_named_in_the_tag_format() {
        let list = commits(&[Success]);
        let line = |pick: &Pick| pick.to_string().lines().find(|l| l.starts_with("tag=")).map(str::to_owned);
        assert_eq!(line(&decide(&facts(&list), version).unwrap()).as_deref(), Some("tag=v1.0.0"));
        let nushell = TagFormat::parse("{version}").unwrap();
        let pick = decide_with(&facts(&list), &nushell, version).unwrap();
        assert_eq!((pick.tag.as_deref(), line(&pick).as_deref()), (Some("1.0.0"), Some("tag=1.0.0")));
        let highest = Version::new(1, 0, 0);
        let refused = decide_with(&Facts { highest: Some(&highest), ..facts(&list) }, &nushell, version).unwrap();
        assert_eq!(refused.why, "1.0.0 isn't above the highest tag, 1.0.0: main must carry the next version");
        let waiting = decide_with(&facts(&commits(&[Pending])), &nushell, version).unwrap();
        assert_eq!(line(&waiting).as_deref(), Some("tag="), "no C, no tag");
    }

    #[test]
    fn the_list_is_read_strictly() {
        let text = format!("{} 7200 success\n\n{} 3600 failure\n", sha(2), sha(1));
        assert_eq!(parse_commits(&text).unwrap(), commits(&[Success, Failure]));
        for bad in
            ["", "\n", "abc 1", "abc 1 success extra", "xyz 1 success", "abc x success", "abc 1 skipped", "ABC 1 success", "abc 1 Success"]
        {
            assert!(parse_commits(bad).is_err(), "{bad:?}");
        }
        let twice = [Commit { sha: sha(1), time: 0, status: Success }, Commit { sha: sha(1), time: 0, status: Success }];
        assert!(decide(&facts(&twice), version).is_err());
        assert!(decide(&facts(&[]), version).is_err());
    }

    #[test]
    fn the_answer_is_lines_and_a_reason_cannot_add_one() {
        let list = commits(&[Failure, Success]);
        let printed = decide(&facts(&list), version).unwrap().to_string();
        let want = format!(
            "mode=release\nwhy={} is the newest commit whose own CI run passed, 1 behind the tip\nc={}\nversion=1.0.0\ntag=v1.0.0\nbehind=1\nhours=1\nleft-out={}\n",
            &list[1].sha[..12],
            list[1].sha,
            list[0].sha
        );
        assert_eq!(printed, want);
        let red = commits(&[Failure; 12]);
        let reason = Facts { override_reason: Some("x\nmode=release"), ..facts(&red) };
        let printed = decide(&reason, version).unwrap().to_string();
        assert_eq!(printed.lines().filter(|l| l.starts_with("mode=")).count(), 1);
        let waiting = decide(&facts(&commits(&[Pending])), version).unwrap().to_string();
        assert!(waiting.contains("\nc=\nversion=\ntag=\nbehind=\nhours=\nleft-out=\n"), "{waiting}");
    }
}
