//! gift 命令行：只做参数组装与展示，所有项目/工作树语义在 gift-core。

mod report;
mod selfcmd;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use gift_core::{
    Controller, CurrentLocation, DirectoryOptions, DoctorReport, DoctorStatus, FlowDiagnosis,
    FlowKind, GiftError, GiftResult, GroupSummary, MigrateResult, Ownership, ProjectOptions,
    ProjectStatus, ProjectSummary, TaskCandidate, TaskCheck, TaskStatus, TaskSummary, Workflow,
    WorkspaceContext, WorktreeAddOptions, WorktreeInfo, find_root,
};

#[derive(Debug, Parser)]
#[command(
    name = "gift",
    version,
    about = "任意 Git 仓库的多项目工作树控制器",
    long_about = "gift 在一个控制目录里登记多个 Git 仓库，管理工作树。\n\
                  状态全部放在控制目录的 .gift/；支持项目迁移、工作树生命周期和自举。\n\
                  不自动 fetch/push、不自动合并、不删除分支、不自动清理工作树，也不执行项目脚本。"
)]
struct Cli {
    /// 控制目录；默认从当前目录向上查找 .gift/projects.toml
    #[arg(long, global = true, value_name = "DIR")]
    root: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 初始化一个控制目录
    Init {
        /// 控制目录；省略时用 --root，否则用当前目录
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 登记、查看或移除项目
    #[command(alias = "p")]
    Project {
        #[command(subcommand)]
        command: ProjectCmd,
    },

    /// 登记、查看或移除用户自由管理的目录
    #[command(alias = "directory")]
    Dir {
        #[command(subcommand)]
        command: DirCmd,
    },

    /// 登记、查看或移除项目组
    #[command(alias = "g")]
    Group {
        #[command(subcommand)]
        command: GroupCmd,
    },

    /// 发现、创建、关联和查看跨仓库任务
    #[command(alias = "t")]
    Task {
        #[command(subcommand)]
        command: TaskCmd,
    },

    /// 查看、创建或删除工作树
    #[command(alias = "wt")]
    Worktree {
        #[command(subcommand)]
        command: WorktreeCmd,
    },

    /// 按 Gitflow 规则创建 feature/release/hotfix 分支和工作树
    Flow {
        #[command(subcommand)]
        command: FlowCmd,
    },

    /// 查看一个或全部项目的工作树状态
    #[command(alias = "st")]
    Status {
        /// 只看指定项目
        project: Option<String>,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 检查控制目录、清单、项目仓库、工作树和锁
    Doctor {
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 输出当前目录所属的项目、分支和任务
    Here {
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 汇总工作树异常和活动任务
    Overview {
        /// 只检查指定项目组
        #[arg(long)]
        group: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 输出工作区清单和当前目录上下文
    Context {
        /// 只读取指定任务的工作树、参考分支和实时状态
        #[arg(long)]
        task: Option<String>,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 输出任务中某个项目的工作树路径；Shell 集成会用它跳转
    Jump {
        task: String,
        project: Option<String>,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 生成 shell 补全脚本
    Completions { shell: Shell },

    /// shell 集成辅助
    Shell {
        #[command(subcommand)]
        command: ShellCmd,
    },

    /// 自举：登记 gift 自身仓库，或从 worktree 构建安装自身
    #[command(name = "self")]
    SelfTool {
        #[command(subcommand)]
        command: selfcmd::SelfCmd,
    },
}

#[derive(Debug, Subcommand)]
enum ShellCmd {
    /// 输出 shell 函数；用于 `gift cd <项目> <分支>`
    Init { shell: Shell },
}

#[derive(Debug, Subcommand)]
enum ProjectCmd {
    /// 登记现有 Git 仓库（不移动、不修改原仓库）
    Add {
        path: PathBuf,
        /// 项目名；默认取仓库目录名
        #[arg(long)]
        name: Option<String>,
        /// 使用指定远端；默认 origin，其次唯一远端
        #[arg(long)]
        remote: Option<String>,
        /// 指定默认分支；默认从远端 HEAD 或本地分支推断
        #[arg(long)]
        default_branch: Option<String>,
        /// 工作流：gitflow（默认）或 trunk
        #[arg(long, value_enum)]
        workflow: Option<WorkflowArg>,
        /// Gitflow 集成分支；默认 develop
        #[arg(long)]
        develop_branch: Option<String>,
        /// Gitflow feature 分支前缀；默认 feature/，例如 feat/
        #[arg(long)]
        feature_prefix: Option<String>,
        /// Gitflow release 分支前缀；默认 release/
        #[arg(long)]
        release_prefix: Option<String>,
        /// Gitflow hotfix 分支前缀；默认 hotfix/
        #[arg(long)]
        hotfix_prefix: Option<String>,
        /// 登记后立即把仓库迁移到 projects/<项目>；链接工作树会一并迁入
        #[arg(long = "move")]
        move_repo: bool,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 把已登记仓库移动到 projects/<项目> 并改为 managed；链接工作树一并迁入
    Migrate {
        id: String,
        /// 允许迁移有未提交改动的主工作树或链接工作树
        #[arg(long)]
        force: bool,
        /// 只检查并显示计划，不移动仓库、不写清单
        #[arg(long)]
        dry_run: bool,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// clone 到控制目录并登记（不递归初始化子模块）
    Clone {
        url: String,
        /// 项目名；默认取 URL 最后一段
        #[arg(long)]
        name: Option<String>,
        /// 使用指定远端；默认 origin
        #[arg(long)]
        remote: Option<String>,
        /// 指定默认分支；默认从远端 HEAD 或本地分支推断
        #[arg(long)]
        default_branch: Option<String>,
        /// 工作流：gitflow（默认）或 trunk
        #[arg(long, value_enum)]
        workflow: Option<WorkflowArg>,
        /// Gitflow 集成分支；默认 develop
        #[arg(long)]
        develop_branch: Option<String>,
        /// Gitflow feature 分支前缀；默认 feature/，例如 feat/
        #[arg(long)]
        feature_prefix: Option<String>,
        /// Gitflow release 分支前缀；默认 release/
        #[arg(long)]
        release_prefix: Option<String>,
        /// Gitflow hotfix 分支前缀；默认 hotfix/
        #[arg(long)]
        hotfix_prefix: Option<String>,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 列出已登记项目
    #[command(alias = "ls")]
    List {
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 查看项目及其工作树
    Show {
        id: String,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 只移除项目登记；不删除仓库、分支或工作树
    Remove {
        id: String,
        /// 仓库不可读或仍有工作树时也移除登记（不删除任何数据）
        #[arg(long)]
        force: bool,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 设置项目工作流（trunk 或 gitflow）
    Workflow {
        id: String,
        /// 目标工作流
        #[arg(value_enum)]
        workflow: WorkflowArg,
        /// Gitflow 集成分支；默认 develop
        #[arg(long)]
        develop_branch: Option<String>,
        /// Gitflow feature 分支前缀；省略时保留原值
        #[arg(long)]
        feature_prefix: Option<String>,
        /// Gitflow release 分支前缀；省略时保留原值
        #[arg(long)]
        release_prefix: Option<String>,
        /// Gitflow hotfix 分支前缀；省略时保留原值
        #[arg(long)]
        hotfix_prefix: Option<String>,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum WorkflowArg {
    Trunk,
    Gitflow,
}

impl From<WorkflowArg> for Workflow {
    fn from(value: WorkflowArg) -> Self {
        match value {
            WorkflowArg::Trunk => Self::Trunk,
            WorkflowArg::Gitflow => Self::Gitflow,
        }
    }
}

#[derive(Debug, Subcommand)]
enum FlowCmd {
    /// 只读检查 Gitflow 配置、实际分支和潜在基点差异
    Inspect {
        project: String,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 从 develop 创建 feature/<名称> 分支和工作树
    Feature {
        project: String,
        /// 短名称；可带 feature/ 前缀
        name: String,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 从 develop 创建 release/<版本> 分支和工作树
    Release {
        project: String,
        /// 版本或短名称；可带 release/ 前缀
        version: String,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 从生产分支创建 hotfix/<版本> 分支和工作树
    Hotfix {
        project: String,
        /// 版本或短名称；可带 hotfix/ 前缀
        version: String,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum DirCmd {
    /// 登记一个已存在的用户目录；不移动、不修改、不删除
    Add {
        path: PathBuf,
        /// 目录名；默认取目录最后一段
        #[arg(long)]
        name: Option<String>,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 列出用户自由管理的目录
    List {
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 只移除用户目录登记；目录和内容不会被删除
    Remove {
        id: String,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum GroupCmd {
    /// 把多个项目登记为一个逻辑项目组
    Add {
        id: String,
        projects: Vec<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 列出项目组
    #[command(alias = "ls")]
    List {
        #[arg(long)]
        json: bool,
    },
    /// 查看项目组
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// 只移除项目组登记；不删除项目或工作树
    Remove {
        id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FlowKindArg {
    Feature,
    Release,
    Hotfix,
}

impl From<FlowKindArg> for FlowKind {
    fn from(value: FlowKindArg) -> Self {
        match value {
            FlowKindArg::Feature => Self::Feature,
            FlowKindArg::Release => Self::Release,
            FlowKindArg::Hotfix => Self::Hotfix,
        }
    }
}

#[derive(Debug, Subcommand)]
enum TaskCmd {
    /// 列出任务
    #[command(alias = "ls")]
    List {
        #[arg(long)]
        json: bool,
    },
    /// 查看任务及实时工作树状态
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// 从现有 managed 工作树发现同名跨仓库候选
    Discover {
        /// 包含已完整登记的候选
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// 在多个项目创建 Gitflow 分支和工作树并登记任务
    Create {
        id: String,
        projects: Vec<String>,
        #[arg(long, value_enum, default_value = "feature")]
        kind: FlowKindArg,
        /// 只预检并列出创建计划
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 把已有 managed 工作树登记为任务；不创建或移动工作树
    Adopt {
        id: String,
        #[arg(long)]
        branch: String,
        projects: Vec<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 给已有任务增加一个项目工作树
    Attach {
        id: String,
        project: String,
        #[arg(long)]
        branch: String,
        #[arg(long)]
        json: bool,
    },
    /// 查看一个或全部任务的实时工作树状态
    Status {
        id: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 按项目列出分支提交、暂存、未暂存和未跟踪变更
    Diff {
        #[command(flatten)]
        options: report::Options,
        /// 仅输出各层统计，省略文件清单和提交标题
        #[arg(long, conflicts_with = "json")]
        stat: bool,
    },
    /// 生成任务交接摘要，含变更、工作树路径、上游和集成诊断
    Handoff(report::Options),
    /// 检查任务工作树是否具备收尾条件
    Check {
        id: String,
        /// 补充同步、集成和移除诊断，退出码仍由工作树检查决定
        #[arg(long)]
        full: bool,
        #[arg(long)]
        json: bool,
    },
    /// 归档任务；保留工作树和分支
    Archive {
        id: String,
        #[arg(long)]
        undo: bool,
        #[arg(long)]
        json: bool,
    },
    /// 只移除任务登记；不删除工作树或分支
    Remove {
        id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum WorktreeCmd {
    /// 只读检查托管工作树的移除条件和任务关联
    Candidates {
        /// 仅检查指定项目
        project: Option<String>,
        /// 逐树统计普通文件占用，跳过符号链接并对硬链接去重
        #[arg(long)]
        size: bool,
        #[arg(long)]
        json: bool,
    },
    /// 列出项目的工作树
    #[command(alias = "ls")]
    List {
        project: String,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 为已有分支创建工作树；新建分支必须显式 --new
    Add {
        project: String,
        branch: String,
        /// 显式创建分支（默认从项目的默认分支开始）
        #[arg(long)]
        new: bool,
        /// 新分支的起点；只能和 --new 一起使用
        #[arg(long)]
        from: Option<String>,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 幂等确保工作树存在：已有 managed 工作树直接返回，否则创建
    Ensure {
        project: String,
        branch: String,
        /// 新建分支时的起点；分支已存在时忽略
        #[arg(long)]
        from: Option<String>,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 删除工具管理的工作树；分支保留
    Remove {
        project: String,
        branch: String,
        /// 显式越过未提交改动检查（合并/变基中仍拒绝）
        #[arg(long)]
        force: bool,
        /// 只检查并显示将删除的工作树，不执行删除
        #[arg(long)]
        dry_run: bool,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 输出工作树路径，便于 shell 脚本和 cd
    Path {
        project: String,
        branch: String,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 清理项目里已不存在的工具管理工作树元数据
    Prune {
        project: String,
        /// 只显示将清理的元数据，不执行
        #[arg(long)]
        dry_run: bool,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },

    /// 把工具管理工作树的路径调整为与分支名一致（旧 `~` 路径迁移到目录层级）
    Rehome {
        project: String,
        /// 只显示将调整的路径，不移动工作树
        #[arg(long)]
        dry_run: bool,
        /// 以 JSON 输出到标准输出
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("错误: {error}");
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> GiftResult<()> {
    match cli.command {
        Commands::Init { dir, json } => {
            let root = cli.root.unwrap_or(dir);
            let result = Controller::init(&root)?;
            if json {
                return print_json(&result);
            }
            println!("已初始化控制目录: {}", result.root.display());
            println!("清单: {}", result.manifest_path.display());
            println!("下一步:");
            println!("  gift project add <仓库路径> --name <项目>");
            println!("  gift project clone <URL> --name <项目>");
            println!("  gift-tui --root {}", result.root.display());
            Ok(())
        }
        Commands::Project { command } => {
            let root = resolve_root(cli.root)?;
            let mut controller = Controller::open(&root)?;
            match command {
                ProjectCmd::Add {
                    path,
                    name,
                    remote,
                    default_branch,
                    workflow,
                    develop_branch,
                    feature_prefix,
                    release_prefix,
                    hotfix_prefix,
                    move_repo,
                    json,
                } => {
                    let project = controller.add_project(
                        &path,
                        ProjectOptions {
                            name,
                            remote,
                            default_branch,
                            workflow: workflow.map(Into::into),
                            develop_branch,
                            feature_prefix,
                            release_prefix,
                            hotfix_prefix,
                        },
                    )?;
                    if move_repo {
                        match controller.migrate_project(&project.id, false, false) {
                            Ok(result) => {
                                if json {
                                    let final_project = controller.project(&project.id)?.summary();
                                    print_json(&ProjectAddResult {
                                        project: final_project,
                                        migration: Some(result),
                                    })
                                } else {
                                    println!("已登记项目: {}", project.id);
                                    print_migration(&result);
                                    Ok(())
                                }
                            }
                            Err(error) => {
                                eprintln!(
                                    "提示: 项目已登记为 adopted，迁移未完成；修复后执行 `gift project migrate {}`",
                                    project.id
                                );
                                Err(error)
                            }
                        }
                    } else if json {
                        print_json(&ProjectAddResult {
                            project: project.summary(),
                            migration: None,
                        })
                    } else {
                        println!("已登记项目: {}", project.id);
                        print_project(&project.summary(), "");
                        Ok(())
                    }
                }
                ProjectCmd::Migrate {
                    id,
                    force,
                    dry_run,
                    json,
                } => {
                    let result = controller.migrate_project(&id, force, dry_run)?;
                    if json {
                        print_json(&result)
                    } else {
                        print_migration(&result);
                        Ok(())
                    }
                }
                ProjectCmd::Clone {
                    url,
                    name,
                    remote,
                    default_branch,
                    workflow,
                    develop_branch,
                    feature_prefix,
                    release_prefix,
                    hotfix_prefix,
                    json,
                } => {
                    let project = controller.clone_project(
                        &url,
                        ProjectOptions {
                            name,
                            remote,
                            default_branch,
                            workflow: workflow.map(Into::into),
                            develop_branch,
                            feature_prefix,
                            release_prefix,
                            hotfix_prefix,
                        },
                    )?;
                    if json {
                        print_json(&project.summary())
                    } else {
                        println!("已克隆并登记项目: {}", project.id);
                        print_project(&project.summary(), "");
                        Ok(())
                    }
                }
                ProjectCmd::List { json } => {
                    let projects: Vec<ProjectSummary> = controller
                        .projects()?
                        .into_iter()
                        .map(|project| project.summary())
                        .collect();
                    if json {
                        print_json(&projects)
                    } else {
                        if projects.is_empty() {
                            println!("（没有已登记项目）");
                            return Ok(());
                        }
                        println!("项目\t所有权\t工作流\t默认分支\t路径");
                        for project in &projects {
                            println!(
                                "{}\t{}\t{}\t{}\t{}",
                                project.id,
                                project.ownership.as_str(),
                                project.workflow.as_str(),
                                project.default_branch,
                                project.path.display()
                            );
                        }
                        Ok(())
                    }
                }
                ProjectCmd::Show { id, json } => {
                    let statuses = controller.project_status(Some(&id))?;
                    if json {
                        print_json(&statuses)
                    } else {
                        print_statuses(&statuses);
                        Ok(())
                    }
                }
                ProjectCmd::Remove { id, force, json } => {
                    controller.remove_project_force(&id, force)?;
                    if json {
                        print_json(&RemovedProject { id, removed: true })
                    } else {
                        println!("已移除项目登记: {id}（仓库未删除，工作树也不删除）");
                        Ok(())
                    }
                }
                ProjectCmd::Workflow {
                    id,
                    workflow,
                    develop_branch,
                    feature_prefix,
                    release_prefix,
                    hotfix_prefix,
                    json,
                } => {
                    let project = controller.set_project_workflow_with_prefixes(
                        &id,
                        workflow.into(),
                        develop_branch.as_deref(),
                        feature_prefix.as_deref(),
                        release_prefix.as_deref(),
                        hotfix_prefix.as_deref(),
                    )?;
                    if json {
                        print_json(&project.summary())
                    } else {
                        println!("已更新项目工作流: {}", project.id);
                        print_project(&project.summary(), "");
                        Ok(())
                    }
                }
            }
        }
        Commands::Flow { command } => {
            let root = resolve_root(cli.root)?;
            let controller = Controller::open(&root)?;
            match command {
                FlowCmd::Inspect { project, json } => {
                    let diagnosis = controller.flow_inspect(&project)?;
                    if json {
                        print_json(&diagnosis)
                    } else {
                        print_flow_diagnosis(&diagnosis);
                        Ok(())
                    }
                }
                FlowCmd::Feature {
                    project,
                    name,
                    json,
                } => run_flow(&controller, &project, FlowKind::Feature, &name, json),
                FlowCmd::Release {
                    project,
                    version,
                    json,
                } => run_flow(&controller, &project, FlowKind::Release, &version, json),
                FlowCmd::Hotfix {
                    project,
                    version,
                    json,
                } => run_flow(&controller, &project, FlowKind::Hotfix, &version, json),
            }
        }
        Commands::Dir { command } => {
            let root = resolve_root(cli.root)?;
            let mut controller = Controller::open(&root)?;
            match command {
                DirCmd::Add { path, name, json } => {
                    let directory = controller.add_directory(&path, DirectoryOptions { name })?;
                    if json {
                        print_json(&directory)
                    } else {
                        println!(
                            "已登记用户目录: {} -> {}（内容仍由用户自由管理）",
                            directory.id,
                            directory.path.display()
                        );
                        Ok(())
                    }
                }
                DirCmd::List { json } => {
                    let directories = controller.directories()?;
                    if json {
                        print_json(&directories)
                    } else if directories.is_empty() {
                        println!("（没有已登记的用户目录）");
                        Ok(())
                    } else {
                        println!("目录\t路径");
                        for directory in &directories {
                            println!("{}\t{}", directory.id, directory.path.display());
                        }
                        Ok(())
                    }
                }
                DirCmd::Remove { id, json } => {
                    controller.remove_directory(&id)?;
                    if json {
                        print_json(&RemovedDirectory { id, removed: true })
                    } else {
                        println!("已移除用户目录登记: {id}（目录和内容未删除）");
                        Ok(())
                    }
                }
            }
        }
        Commands::Group { command } => {
            let root = resolve_root(cli.root)?;
            let mut controller = Controller::open(&root)?;
            match command {
                GroupCmd::Add {
                    id,
                    projects,
                    description,
                    json,
                } => {
                    let group = controller.add_group(&id, description, projects)?;
                    if json {
                        print_json(&group)
                    } else {
                        print_group(&group);
                        Ok(())
                    }
                }
                GroupCmd::List { json } => {
                    let groups = controller.groups()?;
                    if json {
                        print_json(&groups)
                    } else {
                        print_groups(&groups);
                        Ok(())
                    }
                }
                GroupCmd::Show { id, json } => {
                    let group = controller.group(&id)?;
                    if json {
                        print_json(&group)
                    } else {
                        print_group(&group);
                        Ok(())
                    }
                }
                GroupCmd::Remove { id, json } => {
                    controller.remove_group(&id)?;
                    if json {
                        print_json(&RemovedGroup { id, removed: true })
                    } else {
                        println!("已移除项目组登记: {id}（项目和内容未删除）");
                        Ok(())
                    }
                }
            }
        }
        Commands::Task { command } => {
            let root = resolve_root(cli.root)?;
            let mut controller = Controller::open(&root)?;
            match command {
                TaskCmd::List { json } => {
                    let tasks = controller.tasks()?;
                    if json {
                        print_json(&tasks)
                    } else {
                        print_tasks(&tasks);
                        Ok(())
                    }
                }
                TaskCmd::Show { id, json } => {
                    let statuses = controller.task_status(Some(&id))?;
                    let status = statuses
                        .into_iter()
                        .next()
                        .ok_or_else(|| GiftError::TaskNotFound(id.clone()))?;
                    if json {
                        print_json(&status)
                    } else {
                        print_task_status(&status);
                        Ok(())
                    }
                }
                TaskCmd::Discover { all, json } => {
                    let mut candidates = controller.discover_tasks()?;
                    if !all {
                        candidates
                            .retain(|c| c.kind != gift_core::model::CandidateKind::Registered);
                    }
                    if json {
                        print_json(&candidates)
                    } else {
                        print_task_candidates(&candidates);
                        Ok(())
                    }
                }
                TaskCmd::Create {
                    id,
                    projects,
                    kind,
                    dry_run,
                    description,
                    json,
                } => {
                    if dry_run {
                        let plan = controller.plan_task(&id, &projects, kind.into())?;
                        if json {
                            return print_json(&plan);
                        }
                        println!(
                            "[dry-run] 任务 {id}，计划创建 {} 个工作树",
                            plan.entries.len()
                        );
                        println!("项目\t起点\t分支\t路径");
                        for row in plan.entries {
                            println!(
                                "{}\t{}\t{}\t{}",
                                row.project,
                                row.base,
                                row.branch,
                                row.path.display()
                            );
                        }
                        for warning in plan.warnings {
                            eprintln!("警告: {warning}");
                        }
                        return Ok(());
                    }
                    let task = controller.create_task(&id, description, projects, kind.into())?;
                    if json {
                        print_json(&task)
                    } else {
                        print_task(&task);
                        Ok(())
                    }
                }
                TaskCmd::Adopt {
                    id,
                    branch,
                    projects,
                    description,
                    json,
                } => {
                    let task = controller.adopt_task(&id, &branch, projects, description)?;
                    if json {
                        print_json(&task)
                    } else {
                        print_task(&task);
                        Ok(())
                    }
                }
                TaskCmd::Attach {
                    id,
                    project,
                    branch,
                    json,
                } => {
                    let task = controller.attach_task(&id, &project, &branch)?;
                    if json {
                        print_json(&task)
                    } else {
                        print_task(&task);
                        Ok(())
                    }
                }
                TaskCmd::Status { id, json } => {
                    let statuses = controller.task_status(id.as_deref())?;
                    if json {
                        print_json(&statuses)
                    } else {
                        for status in &statuses {
                            print_task_status(status);
                        }
                        Ok(())
                    }
                }
                TaskCmd::Diff { options, stat } => report::diff(&controller, options, stat),
                TaskCmd::Handoff(options) => report::handoff(&controller, options),
                TaskCmd::Check { id, full, json } => {
                    let check = if full {
                        let review = controller.review_task(&id)?;
                        if json {
                            print_json(&review)?;
                        } else {
                            print_task_check(&review.check, true);
                            println!("同步与集成（基于本地引用，独立于工作树检查）");
                            for row in &review.reviews {
                                println!("  {}\t{}\t{}", row.project, row.branch, row.summary());
                            }
                        }
                        review.check
                    } else {
                        let check = controller.task_check(&id)?;
                        if json {
                            print_json(&check)?;
                        } else {
                            print_task_check(&check, false);
                        }
                        check
                    };
                    if check.ok {
                        Ok(())
                    } else {
                        Err(GiftError::Other(format!("任务 {id} 未通过收尾检查")))
                    }
                }
                TaskCmd::Archive { id, undo, json } => {
                    let task = controller.archive_task(&id, !undo)?;
                    if json {
                        print_json(&task)
                    } else {
                        println!(
                            "{}任务: {}（工作树和分支未删除）",
                            if task.archived {
                                "已归档"
                            } else {
                                "已取消归档"
                            },
                            task.id
                        );
                        Ok(())
                    }
                }
                TaskCmd::Remove { id, json } => {
                    controller.remove_task(&id)?;
                    if json {
                        print_json(&RemovedTask { id, removed: true })
                    } else {
                        println!("已移除任务登记: {id}（工作树和分支未删除）");
                        Ok(())
                    }
                }
            }
        }
        Commands::Worktree { command } => {
            let root = resolve_root(cli.root)?;
            let controller = Controller::open(&root)?;
            match command {
                WorktreeCmd::Candidates {
                    project,
                    size,
                    json,
                } => {
                    let candidates = controller.worktree_candidates(project.as_deref(), size)?;
                    if json {
                        return print_json(&candidates);
                    }
                    print_candidates(&candidates);
                    Ok(())
                }
                WorktreeCmd::List { project, json } => {
                    let worktrees = controller.list_worktrees(&project)?;
                    if json {
                        print_json(&worktrees)
                    } else {
                        print_worktrees(&worktrees, "");
                        Ok(())
                    }
                }
                WorktreeCmd::Add {
                    project,
                    branch,
                    new,
                    from,
                    json,
                } => {
                    let worktree = controller.worktree_add(
                        &project,
                        &branch,
                        &WorktreeAddOptions {
                            new_branch: new,
                            from,
                        },
                    )?;
                    if json {
                        return print_json(&worktree);
                    } else if new {
                        println!(
                            "已创建分支与工作树: {branch} -> {}",
                            worktree.path.display()
                        );
                    } else {
                        println!("已创建工作树: {branch} -> {}", worktree.path.display());
                    }
                    Ok(())
                }
                WorktreeCmd::Ensure {
                    project,
                    branch,
                    from,
                    json,
                } => {
                    let result = controller.ensure_worktree(&project, &branch, from.as_deref())?;
                    if json {
                        print_json(&result)
                    } else if result.created {
                        println!(
                            "已确保工作树存在: {branch} -> {}",
                            result.worktree.path.display()
                        );
                        Ok(())
                    } else {
                        println!(
                            "工作树已存在: {branch} -> {}",
                            result.worktree.path.display()
                        );
                        Ok(())
                    }
                }
                WorktreeCmd::Remove {
                    project,
                    branch,
                    force,
                    dry_run,
                    json,
                } => {
                    if dry_run {
                        let target = controller.worktree_remove_check(&project, &branch, force)?;
                        if json {
                            return print_json(&target);
                        }
                        println!(
                            "[dry-run] 将移除工作树: {branch} -> {}",
                            target.path.display()
                        );
                        return Ok(());
                    }
                    let removed = controller.worktree_remove(&project, &branch, force)?;
                    if json {
                        print_json(&removed)
                    } else {
                        println!("已移除工作树: {branch} -> {}", removed.path.display());
                        println!("分支保留: {branch}");
                        Ok(())
                    }
                }
                WorktreeCmd::Path {
                    project,
                    branch,
                    json,
                } => {
                    let path = controller.worktree_path(&project, &branch)?;
                    if json {
                        print_json(&WorktreePath { path })
                    } else {
                        println!("{}", path.display());
                        Ok(())
                    }
                }
                WorktreeCmd::Prune {
                    project,
                    dry_run,
                    json,
                } => {
                    let lines = controller.prune_worktrees(&project, dry_run)?;
                    if json {
                        print_json(&PruneResult { dry_run, lines })
                    } else if lines.is_empty() {
                        println!("（没有可清理的工作树元数据）");
                        Ok(())
                    } else {
                        for line in lines {
                            if dry_run {
                                println!("[dry-run] {line}");
                            } else {
                                println!("{line}");
                            }
                        }
                        Ok(())
                    }
                }
                WorktreeCmd::Rehome {
                    project,
                    dry_run,
                    json,
                } => {
                    let moves = controller.rehome_worktrees(&project, dry_run)?;
                    if json {
                        print_json(&moves)
                    } else if moves.is_empty() {
                        println!("（工作树路径已是新格式）");
                        Ok(())
                    } else {
                        for row in moves {
                            let branch = row.branch.as_deref().unwrap_or("(detached)");
                            if dry_run {
                                println!(
                                    "[dry-run] 将调整工作树路径: {branch} -> {} -> {}",
                                    row.source.display(),
                                    row.destination.display()
                                );
                            } else {
                                println!(
                                    "已调整工作树路径: {branch} -> {}",
                                    row.destination.display()
                                );
                            }
                        }
                        Ok(())
                    }
                }
            }
        }
        Commands::Here { json } => {
            let root = resolve_root(cli.root)?;
            let controller = Controller::open(&root)?;
            let cwd = std::env::current_dir().map_err(|e| GiftError::io(".", e))?;
            let location = controller
                .locate(&cwd)?
                .ok_or(GiftError::NotInsideProject(cwd))?;
            if json {
                print_json(&location)
            } else {
                print_current_location(&location);
                Ok(())
            }
        }
        Commands::Overview { group, json } => {
            let root = resolve_root(cli.root)?;
            let view = Controller::open(&root)?.overview(group.as_deref())?;
            if json {
                return print_json(&view);
            }
            println!(
                "{} · {} 个项目 · {} 个工作树 · {} 个活动任务",
                group.as_deref().unwrap_or("工作区"),
                view.projects,
                view.worktrees,
                view.active_tasks.len()
            );
            println!(
                "未提交 {}   冲突 {}   操作中 {}   领先上游 {}   落后上游 {}",
                view.dirty, view.conflicted, view.in_progress, view.ahead, view.behind
            );
            if !view.attention.is_empty() {
                println!("需要关注");
                print_statuses(&view.attention);
            }
            if !view.active_tasks.is_empty() {
                print_tasks(&view.active_tasks);
            }
            for warning in view.warnings {
                eprintln!("警告: {warning}");
            }
            Ok(())
        }
        Commands::Context { task, json } => {
            let root = resolve_root(cli.root)?;
            let controller = Controller::open(&root)?;
            if let Some(task) = task {
                let ctx = controller.task_context(&task)?;
                if json {
                    return print_json(&ctx);
                }
                println!("任务 {} · {}", ctx.task.id, ctx.root.display());
                println!("项目\t分支\t参考分支\t工作区\t路径");
                for row in ctx.worktrees {
                    let w = row.status;
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        w.project,
                        w.branch,
                        row.base,
                        check_state(&w),
                        w.path
                            .as_deref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "—".into())
                    );
                }
                for warning in ctx.warnings {
                    eprintln!("警告: {warning}");
                }
                return Ok(());
            }
            let cwd = std::env::current_dir().map_err(|e| GiftError::io(".", e))?;
            let context = controller.context(&cwd)?;
            if json {
                print_json(&context)
            } else {
                print_context(&context);
                Ok(())
            }
        }
        Commands::Jump {
            task,
            project,
            json,
        } => {
            let root = resolve_root(cli.root)?;
            let controller = Controller::open(&root)?;
            let path = controller.task_worktree_path(&task, project.as_deref())?;
            if json {
                print_json(&WorktreePath { path })
            } else {
                println!("{}", path.display());
                Ok(())
            }
        }
        Commands::Status { project, json } => {
            let root = resolve_root(cli.root)?;
            let controller = Controller::open(&root)?;
            let statuses = controller.project_status(project.as_deref())?;
            if json {
                print_json(&statuses)
            } else {
                if statuses.is_empty() {
                    println!("（没有已登记项目）");
                } else {
                    print_statuses(&statuses);
                }
                Ok(())
            }
        }
        Commands::Doctor { json } => {
            let root = resolve_root(cli.root)?;
            let controller = Controller::open(&root)?;
            let report = controller.doctor();
            if json {
                print_json(&report)?;
            } else {
                print_doctor(&report);
            }
            if report.has_errors() {
                return Err(GiftError::Other("doctor 发现错误".into()));
            }
            Ok(())
        }
        Commands::Completions { shell } => {
            clap_complete::generate(shell, &mut Cli::command(), "gift", &mut std::io::stdout());
            Ok(())
        }
        Commands::Shell { command } => {
            let ShellCmd::Init { shell } = command;
            print_shell_init(shell)
        }
        Commands::SelfTool { command } => selfcmd::run(command),
    }
}

fn resolve_root(root: Option<PathBuf>) -> GiftResult<PathBuf> {
    if let Some(root) = root {
        return Ok(root);
    }
    let cwd = std::env::current_dir().map_err(|e| GiftError::io(".", e))?;
    find_root(&cwd).ok_or(GiftError::NotInitialized(cwd))
}

#[derive(serde::Serialize)]
struct JsonOutput<T> {
    schema_version: u32,
    data: T,
}

#[derive(serde::Serialize)]
struct ProjectAddResult {
    project: ProjectSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    migration: Option<MigrateResult>,
}

#[derive(serde::Serialize)]
struct RemovedProject {
    id: String,
    removed: bool,
}

#[derive(serde::Serialize)]
struct RemovedDirectory {
    id: String,
    removed: bool,
}

#[derive(serde::Serialize)]
struct RemovedGroup {
    id: String,
    removed: bool,
}

#[derive(serde::Serialize)]
struct RemovedTask {
    id: String,
    removed: bool,
}

#[derive(serde::Serialize)]
struct WorktreePath {
    path: PathBuf,
}

#[derive(serde::Serialize)]
struct PruneResult {
    dry_run: bool,
    lines: Vec<String>,
}

fn print_json<T: serde::Serialize>(value: &T) -> GiftResult<()> {
    let output = JsonOutput {
        schema_version: 1,
        data: value,
    };
    let text = serde_json::to_string_pretty(&output)
        .map_err(|e| GiftError::Other(format!("无法序列化 JSON：{e}")))?;
    println!("{text}");
    Ok(())
}

fn print_doctor(report: &DoctorReport) {
    println!("控制目录: {}", report.root.display());
    if let Some(version) = &report.git_version {
        println!("Git: {version}");
    }
    for check in &report.checks {
        let label = match check.status {
            DoctorStatus::Ok => "ok",
            DoctorStatus::Warning => "warn",
            DoctorStatus::Error => "error",
        };
        println!("[{label}] {}: {}", check.name, check.message);
    }
}

fn print_shell_init(shell: Shell) -> GiftResult<()> {
    let script = match shell {
        Shell::Bash | Shell::Zsh => {
            r#"gift() {
  case "${1:-}" in
    tui)
      shift
      local tmp file dir='' rc=0
      tmp="$(command mktemp -d "${TMPDIR:-/tmp}/gift-tui.XXXXXXXXXX")" || return $?
      file="$tmp/cwd"
      command gift-tui --cwd-file "$file" "$@" || rc=$?
      if [[ $rc == 0 && ( -e "$file" || -L "$file" ) ]]; then
        if [[ ! -f "$file" || -L "$file" ]] || IFS= read -r dir < "$file" || [[ $dir != /* || $dir == *$'\r'* ]]; then
          rc=1
        fi
      fi
      if ! command rm -f -- "$file" || ! command rmdir -- "$tmp"; then
        [[ $rc != 0 ]] || rc=1
      fi
      if [[ $rc == 0 && -n "$dir" ]]; then
        builtin cd -- "$dir" || rc=$?
      fi
      return "$rc"
      ;;
    cd)
      shift
      local dir
      dir="$(command gift worktree path "$@")" || return $?
      cd "$dir" || return $?
      ;;
    jump)
      shift
      local dir
      dir="$(command gift jump "$@")" || return $?
      cd "$dir" || return $?
      ;;
    st)
      shift
      command gift status "$@"
      ;;
    tasks)
      shift
      command gift task list "$@"
      ;;
    ls)
      shift
      command gift project list "$@"
      ;;
    *)
      command gift "$@"
      ;;
  esac
}"#
        }
        Shell::Fish => {
            r#"function gift
    if test (count $argv) -eq 0
        command gift $argv
        return $status
    end
    switch $argv[1]
        case tui
            set -l base /tmp
            if set -q TMPDIR; and test -n "$TMPDIR"
                set base "$TMPDIR"
            end
            set -l tmp (command mktemp -d "$base/gift-tui.XXXXXXXXXX" | string collect)
            or return $status
            set -l file "$tmp/cwd"
            set -l dir ''
            command gift-tui --cwd-file "$file" $argv[2..-1]
            set -l rc $status
            if test $rc -eq 0; and test -L "$file"
                set rc 1
            else if test $rc -eq 0; and test -e "$file"
                if not test -f "$file"; or not read -z dir < "$file"; or not string match -rq '^/[^\r\n]*\z' -- "$dir"
                    set rc 1
                end
            end
            if not command rm -f -- "$file"; or not command rmdir -- "$tmp"
                test $rc -ne 0; or set rc 1
            end
            if test $rc -eq 0; and test -n "$dir"
                builtin cd -- "$dir"
                return $status
            end
            return $rc
        case cd
            set -l dir (command gift worktree path $argv[2..-1])
            or return $status
            cd $dir
        case jump
            set -l dir (command gift jump $argv[2..-1])
            or return $status
            cd $dir
        case st
            command gift status $argv[2..-1]
        case tasks
            command gift task list $argv[2..-1]
        case ls
            command gift project list $argv[2..-1]
        case '*'
            command gift $argv
    end
end"#
        }
        _ => {
            return Err(GiftError::Other(
                "shell init 目前只支持 bash、zsh 和 fish".into(),
            ));
        }
    };
    println!("{script}");
    Ok(())
}

fn run_flow(
    controller: &Controller,
    project: &str,
    kind: FlowKind,
    name: &str,
    json: bool,
) -> GiftResult<()> {
    let result = controller.flow_add(project, kind, name)?;
    if json {
        print_json(&result)
    } else {
        println!(
            "已创建 Gitflow {} 分支与工作树: {}（基于 {}）-> {}",
            kind.as_str(),
            result.branch,
            result.base,
            result.worktree.path.display()
        );
        Ok(())
    }
}

fn print_flow_diagnosis(diagnosis: &FlowDiagnosis) {
    println!("项目: {}", diagnosis.project);
    println!("工作流: {}", diagnosis.workflow.as_str());
    println!("生产分支: {}", diagnosis.production_branch);
    println!(
        "集成分支: {}（{}）",
        diagnosis.integration_branch,
        if diagnosis.integration_exists {
            "存在"
        } else {
            "不存在"
        }
    );
    if !diagnosis.candidates.is_empty() {
        println!("候选集成分支:");
        for candidate in &diagnosis.candidates {
            let mut flags: Vec<String> = Vec::new();
            if candidate.local {
                flags.push("本地".to_string());
            }
            if candidate.remote {
                flags.push("远端".to_string());
            }
            if let (Some(ahead), Some(behind)) =
                (candidate.ahead_of_integration, candidate.behind_integration)
            {
                flags.push(format!("领先 {ahead} / 落后 {behind}"));
            }
            println!("  {} [{}]", candidate.name, flags.join("，"));
        }
    }
    for warning in &diagnosis.warnings {
        println!("警告: {warning}");
    }
}

fn print_project(project: &ProjectSummary, indent: &str) {
    println!(
        "{indent}工作流: {}；所有权: {}；默认分支: {}；远端: {}",
        project.workflow.as_str(),
        project.ownership.as_str(),
        project.default_branch,
        project.remote.as_deref().unwrap_or("无")
    );
    if let Some(develop) = &project.develop_branch {
        println!("{indent}集成分支: {develop}");
    }
    println!("{indent}路径: {}", project.path.display());
    println!("{indent}工作树根: {}", project.worktree_root.display());
}

fn print_group(group: &GroupSummary) {
    println!("项目组: {}", group.id);
    if let Some(description) = &group.description {
        println!("说明: {description}");
    }
    println!("项目: {}", group.projects.join(", "));
}

fn print_groups(groups: &[GroupSummary]) {
    if groups.is_empty() {
        println!("（没有已登记项目组）");
        return;
    }
    println!("项目组\t项目\t说明");
    for group in groups {
        println!(
            "{}\t{}\t{}",
            group.id,
            group.projects.join(","),
            group.description.as_deref().unwrap_or("")
        );
    }
}

fn print_task(task: &TaskSummary) {
    println!(
        "任务: {}{}",
        task.id,
        if task.archived { "（已归档）" } else { "" }
    );
    if let Some(description) = &task.description {
        println!("说明: {description}");
    }
    for row in &task.worktrees {
        println!("  {}\t{}", row.project, row.branch);
    }
}

fn print_tasks(tasks: &[TaskSummary]) {
    if tasks.is_empty() {
        println!("（没有已登记任务）");
        return;
    }
    println!("任务\t项目\t分支\t状态");
    for task in tasks {
        for row in &task.worktrees {
            println!(
                "{}\t{}\t{}\t{}",
                task.id,
                row.project,
                row.branch,
                if task.archived { "已归档" } else { "活动" }
            );
        }
    }
}

fn print_task_candidates(candidates: &[TaskCandidate]) {
    if candidates.is_empty() {
        println!("（当前筛选下没有候选任务）");
        return;
    }
    for candidate in candidates {
        use gift_core::model::CandidateKind;
        let label = match candidate.kind {
            CandidateKind::New => "新候选",
            CandidateKind::Registered => "已登记",
            CandidateKind::Extend => "可补关联",
            CandidateKind::Conflict => "多任务关联，需核对",
        };
        println!(
            "{label}  {}  {}",
            candidate.branch,
            candidate.tasks.join(", ")
        );
        for project in &candidate.projects {
            let mark = if candidate.missing.contains(&project.project) {
                "未登记"
            } else {
                "已登记"
            };
            println!("  {}\t{}\t{mark}", project.project, project.path.display());
        }
    }
}

fn print_task_status(status: &TaskStatus) {
    print_task(&status.task);
    for row in &status.worktrees {
        let state = match (row.exists, row.dirty, row.operation_in_progress) {
            (false, _, _) => "不存在",
            (true, Some(true), _) => "有未提交改动",
            (true, Some(false), true) => "有进行中操作",
            (true, Some(false), false) => "干净",
            (true, None, _) => "状态未知",
        };
        let managed = if row.managed { "managed" } else { "外部" };
        println!("  {}\t{}\t{}\t{}", row.project, row.branch, state, managed);
        if let Some(error) = &row.error {
            println!("    错误: {error}");
        }
    }
    for warning in &status.warnings {
        println!("警告: {warning}");
    }
}

fn print_current_location(location: &CurrentLocation) {
    println!("项目: {}", location.project);
    println!(
        "分支: {}",
        location.branch.as_deref().unwrap_or("(detached)")
    );
    println!("路径: {}", location.path.display());
    println!(
        "类型: {}",
        if location.primary {
            "主检出"
        } else if location.managed {
            "工具管理工作树"
        } else {
            "外部工作树"
        }
    );
    if let Some(task) = &location.task {
        println!("任务: {task}");
    }
    if !location.groups.is_empty() {
        println!("项目组: {}", location.groups.join(", "));
    }
}

fn print_context(context: &WorkspaceContext) {
    println!("工作区: {}", context.root.display());
    if let Some(current) = &context.current {
        print_current_location(current);
    } else {
        println!("当前目录不在已登记项目或工作树内");
    }
    println!("项目: {} 个", context.projects.len());
    if !context.groups.is_empty() {
        println!(
            "项目组: {}",
            context
                .groups
                .iter()
                .map(|group| group.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !context.tasks.is_empty() {
        println!(
            "任务: {}",
            context
                .tasks
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

fn check_state(row: &gift_core::TaskCheckWorktree) -> &'static str {
    if !row.exists {
        "工作树不存在"
    } else if !row.managed {
        "外部工作树"
    } else if row.conflicted > 0 {
        "有冲突"
    } else if row.operation_in_progress {
        "有进行中操作"
    } else if row.dirty == Some(true) {
        "有未提交改动"
    } else if row.dirty.is_none() || row.error.is_some() {
        "状态未知"
    } else {
        "干净"
    }
}

fn print_task_check(check: &TaskCheck, full: bool) {
    println!(
        "{}: {}（{}）",
        if full {
            "工作树检查"
        } else {
            "任务收尾检查"
        },
        check.task.id,
        if check.ok { "通过" } else { "未通过" }
    );
    for row in &check.worktrees {
        let state = check_state(row);
        println!("  {}\t{}\t{}", row.project, row.branch, state);
        if let Some(error) = &row.error {
            println!("    错误: {error}");
        }
    }
    if !full {
        for warning in &check.warnings {
            println!("警告: {warning}");
        }
    }
}

fn print_migration(result: &MigrateResult) {
    for warning in &result.warnings {
        eprintln!("提示: {warning}");
    }
    if result.dry_run {
        if result.moved {
            println!(
                "[dry-run] 将迁移项目: {} -> {}",
                result.source.display(),
                result.destination.display()
            );
        } else if result.ownership_before == Ownership::Adopted {
            println!("[dry-run] 将更新项目所有权: {} -> managed", result.id);
        } else {
            println!(
                "[dry-run] 项目已是 managed: {}",
                result.destination.display()
            );
        }
    } else if result.moved {
        println!(
            "已迁移项目: {} -> {}",
            result.source.display(),
            result.destination.display()
        );
    } else if result.ownership_before == Ownership::Adopted {
        println!("已更新项目所有权: {} -> managed", result.id);
    } else {
        println!("项目已是 managed: {}", result.destination.display());
    }
    for row in &result.worktree_moves {
        let branch = row.branch.as_deref().unwrap_or("(detached)");
        if result.dry_run {
            if row.source == row.destination {
                println!(
                    "[dry-run] 工作树已在目标位置: {branch} -> {}",
                    row.destination.display()
                );
            } else {
                println!(
                    "[dry-run] 将移动工作树: {branch} -> {} -> {}",
                    row.source.display(),
                    row.destination.display()
                );
            }
        } else if row.moved {
            println!("已移动工作树: {branch} -> {}", row.destination.display());
        } else {
            println!(
                "工作树已在目标位置: {branch} -> {}",
                row.destination.display()
            );
        }
    }
}

fn print_statuses(statuses: &[ProjectStatus]) {
    for status in statuses {
        println!("项目: {}", status.project.id);
        print_project(&status.project, "  ");
        if let Some(error) = &status.error {
            println!("  错误: {error}");
        }
        println!("  工作树:");
        print_worktrees(&status.worktrees, "    ");
    }
}

fn print_candidates(rows: &[gift_core::controller::candidates::WorktreeCandidate]) {
    use gift_core::controller::candidates::Decision;
    if rows.is_empty() {
        println!("没有托管工作树");
        return;
    }
    println!("移除建议（仅基于本地引用，未执行删除）");
    for row in rows {
        let decision = match row.decision {
            Decision::Blocked => "有阻碍",
            Decision::Review => "需核对",
            Decision::Candidate => "可考虑移除",
        };
        println!(
            "{decision}  {}  {}  {}",
            row.project,
            row.branch.as_deref().unwrap_or("分离 HEAD"),
            row.path.display()
        );
        let mut details = Vec::new();
        if !row.active_tasks.is_empty() {
            details.push(format!("活动任务 {}", row.active_tasks.join(", ")));
        }
        if !row.archived_tasks.is_empty() {
            details.push(format!("归档任务 {}", row.archived_tasks.join(", ")));
        }
        if details.is_empty() {
            details.push("无任务关联".to_owned());
        }
        details.push(format!(
            "最后提交 {}",
            row.last_commit_iso.as_deref().unwrap_or("未知")
        ));
        if let Some(bytes) = row.size_bytes {
            let mut amount = bytes as f64;
            let mut unit = "B";
            for next in ["KiB", "MiB", "GiB", "TiB"] {
                if amount < 1024.0 {
                    break;
                }
                amount /= 1024.0;
                unit = next;
            }
            details.push(format!("占用 {amount:.1} {unit}"));
        }
        if let Some(error) = &row.size_error {
            details.push(format!("占用未知（{error}）"));
        }
        println!("  {}\n  {}", details.join(" · "), row.summary());
    }
}

fn print_worktrees(worktrees: &[WorktreeInfo], indent: &str) {
    if worktrees.is_empty() {
        println!("{indent}（没有工作树）");
        return;
    }
    println!("{indent}分支\t路径\t状态\t归属");
    for row in worktrees {
        let branch = row.branch.as_deref().unwrap_or("(detached)");
        let state = match row.dirty {
            Some(true) => "有未提交改动",
            Some(false) => "干净",
            None => "未知",
        };
        let ownership = if row.primary {
            "主检出"
        } else if row.managed {
            "工具管理"
        } else {
            "外部"
        };
        let mut flags = String::new();
        if row.bare {
            flags.push_str(" [bare]");
        }
        if let Some(reason) = &row.prunable_reason {
            flags.push_str(&format!(" [prunable: {reason}]"));
        } else if row.prunable {
            flags.push_str(" [prunable]");
        }
        if let Some(reason) = &row.lock_reason {
            flags.push_str(&format!(" [locked: {reason}]"));
        } else if row.locked {
            flags.push_str(" [locked]");
        }
        if let Some(operation) = &row.operation {
            flags.push_str(&format!(" [操作: {operation}]"));
        } else if row.operation_in_progress {
            flags.push_str(" [合并/变基中]");
        }
        if let Some(upstream) = &row.upstream {
            flags.push_str(&format!(" [upstream {upstream}]"));
        }
        if let (Some(ahead), Some(behind)) = (row.ahead, row.behind) {
            flags.push_str(&format!(" [↑{ahead} ↓{behind}]"));
        }
        if let Some(changes) = &row.changes
            && changes.staged + changes.unstaged + changes.untracked + changes.conflicted > 0
        {
            flags.push_str(&format!(
                " [staged {} / unstaged {} / untracked {} / conflict {}]",
                changes.staged, changes.unstaged, changes.untracked, changes.conflicted
            ));
        }
        if let Some(error) = &row.status_error {
            flags.push_str(&format!(" [状态错误: {error}]"));
        }
        println!(
            "{indent}{branch}\t{}\t{state}\t{ownership}{flags}",
            row.path.display()
        );
    }
}
