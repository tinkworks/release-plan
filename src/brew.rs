//! The Homebrew formula a release renders from its checksums, as `brew style` and `brew audit --strict` want it, for
//! every way a tinkworks release names its archives. No network: pushing it to a tap stays the workflow's. No files.

use std::collections::BTreeMap;

use semver::Version;

use crate::license::ruby_string;
use crate::{Error, TagFormat};

/// A formula's inputs.
#[derive(Clone, Copy, Debug)]
pub struct Formula<'a> {
    /// The released version, `0.4.0`.
    pub version: &'a str,
    /// The archive label when it differs from the version, `0.4.0-dev.20261217.abc1234`; the version otherwise.
    pub label: Option<&'a str>,
    /// The repository, `owner/name`.
    pub repo: &'a str,
    /// One line about the tool, for `desc`.
    pub desc: &'a str,
    /// The formula's homepage, usually the repository's URL.
    pub homepage: &'a str,
    /// The class name, `RustBuild`; [`class_name`] makes it from a repository's.
    pub class: &'a str,
    /// The binary the formula installs, `rb`.
    pub binary: &'a str,
    /// The formula's license line ([`crate::license::brew_line`]).
    pub license: &'a str,
}

/// The class Homebrew looks for in the formula named after a repository, `rust-build` being `RustBuild`. It is what
/// Homebrew's `Formulary.class_s` gives: capitals become small first, so `AcmeTools` is `Acmetools`.
///
/// Not every name gives one that Ruby takes, `acme-` being `Acme-`; [`render`] refuses such a class.
pub fn class_name(repo: &str) -> String {
    let name = repo.rsplit('/').next().unwrap_or(repo).to_ascii_lowercase();
    let mut class = String::with_capacity(name.len() + 1);
    let mut chars = name.chars().peekable();
    class.extend(chars.next_if(char::is_ascii_alphanumeric).map(|first| first.to_ascii_uppercase()));
    while let Some(c) = chars.next() {
        // A separator goes only together with the letter or digit after it: the first of two stays, and one at the end.
        let next = if matches!(c, '-' | '_' | '.') { chars.next_if(char::is_ascii_alphanumeric) } else { None };
        class.push(match (c, next) {
            (_, Some(next)) => next.to_ascii_uppercase(),
            ('+', None) => 'x',
            (c, None) => c,
        });
    }
    // `openssl@3` is `OpensslAT3`; only the first such `@` is replaced.
    if let Some(before) = class.as_bytes().windows(3).position(|w| w[1] == b'@' && w[2].is_ascii_digit()) {
        class.replace_range(before + 1..before + 2, "AT");
    }
    class
}

/// Whether Ruby takes `class` as a class's name, by the rule of `brew create`. `BEGIN` and `END` are Ruby's own words.
fn is_ruby_class(class: &str) -> bool {
    class.starts_with(|c: char| c.is_ascii_uppercase())
        && class.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !matches!(class, "BEGIN" | "END")
}

/// The SHA-256 `sums` (a `SHA256SUMS` file: `<sha>  <file>` a line) gives `file`.
///
/// # Errors
///
/// When no line names it.
pub fn sha_for(sums: &str, file: &str) -> Result<String, Error> {
    for line in sums.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(sha), Some(name)) = (fields.next(), fields.next())
            && name.trim_start_matches('*') == file
            && fields.next().is_none()
        {
            return Ok(sha.to_owned());
        }
    }
    Err(Error(format!("no checksum for {file}")))
}

/// The checksums a release's files give, from one checksum file or several, which must agree.
#[derive(Clone, Debug, Default)]
pub struct Sums {
    /// By file name: the SHA-256, and the checksum file that gave it.
    files: BTreeMap<String, (String, String)>,
}

