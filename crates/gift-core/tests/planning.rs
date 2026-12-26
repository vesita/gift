use gift_core::{Controller, FlowKind, GiftError, ProjectOptions};
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(path)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn setup(temp: &TempDir, names: &[&str]) -> Controller {
    let root = temp.path().join("control");
    Controller::init(&root).unwrap();
    let mut control = Controller::open(&root).unwrap();
    for name in names {
        let path = temp.path().join(name);
        fs::create_dir(&path).unwrap();
        git(&path, &["init", "-b", "main"]);
        git(&path, &["config", "user.name", "Gift Test"]);
        git(&path, &["config", "user.email", "gift@example.test"]);
        git(&path, &["commit", "--allow-empty", "-m", "base"]);
        control
            .add_project(
                &path,
                ProjectOptions {
                    feature_prefix: Some("feat/".into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    control
}

#[test]
fn plan_reports_candidates_and_matches_creation_without_writing() {
    let temp = TempDir::new().unwrap();
    let mut control = setup(&temp, &["api"]);
    let repo = temp.path().join("api");
    git(&repo, &["checkout", "-b", "dev"]);
    git(&repo, &["commit", "--allow-empty", "-m", "ahead"]);
    let before = git(&repo, &["show-ref"]);
    let manifest = fs::read(control.manifest_path()).unwrap();
    let projects = vec!["api".to_owned()];
    let plan = control
        .plan_task("login", &projects, FlowKind::Feature)
        .unwrap();
    let entry = &plan.entries[0];
    assert_eq!(entry.project, "api");
    assert_eq!(entry.branch, "feat/login");
    assert_eq!(entry.base, "develop");
    assert_eq!(entry.path, control.root().join("worktrees/api/feat/login"));
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("api") && w.contains("dev ") && w.contains("领先 1"))
    );
    let hotfix = control
        .plan_task("login", &projects, FlowKind::Hotfix)
        .unwrap();
    assert_eq!(hotfix.entries[0].base, "main");
    assert!(hotfix.warnings.is_empty());
    assert_eq!(git(&repo, &["show-ref"]), before);
    assert_eq!(fs::read(control.manifest_path()).unwrap(), manifest);
    assert!(!entry.path.parent().unwrap().exists());
    control
        .create_task("login", None, projects.clone(), FlowKind::Feature)
        .unwrap();
    assert_eq!(
        git(&entry.path, &["rev-parse", "HEAD"]),
        git(&repo, &["rev-parse", "develop"])
    );
    assert!(matches!(
        control.plan_task("login", &projects, FlowKind::Feature),
        Err(GiftError::TaskExists(_))
    ));
}

#[test]
fn later_conflict_prevents_even_bootstrapping_the_first_repo() {
    let temp = TempDir::new().unwrap();
    let mut control = setup(&temp, &["api", "web"]);
    let repo = temp.path().join("api");
    git(&repo, &["branch", "-d", "develop"]);
    let before = git(&repo, &["show-ref"]);
    let projects = vec!["api".to_owned(), "web".to_owned()];
    let plan = control
        .plan_task("login", &projects, FlowKind::Feature)
        .unwrap();
    assert!(
        plan.warnings
            .iter()
            .any(|w| w.contains("main") && w.contains("develop"))
    );
    assert_eq!(git(&repo, &["show-ref"]), before);
    fs::create_dir_all(&plan.entries[1].path).unwrap();
    assert!(matches!(
        control.plan_task("login", &projects, FlowKind::Feature),
        Err(GiftError::WorktreePathExists(_))
    ));
    assert!(matches!(
        control.create_task("login", None, projects, FlowKind::Feature),
        Err(GiftError::WorktreePathExists(_))
    ));
    assert_eq!(git(&repo, &["show-ref"]), before);
    assert!(!plan.entries[0].path.parent().unwrap().exists());
}

#[test]
fn rejects_packed_branch_prefixes_without_a_worktree() {
    let temp = TempDir::new().unwrap();
    let control = setup(&temp, &["api"]);
    let repo = temp.path().join("api");
    git(&repo, &["branch", "feat/login/sub"]);
    git(&repo, &["pack-refs", "--all"]);
    let projects = ["api".to_owned()];
    let error = control
        .plan_task("login", &projects, FlowKind::Feature)
        .unwrap_err();
    assert!(error.to_string().contains("feat/login/sub"));
    assert!(
        control
            .plan_task("log", &projects, FlowKind::Feature)
            .is_ok()
    );
}

#[test]
fn runtime_git_lock_failure_still_rolls_back_prior_worktrees() {
    let temp = TempDir::new().unwrap();
    let mut control = setup(&temp, &["api", "web"]);
    let projects = vec!["api".to_owned(), "web".to_owned()];
    let plan = control
        .plan_task("login", &projects, FlowKind::Feature)
        .unwrap();
    let lock = temp.path().join("web/.git/refs/heads/feat/login.lock");
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(&lock, "busy").unwrap();
    let error = control
        .create_task("login", None, projects, FlowKind::Feature)
        .unwrap_err();
    assert!(error.to_string().contains("login.lock"), "{error}");
    assert!(plan.entries[0].path.parent().unwrap().exists());
    assert!(!plan.entries[0].path.exists());
    assert!(
        git(
            &temp.path().join("api"),
            &["branch", "--list", "feat/login"]
        )
        .is_empty()
    );
    assert!(control.tasks().unwrap().is_empty());
}
