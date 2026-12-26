# gift

本地优先的多仓库 Git 工作树管理器。工具占据一个控制目录，内部状态全部收在 `.gift/`，项目由工具登记，工作树由工具创建与删除；当前聚焦项目登记、仓库迁移、工作树生命周期、Gitflow、项目组和跨仓库任务，**不自动合并、不自动清理、不自动 fetch/push**。

`gift` 不依赖任何特定项目，也不要求仓库里有任何特定文件或脚本；默认采用 Gitflow（`main`/`develop`/`feature`/`release`/`hotfix`），需要时可以用 `trunk` 退出。任何 Git 仓库都可以登记进来。

## 文档

- [架构与不变量](docs/architecture.md)：分层、控制目录、锁、状态查询和安全规则。
- [Gitflow 工作流](docs/gitflow.md)：gift 的 Gitflow 配置、分支/工作树创建规则和手工收尾流程。
- [AI 集成指南](docs/ai-integration.md)：非交互调用、推荐循环、错误处理和自动化注意事项。
- [JSON API 参考](docs/json-api.md)：`--json` 输出契约和字段说明。
- [贡献指南](CONTRIBUTING.md)：gift 仓库自身使用的 Gitflow 分支模型、提交和发布流程。
- [项目规则](AGENTS.md)：开发、修改和验证 gift 时必须遵守的边界与约定。
- [变更记录](CHANGELOG.md)。

## 快速开始

```bash
cargo build --release -p gift-cli -p gift-tui
export PATH="$PWD/target/release:$PATH"

gift init ~/workhub
cd ~/workhub

gift project add /path/to/repo --name demo
gift project add /path/to/other --name other --move
gift worktree add demo feat/login --new
gift worktree list demo
gift status
gift doctor

# 默认就是 Gitflow；缺少 develop 时会自动创建
gift flow feature demo login
# 需要退出 Gitflow 时
gift project workflow demo trunk

mkdir -p misc
gift dir add misc --name misc
gift dir list

gift worktree remove demo feat/login
gift project remove demo

gift-tui --root ~/workhub
```

也可以 `cargo install --path crates/gift-cli` 安装 `gift`，`cargo install --path crates/gift-tui` 安装 `gift-tui`。全局选项 `--root <DIR>` 可以指定控制目录；省略时从当前目录向上查找 `.gift/projects.toml`。

当前仍在快速迭代阶段，`.gift/` 布局和清单格式可能继续调整，不提供旧布局兼容。

## 安装与卸载脚本

```bash
scripts/install.sh [--bin-dir DIR] [--no-build] [--dry-run]
scripts/uninstall.sh [--bin-dir DIR] [--dry-run]
```

- `install.sh` 默认从当前 gift 源码仓库执行 `cargo build --release --locked -p gift-cli -p gift-tui`，把两个二进制原子替换到 `--bin-dir`；默认目录是 `$GIFT_BIN_DIR` 或 `$HOME/.local/bin`。
- 重复执行时，目标文件与构建产物字节相同则跳过；不同则替换。安装后用 `cmp`、可执行位和 `--version` 二次核对。
- `uninstall.sh` 只移除 `gift` 和 `gift-tui`；目录不存在或文件已不存在都返回成功。不会删除 `.gift/`、`projects/`、`worktrees/` 或任何项目数据。
- `--dry-run` / `--check` 不构建、不写入；`--no-build` 复用已有 `target/release` 产物。退出码 `0` 成功或已是最新，`1` 预检/构建/安装失败，`2` 参数错误。
- 脚本不调用 `sudo`，权限不足直接失败；安装目录不在 `PATH` 时只打印提示。

## 控制目录

```text
workhub/
  .gift/                 # 工具内部状态，类似 .git/
    projects.toml        # 清单：项目登记与项目级配置
    logs/                # 预留
    locks/               # 项目锁与控制目录锁
  projects/              # managed 项目的主检出
  worktrees/<项目>/<分支> # 工具创建的工作树
  misc/                  # 示例：用户自由管理目录，可任意命名
```

清单只记录意图，运行态每次都从 Git 读取：

```toml
version = 1

[projects.demo]
path = "projects/demo"
ownership = "managed"
remote = "origin"
default_branch = "master"
worktree_root = "worktrees/demo"

[directories.misc]
path = "misc"
```

`ownership` 有两种：

- `adopted`：登记现有仓库，不移动、不修改原仓库；
- `managed`：`project clone` 到控制目录的 `projects/<项目>`。

`directories` 是用户自由管理的目录：只登记控制目录内、与项目和工作树不重叠的现有目录。gift 不创建、不移动、不修改、不删除其中的内容；`gift dir remove` 也只移除登记。控制目录根下未登记的内容同样不会被 gift 触碰，类似 Git 眼中的未跟踪文件；登记只用于显式声明和 `doctor` 检查。

