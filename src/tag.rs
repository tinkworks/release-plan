//! How release tags are named: a format such as `v{version}`, the default, `{version}` or `v/{version}`. No git.
//!
//! A tag in the format names a version only when the text in place of `{version}` is one, written as semver writes
//! it: `v01.2.3` and `vnext` aren't in `v{version}`. Tags named otherwise are never read as releases, so a format that
//! doesn't fit the repository would make every released version look new. [`TagFormat::newest`] and
//! [`TagFormat::tagged`] refuse that: there are tags, and none is in the format.

use std::fmt;
use std::str::FromStr;

use semver::Version;

use crate::Error;

/// The placeholder a format holds once.
const PLACEHOLDER: &str = "{version}";

/// How release tags are named: the text before `{version}` and the text after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagFormat {
    prefix: String,
    suffix: String,
}

impl Default for TagFormat {
    /// `v{version}`.
    fn default() -> Self {
        TagFormat { prefix: "v".into(), suffix: String::new() }
    }
}

impl TagFormat {
    /// Reads a format: `{version}` exactly once, no other `{` or `}`, and a tag name git accepts for every version.
    ///
    /// # Errors
    ///
    /// When `{version}` is missing or there twice, another brace is in it, or git would refuse the tags it makes (a
    /// space, `~ ^ : ? * [ \`, `..`, `@{`, a control character, a part that starts with `.` or ends with `.lock`, a
    /// leading, trailing or doubled `/`, a trailing `.`), or a tag would start with `-` and read as an option.
    pub fn parse(text: &str) -> Result<TagFormat, Error> {
        let bad = |why: &str| Error(format!("the tag format `{}` {why}", text.escape_debug()));
        let Some((prefix, suffix)) = text.split_once(PLACEHOLDER) else {
            return Err(bad("has no `{version}`, where the version goes"));
        };
        if suffix.contains(PLACEHOLDER) {
            return Err(bad("has `{version}` more than once"));
        }
        if prefix.contains(['{', '}']) || suffix.contains(['{', '}']) {
            return Err(bad("has a brace that isn't `{version}`"));
        }
        let format = TagFormat { prefix: prefix.into(), suffix: suffix.into() };
        // The version adds only digits, letters, `.`, `-` and `+`, so these two show every way it can meet the rest.
        for sample in ["0.0.0", "0.0.0-rc.1+build.1"] {
            let name = format.name(&Version::parse(sample).map_err(|e| Error(e.to_string()))?);
            if let Some(why) = refused(&name) {
                return Err(bad(&format!("makes tags git refuses, such as `{}`: {why}", name.escape_debug())));
            }
        }
        Ok(format)
    }

    /// The tag of `version`.
    pub fn name(&self, version: &Version) -> String {
        format!("{}{version}{}", self.prefix, self.suffix)
    }

    /// The version `tag` names, `None` when it isn't in this format.
    pub fn version(&self, tag: &str) -> Option<Version> {
        let version = Version::parse(self.inner(tag)?).ok()?;
        (self.name(&version) == tag).then_some(version)
    }

    /// The text in place of `{version}`, whether or not it is a version: `None` without the format's prefix and suffix.
    pub fn inner<'t>(&self, tag: &'t str) -> Option<&'t str> {
        tag.strip_prefix(self.prefix.as_str())?.strip_suffix(self.suffix.as_str()).filter(|inner| !inner.is_empty())
    }

    /// The text before `{version}`: every tag in the format starts with it.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// A glob every tag in the format matches, for `git describe --match` or a deployment rule: `{version}` is `*`.
    /// Git refuses `*`, `?`, `[` and `\` in a tag, so the rest matches only itself.
    pub fn glob(&self) -> String {
        format!("{}*{}", self.prefix, self.suffix)
    }

    /// How a tag in the format looks, `vX.Y.Z` for `v{version}`: for a message.
    pub fn shape(&self) -> String {
        format!("{}X.Y.Z{}", self.prefix, self.suffix)
    }

    /// The highest version among `tags`, every tag's name, that has a tag in the format; `None` when there is no tag.
    ///
    /// # Errors
    ///
    /// When there are tags and none is in the format.
    pub fn newest<'a>(&self, tags: impl IntoIterator<Item = &'a str>) -> Result<Option<Version>, Error> {
        let mut seen = Vec::new();
        let mut newest = None;
        for tag in tags {
            match self.version(tag) {
                Some(version) => newest = newest.max(Some(version)),
                None if seen.len() < 3 => seen.push(tag),
                None => {}
            }
        }
        if newest.is_none() && !seen.is_empty() {
            let seen: Vec<String> = seen.iter().map(|t| format!("`{}`", t.escape_debug())).collect();
            return Err(Error(format!(
                "there are tags, such as {}, but none is named `{self}` ({}): is the tag format right?",
                seen.join(", "),
                self.shape()
            )));
        }
        Ok(newest)
    }

    /// Whether `version` has its tag among `tags`, every tag's name.
    ///
    /// # Errors
    ///
    /// When there are tags and none is in the format, or when the version's tag isn't there but a tag named
    /// `X.Y.Z` or `vX.Y.Z` is: that version may be out under another format, and releasing it again can't be undone.
    pub fn tagged<'a>(&self, version: &Version, tags: impl IntoIterator<Item = &'a str> + Clone) -> Result<bool, Error> {
        self.newest(tags.clone())?;
        let name = self.name(version);
        let mut other = None;
        for tag in tags {
            if tag == name {
                return Ok(true);
            }
            if self.lookalike(version, tag) {
                other = Some(tag);
            }
        }
        match other {
            Some(other) => Err(Error(format!(
                "there is no tag `{}` here, but `{}` names {version} too: was it released under another tag format?",
                name.escape_debug(),
                other.escape_debug()
            ))),
            None => Ok(false),
        }
    }

    /// Whether `tag` is `X.Y.Z` or `vX.Y.Z` for `version` without being its tag in this format.
    pub fn lookalike(&self, version: &Version, tag: &str) -> bool {
        tag != self.name(version) && (tag == version.to_string() || tag == format!("v{version}"))
    }
}

