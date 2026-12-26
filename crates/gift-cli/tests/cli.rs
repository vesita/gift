//! CLI 集成测试：真实临时仓库与真实二进制。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = StdCommand::new("git")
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

fn gift(args: &[&str]) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("gift");
    command.args(args).env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

fn json_stdout_raw(args: &[&str]) -> Value {
    let output = gift(args).assert().success().get_output().stdout.clone();
    serde_json::from_slice(&output).expect("stdout 应是合法 JSON")
}

fn json_stdout(args: &[&str]) -> Value {
    let raw = json_stdout_raw(args);
    raw.get("data").cloned().unwrap_or(raw)
}

#[test]
fn init_add_list_and_show_json() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "trunk");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success()
        .stdout(predicate::str::contains("已初始化控制目录"));

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("已登记项目: demo"));

    let list = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "list",
        "--json",
    ]);
    assert_eq!(list[0]["id"], "demo");
    assert_eq!(list[0]["ownership"], "adopted");
    assert_eq!(list[0]["default_branch"], "trunk");

    let show = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "show",
        "demo",
        "--json",
    ]);
    assert_eq!(show[0]["worktrees"][0]["branch"], "trunk");
}

#[test]
fn worktree_add_list_dirty_guard_and_force_remove() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "feature",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("已创建工作树: feature"));

    let list = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "list",
        "demo",
        "--json",
    ]);
    let feature = list
        .as_array()
        .expect("工作树列表应为数组")
        .iter()
        .find(|row| row["branch"] == "feature")
        .expect("应包含 feature");
    assert_eq!(feature["managed"], true);
    assert_eq!(feature["dirty"], false);

    let worktree = feature["path"].as_str().expect("工作树路径");
    write(&Path::new(worktree).join("README.md"), "dirty\n");
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "remove",
        "demo",
        "feature",
    ])
    .assert()
    .failure()
    .stderr(predicate::str::contains("有未提交改动"));
    assert!(Path::new(worktree).exists());

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "remove",
        "demo",
        "feature",
        "--force",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("分支保留: feature"));
    assert!(!Path::new(worktree).exists());
    assert_eq!(git(&repo, &["branch", "--list", "feature"]), "feature");
}

#[test]
fn remove_refuses_when_current_directory_is_inside_worktree() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "feature",
    ])
    .assert()
    .success();
    let worktree = control.join("worktrees/demo/feature");
    assert!(worktree.exists());

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "remove",
        "demo",
        "feature",
    ])
    .current_dir(&worktree)
    .assert()
    .failure()
    .stderr(predicate::str::contains("当前目录位于工作树"));
    assert!(worktree.exists());
}

#[test]
fn root_is_discovered_from_control_directory() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    gift(&["project", "list"])
        .current_dir(&control)
        .assert()
        .success()
        .stdout(predicate::str::contains("demo"));
}

#[test]
fn project_remove_requires_worktrees_gone_and_keeps_repo() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "feature",
    ])
    .assert()
    .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "remove",
        "demo",
    ])
    .assert()
    .failure()
    .stderr(predicate::str::contains("还有工具管理的工作树"));

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "remove",
        "demo",
        "feature",
    ])
    .assert()
    .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "remove",
        "demo",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("仓库未删除"));
    assert!(repo.join(".git").exists());
}

#[test]
fn non_git_path_and_missing_root_fail_with_clear_errors() {
    let temp = TempDir::new().expect("临时目录");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        temp.path().to_str().expect("UTF-8 路径"),
    ])
    .assert()
    .failure()
    .stderr(predicate::str::contains("不是 Git 仓库"));

    gift(&["status"])
        .current_dir(temp.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("未找到控制目录"));
}

#[test]
fn worktree_add_requires_explicit_new_branch() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "feat/new",
    ])
    .assert()
    .failure()
    .stderr(predicate::str::contains("不存在"));

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "feat/new",
        "--new",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("已创建分支与工作树"));
}

#[test]
fn status_json_contains_projects_and_worktrees() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "trunk");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    let status = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "status",
        "--json",
    ]);
    assert_eq!(status[0]["project"]["id"], "demo");
    assert_eq!(status[0]["worktrees"][0]["branch"], "trunk");
}

