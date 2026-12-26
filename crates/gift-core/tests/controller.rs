//! 核心行为测试：真实临时 Git 仓库，不 mock Git。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gift_core::{
    Controller, DirectoryOptions, DoctorStatus, FlowKind, GiftError, Ownership, ProjectOptions,
    Workflow, WorktreeAddOptions,
};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("应能启动 git");
    assert!(
        output.status.success(),
        "git {args:?} 失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("应能创建目录");
    }
    fs::write(path, text).expect("应能写入测试文件");
}

fn make_repo(parent: &Path, name: &str, default_branch: &str) -> PathBuf {
    let repo = parent.join(name);
    fs::create_dir_all(&repo).expect("应能创建仓库目录");
    git(&repo, &["init", "-q", "-b", default_branch]);
    git(&repo, &["config", "user.name", "Gift Test"]);
    git(&repo, &["config", "user.email", "gift@example.test"]);
    write(&repo.join("README.md"), "base\n");
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-qm", "chore: 初始提交"]);
    repo
}

fn init_control(temp: &TempDir) -> Controller {
    let root = temp.path().join("control");
    Controller::init(&root).expect("应能初始化控制目录");
    Controller::open(&root).expect("应能打开控制目录")
}

#[test]
fn init_creates_manifest_and_directories() {
    let temp = TempDir::new().expect("临时目录");
    let root = temp.path().join("control");
    let result = Controller::init(&root).expect("应能初始化");
    assert!(result.manifest_path.is_file());
    assert_eq!(
        result.manifest_path,
        root.canonicalize()
            .expect("根路径")
            .join(".gift/projects.toml")
    );
    for name in [
        ".gift",
        ".gift/logs",
        ".gift/locks",
        "projects",
        "worktrees",
    ] {
        assert!(root.join(name).is_dir(), "{name} 应存在");
    }
    assert!(Controller::open(&root).is_ok());
    assert!(matches!(
        Controller::init(&root),
        Err(GiftError::AlreadyInitialized(_))
    ));
}

#[test]
fn add_project_detects_custom_default_branch_without_moving_repo() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "trunk");
    let mut control = init_control(&temp);

    let project = control
        .add_project(&repo, ProjectOptions::default())
        .expect("应能登记项目");

    assert_eq!(project.id, "product");
    assert_eq!(project.ownership, Ownership::Adopted);
    assert_eq!(project.default_branch, "trunk");
    assert_eq!(project.path, repo.canonicalize().expect("仓库路径"));
    assert!(project.worktree_root.starts_with(control.root()));
    assert!(repo.join(".git").exists());
}

#[test]
fn add_project_rejects_case_insensitive_duplicate_names() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let mut control = init_control(&temp);
    control
        .add_project(
            &repo,
            ProjectOptions {
                name: Some("Demo".to_owned()),
                ..ProjectOptions::default()
            },
        )
        .expect("首次登记");
    let error = control
        .add_project(
            &repo,
            ProjectOptions {
                name: Some("demo".to_owned()),
                ..ProjectOptions::default()
            },
        )
        .expect_err("重复名称应被拒绝");
    assert!(matches!(error, GiftError::ProjectExists(_)));
}

#[test]
fn clone_project_is_managed_and_detects_origin_default_branch() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    let mut control = init_control(&temp);

    let project = control
        .clone_project(
            upstream.to_str().expect("UTF-8 路径"),
            ProjectOptions {
                name: Some("cloned".to_owned()),
                ..ProjectOptions::default()
            },
        )
        .expect("应能 clone 并登记");

    assert_eq!(project.ownership, Ownership::Managed);
    assert_eq!(project.default_branch, "main");
    assert_eq!(project.remote.as_deref(), Some("origin"));
    assert!(project.path.starts_with(control.root().join("projects")));
    assert!(project.path.join(".git").exists());
}

#[test]
fn gitflow_flow_creates_feature_release_hotfix_from_expected_bases() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "develop"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let project = control
        .set_project_workflow("product", Workflow::Gitflow, Some("develop"))
        .expect("启用 Gitflow");
    assert_eq!(project.workflow, Workflow::Gitflow);
    assert_eq!(project.develop_branch.as_deref(), Some("develop"));

    let feature = control
        .flow_add("product", FlowKind::Feature, "login")
        .expect("创建 feature");
    assert_eq!(feature.branch, "feature/login");
    assert_eq!(feature.base, "develop");
    assert_eq!(feature.worktree.branch.as_deref(), Some("feature/login"));
    assert!(
        feature
            .worktree
            .path
            .ends_with("worktrees/product/feature/login")
    );
    assert_eq!(
        git(&repo, &["rev-parse", "feature/login"]),
        git(&repo, &["rev-parse", "develop"])
    );

    let release = control
        .flow_add("product", FlowKind::Release, "release/1.2.0")
        .expect("创建 release");
    assert_eq!(release.branch, "release/1.2.0");
    assert_eq!(release.base, "develop");

    let hotfix = control
        .flow_add("product", FlowKind::Hotfix, "1.2.1")
        .expect("创建 hotfix");
    assert_eq!(hotfix.branch, "hotfix/1.2.1");
    assert_eq!(hotfix.base, "main");
    assert_eq!(
        git(&repo, &["rev-parse", "hotfix/1.2.1"]),
        git(&repo, &["rev-parse", "main"])
    );
}

#[test]
fn default_workflow_is_gitflow_and_creates_develop() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let other = make_repo(temp.path(), "other", "main");
    let custom = make_repo(temp.path(), "custom", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let project = control.project("product").expect("项目");
    assert_eq!(project.workflow, Workflow::Gitflow);
    assert_eq!(project.develop_branch.as_deref(), Some("develop"));
    assert_eq!(
        git(&repo, &["rev-parse", "develop"]),
        git(&repo, &["rev-parse", "main"])
    );

    control
        .add_project(
            &other,
            ProjectOptions {
                workflow: Some(Workflow::Trunk),
                ..ProjectOptions::default()
            },
        )
        .expect("登记 trunk 项目");
    let other_project = control.project("other").expect("trunk 项目");
    assert_eq!(other_project.workflow, Workflow::Trunk);
    assert!(other_project.develop_branch.is_none());
    assert_eq!(git(&other, &["branch", "--list", "develop"]), "");
    let error = control
        .flow_add("other", FlowKind::Feature, "login")
        .expect_err("trunk 项目不应使用 flow");
    assert!(matches!(error, GiftError::WorkflowNotGitflow(_)));
    let project = control
        .set_project_workflow("other", Workflow::Gitflow, Some("develop"))
        .expect("启用 Gitflow 时应自动创建 develop");
    assert_eq!(project.workflow, Workflow::Gitflow);
    assert_eq!(project.develop_branch.as_deref(), Some("develop"));
    assert_eq!(
        git(&other, &["rev-parse", "develop"]),
        git(&other, &["rev-parse", "main"])
    );

    control
        .add_project(
            &custom,
            ProjectOptions {
                develop_branch: Some("integration".to_owned()),
                ..ProjectOptions::default()
            },
        )
        .expect("默认 Gitflow 可自定义 develop 分支");
    let custom_project = control.project("custom").expect("自定义项目");
    assert_eq!(custom_project.workflow, Workflow::Gitflow);
    assert_eq!(
        custom_project.develop_branch.as_deref(),
        Some("integration")
    );
    assert_eq!(
        git(&custom, &["branch", "--list", "integration"]),
        "integration"
    );

    let project = control
        .set_project_workflow("product", Workflow::Trunk, None)
        .expect("关闭 Gitflow");
    assert_eq!(project.workflow, Workflow::Trunk);
    assert!(project.develop_branch.is_none());
    let project = control
        .set_project_workflow("product", Workflow::Gitflow, None)
        .expect("重新启用 Gitflow");
    assert_eq!(project.workflow, Workflow::Gitflow);
    assert_eq!(project.develop_branch.as_deref(), Some("develop"));
}