`project migrate <项目>` 可以把已登记仓库移动到 `projects/<项目>` 并改为 `managed`；`project add <路径> --move` 会在登记后立即迁移。链接工作树会一并移动到项目的 `worktree_root`（分支里的 `/` 保留为目录层级），随后修复主仓库移动后的 Git 元数据。含子模块的链接工作树会手动移动目录，并同步顶层 `.git`/`gitdir`、各子模块的 `.git` 文件和 `core.worktree`，因为 Git 自带的 `worktree move` 会拒绝含子模块的工作树。迁移要求仓库位于同一文件系统、不是子模块检出、项目路径本身不是 linked worktree；锁定或 prunable 的链接工作树、进行中的合并/变基会被拒绝；主工作树或链接工作树有未提交改动时需要显式 `--force`。任何一步失败都会尝试把主仓库和工作树移回原位。迁移会提示使用相对路径的远端，迁移后可能需要手动更新。`project add --move` 迁移失败时项目仍保留为 adopted，可按提示修复后执行 `project migrate`。

两种项目在 `project remove` 时都**只移除登记**，不删除仓库。默认情况下，项目还有工具管理工作树时拒绝移除登记；仓库不可读时也会报错。`--force` 可以越过这些检查，但仍只移除登记，不删除仓库或工作树。`worktree_root` 必须是控制目录下的相对路径，不允许 `..` 或绝对路径。

## Gitflow 工作流

gift 默认使用 Gitflow：生产分支是项目的 `default_branch`（通常是 `main` 或 `master`），集成分支是 `develop_branch`（缺省 `develop`）。项目缺少 `develop` 时，gift 会从生产分支或远端 `develop` 自动创建；也可以用 `trunk` 显式退出 Gitflow：

```bash
gift project workflow demo gitflow --develop-branch develop
# 新登记/克隆默认就是 Gitflow；需要 trunk 时显式指定
gift project add /path/to/repo --name demo --workflow trunk
gift project clone <URL> --name demo --workflow trunk
# 关闭已有项目的 Gitflow
gift project workflow demo trunk
```

Gitflow 项目用 `gift flow` 创建分支和工作树：

```bash
gift flow feature demo login       # develop -> feature/login
gift flow release demo 1.2.0       # develop -> release/1.2.0
gift flow hotfix demo 1.2.1        # main/master -> hotfix/1.2.1
```

- `feature` 和 `release` 从 `develop` 开始，`hotfix` 从生产分支开始；
- 短名称会自动加项目配置的前缀；默认是 `feature/`、`release/`、`hotfix/`，例如 `project add ... --feature-prefix feat/` 后，`gift flow feature demo login` 创建 `feat/login`，直接传 `feat/login` 也不会重复加前缀；
- 前缀可通过 `project add/clone/workflow --feature-prefix`、`--release-prefix`、`--hotfix-prefix` 设置，必须以 `/` 结尾；
- `gift flow inspect <项目>` 只读检查配置、生产/集成分支和候选 `dev`/`develop`/`development` 分支，提示基点差异；
- 基分支可以只在远端存在，gift 会解析为 `origin/<分支>`；
- 工作树仍放在 `worktrees/<项目>/`，分支里的 `/` 保留为目录层级，例如 `feature/login` → `worktrees/demo/feature/login`；
- gift **只创建分支和工作树**，不合并、不 tag、不删除分支。Feature 合回 develop、Release/Hotfix 合回 main 并回灌 develop，仍用显式 Git 命令完成，完整示例见 [Gitflow 工作流](docs/gitflow.md)；
- 需要退出 Gitflow 时：`gift project workflow demo trunk`；`workflow = "trunk"` 会持久化保存。

清单中不写 `workflow` 等价于默认的 `gitflow`；显式写 `workflow = "trunk"` 才退出：

```toml
[projects.demo]
path = "projects/demo"
ownership = "managed"
remote = "origin"
default_branch = "main"
worktree_root = "worktrees/demo"
workflow = "gitflow"
develop_branch = "develop"
feature_prefix = "feat/" # 可选，缺省 feature/
```

## 命令

