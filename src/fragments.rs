//! Changelog fragments and the `CHANGELOG.md` they fold into at a release. No files: the caller lists `changelog.d/`
//! and reads what is in it.
//!
//! A fragment is `changelog.d/<slug>.<kind>.md`, the kind one of [`KINDS`]: one or more `- ` bullets, continuation lines
//! indented. One file per change, so two pull requests never edit the same lines. `README.md`, the directory's own note,
//! is not one. The changelog follows [Keep a Changelog](https://keepachangelog.com): a `## [Unreleased]` section, then
//! one `## [X.Y.Z] - YYYY-MM-DD` section a release, newest first.
//!
//! ```
//! use release_plan::Version;
//! use release_plan::fragments::{Fragment, cut, section};
//!
//! let changelog = "# Changelog\n\n## [Unreleased]\n\n## [0.1.0] - 2026-01-01\n\n- First.\n";
//! let fixed = Fragment { name: "retry.fixed.md", text: "- Retries stop.\n" };
//! let cut = cut(changelog, &[fixed], &[], &Version::new(0, 2, 0), "2026-12-15")?;
//! assert_eq!(section(&cut, "0.2.0"), "### Fixed\n\n- Retries stop.\n");
//! assert_eq!(section(&cut, "Unreleased"), "");
//! # Ok::<(), release_plan::Error>(())
//! ```

use semver::Version;

use crate::Error;
use crate::changelog::{self, Kind, Line, Target};

/// A fragment's kinds, in the order their headings come in a section.
pub const KINDS: &[&str] = &["added", "changed", "deprecated", "removed", "fixed", "security"];

/// The directory the fragments are in, as the problems name it.
const DIR: &str = "changelog.d";

/// A `*.md` file in `changelog.d/` other than `README.md`.
#[derive(Clone, Copy, Debug)]
pub struct Fragment<'a> {
    /// The file's name, without the directory.
    pub name: &'a str,
    /// What is in it.
    pub text: &'a str,
}

/// Every problem with the fragments, and with `others`: the names of whatever else is in `changelog.d/` (a directory, a
/// link, a file whose name doesn't end in `.md`). None when all is well.
pub fn check(fragments: &[Fragment], others: &[&str]) -> Vec<String> {
    let mut problems = Vec::new();
    for fragment in sorted(fragments) {
        let name = fragment.name;
        if kind(name).is_none() {
            problems.push(format!("{DIR}/{name}: name it <slug>.<kind>.md, kind one of: {}", KINDS.join(" ")));
        } else if !well_written(fragment.text) {
            problems.push(format!("{DIR}/{name}: write '- ' bullets (continuation lines indented), nothing else"));
        }
    }
    let mut others = others.to_vec();
    others.sort_unstable();
    problems.extend(others.iter().map(|o| format!("{DIR}/{o}: only {DIR}/<slug>.<kind>.md files belong here")));
    problems
}

/// The entries of a version's section, `Unreleased` too, without the heading or blank lines at either end, as
/// [`package_section`] reads them for a package with no name before its versions.
pub fn section(changelog: &str, version: &str) -> String {
    package_section(changelog, version, None)
}

/// The entries of a version's section, `Unreleased` too, without the heading, the blank lines at either end or the
/// file's link definitions after it: every line ends in a line break, a blank one is empty. A section is what the
/// changelog check (`--changelog`) reads as the version's entry: a heading of any level (`## [1.2.0] - date`,
/// `# 1.2.0`, `### v1.2.0`, after `package`'s name too), up to the next release's heading or one with fewer `#`;
/// headings in fenced code and comments are none. Empty when that check finds no entry.
pub fn package_section(changelog: &str, version: &str, package: Option<&str>) -> String {
    let parsed = Version::parse(version.strip_prefix('v').unwrap_or(version)).ok();
    let target = match &parsed {
        _ if changelog::is_unreleased(version) => Target::Unreleased,
        Some(version) => Target::Version(version),
        None => return String::new(),
    };
    let found = changelog::entries(changelog, target, package);
    let Some(entry) = found.iter().find(|e| e.has_substance()) else {
        return String::new();
    };
    let body = &entry.body[..entry.footer()];
    let first = body.iter().position(|(line, _)| !is_blank(line.text)).unwrap_or(body.len());
    body[first..].iter().map(|(line, _)| if is_blank(line.text) { "\n".to_owned() } else { format!("{}\n", line.text) }).collect()
}

/// Every problem `cut` would find in `CHANGELOG.md`'s Unreleased section, with the same words: not exactly one
/// `## [Unreleased]` heading, a heading under it that isn't a kind's (`### Added`, …), or an entry above every such
/// heading, or a comment or code block there that is never closed or hides a release's heading. Run with [`check`] on
/// every pull request, so a release never stops at its changelog after its tag.
pub fn check_unreleased(changelog: &str) -> Vec<String> {
    match Unreleased::read(changelog) {
        Ok(unreleased) => unreleased.problems,
        Err(problem) => vec![problem],
    }
}

/// Whether a path counts as the changelog entry a change needs: `CHANGELOG.md` itself, or a fragment under
/// `changelog.d/`, the directory's `README.md` not a fragment. Whether it is there is the caller's to say.
#[expect(clippy::case_sensitive_file_extension_comparisons, reason = "a fragment's name ends in lowercase .md, or check refuses it")]
pub fn counts_as_entry(path: &str) -> bool {
    path == "CHANGELOG.md" || (path.starts_with("changelog.d/") && path.ends_with(".md") && path != "changelog.d/README.md")
}

/// The answer `need` gives. Displayed for people, `why` is the whole message: one line when satisfied, the shipped
/// paths and what to add when not.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Need {
    /// Whether the change says what changed for users, or changes no shipped code.
    pub satisfied: bool,
    /// Why, as the workflow's check printed it.
    pub why: String,
}

/// Does a pull request that changes shipped code say what changed for users? Satisfied when it changes no shipped
/// code, adds a fragment (present in `present`, so one deleted or moved away doesn't count) or touches
/// `CHANGELOG.md`, carries the `no-changelog` label, is Dependabot's, or its body has a `No changelog: <reason>`
/// line. Asking here, while the author has the context, beats reconstructing entries from titles at release time.
///
/// `shipped` is the prefixes of code a user runs (`crates/`, `apps/`, …) and `not_shipped` the `*` globs that win
/// over them (tests, benches, a testkit crate) — each repository's path list as data, where `fragment.sh` forked it
/// per repository. A `*` matches any run of characters, `/` included, as in shell `case`.
pub fn need(
    changed: &[&str],
    present: &[&str],
    shipped: &[&str],
    not_shipped: &[&str],
    labels: &[&str],
    author: Option<&str>,
    body: &str,
) -> Need {
    let answer = |satisfied, why: String| Need { satisfied, why };
    let shipped: Vec<&str> = changed.iter().copied().filter(|p| is_shipped(p, shipped, not_shipped)).collect();
    if shipped.is_empty() {
        return answer(true, "changelog: no shipped code changed".into());
    }
    if changed.iter().any(|p| counts_as_entry(p) && present.contains(p)) {
        return answer(true, "changelog: fragment present".into());
    }
    if labels.contains(&"no-changelog") {
        return answer(true, "changelog: labeled no-changelog".into());
    }
    if author == Some("dependabot[bot]") {
        return answer(true, "changelog: Dependabot bump".into());
    }
    if body_has_no_changelog(body) {
        return answer(true, "changelog: the PR body says why there is no entry".into());
    }
    let mut why = format!(
        "changelog: this PR changes shipped code but adds no changelog.d/ fragment:\n{}\n",
        shipped[..shipped.len().min(5)].iter().map(|p| format!("  {p}")).collect::<Vec<_>>().join("\n")
    );
    if shipped.len() > 5 {
        why.push_str(&format!("  ... and {} more\n", shipped.len() - 5));
    }
    why.push_str(&format!(
        "Add changelog.d/<slug>.<{}>.md with '- ' bullets,\nor, if users can't notice the change, label the PR \
         no-changelog or add a body line\n'No changelog: <reason>'.",
        KINDS.join("|")
    ));
    answer(false, why)
}

