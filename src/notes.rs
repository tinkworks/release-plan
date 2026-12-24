//! Release notes text: a changelog section, the commits since the previous tag, and the install text the
//! repository supplies. No git, files or clock: the caller runs `git` and reads the files.

use crate::Error;

/// What the notes are made of.
#[derive(Clone, Copy, Debug)]
pub struct Notes<'a> {
    /// The changelog section for the version, empty when there is none.
    pub section: &'a str,
    /// The previous tag, when there is one.
    pub prev: Option<&'a str>,
    /// The commits since it, newest first: (short SHA, subject).
    pub commits: &'a [(String, String)],
    /// The install and verify text, repository-specific, its placeholders filled in ([`fill`]); left out when `None`.
    pub install: Option<&'a str>,
}

/// The install text with its placeholders filled in: `{name}`, `{version}` and `{tag}`. `{{` and `}}` are the braces
/// themselves, so a shell's `${version}` is written `${{version}}`.
///
/// # Errors
///
/// Any other placeholder, one directly after a `$` (`${version}`: the value or the shell's variable?), a brace that is
/// neither, or `{name}` when there is no `name`. Each would be published as text that can't work.
pub fn fill(text: &str, name: Option<&str>, version: &str, tag: &str) -> Result<String, Error> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let refused = |why: String| Error(format!("line {}: {why}", text[..text.len() - rest.len()].matches('\n').count() + 1));
        if rest.starts_with("{{") || rest.starts_with("}}") {
            out.push_str(&rest[..1]);
            rest = &rest[2..];
            continue;
        }
        let end = rest[1..].find(['{', '}', '\n']).map(|i| i + 1).filter(|&end| rest.starts_with('{') && rest[end..].starts_with('}'));
        let Some(end) = end else {
            return Err(refused(format!("a `{0}` on its own: write `{0}{0}` for the brace itself", &rest[..1])));
        };
        let inner = &rest[1..end];
        // The shell's variable, or a `$` too many: filled in, `${version}` would be published as `$0.1.0`.
        if matches!(inner, "name" | "version" | "tag") && text[..text.len() - rest.len()].ends_with('$') {
            return Err(refused(format!(
                "`${{{inner}}}`: write `{{{inner}}}` for the value, or `${{{{{inner}}}}}` for the shell's variable"
            )));
        }
        out.push_str(match inner {
            "name" => name.ok_or_else(|| refused("{name}, and the root Cargo.toml has no package name".into()))?,
            "version" => version,
            "tag" => tag,
            other => {
                let other = other.escape_debug();
                return Err(refused(format!(
                    "{{{other}}} isn't a placeholder: they are {{name}}, {{version}} and {{tag}}, and `{{{{` and `}}}}` are the braces themselves"
                )));
            }
        });
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The notes, as `notes.sh` wrote them: the changelog section, then the changes, then the install text.
pub fn render(n: &Notes<'_>) -> String {
    let mut out = String::new();
    if !n.section.is_empty() {
        out.push_str(n.section);
        if !n.section.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str("## Changes");
    if let Some(prev) = n.prev {
        out.push_str(&format!(" since {prev}"));
    }
    out.push_str("\n\n");
    for (short, subject) in n.commits {
        out.push_str(&format!("- {subject} ({short})\n"));
    }
    if let Some(install) = n.install {
        out.push('\n');
        out.push_str(install);
        if !install.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commits() -> Vec<(String, String)> {
        vec![("abc1234".into(), "Add a thing".into()), ("def5678".into(), "Fix another".into())]
    }

    #[test]
    fn the_section_comes_first_then_the_changes_then_the_install() {
        let list = commits();
        let got = render(&Notes {
            section: "### Added\n\n- a thing\n",
            prev: Some("v0.1.0"),
            commits: &list,
            install: Some("## Install\n\nrun it\n"),
        });
        assert_eq!(
            got,
            "### Added\n\n- a thing\n\n## Changes since v0.1.0\n\n- Add a thing (abc1234)\n- Fix another (def5678)\n\n## Install\n\nrun it\n"
        );
        // No section, no previous tag, no install text: only the changes.
        let bare = render(&Notes { section: "", prev: None, commits: &list[..1], install: None });
        assert_eq!(bare, "## Changes\n\n- Add a thing (abc1234)\n");
        // A section and an install text without their final newline still end in one.
        let tight = render(&Notes { section: "- s", prev: None, commits: &[], install: Some("i") });
        assert_eq!(tight, "- s\n\n## Changes\n\n\ni\n");
    }

    #[test]
    fn placeholders_are_filled_in_and_double_braces_are_braces() {
        let filled = |text: &str| fill(text, Some("my-tool"), "0.1.0", "v0.1.0").unwrap();
        assert_eq!(filled("get/{tag}/{name}-{version}.tar.gz\n"), "get/v0.1.0/my-tool-0.1.0.tar.gz\n");
        assert_eq!(filled("no braces, é\n"), "no braces, é\n");
        assert_eq!(filled("${{version}} f() {{ :; }}"), "${version} f() { :; }");
        assert_eq!(filled("{{{version}}} {{{{ }}}}"), "{0.1.0} {{ }}");
        assert_eq!(filled("$ {tag} $${{tag}}"), "$ v0.1.0 $${tag}", "a prompt, and a `$` before double braces");
        assert_eq!(fill("{version}", None, "0.1.0", "v0.1.0").unwrap(), "0.1.0", "a name is needed only where it is used");
    }

    #[test]
    fn what_isnt_a_placeholder_is_refused_by_name_and_line() {
        let refused = |text: &str| fill(text, None, "0.1.0", "v0.1.0").unwrap_err().to_string();
        for (text, want) in [
            ("a\n\n{repo}", "line 3: {repo} isn't a placeholder"),
            ("{Version}", "line 1: {Version} isn't a placeholder"),
            ("{ version }", "line 1: { version } isn't a placeholder"),
            ("{}", "line 1: {} isn't a placeholder"),
            ("{name}", "line 1: {name}, and the root Cargo.toml has no package name"),
            ("{version}\n{", "line 2: a `{` on its own"),
            ("{version\n}", "line 1: a `{` on its own"),
            ("{a{version}", "line 1: a `{` on its own"),
            ("}", "line 1: a `}` on its own"),
            (
                "{version}\na-${version}",
                "line 2: `${version}`: write `{version}` for the value, or `${{version}}` for the shell's variable",
            ),
            ("${tag}", "line 1: `${tag}`: write `{tag}` for the value"),
            ("${name}", "line 1: `${name}`: write `{name}` for the value"),
            ("$${version}", "line 1: `${version}`: write"),
            ("${HOME}", "line 1: {HOME} isn't a placeholder"),
            ("{{version}", "line 1: a `}` on its own"),
        ] {
            assert!(refused(text).starts_with(want), "{text:?}: {}", refused(text));
        }
    }
}