impl Sums {
    /// Adds a checksum file's lines, `<sha>  <file>` or `<sha> *<file>` as `sha256sum` and `shasum` write them;
    /// `source` names it in an error.
    ///
    /// # Errors
    ///
    /// When there is no line, one isn't a checksum, `text` names a file twice, or an earlier source gave a file another
    /// checksum.
    pub fn add(&mut self, source: &str, text: &str) -> Result<(), Error> {
        let mut here = BTreeMap::new();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let (sha, file) = line
                .split_once(' ')
                .and_then(|(sha, rest)| Some((sha, rest.strip_prefix([' ', '*'])?)))
                .filter(|(sha, file)| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()) && !file.is_empty())
                .ok_or_else(|| Error(format!("{source}: not a line of SHA-256 checksums: {line:?}")))?;
            let sha = sha.to_ascii_lowercase();
            if let Some((other, from)) = self.files.get(file)
                && *other != sha
            {
                return Err(Error(format!("{file}: {source} says {sha}, {from} says {other}")));
            }
            if here.insert(file.to_owned(), (sha, source.to_owned())).is_some() {
                return Err(Error(format!("{source} names {file} twice")));
            }
        }
        if here.is_empty() {
            return Err(Error(format!("{source} has no checksum")));
        }
        for (file, found) in here {
            self.files.entry(file).or_insert(found);
        }
        Ok(())
    }

    /// Adds `<file>.sha256`, the checksum file of one archive.
    ///
    /// # Errors
    ///
    /// As [`Sums::add`], and when it names anything but `file`.
    pub fn add_one(&mut self, source: &str, file: &str, text: &str) -> Result<(), Error> {
        let mut one = Self::default();
        one.add(source, text)?;
        if let Some(other) = one.files.keys().find(|name| *name != file) {
            return Err(Error(format!("{source} names {other:?}, not {file}")));
        }
        self.add(source, text)
    }

    /// The SHA-256 of `file`, in lower case.
    pub fn get(&self, file: &str) -> Option<&str> {
        self.files.get(file).map(|(sha, _)| sha.as_str())
    }
}

/// An archive the formula installs from.
#[derive(Clone, Debug)]
struct Archive {
    /// Its name in the checksums, with the label.
    file: String,
    /// Its name in the release, with the version.
    released: String,
    sha: String,
}

/// The archives a formula installs from, one for each system.
#[derive(Clone, Debug)]
pub struct Archives {
    mac_arm: Archive,
    mac_intel: Option<Archive>,
    linux_arm: Archive,
    linux_intel: Archive,
}

/// The names the tinkworks releases give an archive: erk's, pgmig's and ci-setup's.
fn names(binary: &str, label: &str, target: &str) -> [String; 3] {
    [
        format!("{binary}-{label}-{target}.tar.gz"),
        format!("{binary}-v{label}-{target}.tar.gz"),
        format!("{binary}-{target}-v{label}.tar.gz"),
    ]
}

const MAC_ARM: &str = "aarch64-apple-darwin";
const MAC_INTEL: &str = "x86_64-apple-darwin";
/// Each Linux's targets, the one to take first. A musl build is static; a glibc one needs that glibc or a newer one.
const LINUX_ARM: [&str; 2] = ["aarch64-unknown-linux-musl", "aarch64-unknown-linux-gnu"];
const LINUX_INTEL: [&str; 2] = ["x86_64-unknown-linux-musl", "x86_64-unknown-linux-gnu"];

impl Archives {
    /// Finds the release's archives by the names `sums` has: for Linux the musl one, or else the glibc one. Without
    /// `intel_mac` the formula is for Apple silicon only.
    ///
    /// # Errors
    ///
    /// When a system has no archive or two that differ only in how they are named, or there is one for Intel Macs
    /// without `intel_mac`.
    pub fn find(f: &Formula<'_>, sums: &Sums, intel_mac: bool) -> Result<Self, Error> {
        let label = f.label.unwrap_or(f.version);
        let one = |target: &str| -> Result<Option<Archive>, Error> {
            let mut found = names(f.binary, label, target)
                .into_iter()
                .zip(names(f.binary, f.version, target))
                .filter_map(|(file, released)| sums.get(&file).map(|sha| Archive { sha: sha.to_owned(), file, released }));
            match (found.next(), found.next()) {
                (Some(a), Some(b)) => Err(Error(format!("two archives for {target}: {} and {}", a.file, b.file))),
                (first, _) => Ok(first),
            }
        };
        let need = |targets: &[&str]| -> Result<Archive, Error> {
            // Every target is looked up, so that two names for the one not taken are refused too.
            let found: Vec<Option<Archive>> = targets.iter().map(|target| one(target)).collect::<Result<_, _>>()?;
            found.into_iter().flatten().next().ok_or_else(|| {
                let wanted: Vec<String> = targets.iter().flat_map(|target| names(f.binary, label, target)).collect();
                Error(format!("no checksum for {}", wanted.join(" or ")))
            })
        };
        let mac_intel = match (intel_mac, one(MAC_INTEL)?) {
            (true, None) => {
                let wanted = names(f.binary, label, MAC_INTEL).join(" or ");
                return Err(Error(format!("no checksum for {wanted}: pass --no-intel-mac if the release has none on purpose")));
            }
            (false, Some(archive)) => {
                return Err(Error(format!("the release has {} for Intel Macs: drop --no-intel-mac", archive.file)));
            }
            (_, found) => found,
        };
        Ok(Self { mac_arm: need(&[MAC_ARM])?, mac_intel, linux_arm: need(&LINUX_ARM)?, linux_intel: need(&LINUX_INTEL)? })
    }

