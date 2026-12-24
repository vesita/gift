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

fn json_stdout(args: &[&str]) -> Value {
    let output = gift(args).assert().success().get_output().stdout.clone();
    serde_json::from_slice(&output).expect("stdout 应是合法 JSON")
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
