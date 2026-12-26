# 变更记录

## Unreleased

### 新增

- TUI 支持查看文件历史、从 Blame 跳到指定提交、按变更块暂存或取消暂存，并在确认后提交当前工作树的暂存内容。

- TUI 支持单文件暂存与取消暂存、任务提交前检查、本地分支两端比较和源码逐行追溯。

- TUI 支持在任务或单个工作树中按路径查找文件、全文搜索和跳转行号，按 `S` 保存阅读会话，按 `R` 恢复。

- TUI 在任务视图按 `V` 跨仓审查本地变更，按 `H` 查看单仓提交历史和补丁。文件树支持按需展开，每个工作树标签可打开多个文件并恢复阅读位置。

- TUI 支持用 `T` 打开任务工作树标签，按 `G` 查看分组 Git 变更、逐块阅读差异并跳转源码。

- `gift-tui [目录]` 支持工作区外启动、向上识别控制目录、快速切换工作树、代码预览与文件内搜索。加载 Shell 函数后可用 `gift tui` 选定目录并切换调用方的工作目录。

- `task diff` 分层统计跨仓变更，`task handoff` 生成 Markdown 或 JSON 交接报告。两者支持用 `--base 项目=本地分支` 临时指定比较范围。

- `gift-tui --view projects|tasks|attention` 支持按项目、活动任务和异常浏览，任务视图按 `c` 可查看逐仓收尾诊断。
- `gift worktree candidates [项目] [--size]` 只读评估托管工作树的移除条件，可按需统计磁盘占用。

- `overview [--group <组>]` 汇总异常和活动任务，`context --task <任务>` 查询任务工作树的实时上下文。
- `task create --dry-run` 预览各项目的创建计划，`task check --full` 提供同步、集成与移除诊断。
- `task discover` 默认隐藏已完整登记的候选，标记遗漏和多任务关联。需要全部候选的脚本请加 `--all`。

- 新增只读 `gift here`/`gift context` 和 `gift jump` 任务跳转；Shell 集成支持 `gift jump` 及 `gift ls`、`gift st`、`gift tasks` 简写。
- 新增幂等 `gift worktree ensure`：复用已有 managed 工作树，分支存在但工作树缺失时补齐，不覆盖外部或主检出占用。
- 新增 `gift task check`：只读检查任务工作树存在性、managed 归属、未提交改动、冲突和进行中操作，未通过时退出码为 `1`。

- 清单支持项目组（`groups`）和跨仓库任务（`tasks`）；新增 `gift group add/list/show/remove` 与 `gift task discover/create/adopt/attach/list/show/status/archive/remove`。任务关联保存项目、分支和说明，工作树状态实时读取 Git；`task create` 支持失败回滚，任务归档/移除不删除工作树或分支。
- 被项目组或任务引用的项目会拒绝 `project remove`，避免清单留下悬空引用。

- `worktree rehome` 严格只处理 `managed` 工作树，忽略控制目录外的外部工作树，并补充回归测试。
- Gitflow 支持项目级 `feature_prefix`/`release_prefix`/`hotfix_prefix`（缺省 `feature/`、`release/`、`hotfix/`）；新增只读 `gift flow inspect` 提示候选集成分支与配置基点的差异。

- 工作树路径改为直接使用分支名并保留 `/` 目录层级（`feat/login` → `worktrees/<项目>/feat/login`），不再使用 `~` 转译；新增 `gift worktree rehome` 把旧 `~` 路径迁移到新路径，支持 `--dry-run`、含子模块的工作树和失败回滚。
- 工作树路径增加前缀重叠保护：分支名与现有工作树目录不能互为前缀，冲突时拒绝创建。
- Gitflow 成为默认工作流：清单支持 `workflow` 和 `develop_branch`；`workflow` 缺省 `gitflow`，显式 `trunk` 才退出；`project add/clone --workflow trunk` 和 `gift project workflow` 可切换。
- 缺少 `develop` 时自动创建：优先跟踪远端 `develop`，否则从生产分支创建；`project add/clone`、`project workflow` 和 `flow` 都会补齐。
- 新增 `gift flow feature|release|hotfix`：feature/release 从 `develop` 开始，hotfix 从生产分支开始，只创建分支和工作树；JSON 输出 `FlowResult`，包含 kind、branch、base 和 worktree。
- `worktree add --from` 支持解析本地分支、远端分支（自动转成 `<remote>/<branch>`）以及 Tag/提交，修复只有远端 `develop` 时无法作为起点的问题。
- 新增 `docs/gitflow.md` 和 `CONTRIBUTING.md`；gift 仓库自身采用 `main`/`develop`/`feature/*`/`release/*`/`hotfix/*` Gitflow 分支模型。
- `project migrate` 支持含 linked worktree 的仓库：按分支编码把工作树移入 `worktree_root`，移动主仓库后执行 `git worktree repair`，并验证每个工作树可读；失败时回滚主仓库和工作树。
- 含子模块的链接工作树不再依赖会拒绝它们的 `git worktree move`：手动移动目录并同步顶层 `.git`/`gitdir`、嵌套子模块的 `.git` 文件和 `core.worktree`；迁移后用 `git submodule status --recursive` 验证。
- `project migrate --dry-run --json` 增加 `worktree_moves` 计划，报告每个工作树的来源、目标、分支和是否实际移动。
- 新增用户自由管理目录：清单支持 `[directories.<id>] path = "..."`，提供 `gift dir add/list/remove`；gift 只登记、不创建/移动/修改/删除目录内容，`dir remove` 只移除登记。
- 用户目录与 `.gift/`、`projects/`、`worktrees/`、项目仓库和工作树做双向重叠校验；项目不能登记在用户目录内，用户目录也不能覆盖项目或工作树。
- `doctor` 增加用户目录检查；缺失目录只告警，不自动修复。

