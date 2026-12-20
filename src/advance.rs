//! The branch at the newest green commit, for consumers that can follow only a branch tip: a deploy pipeline
//! that builds a branch, a dev image rebuilt from one, a contributor who wants the newest commit whose own CI
//! passed without searching `main` for it by hand. No git, files or clock.
//!
//! It is fast-forward only. The branch moves to C, the newest commit in the list whose own CI run passed, only
//! when C descends from the branch's current commit; it never moves backwards and never rewrites the branch. Run
//! again at the same C, it does nothing. What the branch must be protected to allow is the repository's setting:
//! only the release app may push, and only fast-forward.

use std::fmt;

use crate::Error;
use crate::pick::{Commit, Status};

/// What to do with the branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The branch isn't there: make it at C.
    Create,
    /// Move it forward to C.
    Move,
    /// It is at C already.
    None,
    /// Leave it where it is.
    Refuse,
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Action::Create => "create",
            Action::Move => "move",
            Action::None => "none",
            Action::Refuse => "refuse",
        })
    }
}

/// How the branch's commit stands to C, read from git when the branch's commit isn't in the list. The list ends at
/// the first green commit, so in a run on a green tip it is only the tip and can't show where the branch is.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Ancestry {
    /// The branch's commit is a proper ancestor of C: C descends from it.
    Behind,
    /// C is an ancestor of the branch's commit: the branch is ahead of C.
    Ahead,
    /// Neither is an ancestor of the other.
    Diverged,
    /// The history can't be read (a shallow clone, a commit that isn't fetched). Why, for people.
    Unknown(String),
}

/// The answer. Displayed, it is `action=` and `why=` lines.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Answer {
    /// What to do.
    pub action: Action,
    /// The commit it moves to, if it moves.
    pub to: Option<String>,
    /// Why, for people.
    pub why: String,
}

impl fmt::Display for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "action={}", self.action)?;
        writeln!(f, "to={}", self.to.as_deref().unwrap_or_default())?;
        writeln!(f, "why={}", self.why.replace(['\r', '\n'], " "))
    }
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

/// Decides what the branch at `branch_tip` does, given `commits`: main's first-parent commits, the tip first, each
/// with its own CI verdict. C is the newest one that passed, as `pick` finds it. `branch_tip` is the branch's
/// commit, `None` when there is no branch.
///
/// # Errors
///
/// When the list is empty, or a commit is listed twice.
pub fn decide(commits: &[Commit], branch_tip: Option<&str>) -> Result<Answer, Error> {
    decide_with(commits, branch_tip, None)
}

/// The commit the branch moves to: the newest in `commits` whose own CI run passed, `None` if there is none.
#[must_use]
pub fn target(commits: &[Commit]) -> Option<&Commit> {
    commits.iter().find(|c| c.status == Status::Success)
}

/// [`decide`], with `ancestry` for a branch commit that isn't in `commits`: how git says it stands to C (see
/// [`target`]). `None` is "not read", and a branch commit that is neither C nor in the list is then refused. Only
/// [`Ancestry::Behind`] lets a branch commit outside the list move; anything else is a refusal with its reason.
///
/// # Errors
///
/// When the list is empty, or a commit is listed twice.
pub fn decide_with(commits: &[Commit], branch_tip: Option<&str>, ancestry: Option<&Ancestry>) -> Result<Answer, Error> {
    let tip = commits.first().ok_or_else(|| Error("no commits: the list is empty".into()))?;
    for (n, c) in commits.iter().enumerate() {
        if commits[..n].iter().any(|o| o.sha == c.sha) {
            return Err(Error(format!("commit {} is listed twice", c.sha)));
        }
    }
    let answer = |action, to: Option<&str>, why: String| Answer { action, to: to.map(str::to_owned), why };
    let Some(c) = target(commits) else {
        return Ok(answer(Action::Refuse, None, format!("no commit down to {} has a green CI run of its own", short(&tip.sha))));
    };
    let Some(branch_tip) = branch_tip else {
        return Ok(answer(Action::Create, Some(&c.sha), format!("{} has no branch yet: make it at C {}", short(&c.sha), short(&c.sha))));
    };
    if branch_tip == c.sha {
        return Ok(answer(Action::None, Some(&c.sha), format!("the branch is at C {} already", short(&c.sha))));
    }
    let Some(at) = commits.iter().position(|o| o.sha == branch_tip) else {
        let (action, to, why) = match ancestry {
            Some(Ancestry::Behind) => {
                (Action::Move, Some(c.sha.as_str()), format!("C is {}, a descendant of the branch's {}", short(&c.sha), short(branch_tip)))
            }
            Some(Ancestry::Ahead) => (
                Action::Refuse,
                None,
                format!("the branch is on {}, newer than C {}: moving it would go backwards", short(branch_tip), short(&c.sha)),
            ),
            Some(Ancestry::Diverged) => (
                Action::Refuse,
                None,
                format!(
                    "the branch is on {}, which isn't an ancestor of C {}: moving it could rewrite it",
                    short(branch_tip),
                    short(&c.sha)
                ),
            ),
            Some(Ancestry::Unknown(reason)) => (
                Action::Refuse,
                None,
                format!("can't tell if the branch's {} is an ancestor of C {}: {reason}", short(branch_tip), short(&c.sha)),
            ),
            None => (
                Action::Refuse,
                None,
                format!(
                    "the branch is on {}, which isn't on main's history from {}: moving it could rewrite it",
                    short(branch_tip),
                    short(&tip.sha)
                ),
            ),
        };
        return Ok(answer(action, to, why));
    };
    let Some(c_at) = commits.iter().position(|o| o.sha == c.sha) else { unreachable!("C is from commits") };
    if at < c_at {
        return Ok(answer(
            Action::Refuse,
            None,
            format!("the branch is on {}, newer than C {}: moving it would go backwards", short(branch_tip), short(&c.sha)),
        ));
    }
    Ok(answer(
        Action::Move,
        Some(&c.sha),
        format!("C is {}, {} commit(s) after the branch's {}", short(&c.sha), at - c_at, short(branch_tip)),
    ))
}