#[test]
fn project_add_move_migrates_repo_into_projects() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
        "--move",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("已登记项目: demo"))
    .stdout(predicate::str::contains("已迁移项目"));

    assert!(!repo.exists());
    assert!(control.join("projects/demo/.git").exists());
    let list = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "list",
        "--json",
    ]);
    assert_eq!(list[0]["ownership"], "managed");
    assert_eq!(
        list[0]["path"],
        control
            .canonicalize()
            .expect("控制目录")
            .join("projects/demo")
            .to_str()
            .expect("UTF-8 路径")
    );
}

#[test]
fn project_migrate_supports_dry_run_then_moves() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "migrate",
        "demo",
        "--dry-run",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("[dry-run] 将迁移项目"));
    assert!(repo.exists());
    assert!(!control.join("projects/demo").exists());

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "migrate",
        "demo",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("已迁移项目"));
    assert!(!repo.exists());
    assert!(control.join("projects/demo/.git").exists());
}

#[test]
fn project_migrate_moves_linked_worktree_and_reports_plan_json() {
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
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    let dry = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "migrate",
        "demo",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry["worktree_moves"][0]["branch"], "feature");
    assert_eq!(dry["worktree_moves"][0]["moved"], false);
    assert!(manual.exists());

    let moved = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "migrate",
        "demo",
        "--json",
    ]);
    let target = control.join("worktrees/demo/feature");
    assert_eq!(moved["worktree_moves"][0]["moved"], true);
    assert_eq!(
        moved["worktree_moves"][0]["destination"],
        target
            .canonicalize()
            .expect("目标工作树")
            .to_str()
            .expect("UTF-8 路径")
    );
    assert!(target.join("README.md").is_file());
    assert!(!manual.exists());
    assert!(!repo.exists());
}

#[test]
fn dir_commands_register_list_and_remove_without_touching_content() {
    let temp = TempDir::new().expect("临时目录");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    let misc = control.join("misc");
    fs::create_dir_all(&misc).expect("创建用户目录");
    write(&misc.join("notes.txt"), "keep\n");

    let added = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "dir",
        "add",
        misc.to_str().expect("UTF-8 路径"),
        "--name",
        "misc",
        "--json",
    ]);
    assert_eq!(added["id"], "misc");
    assert_eq!(
        added["path"],
        misc.canonicalize()
            .expect("用户目录")
            .to_str()
            .expect("UTF-8 路径")
    );

    let list = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "dir",
        "list",
        "--json",
    ]);
    assert_eq!(list[0]["id"], "misc");

    let removed = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "dir",
        "remove",
        "misc",
        "--json",
    ]);
    assert_eq!(removed["removed"], true);
    assert_eq!(
        fs::read_to_string(misc.join("notes.txt")).expect("内容保留"),
        "keep\n"
    );
}

#[test]
fn gitflow_workflow_and_flow_commands_support_json() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();
    assert_eq!(git(&repo, &["branch", "--list", "develop"]), "develop");
    let show = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "show",
        "demo",
        "--json",
    ]);
    assert_eq!(show[0]["project"]["workflow"], "gitflow");
    assert_eq!(show[0]["project"]["develop_branch"], "develop");

    let project = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "workflow",
        "demo",
        "gitflow",
        "--develop-branch",
        "develop",
        "--json",
    ]);
    assert_eq!(project["workflow"], "gitflow");
    assert_eq!(project["develop_branch"], "develop");

    let feature = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "flow",
        "feature",
        "demo",
        "login",
        "--json",
    ]);
    assert_eq!(feature["kind"], "feature");
    assert_eq!(feature["branch"], "feature/login");
    assert_eq!(feature["base"], "develop");
    assert!(control.join("worktrees/demo/feature/login").is_dir());

    let release = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "flow",
        "release",
        "demo",
        "1.2.0",
        "--json",
    ]);
    assert_eq!(release["branch"], "release/1.2.0");
    assert_eq!(release["base"], "develop");

    let hotfix = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "flow",
        "hotfix",
        "demo",
        "1.2.1",
        "--json",
    ]);
    assert_eq!(hotfix["branch"], "hotfix/1.2.1");
    assert_eq!(hotfix["base"], "main");
}