#[test]
fn flow_creates_missing_develop_before_creating_branch() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    git(&repo, &["branch", "-D", "develop"]);
    assert_eq!(git(&repo, &["branch", "--list", "develop"]), "");

    let feature = control
        .flow_add("product", FlowKind::Feature, "login")
        .expect("flow 应先补 develop");
    assert_eq!(git(&repo, &["branch", "--list", "develop"]), "develop");
    assert_eq!(
        git(&repo, &["rev-parse", "develop"]),
        git(&repo, &["rev-parse", "main"])
    );
    assert_eq!(
        git(&repo, &["rev-parse", "feature/login"]),
        git(&repo, &["rev-parse", "develop"])
    );
    assert_eq!(feature.base, "develop");
}

#[test]
fn gitflow_feature_can_start_from_remote_only_develop() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    git(&upstream, &["branch", "develop"]);
    git(&upstream, &["switch", "develop"]);
    write(&upstream.join("develop.txt"), "develop\n");
    git(&upstream, &["add", "develop.txt"]);
    git(&upstream, &["commit", "-qm", "chore: develop"]);
    git(&upstream, &["switch", "main"]);
    let repo = temp.path().join("clone");
    git(
        temp.path(),
        &[
            "clone",
            "-q",
            upstream.to_str().expect("UTF-8 路径"),
            repo.to_str().expect("UTF-8 路径"),
        ],
    );
    assert_eq!(git(&repo, &["branch", "--list", "develop"]), "");

    let mut control = init_control(&temp);
    control
        .add_project(
            &repo,
            ProjectOptions {
                name: Some("product".to_owned()),
                workflow: Some(Workflow::Gitflow),
                develop_branch: Some("develop".to_owned()),
                ..ProjectOptions::default()
            },
        )
        .expect("应从远端 develop 识别 Gitflow");
    let feature = control
        .flow_add("product", FlowKind::Feature, "login")
        .expect("应从远端 develop 创建 feature");
    assert_eq!(feature.branch, "feature/login");
    assert_eq!(
        git(&repo, &["rev-parse", "feature/login"]),
        git(&repo, &["rev-parse", "origin/develop"])
    );
}

#[test]
fn clone_can_enable_gitflow_and_workflow_can_be_disabled() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    git(&upstream, &["branch", "develop"]);
    let mut control = init_control(&temp);
    let project = control
        .clone_project(
            upstream.to_str().expect("UTF-8 路径"),
            ProjectOptions {
                name: Some("cloned".to_owned()),
                workflow: Some(Workflow::Gitflow),
                develop_branch: Some("develop".to_owned()),
                ..ProjectOptions::default()
            },
        )
        .expect("clone 时应能启用 Gitflow");
    assert_eq!(project.workflow, Workflow::Gitflow);
    assert_eq!(project.develop_branch.as_deref(), Some("develop"));

    let project = control
        .set_project_workflow("cloned", Workflow::Trunk, None)
        .expect("应能关闭 Gitflow");
    assert_eq!(project.workflow, Workflow::Trunk);
    assert!(project.develop_branch.is_none());
}

#[test]
fn worktree_add_existing_branch_and_remove_keeps_branch() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("应为已有分支创建工作树");
    assert!(added.managed);
    assert_eq!(added.branch.as_deref(), Some("feature"));
    assert!(added.path.starts_with(control.root().join("worktrees")));
    assert!(added.path.join("README.md").is_file());

    let removed = control
        .worktree_remove("product", "feature", false)
        .expect("应能删除干净工作树");
    assert_eq!(removed.branch.as_deref(), Some("feature"));
    assert!(!removed.path.exists());
    assert_eq!(git(&repo, &["branch", "--list", "feature"]), "feature");
}

#[test]
fn worktree_add_new_branch_starts_from_default_branch() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "trunk");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let added = control
        .worktree_add(
            "product",
            "feat/new",
            &WorktreeAddOptions {
                new_branch: true,
                from: None,
            },
        )
        .expect("应能创建新分支与工作树");

    assert!(added.path.join("README.md").is_file());
    assert_eq!(
        git(&repo, &["rev-parse", "feat/new"]),
        git(&repo, &["rev-parse", "trunk"])
    );
}

#[test]
fn nested_branch_names_use_directory_hierarchy() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "foo/bar"]);
    git(&repo, &["branch", "foo-bar"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let first = control
        .worktree_add("product", "foo/bar", &WorktreeAddOptions::default())
        .expect("创建 foo/bar 工作树");
    let second = control
        .worktree_add("product", "foo-bar", &WorktreeAddOptions::default())
        .expect("创建 foo-bar 工作树");

    assert!(first.path.ends_with("worktrees/product/foo/bar"));
    assert!(
        first
            .path
            .parent()
            .is_some_and(|parent| { parent.ends_with("worktrees/product/foo") })
    );
    assert_eq!(
        second.path.file_name().and_then(|name| name.to_str()),
        Some("foo-bar")
    );
    assert_ne!(first.path, second.path);
    assert!(first.path.exists() && second.path.exists());
}

#[test]
fn worktree_add_rejects_path_overlap_with_existing_worktree() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let existing = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建 feature 工作树");
    assert!(existing.path.ends_with("worktrees/product/feature"));

    let error = control
        .worktree_add(
            "product",
            "feature/login",
            &WorktreeAddOptions {
                new_branch: true,
                from: None,
            },
        )
        .expect_err("不能把工作树创建在另一个工作树内部");
    assert!(matches!(error, GiftError::WorktreePathOverlaps(_, _)));
    assert!(
        !control
            .root()
            .join("worktrees/product/feature/login")
            .exists()
    );
}

#[test]
fn rehome_moves_legacy_tilde_worktree_to_branch_path() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feat/login"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let old = control.root().join("worktrees/product/feat~login");
    fs::create_dir_all(old.parent().expect("父目录")).expect("创建工作树父目录");
    git(
        &repo,
        &[
            "worktree",
            "add",
            old.to_str().expect("UTF-8 路径"),
            "feat/login",
        ],
    );

    let dry = control.rehome_worktrees("product", true).expect("dry-run");
    assert_eq!(dry.len(), 1);
    assert_eq!(
        dry[0].destination,
        control.root().join("worktrees/product/feat/login")
    );
    assert!(!dry[0].moved);
    assert!(old.exists());

    let moved = control.rehome_worktrees("product", false).expect("rehome");
    let new = control.root().join("worktrees/product/feat/login");
    assert_eq!(moved.len(), 1);
    assert!(moved[0].moved);
    assert!(!old.exists());
    assert!(new.exists());
    let rows = control.list_worktrees("product").expect("列出工作树");
    let row = rows
        .iter()
        .find(|row| row.branch.as_deref() == Some("feat/login"))
        .expect("工作树");
    assert_eq!(row.path, new);
    assert!(row.managed);
    assert_eq!(git(&new, &["status", "--porcelain"]), "");
}

