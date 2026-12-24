//! Git 子进程入口：只调用系统 `git`，不引入第二套 Git 实现。
//!
//! 工作树、子模块、hooks、credential helper 与 LFS 的行为由用户自己的 Git 决定；
//! 解析只用 `--porcelain` / `-z` 这类结构化输出。

use std::path::Path;
use std::process::{Command, Output};

use crate::error::{GiftError, GiftResult};

pub fn run(repo: &Path, args: &[&str]) -> GiftResult<Output> {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| GiftError::io(repo, e))
}

pub fn run_ok(repo: &Path, args: &[&str]) -> GiftResult<Output> {
    let output = run(repo, args)?;
    if output.status.success() {
        return Ok(output);
    }
    Err(git_failure(repo, args, &output))
}

pub fn run_ok_owned(repo: &Path, args: &[String]) -> GiftResult<Output> {
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    run_ok(repo, &borrowed)
}

pub fn text(repo: &Path, args: &[&str]) -> GiftResult<String> {
    let output = run_ok(repo, args)?;
    String::from_utf8(output.stdout)
        .map(|text| text.trim().to_string())
        .map_err(|e| GiftError::GitUtf8(e.to_string()))
}

pub fn raw_text(repo: &Path, args: &[&str]) -> GiftResult<String> {
    let output = run_ok(repo, args)?;
    String::from_utf8(output.stdout).map_err(|e| GiftError::GitUtf8(e.to_string()))
}

pub fn git_failure(repo: &Path, args: &[&str], output: &Output) -> GiftError {
    let command = format!("git -C {} {}", repo.display(), args.join(" "));
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    GiftError::Git {
        command,
        stderr: if stderr.is_empty() {
            format!("退出码 {}", output.status)
        } else {
            stderr.to_owned()
        },
    }
}