#[test]
fn worktree_rehome_supports_json() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feat/login"]);
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();
    let old = control.join("worktrees/demo/feat~login");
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

    let dry = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "rehome",
        "demo",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry[0]["moved"], false);
    assert!(old.exists());

    let moved = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "rehome",
        "demo",
        "--json",
    ]);
    let new = control.join("worktrees/demo/feat/login");
    assert_eq!(moved[0]["moved"], true);
    assert_eq!(
        moved[0]["destination"],
        new.canonicalize()
            .expect("新工作树")
            .to_str()
            .expect("UTF-8 路径")
    );
    assert!(new.join("README.md").is_file());
    assert!(!old.exists());
}

#[test]
fn gitflow_prefix_and_inspect_support_json() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
        "--feature-prefix",
        "feat/",
    ])
    .assert()
    .success();
    let feature = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "flow",
        "feature",
        "demo",
        "feat/login",
        "--json",
    ]);
    assert_eq!(feature["branch"], "feat/login");
    assert!(control.join("worktrees/demo/feat/login").is_dir());
    let diagnosis = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "flow",
        "inspect",
        "demo",
        "--json",
    ]);
    assert_eq!(diagnosis["integration_branch"], "develop");
    assert_eq!(diagnosis["integration_exists"], true);
}

#[test]
fn group_and_task_commands_support_json() {
    let temp = TempDir::new().expect("临时目录");
    let one = make_repo(temp.path(), "one", "main");
    let two = make_repo(temp.path(), "two", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    for (repo, name) in [(&one, "one"), (&two, "two")] {
        gift(&[
            "--root",
            control.to_str().expect("UTF-8 路径"),
            "project",
            "add",
            repo.to_str().expect("UTF-8 路径"),
            "--name",
            name,
            "--feature-prefix",
            "feat/",
        ])
        .assert()
        .success();
    }
    let group = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "group",
        "add",
        "product",
        "one",
        "two",
        "--json",
    ]);
    assert_eq!(group["projects"], serde_json::json!(["one", "two"]));
    let root = control.to_str().unwrap();
    let plan = json_stdout(&[
        "--root",
        root,
        "task",
        "create",
        "login",
        "one",
        "two",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(plan["entries"][0]["branch"], "feat/login");
    assert_eq!(plan["entries"][1]["base"], "develop");
    assert!(!control.join("worktrees/one/feat/login").exists());
    let task = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "task",
        "create",
        "login",
        "one",
        "two",
        "--json",
    ]);
    assert_eq!(task["worktrees"].as_array().expect("关系数组").len(), 2);
    assert_eq!(task["worktrees"][0]["branch"], "feat/login");
    let discovered = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "task",
        "discover",
        "--json",
    ]);
    assert_eq!(discovered, serde_json::json!([]));
    let all = json_stdout(&["--root", root, "task", "discover", "--all", "--json"]);
    assert_eq!(all[0]["branch"], "feat/login");
    assert_eq!(all[0]["kind"], "registered");
    let view = json_stdout(&["--root", root, "overview", "--group", "product", "--json"]);
    assert_eq!(view["projects"], 2);
    assert_eq!(view["active_tasks"][0]["id"], "login");
    let ctx = json_stdout(&["--root", root, "context", "--task", "login", "--json"]);
    assert_eq!(ctx["worktrees"][0]["base"], "develop");
    assert_eq!(ctx["worktrees"][0]["managed"], true);
    let review = json_stdout(&["--root", root, "task", "check", "login", "--full", "--json"]);
    assert_eq!(review["ok"], true);
    assert_eq!(review["reviews"][0]["sync"], "no_upstream");
    assert_eq!(
        review["reviews"][0]["integration"][0]["status"],
        "contained"
    );
    let status = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "task",
        "show",
        "login",
        "--json",
    ]);
    assert_eq!(status["worktrees"].as_array().expect("状态数组").len(), 2);
    assert!(status["warnings"].as_array().expect("警告数组").is_empty());
}

