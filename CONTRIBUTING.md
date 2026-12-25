# 参与 gift 开发

gift 仓库自身使用 [Gitflow](https://www.atlassian.com/git/tutorials/comparing-workflows/gitflow-workflow) 分支模型。工具侧的 Gitflow 用法见 [docs/gitflow.md](docs/gitflow.md)。

## 分支模型

| 分支 | 用途 |
|---|---|
| `main` | 生产/发布分支；只接受 `release/*` 和 `hotfix/*` 的合并，发布提交打 Tag |
| `develop` | 集成分支；功能开发从这里开始，功能完成后合回这里 |
| `feature/<名称>` | 单个功能或重构；从 `develop` 开始，合回 `develop` |
| `release/<版本>` | 发布准备；从 `develop` 开始，合回 `main` 和 `develop` |
| `hotfix/<版本>` | 生产紧急修复；从 `main` 开始，合回 `main` 和 `develop` |

约束：

- 不直接向 `main` 提交，也不在 `main` 上做日常开发；
- 功能分支不要直接合入 `main`；
- `release/*` 和 `hotfix/*` 合入 `main` 后，必须再合回 `develop`；
- 合并使用 `--no-ff`，保留分支边界；
- 不自动 push、不自动删除远程分支；删除远程分支需要明确确认。

## 开始开发

开始前先读 [项目规则](AGENTS.md) 和 [架构与不变量](docs/architecture.md)；本文只描述仓库自身的 Gitflow 协作流程。

```bash
git switch develop
git pull --ff-only
git switch -c feature/<名称>
```

如果仓库已登记在 gift 且启用了 Gitflow，也可以用工具创建：

```bash
gift flow feature gift <名称>
```

## 本地验证

提交前至少运行：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
bash -n scripts/install.sh scripts/uninstall.sh
```

测试使用真实临时 Git 仓库；不要用 mock 替代 Git 行为。修改 CLI 参数或 JSON 字段时，同步更新 `README.md`、`docs/json-api.md` 和 `CHANGELOG.md`。

## 提交

提交信息使用：

```text
type(scope): 中文标题

正文说明改动、边界和验证结果。
```

常用 `type`：`feat`、`fix`、`docs`、`test`、`refactor`、`chore`、`merge`。不要自动 push。

## 合并功能分支

```bash
git switch develop
git merge --no-ff feature/<名称>
git branch -d feature/<名称>
```

合并后运行验证命令；如果需要清理工作树，先确认工作树干净，再使用 `gift worktree remove`。

## 发布

```bash
git switch develop
git switch -c release/<版本>
# 在 release 分支上修发布问题、更新版本号和 CHANGELOG

git switch main
git merge --no-ff release/<版本>
git tag -a v<版本> -m "release <版本>"

git switch develop
git merge --no-ff release/<版本>
git branch -d release/<版本>
```

发布后确认 `main` 有 Tag、`develop` 已回灌，并且工作树干净。

## 热修复

```bash
git switch main
git switch -c hotfix/<版本>
# 修复并验证

git switch main
git merge --no-ff hotfix/<版本>
git tag -a v<版本> -m "hotfix <版本>"

git switch develop
git merge --no-ff hotfix/<版本>
git branch -d hotfix/<版本>
```

## 文档

- 用户入口：`README.md`
- Gitflow 用法：`docs/gitflow.md`
- 架构与不变量：`docs/architecture.md`
- AI/自动化契约：`docs/ai-integration.md`
- JSON 字段：`docs/json-api.md`
- 变更记录：`CHANGELOG.md`
