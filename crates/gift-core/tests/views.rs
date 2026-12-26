use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use gift_core::{Controller, FlowKind, GiftError, ProjectOptions};
use tempfile::TempDir;

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(path)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn workspace(temp: &TempDir, names: &[&str]) -> Controller {
    let root = temp.path().join("workspace");
    Controller::init(&root).unwrap();
    let mut ctl = Controller::open(&root).unwrap();
    for name in names {
        let path = temp.path().join(name);
        fs::create_dir(&path).unwrap();
        git(&path, &["init", "-b", "main"]);
        git(&path, &["config", "user.name", "Gift Test"]);
        git(&path, &["config", "user.email", "gift@example.test"]);
        git(&path, &["commit", "--allow-empty", "-m", "init"]);
        ctl.add_project(
            &path,
            ProjectOptions {
                develop_branch: Some("dev".into()),
                hotfix_prefix: Some("urgent/".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    ctl
}

#[test]
fn scoped_views_skip_unrelated_git_status_and_filter_tasks() {
    let temp = TempDir::new().unwrap();
    let mut ctl = workspace(&temp, &["api", "web", "other"]);
    ctl.add_group("backend", None, vec!["api".into()]).unwrap();
    ctl.create_task(
        "login",
        None,
        vec!["api".into(), "web".into()],
        FlowKind::Feature,
    )
    .unwrap();
    ctl.create_task("old", None, vec!["api".into()], FlowKind::Feature)
        .unwrap();
    ctl.archive_task("old", true).unwrap();
    let other = temp.path().join("other");
    let monitor = other.join(".git/monitor");
    let marker = other.join(".git/scanned");
    fs::write(&monitor, "#!/bin/sh\ntouch .git/scanned\nexit 1\n").unwrap();
    fs::set_permissions(&monitor, fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &other,
        &["config", "core.fsmonitor", monitor.to_str().unwrap()],
    );
    let login = ctl.root().join("worktrees/api/feature/login");
    fs::write(login.join("change"), "change").unwrap();
    fs::write(temp.path().join("web/change"), "change").unwrap();
    let overview = ctl.overview(Some("backend")).unwrap();
    assert_eq!(
        (overview.projects, overview.worktrees, overview.dirty),
        (1, 3, 1)
    );
    assert_eq!(overview.active_tasks.len(), 1);
    assert_eq!(overview.active_tasks[0].id, "login");
    assert_eq!(overview.active_tasks[0].worktrees.len(), 1);
    assert_eq!(overview.attention.len(), 1);
    assert_eq!(overview.attention[0].worktrees.len(), 1);
    assert_eq!(overview.attention[0].worktrees[0].path, login);
    let api_root = temp.path().join("api");
    git(
        &api_root,
        &["config", "core.fsmonitor", monitor.to_str().unwrap()],
    );
    let primary_marker = api_root.join(".git/scanned");
    let context = ctl.task_context("login").unwrap();
    assert!(!primary_marker.exists());
    assert_eq!(context.worktrees.len(), 2);
    let api = context
        .worktrees
        .iter()
        .find(|w| w.status.project == "api")
        .unwrap();
    assert_eq!(api.status.path.as_ref(), Some(&login));
    assert_eq!(api.base, "dev");
    assert_eq!(api.status.dirty, Some(true));
    assert!(!marker.exists());
    let all = ctl.overview(None).unwrap();
    assert!(primary_marker.exists());
    assert!(marker.exists());
    assert_eq!((all.projects, all.dirty), (3, 2));
    assert_eq!(all.active_tasks[0].worktrees.len(), 2);
    assert!(matches!(
        ctl.overview(Some("none")),
        Err(GiftError::GroupNotFound(_))
    ));
    assert!(matches!(
        ctl.task_context("none"),
        Err(GiftError::TaskNotFound(_))
    ));
}

#[test]
fn views_report_tracking_counts_and_missing_hotfix() {
    let temp = TempDir::new().unwrap();
    let mut ctl = workspace(&temp, &["api"]);
    ctl.create_task("fix", None, vec!["api".into()], FlowKind::Hotfix)
        .unwrap();
    let path = ctl.root().join("worktrees/api/urgent/fix");
    git(&path, &["branch", "--set-upstream-to=main"]);
    git(&path, &["commit", "--allow-empty", "-m", "fix"]);
    git(&path, &["commit", "--allow-empty", "-m", "second"]);
    git(
        &temp.path().join("api"),
        &["branch", "--set-upstream-to=urgent/fix"],
    );
    let view = ctl.overview(None).unwrap();
    assert_eq!((view.ahead, view.behind, view.dirty), (1, 1, 0));
    let context = ctl.task_context("fix").unwrap();
    assert_eq!(context.worktrees[0].base, "main");
    assert_eq!(context.worktrees[0].status.ahead, Some(2));
    ctl.worktree_remove("api", "urgent/fix", false).unwrap();
    let missing = ctl.task_context("fix").unwrap();
    assert!(!missing.worktrees[0].status.exists);
    assert!(!missing.warnings.is_empty());
    assert!(!ctl.overview(None).unwrap().warnings.is_empty());
}

#[test]
fn unknown_prefix_warns_and_unreadable_project_preserves_other_results() {
    let temp = TempDir::new().unwrap();
    let mut ctl = workspace(&temp, &["api", "web"]);
    ctl.ensure_worktree("api", "custom/topic", None).unwrap();
    ctl.adopt_task("topic", "custom/topic", vec!["api".into()], None)
        .unwrap();
    let context = ctl.task_context("topic").unwrap();
    assert_eq!(context.worktrees[0].base, "dev");
    assert!(context.warnings.iter().any(|w| w.contains("custom/topic")));
    fs::rename(temp.path().join("api"), temp.path().join("moved")).unwrap();
    fs::write(temp.path().join("web/change"), "change").unwrap();
    let view = ctl.overview(None).unwrap();
    assert_eq!(view.dirty, 1);
    assert_eq!(view.attention.len(), 2);
    assert!(
        view.attention
            .iter()
            .any(|s| s.project.id == "api" && s.error.is_some())
    );
    let context = ctl.task_context("topic").unwrap();
    assert!(context.worktrees[0].status.error.is_some());
}
