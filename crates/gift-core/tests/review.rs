use gift_core::{
    Controller, FlowKind, ProjectOptions,
    controller::review::{IntegrationStatus, RemovalBlocker, SyncStatus},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;

fn git(path: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn setup(dir: &TempDir, kind: FlowKind) -> (Controller, PathBuf, PathBuf) {
    let root = dir.path().join("control");
    let repo = dir.path().join("app");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "test"]);
    git(&repo, &["config", "user.email", "test@example.org"]);
    git(&repo, &["commit", "--allow-empty", "-m", "base"]);
    Controller::init(&root).unwrap();
    let mut ctl = Controller::open(&root).unwrap();
    ctl.add_project(
        &repo,
        ProjectOptions {
            hotfix_prefix: Some("fix/".into()),
            ..Default::default()
        },
    )
    .unwrap();
    ctl.create_task("demo", None, vec!["app".into()], kind)
        .unwrap();
    let tree = ctl.task_worktree_path("demo", Some("app")).unwrap();
    (ctl, repo, tree)
}

#[test]
fn review_distinguishes_no_upstream_divergence_and_missing_ref() {
    let dir = TempDir::new().unwrap();
    let (ctl, repo, tree) = setup(&dir, FlowKind::Feature);
    let report = ctl.review_task("demo").unwrap();
    assert!(report.check.ok);
    assert!(!report.check.warnings.is_empty());
    assert_eq!(report.reviews[0].sync, SyncStatus::NoUpstream);
    assert_eq!(report.reviews[0].integration.len(), 1);
    git(&tree, &["branch", "--set-upstream-to=main"]);
    let report = ctl.review_task("demo").unwrap();
    assert_eq!(report.reviews[0].sync, SyncStatus::InSync);
    assert!(report.check.warnings.is_empty());
    git(&repo, &["commit", "--allow-empty", "-m", "on main"]);
    assert_eq!(
        ctl.review_task("demo").unwrap().reviews[0].sync,
        SyncStatus::Behind { behind: 1 }
    );
    git(&tree, &["commit", "--allow-empty", "-m", "on feature"]);
    let report = ctl.review_task("demo").unwrap();
    assert_eq!(
        report.reviews[0].sync,
        SyncStatus::Diverged {
            ahead: 1,
            behind: 1
        }
    );
    git(&repo, &["switch", "develop"]);
    git(&repo, &["branch", "-D", "main"]);
    assert_eq!(
        ctl.review_task("demo").unwrap().reviews[0].sync,
        SyncStatus::Unknown
    );
}

#[test]
fn squash_is_unconfirmed_and_review_leaves_refs_and_manifest_intact() {
    let dir = TempDir::new().unwrap();
    let (ctl, repo, tree) = setup(&dir, FlowKind::Feature);
    git(&tree, &["branch", "--set-upstream-to=main"]);
    fs::write(tree.join("file"), "new").unwrap();
    git(&tree, &["add", "file"]);
    git(&tree, &["commit", "-m", "feature"]);
    git(&repo, &["switch", "develop"]);
    git(&repo, &["merge", "--squash", "feature/demo"]);
    git(&repo, &["commit", "-m", "squashed"]);
    let refs = git(&repo, &["show-ref"]);
    let manifest = fs::read(ctl.manifest_path()).unwrap();
    let report = ctl.review_task("demo").unwrap();
    assert_eq!(git(&repo, &["show-ref"]), refs);
    assert_eq!(fs::read(ctl.manifest_path()).unwrap(), manifest);
    assert!(report.check.ok);
    assert_eq!(report.reviews[0].sync, SyncStatus::Ahead { ahead: 1 });
    assert_eq!(
        report.reviews[0].integration[0].status,
        IntegrationStatus::Unconfirmed
    );
    assert!(report.reviews[0].summary().contains("未确认"));
}

#[test]
fn release_and_custom_hotfix_review_both_targets_even_if_develop_missing() {
    for kind in [FlowKind::Release, FlowKind::Hotfix] {
        let dir = TempDir::new().unwrap();
        let (ctl, repo, _) = setup(&dir, kind);
        git(&repo, &["branch", "-d", "develop"]);
        let report = ctl.review_task("demo").unwrap();
        let targets = &report.reviews[0].integration;
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].target, "develop");
        assert_eq!(targets[0].status, IntegrationStatus::Unknown);
        assert_eq!(targets[1].target, "main");
        assert_eq!(targets[1].status, IntegrationStatus::Contained);
    }
}

#[test]
fn removal_blockers_do_not_redefine_basic_check() {
    let dir = TempDir::new().unwrap();
    let (ctl, repo, tree) = setup(&dir, FlowKind::Feature);
    git(&repo, &["worktree", "lock", tree.to_str().unwrap()]);
    let report = ctl.review_task("demo").unwrap();
    assert!(report.check.ok);
    assert!(
        report.reviews[0]
            .removal_blockers
            .contains(&RemovalBlocker::Locked)
    );
    fs::write(tree.join("dirty"), "new").unwrap();
    let report = ctl.review_task("demo").unwrap();
    assert!(!report.check.ok);
    assert!(
        report.reviews[0]
            .removal_blockers
            .contains(&RemovalBlocker::Dirty)
    );
}
