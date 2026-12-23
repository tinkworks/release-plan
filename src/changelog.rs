//! Whether a changelog has an entry for a version: no files.

use semver::Version;

/// Whether [`coverage`] finds an entry.
#[cfg(test)]
pub(crate) fn has_entry(text: &str, version: &Version, name: Option<&str>) -> bool {
    coverage(text, version, name) == Coverage::Entry
}

/// How a changelog covers a version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Coverage {
    /// It has an entry.
    Entry,
    /// It has a heading for the version, a section, but no line of substance under it, nor under any other.
    Empty,
    /// It has no heading for the version.
    Missing,
}

/// Whether the changelog has an entry for `version`, only empty sections for it, or neither.
///
/// An entry is a heading of any level for exactly `version`, then a line of substance before the
/// next heading that has fewer `#`, or the same number and a number such as `1.1` or `Unreleased`, or is
/// for a version. Some tools write `# 1.2.0` above `## 1.1.9`, and `### Fixed` right under `### 1.1.8`.
/// Fenced code and comments hold no headings.
/// `name` is the package's, which may come before the version.
pub(crate) fn coverage(text: &str, version: &Version, name: Option<&str>) -> Coverage {
    let found = entries(text, Target::Version(version), name);
    match found.iter().any(Entry::has_substance) {
        true => Coverage::Entry,
        false if found.is_empty() => Coverage::Missing,
        false => Coverage::Empty,
    }
}

/// A line of the text: what it says, without its line break or, first, a byte order mark, and where it is in the
/// text, its line break included.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Line<'a> {
    pub(crate) text: &'a str,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// The text's lines. A line ends at `\n` or `\r\n`; a BOM at the start is no part of the first.
pub(crate) fn lines(text: &str) -> impl Iterator<Item = Line<'_>> {
    let mut start = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    std::iter::from_fn(move || {
        let rest = text.get(start..).filter(|rest| !rest.is_empty())?;
        let len = rest.find('\n').map_or(rest.len(), |i| i + 1);
        let raw = &rest[..len];
        let line = raw.strip_suffix('\n').map_or(raw, |l| l.strip_suffix('\r').unwrap_or(l));
        let line = Line { text: line, start, end: start + len };
        start += len;
        Some(line)
    })
}

/// What a line is, seen in order from the top: the one reading of headings every changelog command shares.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind<'a> {
    /// A heading outside fences and comments: its level, its title without trailing whitespace, and whether it starts
    /// the line (an indented one ends an entry but can't start one).
    Heading { level: usize, title: &'a str, flush: bool },
    /// Anything else: whether it is substance (not [`is_filler`]), whether it is plain text, outside a fence or a
    /// comment, and whether one is still open after it.
    Body { substance: bool, plain: bool, open: bool },
}

/// The fence or comment open at the current line.
#[derive(Default)]
struct Scanner<'a> {
    fence: Option<&'a str>,
    in_comment: bool,
}