    /// Each archive's name in the checksums, and its SHA-256.
    pub fn files(&self) -> impl Iterator<Item = (&str, &str)> {
        [Some(&self.mac_arm), self.mac_intel.as_ref(), Some(&self.linux_arm), Some(&self.linux_intel)]
            .into_iter()
            .flatten()
            .map(|archive| (archive.file.as_str(), archive.sha.as_str()))
    }

    /// Whether `file` has the name of an archive that [`Archives::find`] looks for.
    pub fn is_candidate(f: &Formula<'_>, file: &str) -> bool {
        let label = f.label.unwrap_or(f.version);
        [MAC_ARM, MAC_INTEL]
            .iter()
            .chain(&LINUX_ARM)
            .chain(&LINUX_INTEL)
            .any(|target| names(f.binary, label, target).iter().any(|n| n == file))
    }
}

/// Whether Homebrew finds `file` in an unpacked archive with these entries: at the top, or in the one directory that
/// holds everything, which Homebrew enters.
pub fn holds(entries: &[String], file: &str) -> bool {
    let entries: Vec<&str> = entries.iter().map(|e| e.strip_prefix("./").unwrap_or(e)).filter(|e| !e.is_empty()).collect();
    let top = entries.first().and_then(|e| e.split_once('/')).map(|(dir, _)| format!("{dir}/"));
    match top.filter(|dir| entries.iter().all(|e| e.starts_with(dir.as_str()))) {
        Some(dir) => entries.iter().any(|e| e.strip_prefix(dir.as_str()) == Some(file)),
        None => entries.contains(&file),
    }
}

/// The formula with the checksums of one `SHA256SUMS`, for a release with archives for Intel Macs and a README.md in
/// each archive; [`render`] does the others.
///
/// # Errors
///
/// As [`Sums::add`], [`Archives::find`] and [`render`].
pub fn formula(f: &Formula<'_>, sums: &str) -> Result<String, Error> {
    let mut all = Sums::default();
    all.add("the checksums", sums)?;
    render(f, &Archives::find(f, &all, true)?, true)
}

/// The formula, in the order `brew style` wants. `readme` installs the archives' README.md.
///
/// # Errors
///
/// When a field of `f` isn't what it says, or can't stand in Ruby source as it is, or `brew style` would refuse the
/// description.
pub fn render(f: &Formula<'_>, archives: &Archives, readme: bool) -> Result<String, Error> {
    render_with(f, archives, readme, &TagFormat::default())
}

/// [`render`], the release's download URLs under its tag named as `format` says.
///
/// # Errors
///
/// As [`render`].
pub fn render_with(f: &Formula<'_>, archives: &Archives, readme: bool, format: &TagFormat) -> Result<String, Error> {
    check(f)?;
    let version = Version::parse(f.version).map_err(|e| Error(format!("the version {:?}: {e}", f.version)))?;
    let tag = format.name(&version);
    if !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._+@/".contains(&b)) {
        return Err(Error(format!("the tag `{}` can't stand in a download URL as it is", tag.escape_debug())));
    }
    let base = format!("https://github.com/{}/releases/download/{tag}", f.repo);
    let source =
        |archive: &Archive, indent: &str| format!("{indent}url \"{base}/{}\"\n{indent}sha256 \"{}\"\n", archive.released, archive.sha);
    // Homebrew reads a release's version from the URL and calls a line for it redundant; a prerelease's it can misread.
    let version_line =
        if version.pre.is_empty() && version.build.is_empty() { String::new() } else { format!("  version \"{version}\"\n") };
    let on = |arch: &str, archive: &Archive| format!("    on_{arch} do\n{}    end\n", source(archive, "      "));
    // With one archive for Macs, it is the formula's own, and Intel Macs are told that they aren't supported.
    let (stable, mac) = if let Some(intel) = &archives.mac_intel {
        (version_line, on("arm", &archives.mac_arm) + &on("intel", intel))
    } else {
        let own = source(&archives.mac_arm, "  ").replacen("  sha256", &format!("{version_line}  sha256"), 1);
        (own, "    depends_on arch: :arm64\n".to_owned())
    };
    let linux = on("arm", &archives.linux_arm) + &on("intel", &archives.linux_intel);
    let doc = if readme { "    doc.install \"README.md\"\n" } else { "" };
    Ok(format!(
        r##"class {class} < Formula
  desc {desc}
  homepage {homepage}
{stable}  {license}

  livecheck do
    url :stable
    strategy :github_latest
  end

  on_macos do
{mac}  end

  on_linux do
{linux}  end

  def install
    bin.install "{bin}"
{doc}  end

  test do
    assert_match "{bin} #{{version}}", shell_output("#{{bin}}/{bin} --version")
  end
end
"##,
        class = f.class,
        desc = ruby_string(f.desc),
        homepage = ruby_string(f.homepage),
        license = f.license,
        bin = f.binary,
    ))
}