#[test]
fn rehome_ignores_external_worktrees() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let outside = temp.path().join("outside");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/out",
            outside.to_str().expect("UTF-8 路径"),
        ],
    );
    let dry = control.rehome_worktrees("product", true).expect("dry-run");
    assert!(dry.is_empty());
    let moved = control.rehome_worktrees("product", false).expect("rehome");
    assert!(moved.is_empty());
    assert!(outside.is_dir());
    assert!(!control.root().join("worktrees/product/feat/out").exists());
}

#[test]
fn flow_uses_configured_prefix_and_accepts_prefixed_name() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let mut control = init_control(&temp);
    control
        .add_project(
            &repo,
            ProjectOptions {
                feature_prefix: Some("feat/".to_string()),
                ..ProjectOptions::default()
            },
        )
        .expect("登记项目");
    let feature = control
        .flow_add("product", FlowKind::Feature, "feat/login")
        .expect("创建 feature");
    assert_eq!(feature.branch, "feat/login");
    assert!(
        feature
            .worktree
            .path
            .ends_with("worktrees/product/feat/login")
    );

    let error = control
        .set_project_workflow_with_prefixes(
            "product",
            Workflow::Gitflow,
            Some("develop"),
            Some("feat"),
            None,
            None,
        )
        .expect_err("前缀必须以 / 结尾");
    assert!(matches!(error, GiftError::Other(_)));
}

#[test]
fn flow_inspect_reports_candidate_ahead_of_configured_integration() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "develop"]);
    git(&repo, &["branch", "dev"]);
    git(&repo, &["switch", "dev"]);
    write(&repo.join("dev.txt"), "dev\n");
    git(&repo, &["add", "dev.txt"]);
    git(&repo, &["commit", "-qm", "feat: dev work"]);
    git(&repo, &["switch", "main"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let diagnosis = control.flow_inspect("product").expect("诊断");
    assert!(diagnosis.integration_exists);
    let dev = diagnosis
        .candidates
        .iter()
        .find(|candidate| candidate.name == "dev")
        .expect("dev 候选");
    assert_eq!(dev.ahead_of_integration, Some(1));
    assert_eq!(dev.behind_integration, Some(0));
    assert!(
        diagnosis
            .warnings
            .iter()
            .any(|warning| warning.contains("领先 1 个提交"))
    );
}

#[test]
fn rehome_moves_submodule_worktree() {
    let temp = TempDir::new().expect("临时目录");
    let sub = make_repo(temp.path(), "sub", "main");
    let repo = make_repo(temp.path(), "product", "main");
    git(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub.to_str().expect("UTF-8 路径"),
            "vendor/sub",
        ],
    );
    git(&repo, &["add", ".gitmodules", "vendor/sub"]);
    git(&repo, &["commit", "-qm", "chore: 添加子模块"]);
    git(&repo, &["branch", "feat/sub"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let old = control.root().join("worktrees/product/feat~sub");
    fs::create_dir_all(old.parent().expect("父目录")).expect("创建工作树父目录");
    git(
        &repo,
        &[
            "worktree",
            "add",
            old.to_str().expect("UTF-8 路径"),
            "feat/sub",
        ],
    );
    git(
        &old,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--recursive",
        ],
    );

    let moved = control.rehome_worktrees("product", false).expect("rehome");
    let new = control.root().join("worktrees/product/feat/sub");
    assert_eq!(moved.len(), 1);
    assert!(moved[0].moved);
    assert!(!old.exists());
    assert!(new.join("vendor/sub/README.md").is_file());
    assert_eq!(git(&new, &["status", "--porcelain"]), "");
    let status = git(&new, &["submodule", "status", "--recursive"]);
    assert!(status.contains("vendor/sub"));
}

#[test]
fn worktree_add_requires_explicit_new_and_rejects_existing_new() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let missing = control
        .worktree_add("product", "missing", &WorktreeAddOptions::default())
        .expect_err("缺失分支不应隐式创建");
    assert!(matches!(missing, GiftError::BranchNotFound { .. }));

    let existing = control
        .worktree_add(
            "product",
            "feature",
            &WorktreeAddOptions {
                new_branch: true,
                from: None,
            },
        )
        .expect_err("已有分支不应带 --new");
    assert!(matches!(existing, GiftError::BranchExists { .. }));
}

#[test]
fn worktree_remove_rejects_dirty_without_force_and_keeps_branch() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");
    write(&added.path.join("README.md"), "dirty\n");

    let error = control
        .worktree_remove("product", "feature", false)
        .expect_err("脏工作树应被拒绝");
    assert!(matches!(error, GiftError::WorktreeDirty(_)));
    assert!(added.path.exists());

    control
        .worktree_remove("product", "feature", true)
        .expect("显式 --force 应能删除");
    assert!(!added.path.exists());
    assert_eq!(git(&repo, &["branch", "--list", "feature"]), "feature");
}

#[test]
fn worktree_remove_rejects_worktree_outside_managed_root() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "external"]);
    let manual = temp.path().join("manual-external");
    git(
        &repo,
        &[
            "worktree",
            "add",
            manual.to_str().expect("UTF-8 路径"),
            "external",
        ],
    );
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let rows = control.list_worktrees("product").expect("列出工作树");
    let external = rows
        .iter()
        .find(|row| row.branch.as_deref() == Some("external"))
        .expect("应看到外部工作树");
    assert!(!external.managed);

    let error = control
        .worktree_remove("product", "external", false)
        .expect_err("外部工作树不应由本工具删除");
    assert!(matches!(error, GiftError::WorktreeNotManaged(_)));
    assert!(manual.exists());
}

#[test]
fn worktree_remove_rejects_merge_in_progress_even_with_force() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");
    let merge_head = git(&added.path, &["rev-parse", "--git-path", "MERGE_HEAD"]);
    let merge_head = if Path::new(&merge_head).is_absolute() {
        PathBuf::from(merge_head)
    } else {
        added.path.join(merge_head)
    };
    write(&merge_head, "");

    let error = control
        .worktree_remove("product", "feature", true)
        .expect_err("合并中的工作树不应删除");
    assert!(matches!(error, GiftError::WorktreeOperationInProgress(_)));
    assert!(added.path.exists());
}

#[test]
fn project_remove_requires_managed_worktrees_removed_and_never_deletes_repo() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");

    let error = control
        .remove_project("product")
        .expect_err("还有工作树时不应移除登记");
    assert!(matches!(error, GiftError::ProjectHasWorktrees(_, _)));

    control
        .worktree_remove("product", "feature", false)
        .expect("删除工作树");
    control.remove_project("product").expect("移除登记");
    assert!(control.projects().expect("列出项目").is_empty());
    assert!(repo.join(".git").exists(), "原仓库必须保留");
}