impl<'a> Scanner<'a> {
    fn kind(&mut self, line: &'a str) -> Kind<'a> {
        let mut trimmed = line.trim();
        // Four spaces before it make it code, unless the comment is already open.
        if self.fence.is_none() && (self.in_comment || (trimmed.starts_with("<!--") && !line.starts_with("    "))) {
            while self.in_comment || trimmed.starts_with("<!--") {
                let Some(end) = trimmed.find("-->") else {
                    self.in_comment = true;
                    trimmed = "";
                    break;
                };
                self.in_comment = false;
                trimmed = trimmed[end + 3..].trim_start();
            }
            return Kind::Body { substance: !is_filler(trimmed), plain: false, open: self.in_comment };
        }
        if let Some(open) = self.fence {
            if trimmed.strip_prefix(open).is_some_and(|rest| rest.trim_start_matches(&open[..1]).is_empty()) {
                self.fence = None;
            }
            return Kind::Body { substance: !is_filler(trimmed), plain: false, open: self.fence.is_some() };
        }
        if let Some((level, title)) = heading(line) {
            return Kind::Heading { level, title: title.trim_end(), flush: line.starts_with('#') };
        }
        self.fence = opening_fence(line);
        Kind::Body { substance: !is_filler(trimmed), plain: self.fence.is_none(), open: self.fence.is_some() }
    }
}

/// Every line of the text with what it is.
pub(crate) fn kinds(text: &str) -> impl Iterator<Item = (Line<'_>, Kind<'_>)> {
    let mut scanner = Scanner::default();
    lines(text).map(move |line| (line, scanner.kind(line.text)))
}

/// Whose entries to find.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Target<'a> {
    /// A release's, for exactly this version.
    Version(&'a Version),
    /// The `Unreleased` heading's, bracketed or not.
    Unreleased,
}

/// An entry: its heading's line and level, and the lines under it, each with what it is.
#[derive(Debug)]
pub(crate) struct Entry<'a> {
    pub(crate) heading: Line<'a>,
    pub(crate) level: usize,
    pub(crate) body: Vec<(Line<'a>, Kind<'a>)>,
}

impl Entry<'_> {
    /// Whether a line under it is substance.
    pub(crate) fn has_substance(&self) -> bool {
        self.body.iter().any(|(_, kind)| matches!(kind, Kind::Body { substance: true, .. }))
    }

    /// Where its footer starts: the blank lines and link definitions at its end, outside fences and comments, which
    /// belong to the file rather than to this entry. As an index into `body`.
    pub(crate) fn footer(&self) -> usize {
        let footer = |(line, kind): &(Line, Kind)| {
            matches!(kind, Kind::Body { substance: false, plain: true, .. })
                && (line.text.trim().is_empty() || is_link_definition(line.text.trim()))
        };
        self.body.len() - self.body.iter().rev().take_while(|l| footer(l)).count()
    }
}

/// The entries for `target`, in order: each from its heading to the next heading that ends it, as [`coverage`]
/// says.
pub(crate) fn entries<'a>(text: &'a str, target: Target<'_>, name: Option<&str>) -> Vec<Entry<'a>> {
    let mut found: Vec<Entry> = Vec::new();
    let mut open = false;
    for (line, kind) in kinds(text) {
        if let Kind::Heading { level, title, flush } = kind {
            let named = heading_version(title, name);
            let ours = match target {
                Target::Version(version) => named.as_ref() == Some(version),
                Target::Unreleased => is_unreleased(title),
            };
            let current = found.last().filter(|_| open).map(|e| e.level);
            if ours || named.is_some() || current.is_some_and(|e| level < e || (level == e && names_a_release(title))) {
                open = flush && ours;
                if open {
                    found.push(Entry { heading: line, level, body: Vec::new() });
                }
                continue;
            }
        }
        if let Some(entry) = found.last_mut().filter(|_| open) {
            entry.body.push((line, kind));
        }
    }
    found
}

/// Whether a line hidden in a comment or code block would, outside it, end an entry whose heading has `level` `#`s:
/// a heading for a version, or one as deep or shallower that could be another release's (a shallower one with any
/// other title is often a shell comment). Such a block may have opened in one entry and closed in the next, so where
/// the first ends can't be told.
pub(crate) fn would_end_an_entry(line: &str, level: usize) -> bool {
    heading(line).is_some_and(|(l, title)| heading_version(title, None).is_some() || (l <= level && names_a_release(title)))
}

/// `Unreleased` or `[Unreleased]`, in any case, maybe followed by more.
pub(crate) fn is_unreleased(title: &str) -> bool {
    let title = title.trim_start();
    let title = title.strip_prefix('[').unwrap_or(title);
    title.split(|c: char| c == ']' || c.is_whitespace()).next().is_some_and(|word| word.eq_ignore_ascii_case("unreleased"))
}

/// Whether a heading's title names exactly `version`, as an entry's heading would.
pub(crate) fn names_version(title: &str, version: &Version, name: Option<&str>) -> bool {
    heading_version(title, name).as_ref() == Some(version)
}