/// Shipped code a user runs: under a shipped prefix, and under no not-shipped glob (those win, as the shell's
/// first `case` arm did).
fn is_shipped(path: &str, shipped: &[&str], not_shipped: &[&str]) -> bool {
    !not_shipped.iter().any(|g| glob(g, path)) && shipped.iter().any(|prefix| path.starts_with(prefix))
}

/// A body line `No changelog: <reason>`, as the check read it: case-insensitive, anchored at the line's start,
/// carriage returns gone, and a reason that is more than spaces.
fn body_has_no_changelog(body: &str) -> bool {
    body.replace('\r', "")
        .lines()
        .any(|line| line.to_lowercase().strip_prefix("no changelog:").is_some_and(|rest| !rest.trim_start_matches(' ').is_empty()))
}

/// Whether `text` matches `pattern`, whose only wildcard is `*` (any run, `/` included), as shell `case` matched
/// the path lists: `*/tests/*` a tests directory anywhere below the top.
fn glob(pattern: &str, text: &str) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let (pattern, text) = (pattern.as_bytes(), text.as_bytes());
    let (mut star, mut retry) = (usize::MAX, 0usize);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == text[t] {
            (p, t) = (p + 1, t + 1);
        } else if p < pattern.len() && pattern[p] == b'*' {
            (star, retry) = (p, t);
            p += 1;
        } else if star != usize::MAX {
            (p, t) = (star + 1, retry + 1);
            retry += 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// The changelog with a new `## [<version>] - <date>` section under `## [Unreleased]`: Unreleased's own entries, then
/// the fragments', by kind, each kind's in file-name order. Unreleased's entries move as they are, blank lines and code
/// included; only the kind headings are written again. Every other byte stays: what comes before the Unreleased
/// heading, a comment above its first kind, and everything from the next release's heading or the file's closing link
/// definitions on. A byte order mark and the file's line ends (`\r\n` too) are kept. Unreleased is left empty. The
/// caller then deletes the fragments.
///
/// # Errors
///
/// When the changelog has no `## [Unreleased]` heading or more than one, already has the version, or has a problem
/// [`check_unreleased`] names; when a fragment or anything in `others` has a problem ([`check`]); when there is nothing
/// to release; or when the date isn't `YYYY-MM-DD`. Every problem is a line of the error.
pub fn cut(changelog: &str, fragments: &[Fragment], others: &[&str], version: &Version, date: &str) -> Result<String, Error> {
    let refuse = |problems: Vec<String>| Err(Error(problems.join("\n")));
    let unreleased = match Unreleased::read(changelog) {
        Ok(unreleased) => unreleased,
        Err(problem) => return refuse(vec![problem]),
    };
    let named = |kind: Kind| matches!(kind, Kind::Heading { title, flush: true, .. } if changelog::names_version(title, version, None));
    if changelog::kinds(changelog).any(|(_, kind)| named(kind)) {
        return refuse(vec![format!("CHANGELOG.md already has a [{version}] section")]);
    }
    let bytes = date.as_bytes();
    let dated = bytes.len() == 10 && bytes.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() });
    if !dated {
        return refuse(vec![format!("the date `{date}` isn't YYYY-MM-DD")]);
    }
    let mut problems = check(fragments, others);
    problems.extend(unreleased.problems.iter().cloned());
    if !problems.is_empty() {
        return refuse(problems);
    }
    let eol = match changelog.find('\n') {
        Some(i) if changelog[..i].ends_with('\r') => "\r\n",
        _ => "\n",
    };
    let body = unreleased.assembled(changelog, fragments, eol);
    if body.is_empty() {
        let nothing =
            format!("nothing under '## [Unreleased]' in CHANGELOG.md and no fragments in {DIR}/: add the user-visible changes first");
        return refuse(vec![nothing]);
    }
    let mut out = changelog[..unreleased.kinds_start].to_owned();
    if !out.ends_with('\n') {
        out.push_str(eol);
    }
    if !ends_in_a_blank_line(&out) {
        out.push_str(eol);
    }
    out.push_str(&format!("{} [{version}] - {date}{eol}{eol}{body}", "#".repeat(unreleased.level)));
    let rest = &changelog[unreleased.footer_start..];
    if rest.split('\n').next().is_some_and(|first| !is_blank(first)) {
        out.push_str(eol);
    }
    out.push_str(rest);
    Ok(out)
}

/// The one Unreleased section, read as `cut` reads it.
struct Unreleased {
    /// Its heading's level; a kind's heading is one deeper.
    level: usize,
    /// Where its first heading for a kind starts, or its footer when it has none: what comes before stays.
    kinds_start: usize,
    /// Where its footer starts (blank lines and link definitions at its end, then the next release): from here on
    /// stays.
    footer_start: usize,
    /// Each kind's entries as they are in the file, without blank lines at either end: the kind's index in
    /// [`KINDS`], and the byte range. One without substance is left out.
    groups: Vec<(usize, std::ops::Range<usize>)>,
    /// What `cut` would refuse.
    problems: Vec<String>,
}