#[test]
fn multiple_projects_are_isolated() {
    let temp = TempDir::new().expect("临时目录");
    let first = make_repo(temp.path(), "first", "trunk");
    let second = make_repo(temp.path(), "second", "main");
    git(&first, &["branch", "topic"]);
    git(&second, &["branch", "topic"]);
    let mut control = init_control(&temp);
    control
        .add_project(&first, ProjectOptions::default())
        .expect("登记 first");
    control
        .add_project(&second, ProjectOptions::default())
        .expect("登记 second");

    let a = control
        .worktree_add("first", "topic", &WorktreeAddOptions::default())
        .expect("first 工作树");
    let b = control
        .worktree_add("second", "topic", &WorktreeAddOptions::default())
        .expect("second 工作树");
    assert_ne!(a.path, b.path);
    assert!(a.path.starts_with(control.root().join("worktrees/first")));
    assert!(b.path.starts_with(control.root().join("worktrees/second")));

    control
        .worktree_remove("first", "topic", false)
        .expect("删除 first 工作树");
    assert!(!a.path.exists());
    assert!(b.path.exists());
    assert_eq!(control.projects().expect("列出项目").len(), 2);
}

#[test]
fn bare_repo_can_be_registered_and_host_worktrees() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    git(&upstream, &["branch", "topic"]);
    let bare = temp.path().join("upstream.git");
    git(
        temp.path(),
        &[
            "clone",
            "-q",
            "--bare",
            upstream.to_str().expect("UTF-8 路径"),
            bare.to_str().expect("UTF-8 路径"),
        ],
    );
    let mut control = init_control(&temp);
    control
        .add_project(&bare, ProjectOptions::default())
        .expect("应能登记 bare 仓库");
    let added = control
        .worktree_add("upstream_git", "topic", &WorktreeAddOptions::default())
        .expect("bare 仓库也应能创建工作树");
    assert!(added.path.join("README.md").is_file());
    control
        .worktree_remove("upstream_git", "topic", false)
        .expect("删除工作树");
}

#[test]
fn status_reports_dirty_worktrees() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");
    write(&added.path.join("README.md"), "changed\n");

    let statuses = control.project_status(Some("product")).expect("状态");
    let main = statuses[0]
        .worktrees
        .iter()
        .find(|row| row.branch.as_deref() == Some("main"))
        .expect("应包含主检出");
    assert!(main.primary);
    let feature = statuses[0]
        .worktrees
        .iter()
        .find(|row| row.branch.as_deref() == Some("feature"))
        .expect("应包含 feature");
    assert_eq!(feature.dirty, Some(true));
}

#[test]
fn migrate_moves_repo_into_projects_and_marks_managed() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let result = control
        .migrate_project("product", false, false)
        .expect("应能迁移仓库");

    assert!(result.moved);
    assert_eq!(result.ownership_before, Ownership::Adopted);
    assert_eq!(result.destination, control.root().join("projects/product"));
    assert!(!repo.exists());
    assert!(result.destination.join(".git").exists());
    let project = control.project("product").expect("迁移后的项目");
    assert_eq!(project.ownership, Ownership::Managed);
    assert_eq!(project.path, result.destination);

    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("迁移后仍能创建工作树");
    assert!(
        added
            .path
            .starts_with(control.root().join("worktrees/product"))
    );
}

#[test]
fn migrate_moves_linked_worktree_into_project_worktree_root() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let manual = temp.path().join("manual-worktree");
    git(
        &repo,
        &[
            "worktree",
            "add",
            manual.to_str().expect("UTF-8 路径"),
            "feature",
        ],
    );
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let dry = control
        .migrate_project("product", false, true)
        .expect("dry-run 应报告工作树迁移计划");
    assert!(dry.dry_run);
    assert_eq!(dry.worktree_moves.len(), 1);
    assert_eq!(dry.worktree_moves[0].branch.as_deref(), Some("feature"));
    assert!(!dry.worktree_moves[0].moved);
    assert!(manual.exists());
    assert!(repo.exists());

    let result = control
        .migrate_project("product", false, false)
        .expect("应能迁移含链接工作树的仓库");
    let target = control.root().join("worktrees/product/feature");
    assert!(result.moved);
    assert_eq!(result.worktree_moves.len(), 1);
    assert!(result.worktree_moves[0].moved);
    assert_eq!(result.worktree_moves[0].destination, target);
    assert!(!manual.exists());
    assert!(!repo.exists());
    assert!(target.join("README.md").is_file());

    let project = control.project("product").expect("迁移后的项目");
    assert_eq!(project.ownership, Ownership::Managed);
    let listed = git(&project.path, &["worktree", "list", "--porcelain"]);
    assert!(listed.contains(target.to_str().expect("UTF-8 路径")));

    let statuses = control.project_status(Some("product")).expect("状态");
    let feature = statuses[0]
        .worktrees
        .iter()
        .find(|row| row.branch.as_deref() == Some("feature"))
        .expect("迁移后仍应看到 feature 工作树");
    assert!(feature.managed);
    assert_eq!(feature.dirty, Some(false));
}

#[test]
fn migrate_moves_linked_worktree_nested_inside_main_repo() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feat/nested"]);
    write(&repo.join(".git/info/exclude"), ".agents/\n");
    let nested = repo.join(".agents/worktrees/feat/nested");
    fs::create_dir_all(nested.parent().expect("父目录")).expect("创建工作树父目录");
    git(
        &repo,
        &[
            "worktree",
            "add",
            nested.to_str().expect("UTF-8 路径"),
            "feat/nested",
        ],
    );
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let result = control
        .migrate_project("product", false, false)
        .expect("应能把主仓库内部的工作树移出");
    let target = control.root().join("worktrees/product/feat/nested");
    assert_eq!(result.worktree_moves.len(), 1);
    assert_eq!(result.worktree_moves[0].destination, target);
    assert!(!nested.exists());
    assert!(target.join("README.md").is_file());
    assert!(!repo.exists());

    let project = control.project("product").expect("迁移后的项目");
    let listed = git(&project.path, &["worktree", "list", "--porcelain"]);
    assert!(listed.contains(target.to_str().expect("UTF-8 路径")));
    assert!(!listed.contains(nested.to_str().expect("UTF-8 路径")));
}

#[test]
fn migrate_moves_linked_worktree_with_submodules_and_nested_submodule() {
    let temp = TempDir::new().expect("临时目录");
    let nested = make_repo(temp.path(), "nested", "main");
    let sub = make_repo(temp.path(), "sub", "main");
    git(
        &sub,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            nested.to_str().expect("UTF-8 路径"),
            "nested",
        ],
    );
    git(&sub, &["add", ".gitmodules", "nested"]);
    git(&sub, &["commit", "-qm", "chore: 添加嵌套子模块"]);

    let repo = make_repo(temp.path(), "product", "main");
    git(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub.to_str().expect("UTF-8 路径"),
            "vendor/sub",
        ],
    );
    git(&repo, &["add", ".gitmodules", "vendor/sub"]);
    git(&repo, &["commit", "-qm", "chore: 添加子模块"]);
    git(&repo, &["branch", "feature"]);
    let manual = temp.path().join("manual-worktree");
    git(
        &repo,
        &[
            "worktree",
            "add",
            manual.to_str().expect("UTF-8 路径"),
            "feature",
        ],
    );
    git(
        &manual,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--recursive",
        ],
    );
    assert!(manual.join("vendor/sub/nested/README.md").is_file());

    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let result = control
        .migrate_project("product", false, false)
        .expect("应能迁移含子模块的链接工作树");
    let target = control.root().join("worktrees/product/feature");
    assert_eq!(result.worktree_moves.len(), 1);
    assert!(result.worktree_moves[0].moved);
    assert_eq!(result.worktree_moves[0].destination, target);
    assert!(!manual.exists());
    assert!(target.join("vendor/sub/README.md").is_file());
    assert!(target.join("vendor/sub/nested/README.md").is_file());
    assert_eq!(git(&target, &["status", "--porcelain"]), "");
    let status = git(&target, &["submodule", "status", "--recursive"]);
    assert!(status.contains("vendor/sub"));
    assert!(status.contains("nested"));

    let project = control.project("product").expect("迁移后的项目");
    let listed = git(&project.path, &["worktree", "list", "--porcelain"]);
    assert!(listed.contains(target.to_str().expect("UTF-8 路径")));
}

