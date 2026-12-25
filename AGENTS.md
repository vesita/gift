# gift 仓库约定

- 本仓是独立的 Rust workspace；不要引入外部项目的配置、私有依赖或部署逻辑。
- 分层：`gift-core` 不依赖终端/UI；`gift-cli` 只做参数组装与展示；`gift-tui` 只做终端渲染与事件，所有操作调用 core。
- 控制目录内部状态统一放 `.gift/`（`projects.toml`、`locks/`、`logs/`）；`projects/` 是 managed 仓库，`worktrees/` 是工具工作树。其他根目录内容属于用户，gift 不扫描、不移动、不删除。原型阶段不做旧布局兼容。
- Git 操作一律走系统 `git` 子进程，解析 `--porcelain` / `-z` 输出；不要引入 `git2` / `gix` 作为写入层。
- 清单是意图，Git 是运行态事实；不要为分支、工作树状态维护第二份缓存。
- 默认保守：不自动 fetch/push、不自动合并、不自动删除分支或工作树、不自动清理仓库、不执行项目脚本。破坏性动作必须有显式参数和二次确认（TUI）。
- 删除工作树只允许项目 `worktree_root` 下的路径；脏、合并/变基中、当前目录在其中的工作树拒绝删除。
- 迁移仓库必须保守：拒绝子模块检出、项目路径本身是 linked worktree、锁定/prunable 工作树、合并/变基中；脏主工作树或链接工作树需显式 `--force`；普通链接工作树用 `git worktree move` 移入 `worktree_root`，含子模块的工作树手动移动并同步子模块 `.git`/`core.worktree`，主仓库移动后用 `git worktree repair` 修复元数据；任何一步失败都尝试回滚。
- 用户目录只登记不管理：`gift dir add` 只接受控制目录内、已存在且不与 `.gift/`、`projects/`、`worktrees/`、项目或工作树重叠的目录；`gift dir remove` 只移除登记，不删除目录或内容；不要把用户目录纳入项目/工作树扫描或清理。
- Gitflow 是默认工作流：`workflow` 缺省 `gitflow`，显式 `trunk` 才退出；生产分支是 `default_branch`，集成分支是 `develop_branch`（缺省 `develop`），缺少 `develop` 时自动从远端或生产分支创建；`flow feature/release` 从 `develop` 开始，`flow hotfix` 从生产分支开始；`flow` 只创建分支和工作树，不合并、不 tag、不删除分支；`worktree add --from` 要能解析本地分支、远端分支和可解析的 Tag/提交。
- Gitflow 前缀可按项目配置（缺省 `feature/`、`release/`、`hotfix/`，必须以 `/` 结尾）；`flow inspect` 只读诊断候选集成分支，不自动改配置。
- 工作树路径直接使用分支名并保留 `/` 目录层级（`feat/login` → `worktrees/<项目>/feat/login`）；不要再引入 `~` 转译；分支名与现有工作树路径不能互为前缀；旧路径用 `gift worktree rehome` 迁移，子模块工作树也要同步修复。
- `worktree rehome` 只允许处理 `managed` 工作树，绝不能移动外部工作树。
- 项目组和任务是清单里的逻辑关系，不移动项目或保存 Git 运行态缓存；`task discover` 只读，`task adopt/attach` 只关联 managed 工作树；`task create` 按各项目 Gitflow 前缀创建分支和工作树，失败时回滚本次创建项；`task archive/remove` 不删除工作树或分支。
- `here`/`context`/`jump` 只读，不修改仓库；`worktree ensure` 必须幂等并复用已有 managed 工作树，主检出或外部工作树占用分支时拒绝；`task check` 只报告收尾条件，不自动清理或修复。
- 项目锁使用 `fcntl` 记录锁加进程内登记；不要改回 `flock`，`git` 子进程在 fork/exec 之间会短暂共享锁描述符。
- TUI 不使用 `--force`；删除前必须二次确认；长操作放后台线程，不阻塞事件循环。
- TUI 颜色/图标按终端能力降级：`NO_COLOR`、`COLORTERM`/`TERM`、`GIFT_TUI_ICONS`；默认 ASCII，无颜色时用反显，不依赖 Nerd Font。
- 自举：gift 管理自己的仓库和工作树；`gift self bootstrap` 只登记源码仓库，不移动；`gift self install` 显式执行 `cargo build --release --locked` 并原子替换二进制，不自动 fetch/push。
- 测试使用真实临时 Git 仓库；不要用 mock 替代 Git 行为；Gitflow 测试覆盖 feature/release/hotfix 基点和远端 develop。
- 安装/卸载脚本必须幂等、fail-closed、支持 dry-run；用内容比较和可执行性核对结果，只删除指定二进制，不碰控制目录；不要默认 `sudo`。
- 提交信息：`type(scope): 中文标题`，空行后写正文；不要自动 push。

## 仓库自身的 Gitflow

- `main` 是生产分支，只接受 `release/*`、`hotfix/*` 合并并打 Tag；不要直接向 `main` 提交；
- `develop` 是集成分支；功能从 `develop` 切 `feature/*`，完成后 `git merge --no-ff` 回 `develop`；
- `release/*` 从 `develop` 开始，合回 `main` 和 `develop`；`hotfix/*` 从 `main` 开始，合回 `main` 和 `develop`；
- 合并使用 `--no-ff`；合并后删除已合并的本地功能/发布/热修复分支；
- 不自动 push，不自动删除远程分支；
- 具体步骤见 `CONTRIBUTING.md`，工具侧用法见 `docs/gitflow.md`。

## 验证

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
bash -n scripts/install.sh scripts/uninstall.sh
```

## 文档

- 用户入口是 `README.md`；架构与不变量在 `docs/architecture.md`；AI/自动化契约在 `docs/ai-integration.md`；JSON 字段在 `docs/json-api.md`。
- Gitflow 用法在 `docs/gitflow.md`；仓库自身贡献流程在 `CONTRIBUTING.md`。
- 修改 CLI 参数或 JSON 字段时，同步更新 `docs/json-api.md`、`README.md` 和 `CHANGELOG.md`。
- JSON 输出统一使用 `{"schema_version": 1, "data": ...}`；破坏性结构变化递增 `schema_version`，新增可选字段保持版本并允许调用方忽略未知字段。

## 自动化 / AI 集成

- 机器可读输出使用 `--json`；成功时 stdout 只放结果，诊断和错误放 stderr。
- 自动化调用应显式传 `--root`，不要依赖当前目录发现控制目录。
- 默认只读；`--force` 只在用户明确授权时使用，不能由自动化自行升级。
- 新增命令尽量提供 `--json` 并保持非交互；删除类操作优先提供 `--dry-run`。
- 不自动 fetch/push、合并、删除分支或执行项目脚本；这些边界不能为了“方便集成”而放宽。