/// `answer`, unless it moves or creates the branch at a C that isn't on main's first-parent history: then a refusal.
/// `on_main` is whether C is in main's first-parent list as git reads it, or why that can't be read; "can't tell" is
/// a refusal, never a move. A rewritten main leaves late green runs of the old commits behind, and the branch must
/// not follow them.
#[must_use]
pub fn require_on_main(answer: Answer, on_main: Result<bool, String>) -> Answer {
    if !matches!(answer.action, Action::Move | Action::Create) {
        return answer;
    }
    let to = answer.to.as_deref().map_or("none", short).to_owned();
    let why = match on_main {
        Ok(true) => return answer,
        Ok(false) => format!("C {to} isn't on main's first-parent history (main was rewritten, or C came in as a merge's second parent)"),
        Err(reason) => format!("can't tell if C {to} is on main's first-parent history: {reason}"),
    };
    Answer { action: Action::Refuse, to: None, why }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pick::Status::{Failure, Pending, Success};

    /// A list from its statuses, `n` in each SHA: newest first.
    fn commits(statuses: &[Status]) -> Vec<Commit> {
        statuses.iter().enumerate().map(|(n, s)| Commit { sha: format!("{n:040}"), time: 0, status: *s }).collect()
    }

    fn at(commits: &[Commit], n: usize) -> String {
        commits[n].sha.clone()
    }

    #[test]
    fn the_branch_moves_forward_to_c_and_nothing_else() {
        // The tip is pending, the next commit green: C is it.
        let list = commits(&[Pending, Success, Failure]);
        assert_eq!(decide(&list, None).unwrap().action, Action::Create);
        assert_eq!(decide(&list, Some(&at(&list, 2))).unwrap().action, Action::Move);
        assert_eq!(decide(&list, Some(&at(&list, 1))).unwrap().action, Action::None);
        // Ahead of C: never backwards.
        assert_eq!(decide(&list, Some(&at(&list, 0))).unwrap().action, Action::Refuse);
        // Not in the list at all: could be a rewrite.
        assert_eq!(decide(&list, Some(&"f".repeat(40))).unwrap().action, Action::Refuse);
        // No green one: nothing to move to.
        assert_eq!(decide(&commits(&[Failure, Pending]), Some(&at(&list, 2))).unwrap().action, Action::Refuse);
        assert_eq!(decide(&commits(&[]), None).unwrap_err().to_string(), "no commits: the list is empty");
        let twice = commits(&[Success, Success]);
        let mut list = twice.clone();
        list[1].sha = list[0].sha.clone();
        assert!(decide(&list, None).is_err());
    }

    #[test]
    fn a_branch_outside_the_list_moves_only_when_git_says_it_is_behind_c() {
        // A green tip alone, as in a run on a green commit.
        let list = commits(&[Success]);
        let off = "e".repeat(40);
        let run = |a: Option<Ancestry>| decide_with(&list, Some(&off), a.as_ref()).unwrap();
        let moved = run(Some(Ancestry::Behind));
        assert_eq!((moved.action, moved.to.as_deref()), (Action::Move, Some(list[0].sha.as_str())));
        for (a, word) in [
            (Some(Ancestry::Ahead), "backwards"),
            (Some(Ancestry::Diverged), "rewrite"),
            (Some(Ancestry::Unknown("shallow".into())), "can't tell"),
            (None, "rewrite"),
        ] {
            let r = run(a);
            assert!(r.action == Action::Refuse && r.to.is_none() && r.why.contains(word), "{}", r.why);
        }
        // On C already, or no branch: git's answer isn't needed.
        assert_eq!(decide_with(&list, Some(&list[0].sha), Some(&Ancestry::Diverged)).unwrap().action, Action::None);
        assert_eq!(decide_with(&list, None, Some(&Ancestry::Diverged)).unwrap().action, Action::Create);
        // Never to a commit that isn't green.
        let red = commits(&[Failure]);
        assert_eq!(decide_with(&red, Some(&off), Some(&Ancestry::Behind)).unwrap().action, Action::Refuse);
    }

    #[test]
    fn only_a_c_on_mains_first_parent_history_moves_the_branch() {
        let list = commits(&[Success]);
        let moved = decide(&list, None).unwrap();
        assert_eq!(require_on_main(moved.clone(), Ok(true)).action, Action::Create);
        let off = require_on_main(moved.clone(), Ok(false));
        assert!((off.action, off.to.is_none()) == (Action::Refuse, true) && off.why.contains("first-parent"), "{off}");
        let unknown = require_on_main(moved, Err("no origin/main".into()));
        assert!(unknown.action == Action::Refuse && unknown.why.contains("can't tell"), "{unknown}");
        // Nothing moves, so nothing to check.
        let none = decide(&list, Some(&at(&list, 0))).unwrap();
        assert_eq!(require_on_main(none, Err("x".into())).action, Action::None);
    }
}
