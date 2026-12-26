# 架构与不变量

gift 是任意 Git 仓库的多项目工作树控制器。它把“项目登记”和“工作树生命周期”放在一个控制目录里，但把仓库状态的事实来源留给 Git。

## 目标与非目标

目标：

- 用一个控制目录登记多个 Git 仓库；
- 在控制目录内创建、列出、删除工具管理工作树；
- 把项目迁移、工作树状态和锁做成可审计、可脚本化的操作；
- 默认保守，破坏性动作需要显式参数。

非目标：

- 不自动 `fetch`、`push`、创建 Tag、合并或变基；
- 不自动删除分支、工作树或仓库；
- 不执行项目脚本、hooks 或初始化命令；
- 不引入第二套 Git 实现。

## 分层

- `gift-core`：项目、Git 子进程、工作树、锁、状态和诊断；不依赖终端。
- `gift-cli`：参数组装、退出码和展示；业务语义在 core。
- `gift-tui`：终端渲染和事件；项目/工作树操作调用 core。

依赖方向是 `cli/tui → core`。`core` 不依赖 `ratatui`、`crossterm` 或终端环境。

## 控制目录

```text
workhub/
  .gift/
    projects.toml
    logs/
    locks/
  projects/
  worktrees/<项目>/<分支>
  misc/                  # 示例：用户自由管理目录
```

- `.gift/projects.toml` 是意图清单，记录项目、项目组和任务的登记；不保存 Git 运行态缓存。
- `projects/` 是 managed 项目的主检出。
- `worktrees/` 是工具创建的工作树；`worktrees/<项目>/` 是该项目的 `worktree_root`。
- 其他根目录内容由用户自由管理；gift 不扫描、不移动、不删除。`gift dir` 可以把其中的现有目录登记到清单，便于声明和 `doctor` 检查。
- 工作树路径直接使用分支名并保留 `/` 目录层级（`feat/login` → `worktrees/<项目>/feat/login`）；分支名与现有工作树路径不能互为前缀，冲突会被拒绝；旧 `~` 路径用 `worktree rehome` 迁移。

清单字段：

```toml
version = 1

[projects.demo]
path = "projects/demo"
ownership = "managed"
remote = "origin"
default_branch = "main"
worktree_root = "worktrees/demo"
# 可选；不写等价于 gitflow
workflow = "gitflow"
develop_branch = "develop"
feature_prefix = "feat/" # 可选，缺省 feature/

[directories.misc]
path = "misc"

[groups.product]
projects = ["demo", "other"]

[tasks.login]
worktrees = [
  { project = "demo", branch = "feat/login" },
  { project = "other", branch = "feat/login" },
]
```

`ownership`：

- `adopted`：登记现有仓库，不移动、不修改原仓库；
- `managed`：由 `project clone` 或 `project migrate` 放到 `projects/<项目>`。

`directories` 只记录用户目录的路径，gift 不管理其内容。登记要求目录已存在、位于控制目录内，且不与 `.gift/`、`projects/`、`worktrees/`、项目仓库或工作树重叠；项目也不能登记在用户目录内。未登记的根目录内容等价于 Git 的未跟踪文件：gift 不会触碰，登记只是显式声明。`gift dir remove` 只移除登记，不删除目录。

`groups` 只保存项目关联，不改变项目路径；项目组名不能与项目、用户目录或任务重名。`tasks` 保存项目、分支和说明，`archived` 只影响展示；工作树是否存在、是否 managed、脏状态和进行中操作每次从 Git 读取。`task discover` 只扫描 managed 工作树并返回至少两个项目共享同名分支的候选，不写清单。`task create` 按各项目 Gitflow 前缀创建分支和工作树，任一项目失败时回滚本次创建的工作树和本地分支；`task archive/remove` 只修改登记，不删除工作树或分支。

`project remove` 会拒绝仍被项目组或任务引用的项目；先解除引用，避免清单出现悬空项目名。

## 清单是意图，Git 是事实

`Controller` 不保存清单缓存。每次读取项目或工作树时从 `.gift/projects.toml` 重新加载；分支、工作树、脏状态、ahead/behind 和进行中的操作都从 Git 读取。这样不会出现“清单说没有工作树，但 Git 里已经有”的第二份状态。