#[test]
fn migrate_keeps_managed_worktree_in_place_and_repairs_metadata() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let worktree = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("先创建工作树");

    let result = control
        .migrate_project("product", false, false)
        .expect("应能迁移并保留已在工作树根下的工作树");
    assert_eq!(result.worktree_moves.len(), 1);
    assert!(!result.worktree_moves[0].moved);
    assert_eq!(result.worktree_moves[0].destination, worktree.path);
    assert!(worktree.path.join("README.md").is_file());
    assert!(!repo.exists());

    let project = control.project("product").expect("迁移后的项目");
    let listed = git(&project.path, &["worktree", "list", "--porcelain"]);
    assert!(listed.contains(worktree.path.to_str().expect("UTF-8 路径")));
    assert_eq!(
        git(&worktree.path, &["status", "--porcelain"]),
        "",
        "工作树元数据应可读"
    );
}

#[test]
fn migrate_refuses_dirty_linked_worktree_without_force() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let manual = temp.path().join("manual-worktree");
    git(
        &repo,
        &[
            "worktree",
            "add",
            manual.to_str().expect("UTF-8 路径"),
            "feature",
        ],
    );
    write(&manual.join("README.md"), "dirty worktree\n");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let error = control
        .migrate_project("product", false, false)
        .expect_err("脏链接工作树默认不迁移");
    assert!(matches!(error, GiftError::WorktreeDirty(_)));
    assert!(repo.exists());
    assert!(manual.exists());

    control
        .migrate_project("product", true, false)
        .expect("显式 --force 应能迁移");
    let target = control.root().join("worktrees/product/feature");
    assert_eq!(
        fs::read_to_string(target.join("README.md")).expect("读取改动"),
        "dirty worktree\n"
    );
    assert!(!manual.exists());
}

#[test]
fn migrate_refuses_linked_worktree_target_collision() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let manual = temp.path().join("manual-worktree");
    git(
        &repo,
        &[
            "worktree",
            "add",
            manual.to_str().expect("UTF-8 路径"),
            "feature",
        ],
    );
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let target = control.root().join("worktrees/product/feature");
    fs::create_dir_all(&target).expect("预置冲突目标");

    let error = control
        .migrate_project("product", false, false)
        .expect_err("目标冲突时不应迁移");
    assert!(matches!(error, GiftError::WorktreePathExists(_)));
    assert!(repo.exists());
    assert!(manual.exists());
    assert!(!target.join("README.md").exists());
}

#[test]
fn directory_add_registers_without_moving_and_remove_keeps_content() {
    let temp = TempDir::new().expect("临时目录");
    let mut control = init_control(&temp);
    let misc = control.root().join("misc");
    fs::create_dir_all(&misc).expect("创建用户目录");
    write(&misc.join("notes.txt"), "keep\n");

    let summary = control
        .add_directory(
            &misc,
            DirectoryOptions {
                name: Some("misc".to_owned()),
            },
        )
        .expect("登记用户目录");
    assert_eq!(summary.id, "misc");
    assert_eq!(summary.path, misc);

    let listed = control.directories().expect("列出用户目录");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, misc);
    let manifest = fs::read_to_string(control.manifest_path()).expect("读取清单");
    assert!(manifest.contains("[directories.misc]"));
    assert!(manifest.contains("path = \"misc\""));

    control.remove_directory("misc").expect("移除用户目录登记");
    assert_eq!(
        fs::read_to_string(misc.join("notes.txt")).expect("内容保留"),
        "keep\n"
    );
    assert!(control.directories().expect("列出用户目录").is_empty());
    assert!(matches!(
        control.remove_directory("misc"),
        Err(GiftError::DirectoryNotFound(_))
    ));
}

#[test]
fn directory_add_rejects_reserved_overlap_and_outside_paths() {
    let temp = TempDir::new().expect("临时目录");
    let mut control = init_control(&temp);
    let repo = make_repo(control.root(), "adopted", "main");
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let inside_project = repo.join("docs");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&inside_project).expect("创建项目内目录");
    fs::create_dir_all(&outside).expect("创建控制目录外目录");
    let cases = [
        control.root().to_path_buf(),
        control.root().join(".gift"),
        control.root().join("projects"),
        control.root().join("worktrees"),
        repo.clone(),
        inside_project,
        outside,
    ];
    for case in cases {
        let error = control
            .add_directory(&case, DirectoryOptions::default())
            .expect_err("保留目录、项目路径和控制目录外路径都应被拒绝");
        assert!(
            matches!(error, GiftError::DirectoryNotAllowed(_, _)),
            "路径 {} 的错误类型不对：{error}",
            case.display()
        );
    }
    assert!(control.directories().expect("用户目录").is_empty());
}

#[test]
fn project_add_rejects_path_inside_user_directory() {
    let temp = TempDir::new().expect("临时目录");
    let mut control = init_control(&temp);
    let misc = control.root().join("misc");
    fs::create_dir_all(&misc).expect("创建用户目录");
    control
        .add_directory(
            &misc,
            DirectoryOptions {
                name: Some("misc".to_owned()),
            },
        )
        .expect("登记用户目录");
    let repo = make_repo(&misc, "repo", "main");

    let error = control
        .add_project(&repo, ProjectOptions::default())
        .expect_err("项目不能位于用户目录内");
    assert!(matches!(error, GiftError::ProjectOverlapsDirectory(_, _)));
    assert!(control.projects().expect("项目").is_empty());
}

#[test]
fn doctor_reports_missing_user_directory() {
    let temp = TempDir::new().expect("临时目录");
    let mut control = init_control(&temp);
    let misc = control.root().join("misc");
    fs::create_dir_all(&misc).expect("创建用户目录");
    control
        .add_directory(
            &misc,
            DirectoryOptions {
                name: Some("misc".to_owned()),
            },
        )
        .expect("登记用户目录");

    let healthy = control.doctor();
    let check = healthy
        .checks
        .iter()
        .find(|check| check.name == "用户目录 misc")
        .expect("应有用户目录检查");
    assert_eq!(check.status, DoctorStatus::Ok);

    fs::remove_dir_all(&misc).expect("删除用户目录");
    let report = control.doctor();
    let check = report
        .checks
        .iter()
        .find(|check| check.name == "用户目录 misc")
        .expect("应有用户目录检查");
    assert_eq!(check.status, DoctorStatus::Warning);
}

