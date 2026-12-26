use assert_cmd::cargo::cargo_bin_cmd;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use tempfile::TempDir;

const STUB: &str = r#"#!/bin/sh
set -eu
[ "$1" = --cwd-file ] && [ ! -e "$2" ] && [ ! -L "$2" ] || exit 91
if [ "$MODE" = noargs ]; then
    [ "$#" = 2 ] || exit 92
else
    [ "$#" = 4 ] && [ "$3" = --root ] && [ "$4" = "$TARGET" ] || exit 92
fi
case "$2" in "$TMPDIR"/gift-tui.*/cwd) ;; *) exit 93 ;; esac
case "$(LC_ALL=C ls -ld "${2%/*}")" in drwx------*) ;; *) exit 94 ;; esac
case "$MODE" in
    cancel) exit 0 ;;
    relative) printf . > "$2" ;;
    newline) printf '%s\n' "$TARGET" > "$2" ;;
    empty) : > "$2" ;;
    missing) printf '%s/not-found' "$TARGET" > "$2" ;;
    symlink) ln -s "$HOME/payload" "$2" ;;
    fail) printf '%s' "$TARGET" > "$2"; exit 37 ;;
    success|noargs) printf '%s' "$TARGET" > "$2" ;;
    *) exit 95 ;;
esac
"#;

fn check(shell: &str, flags: &[&str]) {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let tmp = root.join("临时 目录");
    fs::create_dir(&tmp).unwrap();
    let target = root.join("含 空格 $(touch injected) ' ; * [x] ");
    fs::create_dir(&target).unwrap();
    fs::write(root.join("payload"), target.to_str().unwrap()).unwrap();
    let stub = root.join("gift-tui");
    fs::write(&stub, STUB).unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let script = cargo_bin_cmd!("gift")
        .args(["shell", "init", shell])
        .assert()
        .success();
    let mut script = String::from_utf8(script.get_output().stdout.clone()).unwrap();
    script.push_str(if shell == "fish" {
        "\ngift tui --root \"$TARGET\"\nset result $status\npwd\nexit $result\n"
    } else {
        "\ngift tui --root \"$TARGET\"\nresult=$?\npwd\nexit \"$result\"\n"
    });
    let noargs = script.replace("gift tui --root \"$TARGET\"", "gift tui");
    for (mode, code) in [
        ("noargs", 0),
        ("no-temp-directory", 1),
        ("success", 0),
        ("cancel", 0),
        ("fail", 37),
        ("relative", 1),
        ("empty", 1),
        ("newline", 1),
        ("symlink", 1),
        ("missing", 1),
        ("success", 0),
    ] {
        let output = match Command::new(shell)
            .args(flags)
            .arg("-c")
            .arg(if mode == "noargs" { &noargs } else { &script })
            .current_dir(&root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env_remove("BASH_ENV")
            .env("HOME", &root)
            .env(
                "TMPDIR",
                if mode == "no-temp-directory" {
                    tmp.join("missing")
                } else {
                    tmp.clone()
                },
            )
            .env("TARGET", &target)
            .env("MODE", mode)
            .output()
        {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("未安装 {shell}，跳过该 Shell 的交互验证");
                return;
            }
            result => result.unwrap(),
        };
        assert_eq!(
            output.status.code(),
            Some(code),
            "{shell}/{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = if matches!(mode, "success" | "noargs") {
            &target
        } else {
            &root
        };
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{}\n", expected.display()),
            "{shell}/{mode}"
        );
        assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0, "{shell}/{mode}");
        assert!(!root.join("injected").exists());
        assert!(root.join("payload").exists());
    }
}

#[test]
fn bash_tui() {
    check("bash", &["--noprofile", "--norc"]);
}
#[test]
fn zsh_tui() {
    check("zsh", &["-f"]);
}
#[test]
fn fish_tui() {
    check("fish", &["--no-config"]);
}