/// Refuses fields that aren't what they say. The names go into the source, and the binary's into a shell command, as
/// they are, so only plain ones pass.
fn check(f: &Formula<'_>) -> Result<(), Error> {
    let plain = |name: &str| {
        name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !f.repo.split_once('/').is_some_and(|(owner, name)| plain(owner) && plain(name)) {
        return Err(Error(format!("the repository {:?} isn't owner/name", f.repo)));
    }
    if !plain(f.binary) {
        return Err(Error(format!("the binary {:?} isn't a plain name", f.binary)));
    }
    if !is_ruby_class(f.class) {
        let name = f.repo.rsplit('/').next().unwrap_or(f.repo);
        return Err(Error(if f.class == class_name(name) {
            format!(
                "Homebrew can't load a formula named {name:?}: it looks for the class {:?}, which isn't a Ruby class name. \
                 Give the formula another name, and --class the class for it",
                f.class
            )
        } else {
            format!("the class {:?} isn't a Ruby class name", f.class)
        }));
    }
    if !(f.homepage.starts_with("https://") || f.homepage.starts_with("http://")) || !f.homepage.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error(format!("the homepage {:?} isn't a URL", f.homepage)));
    }
    if !license_line(f.license) {
        return Err(Error(format!("can't write this license as Homebrew does, only one SPDX id or a choice (OR) of ids: {}", f.license)));
    }
    desc_problem(f.desc, f.repo).map_or(Ok(()), |problem| Err(Error(format!("the description {:?} {problem}", f.desc))))
}

/// Whether `line` is one that [`crate::license::brew_line`] writes for one SPDX id or a choice of ids.
fn license_line(line: &str) -> bool {
    let id = |quoted: &str| {
        quoted
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'+')))
    };
    line.strip_prefix("license ").is_some_and(|value| {
        value.strip_prefix("any_of: [").and_then(|rest| rest.strip_suffix(']')).map_or_else(|| id(value), |ids| ids.split(", ").all(id))
    })
}

/// What `brew style` refuses in a description, all but its rule against symbols such as emojis.
fn desc_problem(desc: &str, repo: &str) -> Option<&'static str> {
    let lower = desc.to_lowercase();
    let first = desc.split_whitespace().next().unwrap_or_default();
    if first.is_empty() {
        Some("is empty")
    } else if desc.contains(char::is_control) {
        Some("has a control character")
    } else if desc.trim() != desc {
        Some("starts or ends with a space")
    } else if desc.chars().count() > 80 {
        Some("is longer than 80 characters")
    } else if desc.ends_with('.') && !desc.ends_with("etc.") {
        Some("ends with a full stop")
    } else if ["a", "an", "the"].contains(&first.to_lowercase().as_str()) {
        Some("starts with an article")
    } else if desc.starts_with(|c: char| c.is_ascii_lowercase()) && !["iOS", "iPhone", "macOS"].contains(&first) {
        Some("starts with a small letter")
    } else if lower.contains("command line") || lower.contains("commandline") {
        Some("needs `command-line`, with a hyphen")
    } else if starts_with_name(&lower, repo.rsplit('/').next().unwrap_or(repo)) {
        Some("starts with the formula's name")
    } else {
        None
    }
}