清单写入流程：

1. 在清单目录创建临时文件；
2. 写入并 `sync_all`；
3. 原子替换目标文件；
4. 尽力同步父目录（失败不改变已经落盘的事实）。

清单加载会校验 `version`、项目 ID、项目组和任务的引用；未知字段会被拒绝，避免静默丢数据。名称只允许字母、数字、`-` 和 `_`，且不能以 `-` 开头。

## 锁模型

- 锁文件放在 `.gift/locks/`；
- 使用 `fcntl` 记录锁，并配合进程内 `HELD_LOCKS` 登记；
- 不使用 `flock`：`git` 子进程在 fork/exec 之间可能短暂共享锁描述符，导致误拒；
- 固定顺序：`root` 锁 → `project` 锁；
- `worktree add/remove/prune` 只获取 project 锁；
- `project remove` 在 root 锁内再获取 project 锁；
- `migrate` 同时获取 root 和 project 锁。

工作树操作在拿到 project 锁后重新读取清单，因此即使另一个进程刚刚移除了项目，也不会继续为一个已移除项目创建工作树。

## 状态查询

状态查询分两步：

1. **拓扑**：`git worktree list --porcelain -z`，得到工作树路径、分支、HEAD、bare、locked、prunable，并计算 `primary`/`managed`。
2. **状态**：对每个非 bare 且路径存在的工作树并行运行：
   - `git status --porcelain=v2 --branch -z`；
   - `git rev-parse --absolute-git-dir`。

从 `git status` 一次解析出：

- 脏/干净；
- upstream、ahead、behind；
- staged/unstaged/untracked/conflicted 数量；
- 当前分支/HEAD。