/// The marker that opens a code block here: after at most three spaces and maybe a list item's marker (`- `, `1. `),
/// so that an item's fence and its indented closing line pair. More spaces make indented code, which can't hold a
/// heading that starts our entry. Backticks later in the line make it inline code.
fn opening_fence(line: &str) -> Option<&str> {
    let flush = line.trim_start_matches(' ');
    if line.len() - flush.len() > 3 {
        return None;
    }
    let digits = flush.trim_start_matches(|c: char| c.is_ascii_digit());
    let item = match digits.strip_prefix(['.', ')']).filter(|_| (1..=9).contains(&(flush.len() - digits.len()))) {
        Some(rest) => Some(rest),
        None => flush.strip_prefix(['-', '+', '*']),
    };
    let line = item.and_then(|rest| rest.strip_prefix(' ')).map_or(flush, str::trim_start);
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let info = line.trim_start_matches(mark);
    let marker = &line[..line.len() - info.len()];
    (marker.len() >= 3 && !(mark == '`' && info.contains('`'))).then_some(marker)
}

/// A heading's level and title: one to six `#`, then a space. Four spaces before it make it code.
fn heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.trim_start_matches(' ');
    let title = hashes.trim_start_matches('#');
    let level = hashes.len() - title.len();
    let heading = line.len() - hashes.len() < 4 && (1..=6).contains(&level);
    (heading && (title.is_empty() || title.starts_with(char::is_whitespace))).then_some((level, title))
}

/// `[1.2.0] - date`, `1.2.0`, `[v1.2.0]` or `v1.2.0 (date)`, or one of them after the package's name.
/// Any other word first could be `Upgrading to 1.2.0`.
fn heading_version(title: &str, name: Option<&str>) -> Option<Version> {
    let title = title.trim_start();
    let title = match title.split_once(char::is_whitespace) {
        Some((first, rest)) if name.is_some_and(|n| n.eq_ignore_ascii_case(first)) => rest.trim_start(),
        _ => title,
    };
    let title = title.strip_prefix('[').unwrap_or(title);
    let title = title.strip_prefix('v').unwrap_or(title);
    Version::parse(title.split(|c: char| c == ']' || c.is_whitespace()).next()?).ok()
}

/// Whether a title could be another release's, in a form `heading_version` can't read: `1.1`,
/// `Version 1.1.0`, `1.1.0: Title` or `[Unreleased]`. A wrong yes only refuses an entry.
fn names_a_release(title: &str) -> bool {
    let dotted = title.as_bytes().windows(3).any(|w| w[0].is_ascii_digit() && w[1] == b'.' && w[2].is_ascii_digit());
    dotted || title.to_ascii_lowercase().contains("unreleased")
}

/// Blank, a line such as `---`, a link definition such as `[1.2.0]: https://...`, or the empty
/// `<a name="1.2.0"></a>` some tools put above a heading.
fn is_filler(line: &str) -> bool {
    let rule = |mark: char| line.chars().all(|c| c == mark || c.is_whitespace()) && line.chars().filter(|c| *c == mark).count() >= 3;
    line.is_empty()
        || ['-', '*', '_'].into_iter().any(rule)
        || is_link_definition(line)
        || (line.starts_with("<a ") && line.ends_with("></a>") && line.matches('<').count() == 2)
}

