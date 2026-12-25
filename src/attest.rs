//! Pre-push attestations: a repository's pre-push gate signs what it checked on a commit, and a pull request's CI
//! verifies that. No files, no git: the caller lists the trees, runs the gate and reads the attestation.
//!
//! What is signed is a [`Statement`]: the commit's [`tree_key`], the checks that ran, the [`tools_hash`] and the result.
//! It is stored with its signature as the file `attestation` in the commit that `refs/attest/<commit>` names.
//!
//! A verified one means "the holder of a listed key says that these checks passed on exactly this tree", and no more.

use ring::digest::{Context, SHA256};
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};

use crate::Error;

/// The first line of a statement: the format, and its version.
const MAGIC: &str = "attest v1";

/// The tool pins the statement names: a toolchain or tool bump moves [`tools_hash`].
pub const TOOL_PINS: [&str; 2] = ["ci/tools.txt", "rust-toolchain.toml"];

/// What decides what a green means: a directory ends in `/`. The caller adds the gate and the list of signers.
const POLICY: [&str; 5] = [".github/", "ci/", "scripts/ci/", "ci-verdict.toml", "deny.toml"];

/// What decides how cargo builds and runs the checks: a `[patch]`, an alias, a target runner or a toolchain path.
const BUILD: [&str; 5] = [".cargo/", "Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml"];

/// One entry of a commit's tree, as `git ls-tree -r` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The file mode, `100644`.
    pub mode: String,
    /// The blob's id; for a submodule, its commit's.
    pub oid: String,
    /// The path from the top of the repository.
    pub path: String,
}

/// Reads `git ls-tree -r -z --full-tree`: `<mode> <type> <id>\t<path>\0` for each entry.
///
/// # Errors
///
/// When a record isn't of that shape.
pub fn parse_tree(listed: &str) -> Result<Vec<Entry>, Error> {
    let entry = |record: &str| {
        let (meta, path) = record.split_once('\t')?;
        let mut fields = meta.split(' ');
        let (Some(mode), Some(_), Some(oid), None) = (fields.next(), fields.next(), fields.next(), fields.next()) else { return None };
        let full = !mode.is_empty() && !oid.is_empty() && !path.is_empty();
        full.then(|| Entry { mode: mode.to_owned(), oid: oid.to_owned(), path: path.to_owned() })
    };
    let read = |record: &str| entry(record).ok_or_else(|| Error(format!("git ls-tree: `{}`", record.escape_debug())));
    listed.split_terminator('\0').map(read).collect()
}

/// SHA-256 over every entry's path, mode and id, whatever the order they come in: any change to the tree moves it.
pub fn tree_key(entries: &[Entry]) -> [u8; 32] {
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let fields = sorted.iter().flat_map(|e| [e.path.as_str(), &e.mode, &e.oid]);
    hash("attest key v1", fields)
}

/// SHA-256 over the ids of [`TOOL_PINS`]; one that isn't there counts as empty.
pub fn tools_hash(entries: &[Entry]) -> [u8; 32] {
    let id = |pin: &str| entries.iter().find(|e| e.path == pin).map_or("", |e| e.oid.as_str());
    hash("attest tools v1", TOOL_PINS.iter().flat_map(|pin| [*pin, id(pin)]))
}

/// Each field goes in after its length, so no two lists of fields are the same bytes.
fn hash<'a>(domain: &'a str, fields: impl Iterator<Item = &'a str>) -> [u8; 32] {
    let mut context = Context::new(&SHA256);
    for field in std::iter::once(domain).chain(fields) {
        context.update(&(field.len() as u64).to_le_bytes());
        context.update(field.as_bytes());
    }
    let mut out = [0; 32];
    out.copy_from_slice(context.finish().as_ref());
    out
}

/// What the gate signs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    /// The [`tree_key`] of the commit that the checks ran on.
    pub key: [u8; 32],
    /// The checks that ran, in that order.
    pub checks: Vec<String>,
    /// The [`tools_hash`] of that commit.
    pub tools: [u8; 32],
    /// Whether every check passed.
    pub pass: bool,
}