#[test]
fn here_context_jump_ensure_and_task_check_support_json() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "one", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "one",
        "--feature-prefix",
        "feat/",
    ])
    .assert()
    .success();
    let task = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "task",
        "create",
        "login",
        "one",
        "--json",
    ]);
    let branch = task["worktrees"][0]["branch"].as_str().expect("任务分支");
    assert_eq!(branch, "feat/login");
    let worktree = control.join("worktrees/one/feat/login");
    let output = gift(&["here", "--json"])
        .current_dir(&worktree)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let here: Value = serde_json::from_slice(&output).expect("here JSON");
    assert_eq!(here["data"]["project"], "one");
    assert_eq!(here["data"]["task"], "login");

    let output = gift(&["context", "--json"])
        .current_dir(&worktree)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let context: Value = serde_json::from_slice(&output).expect("context JSON");
    assert_eq!(context["data"]["current"]["branch"], "feat/login");
    assert_eq!(context["data"]["tasks"][0]["id"], "login");

    let jump = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "jump",
        "login",
        "one",
        "--json",
    ]);
    assert_eq!(
        jump["path"],
        worktree
            .canonicalize()
            .expect("工作树路径")
            .to_str()
            .expect("UTF-8 路径")
    );
    let ensure = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "ensure",
        "one",
        "feat/login",
        "--json",
    ]);
    assert_eq!(ensure["created"], false);
    let new_worktree = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "ensure",
        "one",
        "feat/second",
        "--from",
        "main",
        "--json",
    ]);
    assert_eq!(new_worktree["created"], true);

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "task",
        "check",
        "login",
        "--json",
    ])
    .assert()
    .success();
    write(&worktree.join("dirty.txt"), "dirty\n");
    let full = gift(&[
        "--root",
        control.to_str().unwrap(),
        "task",
        "check",
        "login",
        "--full",
        "--json",
    ])
    .assert()
    .code(1);
    let report: serde_json::Value = serde_json::from_slice(&full.get_output().stdout).unwrap();
    assert_eq!(report["data"]["ok"], false);
    assert_eq!(report["data"]["reviews"][0]["removal_blockers"][0], "dirty");
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "task",
        "check",
        "login",
        "--json",
    ])
    .assert()
    .failure()
    .stdout(predicate::str::contains("\"ok\": false"));
}

#[test]
fn self_bootstrap_registers_the_gift_repository() {
    let temp = TempDir::new().expect("临时目录");
    let control = temp.path().join("gift-hub");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("gift 仓库根");

    gift(&[
        "self",
        "bootstrap",
        control.to_str().expect("UTF-8 路径"),
        "--repo",
        repo.to_str().expect("UTF-8 路径"),
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("已初始化自举控制目录"));

    assert!(control.join(".gift/projects.toml").is_file());
    let list = json_stdout(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "list",
        "--json",
    ]);
    assert_eq!(list[0]["id"], "gift");
    assert_eq!(list[0]["ownership"], "adopted");
}

#[test]
fn self_install_rejects_non_gift_source() {
    let temp = TempDir::new().expect("临时目录");
    gift(&[
        "self",
        "install",
        "--from",
        temp.path().to_str().expect("UTF-8 路径"),
    ])
    .assert()
    .failure()
    .stderr(predicate::str::contains("不是 gift 源码"));
}

#[test]
fn json_outputs_are_versioned() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    let raw = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "list",
        "--json",
    ]);
    assert_eq!(raw["schema_version"], 1);
    assert_eq!(raw["data"][0]["id"], "demo");
}

#[test]
fn doctor_reports_healthy_and_broken_projects() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    gift(&["--root", control.to_str().expect("UTF-8 路径"), "doctor"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[ok]"));

    fs::remove_dir_all(&repo).expect("删除测试仓库");
    gift(&["--root", control.to_str().expect("UTF-8 路径"), "doctor"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("[error]"))
        .stderr(predicate::str::contains("doctor 发现错误"));
}

#[test]
fn worktree_path_shell_init_and_completions() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "feature",
    ])
    .assert()
    .success();

    let output = gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "path",
        "demo",
        "feature",
    ])
    .assert()
    .success()
    .get_output()
    .stdout
    .clone();
    let path = String::from_utf8(output).expect("UTF-8 路径输出");
    assert!(path.trim().ends_with("worktrees/demo/feature"));

    gift(&["shell", "init", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gift()"));
    gift(&["completions", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gift"));
}

#[test]
fn project_remove_force_and_worktree_remove_dry_run() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "feature",
    ])
    .assert()
    .success();

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "remove",
        "demo",
        "feature",
        "--dry-run",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("[dry-run] 将移除工作树"));
    assert!(control.join("worktrees/demo/feature").is_dir());

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "remove",
        "demo",
    ])
    .assert()
    .failure();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "remove",
        "demo",
        "--force",
    ])
    .assert()
    .success();
    assert!(control.join("worktrees/demo/feature").is_dir());
}