#[test]
fn migrate_refuses_dirty_without_force_and_force_moves() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    write(&repo.join("README.md"), "dirty\n");

    let error = control
        .migrate_project("product", false, false)
        .expect_err("脏仓库默认不迁移");
    assert!(matches!(error, GiftError::WorktreeDirty(_)));
    assert!(repo.exists());

    control
        .migrate_project("product", true, false)
        .expect("显式 --force 应能迁移");
    assert!(!repo.exists());
    assert_eq!(
        control.project("product").expect("项目").ownership,
        Ownership::Managed
    );
}

#[test]
fn migrate_refuses_submodule_checkout() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    let super_repo = make_repo(temp.path(), "super", "main");
    git(
        &super_repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            upstream.to_str().expect("UTF-8 路径"),
            "vendor/sub",
        ],
    );
    git(&super_repo, &["commit", "-qm", "chore: 添加子模块"]);
    git(
        &super_repo,
        &["submodule", "update", "--init", "--recursive"],
    );
    let submodule = super_repo.join("vendor/sub");
    let mut control = init_control(&temp);
    control
        .add_project(&submodule, ProjectOptions::default())
        .expect("应能登记子模块检出");

    let error = control
        .migrate_project("sub", false, false)
        .expect_err("子模块检出不应迁移");
    assert!(matches!(error, GiftError::CannotMigrateSubmodule(_)));
    assert!(submodule.exists());
}

#[test]
fn migrate_parent_repo_with_initialized_submodule() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    let super_repo = make_repo(temp.path(), "super", "main");
    git(
        &super_repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            upstream.to_str().expect("UTF-8 路径"),
            "vendor/sub",
        ],
    );
    git(&super_repo, &["commit", "-qm", "chore: 添加子模块"]);
    git(
        &super_repo,
        &["submodule", "update", "--init", "--recursive"],
    );
    let mut control = init_control(&temp);
    control
        .add_project(&super_repo, ProjectOptions::default())
        .expect("登记父仓库");

    let result = control
        .migrate_project("super", false, false)
        .expect("带子模块的父仓库应能迁移");
    assert!(result.moved);
    assert!(result.destination.join("vendor/sub/.git").exists());
    assert_eq!(
        git(&result.destination, &["submodule", "status"])
            .lines()
            .count(),
        1
    );
    assert!(git(&result.destination, &["status", "--porcelain"]).is_empty());
}

#[test]
fn migrate_warns_about_relative_remote() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["remote", "add", "upstream", "../upstream"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let result = control
        .migrate_project("product", false, true)
        .expect("dry-run 应成功");
    assert!(result.dry_run && result.moved);
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("相对路径")),
        "应提示相对远端路径：{:?}",
        result.warnings
    );
}

#[test]
fn migrate_already_managed_is_noop() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    let mut control = init_control(&temp);
    control
        .clone_project(
            upstream.to_str().expect("UTF-8 路径"),
            ProjectOptions {
                name: Some("cloned".to_owned()),
                ..ProjectOptions::default()
            },
        )
        .expect("clone 项目");

    let result = control
        .migrate_project("cloned", false, false)
        .expect("已 managed 应是 no-op");
    assert!(!result.moved);
    assert_eq!(result.ownership_before, Ownership::Managed);
}

#[test]
fn stale_rebase_head_without_rebase_directory_does_not_block_migration() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    write(&repo.join(".git/REBASE_HEAD"), "stale\n");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let result = control
        .migrate_project("product", false, false)
        .expect("残留 REBASE_HEAD 不应阻止迁移");
    assert!(result.moved);
    assert!(result.destination.join(".git/REBASE_HEAD").exists());
}

#[test]
fn clone_failure_with_invalid_default_branch_leaves_no_project_dir() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    let mut control = init_control(&temp);

    let error = control
        .clone_project(
            upstream.to_str().expect("UTF-8 路径"),
            ProjectOptions {
                name: Some("cloned".to_string()),
                default_branch: Some("does-not-exist".to_string()),
                ..ProjectOptions::default()
            },
        )
        .expect_err("不存在的默认分支应让 clone 失败");
    assert!(matches!(error, GiftError::BranchNotFound { .. }));
    assert!(
        !control.root().join("projects/cloned").exists(),
        "失败后不应留下半成品项目目录"
    );
    assert!(control.projects().expect("列出项目").is_empty());
}

#[test]
fn clone_does_not_delete_a_preexisting_destination() {
    let temp = TempDir::new().expect("临时目录");
    let upstream = make_repo(temp.path(), "upstream", "main");
    let mut control = init_control(&temp);
    let destination = control.root().join("projects/cloned");
    write(&destination.join("keep.txt"), "keep\n");

    let error = control
        .clone_project(
            upstream.to_str().expect("UTF-8 路径"),
            ProjectOptions {
                name: Some("cloned".to_string()),
                ..ProjectOptions::default()
            },
        )
        .expect_err("目标已存在时应拒绝");
    assert!(matches!(error, GiftError::DestinationExists(_)));
    assert!(destination.join("keep.txt").is_file());
}

#[test]
fn project_remove_force_cleans_missing_repo_registration() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    fs::remove_dir_all(&repo).expect("删除测试仓库");

    control
        .remove_project_force("product", false)
        .expect_err("仓库不可读时默认应拒绝");
    assert_eq!(control.projects().expect("列出项目").len(), 1);

    control
        .remove_project_force("product", true)
        .expect("显式 force 应能移除失效登记");
    assert!(control.projects().expect("列出项目").is_empty());
}

#[test]
fn project_remove_force_allows_managed_worktrees_without_deleting_data() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");

    control
        .remove_project_force("product", true)
        .expect("显式 force 应能移除登记");
    assert!(control.projects().expect("列出项目").is_empty());
    assert!(repo.join(".git").exists());
    assert!(added.path.exists(), "force 也不应删除工作树数据");
}

#[test]
fn revert_and_sequencer_are_detected_as_in_progress() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");
    let git_dir = PathBuf::from(git(&added.path, &["rev-parse", "--absolute-git-dir"]));

    write(&git_dir.join("REVERT_HEAD"), "");
    let error = control
        .worktree_remove("product", "feature", true)
        .expect_err("revert 中的工作树不应删除");
    assert!(matches!(error, GiftError::WorktreeOperationInProgress(_)));
    assert!(added.path.exists());
    fs::remove_file(git_dir.join("REVERT_HEAD")).expect("删除 REVERT_HEAD");

    fs::create_dir_all(git_dir.join("sequencer")).expect("创建 sequencer");
    let error = control
        .worktree_remove("product", "feature", true)
        .expect_err("sequencer 中的工作树不应删除");
    assert!(matches!(error, GiftError::WorktreeOperationInProgress(_)));
    assert!(added.path.exists());
}