impl std::fmt::Display for Statement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let result = if self.pass { "pass" } else { "fail" };
        let (key, tools) = (hex(&self.key), hex(&self.tools));
        writeln!(f, "{MAGIC}\nkey {key}\nchecks {}\ntools {tools}\nresult {result}", self.checks.join(","))
    }
}

/// A statement with its signer's public key and signature. Its text has one field a line, so that a person can read it:
///
/// ```text
/// attest v1
/// key <64 hex digits>
/// checks fmt,clippy,test
/// tools <64 hex digits>
/// result pass
/// signer <64 hex digits: the Ed25519 public key>
/// signature <128 hex digits, over the lines before `signer`>
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attestation {
    /// What was signed.
    pub statement: Statement,
    /// The signer's Ed25519 public key.
    pub signer: [u8; 32],
    /// The Ed25519 signature of the statement's text.
    pub signature: [u8; 64],
}

impl std::fmt::Display for Attestation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "{}signer {}\nsignature {}", self.statement, hex(&self.signer), hex(&self.signature))
    }
}

impl std::str::FromStr for Attestation {
    type Err = Error;

    /// Reads exactly what [`Attestation`] prints: these lines in this order, and nothing else.
    fn from_str(text: &str) -> Result<Self, Error> {
        let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or_default().split('\n').collect();
        let [MAGIC, key, checks, tools, result, signer, signature] = lines[..] else {
            return Err(Error(format!("the attestation isn't the 7 lines of `{MAGIC}`")));
        };
        let statement = Statement {
            key: field(key, "key", unhex)?,
            checks: field(checks, "checks", |list| parse_checks(list).ok())?,
            tools: field(tools, "tools", unhex)?,
            pass: field(result, "result", parse_result)?,
        };
        Ok(Self { statement, signer: field(signer, "signer", unhex)?, signature: field(signature, "signature", unhex)? })
    }
}

fn field<T>(line: &str, name: &str, read: impl Fn(&str) -> Option<T>) -> Result<T, Error> {
    let value = line.strip_prefix(name).and_then(|rest| rest.strip_prefix(' ')).and_then(read);
    value.ok_or_else(|| Error(format!("the attestation has no valid `{name}`")))
}

fn parse_result(word: &str) -> Option<bool> {
    match word {
        "pass" => Some(true),
        "fail" => Some(false),
        _ => None,
    }
}

/// Reads `fmt,clippy,test`: at least one name of `a-z`, `0-9` and `-`, and none twice.
///
/// # Errors
///
/// When it isn't that.
pub fn parse_checks(list: &str) -> Result<Vec<String>, Error> {
    let mut checks: Vec<String> = Vec::new();
    for name in list.split(',') {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err(Error(format!("`{}` isn't a check's name: only a-z, 0-9 and - can be in one", name.escape_debug())));
        }
        if checks.iter().any(|c| c == name) {
            return Err(Error(format!("the check `{name}` is there twice")));
        }
        checks.push(name.to_owned());
    }
    Ok(checks)
}

/// Who may sign: a `<public key in hex> <name>` a line, with blank lines and `#` comments.
#[derive(Clone, Debug)]
pub struct Signers(Vec<([u8; 32], String)>);

impl std::str::FromStr for Signers {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let mut signers: Vec<([u8; 32], String)> = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let bad = |what: &str| Error(format!("line {}: {what}", i + 1));
            let read = line.split_once(' ').and_then(|(key, name)| Some((unhex(key)?, name.trim().to_owned())));
            let (key, name) = read.ok_or_else(|| bad("not `<public key, 64 lowercase hex digits> <name>`"))?;
            if signers.iter().any(|(k, _)| *k == key) {
                return Err(bad("this key is already listed"));
            }
            signers.push((key, name));
        }
        Ok(Self(signers))
    }
}

/// A new Ed25519 private key, as PKCS#8.
///
/// # Errors
///
/// When the system gives no random bytes.
pub fn generate() -> Result<Vec<u8>, Error> {
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| Error("the system gave no random bytes".into()))?;
    Ok(key.as_ref().to_vec())
}

