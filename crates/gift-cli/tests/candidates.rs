use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn gift(root: &Path, args: &[&str]) -> String {
    let out = cargo_bin_cmd!("gift")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["--root", root.to_str().unwrap()])
        .args(args)
        .assert()
        .success();
    String::from_utf8(out.get_output().stdout.clone()).unwrap()
}

fn setup(tmp: &TempDir) -> (PathBuf, PathBuf, PathBuf) {
    let root = tmp.path().join("workspace");
    let repo = tmp.path().join("api");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "Gift Test"]);
    git(&repo, &["config", "user.email", "gift@example.test"]);
    git(&repo, &["commit", "--allow-empty", "-m", "initial"]);
    gift(&root, &["init", root.to_str().unwrap()]);
    gift(&root, &["project", "add", repo.to_str().unwrap()]);
    gift(&root, &["task", "create", "hello", "api"]);
    let tree = root.join("worktrees/api/feature/hello");
    (root, repo, tree)
}

fn row(root: &Path, size: bool) -> Value {
    let mut args = vec!["worktree", "candidates", "api", "--json"];
    if size {
        args.push("--size");
    }
    let report: Value = serde_json::from_str(&gift(root, &args)).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["data"].as_array().unwrap().len(), 1);
    report["data"][0].clone()
}

#[test]
fn recommendations_require_clean_synced_contained_inactive_branches() {
    let tmp = TempDir::new().unwrap();
    let (root, repo, tree) = setup(&tmp);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            tmp.path().join("external").to_str().unwrap(),
        ],
    );
    git(&tree, &["branch", "--set-upstream-to=main"]);
    let active = row(&root, false);
    assert_eq!(active["active_tasks"], json!(["hello"]));
    assert_eq!(active["decision"], "blocked");
    assert!(active.get("size_bytes").is_none());
    gift(&root, &["task", "archive", "hello"]);
    let refs = git(&repo, &["show-ref"]);
    let manifest = fs::read(root.join(".gift/projects.toml")).unwrap();
    let archived = row(&root, false);
    assert_eq!(archived["decision"], "candidate");
    assert_eq!(archived["archived_tasks"], json!(["hello"]));
    assert_eq!(
        archived["last_commit_unix"].as_i64().unwrap().to_string(),
        git(&tree, &["log", "-1", "--format=%ct"])
    );
    assert_eq!(git(&repo, &["show-ref"]), refs);
    assert_eq!(
        fs::read(root.join(".gift/projects.toml")).unwrap(),
        manifest
    );
    git(&repo, &["worktree", "lock", tree.to_str().unwrap()]);
    assert_eq!(row(&root, false)["removal_blockers"], json!(["locked"]));
    git(&repo, &["worktree", "unlock", tree.to_str().unwrap()]);
    git(&tree, &["branch", "--unset-upstream"]);
    assert_eq!(row(&root, false)["decision"], "review");
    gift(&root, &["task", "remove", "hello"]);
    assert!(gift(&root, &["worktree", "candidates"]).contains("无任务关联"));
    git(&tree, &["commit", "--allow-empty", "-m", "unmerged"]);
    git(&tree, &["branch", "copy"]);
    git(&tree, &["branch", "--set-upstream-to=copy"]);
    let unmerged = row(&root, false);
    assert_eq!(unmerged["sync"], "in_sync");
    assert_eq!(unmerged["integration"][0]["status"], "unconfirmed");
    assert_eq!(unmerged["decision"], "review");
    git(&tree, &["switch", "--detach"]);
    assert_eq!(row(&root, false)["decision"], "review");
}

#[test]
fn missing_and_in_progress_worktrees_block_advice() {
    let tmp = TempDir::new().unwrap();
    let (root, _, tree) = setup(&tmp);
    gift(&root, &["task", "remove", "hello"]);
    git(&tree, &["branch", "--set-upstream-to=main"]);
    let gitdir = PathBuf::from(git(&tree, &["rev-parse", "--absolute-git-dir"]));
    fs::write(
        gitdir.join("MERGE_HEAD"),
        git(&tree, &["rev-parse", "HEAD"]),
    )
    .unwrap();
    let operation = row(&root, false);
    assert_eq!(operation["decision"], "blocked");
    assert_eq!(operation["removal_blockers"], json!(["operation"]));
    assert!(tree.starts_with(&root));
    fs::rename(&tree, tmp.path().join("moved")).unwrap();
    let missing = row(&root, true);
    assert_eq!(missing["decision"], "blocked");
    assert!(
        missing["removal_blockers"]
            .as_array()
            .unwrap()
            .contains(&json!("missing"))
    );
    assert!(missing["size_error"].is_string());
    assert!(missing.get("size_bytes").is_none());
}

#[test]
fn sizes_skip_symlinks_and_count_hardlinks_once() {
    let tmp = TempDir::new().unwrap();
    let (root, _, tree) = setup(&tmp);
    let base = row(&root, true)["size_bytes"].as_u64().unwrap();
    let file = tree.join("one");
    fs::write(&file, vec![1; 16384]).unwrap();
    fs::create_dir(tree.join("sub")).unwrap();
    fs::hard_link(&file, tree.join("sub/two")).unwrap();
    let other = root.join("user");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("extra"), vec![5; 8192]).unwrap();
    symlink(other, tree.join("link")).unwrap();
    symlink(&tree, tree.join("loop")).unwrap();
    let sized = row(&root, true);
    assert_eq!(
        sized["size_bytes"],
        base + fs::metadata(&file).unwrap().blocks() * 512
    );
    assert_eq!(sized["removal_blockers"], json!(["dirty"]));
    assert_eq!(sized["decision"], "blocked");
}
