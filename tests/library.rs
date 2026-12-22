//! The public API, used as another crate would: nothing here runs the command.

use std::error::Error;

use release_plan::{Changelog, Event, Mode, Policy, TagFormat, Version, decide, decide_with, manifest};

type Outcome = Result<(), Box<dyn Error + Send + Sync>>;

#[test]
fn a_pull_request_is_decided_from_facts_alone() -> Outcome {
    let now = manifest::version("[workspace.package]\nversion = '0.2.0'")?;
    let pr = |before: &str, tagged, policy| -> Result<Event, Box<dyn Error + Send + Sync>> {
        Ok(Event::PullRequest { release: false, build_change: None, before: manifest::find_version(before)?, tagged, policy })
    };
    let raised = pr("[package]\nversion = '0.1.0'", Some(false), Policy::Raised)?;
    let decision = decide(&now, &raised, None)?;
    assert_eq!((decision.mode, decision.mode.to_string().as_str()), (Mode::DryRun, "dry-run"));
    assert_eq!(decision.why, "merging this releases: the version went from 0.1.0 to 0.2.0");
    assert_eq!(decision.version, Version::new(0, 2, 0));

    let changelog = |text| Changelog { name: "CHANGES", text, package: Some("app") };
    assert!(decide(&now, &raised, Some(&changelog("# app 0.2.0\n- New"))).is_ok());
    assert_eq!(decide(&now, &raised, Some(&changelog(""))).unwrap_err().to_string(), "CHANGES has no entry for 0.2.0");

    let same = "[package]\nversion = '0.2.0'";
    assert_eq!(decide(&now, &pr(same, None, Policy::Raised)?, None)?.mode, Mode::Skip);
    let newest = Some(Version::new(0, 1, 0));
    assert_eq!(decide(&now, &pr(same, Some(false), Policy::Untagged { newest })?, None)?.mode, Mode::DryRun);
    Ok(())
}

#[test]
fn tags_are_named_in_the_tag_format() -> Outcome {
    let nushell: TagFormat = "{version}".parse()?;
    let tags = ["0.117.0", "0.118.0", "nightly"];
    let version = Version::new(0, 118, 0);
    assert!(nushell.tagged(&version, tags)?);
    let push = Event::Push { before: Some(Version::new(0, 117, 0)), tagged: Some(true), policy: Policy::Raised };
    let decision = decide_with(&version, &push, None, &nushell)?;
    assert_eq!((decision.mode, decision.why.as_str(), decision.tag.as_str()), (Mode::Skip, "0.118.0 already exists", "0.118.0"));
    // The default reads none of them, and says so rather than call 0.118.0 new.
    assert!(TagFormat::default().tagged(&version, tags).is_err());
    assert_eq!(decide(&version, &push, None)?.tag, "v0.118.0");
    Ok(())
}

#[test]
fn a_manifest_is_read_from_text() -> Outcome {
    let text = "[package]\nname = 'app'\nversion = '1.0.0'\n[workspace.dependencies]\na = { path = 'a', version = '=1.0.0' }";
    assert_eq!(manifest::version(text)?, Version::new(1, 0, 0));
    assert_eq!(manifest::name(text)?.as_deref(), Some("app"));
    assert_eq!(manifest::pins(text)?, [("a".to_owned(), "=1.0.0".to_owned())]);
    assert_eq!(manifest::find_version("")?, None);
    assert_eq!(manifest::version("").unwrap_err().to_string(), "no version in [workspace.package] or [package]");
    Ok(())
}

#[test]
fn license_is_one_choice_everywhere() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |name: &str| std::fs::read_to_string(root.join(name)).expect(name);
    assert!(read("Cargo.toml").contains("license = \"FSL-1.1-ALv2\""));
    assert!(read("LICENSE-FSL.md").contains("Copyright 2026 Jason Pearson"));
    assert!(read("README.md").contains("FSL-1.1-ALv2"));
    for old in ["LICENSE-MIT", "LICENSE-APACHE", "LICENSE"] {
        assert!(!root.join(old).exists(), "{old} must not exist");
    }
}