### 修复

- `project clone` 改为先克隆到控制目录内的临时目录，校验成功后再原子移动；失败不会留下半成品，也不会误删调用前已存在的目标目录。
- `project remove` 在控制目录锁内获取项目锁，固定 `root → project` 的锁顺序，避免与工作树创建并发时产生孤儿工作树。
- 补全 `REVERT_HEAD`、`sequencer` 等操作检测；revert 或连续 cherry-pick/revert 中的工作树不会被删除。
- TUI footer 改为先显示状态/错误再显示按键提示，并增加高度，修复错误信息不可见的问题。
- Git 子进程清理 `GIT_DIR`、`GIT_WORK_TREE`、`GIT_COMMON_DIR`、`GIT_INDEX_FILE` 等仓库定位变量，避免被调用方环境重定向。
- `project clone` 错误输出脱敏 URL userinfo 和 query，并使用 `git clone --` 防止 URL 被当作选项。
- `managed` 边界排除主检出和 bare 工作树；CLI 与 TUI 行为一致。
- `git::text` 只去掉行尾换行，不再误删路径或远端名末尾空格。
- 清单加载校验项目 ID；保存后尝试同步父目录；拒绝未知字段，避免静默丢数据。

### 优化

- 状态查询拆分为拓扑查询和状态查询；`worktree add/remove`、`migrate`、`project remove` 不再为无关工作树运行 `git status`。
- 工作树状态用标准库线程有界并行探测。
- `git status --porcelain=v2 --branch` 一次解析 ahead/behind、upstream、staged/unstaged/untracked/conflicted；保留 lock/prunable 原因。
- `status`/`show` 按项目隔离错误；单个仓库缺失或损坏不再拖垮全部输出。
- 新增 `gift doctor`，检查控制目录、清单、项目仓库、工作树、锁文件。
- 新增 `gift worktree path`、`gift shell init <bash|zsh|fish>`、`gift completions <shell>`。
- 新增 `gift worktree prune`、`gift worktree remove --dry-run`、`gift project remove --force`。
- JSON 输出统一为 `{"schema_version": 1, "data": ...}`；这是 0.1.0 原型期的破坏性变更。
- `init`、`project add/clone/migrate/remove`、`worktree add/remove/path/prune` 都支持 `--json`；`project add --move --json` 会同时返回项目和迁移结果。
- TUI 增加工作树详情、`/` 过滤、`?` 帮助、`o` 打开 shell、`e` 打开编辑器；长操作仍在后台线程执行。
- 移除 `Controller` 的清单缓存，只保留磁盘清单作为事实来源；并行状态查询和单工作树查询复用同一套状态填充逻辑。

### 工程

- 增加 GitHub Actions CI：fmt、clippy、test、shell 脚本语法检查。
- 设置 `rust-version = "1.89"`。
- 拆分文档：`docs/architecture.md`、`docs/ai-integration.md`、`docs/json-api.md`；README 保留用户入口和命令导航。
- 更新 README、AGENTS.md 与命令说明，明确机器接口、`--root`、`--json` 和 `--force` 的自动化边界。

### 文档

- 重构 `AGENTS.md` 为项目规则：补充项目定位、仓库结构、开发流程、核心不变量、测试验收和文档地图。
- 同步 README、文档索引和 AI 指南中的当前状态表述，移除“首版/原型”与已实现能力不一致的措辞。

### 说明

- 仍然不自动 fetch/push、不自动合并、不自动删除分支、不执行项目脚本；新增操作都需要显式命令或按键。
- 许可证尚未添加，需要项目所有者选择。