impl Unreleased {
    /// # Errors
    ///
    /// When there isn't exactly one `## [Unreleased]` heading.
    fn read(changelog: &str) -> Result<Unreleased, String> {
        let headings = changelog::kinds(changelog)
            .filter(|(_, kind)| matches!(kind, Kind::Heading { title, flush: true, .. } if changelog::is_unreleased(title)))
            .count();
        let found = changelog::entries(changelog, Target::Unreleased, None);
        let (1, [entry]) = (headings, &found[..]) else {
            let many = if headings == 0 { "no" } else { "more than one" };
            return Err(format!("CHANGELOG.md has {many} '## [Unreleased]' heading"));
        };
        let footer = entry.footer();
        let footer_start = entry.body.get(footer).map_or(entry.body.last().map_or(entry.heading.end, |(l, _)| l.end), |(l, _)| l.start);
        let body = &entry.body[..footer];
        let level = entry.level;
        let mut problems = Vec::new();
        let mut groups = Vec::new();
        let mut kinds_start = footer_start;
        // The kind and the lines under the current kind's heading; `None` above the first.
        let mut current: Option<(usize, Vec<&(Line, Kind)>)> = None;
        let close = |current: Option<(usize, Vec<&(Line, Kind)>)>, groups: &mut Vec<_>| {
            let Some((k, lines)) = current else { return };
            let substance = lines.iter().any(|(_, kind)| matches!(kind, Kind::Body { substance: true, .. }));
            let first = lines.iter().position(|(l, _)| !is_blank(l.text));
            let last = lines.iter().rposition(|(l, _)| !is_blank(l.text));
            if let (true, Some(first), Some(last)) = (substance, first, last) {
                groups.push((k, lines[first].0.start..lines[last].0.end));
            }
        };
        for item in body {
            let (line, kind) = item;
            match kind {
                Kind::Heading { level: l, title, .. } => {
                    let k = KINDS.iter().position(|k| *l == level + 1 && title.trim_start() == title_of(k));
                    if k.is_none() {
                        problems.push(format!("unknown heading under Unreleased: {:?}", line.text));
                    }
                    if current.is_none() {
                        kinds_start = line.start;
                    }
                    close(current.take(), &mut groups);
                    current = Some((k.unwrap_or(usize::MAX), Vec::new()));
                }
                Kind::Body { substance, .. } => match &mut current {
                    Some((_, lines)) => lines.push(item),
                    None if *substance => {
                        problems.push(format!("an Unreleased entry is not under a {} heading: {}", "#".repeat(level + 1), line.text));
                    }
                    None => {}
                },
            }
        }
        close(current, &mut groups);
        // Then the new section's heading would be in it, and so would every release after.
        if let Some((line, Kind::Body { open: true, .. })) = entry.body.last() {
            problems.push(format!("a comment or code block under Unreleased is never closed: {:?}", line.text));
        }
        // One that opens here and closes in an older release would fold that release in.
        let hidden = |(line, kind): &&(Line, Kind)| {
            matches!(kind, Kind::Body { plain: false, .. }) && changelog::would_end_an_entry(line.text, level)
        };
        if let Some((line, _)) = entry.body.iter().find(hidden) {
            problems.push(format!("a comment or code block under Unreleased hides a release heading: {:?}", line.text));
        }
        groups.retain(|(k, _)| *k < KINDS.len());
        Ok(Unreleased { level, kinds_start, footer_start, groups, problems })
    }

    /// The new section's body: each kind's heading, then Unreleased's entries for it as they are, then each fragment's
    /// (in file-name order), with no blank line at the start and a line end at the end. Empty when there is nothing.
    fn assembled(&self, changelog: &str, fragments: &[Fragment], eol: &str) -> String {
        let fragments = sorted(fragments);
        let mut kinds = Vec::new();
        for (k, this) in KINDS.iter().enumerate() {
            let mut pieces = String::new();
            for (_, range) in self.groups.iter().filter(|(g, _)| *g == k) {
                pieces.push_str(&changelog[range.clone()]);
                if !pieces.ends_with('\n') {
                    pieces.push_str(eol);
                }
            }
            for fragment in fragments.iter().filter(|f| kind(f.name) == Some(*this)) {
                let lines: Vec<&str> = changelog::lines(fragment.text).map(|l| l.text).collect();
                let first = lines.iter().position(|l| !is_blank(l)).unwrap_or(lines.len());
                let last = lines.iter().rposition(|l| !is_blank(l)).map_or(first, |i| i + 1);
                for line in &lines[first..last] {
                    pieces.push_str(if is_blank(line) { "" } else { line });
                    pieces.push_str(eol);
                }
            }
            if !pieces.is_empty() {
                kinds.push(format!("{} {}{eol}{eol}{pieces}", "#".repeat(self.level + 1), &title_of(this)[..]));
            }
        }
        kinds.join(eol)
    }
}

/// A kind's heading title: `Added` for `added`.
fn title_of(kind: &str) -> String {
    format!("{}{}", kind[..1].to_ascii_uppercase(), &kind[1..])
}

/// Whether the text's last line, before its final line end, is blank.
fn ends_in_a_blank_line(text: &str) -> bool {
    let text = text.strip_suffix('\n').map_or(text, |t| t.strip_suffix('\r').unwrap_or(t));
    text.rsplit('\n').next().is_some_and(is_blank)
}

/// The fragments in file-name order, byte by byte.
fn sorted<'a>(fragments: &'a [Fragment<'a>]) -> Vec<&'a Fragment<'a>> {
    let mut sorted: Vec<&Fragment> = fragments.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(b.name));
    sorted
}

/// The kind in a name `<slug>.<kind>.md`, the slug not empty; `None` for any other name.
fn kind(name: &str) -> Option<&'static str> {
    let (slug, kind) = name.strip_suffix(".md")?.rsplit_once('.')?;
    if slug.is_empty() {
        return None;
    }
    KINDS.iter().find(|k| **k == kind).copied()
}

