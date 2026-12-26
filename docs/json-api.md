# JSON API 参考

所有 `--json` 命令输出一个信封：

```json
{
  "schema_version": 1,
  "data": {}
}
```

- `schema_version` 当前为 `1`；
- `data` 的类型由具体命令决定；
- 成功时 stdout 只有 JSON；错误和诊断在 stderr；
- 退出码：`0` 成功，`1` 运行时错误，`2` 参数错误；
- 路径以 UTF-8 字符串序列化；非 UTF-8 路径会报错。

## 命令与 data 类型

`gift tui` 是 Shell 函数提供的交互入口，目录交接协议见 [TUI 使用说明](../README.md#退出后切换-shell-目录)。自动化查询路径使用 `gift worktree path` 或 `gift jump`。

| 命令 | data |
|---|---|
| `gift init <dir> --json` | `InitResult` |
| `gift project add ... --json` | `ProjectAddResult` |
| `gift project clone ... --json` | `ProjectSummary` |
| `gift project migrate ... --json` | `MigrateResult` |
| `gift project workflow <id> <trunk\|gitflow> --json` | `ProjectSummary` |
| `gift project remove ... --json` | `RemovedProject` |
| `gift flow feature <id> <name> --json` | `FlowResult` |
| `gift flow release <id> <version> --json` | `FlowResult` |
| `gift flow hotfix <id> <version> --json` | `FlowResult` |
| `gift flow inspect <id> --json` | `FlowDiagnosis` |
| `gift dir add <path> ... --json` | `DirectorySummary` |
| `gift dir list --json` | `DirectorySummary[]` |
| `gift dir remove <id> --json` | `RemovedDirectory` |
| `gift group add/list/show/remove ... --json` | `GroupSummary` / `GroupSummary[]` / `RemovedGroup` |
| `gift task discover [--all] --json` | `TaskCandidate[]` |
| `gift task create <id> <projects...> --dry-run --json` | `TaskPlan` |
| `gift overview [--group <id>] --json` | `Overview` |
| `gift context --task <id> --json` | `TaskContext` |
| `gift task check <id> --full --json` | `TaskReview` |
| `gift task diff <id> [--base project=branch]... --json` | `TaskDiff` |
| `gift task handoff <id> [--base project=branch]... --json` | `TaskHandoff` |
| `gift task create/adopt/attach/archive ... --json` | `TaskSummary` |
| `gift task list --json` | `TaskSummary[]` |
| `gift task show/status ... --json` | `TaskStatus` / `TaskStatus[]` |
| `gift task check <id> --json` | `TaskCheck`（未通过时退出码为 1） |
| `gift task remove ... --json` | `RemovedTask` |
| `gift project list --json` | `ProjectSummary[]` |
| `gift project show <id> --json` | `ProjectStatus[]` |
| `gift worktree list <id> --json` | `WorktreeInfo[]` |
| `gift worktree candidates [id] [--size] --json` | `WorktreeCandidate[]` |
| `gift worktree add ... --json` | `WorktreeInfo` |
| `gift worktree ensure ... --json` | `EnsureResult` |
| `gift worktree remove ... --json` | `WorktreeInfo`（dry-run 也返回目标工作树） |
| `gift worktree path ... --json` | `WorktreePath` |
| `gift worktree rehome <id> --json` | `WorktreeMove[]` |
| `gift worktree prune ... --json` | `PruneResult` |
| `gift status [id] --json` | `ProjectStatus[]` |
| `gift here --json` | `CurrentLocation` |
| `gift context --json` | `WorkspaceContext` |
| `gift jump <task> [project] --json` | `WorktreePath` |
| `gift doctor --json` | `DoctorReport` |

`self bootstrap` / `self install`、`shell init`、`completions` 目前不提供 JSON。

## 类型

### ProjectSummary

```json
{
  "id": "demo",
  "path": "/home/me/workhub/projects/demo",
  "ownership": "managed",
  "remote": "origin",
  "default_branch": "main",
  "worktree_root": "/home/me/workhub/worktrees/demo",
  "workflow": "gitflow",
  "develop_branch": "develop"
}
```

- `ownership`：`adopted` 或 `managed`；
- `remote` 可以为 `null`；
- `path`、`worktree_root` 是绝对路径（`worktree_root` 由控制目录和清单中的相对路径拼成）。
- `workflow` 为 `trunk` 时省略；默认 Gitflow 时为 `gitflow`；
- `develop_branch` 只在 Gitflow 项目出现，缺省 `develop`。

### DirectorySummary

```json
{"id": "misc", "path": "/home/me/workhub/misc"}
```

`path` 是绝对路径；目录内容由用户管理，gift 不读取、不修改。

### WorktreeInfo

```json
{
  "path": "/home/me/workhub/worktrees/demo/feat/login",
  "branch": "feat/login",
  "head": "4bc72dc...",
  "detached": false,
  "bare": false,
  "locked": false,
  "prunable": false,
  "primary": false,
  "managed": true,
  "dirty": true,
  "upstream": "origin/feat/login",
  "ahead": 2,
  "behind": 0,
  "changes": {
    "staged": 1,
    "unstaged": 2,
    "untracked": 1,
    "conflicted": 0
  },
  "operation_in_progress": false
}
```

可选字段只在有值时出现：

- `status_error`：无法读取状态时的错误；
- `upstream`、`ahead`、`behind`：上游和领先/落后数量；
- `changes`：改动统计；
- `operation`：`merge`、`rebase`、`cherry-pick`、`revert`、`bisect`、`sequencer`；
- `lock_reason`、`prunable_reason`：Git 给出的原因。

`dirty` 为 `null` 表示无法取得状态（例如 bare 或 prunable 工作树）。`primary` 和 `managed` 互斥：主检出不会被视为工具管理。

### ChangeSummary

```json
{"staged": 1, "unstaged": 2, "untracked": 1, "conflicted": 0}
```

### ProjectStatus

```json
{
  "project": {"id": "demo"},
  "worktrees": [],
  "error": "仓库不可读：..."
}
```

- `error` 只在项目仓库不可读或工作树拓扑读取失败时出现；
- 一个项目有 `error` 不影响其他项目。

### FlowResult

```json
{
  "project": "demo",
  "kind": "feature",
  "branch": "feature/login",
  "base": "develop",
  "worktree": {
    "path": "/home/me/workhub/worktrees/demo/feature/login",
    "branch": "feature/login",
    "primary": false,
    "managed": true
  }
}
```

- `kind`：`feature`、`release` 或 `hotfix`；
- `branch`：实际创建的分支名；
- `base`：实际起点分支（feature/release 为 `develop`，hotfix 为生产分支）；
- `worktree`：创建出的工作树，字段同 `WorktreeInfo`；
- 该命令只创建分支和工作树，不执行合并、Tag 或删除分支。

### FlowDiagnosis

`gift flow inspect <id> --json` 返回 `project`、`workflow`、`production_branch`、`integration_branch`、`integration_exists`、可选提交 ID、`candidates`（`name`、`local`、`remote`、可选 `ahead_of_integration`/`behind_integration`）和 `warnings`。该命令只读，不修改清单或分支。

### InitResult

```json
{"root": "/home/me/workhub", "manifest_path": "/home/me/workhub/.gift/projects.toml"}
```

### ProjectAddResult

```json
{
  "project": {"id": "demo"},
  "migration": {
    "id": "demo",
    "source": "/old/demo",
    "destination": "/home/me/workhub/projects/demo",
    "dry_run": false,
    "moved": true,
    "ownership_before": "adopted",
    "warnings": [],
    "worktree_moves": [
      {
        "branch": "feature",
        "source": "/old/manual-worktree",
        "destination": "/home/me/workhub/worktrees/demo/feature",
        "moved": true
      }
    ]
  }
}
```

只有 `project add --move` 成功时才有 `migration`；否则省略该字段。

### MigrateResult

```json
{
  "id": "demo",
  "source": "/old/demo",
  "destination": "/home/me/workhub/projects/demo",
  "dry_run": true,
  "moved": true,
  "ownership_before": "adopted",
  "warnings": ["远端 origin 使用相对路径 ../upstream；迁移后可能需要更新"],
  "worktree_moves": [
    {
      "branch": "feature",
      "source": "/old/manual-worktree",
      "destination": "/home/me/workhub/worktrees/demo/feature",
      "moved": false
    }
  ]
}
```

`worktree_moves` 只在项目有链接工作树时出现。`branch` 为 `null` 表示 detached 工作树；`moved` 在 dry-run 或工作树原本已在 `worktree_root` 下时为 `false`，实际移动后为 `true`。dry-run 的 `destination` 是计划目标，不会移动任何目录。

### WorktreeMove

```json
{
  "branch": "feature",
  "source": "/old/manual-worktree",
  "destination": "/home/me/workhub/worktrees/demo/feature",
  "moved": true
}
```

`gift worktree rehome --json` 直接返回 `WorktreeMove[]`；dry-run 时 `moved` 为 `false`。

### RemovedProject

```json
{"id": "demo", "removed": true}
```

`removed` 表示登记已移除；仓库和工作树不会被删除。

### RemovedDirectory

```json
{"id": "misc", "removed": true}
```

`removed` 表示登记已移除；目录和其中内容不会被删除。

### WorktreePath

```json
{"path": "/home/me/workhub/worktrees/demo/feat/login"}
```

### PruneResult

```json
{
  "dry_run": true,
  "lines": ["Removing worktrees/demo/old: gitdir file points to non-existent location"]
}
```

`lines` 是 Git 的 `worktree prune --verbose` 输出；实际执行时只允许工具管理范围内的 prunable 元数据。

### DoctorReport

```json
{
  "root": "/home/me/workhub",
  "git_version": "git version 2.45.0",
  "checks": [
    {"name": "Git", "status": "ok", "message": "git version 2.45.0"},
    {"name": "项目 demo", "status": "warn", "message": "..."},
    {"name": "用户目录 misc", "status": "ok", "message": "/home/me/workhub/misc（仅登记，gift 不修改内容）"}
  ]
}
```

- `git_version` 在 Git 不可用时省略；
- `status` 取值：`ok`、`warn`、`error`；
- `doctor` 有 `error` 时退出码为 `1`，但仍输出完整 JSON。

`GroupSummary` 包含 `id`、可选 `description`、`projects`。`TaskSummary` 包含 `id`、可选 `description`、`archived` 和 `worktrees[]`（每项为 `project`、`branch`）。`TaskCandidate` 包含 `branch` 和 `projects[]`（`project`、`path`）。`TaskStatus` 包含 `task`、`worktrees[]` 和 `warnings[]`；工作树状态项包含 `project`、`branch`、可选 `path`、`exists`、`managed`、`dirty`、`operation_in_progress` 和可选 `error`。`task discover` 只返回至少两个 managed 项目共享同名分支的候选，不写清单。

`CurrentLocation` 包含 `project`、`path`、可选 `branch`、`primary`、`managed`、可选 `task` 和 `groups`。`WorkspaceContext` 包含 `root`、可选 `current`、`projects`、`groups`、`tasks`。`EnsureResult` 包含 `created` 和 `worktree`；`created=false` 表示复用了已有 managed 工作树。`TaskCheck` 包含 `task`、`ok`、`worktrees[]` 和 `warnings[]`；工作树项包含存在性、managed、脏状态、`conflicted`、进行中操作、上游/ahead/behind 和可选错误。

### 任务诊断与预览

- `TaskCandidate` 还包含 `kind`、关联任务 ID 数组 `tasks` 和未登记项目 ID 数组 `missing`。按项目和分支精确匹配，包含归档登记。`new` 表示均未登记，`extend` 表示同一任务可补关联，`conflict` 表示涉及多个任务。全部关联到同一个任务的 `registered` 仅在 `--all` 下返回。
- `TaskPlan.entries[]` 含 `project`、`base`、`branch` 和 `path`。检查 `warnings[]` 中的候选基点及补齐集成分支提示。阻断性错误退出码为 1，预览不预留资源。
- `Overview` 含可选 `group`、项目数 `projects`、工作树总数 `worktrees`，以及按工作树计的 `dirty`、`ahead`、`behind`、`conflicted`、`in_progress`，各项可重叠。`attention` 是仅保留异常的 `ProjectStatus[]`，`active_tasks` 为范围内活动任务，仅列出选中项目的关联。`warnings[]` 提示缺失的任务工作树。
- `TaskContext` 含 `root`、`task`、`warnings[]` 和 `worktrees[]`。每项在 `TaskCheck` 工作树字段上增加 `base`，表示按当前配置推断的参考分支。无法唯一识别前缀时检查警告。
- `TaskReview` 在 `TaskCheck` 上增加 `reviews[]`，按 `project` 和 `branch` 关联。`ok` 和退出码只取决于工作树检查。额外诊断也会进入 `warnings[]`，请独立判断同步与集成状态。
  - `sync` 取 `in_sync`、`ahead`、`behind`、`diverged`、`no_upstream` 或 `unknown`，非零差距附 `ahead` 或 `behind`。只读取本地引用。
  - `integration[]` 按 `target` 给出 `status`。`contained` 表示目标包含分支提交，`unconfirmed` 表示祖先关系未能证明集成（例如压缩合并），`unknown` 表示无法查询。空数组表示无法确定目标。
  - `removal_blockers[]` 可含 `missing`、`unmanaged`、`dirty`、`conflict`、`operation`、`locked`、`prunable`、`current_directory`、`unknown`。空数组仅表示未发现这些阻碍，删除时仍需重新校验。

### 任务变更与交接

`TaskDiff` 含 `root`、`task`、`complete`、`warnings[]`、`totals` 和 `worktrees[]`。每项沿用 `TaskContext` 的工作树字段，`base` 是本次比较使用的本地分支。工作树缺失、非托管、索引冲突、基点不可用或查询失败时，相关项的 `changes` 为 null，`error` 说明原因。此时 `complete=false`，退出码 1，汇总只计成功项。

- `changes.head` 和 `merge_base` 是完整提交 ID。`commit_count` 为共同基点到 HEAD 的提交数，`commits[]` 返回至多 10 条最近提交的 `oid` 和 `subject`。
- `committed`、`staged`、`unstaged` 依次比较共同基点与 HEAD、HEAD 与索引、索引与工作目录。每层含 `additions`、`deletions` 和完整 `files[]`，文件项含 `path`、可空的 `old_path` 及增删行数。二进制文件的两个行数为 null，不计入行数总和。`untracked[]` 是未忽略的未跟踪路径列表。
- `totals.compared` 是成功统计的工作树数，`commits` 和 `untracked` 分别是提交数和未跟踪文件数。三个变更层分别汇总 `files`、`additions`、`deletions`、`binary`，跨层不去重。

`TaskHandoff` 在 `TaskDiff` 上增加 `worktrees_ok`（基础工作树检查）和 `reviews[]`（与 `TaskReview` 相同）。`complete` 仅表示统计完整性。工作树有改动或分支领先上游时仍可完整交接。

### 工作树清理建议

`WorktreeCandidate` 包含 `project`、`path`、可空的 `branch`、`active_tasks[]`、`archived_tasks[]`。`last_commit_unix`（秒）与 `last_commit_iso`（ISO 8601）记录 HEAD 提交时间，无法查询时为 null。`sync`、`integration[]`、`removal_blockers[]` 沿用 `TaskReview` 的定义。所有判断均基于本地引用。

| `decision` | 判据 |
|---|---|
| `blocked` | 有活动任务关联或存在移除阻碍 |
| `candidate` | 无阻碍且无活动任务，提交时间可读，上游一致，目标非空且全部包含分支提交 |
| `review` | 其余情况，需要人工核对 |

`--size` 为每棵工作树单独返回 `size_bytes` 或 `size_error`。按普通文件已分配块统计，跳过符号链接，树内硬链接去重，遇到跨文件系统的条目报错。跨树共享的数据可能计入多棵树。

## 兼容性

- 新增可选字段不改变 `schema_version`；调用方应忽略未知字段；
- 删除字段、改变字段语义或改变 `data` 结构时递增 `schema_version`；
- 当前 `schema_version` 为 `1`。

## 示例：读取状态并创建分支工作树

```bash
root="$HOME/workhub"

status="$(gift --root "$root" status --json)"
jq -e '.schema_version == 1' >/dev/null <<<"$status"

project="$(jq -r '.data[0].project.id' <<<"$status")"
created="$(gift --root "$root" worktree add "$project" feat/ai-task --new --json)"
path="$(jq -r '.data.path' <<<"$created")"

printf 'worktree: %s\n' "$path"
```