impl FromStr for TagFormat {
    type Err = Error;

    fn from_str(text: &str) -> Result<TagFormat, Error> {
        TagFormat::parse(text)
    }
}

/// The format as it is written, `v{version}`.
impl fmt::Display for TagFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{PLACEHOLDER}{}", self.prefix, self.suffix)
    }
}

/// Why git refuses `refs/tags/<name>`, as `git check-ref-format` does, and a leading `-` that a command would read as
/// an option; `None` when it doesn't.
#[expect(clippy::case_sensitive_file_extension_comparisons, reason = "git refuses a part ending in `.lock`, not `.LOCK`")]
fn refused(name: &str) -> Option<&'static str> {
    if name.starts_with('-') {
        return Some("it starts with `-`");
    }
    if name.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Some("a control character");
    }
    if let Some(c) = name.chars().find(|c| [' ', '~', '^', ':', '?', '*', '[', '\\'].contains(c)) {
        return Some(match c {
            ' ' => "a space",
            '~' => "`~`",
            '^' => "`^`",
            ':' => "`:`",
            '?' => "`?`",
            '*' => "`*`",
            '[' => "`[`",
            _ => "`\\`",
        });
    }
    if name.contains("..") {
        return Some("`..`");
    }
    if name.contains("@{") {
        return Some("`@{`");
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Some("a leading, trailing or doubled `/`");
    }
    if name.ends_with('.') {
        return Some("a trailing `.`");
    }
    if name.split('/').any(|part| part.starts_with('.')) {
        return Some("a part that starts with `.`");
    }
    if name.split('/').any(|part| part.ends_with(".lock")) {
        return Some("a part that ends with `.lock`");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn format(s: &str) -> TagFormat {
        TagFormat::parse(s).unwrap()
    }

    #[test]
    fn the_default_is_v_and_the_version() {
        assert_eq!(TagFormat::default(), format("v{version}"));
        assert_eq!(TagFormat::default().to_string(), "v{version}");
        assert_eq!(TagFormat::default().name(&v("1.2.3-rc.1")), "v1.2.3-rc.1");
        assert_eq!(TagFormat::default().shape(), "vX.Y.Z");
        assert_eq!(TagFormat::default().glob(), "v*");
    }

    #[test]
    fn a_tag_names_a_version_only_in_its_format() {
        for (fmt, tag, want) in [
            ("v{version}", "v1.1.0", Some("1.1.0")),
            ("v{version}", "1.1.0", None),
            ("v{version}", "v01.1.0", None),
            ("v{version}", "vnext", None),
            ("v{version}", "v1.1", None),
            ("v{version}", "v1.1.0-rc.1", Some("1.1.0-rc.1")),
            ("v{version}", "v1.1.0+build.5", Some("1.1.0+build.5")),
            ("{version}", "0.118.0", Some("0.118.0")),
            ("{version}", "v0.118.0", None),
            ("{version}", "latest", None),
            ("v/{version}", "v/0.23.29", Some("0.23.29")),
            ("v/{version}", "v0.23.29", None),
            ("tool-v{version}", "tool-v2.0.0", Some("2.0.0")),
            ("tool-v{version}", "other-v2.0.0", None),
            ("{version}-final", "1.0.0-rc.1-final", Some("1.0.0-rc.1")),
            ("{version}-final", "1.0.0", None),
        ] {
            assert_eq!(format(fmt).version(tag), want.map(v), "{fmt} {tag}");
        }
    }

    #[test]
    fn a_format_needs_the_version_once_and_a_name_git_accepts() {
        for ok in ["v{version}", "{version}", "v/{version}", "release-plan-v{version}", "{version}-final", "rel/v{version}/x", "é{version}"]
        {
            assert!(TagFormat::parse(ok).is_ok(), "{ok}");
        }
        for (bad, why) in [
            ("v", "has no `{version}`"),
            ("", "has no `{version}`"),
            ("v{Version}", "has no `{version}`"),
            ("{version}-{version}", "more than once"),
            ("v{version}{x}", "a brace"),
            ("v{{version}}", "a brace"),
            ("v {version}", "a space"),
            ("v~{version}", "`~`"),
            ("v^{version}", "`^`"),
            ("v:{version}", "`:`"),
            ("v?{version}", "`?`"),
            ("v*{version}", "`*`"),
            ("v[{version}", "`[`"),
            ("v\\{version}", "`\\`"),
            ("v\t{version}", "a control character"),
            ("v..{version}", "`..`"),
            ("{version}..", "`..`"),
            ("v@", "has no"),
            ("/v{version}", "`/`"),
            ("v/{version}/", "`/`"),
            ("v//{version}", "`/`"),
            ("{version}.", "a trailing `.`"),
            (".v{version}", "starts with `.`"),
            ("v/.{version}", "starts with `.`"),
            ("{version}.lock", "`.lock`"),
            ("x.lock/{version}", "`.lock`"),
            ("-{version}", "starts with `-`"),
        ] {
            let err = TagFormat::parse(bad).unwrap_err().to_string();
            assert!(err.contains(why), "{bad:?}: {err}");
        }
    }

    #[test]
    fn newest_reads_only_the_format_and_refuses_when_no_tag_is_in_it() {
        let tags = ["v1.0.0", "v1.10.0", "v1.9.0", "v1.11.0-rc.1", "vnext", "nightly"];
        assert_eq!(format("v{version}").newest(tags).unwrap(), Some(v("1.11.0-rc.1")));
        assert_eq!(format("v{version}").newest([]).unwrap(), None, "no tags at all: a first release");
        let err = format("v{version}").newest(["1.0.0", "1.1.0"]).unwrap_err().to_string();
        assert_eq!(err, "there are tags, such as `1.0.0`, `1.1.0`, but none is named `v{version}` (vX.Y.Z): is the tag format right?");
        assert!(format("{version}").newest(["vnext", "latest"]).is_err(), "tags that aren't versions only");
        // Two formats in one history: the other one's tags are not read.
        assert_eq!(format("{version}").newest(["v1.0.0", "v1.5.0", "1.6.0"]).unwrap(), Some(v("1.6.0")));
        assert_eq!(format("v{version}").newest(["v1.0.0", "v1.5.0", "1.6.0"]).unwrap(), Some(v("1.5.0")));
    }

    #[test]
    fn tagged_finds_the_name_and_refuses_another_formats_tag_for_the_version() {
        let fmt = format("{version}");
        assert!(fmt.tagged(&v("1.1.0"), ["1.0.0", "1.1.0"]).unwrap());
        assert!(!fmt.tagged(&v("1.2.0"), ["1.0.0", "1.1.0"]).unwrap());
        assert!(!fmt.tagged(&v("0.1.0"), []).unwrap(), "no tags: the first release");
        assert!(fmt.tagged(&v("1.1.0"), ["vnext"]).is_err(), "tags, none in the format");
        // 1.5.0 is out as v1.5.0, before the format changed.
        let err = fmt.tagged(&v("1.5.0"), ["v1.0.0", "v1.5.0", "1.4.0"]).unwrap_err().to_string();
        assert_eq!(err, "there is no tag `1.5.0` here, but `v1.5.0` names 1.5.0 too: was it released under another tag format?");
        assert!(TagFormat::default().tagged(&v("1.5.0"), ["v1.4.0", "1.5.0"]).is_err());
        assert!(format("v/{version}").tagged(&v("1.5.0"), ["v/1.4.0", "v1.5.0"]).is_err());
        // Another crate's tag in a monorepo is not this one's.
        assert!(!format("a-v{version}").tagged(&v("1.5.0"), ["a-v1.4.0", "b-v1.5.0"]).unwrap());
        assert!(TagFormat::default().tagged(&v("1.5.0"), ["v1.5.0", "1.5.0"]).unwrap(), "its own tag wins");
    }
}