/// Whether `lower` starts with `name` as a whole word, a space or hyphen allowed between any two of its letters.
fn starts_with_name(lower: &str, name: &str) -> bool {
    let mut rest = lower;
    for (i, c) in name.to_lowercase().chars().filter(|c| *c != '-').enumerate() {
        let next = if i > 0 { rest.strip_prefix([' ', '-']).unwrap_or(rest) } else { rest };
        match next.strip_prefix(c) {
            Some(after) => rest = after,
            None => return false,
        }
    }
    !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUMS: &str = "1111111111111111111111111111111111111111111111111111111111111111  rb-1.2.3-aarch64-apple-darwin.tar.gz\n\
                        2222222222222222222222222222222222222222222222222222222222222222  rb-1.2.3-x86_64-apple-darwin.tar.gz\n\
                        3333333333333333333333333333333333333333333333333333333333333333  rb-1.2.3-aarch64-unknown-linux-gnu.tar.gz\n\
                        4444444444444444444444444444444444444444444444444444444444444444  rb-1.2.3-x86_64-unknown-linux-gnu.tar.gz\n";

    /// The classes are what `Formulary.class_s` of Homebrew 7.0.22 gave on 2026-12-22.
    #[test]
    fn the_class_is_the_one_homebrew_looks_for() {
        for (repo, want) in [
            ("rust-build", "RustBuild"),
            ("tinkworks/release-plan", "ReleasePlan"),
            ("one_unit", "OneUnit"),
            ("shell.fm", "ShellFm"),
            ("acme-2go.cli", "Acme2goCli"),
            ("you/AcmeTools", "Acmetools"),
            ("you/ACME-tools", "AcmeTools"),
            ("ACME", "Acme"),
            ("a-B-c", "ABC"),
            ("7zip", "7zip"),
            ("_acme", "Acme"),
            ("acme_", "Acme_"),
            ("acme__tools", "Acme_Tools"),
            ("acme--tools", "Acme-Tools"),
            ("acme-.tools", "Acme-Tools"),
            ("acme-", "Acme-"),
            ("foo++", "Fooxx"),
            ("foo-+x", "Foo-xx"),
            ("+a", "xa"),
            ("openssl@1.1", "OpensslAT11"),
            ("a@-1", "AAT1"),
            ("a@@1", "A@AT1"),
            ("a@1@2", "AAT1@2"),
            ("a@b", "A@b"),
            ("@1", "@1"),
            ("", ""),
        ] {
            assert_eq!(class_name(repo), want, "{repo}");
        }
    }

    #[test]
    fn a_name_that_gives_no_ruby_class_is_refused() {
        let mut all = Sums::default();
        all.add("test", SUMS).unwrap();
        let archives = Archives::find(&rust_build(), &all, true).unwrap();
        let try_with =
            |repo: &str, class: &str| render(&Formula { repo, class, ..rust_build() }, &archives, true).map_err(|e| e.to_string());
        for name in ["acme--tools", "acme-", "acme.", "7zip", "b-e-g-i-n", "E-n-d"] {
            let repo = format!("you/{name}");
            let error = try_with(&repo, &class_name(&repo)).unwrap_err();
            assert!(error.contains(&format!("{name:?}")) && error.contains(&format!("{:?}", class_name(name))), "{error}");
            assert!(error.contains("--class"), "{error}");
            // The formula can have another name than the repository.
            assert!(try_with(&repo, "Acme").unwrap().starts_with("class Acme < Formula\n"), "{name}");
        }
        for name in ["acme__tools", "acme_", "begin", "end", "AcmeTools"] {
            let class = class_name(name);
            let got = try_with(&format!("you/{name}"), &class).unwrap();
            assert!(got.starts_with(&format!("class {class} < Formula\n")), "{got}");
        }
        assert_eq!(try_with("you/acme", "END").unwrap_err(), "the class \"END\" isn't a Ruby class name");
    }

    #[test]
    fn the_checksum_is_the_files_own() {
        assert_eq!(sha_for(SUMS, "rb-1.2.3-x86_64-apple-darwin.tar.gz").unwrap(), "2".repeat(64));
        assert_eq!(sha_for("11  *starred.tar.gz\n", "starred.tar.gz").unwrap(), "11", "binary-mode marker");
        assert!(sha_for(SUMS, "rb-9.9.9-x86_64-apple-darwin.tar.gz").is_err());
        assert!(sha_for("11  a.tar.gz extra\n", "a.tar.gz").is_err(), "not a two-field line");
    }

    fn rust_build() -> Formula<'static> {
        Formula {
            version: "1.2.3",
            label: None,
            repo: "tinkworks/rust-build",
            desc: "HTTP server (rb)",
            homepage: "https://github.com/tinkworks/rust-build",
            class: "RustBuild",
            binary: "rb",
            license: "license \"MIT\"",
        }
    }

    /// Checksums for these files: the first's is all 1, the second's all 2.
    fn sums(files: &[&str]) -> Sums {
        let mut sums = Sums::default();
        for (i, file) in files.iter().enumerate() {
            sums.add("test", &format!("{}  {file}\n", (i + 1).to_string().repeat(64))).unwrap();
        }
        sums
    }

    fn url(file: &str) -> String {
        format!("url \"https://github.com/tinkworks/rust-build/releases/download/v1.2.3/{file}\"")
    }

    #[test]
    fn the_urls_are_under_the_tag_in_its_format() {
        let f = rust_build();
        let mut all = Sums::default();
        all.add("test", SUMS).unwrap();
        let archives = Archives::find(&f, &all, true).unwrap();
        let default = render(&f, &archives, true).unwrap();
        assert_eq!(render_with(&f, &archives, true, &TagFormat::default()).unwrap(), default);
        assert!(default.contains("/releases/download/v1.2.3/rb-1.2.3-"), "{default}");
        for (format, dir) in [("{version}", "/download/1.2.3/"), ("v/{version}", "/download/v/1.2.3/")] {
            let got = render_with(&f, &archives, true, &TagFormat::parse(format).unwrap()).unwrap();
            assert_eq!(got.matches(dir).count(), 4, "{format}: {got}");
        }
        for format in ["a\"b{version}", "#$0{version}", "a%2f{version}", "x#{version}"] {
            assert!(render_with(&f, &archives, true, &TagFormat::parse(format).unwrap()).is_err(), "{format}");
        }
    }

    /// Byte for byte the order and shape the tap's formulas have, with no `version` line and `livecheck` first.
    #[test]
    fn the_formula_names_the_release_and_its_archives() {
        let f = rust_build();
        let system =
            |target: &str, digit: &str| format!("{}\n      sha256 \"{}\"", url(&format!("rb-1.2.3-{target}.tar.gz")), digit.repeat(64));
        let want = format!(
            r##"class RustBuild < Formula
  desc "HTTP server (rb)"
  homepage "https://github.com/tinkworks/rust-build"
  license "MIT"

  livecheck do
    url :stable
    strategy :github_latest
  end

  on_macos do
    on_arm do
      {}
    end
    on_intel do
      {}
    end
  end

  on_linux do
    on_arm do
      {}
    end
    on_intel do
      {}
    end
  end

  def install
    bin.install "rb"
    doc.install "README.md"
  end

  test do
    assert_match "rb #{{version}}", shell_output("#{{bin}}/rb --version")
  end
end
"##,
            system("aarch64-apple-darwin", "1"),
            system("x86_64-apple-darwin", "2"),
            system("aarch64-unknown-linux-gnu", "3"),
            system("x86_64-unknown-linux-gnu", "4"),
        );
        assert_eq!(formula(&f, SUMS).unwrap(), want);
        // A dev label reads the dev archives, while the URLs stay the release's.
        let dev = Formula { label: Some("1.2.3-dev.20261217.abc1234"), ..f };
        let dev_sums = SUMS.replace("rb-1.2.3-", "rb-1.2.3-dev.20261217.abc1234-");
        assert_eq!(formula(&dev, &dev_sums).unwrap(), want);
        assert!(formula(&f, &SUMS.replace("rb-1.2.3-x86_64-unknown-linux-gnu", "rb-1.2.3-x86_64-unknown-linux-gnua")).is_err());
    }

    #[test]
    fn a_release_without_intel_macs_or_readme_renders_when_told_so() {
        let f = rust_build();
        let files = [
            "rb-aarch64-apple-darwin-v1.2.3.tar.gz",
            "rb-aarch64-unknown-linux-musl-v1.2.3.tar.gz",
            "rb-x86_64-unknown-linux-musl-v1.2.3.tar.gz",
        ];
        let error = Archives::find(&f, &sums(&files), true).unwrap_err().to_string();
        assert!(error.contains("--no-intel-mac"), "{error}");
        let archives = Archives::find(&f, &sums(&files), false).unwrap();
        assert_eq!(archives.files().map(|(file, _)| file).collect::<Vec<_>>(), files);
        let got = render(&f, &archives, false).unwrap();
        let head = format!(
            "  homepage \"https://github.com/tinkworks/rust-build\"\n  {}\n  sha256 \"{}\"\n  license \"MIT\"\n\n  livecheck do",
            url(files[0]),
            "1".repeat(64)
        );
        assert!(got.contains(&head) && got.contains("  on_macos do\n    depends_on arch: :arm64\n  end\n"), "{got}");
        assert!(
            got.contains(&url(files[1])) && got.contains(&url(files[2])) && !got.contains("README") && !got.contains("version \""),
            "{got}"
        );
        // Told that there is none while there is one: whoever wrote the flag doesn't know the release.
        assert!(Archives::find(&f, &sums(&["rb-1.2.3-x86_64-apple-darwin.tar.gz"]), false).is_err());
        // A prerelease keeps its version line, above the checksum, where Homebrew wants it.
        let pre = Formula { version: "1.2.3-rc.1", label: Some("1.2.3"), ..f };
        let got = render(&pre, &Archives::find(&pre, &sums(&files), false).unwrap(), false).unwrap();
        assert!(got.contains("v1.2.3-rc.1.tar.gz\"\n  version \"1.2.3-rc.1\"\n  sha256 \""), "{got}");
    }

    #[test]
    fn linux_takes_musl_and_a_missing_or_doubled_archive_is_refused() {
        let f = rust_build();
        let find = |files: &[&str]| {
            Archives::find(&f, &sums(files), true)
                .map(|a| a.files().map(|(file, _)| file.to_owned()).collect::<Vec<_>>())
                .map_err(|e| e.to_string())
        };
        let mac = ["rb-v1.2.3-aarch64-apple-darwin.tar.gz", "rb-v1.2.3-x86_64-apple-darwin.tar.gz"];
        let gnu = ["rb-v1.2.3-aarch64-unknown-linux-gnu.tar.gz", "rb-v1.2.3-x86_64-unknown-linux-gnu.tar.gz"];
        let musl = ["rb-v1.2.3-aarch64-unknown-linux-musl.tar.gz", "rb-v1.2.3-x86_64-unknown-linux-musl.tar.gz"];
        assert_eq!(find(&[mac, gnu, musl].concat()).unwrap(), [mac, musl].concat());
        assert_eq!(find(&[mac, gnu].concat()).unwrap(), [mac, gnu].concat());
        for i in 0..4 {
            let mut files = [mac, musl].concat();
            let gone = files.remove(i);
            let error = find(&files).unwrap_err();
            assert!(error.contains(gone), "{gone}: {error}");
        }
        // Two names for one target, also for the glibc archive that isn't taken.
        for twin in [
            "rb-1.2.3-aarch64-apple-darwin.tar.gz",
            "rb-x86_64-unknown-linux-musl-v1.2.3.tar.gz",
            "rb-1.2.3-x86_64-unknown-linux-gnu.tar.gz",
        ] {
            let error = find(&[&[mac, gnu, musl].concat()[..], &[twin]].concat()).unwrap_err();
            assert!(error.contains("two archives") && error.contains(twin), "{error}");
        }
        assert!(Archives::is_candidate(&f, gnu[0]) && !Archives::is_candidate(&f, "rb-v1.2.4-aarch64-unknown-linux-gnu.tar.gz"));
    }

    #[test]
    fn checksum_files_must_be_whole_and_agree() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let mut sums = Sums::default();
        sums.add("SHA256SUMS", &format!("{}  x.tar.gz\r\n{b} *y.zip\n\n", "A".repeat(64))).unwrap();
        assert_eq!((sums.get("x.tar.gz"), sums.get("y.zip"), sums.get("z")), (Some(a.as_str()), Some(b.as_str()), None));
        sums.add_one("x.tar.gz.sha256", "x.tar.gz", &format!("{a}  x.tar.gz\n")).unwrap();
        let error = sums.add_one("x.tar.gz.sha256", "x.tar.gz", &format!("{b}  x.tar.gz\n")).unwrap_err().to_string();
        assert!(error.contains("SHA256SUMS") && error.contains("x.tar.gz.sha256") && error.contains(&a) && error.contains(&b), "{error}");
        assert!(sums.add_one("x.tar.gz.sha256", "x.tar.gz", &format!("{a}  other.tar.gz\n")).is_err(), "another file's checksum");
        for bad in [
            String::new(),
            "\n".into(),
            format!("{a}  z\n{a}  z\n"),
            format!("{a}\n"),
            format!("{a} z\n"),
            format!("{}  z\n", &a[1..]),
            format!("{}g  z\n", &a[1..]),
            format!("{a}  z\n<html>\n"),
        ] {
            assert!(sums.add("bad", &bad).is_err(), "{bad:?}");
        }
        assert_eq!(sums.get("z"), None, "a refused file adds nothing");
    }

    #[test]
    fn no_field_can_become_code() {
        let archives = Archives::find(
            &rust_build(),
            &{
                let mut all = Sums::default();
                all.add("test", SUMS).unwrap();
                all
            },
            true,
        )
        .unwrap();
        let try_with = |f: Formula<'_>| render(&f, &archives, true);
        // Free text is quoted.
        let got = try_with(Formula { desc: r##"Say "#{`id`}" \"##, homepage: "https://x.test/#{exit}\"", ..rust_build() }).unwrap();
        assert!(got.contains("  desc \"Say \\\"\\#{`id`}\\\" \\\\\"\n"), "{got}");
        assert!(got.contains("  homepage \"https://x.test/\\#{exit}\\\"\"\n"), "{got}");
        // Names are plain, or refused.
        let ok = rust_build;
        for f in [
            Formula { repo: "tinkworks", ..ok() },
            Formula { repo: "tinkworks/a/b", ..ok() },
            Formula { repo: "tinkworks/#{x}", ..ok() },
            Formula { binary: "rb; id", ..ok() },
            Formula { binary: "-rb", ..ok() },
            Formula { binary: "", ..ok() },
            Formula { class: "Rust\nexit", ..ok() },
            Formula { class: "3d", ..ok() },
            Formula { class: "", ..ok() },
            Formula { homepage: "https://x.test/\n", ..ok() },
            Formula { homepage: "x.test", ..ok() },
            Formula { version: "1.2", ..ok() },
            Formula { version: "1.2.3\"", ..ok() },
            Formula { license: "exit", ..ok() },
            Formula { license: "license \"MIT\"\nexit", ..ok() },
            Formula { license: "license \"MIT AND Apache-2.0\"", ..ok() },
            Formula { license: "license any_of: [\"MIT\", exit]", ..ok() },
            Formula { license: "license \"\"", ..ok() },
            Formula { desc: "Say\nexit", ..ok() },
        ] {
            assert!(try_with(f).is_err(), "{f:?}");
        }
        assert!(try_with(Formula { license: "license any_of: [\"MIT\", \"Apache-2.0\"]", ..ok() }).is_ok());
    }

    #[test]
    fn the_description_is_one_that_brew_style_takes() {
        let long = "x".repeat(80).replacen('x', "X", 1);
        for good in ["Postgres schema migrations", "Ones, twos etc.", "macOS tool", "Another command-line tool", "RBs", "3 checks", &long] {
            assert_eq!(desc_problem(good, "o/rb"), None, "{good}");
        }
        let longer = format!("{long}x");
        for bad in [
            "",
            " ",
            " Tool",
            "Tool ",
            "A tool",
            "the tool",
            "tool",
            "Tool.",
            "Command line tool",
            "Commandline tool",
            "Rb runs",
            "R-b: runs",
            "To\u{7}ol",
            &longer,
        ] {
            assert!(desc_problem(bad, "o/rb").is_some(), "{bad:?}");
        }
        assert!(desc_problem("Rust Build tool", "o/rust-build").is_some());
    }

    #[test]
    fn an_archive_holds_what_homebrew_would_find() {
        let entries = |list: &[&str]| list.iter().map(|e| (*e).to_owned()).collect::<Vec<_>>();
        assert!(holds(&entries(&["rb"]), "rb") && holds(&entries(&["./", "./rb"]), "rb"));
        assert!(holds(&entries(&["rb-1/", "rb-1/README.md", "rb-1/rb"]), "rb"));
        assert!(!holds(&entries(&["rb-1/", "rb-1/bin/rb"]), "rb"), "deeper than Homebrew goes");
        assert!(!holds(&entries(&["rb-1/rb", "README.md"]), "rb"), "Homebrew enters a directory only when it is alone");
        assert!(!holds(&entries(&["rb/", "rb/x"]), "rb") && !holds(&[], "rb"));
    }
}
