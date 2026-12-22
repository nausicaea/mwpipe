//! Tests for the GitHub workflows.

use super::read;

#[test]
fn a_run_on_a_renovate_branch_does_not_publish() {
    let docker = read(".github/workflows/docker.yml");
    let publish = "github.event_name == 'push' || (github.event_name == 'workflow_dispatch' \
                   && github.ref_name == github.event.repository.default_branch)";
    assert_eq!(docker.matches(publish).count(), 2); // env.PUBLISH and the merge job
    assert!(!docker.contains("github.event_name != 'pull_request'"));
}

#[test]
fn localai_image_is_published_only_from_the_default_branch() {
    let workflow = read(".github/workflows/localai-image.yml");
    assert!(!workflow.contains("pull_request"));
    assert!(workflow.contains("if: github.ref_name == github.event.repository.default_branch"));
    let (check, push) = (workflow.find("Stop if the package is public"), workflow.find("push: true"));
    assert!(check.is_some() && check < push, "the image is private (ADR-0021)");
    assert!(workflow.contains("permissions: {}"));
}

#[test]
fn renovate_ignores_the_commits_of_the_hash_workflow() {
    let workflow = read(".github/workflows/renovate-hashes.yml");
    let email = "41898282+github-actions[bot]@users.noreply.github.com";
    assert!(workflow.contains(email));
    assert!(read("renovate.json5").contains(email));
    assert!(workflow.contains("startsWith(github.head_ref, 'renovate/')"));
    assert!(workflow.contains("gh workflow run docker.yml"));
}
