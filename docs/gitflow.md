# Gitflow 工作流

gift 默认不要求分支模型。需要 Gitflow 时，可以按项目显式启用；gift 负责按 Gitflow 规则创建分支和工作树，合并、打 Tag 和删除分支仍由用户用 Git 显式完成。

参考：[Atlassian Gitflow Workflow](https://www.atlassian.com/git/tutorials/comparing-workflows/gitflow-workflow)。

## 分支模型

| 分支 | 作用 | 从哪里来 | 合回哪里 |
|---|---|---|---|
| `main` / `master` | 生产分支，只保留已发布状态 | 发布/热修复合并 | 不直接提交 |
| `develop` | 集成分支，下一版开发的汇合点 | 初始化时从生产分支创建 | 发布时合入生产分支 |
| `feature/<名称>` | 单个功能开发 | `develop` | `develop` |
| `release/<版本>` | 准备发布，冻结功能、修发布问题 | `develop` | `main` 和 `develop` |
| `hotfix/<版本>` | 生产环境紧急修复 | 生产分支 | `main` 和 `develop` |

Gitflow 的核心约束：

- 功能不直接提交到 `main` 或 `develop`，而是在 `feature/*` 上完成；
- `develop` 持续集成功能，准备发布时切 `release/*`；
- `main` 上的每次发布都有 Tag；
- 发布分支和热修复分支必须同时回到 `develop`，避免后续版本丢失修复。

## 在 gift 中启用

启用 Gitflow 前，项目仓库必须已经存在 `develop` 分支（本地或远端均可）。生产分支使用项目已有的 `default_branch`，通常是 `main` 或 `master`。

```bash
# 已有项目
gift project workflow demo gitflow --develop-branch develop

# 登记或克隆时直接启用
gift project add /path/to/repo --name demo --workflow gitflow --develop-branch develop
gift project clone <URL> --name demo --workflow gitflow --develop-branch develop

# 查看
gift project show demo
gift project list --json
```

关闭 Gitflow：

```bash
gift project workflow demo trunk
```

关闭后 `develop_branch` 会被清空；之后 `gift flow` 会拒绝这个项目，普通 `gift worktree add` 不受影响。

清单中的字段：

```toml
[projects.demo]
path = "projects/demo"
ownership = "managed"
remote = "origin"
default_branch = "main"
worktree_root = "worktrees/demo"
workflow = "gitflow"
develop_branch = "develop"
```

- `workflow` 缺省为 `trunk`；
- `develop_branch` 缺省为 `develop`，只在 `workflow = "gitflow"` 时生效；
- 生产分支就是 `default_branch`，不另设字段。

## 创建分支和工作树

```bash
gift flow feature demo login
gift flow release demo 1.2.0
gift flow hotfix demo 1.2.1
```

规则：

| 命令 | 分支 | 起点 |
|---|---|---|
| `gift flow feature <项目> <名称>` | `feature/<名称>` | `develop` |
| `gift flow release <项目> <版本>` | `release/<版本>` | `develop` |
| `gift flow hotfix <项目> <版本>` | `hotfix/<版本>` | 生产分支 |

- 名称可以只写短名，也可以写完整分支名（例如 `feature/login`、`release/1.2.0`、`hotfix/1.2.1`）；
- 起点必须存在；本地不存在但远端存在时，会解析为 `origin/<分支>`；
- 目标分支必须不存在；分支已存在时拒绝，不会覆盖；
- 工作树位置遵循普通规则：`feature/login` → `worktrees/demo/feature~login`；
- `gift flow` 只做创建，不 fetch、不 push、不合并、不打 Tag、不删除分支。

`flow` 的 JSON 输出是 `FlowResult`：

```json
{
  "project": "demo",
  "kind": "feature",
  "branch": "feature/login",
  "base": "develop",
  "worktree": {
    "path": "/home/me/workhub/worktrees/demo/feature~login",
    "branch": "feature/login"
  }
}
```

## 完成流程

下面命令里的 `projects/demo` 是项目主检出，`gift` 的 `--root` 按实际控制目录传入。合并前先确认 `main`/`develop` 是最新的，并处理冲突。

### Feature

```bash
git -C projects/demo switch develop
git -C projects/demo merge --no-ff feature/login
gift worktree remove demo feature/login
git -C projects/demo branch -d feature/login
```

### Release

```bash
git -C projects/demo switch main
git -C projects/demo merge --no-ff release/1.2.0
git -C projects/demo tag -a v1.2.0 -m "release 1.2.0"
git -C projects/demo switch develop
git -C projects/demo merge --no-ff release/1.2.0
gift worktree remove demo release/1.2.0
git -C projects/demo branch -d release/1.2.0
```

### Hotfix

```bash
git -C projects/demo switch main
git -C projects/demo merge --no-ff hotfix/1.2.1
git -C projects/demo tag -a v1.2.1 -m "hotfix 1.2.1"
git -C projects/demo switch develop
git -C projects/demo merge --no-ff hotfix/1.2.1
gift worktree remove demo hotfix/1.2.1
git -C projects/demo branch -d hotfix/1.2.1
```

`gift worktree remove` 只删除干净的工作树，不删除分支；因此分支删除要单独执行。如果工作树不干净，先提交或清理，或显式使用 `--force`（只越过未提交改动检查）。

## 安全边界

- gift 不自动合并、不打 Tag、不删除分支，也不自动 fetch/push；
- `gift flow` 只在已启用 Gitflow 的项目上工作；
- `develop` 缺失时启用 Gitflow 和创建 flow 分支都会失败；
- `feature`/`release` 只从 `develop` 开始，`hotfix` 只从生产分支开始；需要其它起点时使用普通 `gift worktree add --new --from`；
- `gift flow` 不会修改 `main`/`develop` 的提交，只新增分支和工作树；
- 发布/热修复合并后，记得把同一分支合回 `develop`，并删除已合并的工作树和分支。

## gift 仓库自身

gift 源码仓库也使用 Gitflow：`main` 保存发布状态，`develop` 集成开发，功能从 `develop` 切 `feature/*`，发布和热修复分别用 `release/*`、`hotfix/*`。具体贡献流程见 [贡献指南](../CONTRIBUTING.md)。
