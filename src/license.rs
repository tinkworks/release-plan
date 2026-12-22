//! The project's license, from the manifest where it is chosen: `[workspace.package] license`, or `[package]`
//! license without a workspace. Release metadata reads it here, so the image labels and the Homebrew formula
//! can't drift from the crates'. No files.

use toml::Value;

use crate::{Error, manifest};

/// The SPDX expression the manifest chooses, such as `FSL-1.1-ALv2` or `MIT OR Apache-2.0`.
///
/// # Errors
///
/// When the manifest can't be read, or has no license in `[workspace.package]` or `[package]`.
pub fn spdx(text: &str) -> Result<String, Error> {
    let table = manifest::parse_at_most(text, usize::MAX)?;
    let workspace = table.get("workspace").and_then(|w| w.get("package")).and_then(|p| p.get("license"));
    let package = table.get("package").and_then(|p| p.get("license"));
    match [workspace, package].into_iter().flatten().find_map(Value::as_str) {
        Some(license) if !license.trim().is_empty() => Ok(license.to_owned()),
        Some(_) => Err(Error("the license is empty".into())),
        None => Err(Error("no license in [workspace.package] or [package]".into())),
    }
}

/// The Homebrew formula's license line: `license "MIT"`, or `license any_of: ["MIT", "Apache-2.0"]` for a choice.
///
/// Whatever the text, it stays inside Ruby strings.
pub fn brew_line(spdx: &str) -> String {
    let ids: Vec<String> = spdx.split(" OR ").map(ruby_string).collect();
    if ids.len() > 1 { format!("license any_of: [{}]", ids.join(", ")) } else { format!("license {}", ruby_string(spdx)) }
}

/// `text` as a double-quoted Ruby string: no quote ends it early and nothing in it is interpolated (`#{`, `#$`, `#@`).
/// A lone `#` stays as it is, since `brew style` refuses an escape that isn't needed.
pub(crate) fn ruby_string(text: &str) -> String {
    let mut out = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '"' | '\\') || (c == '#' && matches!(chars.peek(), Some('{' | '$' | '@'))) {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_workspaces_license_wins() {
        assert_eq!(spdx("[package]\nlicense = 'MIT'").unwrap(), "MIT");
        let root = "[workspace.package]\nlicense = 'Apache-2.0'\n[package]\nlicense = 'MIT'";
        assert_eq!(spdx(root).unwrap(), "Apache-2.0");
        assert_eq!(spdx("[workspace.package]\nlicense = 'MIT OR Apache-2.0'").unwrap(), "MIT OR Apache-2.0");
        for bad in ["", "[package]\nname = 'a'", "[package]\nlicense = 3", "[package]\nlicense = ''", "not toml"] {
            assert!(spdx(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_brew_line_is_one_license_or_a_choice() {
        assert_eq!(brew_line("FSL-1.1-ALv2"), "license \"FSL-1.1-ALv2\"");
        assert_eq!(brew_line("MIT OR Apache-2.0"), "license any_of: [\"MIT\", \"Apache-2.0\"]");
        assert_eq!(brew_line("MIT OR Apache-2.0 OR BSD-3-Clause"), "license any_of: [\"MIT\", \"Apache-2.0\", \"BSD-3-Clause\"]");
    }
    #[test]
    fn no_text_leaves_its_ruby_string() {
        for (text, want) in [
            ("plain # 'text'", r#""plain # 'text'""#),
            (r#"a"; system("id"); ""#, r#""a\"; system(\"id\"); \"""#),
            ("#{x} #$x #@x ##{x}", r#""\#{x} \#$x \#@x #\#{x}""#),
            (r"end\", r#""end\\""#),
            (r"\#{x}", r#""\\\#{x}""#),
        ] {
            assert_eq!(ruby_string(text), want, "{text}");
        }
        assert_eq!(brew_line("MIT\" if x #"), "license \"MIT\\\" if x #\"");
        assert_eq!(brew_line("MIT OR #{x}"), "license any_of: [\"MIT\", \"\\#{x}\"]");
    }
}
