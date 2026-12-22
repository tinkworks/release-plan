//! The one-time release setup, decided: the workflow environments and their deployment rules, the first crates.io
//! publish, and what a person must click afterwards. No network: the caller runs `gh` and `cargo` and hands the
//! answers over.
//!
//! `setup-github.sh` built the environment PUT body with jq and posted the branch policies it lacked;
//! `first-publish.sh` published the crates crates.io has never seen and printed where to add a trusted publisher.
//! Here both are decisions with tests, and the shell is only the commands.

use serde_json::{Value, json};

use crate::gather::one;
use crate::{Error, TagFormat};

/// The deployment branch policies every release environment has.
pub const POLICIES: [(&str, &str); 2] = [("branch", "main"), ("tag", "v*")];

/// The PUT body for an environment, from what GitHub says of it now: `None` when it already has custom branch
/// policies (the script never PUT again then, since the PUT replaces every protection rule it is given).
///
/// It keeps the reviewers and the wait timer the environment has, and turns on custom branch policies. A missing
/// environment (`current` is `None`) gets the plain body; GitHub would otherwise create it with no rules.
///
/// # Errors
///
/// When `current` isn't the environment JSON GitHub gives.
pub fn environment_body(current: Option<&str>) -> Result<Option<String>, Error> {
    let Some(text) = current else {
        return Ok(Some(json!({"deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true}}).to_string()));
    };
    let value = one(text, "the environment")?;
    if value.get("deployment_branch_policy").and_then(|d| d.get("custom_branch_policies")).and_then(Value::as_bool) == Some(true) {
        return Ok(None);
    }
    let none = Vec::new();
    let rules = value.get("protection_rules").and_then(Value::as_array).unwrap_or(&none);
    let wait = rules
        .iter()
        .find(|r| r.get("type").and_then(Value::as_str) == Some("wait_timer"))
        .and_then(|r| r.get("wait_timer"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut body = json!({
        "wait_timer": wait,
        "deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true},
    });
    if let Some(reviewers) = rules.iter().find(|r| r.get("type").and_then(Value::as_str) == Some("required_reviewers")) {
        let kept: Vec<Value> = reviewers.get("reviewers").and_then(Value::as_array).map_or_else(Vec::new, |list| {
            list.iter()
                .filter_map(|r| {
                    let who = r.get("reviewer")?;
                    Some(json!({"type": who.get("type")?, "id": who.get("id")?}))
                })
                .collect()
        });
        body["prevent_self_review"] = reviewers.get("prevent_self_review").cloned().unwrap_or(Value::Bool(false));
        body["reviewers"] = Value::Array(kept);
    }
    Ok(Some(body.to_string()))
}

/// The policies in [`POLICIES`] that `have` (as `type name`) lacks.
pub fn missing_policies(have: &[String]) -> Vec<String> {
    missing_policies_with(have, &TagFormat::default())
}

/// The deployment policies for tags named as `format` says: `branch main`, and `tag` with its [`TagFormat::glob`].
pub fn policies(format: &TagFormat) -> [String; 2] {
    ["branch main".into(), format!("tag {}", format.glob())]
}

/// The [`policies`] for `format` that `have` (as `type name`) lacks.
pub fn missing_policies_with(have: &[String], format: &TagFormat) -> Vec<String> {
    policies(format).into_iter().filter(|want| !have.contains(want)).collect()
}

/// The crates.io rate limit a failed publish named, as it said it (`try again after … GMT`).
pub fn rate_limited(log: &str) -> Option<String> {
    let at = log.find("try again after ")?;
    let rest = &log[at..];
    let end = rest.find("GMT").map_or_else(|| rest.find('.').unwrap_or(rest.len()), |i| i + 3);
    Some(rest[..end].trim().to_owned())
}

/// Where to add each crate's trusted publisher, and the values to enter: the text `first-publish.sh` printed.
pub fn trusted_publishers(repo: &str, crates: &[String]) -> String {
    let (owner, name) = repo.split_once('/').unwrap_or((repo, ""));
    let mut out = String::from("Now add a trusted publisher for each crate (crates.io → the crate → Settings → Trusted Publishing):\n");
    out.push_str(&format!("  Repository owner: {owner}   Repository name: {name}\n"));
    out.push_str("  Workflow filename: release.yml  Environment: crates-io\n");
    for krate in crates {
        out.push_str(&format!("  https://crates.io/crates/{krate}/settings/new-trusted-publisher\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_environment_keeps_its_rules_and_turns_on_custom_policies() {
        let plain = environment_body(None).unwrap().unwrap();
        assert!(plain.contains("\"custom_branch_policies\":true") && !plain.contains("reviewers"), "{plain}");
        let custom = r#"{"deployment_branch_policy":{"custom_branch_policies":true}}"#;
        assert_eq!(environment_body(Some(custom)).unwrap(), None, "never PUT again");
        let with_rules = r#"{"protection_rules":[
            {"type":"required_reviewers","prevent_self_review":true,"reviewers":[{"reviewer":{"type":"User","id":7}}]},
            {"type":"wait_timer","wait_timer":10}],
            "deployment_branch_policy":{"custom_branch_policies":false}}"#;
        let body: Value = serde_json::from_str(&environment_body(Some(with_rules)).unwrap().unwrap()).unwrap();
        assert_eq!(body["wait_timer"], 10);
        assert_eq!(body["prevent_self_review"], true);
        assert_eq!(body["reviewers"], json!([{"type": "User", "id": 7}]));
        assert_eq!(body["deployment_branch_policy"]["custom_branch_policies"], true);
        let no_rules = r#"{"deployment_branch_policy":null}"#;
        let body: Value = serde_json::from_str(&environment_body(Some(no_rules)).unwrap().unwrap()).unwrap();
        assert_eq!(body["wait_timer"], 0);
        assert!(environment_body(Some("not json")).is_err());
    }

    #[test]
    fn both_policies_are_wanted_and_only_the_missing_ones_are_posted() {
        let have = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(missing_policies(&have(&[])), ["branch main", "tag v*"]);
        assert_eq!(missing_policies(&have(&["branch main"])), ["tag v*"]);
        assert_eq!(missing_policies(&have(&["tag v*", "branch main"])), Vec::<String>::new());
        assert_eq!(missing_policies(&have(&["branch dev"])), ["branch main", "tag v*"]);
        let format = |f: &str| TagFormat::parse(f).unwrap();
        assert_eq!(missing_policies_with(&have(&["branch main", "tag v*"]), &format("{version}")), ["tag *"]);
        assert_eq!(missing_policies_with(&have(&[]), &format("v/{version}")), ["branch main", "tag v/*"]);
        assert_eq!(policies(&TagFormat::default()), POLICIES.map(|(kind, name)| format!("{kind} {name}")));
    }

    #[test]
    fn a_rate_limit_is_quoted_as_it_was_given() {
        let log = "error: failed\n429 Too Many Requests: try again after 2026-12-17T10:30:00 GMT. See docs.";
        assert_eq!(rate_limited(log).as_deref(), Some("try again after 2026-12-17T10:30:00 GMT"));
        assert_eq!(rate_limited("some other failure"), None);
        assert_eq!(rate_limited("try again after soon.").as_deref(), Some("try again after soon"));
    }

    #[test]
    fn the_trusted_publisher_text_names_the_repo_and_every_crate() {
        let text = trusted_publishers("tinkworks/rust-build", &["rb-core".to_owned(), "rb".to_owned()]);
        assert!(text.contains("Repository owner: tinkworks   Repository name: rust-build"), "{text}");
        assert!(text.contains("Workflow filename: release.yml  Environment: crates-io"), "{text}");
        assert!(text.contains("https://crates.io/crates/rb-core/settings/new-trusted-publisher"), "{text}");
        assert!(text.contains("https://crates.io/crates/rb/settings/new-trusted-publisher"), "{text}");
    }
}
