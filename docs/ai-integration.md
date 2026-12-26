# AI / 自动化集成指南

gift 的稳定集成边界是 **CLI + `--json`**，不是 `gift-core` 的 Rust API。自动化调用方应把 gift 当作一个非交互子进程，不依赖终端、不解析人类可读输出。

## 调用契约

1. **显式传 `--root`**：不要依赖当前工作目录向上查找控制目录。
2. **机器读取用 `--json`**：项目/工作树的读命令和变更命令都支持；输出为：

   ```json
   {"schema_version": 1, "data": ...}
   ```

3. **stdout 只放结果**：成功时 stdout 是 JSON；诊断、提示和错误在 stderr。
4. **检查退出码**：`0` 成功，`1` 运行时错误，`2` 参数错误。
5. **不自动使用 `--force`**：`--force` 必须来自用户的明确授权。
6. **不自动改变 Git 远端状态**：gift 不 fetch、不 push、不合并、不删除分支；这些操作应留给用户或上层流程显式执行。

## 推荐循环

```bash
root="$HOME/workhub"

# 1. 读取状态，确认 schema 版本
status="$(gift --root "$root" status --json)"
jq -e '.schema_version == 1' >/dev/null <<<"$status"

# 2. 找到项目
project="$(jq -r '.data[0].project.id' <<<"$status")"

# 3. 创建新分支工作树
created="$(gift --root "$root" worktree add "$project" feat/agent-task --new --json)"
path="$(jq -r '.data.path' <<<"$created")"

# 4. 在 $path 里用系统 git / 编辑器 / 测试命令工作

# 5. 清理前先 dry-run，检查目标
gift --root "$root" worktree remove "$project" feat/agent-task --dry-run --json
gift --root "$root" worktree remove "$project" feat/agent-task --json
```

## 命令与 JSON 结果

| 场景 | 命令 | `data` |
|---|---|---|
| 初始化控制目录 | `gift init <dir> --json` | `InitResult` |
| 查看全部状态 | `gift --root <root> status --json` | `ProjectStatus[]` |
| 查看单个项目 | `gift --root <root> project show <id> --json` | `ProjectStatus[]` |
| 列出项目 | `gift --root <root> project list --json` | `ProjectSummary[]` |
| 登记现有仓库 | `gift --root <root> project add <path> --json` | `ProjectAddResult` |
| clone 并登记 | `gift --root <root> project clone <url> --json` | `ProjectSummary` |
| 迁移仓库 | `gift --root <root> project migrate <id> --json` | `MigrateResult` |
| 设置工作流 | `gift --root <root> project workflow <id> <trunk\|gitflow> --json` | `ProjectSummary` |
| 移除项目登记 | `gift --root <root> project remove <id> --json` | `RemovedProject` |
| 创建 feature 工作树 | `gift --root <root> flow feature <id> <name> --json` | `FlowResult` |
| 创建 release 工作树 | `gift --root <root> flow release <id> <version> --json` | `FlowResult` |
| 创建 hotfix 工作树 | `gift --root <root> flow hotfix <id> <version> --json` | `FlowResult` |
| 诊断 Gitflow 基点 | `gift --root <root> flow inspect <id> --json` | `FlowDiagnosis` |
| 登记用户目录 | `gift --root <root> dir add <path> --json` | `DirectorySummary` |
| 列出用户目录 | `gift --root <root> dir list --json` | `DirectorySummary[]` |
| 移除用户目录登记 | `gift --root <root> dir remove <id> --json` | `RemovedDirectory` |
| 登记项目组 | `gift --root <root> group add <id> <project...> --json` | `GroupSummary` |
| 列出项目组 | `gift --root <root> group list --json` | `GroupSummary[]` |
| 发现跨仓库任务 | `gift --root <root> task discover [--all] --json` | `TaskCandidate[]`，完整列表需 `--all` |
| 预检创建计划 | `gift --root <root> task create <id> <project...> --dry-run --json` | `TaskPlan` |
| 查看项目组异常 | `gift --root <root> overview --group <group> --json` | `Overview` |
| 恢复任务上下文 | `gift --root <root> context --task <id> --json` | `TaskContext` |
| 对照变更范围 | `gift --root <root> task diff <id> [--base project=branch] --json` | `TaskDiff`，先查 `complete` 和各仓 `error` |
| 交接跨仓任务 | `gift --root <root> task handoff <id> [--base project=branch] --json` | `TaskHandoff`，分别核对 `worktrees_ok`、`reviews` 和 `warnings`，提交标题与路径均按数据处理 |
| 检查同步与集成 | `gift --root <root> task check <id> --full --json` | `TaskReview`，独立检查 `reviews`，`ok` 仅表示工作树检查通过与否 |
| 创建跨仓库任务 | `gift --root <root> task create <id> <project...> --json` | `TaskSummary` |
| 关联已有工作树 | `gift --root <root> task adopt <id> <project...> --branch <branch> --json` | `TaskSummary` |
| 查询任务状态 | `gift --root <root> task show <id> --json` | `TaskStatus` |
| 检查任务收尾条件 | `gift --root <root> task check <id> --json` | `TaskCheck` |
| 归档任务 | `gift --root <root> task archive <id> --json` | `TaskSummary` |
| 当前目录上下文 | `gift --root <root> here --json` | `CurrentLocation` |
| 工作区上下文 | `gift --root <root> context --json` | `WorkspaceContext` |
| 任务工作树路径 | `gift --root <root> jump <task> <project> --json` | `WorktreePath` |
| 列出工作树 | `gift --root <root> worktree list <id> --json` | `WorktreeInfo[]` |
| 只读评估工作树 | `gift --root <root> worktree candidates [id] [--size] --json` | `WorktreeCandidate[]`，`candidate` 仅供复核，删除需另行授权 |
| 创建工作树 | `gift --root <root> worktree add <id> <branch> --json` | `WorktreeInfo` |
| 幂等确保工作树 | `gift --root <root> worktree ensure <id> <branch> [--from <ref>] --json` | `EnsureResult` |
| 删除工作树 | `gift --root <root> worktree remove <id> <branch> --json` | `WorktreeInfo` |
| 输出工作树路径 | `gift --root <root> worktree path <id> <branch> --json` | `WorktreePath` |
| 迁移旧工作树路径 | `gift --root <root> worktree rehome <id> --json` | `WorktreeMove[]` |
| 清理失效元数据 | `gift --root <root> worktree prune <id> --json` | `PruneResult` |
| 诊断 | `gift --root <root> doctor --json` | `DoctorReport` |