进行中的操作通过 git dir 里的标记判断：`MERGE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`BISECT_LOG`、`rebase-merge`、`rebase-apply`、`sequencer`。`REBASE_HEAD` 可能在 rebase 结束后残留，因此不单独作为进行中的依据。

`worktree add/remove`、`migrate`、`project remove` 只查拓扑，不运行全量 `git status`；需要判断某个工作树是否脏时，只查目标工作树。

单个项目仓库不可读时，`status`/`show` 会在对应 `ProjectStatus.error` 中报告，不会拖垮其他项目。

## 上下文、幂等与收尾检查

按块操作从完整补丁中隔离所选块，用索引侧的起点修正前序块造成的偏移。通过 `git apply --cached` 的 `--numstat -z` 核对唯一目标，`--check` 预检后重读补丁与状态再执行。取消暂存使用反向补丁。

本地提交预览绑定工作树、分支、HEAD、索引元数据和暂存差异中的路径、模式与完整对象 ID。确认时重查预览，通过标准输入传入提交信息，执行后对照父提交和实际树差异。检查和写入之间没有跨进程事务，写后异常会提示复核。文件历史按 Git 返回的历史路径读取补丁，逐行追溯用完整对象 ID 进入指定提交。

单仓索引操作从选中补丁捕获工作树、Git 目录、HEAD、文件与索引元数据。确认期间独占键盘输入，完整显示目标后才接受确认。后台复查分支、路径、状态和进行中的操作，执行单文件 Git 命令，再检查结果。Git 写锁只覆盖写命令。并发改动可能使写后核验失败，此时提示用户复核，不自动回滚。跨仓审查和提交前检查保持只读。

分支比较和提交历史共用 `TreeDiff`，按固定对象 ID 读取文件和补丁。Blame 将 `--line-porcelain` 的目标行号与当前文件逐行核对，读取前后复核文件内容。

任务检索和任务审查共用完整成员列表。检索在后台用 `git ls-files -z` 枚举候选，并相对于工作树根逐级打开普通文件，拒绝符号链接。每次搜索前后核对工作树根和预期分支。搜索期间并发编辑可能导致行号变化。

阅读会话按控制根隔离，恢复时用 `project_topology` 重新匹配工作树，按相对路径重建文件树和标签。写入前检查旧文件版本、控制根和数据结构，临时文件与目录刷盘后原子替换，再次刷盘目录。中断留下的暂存文件不参与恢复。

文件视图按目录向上发现控制根。切换根时释放旧工作台与任务审查面板。工作树标签独立保存文件树、文件位置、Git 面板和提交历史。展开目录按需读取，切换文件时重新读取受限文本预览。各视图按需启动后台读取线程，按请求序号丢弃过期结果。空闲时等待终端事件。

任务变更面板读取工作台快照中的完整任务关联，按登记顺序展示结果。每批最多并行检查 4 个仓库，核对 Git 根和分支，单仓失败保留其他结果。任务、本地变更和提交历史共用差异渲染、行号及变更块导航。历史文件和补丁基于日志中的完整提交 ID 及第一父提交查询。

Git 面板按工作树隔离，`gift-core` 从 `status --porcelain=v2 -z` 读取完整变更列表，按选中条目请求补丁。列表与补丁分次查询，外部编辑可能改变跳转位置。补丁禁用外部 diff 和 textconv，路径按字面量传给 Git。未跟踪文件逐级拒绝符号链接。文件状态标记随面板查询生成，只保存在当前会话。

快速切换器优先复用工作台快照，单独浏览时只查 `project_topology`。完整状态先按项目并行读取拓扑，再将所有工作树放在同一批次探测，每阶段最多 8 个工作线程，按输入顺序组装结果。

`task diff` 与 `task handoff` 共用任务上下文和按工作树并行的只读统计。交接复用同一次基础检查生成集成诊断。比较固定本地引用的提交 ID，前后核对任务分支和 HEAD。查询期间不锁定索引和工作目录，若有并发编辑，请在写入结束后重新查询。

`workspace_snapshot` 从同一批项目状态派生终端的项目、任务与关注视图。任务按项目与分支匹配托管工作树。完整收尾检查单独在后台读取，关闭或重新发起检查后丢弃过期结果。`worktree candidates` 和完整检查共享同步、集成和移除诊断。

- `locate` 只读项目拓扑，按最长路径匹配当前目录所属的项目/工作树，再关联清单中的任务和项目组；它不要求当前目录正好是工作树根。
- `context` 默认返回工作区根、当前定位、项目、项目组和任务清单。指定 `--task` 时复用 `task_check` 读取关联工作树的实时状态。`overview --group` 先按项目组限定项目，再查 Git。
- `task create --dry-run` 与实际创建共享计划校验。执行时在根锁内检查所有项目，再按项目持锁创建，预览不预留路径或分支。
- `worktree ensure` 在 project 锁内重新读取拓扑：已有 managed 工作树直接返回；分支存在但工作树缺失时只补工作树；分支不存在时按起点创建；主检出或外部工作树占用分支时拒绝。
- `task check` 读取任务关联的工作树状态，只有存在、managed、干净、无冲突且无进行中操作时才返回 `ok: true`；它只报告，不自动清理、合并或删除。

## 工作树边界

工具管理工作树必须同时满足：

- 不是主检出；
- 不是 bare；
- 路径位于项目 `worktree_root` 下。

`worktree remove` 还会拒绝：

- 当前目录在工作树内；
- 工作树正在合并、变基、拣选、回退或 bisect；
- 工作树有未提交改动（`--force` 只能越过这一项）；
- 工作树不在工具管理范围内。

删除只移除工作树，不删除分支。`worktree prune` 只处理工具管理范围内的 prunable 元数据；发现外部 prunable 时要求用户直接用 `git worktree prune`。

`worktree rehome` 只处理工具管理工作树，把它们移动到 `worktree_root/<分支名>`；拒绝锁定、prunable、进行中的工作树和路径冲突，支持含子模块的工作树，失败时移回原位。它不修改主仓库、不删除分支，也不处理外部工作树。

## Gitflow 工作流

- `workflow` 缺省为 `gitflow`；生产分支是项目的 `default_branch`，集成分支是 `develop_branch`（缺省 `develop`）；显式 `trunk` 才退出；
- 缺少 `develop` 时从远端 `develop` 或生产分支自动创建；切换回 `trunk` 会清空 `develop_branch`；
- `flow_add` 只负责创建分支和工作树：`feature/*`、`release/*` 从 `develop` 开始，`hotfix/*` 从生产分支开始；
- Gitflow 前缀按项目配置，缺省 `feature/`、`release/`、`hotfix/`；`flow_inspect` 只读比较候选集成分支与配置分支，发现领先时提示但不自动切换；
- 分支名可传短名称或完整前缀名；目标分支已存在时拒绝，不覆盖；
- `worktree add --from` 解析起点时按「本地分支 → 远端分支 `<remote>/<branch>` → 可解析的 Tag/提交」顺序处理，避免只存在远端的分支无法作为起点；
- gift 不执行 Gitflow 的 finish：不合并、不 tag、不删除分支、不 fetch/push。合并和回灌 `develop` 必须由用户显式执行。

## 迁移与克隆

`project clone`：

1. 在 `projects/` 内创建临时目录；
2. `git clone -- <url> <temp>`；
3. `repo::inspect` 校验仓库、远端和默认分支；
4. 原子移动到 `projects/<项目>`；
5. 写入清单；写入失败时删除刚移动的目录并报错。

失败不会留下半成品，也不会误删调用前已经存在的目标目录。错误输出会对 URL 的 userinfo 和 query 脱敏。

`project migrate` 只移动同一文件系统内的仓库，步骤：

1. 预检子模块、项目路径本身是否为 linked worktree、主仓库和链接工作树的操作状态；锁定或 prunable 的链接工作树拒绝迁移；
2. 为每个链接工作树规划目标 `worktree_root/<分支名路径>`；已在 `worktree_root` 下的工作树原地保留；
3. 按嵌套深度从深到浅移动工作树，先把主仓库内部或外层工作树中的工作树移出；普通工作树用 `git worktree move`，含子模块的工作树手动移动目录并同步顶层 `.git`/`gitdir`、子模块 `.git` 文件和 `core.worktree`；
4. 移动主仓库到 `projects/<项目>`；
5. 从新主仓库执行 `git worktree repair`，再修复子模块元数据，逐个验证工作树 Git 元数据可读；含子模块时运行 `git submodule status --recursive`；
6. 写入清单。任何一步失败都尝试反向移动工作树、移回主仓库并再次修复元数据。

脏主工作树或脏链接工作树需要显式 `--force`；进行中的操作、子模块检出、项目路径本身是 linked worktree 时拒绝。`--dry-run` 会报告工作树迁移计划但不移动任何东西。

## Git 子进程

所有 Git 操作调用系统 `git`，解析 `--porcelain` / `-z` 输出。不引入 `git2` 或 `gix`，以免 hooks、LFS、submodule、credential helper 等行为与用户自己的 Git 分叉。

子进程会清理 `GIT_DIR`、`GIT_WORK_TREE`、`GIT_COMMON_DIR`、`GIT_INDEX_FILE`、`GIT_OBJECT_DIRECTORY`、`GIT_ALTERNATE_OBJECT_DIRECTORIES`、`GIT_NAMESPACE`、`GIT_PREFIX`、`GIT_CEILING_DIRECTORIES`、`GIT_DISCOVERY_ACROSS_FILESYSTEM`、`GIT_OPTIONAL_LOCKS` 等环境变量。只读查询额外设置 `GIT_OPTIONAL_LOCKS=0` 和 `GIT_TERMINAL_PROMPT=0`。

## 诊断与错误

- `doctor` 只读检查控制目录、清单、项目仓库、工作树、用户目录和锁文件，不自动修复；
- `status`/`doctor` 按项目报告错误；
- CLI 退出码：`0` 成功，`1` 运行时错误，`2` 参数错误；
- 机器可读输出在 stdout，诊断和错误文本在 stderr。

## 测试策略

测试使用真实临时 Git 仓库，不使用 mock 替代 Git 行为。覆盖：

- adopt/clone/migrate、含链接工作树和嵌套子模块的迁移与元数据修复、用户目录登记与重叠保护、bare、多项目隔离；
- Gitflow 配置、feature/release/hotfix 基点、远端 develop、flow JSON 输出；
- 脏工作树、外部工作树、主检出边界；
- 合并/revert/sequencer 中保护；
- clone 回滚、失效登记、尾随空格路径；
- ahead/behind、prune、doctor；
- JSON 输出契约。

## 未来方向

- 复制被忽略文件（显式、可审计、默认关闭）；
- hooks 的 trust ledger；
- TUI 内项目登记/移除；
- Windows 锁和路径移植。