/// The first line that isn't blank is a `- ` bullet, and every other one is a bullet or indented by a space. Blank
/// alone is not well written.
fn well_written(text: &str) -> bool {
    let mut lines = changelog::lines(text).map(|l| l.text).filter(|l| !is_blank(l));
    lines.next().is_some_and(|first| first.starts_with("- ")) && lines.all(|l| l.starts_with("- ") || l.starts_with(' '))
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// changelog.sh's own test changelog (rust-build `apps/rb/tests/e2e.rs`).
    const CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- the thing\n\n## [0.1.0] - 2026-01-01\n\n- first\n";

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn frag<'a>(name: &'a str, text: &'a str) -> Fragment<'a> {
        Fragment { name, text }
    }

    #[test]
    fn cut_moves_unreleased_entries_under_the_version() {
        let got = cut(CHANGELOG, &[], &[], &v("0.2.0"), "2026-12-11").unwrap();
        let want =
            "# Changelog\n\n## [Unreleased]\n\n## [0.2.0] - 2026-12-11\n\n### Fixed\n\n- the thing\n\n## [0.1.0] - 2026-01-01\n\n- first\n";
        assert_eq!(got, want);
        assert_eq!(section(&got, "0.2.0"), "### Fixed\n\n- the thing\n", "trimmed of blank lines");
        assert_eq!(section(&got, "0.1.0"), "- first\n");
        assert_eq!(section(&got, "Unreleased"), "");
        let err = cut(&got, &[], &[], &v("0.3.0"), "2026-12-12").unwrap_err().to_string();
        assert!(err.contains("nothing under '## [Unreleased]'"), "{err}");
        let err = cut(&CHANGELOG.replace("## [0.1.0]", "## [0.2.0]"), &[], &[], &v("0.2.0"), "2026-12-12").unwrap_err().to_string();
        assert_eq!(err, "CHANGELOG.md already has a [0.2.0] section");
    }

    #[test]
    fn cut_folds_fragments_in_by_kind_after_unreleased_in_name_order() {
        let fragments = [
            frag("b-retry.fixed.md", "- retry \\[no longer\\] panics\n"),
            frag("zz-api.added.md", "- a new API\n"),
            frag("a-cache.fixed.md", "- cache\n  keeps its entries\n\n"),
        ];
        assert_eq!(check(&fragments, &[]), Vec::<String>::new());
        let got = cut(CHANGELOG, &fragments, &[], &v("0.2.0"), "2026-12-12").unwrap();
        let want = "### Added\n\n- a new API\n\n### Fixed\n\n- the thing\n- cache\n  keeps its entries\n- retry \\[no longer\\] panics\n";
        assert_eq!(section(&got, "0.2.0"), want);
        // Fragments alone are enough: Unreleased is empty now.
        let later = cut(&got, &[frag("later.changed.md", "- later\n")], &[], &v("0.3.0"), "2026-12-13").unwrap();
        assert_eq!(section(&later, "0.3.0"), "### Changed\n\n- later\n");
        assert_eq!(section(&later, "0.2.0"), want, "the older section stays");
    }

    #[test]
    fn a_bad_fragment_or_unreleased_entry_stops_the_cut() {
        let bad = [frag("x.misc.md", "- x\n"), frag("y.fixed.md", "prose\n")];
        let err = cut(CHANGELOG, &bad, &[], &v("0.4.0"), "2026-12-14").unwrap_err().to_string();
        assert!(err.contains("changelog.d/x.misc.md: name it") && err.contains("changelog.d/y.fixed.md: write '- ' bullets"), "{err}");
        let notes = CHANGELOG.replace("## [Unreleased]\n", "## [Unreleased]\n\n### Notes\n\n- x\n");
        let err = cut(&notes, &[frag("z.fixed.md", "- z\n")], &[], &v("0.4.0"), "2026-12-14").unwrap_err().to_string();
        assert!(err.contains("unknown heading under Unreleased: \"### Notes\""), "{err}");
        let loose = CHANGELOG.replace("## [Unreleased]\n", "## [Unreleased]\n\n- loose\n");
        let err = cut(&loose, &[], &[], &v("0.4.0"), "2026-12-14").unwrap_err().to_string();
        assert_eq!(err, "an Unreleased entry is not under a ### heading: - loose");
        let err = cut(CHANGELOG, &[], &["notes.txt"], &v("0.4.0"), "2026-12-14").unwrap_err().to_string();
        assert_eq!(err, "changelog.d/notes.txt: only changelog.d/<slug>.<kind>.md files belong here");
    }

    #[test]
    fn cut_needs_one_unreleased_heading_and_a_date() {
        let ok = |text: &str, date| cut(text, &[], &[], &v("0.2.0"), date).map_err(|e| e.to_string());
        assert_eq!(ok("## [0.1.0]\n- first\n", "2026-12-14"), Err("CHANGELOG.md has no '## [Unreleased]' heading".into()));
        let twice = format!("{CHANGELOG}## [Unreleased]\n");
        assert_eq!(ok(&twice, "2026-12-14"), Err("CHANGELOG.md has more than one '## [Unreleased]' heading".into()));
        for date in ["2026-12-1", "2026/12/14", "2026-12-14\n## [9.9.9]", ""] {
            assert_eq!(ok(CHANGELOG, date), Err(format!("the date `{date}` isn't YYYY-MM-DD")), "{date:?}");
        }
        assert!(ok(CHANGELOG, "2026-12-14").is_ok());
    }

    #[test]
    fn a_prerelease_is_its_own_version() {
        let got = cut(CHANGELOG, &[], &[], &v("0.2.0-rc.1"), "2026-12-14").unwrap();
        assert!(got.contains("\n## [0.2.0-rc.1] - 2026-12-14\n"));
        assert_eq!(section(&got, "0.2.0"), "");
        assert_eq!(section(&got, "0.2.0-rc.1"), "### Fixed\n\n- the thing\n");
    }

    #[test]
    fn a_fragment_is_named_slug_kind_md() {
        for good in ["a.added.md", "a-b.c.security.md", "x..fixed.md"] {
            assert!(kind(good).is_some(), "{good}");
        }
        for bad in [".fixed.md", "fixed.md", "a.fixed.txt", "a.Fixed.md", "a.misc.md", "a.fixed.md.md", "a.fixed"] {
            assert_eq!(kind(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_fragment_is_bullets_and_indented_continuations() {
        for good in ["- a\n", "\n- a\n  b\n\n- c\n", "- a\r\n", "- a"] {
            assert!(well_written(good), "{good:?}");
        }
        for bad in ["", "\n  \n", "prose\n", "  - a\n", "- a\nb\n", "-a\n", "* a\n", "- a\n\tb\n"] {
            assert!(!well_written(bad), "{bad:?}");
        }
    }

    #[test]
    fn check_names_every_problem_in_name_order() {
        let fragments = [frag("b.misc.md", "- b\n"), frag("a.fixed.md", "a\n"), frag("c.fixed.md", "- c\n")];
        assert_eq!(
            check(&fragments, &["sub", "notes.txt"]),
            [
                "changelog.d/a.fixed.md: write '- ' bullets (continuation lines indented), nothing else",
                "changelog.d/b.misc.md: name it <slug>.<kind>.md, kind one of: added changed deprecated removed fixed security",
                "changelog.d/notes.txt: only changelog.d/<slug>.<kind>.md files belong here",
                "changelog.d/sub: only changelog.d/<slug>.<kind>.md files belong here",
            ]
        );
    }

    #[test]
    fn a_section_keeps_inner_blank_lines_and_ends_at_the_next_release() {
        let text = "## [1.0.0]\n\n\n- a\n\n\n- b\n### Fixed\n- c\n\n## Notes\n- d\n  \n## [0.9.0]\n- old\n";
        assert_eq!(section(text, "1.0.0"), "- a\n\n\n- b\n### Fixed\n- c\n\n## Notes\n- d\n");
        assert_eq!(section(text, "0.9.0"), "- old\n");
        assert_eq!(section(text, "0.9"), "", "only the exact version");
        assert_eq!(section("", "1.0.0"), "");
        assert_eq!(section("## [1.0.0] - 2026-12-14\r\n\r\n- a\r\n", "1.0.0"), "- a\n");
    }

    #[test]
    fn need_is_only_asked_of_shipped_code_and_the_not_shipped_globs_win() {
        let (shipped, not) = (["crates/", "apps/"], ["*/tests/*", "*/benches/*", "crates/tot-testkit/*"]);
        let asked = |changed: &[&str]| need(changed, &[], &shipped, &not, &[], None, "");
        assert!(!asked(&["crates/tot/src/lib.rs"]).satisfied);
        assert!(!asked(&["apps/cli/main.rs"]).satisfied);
        for quiet in [
            &["crates/tot/tests/e2e.rs"][..],
            &["crates/tot/benches/b.rs"][..],
            &["crates/tot-testkit/src/lib.rs"][..],
            &["tests/e2e.rs"][..],
            &["docs/guide.md"][..],
            &["scripts/ci/fragment.sh"][..],
            &[][..],
        ] {
            assert_eq!(asked(quiet).why, "changelog: no shipped code changed", "{quiet:?}");
        }
        // The testkit is under crates/ too: the exclusion, not the prefix, decides it.
        assert!(!need(&["crates/tot-testkit/x.rs"], &[], &shipped, &not[..2], &[], None, "").satisfied);
    }

    #[test]
    fn a_present_entry_a_label_dependabot_or_the_body_satisfies_it_in_that_order() {
        let (shipped, not) = (["crates/"], ["*/tests/*"]);
        let changed = ["crates/tot/src/lib.rs"];
        let ask = |present: &[&str], labels: &[&str], author: Option<&str>, body: &str| {
            need(&changed, present, &shipped, &not, labels, author, body)
        };
        let with_fragment = ["crates/tot/src/lib.rs", "changelog.d/x.added.md"];
        assert_eq!(need(&with_fragment, &["changelog.d/x.added.md"], &shipped, &not, &[], None, "").why, "changelog: fragment present");
        assert_eq!(ask(&[], &["no-changelog"], None, "").why, "changelog: labeled no-changelog");
        assert_eq!(ask(&[], &[], Some("dependabot[bot]"), "").why, "changelog: Dependabot bump");
        assert_eq!(ask(&[], &[], Some("someone"), "No changelog: docs only").why, "changelog: the PR body says why there is no entry");
        // A fragment the pull request deleted or moved away doesn't count: it isn't present.
        let moved = ["crates/tot/src/lib.rs", "changelog.d/x.added.md"];
        assert!(!need(&moved, &[], &shipped, &not, &[], None, "").satisfied);
        assert!(need(&moved, &["changelog.d/x.added.md"], &shipped, &not, &[], None, "").satisfied);
        // CHANGELOG.md counts where a release PR lands, the directory's README doesn't.
        let with_changelog = ["crates/tot/src/lib.rs", "CHANGELOG.md"];
        assert_eq!(need(&with_changelog, &["CHANGELOG.md"], &shipped, &not, &[], None, "").why, "changelog: fragment present");
        let readme = ["crates/tot/src/lib.rs", "changelog.d/README.md"];
        assert!(!need(&readme, &["changelog.d/README.md"], &shipped, &not, &[], None, "").satisfied);
        // Precedence: nothing shipped asks nothing, whatever else is true.
        assert_eq!(
            need(
                &["docs/x.md"],
                &["changelog.d/x.added.md"],
                &shipped,
                &not,
                &["no-changelog"],
                Some("dependabot[bot]"),
                "No changelog: x"
            )
            .why,
            "changelog: no shipped code changed"
        );
        // Only Dependabot's own login is exempt.
        assert!(!ask(&[], &[], Some("dependabot"), "").satisfied);
        assert!(!ask(&[], &["no-changelog-needed"], None, "").satisfied);
    }

    #[test]
    fn the_body_line_must_start_a_line_and_give_a_reason() {
        let satisfied = |body: &str| need(&["src/lib.rs"], &[], &["src/"], &[], &[], None, body).satisfied;
        for yes in [
            "No changelog: internal only",
            "no changelog: x",
            "NO CHANGELOG:\tx",
            "line one\nNo changelog: why\r\nmore",
            "No changelog:  spaced",
        ] {
            assert!(satisfied(yes), "{yes:?}");
        }
        for no in ["", "No changelog:", "No changelog:   ", "see: No changelog: x", " No changelog: x", "No changelogs: x"] {
            assert!(!satisfied(no), "{no:?}");
        }
    }

    #[test]
    fn an_unsatisfied_need_lists_the_first_five_shipped_paths_and_how_to_say_it() {
        let changed: Vec<String> = (0..7).map(|i| format!("crates/tot/src/f{i}.rs")).collect();
        let changed: Vec<&str> = changed.iter().map(String::as_str).collect();
        let got = need(&changed, &[], &["crates/"], &[], &[], None, "");
        assert!(!got.satisfied);
        let mut want = String::from("changelog: this PR changes shipped code but adds no changelog.d/ fragment:\n");
        for i in 0..5 {
            want.push_str(&format!("  crates/tot/src/f{i}.rs\n"));
        }
        want.push_str("  ... and 2 more\n");
        want.push_str("Add changelog.d/<slug>.<added|changed|deprecated|removed|fixed|security>.md with '- ' bullets,\n");
        want.push_str("or, if users can't notice the change, label the PR no-changelog or add a body line\n'No changelog: <reason>'.");
        assert_eq!(got.why, want);
        // Five exactly: no "more" line.
        let got = need(&changed[..5], &[], &["crates/"], &[], &[], None, "");
        assert!(got.why.contains("f4.rs") && !got.why.contains("more"), "{}", got.why);
    }

    #[test]
    fn a_glob_star_matches_any_run_slashes_included() {
        for (pattern, text, want) in [
            ("*/tests/*", "crates/tot/tests/e2e.rs", true),
            ("*/tests/*", "a/b/c/tests/d/e.rs", true),
            ("*/tests/*", "tests/e2e.rs", false),
            ("*/tests/*", "crates/tot/src/e2e.rs", false),
            ("crates/tot-testkit/*", "crates/tot-testkit/src/lib.rs", true),
            ("crates/tot-testkit/*", "crates/tot/src/lib.rs", false),
            ("*", "anything/at/all", true),
            ("src/*.rs", "src/a/b.rs", true),
            ("src/*.rs", "src/lib.rs", true),
            ("src/*.rs", "other/lib.rs", false),
            ("a*b*c", "a/x/b/y/c", true),
            ("a*b*c", "a/x/c/y/b", false),
            ("plain", "plain", true),
            ("plain", "plai", false),
        ] {
            assert_eq!(glob(pattern, text), want, "{pattern:?} vs {text:?}");
        }
    }

    /// #101: `section` reads the headings `--changelog` reads, ends where its entry ends, and leaves out the footer.
    #[test]
    fn regression_101_section_reads_every_heading_the_changelog_check_reads() {
        for (text, version, want) in [
            ("# 1.55.0 (December 2026)\n\n### Fixed\n\n- It.\n\n# 1.54.0\n\n- Old.\n", "1.55.0", "### Fixed\n\n- It.\n"),
            ("## 1.2.0\n\n- New.\n\n## 1.1.0\n- Old.\n", "1.2.0", "- New.\n"),
            ("### v1.2.0\n- New.\n### v1.1.0\n- Old.\n", "1.2.0", "- New.\n"),
            ("## [1.2.0]\n- New.\n# Older\n- Old.\n", "1.2.0", "- New.\n"),
            (
                "## [1.2.0]\n\n```toml\n## [package]\nname = \"x\"\n```\n\n## [1.1.0]\n- Old.\n",
                "1.2.0",
                "```toml\n## [package]\nname = \"x\"\n```\n",
            ),
            ("## [1.0.0]\n\n- First.\n\n[1.0.0]: https://example.invalid/v1.0.0\n", "1.0.0", "- First.\n"),
        ] {
            assert!(crate::changelog::has_entry(text, &v(version), None), "{text:?}");
            assert_eq!(section(text, version), want, "{text:?}");
        }
    }

    /// #102: `cut` moves Unreleased's entries as they are, ends Unreleased at any release heading, and leaves the
    /// footer and every older release alone.
    #[test]
    fn regression_102_cut_keeps_entries_and_older_releases_byte_for_byte() {
        let cases = [
            (
                "# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- It.\n\n  A second paragraph.\n\n  ```sh\n  a\n\n  b\n  ```\n\n## [0.1.0] - 2026-01-01\n\n- First.\n",
                "# Changelog\n\n## [Unreleased]\n\n## [0.2.0] - 2026-12-21\n\n### Fixed\n\n- It.\n\n  A second paragraph.\n\n  ```sh\n  a\n\n  b\n  ```\n\n## [0.1.0] - 2026-01-01\n\n- First.\n",
            ),
            (
                "## [Unreleased]\n\n### Fixed\n\n- New.\n\n## 0.1.0 - 2026-01-01\n\n### Added\n\n- Old.\n",
                "## [Unreleased]\n\n## [0.2.0] - 2026-12-21\n\n### Fixed\n\n- New.\n\n## 0.1.0 - 2026-01-01\n\n### Added\n\n- Old.\n",
            ),
            (
                "## [Unreleased]\n\n### Added\n\n- First.\n\n[Unreleased]: https://example.invalid/compare/HEAD\n",
                "## [Unreleased]\n\n## [0.2.0] - 2026-12-21\n\n### Added\n\n- First.\n\n[Unreleased]: https://example.invalid/compare/HEAD\n",
            ),
            (
                "## [Unreleased]\n\n### Changed\n\n- Set:\n\n```toml\n## [workspace]\n```\n\n## [0.1.0]\n- Old.\n",
                "## [Unreleased]\n\n## [0.2.0] - 2026-12-21\n\n### Changed\n\n- Set:\n\n```toml\n## [workspace]\n```\n\n## [0.1.0]\n- Old.\n",
            ),
        ];
        for (text, want) in cases {
            assert_eq!(cut(text, &[], &[], &v("0.2.0"), "2026-12-21").map_err(|e| e.to_string()).as_deref(), Ok(want), "{text:?}");
        }
    }

    /// #104: a BOM, a heading's trailing space and CRLF line ends are what the file already has, and stay so.
    #[test]
    fn regression_104_a_bom_trailing_spaces_and_crlf_are_kept() {
        let text =
            "\u{feff}# Changelog\r\n\r\n## [Unreleased]\r\n\r\n### Added \r\n\r\n- It.\r\n\r\n## [0.1.0] - 2026-01-01\r\n\r\n- First.\r\n";
        let got = cut(text, &[frag("b.fixed.md", "- Fix.\n")], &[], &v("0.2.0"), "2026-12-21").map_err(|e| e.to_string());
        let want = "\u{feff}# Changelog\r\n\r\n## [Unreleased]\r\n\r\n## [0.2.0] - 2026-12-21\r\n\r\n### Added\r\n\r\n- It.\r\n\r\n\
                    ### Fixed\r\n\r\n- Fix.\r\n\r\n## [0.1.0] - 2026-01-01\r\n\r\n- First.\r\n";
        assert_eq!(got.as_deref(), Ok(want));
        assert_eq!(section("\u{feff}## [1.2.0]\n- It.\n", "1.2.0"), "- It.\n");
        let err = cut("## [Unreleased]\n\n### Notes \n\n- x\n", &[], &[], &v("0.2.0"), "2026-12-21").unwrap_err().to_string();
        assert_eq!(err, "unknown heading under Unreleased: \"### Notes \"");
    }

    /// A comment or code block opened under Unreleased and closed inside an older release hides that release's
    /// heading: cut would fold the release into the new section, so cut and check refuse it, with the same words.
    #[test]
    fn regression_106_a_block_from_unreleased_into_an_older_release_is_refused() {
        let comment = "## [Unreleased]\n\n### Added\n\n- a\n<!-- todo\n\n## [0.1.0]\n\n- old -->\n";
        let fence = "## [Unreleased]\n\n### Added\n\n- a\n\n```\n\n## [0.1.0] - 2026-01-01\n\n```sh\ncode\n```\n";
        for (text, hidden) in [(comment, "## [0.1.0]"), (fence, "## [0.1.0] - 2026-01-01")] {
            let want = format!("a comment or code block under Unreleased hides a release heading: {hidden:?}");
            let got = cut(text, &[frag("b.fixed.md", "- Fix.\n")], &[], &v("0.2.0"), "2026-12-21").map_err(|e| e.to_string());
            assert_eq!(got, Err(want.clone()), "{text:?}");
            assert_eq!(check_unreleased(text), [want], "{text:?}");
        }
        // Closed under Unreleased, with no line a release's heading, it is an entry like any other.
        let shell = "## [Unreleased]\n\n### Added\n\n- a\n\n```sh\n# install\n```\n<!--\n## Notes\n-->\n\n## [0.1.0]\n\n- old\n";
        assert_eq!(check_unreleased(shell), Vec::<String>::new());
        assert!(cut(shell, &[], &[], &v("0.2.0"), "2026-12-21").is_ok());
        let flush = "## [Unreleased]\n\n### Added\n\n```sh\n# install\n## 1.1 notes\n```\n\n## [0.1.0]\n\n- old\n";
        let want = "a comment or code block under Unreleased hides a release heading: \"## 1.1 notes\"";
        assert_eq!(check_unreleased(flush), [want], "as deep and naming a release: where Unreleased ends can't be told");
    }

    /// A block under Unreleased that holds a shallower heading naming a release the parser can't read (`# 1.1`) would
    /// end Unreleased there, outside it: where the entry ends can't be told, so check and cut refuse it. A shallower
    /// heading that names none (a shell comment) is fine.
    #[test]
    fn a_block_with_a_shallower_heading_naming_a_release_is_refused() {
        for hidden in ["# 1.1", "# Version 1.1.0", "# [Unreleased]"] {
            for (open, close) in [("```sh", "```"), ("   ```sh", "   ```"), ("<!--", "-->")] {
                let text = format!("## [Unreleased]\n\n### Added\n\n- a\n\n{open}\n{hidden}\n{close}\n\n## [0.1.0]\n\n- old\n");
                let want = format!("a comment or code block under Unreleased hides a release heading: {hidden:?}");
                assert_eq!(check_unreleased(&text), std::slice::from_ref(&want), "{text:?}");
                let got = cut(&text, &[], &[], &v("0.2.0"), "2026-12-21").map_err(|e| e.to_string());
                assert_eq!(got, Err(want), "{text:?}");
            }
        }
        for hidden in ["# install", "# Notes"] {
            let text = format!("## [Unreleased]\n\n### Added\n\n```sh\n{hidden}\n```\n\n## [0.1.0]\n\n- old\n");
            assert_eq!(check_unreleased(&text), Vec::<String>::new(), "{text:?}");
        }
    }

    /// Random text and fragments, against a model written from the parts rather than parsed back from the text.
    mod props {
        use super::*;
        use crate::model::Rng;

        /// The lines without blank ones at either end.
        fn trimmed(lines: &[String]) -> Vec<String> {
            let first = lines.iter().position(|l| !l.is_empty()).unwrap_or(lines.len());
            let last = lines.iter().rposition(|l| !l.is_empty()).map_or(first, |i| i + 1);
            lines[first..last].to_vec()
        }

        /// A bullet, sometimes with a continuation line.
        fn entry(rng: &mut Rng, tag: &str) -> Vec<String> {
            let mut lines = vec![format!("- {tag} \\[{}\\]", rng.below(1000))];
            if rng.below(3) == 0 {
                lines.push(format!("  more of {tag}"));
            }
            lines
        }

        #[test]
        fn cut_then_section_is_unreleased_then_the_fragments_by_kind() {
            for seed in 0..500 {
                let mut rng = Rng::new(seed);
                // What each kind should hold, in order.
                let mut want: Vec<Vec<String>> = vec![Vec::new(); KINDS.len()];
                let mut unreleased = String::new();
                for _ in 0..rng.below(4) {
                    let k = rng.index(KINDS.len());
                    let kind = KINDS[k];
                    unreleased.push_str(&format!("### {}{}\n\n", kind[..1].to_ascii_uppercase(), &kind[1..]));
                    // A kind's entries move as they are, blank lines between them too; those at either end go.
                    let mut group: Vec<String> = Vec::new();
                    for _ in 0..=rng.below(2) {
                        let lines = entry(&mut rng, "own");
                        let blank = rng.index(2);
                        unreleased.push_str(&format!("{}\n{}", lines.join("\n"), "\n".repeat(blank)));
                        group.extend(lines);
                        group.extend(std::iter::repeat_n(String::new(), blank));
                    }
                    want[k].extend(trimmed(&group));
                }
                let mut files: Vec<(String, String, usize)> = Vec::new();
                for i in 0..rng.below(6) {
                    let k = rng.index(KINDS.len());
                    let mut text = "\n".repeat(rng.index(2));
                    for _ in 0..=rng.below(2) {
                        text.push_str(&format!("{}\n{}", entry(&mut rng, "frag").join("\n"), "\n".repeat(rng.index(2))));
                    }
                    files.push((format!("{}-{i}.{}.md", rng.below(100), KINDS[k]), text, k));
                }
                // The model sorts by name; the input order is random.
                let mut by_name = files.clone();
                by_name.sort();
                for (_, text, k) in &by_name {
                    want[*k].extend(trimmed(&text.lines().map(str::to_owned).collect::<Vec<_>>()));
                }
                let fragments: Vec<Fragment> = files.iter().map(|(n, t, _)| Fragment { name: n, text: t }).collect();
                let older = "## [0.1.0] - 2026-01-01\n\n- first\n";
                let changelog = format!("# Changelog\n\n## [Unreleased]\n\n{unreleased}{older}");
                assert!(check(&fragments, &[]).is_empty(), "seed {seed}");

                let result = cut(&changelog, &fragments, &[], &Version::new(0, 2, 0), "2026-12-15");
                let mut model = String::new();
                for (kind, lines) in KINDS.iter().zip(&want).filter(|(_, l)| !l.is_empty()) {
                    model.push_str(&format!("### {}{}\n\n{}\n\n", kind[..1].to_ascii_uppercase(), &kind[1..], lines.join("\n")));
                }
                if model.is_empty() {
                    assert!(result.is_err(), "seed {seed}: nothing to release");
                    continue;
                }
                let got = result.unwrap_or_else(|e| panic!("seed {seed}: {e}\n{changelog}"));
                assert_eq!(section(&got, "0.2.0"), model.trim_end_matches('\n').to_owned() + "\n", "seed {seed}\n{got}");
                assert_eq!(section(&got, "Unreleased"), "", "seed {seed}");
                assert_eq!(section(&got, "0.1.0"), section(&changelog, "0.1.0"), "seed {seed}");
                assert!(got.starts_with("# Changelog\n\n## [Unreleased]\n\n## [0.2.0] - 2026-12-15\n\n### "), "seed {seed}");
                assert!(got.ends_with(older), "seed {seed}");
                // Cutting again finds nothing; the same version again is refused.
                assert!(cut(&got, &[], &[], &Version::new(0, 3, 0), "2026-12-16").is_err());
                let again = cut(&got, &fragments, &[], &Version::new(0, 2, 0), "2026-12-16").unwrap_err().to_string();
                assert!(again.contains("already has a [0.2.0]"), "seed {seed}");
            }
        }

        /// Any text: a section has no blank line at either end, every other line of it is a line of the text (a blank one
        /// empty), and cutting never panics.
        #[test]
        fn sections_of_random_text_are_trimmed_lines_of_it() {
            let pieces = ["## [1.0.0]", "## [Unreleased]", "### Fixed", "### Notes", "- a", "  b", "", "   ", "## [", "x", "\r"];
            for seed in 0..2000 {
                let mut rng = Rng::new(seed);
                let text: Vec<&str> = (0..rng.below(12)).map(|_| pieces[rng.index(pieces.len())]).collect();
                let text = text.join("\n");
                for name in ["1.0.0", "Unreleased"] {
                    let got = section(&text, name);
                    assert!(got.is_empty() || got.ends_with('\n'), "seed {seed}");
                    let lines: Vec<&str> = got.lines().collect();
                    assert!(lines.first().is_none_or(|l| !is_blank(l)) && lines.last().is_none_or(|l| !is_blank(l)), "seed {seed}");
                    assert!(
                        lines.iter().filter(|l| !l.is_empty()).all(|l| text.lines().any(|t| t.trim_end_matches('\r') == *l)),
                        "seed {seed}\n{text:?}\n{got:?}"
                    );
                }
                if let Ok(cut) = cut(&text, &[frag("a.fixed.md", "- f\n")], &[], &Version::new(2, 0, 0), "2026-12-15") {
                    assert!(section(&cut, "2.0.0").contains("- f\n"), "seed {seed}\n{text}");
                }
            }
        }

        /// A changelog as generated: what comes before Unreleased's first kind, Unreleased's kinds, what comes after
        /// them, and what each kind holds (line ends `\n`, as `section` prints them).
        struct Generated {
            head: String,
            kinds: String,
            tail: String,
            want: Vec<Vec<String>>,
            older: Vec<String>,
            eol: &'static str,
        }

        /// A Keep a Changelog file as editors leave it: maybe a BOM, `\r\n` or `\n`, trailing spaces on headings,
        /// entries with blank lines, paragraphs and fenced code that holds headings (a release's would be refused:
        /// #106), older releases in
        /// several heading forms, and a footer of link definitions.
        fn generated(rng: &mut Rng) -> Generated {
            let eol = if rng.below(2) == 0 { "\n" } else { "\r\n" };
            let space = |rng: &mut Rng| if rng.below(3) == 0 { " " } else { "" };
            let mut head = String::new();
            if rng.below(3) == 0 {
                head.push('\u{feff}');
            }
            head.push_str(&format!("# Changelog{eol}{eol}"));
            if rng.below(3) == 0 {
                head.push_str(&format!("<!-- ## [0.0.1] is a comment -->{eol}{eol}"));
            }
            head.push_str(&format!("## [Unreleased]{}{eol}{eol}", space(rng)));
            if rng.below(3) == 0 {
                head.push_str(&format!("<!-- Add entries under a kind. -->{eol}{eol}"));
            }
            let mut kinds = String::new();
            let mut want: Vec<Vec<String>> = vec![Vec::new(); KINDS.len()];
            for _ in 0..rng.below(4) {
                let k = rng.index(KINDS.len());
                kinds.push_str(&format!("### {}{}{eol}{}", title_of(KINDS[k]), space(rng), eol.repeat(1 + rng.index(2))));
                let mut group: Vec<String> = Vec::new();
                for _ in 0..=rng.below(2) {
                    let mut lines = vec![format!("- own {}", rng.below(1000))];
                    if rng.below(3) == 0 {
                        lines.extend([String::new(), "  A second paragraph.".into()]);
                    }
                    if rng.below(3) == 0 {
                        lines.extend([String::new(), "```md".into(), "### Fixed".into(), String::new(), "# Install".into(), "```".into()]);
                    }
                    lines.extend(std::iter::repeat_n(String::new(), rng.index(3)));
                    for line in &lines {
                        kinds.push_str(&format!("{line}{eol}"));
                    }
                    group.extend(lines);
                }
                want[k].extend(trimmed(&group));
            }
            let mut tail = eol.to_owned();
            let mut older = Vec::new();
            for i in (0..rng.below(3)).rev() {
                let forms = [
                    format!("## [0.1.{i}] - 2026-01-01"),
                    format!("## 0.1.{i}"),
                    format!("## v0.1.{i} (2026-01-01)"),
                    format!("# 0.1.{i}"),
                ];
                let heading = &forms[rng.index(forms.len())];
                tail.push_str(&format!("{heading}{}{eol}{eol}### Added{eol}{eol}- old {i}{eol}{eol}", space(rng)));
                older.push(format!("0.1.{i}"));
            }
            if rng.below(2) == 0 {
                tail.push_str(&format!("[Unreleased]: https://example.invalid/compare/v0.1.0...HEAD{eol}"));
            }
            Generated { head, kinds, tail, want, older, eol }
        }

        /// `cut` changes no byte before Unreleased's first kind or after its last entry, keeps the BOM and the line
        /// ends, and moves every entry as it is: `section` gives each kind's back, in order, after the fragments'.
        #[test]
        fn cut_changes_no_byte_outside_unreleased() {
            for seed in 0..1000 {
                let mut rng = Rng::new(seed);
                let mut g = generated(&mut rng);
                let text = format!("{}{}{}", g.head, g.kinds, g.tail);
                assert_eq!(check_unreleased(&text), Vec::<String>::new(), "seed {seed}\n{text}");
                let files: Vec<(String, String, usize)> = (0..rng.below(3))
                    .map(|i| {
                        let k = rng.index(KINDS.len());
                        (format!("f{i}.{}.md", KINDS[k]), format!("- frag {i}\n  more\n\n- frag {i}b\n"), k)
                    })
                    .collect();
                for (_, text, k) in &files {
                    g.want[*k].extend(trimmed(&text.lines().map(str::to_owned).collect::<Vec<_>>()));
                }
                let fragments: Vec<Fragment> = files.iter().map(|(n, t, _)| Fragment { name: n, text: t }).collect();
                let result = cut(&text, &fragments, &[], &Version::new(0, 2, 0), "2026-12-21");
                let model: Vec<String> = KINDS
                    .iter()
                    .zip(&g.want)
                    .filter(|(_, l)| !l.is_empty())
                    .map(|(k, l)| format!("### {}\n\n{}\n", title_of(k), l.join("\n")))
                    .collect();
                if model.is_empty() {
                    assert!(result.is_err(), "seed {seed}: nothing to release");
                    continue;
                }
                let got = result.unwrap_or_else(|e| panic!("seed {seed}: {e}\n{text}"));
                assert!(got.starts_with(&g.head) && got.ends_with(&g.tail), "seed {seed}\n{text:?}\n{got:?}");
                if g.eol == "\r\n" {
                    assert!(!got.replace("\r\n", "").contains('\n'), "seed {seed}: line ends kept\n{got:?}");
                }
                assert_eq!(section(&got, "0.2.0"), model.join("\n"), "seed {seed}\n{got}");
                assert!(changelog::has_entry(&got, &Version::new(0, 2, 0), None), "seed {seed}");
                assert_eq!(section(&got, "Unreleased"), "", "seed {seed}");
                for version in &g.older {
                    assert_eq!(section(&got, version), "### Added\n\n- old ".to_owned() + &version[4..] + "\n", "seed {seed}\n{got}");
                }
                assert!(check_unreleased(&got).is_empty(), "seed {seed}");
                let again = cut(&got, &fragments, &[], &Version::new(0, 2, 0), "2026-12-22").unwrap_err().to_string();
                assert!(again.contains("already has a [0.2.0]"), "seed {seed}: {again}");
            }
        }

        /// Over random lines of headings (some with trailing spaces), fences, comments and footers, in `\n` or `\r\n`,
        /// maybe after a BOM: the changelog check (`--changelog`, `tag`) finds an entry exactly when `section` (and so
        /// `notes`) has one, and `changelog check` refuses exactly what `cut` refuses.
        #[test]
        fn check_section_and_cut_agree_on_which_headings_exist() {
            let pieces = [
                "## [Unreleased]",
                "## [Unreleased] ",
                "## Unreleased",
                "### Added",
                "### Added ",
                "### Notes",
                "#### Fixed",
                "## [1.0.0] - 2026-01-01",
                "# 1.0.0",
                "### v1.0.0 ",
                "## 0.9.0",
                "## Notes",
                "- a",
                "  b",
                "",
                "   ",
                "```",
                "~~~",
                "<!--",
                "-->",
                "[1.0.0]: https://example.invalid",
                "---",
                "x",
            ];
            for seed in 0..5000 {
                let mut rng = Rng::new(seed);
                let eol = if rng.below(2) == 0 { "\n" } else { "\r\n" };
                let lines: Vec<&str> = (0..rng.below(14)).map(|_| pieces[rng.index(pieces.len())]).collect();
                let bom = if rng.below(4) == 0 { "\u{feff}" } else { "" };
                let text = format!("{bom}{}", lines.join(eol));
                for version in ["1.0.0", "0.9.0", "2.0.0"] {
                    let entry = changelog::has_entry(&text, &Version::parse(version).unwrap(), None);
                    assert_eq!(entry, !section(&text, version).is_empty(), "seed {seed} {version}\n{text:?}");
                }
                let checked = check_unreleased(&text);
                let cut = cut(&text, &[frag("a.fixed.md", "- f\n")], &[], &Version::new(2, 0, 0), "2026-12-21");
                assert_eq!(checked.is_empty(), cut.is_ok(), "seed {seed}\n{text:?}\n{checked:?}");
                match cut {
                    Ok(cut) => {
                        assert!(changelog::has_entry(&cut, &Version::new(2, 0, 0), None), "seed {seed}\n{cut:?}");
                        assert!(section(&cut, "2.0.0").ends_with("### Fixed\n\n- f\n"), "seed {seed}\n{cut:?}");
                        assert!(check_unreleased(&cut).is_empty(), "seed {seed}\n{cut:?}");
                    }
                    Err(e) => assert_eq!(e.to_string(), checked.join("\n"), "seed {seed}: the same words"),
                }
            }
        }
    }
}