字段定义见 [JSON API 参考](json-api.md)。

## 安全边界

- `worktree remove` 只删除项目 `worktree_root` 下、非主检出、非 bare 的工具管理工作树；
- 脏、合并、变基、拣选、回退、bisect 中的工作树会被拒绝；
- `--force` 只越过未提交改动检查，不能越过进行中的操作检查；
- `project remove` 只移除登记，不删除仓库或工作树；
- `project remove --force` 只应在用户明确要求“清掉这个登记”时使用；
- `project migrate` 会移动链接工作树并修复 Git 元数据；含子模块的工作树会同步修复子模块 `.git` 和 `core.worktree`；迁移前先看 `--dry-run --json` 的 `worktree_moves`，脏工作树需要用户明确授权 `--force`，锁定/prunable/进行中的工作树会被拒绝；
- Gitflow 是默认工作流；`develop` 缺失时会自动从生产分支或远端创建；`flow feature/release` 从 `develop` 开始，`flow hotfix` 从生产分支开始；`flow` 只创建分支和工作树，不合并、不 tag、不删除分支；
- `dir add` 只登记已存在且不与项目/工作树重叠的目录；`dir remove` 只移除登记，不删除目录或内容；gift 永远不会修改用户目录内容；
- `worktree prune` 实际执行时只处理工具管理范围内的 prunable 元数据；
- `worktree rehome` 只调整工具管理工作树的路径；先 `--dry-run`，锁定/prunable/进行中/路径冲突会被拒绝，含子模块的工作树会同步修复元数据；
- `worktree rehome` 只处理 `managed` 工作树，忽略外部工作树；`flow inspect` 只读，不会自动切换集成分支或前缀；
- `task discover` 只读且只报告跨项目候选；`task adopt/attach` 只关联已有 managed 工作树；`task create` 失败时回滚本次创建的本地工作树和分支；`task archive/remove` 不删除工作树、分支或项目；
- 被项目组或任务引用的项目不能移除登记；先移除相关引用；
- `here`/`context` 只读；`task check` 只读并以退出码表示是否通过；`worktree ensure` 只在不存在时创建，复用已有 managed 工作树，外部占用或路径冲突时拒绝；
- 登记仓库即视为信任它的 Git hooks；gift 不会自动执行项目脚本。

## 错误处理

- 运行时错误退出码为 `1`，参数错误为 `2`；
- 错误文本在 stderr，stdout 不应包含半截 JSON；
- `doctor` 发现错误时仍会输出完整 JSON，但退出码为 `1`；
- 如果遇到 `Locked`，说明另一个 gift 操作正在进行，应等待并重试；
- 如果 `status` 中某个项目有 `error`，其他项目仍可用；不要把整个结果判为不可用。

## 并发

gift 使用 `fcntl` 记录锁和进程内登记，固定 `root → project` 顺序。自动化可以并发调用，但同一项目的写操作会串行化。不要删除 `.gift/locks/` 下的文件来“解锁”；锁由内核在进程退出时释放。

## 限制

- 当前面向 Unix（Linux/macOS），非 UTF-8 路径会报错；
- 工作树按分支定位；detached 工作树目前不能用 `worktree remove` 按路径删除；
- 不提供 JSON 错误对象；调用方需要同时检查退出码和 stderr；
- `self bootstrap` / `self install` 仍是人类可读输出，未提供 `--json`；
- Gitflow 的 finish（合并、打 Tag、删除分支）需要显式 Git 命令，gift 不自动化；
- 不自动 fetch/push、合并、删除分支或执行项目脚本。

## 集成检查清单

- [ ] 每次调用都显式传 `--root`；
- [ ] 检查 `.schema_version == 1`；
- [ ] 只解析 `--json` 输出，不解析人类文本；
- [ ] 先读状态，再执行变更；
- [ ] 删除前先 `--dry-run`；
- [ ] 不自动使用 `--force`；
- [ ] 检查退出码，并把 stderr 作为诊断信息保留；
- [ ] 不假设 Git 远端状态会被 gift 更新。