fn key_pair(pkcs8: &[u8]) -> Result<(Ed25519KeyPair, [u8; 32]), Error> {
    let bad = || Error("not an Ed25519 key in PKCS#8".into());
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| bad())?;
    let public = pair.public_key().as_ref().try_into().map_err(|_| bad())?;
    Ok((pair, public))
}

/// The public key of a private one, in hexadecimal, as [`Signers`] lists it.
///
/// # Errors
///
/// When it isn't an Ed25519 key in PKCS#8.
pub fn public_key(pkcs8: &[u8]) -> Result<String, Error> {
    Ok(hex(&key_pair(pkcs8)?.1))
}

/// Signs `statement` with an Ed25519 key in PKCS#8.
///
/// # Errors
///
/// When it isn't one.
pub fn sign(pkcs8: &[u8], statement: Statement) -> Result<Attestation, Error> {
    let (pair, signer) = key_pair(pkcs8)?;
    let signature = pair.sign(statement.to_string().as_bytes());
    let signature = signature.as_ref().try_into().map_err(|_| Error("the signature isn't 64 bytes".into()))?;
    Ok(Attestation { statement, signer, signature })
}

/// The signer's name, if `attestation` holds for the tree `entries` and covers the `required` checks.
///
/// # Errors
///
/// The first thing that doesn't hold: the signer isn't listed, the signature is wrong, it is for another tree or other
/// tool pins, a check failed, or a required one didn't run.
pub fn verify<'a>(attestation: &Attestation, entries: &[Entry], signers: &'a Signers, required: &[String]) -> Result<&'a str, Error> {
    let Attestation { statement, signer, signature } = attestation;
    let refuse = |why: String| Err(Error(why));
    let Some((_, name)) = signers.0.iter().find(|(key, _)| key == signer) else {
        return refuse(format!("the signer {} isn't listed", hex(signer)));
    };
    if UnparsedPublicKey::new(&ED25519, signer).verify(statement.to_string().as_bytes(), signature).is_err() {
        return refuse("the signature isn't the statement's".into());
    }
    if statement.key != tree_key(entries) {
        return refuse("it was signed for another tree".into());
    }
    if statement.tools != tools_hash(entries) {
        return refuse(format!("it was signed with other tool pins ({})", TOOL_PINS.join(", ")));
    }
    if !statement.pass {
        return refuse("a check failed when it was signed".into());
    }
    let missing: Vec<&str> = required.iter().filter(|r| !statement.checks.contains(r)).map(String::as_str).collect();
    if !missing.is_empty() {
        return refuse(format!("required checks didn't run: {}", missing.join(",")));
    }
    Ok(name)
}

/// Why a pull request that changes the paths `changed` can't use an attestation, if it can't: it changes what decides
/// what a green means, `policy` (the gate and the list of signers) included, or how the checks are built.
pub fn ineligible<'a>(changed: impl IntoIterator<Item = &'a str>, policy: &[&str]) -> Option<String> {
    // Git lists only what is in a directory. A path that is itself a directory above a listed one is a link, a submodule
    // or a file in its place, and what is read through a link isn't in the diff.
    let above = |path: &str, listed: &str| listed.strip_prefix(path).is_some_and(|rest| rest.starts_with('/'));
    let covers = |listed: &str, path: &str| path == listed || (listed.ends_with('/') && path.starts_with(listed)) || above(path, listed);
    let under = |listed: &[&str], path: &str| listed.iter().any(|l| covers(l, path));
    changed.into_iter().find_map(|path| {
        let why = if under(&POLICY, path) || under(policy, path) {
            "what the checks are"
        } else if under(&BUILD, path) {
            "how the checks are built"
        } else {
            return None;
        };
        Some(format!("it changes {} ({why})", path.escape_debug()))
    })
}