```text
gift init [目录] [--json]
gift [--root <控制目录>] project add <仓库路径> [--name <名>] [--remote <远端>] [--default-branch <分支>] [--workflow <trunk|gitflow>] [--develop-branch <分支>] [--feature-prefix <前缀>] [--release-prefix <前缀>] [--hotfix-prefix <前缀>] [--move] [--json]
gift [--root <控制目录>] project clone <URL> [--name <名>] [--remote <远端>] [--default-branch <分支>] [--workflow <trunk|gitflow>] [--develop-branch <分支>] [--feature-prefix <前缀>] [--release-prefix <前缀>] [--hotfix-prefix <前缀>] [--json]
gift [--root <控制目录>] flow inspect <项目> [--json]
gift [--root <控制目录>] project migrate <项目> [--force] [--dry-run] [--json]
gift [--root <控制目录>] project workflow <项目> <trunk|gitflow> [--develop-branch <分支>] [--json]
gift [--root <控制目录>] project list [--json]
gift [--root <控制目录>] project show <项目> [--json]
gift [--root <控制目录>] project remove <项目> [--force] [--json]
gift [--root <控制目录>] flow feature <项目> <名称> [--json]
gift [--root <控制目录>] flow release <项目> <版本> [--json]
gift [--root <控制目录>] flow hotfix <项目> <版本> [--json]
gift [--root <控制目录>] dir add <目录> [--name <名>] [--json]
gift [--root <控制目录>] dir list [--json]
gift [--root <控制目录>] dir remove <名> [--json]
gift [--root <控制目录>] group add <项目组> <项目...> [--description <说明>] [--json]
gift [--root <控制目录>] group list [--json]
gift [--root <控制目录>] group show <项目组> [--json]
gift [--root <控制目录>] group remove <项目组> [--json]
gift [--root <控制目录>] task discover [--all] [--json]
gift [--root <控制目录>] task create <任务> <项目...> [--kind feature|release|hotfix] [--description <说明>] [--dry-run] [--json]
gift [--root <控制目录>] task adopt <任务> <项目...> --branch <分支> [--description <说明>] [--json]
gift [--root <控制目录>] task attach <任务> <项目> --branch <分支> [--json]
gift [--root <控制目录>] task list [--json]
gift [--root <控制目录>] task show <任务> [--json]
gift [--root <控制目录>] task status [任务] [--json]
gift [--root <控制目录>] task diff <任务> [--base 项目=本地分支]... [--stat | --json]
gift [--root <控制目录>] task handoff <任务> [--base 项目=本地分支]... [--json]
gift [--root <控制目录>] task check <任务> [--full] [--json]
gift [--root <控制目录>] task archive <任务> [--undo] [--json]
gift [--root <控制目录>] task remove <任务> [--json]
gift [--root <控制目录>] worktree list <项目> [--json]
gift [--root <控制目录>] worktree candidates [项目] [--size] [--json]
gift [--root <控制目录>] worktree add <项目> <分支> [--new] [--from <起点>] [--json]
gift [--root <控制目录>] worktree ensure <项目> <分支> [--from <起点>] [--json]
gift [--root <控制目录>] worktree remove <项目> <分支> [--force] [--dry-run] [--json]
gift [--root <控制目录>] worktree path <项目> <分支> [--json]
gift [--root <控制目录>] worktree rehome <项目> [--dry-run] [--json]
gift [--root <控制目录>] worktree prune <项目> [--dry-run] [--json]
gift [--root <控制目录>] status [项目] [--json]
gift [--root <控制目录>] here [--json]
gift [--root <控制目录>] overview [--group <项目组>] [--json]
gift [--root <控制目录>] context [--task <任务>] [--json]
gift [--root <控制目录>] jump <任务> [项目] [--json]
gift [--root <控制目录>] doctor [--json]
gift shell init <bash|zsh|fish>
gift completions <shell>
gift self bootstrap <控制目录> [--repo <gift源码>] [--name <名>]
gift self install [--from <gift源码/worktree>] [--bin-dir <目录>]
```

`--json` 输出统一为 `{"schema_version": 1, "data": ...}`，便于脚本判断 schema 版本。读命令和变更命令都支持；`self` 命令和 shell 补全脚本仍是人类可读输出。

Shell 集成：

```bash
eval "$(gift shell init bash)"   # zsh 同样可用；fish 用 gift shell init fish | source
gift cd demo feat/login
gift jump login demo
```

`gift worktree path` 输出绝对路径，适合 `cd "$(gift worktree path ...)"`；`gift cd` 由 `gift shell init` 提供的 shell 函数实现。

Shell 集成还提供 `gift jump <任务> [项目]` 跳转到任务工作树，以及 `gift ls`（项目列表）、`gift st`（状态）、`gift tasks`（任务列表）简写。`gift jump --json` 需要直接调用 `command gift jump ...`，避免被 Shell 函数当作目录切换。

## 上下文与幂等操作

`gift here` 识别当前目录属于哪个项目、工作树、分支、任务和项目组；`gift context` 额外输出项目、项目组和任务清单，适合 AI Agent 在开始或恢复开发前读取：

```bash
gift here --json
gift context --json
gift overview --group product
gift context --task login --json
```

`overview` 汇总活动任务和需要关注的工作树，指定项目组时只扫描组内项目。`context --task` 只查询任务关联的工作树，给出路径、实时状态和按当前配置推断的参考分支。

`gift worktree ensure <项目> <分支> [--from <起点>]` 是幂等的：已有 managed 工作树直接返回 `created: false`；分支已存在但缺少工作树时只创建工作树；分支不存在时按 `--from` 或项目默认分支新建。外部工作树和主检出占用分支时拒绝，不覆盖目录。

`gift task check <任务>` 检查任务中所有工作树是否存在、是否 managed、是否有未提交改动、冲突文件或进行中的 Git 操作。通过时退出码为 `0`，未通过时仍输出完整结果但退出码为 `1`，便于 CI 和 Agent 收尾前判断。

`gift task check <任务> --full` 额外列出本地记录的上游差距、目标分支是否包含当前提交和移除阻碍。退出码仍只表示工作树检查结果。压缩合并可能无法通过祖先关系确认，移除前请另行运行 `worktree remove --dry-run`。

## 查看跨仓变更和交接任务

```bash
gift task diff login --stat
gift task diff login --base api=dev
gift task handoff login --base api=dev
gift task handoff login --json
```