#[test]
fn primary_checkout_under_worktree_root_is_not_managed() {
    let temp = TempDir::new().expect("临时目录");
    let mut control = init_control(&temp);
    let repo = make_repo(&control.root().join("worktrees/demo"), "main", "main");
    let project = control
        .add_project(
            &repo,
            ProjectOptions {
                name: Some("demo".to_string()),
                ..ProjectOptions::default()
            },
        )
        .expect("登记项目");
    assert_eq!(project.worktree_root, control.root().join("worktrees/demo"));
    let rows = control.list_worktrees("demo").expect("列出工作树");
    let primary = rows.iter().find(|row| row.primary).expect("应有主检出");
    assert!(!primary.managed, "主检出不能被标记为工具管理");
    let error = control
        .worktree_remove("demo", "main", false)
        .expect_err("主检出不应被删除");
    assert!(matches!(error, GiftError::WorktreeNotManaged(_)));
}

#[test]
fn path_with_trailing_space_is_not_trimmed() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product ", "main");
    let mut control = init_control(&temp);
    let project = control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记带尾随空格的仓库");
    assert_eq!(project.path, repo.canonicalize().expect("仓库路径"));
}

#[test]
fn status_reports_changes_and_upstream_details() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");
    assert_eq!(
        control
            .worktree_path("product", "feature")
            .expect("工作树路径"),
        added.path
    );

    git(
        &added.path,
        &["branch", "--set-upstream-to=main", "feature"],
    );
    write(&added.path.join("ahead.txt"), "ahead\n");
    git(&added.path, &["add", "ahead.txt"]);
    git(&added.path, &["commit", "-qm", "feat: ahead"]);
    write(&added.path.join("README.md"), "dirty\n");

    let rows = control.list_worktrees("product").expect("列出工作树");
    let feature = rows
        .iter()
        .find(|row| row.branch.as_deref() == Some("feature"))
        .expect("应包含 feature");
    assert_eq!(feature.upstream.as_deref(), Some("main"));
    assert_eq!(feature.ahead, Some(1));
    assert_eq!(feature.behind, Some(0));
    assert_eq!(feature.dirty, Some(true));
    let changes = feature.changes.as_ref().expect("应有改动统计");
    assert_eq!(changes.unstaged, 1);
    assert_eq!(changes.staged, 0);
}

#[test]
fn worktree_remove_check_does_not_delete() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");

    let checked = control
        .worktree_remove_check("product", "feature", false)
        .expect("dry-run 检查");
    assert_eq!(checked.path, added.path);
    assert!(added.path.exists(), "检查不应删除工作树");
}

#[test]
fn prune_removes_managed_stale_metadata() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let added = control
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect("创建工作树");
    fs::remove_dir_all(&added.path).expect("删除工作树目录");

    let dry_run = control
        .prune_worktrees("product", true)
        .expect("prune dry-run");
    assert!(!dry_run.is_empty(), "应报告可清理的元数据");
    assert!(
        control
            .list_worktrees("product")
            .expect("列出工作树")
            .iter()
            .any(|row| row.prunable)
    );
    control
        .prune_worktrees("product", false)
        .expect("prune 实际清理");
    assert!(
        !control
            .list_worktrees("product")
            .expect("列出工作树")
            .iter()
            .any(|row| row.prunable)
    );
}

#[test]
fn doctor_reports_healthy_and_broken_projects() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");

    let report = control.doctor();
    assert!(
        !report.has_errors(),
        "健康项目不应有错误：{:?}",
        report.checks
    );
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.name == "Git" && check.status == DoctorStatus::Ok)
    );

    fs::remove_dir_all(&repo).expect("删除测试仓库");
    let report = control.doctor();
    assert!(report.has_errors());
    assert!(
        report
            .checks
            .iter()
            .any(|check| { check.name == "项目 product" && check.status == DoctorStatus::Error })
    );
}

#[test]
fn stale_controller_cannot_add_worktree_after_project_removed() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let mut remover = init_control(&temp);
    remover
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let creator = Controller::open(remover.root()).expect("打开第二个控制器");

    remover.remove_project("product").expect("移除登记");
    let error = creator
        .worktree_add("product", "feature", &WorktreeAddOptions::default())
        .expect_err("已移除的项目不应还能创建工作树");
    assert!(matches!(error, GiftError::ProjectNotFound(_)));
    assert!(!remover.root().join("worktrees/product/feature").exists());
}

#[test]
fn group_registration_validates_projects_and_removes_only_metadata() {
    let temp = TempDir::new().expect("临时目录");
    let one = make_repo(temp.path(), "one", "main");
    let two = make_repo(temp.path(), "two", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&one, ProjectOptions::default())
        .expect("登记 one");
    control
        .add_project(&two, ProjectOptions::default())
        .expect("登记 two");

    let group = control
        .add_group(
            "product",
            Some(" 产品组 ".to_string()),
            vec!["one".to_string(), "two".to_string()],
        )
        .expect("登记项目组");
    assert_eq!(group.description.as_deref(), Some("产品组"));
    assert_eq!(group.projects, vec!["one", "two"]);
    assert!(matches!(
        control.add_group("product", None, vec!["one".to_string()]),
        Err(GiftError::GroupExists(_))
    ));
    assert!(matches!(
        control.add_group("bad", None, vec!["missing".to_string()]),
        Err(GiftError::ProjectNotFound(_))
    ));
    control.remove_group("product").expect("移除项目组");
    assert!(matches!(
        control.group("product"),
        Err(GiftError::GroupNotFound(_))
    ));
    assert!(one.is_dir() && two.is_dir());
}

#[test]
fn task_discover_adopts_attaches_and_reports_status() {
    use gift_core::model::CandidateKind;
    let temp = TempDir::new().expect("临时目录");
    let one = make_repo(temp.path(), "one", "main");
    let two = make_repo(temp.path(), "two", "main");
    let three = make_repo(temp.path(), "three", "main");
    let mut control = init_control(&temp);
    for repo in [&one, &two, &three] {
        control
            .add_project(repo, ProjectOptions::default())
            .expect("登记项目");
        git(repo, &["branch", "feat/shared"]);
    }
    for (project, repo) in [("one", &one), ("two", &two)] {
        let path = control
            .root()
            .join("worktrees")
            .join(project)
            .join("feat/shared");
        fs::create_dir_all(path.parent().expect("父目录")).expect("创建工作树父目录");
        git(
            repo,
            &[
                "worktree",
                "add",
                path.to_str().expect("路径"),
                "feat/shared",
            ],
        );
    }
    let candidates = control.discover_tasks().expect("发现候选");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].branch, "feat/shared");
    assert_eq!(candidates[0].projects.len(), 2);
    assert_eq!(candidates[0].kind, CandidateKind::New);

    let task = control
        .adopt_task(
            "shared",
            "feat/shared",
            vec!["one".to_string(), "two".to_string()],
            Some("跨仓库任务".to_string()),
        )
        .expect("关联任务");
    assert_eq!(task.worktrees.len(), 2);
    assert_eq!(task.description.as_deref(), Some("跨仓库任务"));
    assert_eq!(
        control.discover_tasks().unwrap()[0].kind,
        CandidateKind::Registered
    );

    let path = control.root().join("worktrees/three/feat/shared");
    fs::create_dir_all(path.parent().expect("父目录")).expect("创建工作树父目录");
    git(
        &three,
        &[
            "worktree",
            "add",
            path.to_str().expect("路径"),
            "feat/shared",
        ],
    );
    let partial = control.discover_tasks().unwrap();
    assert_eq!(partial[0].kind, CandidateKind::Extend);
    assert_eq!(partial[0].missing, ["three"]);
    assert_eq!(partial[0].tasks, ["shared"]);
    control
        .adopt_task("another", "feat/shared", vec!["three".into()], None)
        .unwrap();
    let conflict = control.discover_tasks().unwrap();
    assert_eq!(conflict[0].kind, CandidateKind::Conflict);
    assert_eq!(conflict[0].tasks, ["another", "shared"]);
    control.remove_task("another").unwrap();
    let attached = control
        .attach_task("shared", "three", "feat/shared")
        .expect("追加项目");
    assert_eq!(attached.worktrees.len(), 3);
    let statuses = control.task_status(Some("shared")).expect("任务状态");
    assert_eq!(statuses[0].worktrees.len(), 3);
    assert!(statuses[0].warnings.is_empty());
    let archived = control.archive_task("shared", true).expect("归档");
    assert!(archived.archived);
    control.remove_task("shared").expect("移除任务登记");
    assert!(one.is_dir() && two.is_dir() && three.is_dir());
}