#[test]
fn git_dir_environment_does_not_redirect_commands() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let other = make_repo(temp.path(), "other", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    let output = gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "status",
        "--json",
    ])
    .env("GIT_DIR", other.join(".git"))
    .assert()
    .success()
    .get_output()
    .stdout
    .clone();
    let raw: Value = serde_json::from_slice(&output).expect("stdout 应是合法 JSON");
    assert_eq!(raw["data"][0]["project"]["id"], "demo");
}

#[test]
fn mutation_commands_support_json() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "feature"]);
    let control = temp.path().join("control");

    let init = json_stdout_raw(&["init", control.to_str().expect("UTF-8 路径"), "--json"]);
    assert_eq!(init["schema_version"], 1);
    assert_eq!(
        init["data"]["manifest_path"],
        control
            .canonicalize()
            .expect("控制目录路径")
            .join(".gift/projects.toml")
            .to_str()
            .expect("UTF-8 路径")
    );

    let added = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
        "--json",
    ]);
    assert_eq!(added["data"]["project"]["id"], "demo");
    assert!(added["data"].get("migration").is_none());

    let worktree = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "feature",
        "--json",
    ]);
    assert_eq!(worktree["data"]["branch"], "feature");
    let path = worktree["data"]["path"].as_str().expect("工作树路径");

    let path_json = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "path",
        "demo",
        "feature",
        "--json",
    ]);
    assert_eq!(path_json["data"]["path"], path);

    let dry_run = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "remove",
        "demo",
        "feature",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry_run["data"]["branch"], "feature");
    assert!(Path::new(path).exists(), "dry-run 不应删除工作树");

    let removed = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "remove",
        "demo",
        "feature",
        "--json",
    ]);
    assert_eq!(removed["data"]["branch"], "feature");
    assert!(!Path::new(path).exists());

    let removed_project = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "remove",
        "demo",
        "--json",
    ]);
    assert_eq!(removed_project["data"]["id"], "demo");
    assert_eq!(removed_project["data"]["removed"], true);
}

#[test]
fn migrate_and_prune_support_json() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    git(&repo, &["branch", "stale"]);
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();
    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
    ])
    .assert()
    .success();

    let dry_run = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "migrate",
        "demo",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry_run["data"]["dry_run"], true);
    assert_eq!(dry_run["data"]["moved"], true);
    assert!(repo.exists(), "migrate dry-run 不应移动仓库");

    let moved = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "migrate",
        "demo",
        "--json",
    ]);
    assert_eq!(moved["data"]["moved"], true);
    assert!(!repo.exists());

    gift(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "add",
        "demo",
        "stale",
    ])
    .assert()
    .success();
    fs::remove_dir_all(control.join("worktrees/demo/stale")).expect("删除工作树目录");
    let pruned = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "worktree",
        "prune",
        "demo",
        "--json",
    ]);
    assert_eq!(pruned["data"]["dry_run"], false);
    assert!(pruned["data"]["lines"].is_array());
}

#[test]
fn project_add_move_json_includes_migration() {
    let temp = TempDir::new().expect("临时目录");
    let repo = make_repo(temp.path(), "product", "main");
    let control = temp.path().join("control");
    gift(&["init", control.to_str().expect("UTF-8 路径")])
        .assert()
        .success();

    let result = json_stdout_raw(&[
        "--root",
        control.to_str().expect("UTF-8 路径"),
        "project",
        "add",
        repo.to_str().expect("UTF-8 路径"),
        "--name",
        "demo",
        "--move",
        "--json",
    ]);
    assert_eq!(result["data"]["project"]["ownership"], "managed");
    assert_eq!(result["data"]["migration"]["moved"], true);
    assert!(!repo.exists());
}