/// `[1.2.0]: https://...`.
fn is_link_definition(line: &str) -> bool {
    line.starts_with('[') && line.contains("]:")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(text: &str, version: &str) -> bool {
        has_entry(text, &Version::parse(version).unwrap(), Some("mdbook"))
    }

    #[test]
    fn a_heading_names_its_version_in_any_common_form() {
        for heading in ["## [1.2.0] - 2026-12-12", "## 1.2.0", "## [v1.2.0]", "## v1.2.0 (2026-12-12)", "## [1.2.0]"] {
            assert!(has(&format!("# Changelog\n\n{heading}\n\n- Fixed it.\n"), "1.2.0"), "{heading}");
        }
        assert!(!has("## [1.1.0]\n\n- Fixed it.\n", "1.2.0"));
        assert!(!has("- Fixed it.\n", "1.2.0"), "no heading at all");
    }

    #[test]
    fn crlf_lines_are_lines() {
        assert!(has("## [1.2.0] - 2026-12-12\r\n\r\n- Fixed it.\r\n", "1.2.0"));
        assert!(!has("## [1.2.0]\r\n\r\n\r\n## [1.1.0]\r\n- Old.\r\n", "1.2.0"));
    }

    #[test]
    fn only_the_exact_version_matches() {
        let body = "\n- Fixed it.\n";
        assert!(!has(&format!("## 1.2.0-rc.1{body}"), "1.2.0"), "an rc isn't its final");
        assert!(!has(&format!("## 1.2.0{body}"), "1.2.0-rc.1"), "a final isn't its rc");
        assert!(has(&format!("## 1.2.0-rc.1{body}"), "1.2.0-rc.1"));
        assert!(!has(&format!("## 1.2.01{body}"), "1.2.0"), "not a version");
        assert!(!has(&format!("## 1.2.0.1{body}"), "1.2.0"));
        assert!(!has(&format!("## 1.2.00{body}"), "1.2.0"));
        assert!(!has(&format!("## 11.2.0{body}"), "1.2.0"));
        assert!(!has(&format!("## [Unreleased]{body}"), "1.2.0"));
        assert!(!has(&format!("## Unreleased{body}"), "0.0.0"));
    }

    #[test]
    fn a_heading_has_any_level_and_starts_the_line() {
        let body = "\n- Fixed it.\n";
        for level in 1..=6 {
            assert!(has(&format!("{} v1.2.0{body}", "#".repeat(level)), "1.2.0"), "{level}");
        }
        assert!(!has(&format!("####### 1.2.0{body}"), "1.2.0"));
        assert!(!has(&format!("# Changelog{body}"), "1.2.0"));
        assert!(!has(&format!(" ## 1.2.0{body}"), "1.2.0"));
        assert!(!has(&format!("##1.2.0{body}"), "1.2.0"));
        assert!(!has(&format!("text ## 1.2.0{body}"), "1.2.0"));
    }

    #[test]
    fn an_entry_needs_a_line_of_substance() {
        assert!(!has("## 1.2.0\n", "1.2.0"), "last section, empty");
        assert!(!has("## 1.2.0\n\n  \n## 1.1.0\n- Old.\n", "1.2.0"), "empty section");
        assert!(!has("## 1.2.0\n\n### Fixed\n\n### Added\n\n## 1.1.0\n- Old.\n", "1.2.0"), "only subheadings");
        assert!(!has("## 1.2.0\n\n[1.2.0]: https://example.invalid/1.2.0\n", "1.2.0"), "only a link definition");
        assert!(has("## 1.2.0\n\n### Fixed\n\n- It.\n\n## 1.1.0\n", "1.2.0"), "under a subheading");
        assert!(has("## 1.2.0\nText.\n", "1.2.0"), "last section in the file, no newline after");
        assert!(has("## 1.2.0\n\nText.", "1.2.0"), "no final newline");
        assert!(!has("## 1.1.0\n- Old.\n## 1.2.0\n", "1.2.0"), "the older section's body isn't ours");
    }

    #[test]
    fn a_section_ends_at_the_next_heading_not_a_subheading() {
        assert!(!has("## [Unreleased]\n- Next.\n\n## 1.2.0\n\n## 1.1.0\n- Old.\n", "1.2.0"));
        assert!(has("## 1.2.0\n### Fixed\n- It.\n## 1.1.0\n", "1.2.0"));
    }

    #[test]
    fn an_entry_of_any_level_ends_at_the_next_version_or_a_higher_heading() {
        for (ours, next) in [("# 1.2.0", "# 1.1.0"), ("### 1.2.0", "### 1.1.0"), ("### 1.2.0", "## Older"), ("# 1.2.0", "## 1.1.9")] {
            assert!(!has(&format!("{ours}\n\n{next}\n- Old.\n"), "1.2.0"), "{ours} then {next}");
            assert!(has(&format!("{ours}\n- New.\n\n{next}\n- Old.\n"), "1.2.0"), "{ours} then {next}");
        }
        assert!(has("# 1.2.0\n\n## Fixed\n- It.\n", "1.2.0"), "a deeper heading is part of it");
        assert!(has("### 1.2.0\n\n### Fixed\n- It.\n", "1.2.0"), "so is one of the same level, unless it's a version's");
        assert!(has("## 2026\n\n### 1.2.0\n- It.\n", "1.2.0"), "below a heading that is no version");
        assert!(has("# 1.2.0\n- New.\n\n## 1.1.9\n- Old.\n", "1.1.9"), "deeper than the one before");
    }

    #[test]
    fn an_entry_ends_at_another_release_the_parser_cannot_read() {
        for next in
            ["1.1", "Version 1.1.0", "1.1.0: Title", "~~[1.1.0]~~", "other-crate 1.1.0", "[Unreleased]", "UNRELEASED", "2026-12-13 (1.1)"]
        {
            assert!(!has(&format!("## [1.2.0]\n\n## {next}\n- Old.\n"), "1.2.0"), "{next}");
            assert!(has(&format!("## [1.2.0]\n- New.\n\n## {next}\n- Old.\n"), "1.2.0"), "{next}");
        }
        assert!(has("## 1.2.0\n\n### Needs Rust 1.80\n- It.\n", "1.2.0"), "a deeper heading is part of it");
        assert!(has("## 1.2.0\n\n## Fixed in v2\n- It.\n", "1.2.0"), "no dotted number");
    }

    #[test]
    fn only_the_packages_own_name_may_come_before_the_version() {
        let body = "\n- It.\n";
        for heading in ["## mdBook 1.2.0", "## mdbook v1.2.0 - 2026-12-13", "# mdBook  [1.2.0]"] {
            assert!(has(&format!("{heading}{body}"), "1.2.0"), "{heading}");
            assert!(!has_entry(&format!("{heading}{body}"), &Version::new(1, 2, 0), None), "{heading}: no package here");
        }
        for heading in ["## Upgrading to 1.2.0", "## mdbook-html 1.2.0", "## The mdBook 1.2.0", "## mdBook for 1.2.0", "## mdBook"] {
            assert!(!has(&format!("{heading}{body}"), "1.2.0"), "{heading}");
        }
        assert!(!has("## mdBook 1.2.0\n\n### mdBook 1.1.0\n- Old.\n", "1.2.0"), "it ends an entry too");
    }

    #[test]
    fn comments_and_rules_are_not_substance() {
        let entry = |body: &str| has(&format!("## 1.2.0\n\n{body}\n\n## 1.1.0\n- Old.\n"), "1.2.0");
        for nothing in [
            "<!-- TODO -->",
            "<!--\n- Describe it.\n-->",
            "<!-- a --> <!-- b -->",
            "<!-->",
            "---",
            "* * *",
            "___",
            "<a name=\"1.1.0\"></a>",
        ] {
            assert!(!entry(nothing), "{nothing:?}");
        }
        for something in [
            "<a href=\"u\"><img src=\"p\"></a>",
            "<!-- a -->\n- It.",
            "<!--\na\n--> It.",
            "- It. <!-- a -->",
            "--",
            "- - It.",
            "`<!--`",
            "<a href=\"x\">It</a>",
        ] {
            assert!(entry(something), "{something:?}");
        }
    }

    #[test]
    fn a_heading_in_a_comment_is_not_one() {
        assert!(!has("<!--\n## 1.2.0\n- Template.\n-->\n", "1.2.0"));
        assert!(!has("<!--\n## 1.2.0\n- Never closed.\n", "1.2.0"));
        assert!(has("## 1.2.0\n<!--\n## 1.1.0\n-->\n- It.\n", "1.2.0"), "nor does it end an entry");
        assert!(has("```\n<!--\n```\n## 1.2.0\n- It.\n", "1.2.0"), "a comment in a fence isn't one");
        assert!(has("- Code:\n\n      <!-- never closed\n\n## 1.2.0\n- It.\n", "1.2.0"), "an indented one is code");
        assert!(has("<!--\n```\n-->\n## 1.2.0\n- It.\n", "1.2.0"), "a fence in a comment isn't one");
    }

    #[test]
    fn fenced_code_is_body_and_its_headings_are_not_headings() {
        assert!(has("## 1.2.0\n\n```\ncode\n```\n", "1.2.0"), "a fence is body");
        assert!(has("## 1.2.0\n\n~~~\n## 1.1.0\n~~~\n", "1.2.0"), "a heading in a fence stays body");
        assert!(!has("```\n## 1.2.0\n- Fixed it.\n```\n", "1.2.0"), "a heading in a fence isn't one");
        assert!(!has("~~~md\n## 1.2.0\n- Fixed it.\n~~~\n", "1.2.0"));
        assert!(!has("```\n~~~\n## 1.2.0\n- Fixed it.\n```\n", "1.2.0"), "~~~ doesn't close ```");
        assert!(has("```\ncode\n```\n## 1.2.0\n- Fixed it.\n", "1.2.0"), "a heading after the fence closes");
    }

    #[test]
    fn only_a_real_fence_hides_headings() {
        let entry = "\n## [1.2.0]\n\n- Fixed it.\n";
        for above in ["- ```sh\n  x\n  ```\n", "- Use\n  ```x``` now\n", "```x``` is inline\n", "````md\n```\n````\n", "``\n"] {
            assert!(has(&format!("## [Unreleased]\n\n{above}{entry}"), "1.2.0"), "{above:?}");
        }
        for open in ["````md\n```", "```\n``` text", "~~~~\n~~~"] {
            assert!(!has(&format!("{open}{entry}"), "1.2.0"), "{open:?} is still open");
        }
        assert!(has(&format!("```\nx\n`````\n{entry}"), "1.2.0"), "a longer marker closes");
    }

    /// A fence may be indented up to three spaces; four make indented code, which is no fence.
    #[test]
    fn a_fence_indented_up_to_three_spaces_is_a_fence() {
        for fence in ["```", " ```", "  ~~~", "   ```sh"] {
            let close = fence.trim_start().trim_end_matches(|c: char| c.is_alphabetic());
            assert!(!has(&format!("{fence}\n## 1.2.0\n- Fixed it.\n{close}\n"), "1.2.0"), "{fence:?} hides a heading");
            assert!(has(&format!("{fence}\ncode\n{close}\n## 1.2.0\n- Fixed it.\n"), "1.2.0"), "{fence:?} closes");
        }
        assert!(has("    ```\n## 1.2.0\n- Fixed it.\n", "1.2.0"), "four spaces make code, not a fence");
    }

    #[test]
    fn a_heading_that_cannot_start_an_entry_still_ends_one() {
        for next in [" ## 1.1.0", "##\t1.1.0", "#", " # Older"] {
            assert!(!has(&format!("## 1.2.0\n\n{next}\n- Old.\n"), "1.2.0"), "{next:?}");
        }
    }

    /// #104: an editor's BOM doesn't hide the first heading.
    #[test]
    fn regression_104_a_bom_starts_no_line() {
        assert!(has("\u{feff}## 1.2.0\n- It.\n", "1.2.0"));
        assert!(has("\u{feff}## 1.2.0 \r\n- It.\r\n", "1.2.0"));
    }

    #[test]
    fn a_later_entry_for_the_version_counts() {
        assert!(has("## 1.2.0\n\n## 1.2.0\n- Fixed it.\n", "1.2.0"));
    }
}