#[test]
fn task_create_uses_prefixes_and_rolls_back_on_partial_failure() {
    let temp = TempDir::new().expect("临时目录");
    let one = make_repo(temp.path(), "one", "main");
    let two = make_repo(temp.path(), "two", "main");
    let three = make_repo(temp.path(), "three", "main");
    let mut control = init_control(&temp);
    for repo in [&one, &two] {
        control
            .add_project(
                repo,
                ProjectOptions {
                    feature_prefix: Some("feat/".to_string()),
                    ..ProjectOptions::default()
                },
            )
            .expect("登记 Gitflow 项目");
    }
    control
        .add_project(
            &three,
            ProjectOptions {
                workflow: Some(Workflow::Trunk),
                ..ProjectOptions::default()
            },
        )
        .expect("登记 trunk 项目");
    let task = control
        .create_task(
            "login",
            None,
            vec!["one".to_string(), "two".to_string()],
            FlowKind::Feature,
        )
        .expect("创建任务");
    assert_eq!(task.worktrees.len(), 2);
    assert!(task.worktrees.iter().all(|row| row.branch == "feat/login"));
    assert!(control.root().join("worktrees/one/feat/login").is_dir());
    assert!(control.root().join("worktrees/two/feat/login").is_dir());

    let error = control
        .create_task(
            "broken",
            None,
            vec!["one".to_string(), "three".to_string()],
            FlowKind::Feature,
        )
        .expect_err("trunk 项目应使任务创建失败");
    assert!(matches!(error, GiftError::WorkflowNotGitflow(_)));
    assert!(!control.root().join("worktrees/one/feat/broken").exists());
    assert!(git(&one, &["branch", "--list", "feat/broken"]).is_empty());
    assert!(matches!(
        control.task("broken"),
        Err(GiftError::TaskNotFound(_))
    ));
}

#[test]
fn project_remove_refuses_group_or_task_references() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "one", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    control
        .add_group("product", None, vec!["one".to_string()])
        .expect("登记项目组");
    control
        .create_task("login", None, vec!["one".to_string()], FlowKind::Feature)
        .expect("创建任务");
    let error = control
        .remove_project_force("one", true)
        .expect_err("被引用时不能移除项目");
    assert!(matches!(error, GiftError::ProjectReferenced { .. }));
    assert!(control.project("one").is_ok());

    control.remove_task("login").expect("移除任务登记");
    control.remove_group("product").expect("移除项目组登记");
    control
        .remove_project_force("one", true)
        .expect("引用解除后可以移除登记");
    assert!(repo.is_dir());
}

#[test]
fn ensure_worktree_is_idempotent_and_reuses_existing_branch() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "one", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    let first = control
        .ensure_worktree("one", "feat/new", None)
        .expect("首次确保工作树");
    assert!(first.created);
    let second = control
        .ensure_worktree("one", "feat/new", Some("develop"))
        .expect("重复确保工作树");
    assert!(!second.created);
    assert_eq!(first.worktree.path, second.worktree.path);

    git(&repo, &["branch", "feat/existing"]);
    let existing = control
        .ensure_worktree("one", "feat/existing", None)
        .expect("为已有分支创建缺失工作树");
    assert!(existing.created);
    assert!(existing.worktree.path.is_dir());
    assert_eq!(
        git(&repo, &["rev-parse", "feat/existing"]),
        git(&repo, &["rev-parse", "main"])
    );
}

#[test]
fn locate_context_and_task_path_identify_worktree_and_task() {
    let temp = TempDir::new().expect("临时目录");
    let one = make_repo(temp.path(), "one", "main");
    let two = make_repo(temp.path(), "two", "main");
    let mut control = init_control(&temp);
    for repo in [&one, &two] {
        control
            .add_project(repo, ProjectOptions::default())
            .expect("登记项目");
    }
    control
        .add_group("product", None, vec!["one".to_string(), "two".to_string()])
        .expect("登记项目组");
    let task = control
        .create_task(
            "login",
            None,
            vec!["one".to_string(), "two".to_string()],
            FlowKind::Feature,
        )
        .expect("创建任务");
    let path = task
        .worktrees
        .iter()
        .find(|row| row.project == "one")
        .map(|row| control.root().join("worktrees/one").join(&row.branch))
        .expect("项目一关系");
    let nested = path.join("src");
    fs::create_dir_all(&nested).expect("创建嵌套目录");
    let location = control.locate(&nested).expect("定位").expect("当前位置");
    assert_eq!(location.project, "one");
    assert_eq!(location.branch.as_deref(), Some("feature/login"));
    assert_eq!(location.task.as_deref(), Some("login"));
    assert_eq!(location.groups, vec!["product"]);

    let primary = control.locate(&one).expect("定位主检出").expect("主检出");
    assert!(primary.primary);
    assert!(primary.task.is_none());
    let context = control.context(&nested).expect("上下文");
    assert_eq!(context.current.expect("当前上下文").project, "one");
    assert_eq!(context.groups.len(), 1);
    assert_eq!(context.tasks.len(), 1);
    let jump = control
        .task_worktree_path("login", Some("two"))
        .expect("任务路径");
    assert!(jump.ends_with("worktrees/two/feature/login"));
}

#[test]
fn task_check_reports_dirty_worktree_until_cleaned() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "one", "main");
    let mut control = init_control(&temp);
    control
        .add_project(&repo, ProjectOptions::default())
        .expect("登记项目");
    control
        .create_task("login", None, vec!["one".to_string()], FlowKind::Feature)
        .expect("创建任务");
    let clean = control.task_check("login").expect("检查干净任务");
    assert!(clean.ok);
    let path = clean.worktrees[0].path.clone().expect("工作树路径");
    write(&path.join("dirty.txt"), "dirty\n");
    let dirty = control.task_check("login").expect("检查脏任务");
    assert!(!dirty.ok);
    assert!(
        dirty
            .warnings
            .iter()
            .any(|warning| warning.contains("未提交"))
    );
    fs::remove_file(path.join("dirty.txt")).expect("清理测试文件");
    assert!(control.task_check("login").expect("再次检查").ok);
}
