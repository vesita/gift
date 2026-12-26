use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn git(path: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

fn gift(root: &Path, args: &[&str], code: i32) -> Vec<u8> {
    cargo_bin_cmd!("gift")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("--root")
        .arg(root)
        .args(args)
        .assert()
        .code(code)
        .get_output()
        .stdout
        .clone()
}

fn setup(tmp: &TempDir, names: &[&str]) -> PathBuf {
    let root = tmp.path().join("workspace");
    gift(&root, &["init", root.to_str().unwrap()], 0);
    for name in names {
        let repo = tmp.path().join(name);
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.name", "Gift Test"]);
        git(&repo, &["config", "user.email", "gift@example.test"]);
        fs::write(repo.join("tracked"), "original\n").unwrap();
        fs::write(repo.join("old\tname"), "unchanged\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);
        gift(&root, &["project", "add", repo.to_str().unwrap()], 0);
    }
    let mut args = vec!["task", "create", "login"];
    args.extend_from_slice(names);
    gift(&root, &args, 0);
    root
}

fn report(root: &Path, command: &str, count: usize, complete: bool) -> Value {
    let stdout = gift(
        root,
        &["task", command, "login", "--json"],
        i32::from(!complete),
    );
    let envelope: Value = serde_json::from_slice(&stdout).unwrap();
    assert_eq!(envelope["schema_version"], 1);
    let data = &envelope["data"];
    assert_eq!(data["task"]["id"], "login");
    assert_eq!(data["complete"], complete);
    assert_eq!(data["worktrees"].as_array().unwrap().len(), count);
    if command == "handoff" {
        assert_eq!(data["reviews"].as_array().unwrap().len(), count);
        assert!(data["warnings"].is_array());
    }
    data.clone()
}

#[test]
fn reports_only_task_side_changes_and_preserves_index_refs_and_manifest() {
    let tmp = TempDir::new().unwrap();
    let root = setup(&tmp, &["api"]);
    let repo = tmp.path().join("api");
    let tree = root.join("worktrees/api/feature/login");
    let ancestor = git(&tree, &["rev-parse", "HEAD"]);
    git(&repo, &["switch", "develop"]);
    fs::write(repo.join("base-only"), "must not appear\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "advance integration"]);

    let renamed = "新 文件\nname";
    fs::rename(tree.join("old\tname"), tree.join(renamed)).unwrap();
    fs::write(tree.join("tracked"), "original\ncommitted\n").unwrap();
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-m", "实现登录"]);
    let head = git(&tree, &["rev-parse", "HEAD"]);
    fs::write(tree.join("tracked"), "committed\n").unwrap();
    fs::write(tree.join("asset.bin"), b"\0\x01\xff").unwrap();
    git(&tree, &["add", "."]);
    fs::write(tree.join("tracked"), "committed\nfirst\nsecond\n").unwrap();
    let untracked = "-本地\t笔记\n.txt";
    fs::write(tree.join(untracked), "untracked content").unwrap();

    let index = PathBuf::from(git(&tree, &["rev-parse", "--absolute-git-dir"])).join("index");
    let snapshot = || {
        (
            git(&repo, &["show-ref"]),
            fs::read(&index).unwrap(),
            fs::read(root.join(".gift/projects.toml")).unwrap(),
            git(&tree, &["status", "--porcelain=v2", "-z"]),
            fs::read(tree.join("tracked")).unwrap(),
            fs::read(tree.join(untracked)).unwrap(),
        )
    };
    let before = snapshot();
    for command in ["diff", "handoff"] {
        let data = report(&root, command, 1, true);
        assert_eq!(snapshot(), before, "{command} changed workspace state");
        assert_eq!(data["totals"]["compared"], 1);
        assert_eq!(data["totals"]["staged"]["binary"], 1);
        assert_eq!(data["totals"]["untracked"], 1);
        if command == "handoff" {
            assert_eq!(data["worktrees_ok"], false);
            assert_eq!(data["reviews"][0]["project"], "api");
        }
        let row = &data["worktrees"][0];
        assert_eq!(row["project"], "api");
        assert_eq!(row["branch"], "feature/login");
        assert_eq!(row["base"], "develop");
        assert_eq!(row["path"], json!(tree.canonicalize().unwrap()));
        let changes = &row["changes"];
        assert_eq!(changes["head"], head);
        assert_eq!(changes["merge_base"], ancestor);
        assert_eq!(changes["commit_count"], 1);
        assert_eq!(changes["commits"][0]["subject"], "实现登录");
        assert_eq!(changes["commits"][0]["oid"], head);
        for (layer, additions, deletions, file_count) in [
            ("committed", 1, 0, 2),
            ("staged", 0, 1, 2),
            ("unstaged", 2, 0, 1),
        ] {
            let stat = &changes[layer];
            assert_eq!(stat["additions"], additions);
            assert_eq!(stat["deletions"], deletions);
            let files = stat["files"].as_array().unwrap();
            assert_eq!(files.len(), file_count);
            let tracked = files.iter().find(|f| f["path"] == "tracked").unwrap();
            assert_eq!(tracked["additions"], additions);
            assert_eq!(tracked["deletions"], deletions);
        }
        let moved = changes["committed"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == renamed)
            .unwrap();
        assert_eq!(moved["old_path"], "old\tname");
        let binary = changes["staged"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "asset.bin")
            .unwrap();
        assert_eq!(binary.get("additions"), Some(&Value::Null));
        assert_eq!(binary.get("deletions"), Some(&Value::Null));
        assert_eq!(changes["untracked"], json!([untracked]));
    }
}

#[test]
fn commit_count_survives_recent_subject_limit() {
    let tmp = TempDir::new().unwrap();
    let root = setup(&tmp, &["api"]);
    let tree = root.join("worktrees/api/feature/login");
    for i in 1..=12 {
        git(
            &tree,
            &["commit", "--allow-empty", "-m", &format!("step {i}")],
        );
    }
    for command in ["diff", "handoff"] {
        let data = report(&root, command, 1, true);
        let changes = &data["worktrees"][0]["changes"];
        assert_eq!(changes["commit_count"], 12);
        let commits = changes["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 10);
        assert_eq!(commits[0]["subject"], "step 12");
        assert_eq!(commits[9]["subject"], "step 3");
        assert_eq!(changes["committed"]["files"], json!([]));
    }
}

#[test]
fn overrides_are_local_to_the_requested_project_and_command() {
    let tmp = TempDir::new().unwrap();
    let root = setup(&tmp, &["api", "web"]);
    let tree = root.join("worktrees/api/feature/login");
    git(&tree, &["commit", "--allow-empty", "-m", "prior work"]);
    git(&tree, &["branch", "dev"]);
    git(&tree, &["commit", "--allow-empty", "-m", "task work"]);
    let before = fs::read(root.join(".gift/projects.toml")).unwrap();
    for command in ["diff", "handoff"] {
        let original = report(&root, command, 2, true);
        assert_eq!(original["totals"]["commits"], 2);
        assert!(original["warnings"].to_string().contains("--base api=dev"));
        let out = gift(
            &root,
            &["task", command, "login", "--base", "api=dev", "--json"],
            0,
        );
        let data: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(data["data"]["totals"]["commits"], 1);
        assert_eq!(data["data"]["worktrees"][0]["base"], "dev");
        assert_eq!(data["data"]["worktrees"][1]["base"], "develop");
        if command == "handoff" {
            assert_eq!(
                data["data"]["reviews"][0]["integration"][0]["target"],
                "develop"
            );
        }
        gift(
            &root,
            &["task", command, "login", "--base", "unknown=dev"],
            1,
        );
        gift(
            &root,
            &[
                "task", command, "login", "--base", "api=dev", "--base", "api=main",
            ],
            1,
        );
        gift(&root, &["task", command, "login", "--base", "invalid"], 2);
    }
    assert_eq!(before, fs::read(root.join(".gift/projects.toml")).unwrap());
    let stat = String::from_utf8(gift(&root, &["task", "diff", "login", "--stat"], 0)).unwrap();
    assert!(!stat.contains("task work"));
    let md = String::from_utf8(gift(
        &root,
        &["task", "handoff", "login", "--base", "api=dev"],
        0,
    ))
    .unwrap();
    assert!(md.contains("task work") && !md.contains("prior work"));
    assert!(md.contains("--base 'api=dev'"));
}

#[test]
fn missing_worktree_and_missing_base_preserve_healthy_repository() {
    let tmp = TempDir::new().unwrap();
    let root = setup(&tmp, &["api", "web", "worker"]);
    let web = tmp.path().join("web");
    git(&web, &["branch", "-d", "develop"]);
    fs::rename(
        root.join("worktrees/api/feature/login"),
        tmp.path().join("moved"),
    )
    .unwrap();
    for command in ["diff", "handoff"] {
        let data = report(&root, command, 3, false);
        assert_eq!(data["totals"]["compared"], 1);
        let rows = data["worktrees"].as_array().unwrap();
        for name in ["api", "web", "worker"] {
            let row = rows.iter().find(|r| r["project"] == name).unwrap();
            if name == "worker" {
                assert_eq!(row["changes"]["commit_count"], 0);
                assert!(row["error"].is_null());
            } else {
                assert!(row["changes"].is_null());
                assert!(!row["error"].as_str().unwrap().is_empty());
            }
        }
        assert!(git(&web, &["branch", "--list", "develop"]).is_empty());
        assert!(!root.join("worktrees/api/feature/login").exists());
    }
}
