//! 自举辅助：让 gift 管理自己的仓库，或从源码 worktree 构建并安装自身。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Subcommand;
use gift_core::{Controller, GiftError, GiftResult, ProjectOptions};

#[derive(Debug, Subcommand)]
pub enum SelfCmd {
    /// 初始化控制目录并登记 gift 自身仓库
    Bootstrap {
        /// 控制目录
        dir: PathBuf,
        /// gift 源码仓库；默认当前目录
        #[arg(long)]
        repo: Option<PathBuf>,
        /// 项目名
        #[arg(long, default_value = "gift")]
        name: String,
    },

    /// 从 gift 源码 worktree 构建并安装 gift / gift-tui
    Install {
        /// gift 源码仓库或 worktree；默认当前目录
        #[arg(long)]
        from: Option<PathBuf>,
        /// 安装目录；默认当前可执行文件所在目录
        #[arg(long)]
        bin_dir: Option<PathBuf>,
    },
}

pub fn run(command: SelfCmd) -> GiftResult<()> {
    match command {
        SelfCmd::Bootstrap { dir, repo, name } => bootstrap(&dir, repo.as_deref(), &name),
        SelfCmd::Install { from, bin_dir } => install(from.as_deref(), bin_dir.as_deref()),
    }
}

fn bootstrap(dir: &Path, repo: Option<&Path>, name: &str) -> GiftResult<()> {
    let repo = repo.unwrap_or_else(|| Path::new("."));
    let repo = repo.canonicalize().map_err(|e| GiftError::io(repo, e))?;
    if !is_gift_source(&repo) {
        return Err(GiftError::Other(format!(
            "不是 gift 源码仓库：{}；需要 Cargo.toml 和 crates/gift-cli、crates/gift-tui",
            repo.display()
        )));
    }
    let init = Controller::init(dir)?;
    let mut controller = Controller::open(&init.root)?;
    let project = controller.add_project(
        &repo,
        ProjectOptions {
            name: Some(name.to_string()),
            ..ProjectOptions::default()
        },
    )?;
    println!("已初始化自举控制目录: {}", init.root.display());
    println!("已登记项目: {} -> {}", project.id, project.path.display());
    println!("下一步:");
    println!("  cd {}", init.root.display());
    println!("  gift worktree add {} <分支> --new", project.id);
    println!("  cd worktrees/{}/<分支路径>", project.id);
    println!("  gift self install");
    Ok(())
}

fn install(from: Option<&Path>, bin_dir: Option<&Path>) -> GiftResult<()> {
    let source = from.unwrap_or_else(|| Path::new("."));
    let source = source
        .canonicalize()
        .map_err(|e| GiftError::io(source, e))?;
    if !is_gift_source(&source) {
        return Err(GiftError::Other(format!(
            "不是 gift 源码仓库或 worktree：{}",
            source.display()
        )));
    }
    let status = Command::new("cargo")
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            "gift-cli",
            "-p",
            "gift-tui",
        ])
        .current_dir(&source)
        .status()
        .map_err(|e| GiftError::io(&source, e))?;
    if !status.success() {
        return Err(GiftError::Other(format!(
            "cargo build 失败（退出码 {}）",
            status
                .code()
                .map_or_else(|| "信号".into(), |code| code.to_string())
        )));
    }

    let target = source.join("target/release");
    let bin_dir = match bin_dir {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_exe()
            .map_err(|e| GiftError::io("current_exe", e))?
            .parent()
            .ok_or_else(|| GiftError::Other("无法确定当前可执行文件目录".into()))?
            .to_path_buf(),
    };
    fs::create_dir_all(&bin_dir).map_err(|e| GiftError::io(&bin_dir, e))?;
    for name in ["gift", "gift-tui"] {
        let source_bin = target.join(name);
        if !source_bin.is_file() {
            return Err(GiftError::Other(format!(
                "构建产物不存在：{}",
                source_bin.display()
            )));
        }
        let destination = bin_dir.join(name);
        install_binary(&source_bin, &destination)?;
        println!("已安装: {}", destination.display());
    }
    Ok(())
}

fn install_binary(source: &Path, destination: &Path) -> GiftResult<()> {
    let parent = destination.parent().ok_or_else(|| {
        GiftError::Other(format!("安装路径没有父目录：{}", destination.display()))
    })?;
    fs::create_dir_all(parent).map_err(|e| GiftError::io(parent, e))?;
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("gift");
    let temp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    if let Err(error) = fs::copy(source, &temp) {
        let _ = fs::remove_file(&temp);
        return Err(GiftError::io(&temp, error));
    }
    if let Err(error) = fs::rename(&temp, destination) {
        let _ = fs::remove_file(&temp);
        return Err(GiftError::io(destination, error));
    }
    Ok(())
}

fn is_gift_source(path: &Path) -> bool {
    path.join("Cargo.toml").is_file()
        && path.join("crates/gift-cli/Cargo.toml").is_file()
        && path.join("crates/gift-tui/Cargo.toml").is_file()
}
