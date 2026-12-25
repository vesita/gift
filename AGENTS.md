# gift 项目规则

## 项目定位

gift 是本地优先的多仓库 Git 工作树管理器：用一个控制目录登记多个 Git 仓库，管理项目、工作树、Gitflow 分支和跨仓库任务。

- 核心对象：项目（project）、工作树（worktree）、项目组（group）、任务（task）和用户目录（directory）。
- 核心能力：项目登记/迁移/克隆、工作树生命周期、默认 Gitflow、项目级分支前缀、工作树路径修复、项目组与跨仓库任务、上下文查询和收尾检查。
- 交付形态：`gift` CLI、`gift-tui` 终端界面，以及稳定的 `--json` 机器接口。
- 明确不做：不自动 fetch/push、不自动合并或打 Tag、不自动删除分支或清理仓库、不执行项目脚本，也不替代代码托管、编辑器或 CI。
- 本仓是独立 Rust workspace；不要引入外部项目的配置、私有依赖或部署逻辑。

## 仓库结构

| 路径 | 职责 |
|---|---|
| `crates/gift-core` | 清单、项目/工作树/任务模型、Git 子进程、锁、迁移、状态和错误；不依赖终端或 UI |
| `crates/gift-cli` | 参数解析、命令分派和文本/JSON 展示；业务语义全部调用 core |
| `crates/gift-tui` | 终端渲染和事件循环；所有操作调用 core |
| `docs/` | 架构、Gitflow、JSON API、AI 集成和文档索引 |
| `scripts/` | 幂等安装与卸载脚本 |
| `AGENTS.md` | 本文件：开发和修改 gift 时必须遵守的项目规则 |

## 开发流程

