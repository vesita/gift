//! Git 子进程入口：只调用系统 `git`，不引入第二套 Git 实现。
//!
//! 工作树、子模块、hooks、credential helper 与 LFS 的行为由用户自己的 Git 决定；
//! 解析只用 `--porcelain` / `-z` 这类结构化输出。

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use crate::error::{GiftError, GiftResult};

/// 这些变量会让 `git -C <repo>` 仍然指向另一个仓库或索引。
/// gift 的每个操作都明确指定仓库，因此不能继承调用方环境里的仓库定位变量。
const SCRUBBED_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_OPTIONAL_LOCKS",
];

fn command(repo: &Path, args: &[&str], read_only: bool) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(args);
    for name in SCRUBBED_ENV {
        command.env_remove(name);
    }
    if read_only {
        // 只读查询不刷新 index，也不应在后台等待终端凭据。
        command.env("GIT_OPTIONAL_LOCKS", "0");
        command.env("GIT_NO_LAZY_FETCH", "1");
        command.env("GIT_TERMINAL_PROMPT", "0");
    }
    command.stdin(Stdio::null());
    command
}

pub fn run(repo: &Path, args: &[&str]) -> GiftResult<Output> {
    command(repo, args, false)
        .output()
        .map_err(|e| GiftError::io(repo, e))
}

pub fn run_readonly(repo: &Path, args: &[&str]) -> GiftResult<Output> {
    command(repo, args, true)
        .output()
        .map_err(|e| GiftError::io(repo, e))
}

/// 对补丁只消费限定前缀，同时排空诊断管道，防止子进程因管道写满而阻塞。
pub(crate) fn readonly_prefix(repo: &Path, args: &[&str], limit: usize) -> GiftResult<Vec<u8>> {
    let mut child = command(repo, args, true)
        .env_remove("GIT_GLOB_PATHSPECS")
        .env_remove("GIT_NOGLOB_PATHSPECS")
        .env_remove("GIT_ICASE_PATHSPECS")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| GiftError::io(repo, e))?;
    let stdout = child.stdout.take().expect("已请求 stdout 管道");
    let mut stderr = child.stderr.take().expect("已请求 stderr 管道");
    let mut output = Vec::new();
    let mut error = Vec::new();
    let (read, status) = std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = stderr.by_ref().take(8192).read_to_end(&mut error);
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        let read = stdout.take(limit as u64).read_to_end(&mut output);
        if read.is_err() || output.len() == limit {
            let _ = child.kill();
        }
        (read, child.wait())
    });
    read.map_err(|e| GiftError::io(repo, e))?;
    let status = status.map_err(|e| GiftError::io(repo, e))?;
    if !status.success() && output.len() < limit {
        return Err(git_failure(
            repo,
            args,
            &Output {
                status,
                stdout: output,
                stderr: error,
            },
        ));
    }
    Ok(output)
}

pub fn run_ok(repo: &Path, args: &[&str]) -> GiftResult<Output> {
    let output = run(repo, args)?;
    if output.status.success() {
        return Ok(output);
    }
    Err(git_failure(repo, args, &output))
}

fn local_command(repo: &Path, args: &[&str]) -> Command {
    let mut cmd = command(repo, args, false);
    cmd.env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_GLOB_PATHSPECS")
        .env_remove("GIT_NOGLOB_PATHSPECS")
        .env_remove("GIT_ICASE_PATHSPECS");
    cmd
}

pub(crate) fn local_input(repo: &Path, args: &[&str], input: &[u8]) -> GiftResult<Output> {
    let mut child = local_command(repo, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| GiftError::io(repo, e))?;
    let mut stdin = child.stdin.take().expect("已请求 stdin 管道");
    let (write, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input));
        let output = child.wait_with_output();
        (writer.join(), output)
    });
    let output = output.map_err(|e| GiftError::io(repo, e))?;
    if !output.status.success() {
        return Err(git_failure(repo, args, &output));
    }
    write
        .map_err(|_| GiftError::Other("Git 输入线程异常退出，请核对仓库状态".into()))?
        .map_err(|e| GiftError::io(repo, e))?;
    Ok(output)
}

pub(crate) fn run_ok_local(repo: &Path, args: &[&str]) -> GiftResult<Output> {
    let output = local_command(repo, args)
        .output()
        .map_err(|e| GiftError::io(repo, e))?;
    if !output.status.success() {
        return Err(git_failure(repo, args, &output));
    }
    Ok(output)
}

pub fn run_ok_readonly(repo: &Path, args: &[&str]) -> GiftResult<Output> {
    let output = run_readonly(repo, args)?;
    if output.status.success() {
        return Ok(output);
    }
    Err(git_failure(repo, args, &output))
}

pub fn run_ok_owned(repo: &Path, args: &[String]) -> GiftResult<Output> {
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    run_ok(repo, &borrowed)
}

/// 直接操作指定 Git 配置文件，不依赖仓库发现。
///
/// 子模块元数据损坏时，`git -C <gitdir> config --file ...` 仍会先尝试发现仓库并因
/// 旧的 `core.worktree` 失败；修复元数据时必须绕开仓库发现。
pub fn config_file(file: &Path, args: &[&str]) -> GiftResult<Output> {
    let mut command = Command::new("git");
    command.arg("config").arg("--file").arg(file).args(args);
    for name in SCRUBBED_ENV {
        command.env_remove(name);
    }
    command.env("GIT_OPTIONAL_LOCKS", "0");
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.stdin(Stdio::null());
    command.output().map_err(|e| GiftError::io(file, e))
}

pub fn set_config_file(file: &Path, key: &str, value: &str) -> GiftResult<()> {
    let args = ["--replace-all", key, value];
    let output = config_file(file, &args)?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(GiftError::Git {
        command: format!("git config --file {} {}", file.display(), args.join(" ")),
        stderr: if stderr.is_empty() {
            format!("退出码 {}", output.status)
        } else {
            stderr
        },
    })
}

pub fn text(repo: &Path, args: &[&str]) -> GiftResult<String> {
    let output = run_ok_readonly(repo, args)?;
    String::from_utf8(output.stdout)
        .map(|text| text.trim_end_matches(['\r', '\n']).to_string())
        .map_err(|e| GiftError::GitUtf8(e.to_string()))
}

pub fn raw_text(repo: &Path, args: &[&str]) -> GiftResult<String> {
    let output = run_ok_readonly(repo, args)?;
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
            stderr
        },
    }
}