`diff` 逐仓展示提交标题和文件增删行数，`--stat` 只看汇总。已提交部分从参考分支和任务分支的唯一共同基点算到 HEAD。暂存、未暂存和未跟踪分别列出，同一文件可出现在多层。已合入参考分支的历史改动可能不再出现在报告里。

默认沿用任务上下文的参考分支。候选集成分支领先时请核对比较范围。可用 `--base api=dev --base web=develop` 单独指定各项目的本地参考分支，仅影响本次比较，集成诊断仍按项目配置执行。

`handoff` 输出可复制的 Markdown 摘要，包含工作树路径、上游和集成状态、每仓最近 3 条分支提交及每层前 5 个文件。对外分享前请检查本地路径、文件名和提交标题。两条命令都支持 [JSON 报告](docs/json-api.md#任务变更与交接)。部分仓库无法统计时仍输出其余结果，退出码为 1。

## 项目组与跨仓库任务

项目组只表达项目之间的逻辑关系，不移动仓库、不创建目录：

```bash
gift group add product demo api web
gift group list
```

任务把多个仓库里的工作树关联为一次开发。它只保存项目、分支和说明，工作树事实仍从 Git 读取：

```bash
# 从现有 managed 工作树发现同名分支候选；只读，不自动登记
gift task discover
# 查看全部候选，包括已完整登记的任务
gift task discover --all

# 把已有 feat/login 工作树登记为任务
gift task adopt login demo api --branch feat/login

# 新建任务：在各项目按配置的 Gitflow 前缀创建分支和工作树
gift task create payment demo web --kind feature --dry-run
gift task create payment demo web --kind feature

# 后续补充仓库
gift task attach payment api --branch feat/payment

gift task show payment
gift task status payment
gift task archive payment
```

`task discover` 在至少两个项目的 managed 工作树共享同名分支时给出候选。默认列出新候选、遗漏关联和多任务关联，登记前由用户确认。

`task create --dry-run` 只读预检，列出各项目起点、分支、目标路径和基点警告。正式创建会重新检查，执行失败时尝试回滚本次创建的工作树和任务分支，并报告无法回滚的步骤。`task archive`、`task remove` 只改任务登记。

被项目组或任务引用的项目不能直接移除登记；先移除相关项目组或任务登记，避免留下悬空引用。

## AI / 自动化集成

- 显式传 `--root`，不要依赖当前目录；
- 机器读取只用 `--json`，并检查 `schema_version`；
- 先读 `status --json`，再执行变更；删除前先用 `--dry-run`；
- 不自动使用 `--force`；不自动 fetch/push/merge/删除分支；
- 错误文本在 stderr，退出码 `0/1/2` 分别表示成功、运行时错误、参数错误。

完整契约、示例循环和字段说明见 [AI 集成指南](docs/ai-integration.md) 与 [JSON API 参考](docs/json-api.md)。

## 保守规则

默认只做确定性操作：

- 不自动 `fetch`、`push`、创建 Tag、合并或变基；
- Gitflow 的 `flow` 只创建分支和工作树：不合并 feature/release/hotfix，不创建 Tag，不删除分支；缺少 `develop` 时从生产分支或远端自动创建，`feature`/`release` 从 `develop` 开始，`hotfix` 从生产分支开始；
- 不删除分支：`worktree remove` 只删除工作树；
- 不自动清理工作树或仓库：`project remove` 只移除登记；`worktree prune` 需要显式执行，且实际清理时只处理工具管理范围内的 prunable 元数据；
- `project migrate` 只移动仓库、链接工作树并更新清单；含子模块的链接工作树会同步修复子模块元数据；有子模块检出、锁定或 prunable 工作树、合并/变基中时拒绝，脏主工作树或链接工作树默认拒绝（`--force` 显式越过）；失败时尝试回滚；
- `project clone` 不递归初始化子模块；需要时由项目自己执行；
- 用户目录只登记不管理：gift 不创建、不移动、不删除其中的内容；用户目录不能与 `.gift/`、`projects/`、`worktrees/`、项目仓库或工作树重叠，项目也不能登记在用户目录内；
- 不执行项目脚本；门禁、合并、子模块初始化等流程能力尚未提供；
- `worktree add` 只接受已有分支；新建分支必须显式 `--new`，起点默认是项目默认分支，也可用 `--from` 指定；起点可以是本地/远端分支、Tag 或提交，远端分支会解析为 `<remote>/<分支>`；
- `worktree ensure` 只复用或创建 managed 工作树；已有外部工作树、主检出占用分支或目标路径冲突时拒绝；
- `task check` 只读检查，不自动清理或修复；`here`/`context`/`jump` 不修改任何仓库或工作树；
- `worktree remove` 只删除项目 `worktree_root` 下的工作树；主检出、bare、外部工作树不会被视为工具管理；脏工作树、合并/变基/拣选/回退中的工作树拒绝删除，`--force` 只能显式越过未提交改动检查；
- `worktree remove --dry-run` 只做检查；`worktree prune --dry-run` 只报告将清理的元数据；
- `worktree rehome` 只把工具管理的工作树移动到与分支名一致的路径，不删除分支，不处理外部工作树；冲突时拒绝，失败时尝试移回；
- 当前目录位于要删除的工作树内时拒绝删除；
- Git hooks 会由 Git 自己触发；登记一个仓库即视为信任它；
- 项目锁使用 `fcntl` 记录锁加进程内登记，避免 `git` 子进程在 fork/exec 之间共享锁描述符导致误拒。

## 任意仓库的边界

- 默认分支按「远端 HEAD → 本地 `main` → 本地 `master` → 当前分支 → 第一个本地分支 → `main`」推断，也可用 `--default-branch` 覆盖；
- 默认工作流是 `gitflow`；`default_branch` 视为生产分支，`develop_branch` 视为集成分支（缺省 `develop`）；缺少 `develop` 时自动创建，`workflow = "trunk"` 可显式退出；
- 远端默认取 `origin`，否则取唯一远端；没有远端也能登记；
- 支持普通 clone、bare 仓库和 linked worktree；项目路径若是子目录，会归一到仓库顶层；
- 仓库已有的手工工作树会显示为「外部」，工具不会删除它们；只有 `worktrees/<项目>/` 下的工作树标记为「工具管理」；
- 工作树目录名直接使用分支名并保留 `/` 目录层级（例如 `feat/login` → `worktrees/<项目>/feat/login`）；分支名与现有工作树路径不能互为前缀，冲突会被拒绝；
- 旧版本的 `~` 路径可用 `gift worktree rehome <项目>` 迁移；工作树含子模块时会同步修复子模块元数据；
- 控制目录不能位于项目仓库内，项目也不能是控制目录本身；
- 未登记的根目录内容不会被 gift 扫描、移动或删除；用户目录登记是可选的显式声明；
- 当前按 UTF-8 解析 Git 输出；非 UTF-8 路径会报错；
- Git 子进程会清理 `GIT_DIR`、`GIT_WORK_TREE`、`GIT_COMMON_DIR`、`GIT_INDEX_FILE` 等仓库定位变量，避免被调用方环境重定向；
- 当前面向 Unix（Linux/macOS），因为锁和路径处理依赖 POSIX；Windows 当前无法直接编译，需要先移植锁实现。

## 设计摘要

- `gift-core` 不依赖终端；`gift-cli` 只做参数和展示；`gift-tui` 只做终端渲染和事件。
- Git 操作一律走系统 `git`，解析 `--porcelain` / `-z`，不引入第二套 Git 实现。
- 清单是意图，Git 是事实；`Controller` 不保存清单缓存，状态每次从 Git 推导。
- 状态查询先读工作树拓扑，再并行探测脏状态、ahead/behind、上游和进行中的操作。
- 锁使用 `fcntl` 记录锁，固定 `root → project` 顺序。

完整的分层、锁模型、状态查询、安全边界和迁移/克隆流程见 [架构与不变量](docs/architecture.md)。

## 工作树清理建议

`gift worktree candidates` 只读检查托管工作树，列出活动和归档任务关联、最后一次提交时间、上游差距、集成目标与移除阻碍。最后一次提交时间无法反映最近一次使用时间。`gift worktree candidates demo --size` 额外遍历指定项目的托管工作树，估算普通文件占用，可能耗时较长。共享文件会影响实际释放空间。

候选仅供人工复核，详情见 [JSON 判据](docs/json-api.md#工作树清理建议)。移除前用 `gift worktree remove demo feat/login --dry-run` 再检查一次。

## TUI

`gift-tui` 从当前目录向上查找最近的 `.gift/projects.toml`。在控制目录启动时显示工作台，在子目录或工作区外启动时直接浏览当前目录。显式传入目录可直接打开文件视图。`--root` 要求指定控制目录，`--view` 要求能找到工作区。

```bash
gift-tui .
gift-tui ~/src
gift-tui --root ~/workhub
gift-tui --view tasks
gift-tui --view attention
```

### 切换工作区与阅读代码

- `Ctrl+P` 输入项目名、分支名或路径，按上下键选择最近目录或当前工作区的工作树，Enter 打开。`g` 输入绝对路径、相对当前浏览目录的路径或 `~/` 路径。切换目录重新向上识别工作区。
- 工作台按 `f` 浏览选中的工作树，按 `4` 回到当前阅读位置。文件视图按 `w` 打开工作台并定位当前工作树。`Ctrl+T` 切回上次阅读的位置。一次会话最多保留 6 个阅读位置，外部修改后按 `r` 刷新。
- 文件树按 `→` 展开目录，再按一次选中首个子项。`←` 收起目录或选中父目录。Enter 进入目录，Backspace 返回上级，`/` 过滤已加载的条目，`.` 切换隐藏文件。刷新和进入目录会重建文件树，跨 Git 仓库或 gift 工作区时用 Enter 进入。
- 移动选择可临时预览，Enter 打开文件标签，Git 跳转也会打开标签。`{` 和 `}` 循环切换文件，`X` 关闭当前文件标签。每个工作树标签最多保留 8 个文件位置，超出时移除最早打开的标签。切换文件时重读内容并恢复滚动和搜索位置，跨工作区边界会清空原文件标签。Tab 切换文件树和代码焦点，少于 68 列时每次显示一栏。
- 方向键滚动，PgUp/PgDn 翻页。`Ctrl+F` 在预览文本中区分大小写查找，Enter 确认，`n` / `N` 循环跳转到下一行或上一行匹配，Esc 清除。`o` 在浏览目录打开 Shell，`e` 用外部编辑器打开所选文件或目录。
- 文件树按需逐层读取，已加载的条目合计最多 10,000 项。普通 UTF-8 文本预览上限为 128 KiB、4,000 行、每行 4,096 个字符，截断时标明部分预览。跳过符号链接、特殊文件和二进制内容。

### 查找文件和代码

在任务视图选中任务，按 `Ctrl+O` 按路径查找文件，按大写 `F` 搜索代码。两者覆盖任务全部成员，包含被列表过滤掉的工作树。在项目或关注视图中搜索选中的工作树，在阅读视图中搜索当前 Git 工作树。用 `↑↓` 选择结果，Enter 打开源码，Esc 取消。

路径按子串匹配，忽略大小写。全文按区分大小写的字面文本匹配，每行显示一条。支持区分组合键的终端也可用 `Ctrl+Shift+F` 搜全文。文件内继续用 `Ctrl+F`，按 `Ctrl+G` 输入从 1 开始的行号并回车定位。

从结果打开源码后，按 `Ctrl+B` 回到原搜索列表。搜索中按 `Ctrl+U` 清空输入，按 `Ctrl+R` 重新检索。候选包括已跟踪文件和 Git 未忽略的未跟踪文件。每仓最多读取 8 MiB 路径清单，全文搜索只读取不超过 1 MiB 的普通 UTF-8 文本。结果最多展示 500 条，按仓库分配名额。搜索命中可能超出源码预览范围，可按 `e` 使用外部编辑器阅读。

### 保存和恢复阅读会话

按大写 `S` 保存当前控制目录内已登记工作树的阅读位置。下次进入同一工作区，按大写 `R` 用保存的标签替换当前阅读标签。恢复会重新核对工作树，跳过不可用的成员。没有可恢复的工作树时保留当前标签。普通退出不会覆盖保存的会话。

每个控制目录保留一份 `.gift/tui-session.json`，其中包含路径、标签编号、选中项、滚动和跳转位置，以及每个标签最多 64 个展开目录。搜索词、文件内容和 Git 状态不写入会话。文件权限为 `0600`，上限 1 MiB。遇到损坏或不支持的版本时，先备份并移走该文件，再按 `S` 重新保存。

### 多工作树与 Git 变更

在任务视图选中任务，按 `T` 从当前选择开始打开过滤后可用的工作树。工作台按 `G` 直接查看选中工作树的本地变更，按 `f` 打开源码。在任意普通 Git 工作树内启动 `gift-tui .` 也可以按 `G`。

| 阅读时的按键 | 操作 |
|---|---|
| `1` 到 `6` | 按顶部编号切换标签，保留各自的文件、源码滚动位置和差异选择 |
| `Ctrl+T` / `Ctrl+W` | 切回上个标签 / 关闭当前标签，最后一个用 `q` 退出。关闭只释放阅读状态 |
| `G` | 在源码与本地变更之间切换，首次按需加载当前工作树 |
| `Tab` | 切换变更列表和统一差异，少于 76 列时只显示聚焦的一栏 |
| `↑↓` / `←→` | 选择变更或移动差异光标 / 横向滚动差异 |
| `[` / `]` | 循环跳到上一个或下一个变更块 |
| `Enter` | 从差异跳到当前工作目录中的文件，用 `>` 标记目标行。按 `G` 回到差异 |
| `r` | 刷新本地 Git 变更，在文件视图还会刷新文件列表 |

标签编号在切换时保持不变。超过 6 个位置时复用最久未访问的标签。任务包含更多工作树时可先按 `/` 过滤。`g` 直接打开输入的目录，`Ctrl+P` 选择已打开的工作树时恢复阅读位置。

变更列表按冲突、已暂存、未暂存、未跟踪分组。标签中的数字统计变更条目，同一文件可分别出现在暂存和未暂存两组。加载 Git 后，文件列表左列标记暂存区，右列标记工作目录，`MM` 表示两层都有修改，`??` 表示未跟踪，`UU` 统一标记冲突。

单次补丁最多预览 128 KiB。未跟踪文件按新增文本预览。已删除的文件可看差异，无法打开源码。暂存版本和当前文件有差异时行号可能偏移。外部修改后按 `r` 重新读取。查看跨仓已提交改动可用 `gift task diff`。

### 暂存与取消暂存

在单仓 `G` 面板里选中未暂存或未跟踪文件按 `s`，选中已暂存文件按 `u`。核对弹窗中的操作、分支、工作树和路径，按 `y` 确认，按 `n` 或 Esc 取消。目标信息无法完整显示时请放大终端。两项操作都作用于整个文件，包括预览截断的部分，只修改暂存区，保留工作目录内容。

整文件操作支持普通文件的新增、修改和删除。同一文件同时有已暂存和未暂存修改时，整文件操作会被拦截，可按变更块操作。遇到冲突、重命名、类型变化、符号链接、过滤器属性、分离 HEAD 或正在进行的 Git 操作时，请用 Git 单独处理。避免同时在其他工具中编辑文件或修改索引。若提示索引命令已执行但核验失败，请先按 `r` 检查当前状态。

### 按变更块暂存并在本地提交

1. 在 `G` 面板选中已跟踪文本文件的未暂存修改，按 `]` 进入首块，用 `[` / `]` 切换。按 `a` 暂存当前块。要取消暂存，先用 Tab 回到列表，选中已暂存条目，再选块按 `z`。
2. 核对工作树、分支、文件、块序号和 `@@` 行号范围。按 `y` 确认或按 `n` / Esc 取消。块操作只支持完整、无文件模式变化的普通文本修改。新增、删除、二进制文件和截断的补丁无法按块操作。
3. 按 `M` 打开本地提交预览。提交范围是当前工作树的**全部已暂存改动**，包括此前在其他工具中暂存的内容。用 `↑↓` 或 PgUp/PgDn 浏览文件清单。输入标题，Enter 进入正文，Tab 切换输入栏，正文中 Enter 换行。
4. 按 F2 或 `Ctrl+S` 进入独立确认页。核对分支、工作树、提交信息和文件清单，按 `y` 执行普通本地提交。`n` 或 Esc 返回编辑，编辑时 Esc 关闭并丢弃草稿。成功后可查看提交 ID，按 Enter 返回。不会自动推送。

标题和正文分别最多 512 和 8,192 个 UTF-8 字节。重命名在清单中分列为删除和新增。确认前如暂存区、分支或 HEAD 变化，请重新打开预览。检测到提交钩子、启用提交签名或仓库级 clean/process 过滤器时，请在终端使用 `git commit`。避免并发修改索引或切换分支，若写后核验失败，先用 `git log -1` 和 `git status` 核实结果。

### 任务提交前检查

在任务视图按 `K`，检查全部成员的目录与分支，分别列出已暂存、未暂存、未跟踪和冲突数量。面板会提示进行中的 Git 操作、索引锁、冲突及 `git diff --cached --check` 的首条诊断。按 Enter 打开选中仓库的 Git 面板，操作后按 `K` 返回并重查，按 `r` 刷新，Esc 关闭。任务登记变化后请刷新工作台并重开检查。

“有暂存”表示索引有内容且上述检查通过。提交前仍需核对未暂存文件、运行项目测试并遵循仓库的提交要求。检查不会提交、运行提交钩子或推送。

### 比较分支与逐行追溯

- 按 `B` 比较本地分支。`←` 选择基准栏，`→` 选择目标栏，`↑↓` 更换分支。目标默认是 HEAD，基准默认是按引用名排序首个与 HEAD 提交不同的本地分支，若全部相同则取首个。请核对两端名称和提交 ID。Enter 或 Tab 进入文件和补丁，`[` / `]` 跳块，Esc 逐层返回，`B` 关闭，`r` 重新读取并重置两端。
- 比较直接展示从基准提交到目标提交的树差异，排除本地未提交内容。需要从共同祖先查看任务改动时用 `gift task diff`。
- 源码视图按 `L` 打开 Git Blame，优先定位可见的跳转标记、当前搜索命中，其次是首个可见行。用 `Ctrl+G` 可预先指定行号。`↑↓` 移动，Enter 返回选中行，`r` 重新读取，`L` 或 Esc 关闭。未提交行单独标识。支持 1 MiB 以内普通 UTF-8 文件的前 4,000 行，Git 输出上限 4 MiB，返回源码时仍受预览范围限制。

### 从任务审查跨仓改动

运行 `gift-tui --view tasks`，选中任务按 `V`。左栏按项目和变更类型列出任务全部工作树的本地改动，包含干净、缺失和读取失败的仓库。任务列表的过滤条件和 6 个阅读标签的限制只影响 `T` 批量打开，`V` 始终检查完整任务。

用 `↑↓` 选择文件，Tab 切换列表与差异，`[` / `]` 跳转变更块，Enter 打开对应工作树的当前源码。阅读中按 `V` 可回到最近一次任务审查的位置，Esc 关闭审查面板。按 `r` 重新读取本地改动。如果任务成员或路径发生变化，先回工作台按 `r`，再从任务视图按 `V` 打开。

### 查看单仓提交历史

在源码视图按 `I` 查看当前文件最近 100 条相关提交。`↑↓` 选择提交，Enter 查看当时路径的补丁，Esc 返回列表，`I` 关闭。文件历史使用 Git 的 `--follow` 追踪重命名，重写幅度较大或合并历史复杂时可能无法完整追溯。

在 `L` 逐行追溯中选择已提交的行，按 `H` 直接打开对应提交的全部变更文件，即使它已超出最近 100 条。Enter 查看补丁，再按 `H` 回到原来的追溯行。未提交行没有关联提交。

在工作台、源码或 Git 变更视图按 `H`，查看当前工作树 HEAD 可达的最近 100 条提交。用 `↑↓` 选择提交，Enter 或 Tab 依次进入文件列表和历史补丁，`[` / `]` 跳转变更块，Esc 逐层返回，`H` 直接切回原视图，`r` 刷新到最新提交。窄于 76 列时只显示当前聚焦的一栏。

历史补丁固定到选中的提交。根提交与空树比较，合并提交与第一父提交比较，单份补丁最多预览 128 KiB。浏览历史不会检出提交或改动当前工作目录。

### 退出后切换 Shell 目录

加载对应 Shell 的函数，再运行 `gift tui`。按大写 `C` 选定当前浏览目录或工作台选中的工作树并退出，`q` 普通退出保持原目录。

```bash
eval "$(gift shell init bash)"  # Zsh 将 bash 改为 zsh，Fish 用 gift shell init fish | source
gift tui
```

直接运行 `gift-tui` 时按 `C` 会在恢复终端后输出路径。Shell 函数通过 `--cwd-file <新文件>` 接收不含控制字符的 UTF-8 绝对路径。仅确认时创建文件，无末尾换行，已有文件会报错。

### 工作台

按 `1` 查看项目，`2` 按活动任务查看跨仓工作树，`3` 按项目汇总需要关注的工作树和读取错误。切换视图复用同一轮查询。任务和关注视图中，左侧数字表示该项对应的行数，窄屏时列表上下排列。选中工作树按 Enter 可定位到项目视图，创建和删除仅在项目视图可用。

任务视图按 `c` 在后台运行完整收尾检查，按上下键逐仓查看，Esc 返回。工作树检查通过时仍需核对同步和集成状态。

键位：

- `q`：退出；
- `r`：刷新；
- `Tab` 在两侧列表间切换焦点。
- `↑/↓` 或 `j/k`：选择；
- `d`：删除选中的干净工具管理工作树，按 `y` 确认、`n` 取消。
- `a`：为当前项目新建分支工作树，输入分支名后按 Enter；Esc 取消。只创建新分支，不切换已有分支。
- `/` 按分支名或路径过滤当前列表，任务视图也可按项目名匹配，Enter 应用，Esc 取消。
- `Esc`：有过滤时清除过滤，否则退出；
- `o`：在选中的工作树中打开 `$SHELL`；
- `e`：在选中的工作树中打开 `$VISUAL` / `$EDITOR`（默认 `vi`）；
- `?`：显示帮助。

TUI 的状态加载、删除和创建工作树在后台线程执行，不阻塞界面。TUI 不使用 `--force`；`a` 只创建新分支工作树，`d` 只会删除项目 `worktree_root` 下、状态干净且不是 bare 的工作树；脏工作树、合并/变基/回退中、外部工作树都会被拒绝。已有分支的工作树创建、`--force` 等操作仍用 CLI。

工作树详情面板显示路径、归属、HEAD、上游、ahead/behind、改动统计、进行中的操作、锁定/prunable 原因和状态读取错误。表现层借鉴 Oh My Posh 的做法：按终端能力选择颜色深度和图标集，用语义色板区分状态，用分段头部汇总项目/工作树/有改动数量，空状态和窄终端单独处理。

- `--color auto|always|never`：默认尊重 `NO_COLOR`，按 `COLORTERM` / `TERM` 判断 truecolor、256 色或 16 色；无颜色时选中项使用反显。
- `--icons auto|ascii|nerd`：默认 ASCII，设置 `GIFT_TUI_ICONS=nerd` 或 `--icons nerd` 后使用 Nerd Font 图标；ASCII 模式不依赖特殊字体。
- 窄终端下保持内容可读，不强行塞入图标和完整路径。

## 自举

gift 可以把自身仓库当普通项目来管理：

```bash
gift self bootstrap ~/gift-hub --repo "$PWD"
cd ~/gift-hub
gift worktree add gift feat/example --new
cd worktrees/gift/feat/example
cargo test --workspace
gift self install
```

`gift self bootstrap` 初始化控制目录并把 gift 源码仓库登记为 adopted 项目，不移动源码。`gift self install` 在 `--from`（默认当前目录）执行 `cargo build --release --locked -p gift-cli -p gift-tui`，把 `gift` 与 `gift-tui` 原子替换到 `--bin-dir`（默认当前可执行文件所在目录）；不会 fetch、push 或自动更新。

## 开发

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

测试使用真实临时 Git 仓库，覆盖自定义默认分支、adopt/clone/migrate、默认 Gitflow 与自动创建 develop、feature/release/hotfix 基点、远端 develop、含链接工作树和嵌套子模块的迁移与元数据修复、工作树路径层级与 rehome、用户目录登记与重叠保护、bare 仓库、多项目隔离、脏工作树保护、外部工作树限制、合并/revert/sequencer 中保护、clone 回滚、失效登记清理、主检出边界、尾随空格路径、ahead/behind、prune、doctor 和 JSON 输出。

## 尚未提供

- 自动合并、同步、门禁、发布流程；
- Gitflow 的 finish 自动化（合并、打 Tag、删除分支仍由显式 Git 命令完成）；
- 子模块初始化、提交模板、fetch/push；
- 复制被忽略文件、初始化脚本、hooks；
- 跨文件系统迁移（会直接报错，需改用 `project clone`）；
- 按路径删除 detached 工作树（当前按分支定位工具管理的工作树）；
- TUI 内的项目登记/移除（使用 CLI）；
- 删除项目仓库（当前只有移除登记）；
- Windows 支持。