1. 先读 `README.md`、`docs/architecture.md`、`docs/json-api.md` 和 `docs/ai-integration.md`；涉及 Gitflow 时再读 `docs/gitflow.md`，发布流程读 `CONTRIBUTING.md`。
2. 从 `develop` 切 `feature/*` 开发；功能完成后用 `git merge --no-ff` 合回 `develop`，不直接向 `main` 提交。
3. 修改后运行完整验证；不要把格式、lint 或测试失败留给后续。
4. 提交信息使用 `type(scope): 中文标题`，空行后写正文，说明改动边界和验证结果。
5. 不自动 push；远程分支删除需要明确确认。

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
bash -n scripts/install.sh scripts/uninstall.sh
```

## 核心不变量

### 清单是意图，Git 是事实

- `.gift/projects.toml` 只保存项目、用户目录、项目组和任务的登记与配置；项目组和任务不移动仓库，也不保存工作树运行态缓存。
- 分支、工作树、脏状态、ahead/behind、进行中操作和子模块状态都从 Git 读取；不要维护第二份状态缓存。
- 控制目录内部状态统一放在 `.gift/`；`projects/` 是 managed 项目主检出，`worktrees/` 是工具管理工作树。
- 其他根目录内容属于用户：gift 不扫描、不移动、不删除；`gift dir` 只登记用户目录，不管理其内容。

### Git 与文件系统

- Git 操作一律走系统 `git` 子进程，解析 `--porcelain` / `-z` 输出；不要引入 `git2` / `gix` 作为写入层。
- 子进程清理 `GIT_DIR`、`GIT_WORK_TREE`、`GIT_COMMON_DIR`、`GIT_INDEX_FILE` 等环境变量，避免调用方环境重定向。
- 当前按 UTF-8 解析 Git 输出；非 UTF-8 路径直接报错。
- 当前面向 Unix（Linux/macOS），锁和路径处理依赖 POSIX；Windows 需要先移植锁实现。

### 工作树边界

- 工具管理工作树必须同时满足：不是主检出、不是 bare、路径位于项目的 `worktree_root` 下。
- `worktree remove` 只删除 managed 工作树；脏、合并/变基/拣选/回退/bisect 中、当前目录在其中或外部工作树都拒绝。`--force` 只能越过未提交改动检查。
- 工作树路径直接使用分支名并保留 `/` 目录层级：`feat/login` → `worktrees/<项目>/feat/login`；不要重新引入 `~` 转译。
- 分支名与现有工作树路径不能互为前缀；目标路径已存在或重叠时拒绝创建。
- `worktree rehome` 只迁移 managed 工作树；含子模块时同步修复 `.git`/`gitdir`/`core.worktree`，失败时尝试移回。
- `worktree ensure` 必须幂等：复用已有 managed 工作树；分支存在但工作树缺失时补齐；主检出或外部工作树占用分支时拒绝。

### 迁移、克隆与用户目录

- `project migrate` 拒绝子模块检出、项目路径本身是 linked worktree、锁定/prunable 工作树和进行中的操作；脏工作树需要显式 `--force`。
- 普通链接工作树用 `git worktree move`；含子模块的链接工作树手动移动并同步元数据；主仓库移动后用 `git worktree repair` 修复，失败时回滚。
- `project clone` 先克隆到控制目录内的临时目录，校验后再移动；失败不留下半成品。
- 用户目录只登记不管理；登记要求目录已存在、位于控制目录内且不与保留目录、项目或工作树重叠。

### Gitflow 与分支策略

- `workflow` 缺省为 `gitflow`，显式 `trunk` 才退出；生产分支是 `default_branch`，集成分支是 `develop_branch`（缺省 `develop`）。
- 缺少 `develop` 时优先跟踪远端 `develop`，否则从生产分支创建；`project add/clone/workflow` 和 `flow` 都会补齐。
- `flow feature/release` 从 `develop` 开始，`flow hotfix` 从生产分支开始；`flow` 只创建分支和工作树，不合并、不 tag、不删除分支。
- 前缀按项目配置，缺省 `feature/`、`release/`、`hotfix/`，必须以 `/` 结尾；`flow inspect` 只读诊断基点，发现候选 `dev`/`develop`/`development` 领先时只提示，不自动改配置。
- `worktree add --from` 要能解析本地分支、远端分支和可解析的 Tag/提交。

### 项目组、任务与自动化

- 项目组和任务是清单中的逻辑关系；`task discover` 只读发现至少两个 managed 工作树共享同名分支的候选。
- `task adopt/attach` 只关联已有 managed 工作树；`task create` 按各项目 Gitflow 前缀创建分支和工作树，任一项目失败时回滚本次创建项。
- `task archive/remove` 只修改任务登记，不删除工作树、分支或项目；被项目组或任务引用的项目不能直接移除登记。
- `task check` 只读检查存在性、managed 归属、脏状态、冲突和进行中操作；未通过时退出码为 `1`，不自动清理或修复。
- `here`/`context`/`jump` 只读，不修改仓库；`context` 不扫描全量脏状态。

### 锁与并发

- 项目锁使用 `fcntl` 记录锁加进程内登记；不要改回 `flock`，`git` 子进程在 fork/exec 之间会短暂共享锁描述符。
- 锁顺序固定为 `root` 锁 → `project` 锁；工作树操作拿到 project 锁后重新读取清单，避免为已移除项目继续创建。

### CLI、JSON 与 TUI

- `--json` 输出统一为 `{"schema_version": 1, "data": ...}`；成功时 stdout 只放结果，诊断和错误放 stderr；退出码 `0/1/2` 分别表示成功、运行时错误、参数错误。
- 自动化调用应显式传 `--root`，不要依赖当前目录发现控制目录；默认只读，`--force` 只在用户明确授权时使用。
- 新增命令尽量提供 `--json` 并保持非交互；删除类操作优先提供 `--dry-run`。
- TUI 不使用 `--force`；删除前二次确认；长操作放后台线程，不阻塞事件循环。
- TUI 按终端能力降级颜色和图标：尊重 `NO_COLOR`、`COLORTERM`/`TERM`、`GIFT_TUI_ICONS`；默认 ASCII，无颜色时用反显，不依赖 Nerd Font。

### 自举、安装与发布

- `gift self bootstrap` 只登记源码仓库，不移动；`gift self install` 显式执行 `cargo build --release --locked` 并原子替换二进制，不自动 fetch/push。
- 安装/卸载脚本必须幂等、fail-closed、支持 dry-run；用内容比较和可执行性核对结果，只删除指定二进制，不碰控制目录，不默认 `sudo`。
- `main` 只接受 `release/*`、`hotfix/*` 合并并打 Tag；`release/*` 合回 `main` 和 `develop`，`hotfix/*` 从 `main` 开始并回灌 `develop`。
- 合并使用 `--no-ff`；合并后删除已合并的本地功能/发布/热修复分支；不自动 push，不自动删除远程分支。

## 测试与验收

- 测试使用真实临时 Git 仓库，不使用 mock 替代 Git 行为。
- 覆盖 adopt/clone/migrate、含链接工作树和嵌套子模块的迁移、用户目录、Gitflow 与远端 develop、工作树路径/rehome、任务与项目组、ensure/check、脏工作树和外部工作树边界、锁、JSON 输出。
- 修改 CLI 参数或 JSON 字段时，同步更新 `docs/json-api.md`、`README.md` 和 `CHANGELOG.md`。
- 破坏性 JSON 结构变化递增 `schema_version`；新增可选字段保持版本并允许调用方忽略未知字段。

## 文档地图

- 用户入口：[README.md](README.md)
- 架构与不变量：[docs/architecture.md](docs/architecture.md)
- Gitflow 用法：[docs/gitflow.md](docs/gitflow.md)
- AI/自动化契约：[docs/ai-integration.md](docs/ai-integration.md)
- JSON 字段：[docs/json-api.md](docs/json-api.md)
- 贡献流程：[CONTRIBUTING.md](CONTRIBUTING.md)
- 变更记录：[CHANGELOG.md](CHANGELOG.md)

文档保持单一归属：行为细节写在对应文档，其他位置链接或一句指路，不重复抄写规则。用户可见行为变化时，优先检查 README、JSON API 和 AI 集成三处是否同步。