/// Lowercase hexadecimal.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Exactly `N` bytes in lowercase hexadecimal.
fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    if text.len() != N * 2 {
        return None;
    }
    let mut out = [0; N];
    for (byte, pair) in out.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, oid: &str) -> Entry {
        Entry { mode: "100644".into(), oid: oid.into(), path: path.into() }
    }

    fn tree() -> Vec<Entry> {
        vec![entry("ci/tools.txt", "1"), entry("rust-toolchain.toml", "2"), entry("src/lib.rs", "3")]
    }

    fn checks(list: &str) -> Vec<String> {
        parse_checks(list).unwrap()
    }

    fn statement(entries: &[Entry]) -> Statement {
        Statement { key: tree_key(entries), checks: checks("fmt,clippy,test"), tools: tools_hash(entries), pass: true }
    }

    /// A key, and the list with only that key.
    fn signer() -> (Vec<u8>, Signers) {
        let key = generate().unwrap();
        let signers = format!("# who may sign\n\n{} Ada L (laptop)\n", public_key(&key).unwrap()).parse().unwrap();
        (key, signers)
    }

    fn why(attestation: &Attestation, entries: &[Entry], signers: &Signers, required: &[String]) -> String {
        verify(attestation, entries, signers, required).unwrap_err().to_string()
    }

    #[test]
    fn a_listed_signature_verifies_for_its_tree_and_checks() {
        let (key, signers) = signer();
        let signed = sign(&key, statement(&tree())).unwrap();
        assert_eq!(verify(&signed, &tree(), &signers, &checks("fmt,test")).unwrap(), "Ada L (laptop)");
        assert_eq!(verify(&signed, &tree(), &signers, &[]).unwrap(), "Ada L (laptop)");
        assert_eq!(why(&signed, &tree(), &signers, &checks("fmt,deny,web")), "required checks didn't run: deny,web");
        let mut edited = tree();
        edited[2].oid = "9".into();
        assert_eq!(why(&signed, &edited, &signers, &[]), "it was signed for another tree");
    }

    #[test]
    fn a_signed_failure_and_other_tool_pins_are_refused() {
        let (key, signers) = signer();
        let failed = sign(&key, Statement { pass: false, ..statement(&tree()) }).unwrap();
        assert_eq!(why(&failed, &tree(), &signers, &[]), "a check failed when it was signed");
        let other = sign(&key, Statement { tools: [0; 32], ..statement(&tree()) }).unwrap();
        assert!(why(&other, &tree(), &signers, &[]).contains("other tool pins"));
    }

    #[test]
    fn a_changed_statement_and_a_stranger_are_refused() {
        let (key, signers) = signer();
        let signed = sign(&key, statement(&tree())).unwrap();
        let mut failed = signed.clone();
        failed.statement.pass = false;
        let mut more = signed.clone();
        more.statement.checks.push("deny".into());
        let mut moved = signed.clone();
        moved.statement.key = [0; 32];
        let stranger = sign(&generate().unwrap(), statement(&tree())).unwrap();
        // A listed key's name on a stranger's signature.
        let posing = Attestation { signer: signed.signer, ..stranger.clone() };
        for forged in [failed, more, moved, posing] {
            assert_eq!(why(&forged, &tree(), &signers, &[]), "the signature isn't the statement's");
        }
        assert!(why(&stranger, &tree(), &signers, &[]).ends_with("isn't listed"));
        assert!(why(&signed, &tree(), &"# none yet\n".parse().unwrap(), &[]).ends_with("isn't listed"));
        assert!(sign(b"not a key", statement(&tree())).is_err());
    }

    #[test]
    fn an_attestation_reads_back_only_as_it_was_written() {
        let text = sign(&generate().unwrap(), statement(&tree())).unwrap().to_string();
        let read: Attestation = text.parse().unwrap();
        assert_eq!(read.to_string(), text);
        for (bad, what) in [
            (text.trim_end().to_owned(), "no line break at the end"),
            (format!("{text}more\n"), "a line more"),
            (text.replace("v1", "v2"), "another version"),
            (text.replace("result pass", "result ok"), "another result"),
            (text.replace("fmt,clippy", "fmt,fmt"), "a check twice"),
            (text.replace("fmt,clippy,test", ""), "no checks"),
            (text.replace("signer ", "signer  "), "two spaces"),
            (text.replace('\n', "\r\n"), "CRLF"),
            (String::new(), "nothing"),
        ] {
            assert!(bad.parse::<Attestation>().is_err(), "{what}");
        }
        // Whatever one byte becomes, it isn't read, or not as the same attestation.
        for i in 0..text.len() {
            for new in *b"0f g\nA\0" {
                let mut bytes = text.clone().into_bytes();
                if std::mem::replace(&mut bytes[i], new) != new
                    && let Ok(other) = String::from_utf8(bytes).unwrap().parse::<Attestation>()
                {
                    assert_ne!(other, read, "byte {i} as {new}");
                }
            }
        }
    }

    #[test]
    fn a_tree_is_read_with_any_path() {
        let listed = "100644 blob abc\tCargo.toml\x00100755 blob def\ta b\t\"z\".sh\x00160000 commit 123\tvendor/sub\0";
        let read = parse_tree(listed).unwrap();
        assert_eq!(read[0], entry("Cargo.toml", "abc"));
        assert_eq!((read[1].mode.as_str(), read[1].path.as_str()), ("100755", "a b\t\"z\".sh"));
        assert_eq!((read[2].oid.as_str(), read.len()), ("123", 3));
        for bad in ["100644 blob abc Cargo.toml\0", "100644 abc\tCargo.toml\0", "100644 blob abc\t\0"] {
            assert!(parse_tree(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn any_change_moves_the_key_and_the_order_does_not() {
        let key = tree_key(&tree());
        let mut reversed = tree();
        reversed.reverse();
        assert_eq!(tree_key(&reversed), key);
        for i in 0..tree().len() {
            let [mut oid, mut mode, mut path, mut gone] = [tree(), tree(), tree(), tree()];
            oid[i].oid.push('x');
            mode[i].mode = "100755".into();
            path[i].path.push('x');
            gone.remove(i);
            for changed in [oid, mode, path, gone] {
                assert_ne!(tree_key(&changed), key, "{changed:?}");
            }
        }
        // The lengths are part of it: the same bytes, cut elsewhere, are another tree.
        assert_ne!(tree_key(&[entry("ab", "c")]), tree_key(&[entry("a", "bc")]));
    }

    #[test]
    fn the_tools_hash_moves_only_with_a_pin() {
        let tools = tools_hash(&tree());
        let mut code = tree();
        code[2].oid = "9".into();
        assert_eq!(tools_hash(&code), tools);
        let mut bumped = tree();
        bumped[1].oid = "9".into();
        assert_ne!(tools_hash(&bumped), tools);
        assert_ne!(tools_hash(&tree()[1..]), tools);
    }

    #[test]
    fn a_bad_line_in_the_list_of_signers_is_refused() {
        let key = "ab".repeat(32);
        for bad in [key.clone(), format!("{key} x\n{key} y"), format!("{} x", "AB".repeat(32)), "abcd x".into()] {
            assert!(bad.parse::<Signers>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_change_to_what_a_green_means_is_not_eligible() {
        let policy = ["scripts/prepush.sh", "who/signs.txt"];
        let ask = |path: &str| ineligible(["src/a.rs", path], &policy);
        for path in [".github/workflows/ci.yml", "ci/tools.txt", "ci-verdict.toml", "deny.toml", "scripts/ci/a/b.sh"] {
            assert_eq!(ask(path), Some(format!("it changes {path} (what the checks are)")));
        }
        for path in policy {
            assert!(ask(path).is_some(), "{path}");
        }
        for path in ["Cargo.toml", "Cargo.lock", ".cargo/config.toml", "rust-toolchain", "rust-toolchain.toml"] {
            assert_eq!(ask(path), Some(format!("it changes {path} (how the checks are built)")));
        }
        for path in ["docs/guide.md", "scripts/release/release.sh", "crates/a/Cargo.toml", "circus/a", "a/ci/b"] {
            assert_eq!(ask(path), None, "{path}");
        }
        // Git lists no directories: this is a link, a submodule or a file where one with a listed path goes.
        for path in [".github", "ci", "scripts/ci", "scripts", "who"] {
            assert_eq!(ask(path), Some(format!("it changes {path} (what the checks are)")));
        }
        assert_eq!(ask(".cargo"), Some("it changes .cargo (how the checks are built)".into()));
        for path in ["c", ".carg", ".cargo2", "script", "a/scripts", "docs/ci"] {
            assert_eq!(ask(path), None, "{path}");
        }
        assert_eq!(ineligible([], &policy), None);
    }
}
