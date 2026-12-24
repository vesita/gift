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

| 命令 | data |
|---|---|
| `gift init <dir> --json` | `InitResult` |
| `gift project add ... --json` | `ProjectAddResult` |
| `gift project clone ... --json` | `ProjectSummary` |
| `gift project migrate ... --json` | `MigrateResult` |
| `gift project remove ... --json` | `RemovedProject` |
| `gift project list --json` | `ProjectSummary[]` |
| `gift project show <id> --json` | `ProjectStatus[]` |
| `gift worktree list <id> --json` | `WorktreeInfo[]` |
| `gift worktree add ... --json` | `WorktreeInfo` |
| `gift worktree remove ... --json` | `WorktreeInfo`（dry-run 也返回目标工作树） |
| `gift worktree path ... --json` | `WorktreePath` |
| `gift worktree prune ... --json` | `PruneResult` |
| `gift status [id] --json` | `ProjectStatus[]` |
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
  "worktree_root": "/home/me/workhub/worktrees/demo"
}
```

- `ownership`：`adopted` 或 `managed`；
- `remote` 可以为 `null`；
- `path`、`worktree_root` 是绝对路径（`worktree_root` 由控制目录和清单中的相对路径拼成）。

### WorktreeInfo

```json
{
  "path": "/home/me/workhub/worktrees/demo/feat~login",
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
    "warnings": []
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
  "warnings": ["远端 origin 使用相对路径 ../upstream；迁移后可能需要更新"]
}
```

### RemovedProject

```json
{"id": "demo", "removed": true}
```

`removed` 表示登记已移除；仓库和工作树不会被删除。

### WorktreePath

```json
{"path": "/home/me/workhub/worktrees/demo/feat~login"}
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
    {"name": "项目 demo", "status": "warn", "message": "..."}
  ]
}
```

- `git_version` 在 Git 不可用时省略；
- `status` 取值：`ok`、`warn`、`error`；
- `doctor` 有 `error` 时退出码为 `1`，但仍输出完整 JSON。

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
