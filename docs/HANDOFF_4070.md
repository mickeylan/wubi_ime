# 牧龙五笔交接与 4070 测试指南

更新时间：2026-12-19（Asia/Singapore）

本文件用于把工作区交接回 RTX 4070 机器继续开发与真机测试。它记录当前代码基线、已验证范围、未完成工作与阻塞项。路线图 checkbox 继续保持未勾选；合成测试、构建成功和安装包校验都不等于真机验收。

## 1. 当前基线

- 分支：`main`
- 远端：`git@github.com:mickeylan/wubi_ime.git`
- 当前提交基线：`3777a3f59e88fa8fe8928f2381e7bdc452a7024c`（`Add lexicon service query protocol, TSF integration and release benchmark`，已推送至 `origin/main`）；1a/1b/1c 已包含在该提交中。
- 1a 每用户词库服务包含 `crates/wubi-lexd`、TSF 批量服务查询与本地回退、安装/卸载脚本和 [`docs/LEXICON_SERVICE_PLAN.md`](LEXICON_SERVICE_PLAN.md)。`.rscode/` 已加入 `.gitignore` 保持忽略、不提交。
- **阶段 2 已实现于未提交工作区**（五笔紧凑精确查询/拼音首字母、核心窗口查询与 hint 缓存、单/双字母 top-N、服务 refresh 查询缓存、release 基准 p95 门槛）。已完成离线测试与 `scripts/bench-lexd.ps1 -NoBuild -Iterations 20 -Hosts 4` 强制基准（exit 0）；尚未提交/推送、未重新安装或重建安装包；真实 TSF 宿主/桌面性能未验收。
- **阶段 3 已实现于未提交工作区**（候选窗字体/字号/主题/横竖布局/展开方式/IPA 独立开关 Config/设置页接入；DPI 字体缩放与布局 reflow）。已完成离线合成测试、release 构建与 smoke（激活检查 SKIP），**高 DPI/多屏/多宿主真机验收未完成**；不得把合成测试当作真机验收。
- 阶段 2+3 当前工作区尚未提交、推送；安装目录 `C:\Program Files\WubiIME` 仍对应阶段 1 本机构建（运行中旧服务 pid 298900），本阶段未安装新二进制、未修改注册表/启动项、未重建/发布 GPU 包。
- 当前工作区已验证测试：

```powershell
cargo test --workspace --offline -- --test-threads=1
```

阶段 2+3 当前工作区结果：`685 passed, 0 failed, 1 ignored`（`wubi-ai` 210 + 1 忽略、`wubi-ime-core` 65 + 2、`wubi-lex` 131 + 3 + 1、`wubi-lexd` 25、`wubi-settings` 72 + 3 + 8、`wubi-tsf` 110；阶段 1a 提交 `66a1ab5` 基线为 `663 passed, 0 failed, 1 ignored`；新增 1a 测试覆盖：协议帧往返、坏 magic/版本/截断/非法 UTF-8、帧/字段/数量上限、命名管道 owner 校验、Hello/Ping 不加载词库而 Batch 懒加载、服务端批量数据与内置 `EnglishLexicon` 一致、坏请求不停止服务、版本不匹配错误、客户端缺失服务快速失败/超时/版本不匹配、`ensure_started` 缺失二进制安全返回、TSF 批量注解与本地回退一致及 `.mldict` 覆盖保留。其余既有覆盖：英语嵌入数据、前缀补全、候选标记与双语释义；内置中文→英文精确反查、词频排序、大小写/词性/IPA；英文/中文候选在所有样式显示内置 IPA 与释义、`.mldict` 覆盖、关闭开关隐藏；无 `.mldict` 时 Ctrl/点击译词只提交显示的首词；三层优先级/启停回退、配置与路径往返、冲突来源、管理目标操作隔离、权限/磁盘满/版本/许可证错误引导、个人词典删除备份与冲突保护、复习列表过滤/收藏/手动掌握、应用排除规范化、TSF 排除和非文本控件 IME 约束、选中详情条位置与选中项切换、候选格宽度不随英文变化、占位提示与真实英文槽命中、长 CC-CEDICT 释义省略、展开与窄屏边界及 96/144/192 DPI 测量、后台用户码表发布与坏更新保留旧快照、混输加载失败可重试、联想索引非同步构建、替换过期结果与关闭释放、反查索引空表与 512 条探测/碰撞回归。以上均为离线合成测试，不是真机验收。另执行 `cargo build --release -p wubi-tsf -p wubi-lexd --offline` 成功；`wubi_tsf.dll` 为 6,626,304 字节，`wubi-lexd.exe` 为 6,114,816 字节；`scripts/smoke.ps1 -DllPath target/release/wubi_tsf.dll` 输出 `SMOKE TEST PASSED`（激活检查仍因 `AdviseKeyEventSink` 返回 `0x80070057` 为 SKIP）；release 服务临时冒烟为 `ping=0 alive=True`（该次临时启动未安装/未写注册表）；随后执行 `cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai -p wubi-lexd --offline` 成功，并完成下面的安装包及本机验收。release 临时基准（程序已删除）测得首次 `EnglishLexicon::builtin()` 约 208 ms，首次内置反查懒构建索引约 71 ms，之后 1,000 次反查约 129 µs。

1a 基础包已重新构建并在本机完成覆盖安装、服务握手/批量查询、按需启动、卸载和重新安装验收：

```text
target\nsis\out\mulong-wubi-0.1.0-setup.exe
5,644,667 字节
SHA-256: 04936b6147b9d759b18a62b4732d572c427e1c8798f24748e443022dedeeec44
```

GPU 包本轮未重建，仍为 1a 之前基线（不包含 `wubi-lexd.exe` 相关校验；安装到新基础包后需单独重建确认）：

```text
target\nsis\out\mulong-wubi-gpu-0.1.0-setup.exe
488,007,444 字节
SHA-256: 7d099385cbdd604ed64994c5a80aee54bd26f1d61f5cca20e7399dc26af91038
```

#### 1a 本机验收记录（2026-12-18，管理员本机）

- 覆盖安装：在已有旧版 0.1.0 安装（`C:\Program Files\WubiIME`）上静默运行新基础包，退出码 0；`wubi-lexd.exe` 与 `wubi_tsf.dll` 安装后 SHA-256 分别匹配 release 产物（`464901dd...`、`4341650d...`）；安装前 `wubi.yaml` 哈希保持为 `3c4254d2...`；`HKCU\...\Run\WubiIME.Lex` 写入 `"C:\Program Files\WubiIME\wubi-lexd.exe"`；安装器启动的服务进程路径为安装目录。
- 服务与协议：安装后的 `wubi-lexd.exe --ping` 退出码 0；对安装中的服务直接发送原始 Batch 帧（英文 `computer`、中文 `电脑`，limit 1），返回 `kind=0x83`，同时包含 `/k.../` 音标、`n. 电脑` 和反向命中 `computer`/`n.`/音标；`scripts/smoke.ps1 -DllPath "C:\Program Files\WubiIME\wubi_tsf.dll"` 输出 `SMOKE TEST PASSED`（激活检查仍因 `AdviseKeyEventSink` 为 SKIP）。
- 停止与按需启动：停止安装目录的服务进程后 `--ping` 退出码 1；临时 Rust 客户端调用 `ensure_started("C:\Program Files\WubiIME")` 返回 true（29 ms），安装目录服务在 131 ms 内响应 ping，随后已删除临时客户端文件。
- 卸载与重装：静默运行 `uninstall.exe` 退出码 0；`wubi-lexd.exe`/`wubi_tsf.dll` 已删除，服务进程为 0，`WubiIME.Lex` Run 值移除，`HKLM\...\Uninstall\WubiIME` 移除，`%APPDATA%\WubiIME` 保留；目录因旧版历史 `wubi_tsf.dll.old-*` 被运行中的宿主锁定而未能完全删除（访问被拒绝，属于既有旧备份残留）。随后静默重新安装新基础包退出码 0，服务、Run 值、卸载项、文件和 `wubi.yaml` 均恢复，重新验证 `--ping` 与原始 Batch 通过。
- 未验收：真实桌面 TSF 宿主激活后逐键输入、双语候选显示/提交、关闭服务后的 TSF 按键线程回退行为（仅由单元测试覆盖），以及 GPU 包和多账号/提权边界；基础包未签名。

#### 1b 当前工作区改动（未提交、未发布；本地构建/安装/服务管道已验证，真实桌面待验收）

- `wubi-ime-core`：新增 `QueryBackend`/`QueryRequest`/`QueryCandidate`/`QueryPage`/`QueryProbe`/`QueryEnglishConfig`；`Session` 支持服务端有界查询/分页/probe 与失败本地回退；`EnglishRuntime` 支持按需懒加载/释放，远端成功后释放本地英文解析数据，失败时懒加载本地回退。
- `wubi-lexd`：协议 `VERSION=2`，新增 `QueryConfigure/QueryRefresh/QueryProbe/Associate/QueryClose` 与响应、`CAP_QUERY`/`CAP_ASSOCIATION`/`SessionUnknown` 及边界校验；服务新增 `LexiconEngine`（按需加载基础 `Lexicon`/用户码表/`Mix`/`AssociationIndex`，每秒轮询用户码表递增 generation）；`Service` 管理最多 64 个查询会话、600 秒空闲淘汰；服务不记录输入。
- `wubi-tsf`：新增 `service_query::ServiceBackend`，每宿主 session，配置/learning/personal 变化自动 `QueryConfigure`，`SessionUnknown` 自动重配并重试一次，失败打开 1 秒熔断并回退本地；`Activate` 不再无条件 `warm_mix`，服务健康且配置允许时释放本地 `Mix`，服务失败时按需后台 `warm_mix` 并恢复本地联想索引；`lexicon.rs` 新增 `release_mix()`/`suppress_mix`；关闭拼音混输/联想配置时释放 `Mix`。
- 离线验证：`cargo test --workspace --offline -- --test-threads=1` 为 **673 passed, 0 failed, 1 ignored**（`wubi-lexd` 24、`wubi-tsf` 104、`wubi-ime-core` 62+2、`wubi-lex` 130+3+1、`wubi-settings` 71+3+8，其余既有测试通过）。这是合成测试结果，不是真机验收。
- 本地构建与安装包：`cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai -p wubi-lexd --offline` 成功（`wubi_tsf.dll` 6,648,832 字节 SHA-256 `13bd5c67b8d6b6efdf302aa44cbc55af0b7b1010ce09953b7b9878660d41fd52`，`wubi-lexd.exe` 6,308,352 字节 SHA-256 `427bfa94dcf96ea1b60a589b5354c0bef7dc5828ac1654fddbceae2246e0fa66`）；`scripts/smoke.ps1 -DllPath target/release/wubi_tsf.dll` 输出 `SMOKE TEST PASSED`（激活检查仍因 `AdviseKeyEventSink` 为 SKIP）；基础包 `target/nsis/out/mulong-wubi-0.1.0-setup.exe` 为 5,729,449 字节 SHA-256 `f435fa867ee1e5590a1a834822a34fbd78782b3eef5f1b6926e6566e29454c33`（GPU 包未重建）。
- 1b 本机基础包验收（2026-12-18，管理员本机；未提交/未推送）：覆盖安装退出码 0，安装目录 `wubi-lexd.exe`/`wubi_tsf.dll` 哈希匹配 release，`wubi.yaml` 哈希 `3c4254d206364fc78e613a0d4afdf23d251899bfaae47dbf9030c3c61c1ad57c` 保留，`HKCU\...\Run\WubiIME.Lex` 写入 `"C:\Program Files\WubiIME\wubi-lexd.exe"`，服务进程路径为安装目录且 `--ping` 退出 0。
- 1b 真实管道验收：对安装服务发送原始 v2 帧，`Hello` 返回 version=2/capabilities=0xF，`Ping` 成功；`QueryConfigure` 返回 generation=1；`QueryRefresh` 的 `y`（total 71777）与 `sh`（total 30108，首候选“相”）分页、`QueryProbe`（`sh` pinyin_prefix=1）均通过；`Associate` 对 `中国` 返回 8 条联想；保存 personal `computer` 后 `QueryRefresh` `com` 返回英文候选（`com`/`computer`/`come`/`company` 等）；`QueryClose` 后刷新返回 `Error(SessionUnknown=5)`。停止服务后 `--ping` 退出 1，安装目录 `ensure_started` 返回 true（26 ms），服务恢复 ping 且 v2 管道复测通过。
- 卸载与重装：静默运行 `uninstall.exe /S` 退出码 0，服务进程、`wubi-lexd.exe`/`wubi_tsf.dll`、`WubiIME.Lex` Run 值和 `HKLM\...\Uninstall\WubiIME` 清理，`%APPDATA%\WubiIME` 保留；目录因历史 `wubi_tsf.dll.old-*` 残留未完全删除。静默重装基础包退出码 0，服务、Run 值、卸载项、文件与 `wubi.yaml` 恢复，`--ping` 与 v2 管道复测通过。
- 尚未验收：真实桌面 TSF 宿主逐键五笔/拼音/联想、双语候选显示与提交、服务停止/升级/崩溃时的实际按键回退与恢复（仅由单元测试覆盖），以及 GPU 包和多账号/提权边界；TSF 激活 smoke 仍为 SKIP。
- 已知 1b 限制：`QueryConfigure` 单帧 64 KiB 同时承载 learning（上限 48 KiB）和 personal words（最多 10,000 词），组合超限会 `TooLarge` 并回退本地（未实现分块）；服务端每会话各自持有 personal `EnglishLexicon`，多宿主大词表会增加服务内存；活动组合期间服务失败时本地 `Mix` 异步 `warm_mix`，拼音混输可能要到下一次组合恢复；服务联想返回上限被钳制到 16；TSF 仍保留基础 YAML `Lexicon` 与进程级英文 `OnceLock` 本地回退数据，未彻底卸载。

#### 1c release 基准与内存/延迟实测（工作区新增基准，未提交、未发布；仅离线代理测量）

- 命令：`powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/bench-lexd.ps1 -NoBuild -Iterations 20 -Hosts 4`（exit 0；日志 `target/bench-lexd-1c.log`，忽略产物；`crates/wubi-lexd/examples/bench.rs` 为 release 基准示例，不进入安装包）。`cargo build --release -p wubi-lexd --example bench --offline` exit 0 且无警告。
- 本地加载/数据：yaml 264.16 ms（534,113 条）、pinyin 824.44 ms（528,262 词）、reverse 128.21 ms（529,883 码）、english 154.52 ms（94,578 词）、association 540.58 ms（692,583 项）。服务冷启动首个 `QueryConfigure` 1,462.12 ms，首次 `Associate` 553.86 ms；预热后 configure 589 µs、associate 645 µs。
- 延迟（P50 / P95；本地 vs 安装服务管道 probe+refresh）：`y` 首键 22.11/24.81 ms vs 38.16/40.69 ms（pipe refresh 37.64/40.06 ms、probe 0.58/0.71 ms）；本地 `y` 翻页 5/6 µs vs pipe 10.65/11.89 ms；`shanghai` 序列 33.02/35.42 ms vs 90.99/96.94 ms、逐键 0.77/20.63 ms vs 9.13/34.96 ms、退格 0.72/20.78 ms vs 9.45/34.54 ms。另一轮基线 pipe `y` 首键 p95 曾达 45–50.4 ms、max 76.28 ms，接近/偶超 50 ms 超时预算。
- 私有内存（`PrivateMemorySize64`，4 进程平均）：本地完整宿主 250.3 MiB（总计 1,001.2 MiB）vs 服务模式宿主 18.7 MiB（总计 74.7 MiB）；服务进程空闲 0.9 MiB、配置后 182.5 MiB、加载联想后 250.3 MiB（日志 pid 300460 private 250.2 MiB / working 220.1 MiB）。4 宿主服务模式合计 325.0 MiB，约较本地 1,001.2 MiB 降低 67.5%；单宿主 269.0 MiB 多于本地 250.3 MiB。以上为库级 release 代理测量，不是真实 TSF DLL 宿主或真机验收。
- 结论：1c 不引入紧凑二进制缓存/mmap/共享内存；阶段 2 优先做候选/注解缓存、首键 top-N 与延迟分页，解决服务路径 36 候选 hint 与每 buffer 重建导致的约 38 ms 首键和约 10.7 ms 翻页开销；如后续仍需降低每宿主基础 YAML 18.7 MiB 重复/1.37 s 冷加载，再在 2.6 约束下提供可重建派生缓存及 CLI/设置页导出/重建/校验入口。
- 回归验证：`cargo test --workspace --offline -- --test-threads=1` exit 0，**673 passed, 0 failed, 1 ignored**（24 个 `test result: ok` 程序；新增 example 也随工作区编译）；`git diff --check` exit 0（未跟踪的 `examples/bench.rs`、`scripts/bench-lexd.ps1` 由实际 release 构建/脚本运行验证）。

### 工作区代码结构（1a/1b/1c 相关）

- `crates/wubi-lexd/src/{lib,protocol,client,server,win,main}.rs`
  - 每用户命名管道 `\\.\pipe\WubiIME.Lex.<SID>`；私有 SDDL、owner 校验、远程客户端拒绝、版本握手、`Ping`、批量英文/中文反查、帧与字段上限、短超时客户端、后台 `ensure_started`；服务懒加载内置英文词库且不记录输入。
  - 1b 工作区新增协议 v2 查询（`QueryConfigure/QueryRefresh/QueryProbe/Associate/QueryClose`）、`LexiconEngine` 懒加载/用户码表 generation 轮询、有界分页与查询会话淘汰；`ServiceBackend` 由 TSF 接入（未提交）。
- `crates/wubi-tsf/src/glossary.rs`、`engine.rs`、`lexicon.rs`、`state.rs`、`service_query.rs`
  - 英文/中文反查注解改为一次批量服务查询，失败回退本地嵌入词库；Ctrl/点击译词同样服务优先、本地回退；`Activate` 后台确保服务启动且不阻塞按键线程。
  - 1b 工作区新增 `service_query.rs`，把五笔/拼音/联想查询/分页/probe 路由到服务并保留本地回退；`lexicon.rs` 增加按配置释放本地 `Mix` 与后台 worker 抑制机制（未提交）。
- `docs/LEXICON_SERVICE_PLAN.md`
  - 记录当前问题、每用户服务架构、管道/协议/安全边界、1a/1b/1c/2/3 阶段与验收标准。
- `install/nsis/{identity,base-payload,mulong-wubi}.nsh`、`install/nsis/build-installer.ps1`、`install/{install,uninstall}.ps1`
  - `wubi-lexd.exe` 加入 base payload、构建清单、复制/停止/启动/卸载和 `HKCU\...\Run\WubiIME.Lex`；基础包已重建并完成本机验收，GPU 包未重建。
- `crates/wubi-lex/src/mldict.rs`、`mldict_store.rs`、`mldict_layered.rs`、`mldict_import.rs`
  - `.mldict` v1、TSV/CSV/TXT/Rime/CC-CEDICT 解析、只读映射三层、原子更新/备份/恢复、后台导入和取消。
- `crates/wubi-lex/src/learning.rs`
  - 本地学习记录、TSV 导出、收藏/掌握状态、`.bak` 恢复、20,000 词上限。
- `crates/wubi-tsf/src/glossary.rs`、`learn_sink.rs`、`engine.rs`、`settings_store.rs`、`state.rs`、`lexicon.rs`
  - 双语释义查询与显示模式、Ctrl+数字/Ctrl+Shift+数字选择译词、点击译词、默认关闭的学习记录异步写入；后台词表/混输快照 worker、异步联想索引与候选池查询热路径优化（已包含于当前 HEAD）。
- `crates/wubi-settings/src/main.rs`
  - 外观页双语开关/路径/模式/选择方式；新增“语言学习”页和“词典管理”页。
- `crates/wubi-cli/src/main.rs` 与 `crates/wubi-cli/tests/*`
  - `wubi mldict build/import/verify/query/layered-query/export/inspect/restore`
  - `wubi learning --store PATH record/list/favorite/master/export/clear/stats`
- `docs/MLDICT.md`：词典格式、CC-CEDICT 离线转换与许可说明。
- `docs/BILINGUAL_ROADMAP.md`：P0–P11 路线图与已完成增量记录。

#### 阶段 2+3 工作区记录（未提交、未发布；未做真机验收）

- 阶段 2 热路径：`wubi-lex` 新增 `PinyinLexicon::entry_initials` 与 `Lexicon::lookup_exact_compact`；`wubi-ime-core` 的 `Session` 增加窗口查询/total 精确计算/union 与 WubiFirst 去重优先、按 buffer/mix/settings 失效的 hint 缓存、单/双字母 top-N（仅 `WubiFirst + dedup + active mix + 空学习计数 + ASCII buffer<=2 + English mode!=2`，其他回退 full build）和 `window_query_matches_full_query_without_counts` 及真实数据 `y`/`sh` parity 测试；`wubi-lexd` refresh 按 cache key 缓存查询元数据与内部窗口 72（`MAX_QUERY_WINDOW*2`），请求超出已构建前缀时补全 full pool；`bench.rs`/`bench-lexd.ps1` 默认 `--enforce` p95 门槛。
- 阶段 2 release 基准（阶段 3 外观改动前执行；本机离线/临时服务测量，非真机验收）：`scripts/bench-lexd.ps1 -NoBuild -Iterations 20 -Hosts 4` exit 0。关键 p50/p95：本地 `y` 首键 22.45/28.59 ms、refresh 110/125 µs、cached 4/6 µs、翻页 5/11 µs、`shanghai` 序列 33.51/41.63 ms、退格 0.738/20.28 ms；管道 `y` 首键（probe+refresh）19.27/20.73 ms、refresh-only 18.72/20.18 ms、翻页 566/752 µs、`shanghai` 序列 43.06/45.52 ms、退格 1.68/20.14 ms、批量注解 589/668 µs；对比 1c 管道 `y` 首键 p95 40.69→20.73 ms、翻页 11.89→0.752 ms、`shanghai` 序列 96.94→45.52 ms。基准临时启动/恢复服务后已还原安装目录旧服务，未修改安装目录/注册表。
- 阶段 3 代码：`wubi-ime-core::config` 新增 `CandidateFont`/`CandidateFontSize`/`SettingsTheme`/`CandidateLayout`/`CandidateExpandLayout`/`CandidateShowIpa` DWORD 与范围校验/往返；`wubi-tsf::candidate_window` 支持配置字体族、逻辑字号（按 DPI 缩放，字号 0 保留原启发式）、水平和垂直布局、网格或单列展开、可见弹窗即时 reflow，默认保持原像素布局；`glossary`/`engine`/`state` 支持 IPA 独立开关（仅移除音标字段，其余释义/截断/批注/服务路径不变）；`wubi-settings` 外观页新增字体、字号、主题、布局、展开方式、IPA 控件及保存/恢复/主题同步，新增合成测试。
- 阶段 3 验证：定向 `wubi-ime-core config` 14、`wubi-tsf glossary` 21、`wubi-tsf candidate_window` 19、`wubi-tsf` 110、`wubi-settings` 72+3+8 均通过（另加 `local_hint_cache_is_reused_and_invalidated_by_mix_and_settings`、`popup_theme_registry_name_matches_core_config` 与 `query_cache_reuses_pages_and_invalidates_on_buffer_or_staged_change`）；启动 release `wubi-settings.exe` 并用 Win32 枚举主窗口子控件，确认新控件 ID 256–261 已创建（仅存在性检查，非视觉/真机验收）；`cargo test --workspace --offline -- --test-threads=1` exit 0，**685 passed, 0 failed, 1 ignored**（日志 `target/test-stage3.log`，忽略产物）；`cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai -p wubi-lexd --offline` exit 0；`scripts/smoke.ps1 -DllPath target/release/wubi_tsf.dll` 输出 `SMOKE TEST PASSED`（`AdviseKeyEventSink` 激活检查仍 `0x80070057` SKIP）；`git diff --check` exit 0。
- 真机验收缺口：当前环境仅 1 个可见 screen（`\\.\DISPLAY1` primary 2048×1152；适配器含 OrayIddDriver/GameViewer 虚拟显示与 NVIDIA GeForce GTX 960），TSF 激活 smoke 为 SKIP，未能进行真实 100/125/150/200% DPI、多屏/负坐标/任务栏边缘、浅/深/系统主题、字体/字号/横竖排/展开/IPA 开关与多宿主（记事本/浏览器/编辑器/微信/游戏聊天）交互验收；阶段 3 路线图保持未勾选，需在真实交互桌面按计划记录环境、步骤、预期、实际、结论。

## 2. 已实现但仍需真机确认的部分

### P2 词典工具

- 可离线读取用户自行提供的本地 CC-CEDICT 文本（`--format cedict`）；不联网、不自动填许可证、不伪造词性/音标/例句/五笔码。
- 支持 TSV、CSV、TXT、Rime 显式子集和 `.mldict` 导入导出；格式错误包含行号，防覆盖、坏哈希和截断。
- 已按项目所有者授权（仅限英语）嵌入 `qingjian-dicts` 的英语词表 94,568 条、中文释义 44,924 条、IPA 117,470 条（另 10 个原手选技术词）；来源/哈希/独立许可见 `licenses/qingjian-dicts-NOTICE.txt`。该数据为词表/词频、LLM 生成释义和规则转换音标，未人工校订，未完成 P2 的 1,000/1 万/5 万/20 万+ 四级验收、音标难度分级、个人覆盖统计和许可质量台账，P2 仍全部未勾选；也未经真实 CC-CEDICT 文件验证。

### P3 双语候选

- 默认关闭的 `BiGlossEnable`、可选本机 `BiGlossPath`、四种显示样式（简洁/标准/详细/编码学习）已实现并有合成测试。
- 开启双语释义后，英文候选在所有显示模式下显示内置 `IPA · 中文释义`；中文候选在 `.mldict` 未命中时按 `glossary-zh.tsv` 派生的中文→英文精确反查显示 `词性. English · IPA`，缺项跳过并受样式字符上限截断，`.mldict` 命中的词条仍优先。设置页已把 `.mldict` 标为可选“自定义词典”。
- 关闭双语释义或缺少自定义词典时不影响候选顺序、选词、翻页、四码上屏和联想页；内置词表与反查仍随包可用（关闭开关时不显示）。
- 已实现“横排中文 + 选中详情条”布局：候选行保持原有横向单行中文，候选格宽度只由中文标签决定；当任一候选存在非空英文释义时，在候选行下方增加固定高度的详情条，以较小字号（候选字体约 5/6）显示当前选中候选的中文词条、分隔点与英文释义，超长英文在详情条内省略；输入法编码仍只在左上角编码 pill 显示一次。切换选中项时详情条跟随更新；当前选中项无释义而其他候选有释义时，保留同高详情条并显示不可提交的“无英文释义”占位，避免高度跳动。点击真实英文释义槽提交译词，点击占位提示或详情条其余区域选择当前中文；无英文时保持单行；展开模式在所有候选行下方显示一条详情条，过窄放不下英文槽时省略槽位且不产生不可见点击目标。
- 详细模式仍最长 160 字符，在详情条可用宽度内截断。
- **未完成**：传统“独立末尾区域”、横向/纵向布局选择、字体/字号控件、真实 100%/125%/150%/200% DPI 与浅/深主题截图、真实桌面精确五笔顺序回归；当前只有合成布局与像素测试。

### P4 双语交互

- 默认关闭的 `BiGlossCtrlSelect`、`BiGlossMouseSelect`。
- `Ctrl+1..9` 提交第一义项英文，`Ctrl+Shift+1..9` 尝试第二义项；点击右侧译词槽才触发；关闭时对应按键/点击完全透传，鼠标关闭不回退为选择中文。无 `.mldict` 时，内置反查显示的首词也可由 Ctrl/点击提交；反查的后续候选不作为隐藏义项提交。
- 译文提交在编辑会话写锁内重新校验候选、词典、焦点、敏感域和上下文。
- **未完成**：英文连续空格/大小写的新规则（现有 `english_space`/`english_case` 是原英文输入功能，需确认是否统一）、代码/URL/邮箱保护、退格恢复、未命中逐键真机对照、恢复默认全项验证。

### P5 词典管理

- CLI 已有 `inspect`（只读映射元数据/覆盖率/哈希）和 `restore`（校验 `.bak` 后原子回滚）。
- 设置窗口第 10 页“词典管理”：按管理目标（个人/行业/基准）选择词典、选择本地更新源后确认更新（保留 `.bak`）、恢复上一版、导出 TSV（不覆盖）；默认路径为 `%APPDATA%\WubiIME\bilingual\{personal,industry,base}.mldict`。拒绝 UNC/网络、坏源、同路径；不联网、不后台扫描；个人层可确认删除并移动到 `.deleted.bak`，已有备份冲突时不覆盖。
- 已实现并有合成测试：`LayeredDictionary` 六种优先级、逐层启停和 `matches` 冲突列表；`Config` 保存 `BiGlossLayerOrder` 与三层启停；TSF 释义和译文按配置顺序查询生效层，禁用层保留路径但不打开；设置页优先级/启停保存、管理目标隔离、覆盖关系与来源/许可证显示；权限不足、不存在/已存在、磁盘空间不足、版本不符、缺元数据/许可证、备份冲突和并发写的下一步错误提示。
- 本轮新增并有合成测试：设置页词典状态/冲突查询和确认后的更新/恢复/导出在后台线程执行，generation/结果槽/存活性检查丢弃过期结果；仅个人层允许确认删除，校验后移动到 `.deleted.bak`，已有备份冲突时不覆盖；冲突词头输入框用焦点子类临时关联 IME 上下文、失焦解除、销毁释放。
- **未真实验收**：打开/保存/确认/错误对话框没有人工点击；冲突输入框中文输入的真实 IME 关联未验证；真实 20 万级词典的后台耗时与界面流畅度未测量；未做 release 安装包与真实 TSF 宿主验收。
- **仍未完成**：逐词条个人词典编辑删除（当前是整层文件删除/备份）、缺失默认层后来出现时的自动重试策略、真实 20 万词典压力测试。

### P6 学习记录

- 学习库默认关闭 `BiLearnEnable`，路径 `BiLearnPath` 默认 `%APPDATA%\WubiIME\learning.json`；只保存词条、时间、来源类型、粗粒度应用类别、接触次数、收藏和显式掌握，不保存完整上下文、窗口标题和密码域内容。
- TSF 仅在上屏成功后且可证明非密码/敏感域时记录；后台有界队列写入，队列满或磁盘失败不影响上屏。
- 设置窗口第 9 页“语言学习”：开关、统计、导出 TSV（不覆盖）、确认清除 30 天前、确认清除全部；新增复习列表、搜索、三种排序、收藏/取消收藏、手动标记/撤销掌握、确认删除单条（保留 `.bak`）和进程名排除列表。
- `BiLearnExcludedApps` 保存规范化进程 basename；TSF 提交前查询前台进程名，命中排除时任务直接不入队，不保存窗口标题或文档内容；查询失败回退 Unknown。
- CLI 提供 record/list/favorite/master/export/clear/stats；主文件损坏可从 `.bak` 恢复，无有效备份时保持损坏文件不动；20,000 词上限明确报错。
- **未完成**：真实确认/成功对话框、真实进程名查询权限和 TSF 密码域/宿主输入真机验收；当前设置页只显示默认学习路径（手动改 `BiLearnPath` 时需额外核对）。

### 其他已有改动

- 本提交前的截图会话修复、标注增强、AI 模型管理等已在原提交中；本轮检查仍以当前工作区为准。
- 尚未真机确认：截图悬浮窗多显示器/DPI、托盘、微信 4.2.1.11 手动复制翻译、截图自动保存和钉图。
- 核心热路径后台化（已包含于当前 HEAD、未真机验收）：`lexicon.rs` 使用单个后台 worker 执行用户码表轮询、混输加载/重建，并原子替换配对的 `(Lexicon, Mix)` 快照；按键仅克隆当前快照。`engine.rs` 的联想索引改为按 `(lexicon, mix)` 快照指针异步构建与安装，关闭联想或 `Deactivate` 清理；基础 YAML 首次同步加载仍保留在 `Activate`。
- 第二步候选池查询热路径优化（已包含于当前 HEAD、未真机验收）：五笔查询借用去重并直接解码 UTF-16；拼音新增借用/流式匹配、紧凑访问与命中标记、首选读音标志；混输合并缓存排序键、借用去重、延迟到去重后再反查五笔编码，并预热/复用候选向量；学习记录为空时快速返回。本机 release 对照日志显示最宽单字母 `y` 混输会话约 51.8→30–32 ms，五笔 `y` 全量约 8.5→4.9 ms，拼音全量约 16.7→8.5 ms，关闭四码自动上屏的 `shanghai` 序列约 85.2→53.9 ms；这些只是本机离线/合成测量，真实 TSF 延迟和内存峰值仍未验收。
- 第三步启动/内存优化（当前未提交、未真机验收）：拼音 trie 子节点改用有序 `Vec`，排序临时 `by_rank` 改为密集 `Vec<u32>`；`ReverseIndex` 改为连续词缓冲区 + 定长记录 + 开放寻址 `u32` 表，保持最长码/最佳权重去重；YAML 重复码检查改为固定位图，去掉编码校验和字词写入的中间分配。本机 release 临时测量（程序已删除、仅离线验证）：YAML 约 200→163 ms/峰值 37.5→27.7 MB，反查索引约 96–99→54 ms/常驻 69.3→34.2 MB，拼音加载约 555→513 ms/加载后常驻 192.6→122.8 MB/峰值 210.3→139.1 MB；加载后常驻内存约减少 70 MB（约 36%），进程峰值约减少 71 MB（约 34%）。真实 TSF 宿主启动/内存和桌面环境验收仍未完成；`OnceLock` 加载错误重试、`Activate` 首次 YAML 同步加载和 `warm_mix` 真机内存仍待后续评估；路线图 checkbox 均未勾选。

## 3. 未完成路线图与硬阻塞

| 阶段 | 状态 | 具体缺口 / 阻塞 |
| --- | --- | --- |
| P1 | 未验收 | 大文件后台导入已有库级/CLI 进度与取消；没有真实 GUI/TSF 导入进度、CLI Ctrl+C 处理、真实 20 万词 GUI 压力；`.mldict` revision 未持久化；Rime/CC-CEDICT 未进入 `ImportJob`。 |
| P2 | 未验收 | 缺真实 1000/1 万/5 万/20 万+ 词库、来源/版本/许可记录、音标英式/美式区分、难度分级、个人覆盖统计、质量抽检。CC-CEDICT 官方要求人工获取并确认署名/相同方式共享许可，不能用脚本自动抓取。 |
| P3 | 部分 | “横排中文 + 选中详情条”布局已实现并有合成测试；阶段 3 字体/字号/主题/横竖布局/展开/IPA 开关已配置化并接入设置页，有离线合成测试；五种模式中“传统独立末尾区域”未做，真实 DPI 100–200%/多屏/主题/多宿主截图与交互未验收；真实 1000 词库前置未满足。 |
| P4 | 部分 | 英文连续空格、句首/句号大写、专有名词、有意多空格、退格恢复、代码/URL/邮箱保护未统一；真实应用逐键对照和游戏聊天真机记录未完成。 |
| P5 | 部分 | 三层启停/排序/冲突、错误引导、后台状态/操作、个人整层删除到 `.deleted.bak` 与 IME 子类已实现并有合成测试，未真机验收；逐词条编辑删除、真实对话框与中文冲突输入、20 万词典压力仍未完成。 |
| P6 | 部分 | 复习列表/搜索/排序/收藏/手动掌握/单条删除、进程名排除和 TSF 排除已实现并有合成测试；真实对话框、真实桌面进程查询、TSF 输入与隐私验收未完成。 |
| P7 | 阻塞 | 八个行业每个 500+ 条真实可追溯许可词库、五种命名风格数据/规则、抽检记录均未提供；禁止伪造。 |
| P8 | 暂缓 | 用户决定初期只做中英双语和英语能力；日/德/法/西/越/韩语言包暂不启动，待英语功能验收后再评估。 |
| P9 | 未开始 | 本地 AI 单条释义/例句/辨析、用户确认写入、批量队列暂停取消/预览差异/备份、质量标记、模型生命周期、断网隐私验证；现有旧 AI 服务未接此流程。 |
| P10 | 阻塞 | 需要用户在 RTX 4070 真机提供模型/词典/测试素材并授权安装/加载/截图，完成性能、隐私离线、多屏负坐标、DPI 100–200%、主题、Office/浏览器/游戏/代码编辑器回归；不能用本机测试替代。 |
| P11 | 必须最后 | 等待 P10 通过后再复核原第四阶段范围；当前未开始第四阶段的编码、开关、候选行为改动。 |

## 4. 在 4070 机器上继续的步骤

### 4.1 更新代码与构建

```powershell
git pull origin main
cargo test --workspace --offline -- --test-threads=1
git diff --check

# 需先有与当前代码兼容的 llama.cpp 产物（基础包读取 target\llama-dist\bin\Release）
cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai -p wubi-lexd --offline
powershell -NoProfile -ExecutionPolicy Bypass -File install\nsis\build-installer.ps1 -Product base
```

可选本地检查安装包：

```powershell
& "C:\Program Files\7-Zip\7z.exe" t target\nsis\out\mulong-wubi-0.1.0-setup.exe
Get-FileHash target\nsis\out\mulong-wubi-0.1.0-setup.exe -Algorithm SHA256
```

基础包的实际安装/卸载/服务/注册表验收记录见第 1 节；GPU 包重建与后续操作需按原项目流程另行确认。模型文件不在仓库内。

### 4.2 建议真机测试顺序

1. **安装与升级**：在 4070 机器管理员安装最新基础包（或先按既有流程覆盖安装），确认覆盖安装保留用户数据、卸载项和类型库注册；重启使用中的程序后再测输入法。确认安装目录存在 `wubi-lexd.exe`、`HKCU\...\Run\WubiIME.Lex` 已写入且服务以当前用户运行（`wubi-lexd.exe --ping` 退出码 0）；结束该进程后再输入，确认 TSF 能按需后台启动或回退本地，不卡键。
2. **内置双语冒烟**：不配置任何 `.mldict` 开启双语释义，确认英文候选显示 `IPA · 中文释义`、中文候选（如“电脑/工作/放弃”）显示 `词性. English · IPA`，四种显示模式均带 IPA；再配置合成 `.mldict` 确认覆盖内置结果。用 `wubi mldict build` 或工作区已有合成 TSV 生成临时 `.mldict`（不要打包进安装器），在设置“外观 → 候选窗口”选择；检查四种显示模式、候选顺序/翻页/数字上屏不变。
3. **双语交互**：用含两义项的词条测试 `Ctrl+1`、`Ctrl+Shift+1`、点击译词，然后关闭各子开关确认透传；在记事本、浏览器、代码编辑器、微信/游戏聊天逐键记录。
4. **词典管理**：设置“词典管理”切换三个管理目标，测试六种优先级、逐层启停后的释义/译词回退，查看冲突词头的生效/被覆盖来源；再选择、更新、恢复、导出；用损坏/缺失/权限不足/磁盘满/版本不符/缺许可证文件确认提示且不覆盖目标；观察 20 万级词典打开、更新、导出时是否卡顿。
5. **学习记录**：保持默认关闭确认无文件写入；开启后正常输入、译词上屏，检查“语言学习”页统计、导出、清除 30 天前/全部；验证密码框不记录；测试 TSF/CLI 对同一路径的写入。
6. **P9/P10 前置**：补齐合法真实词库、行业/多语数据与本地模型后，再按 `docs/ROADMAP.md` 和 `docs/BILINGUAL_ROADMAP.md` 做 RTX 4070 实测；P10 通过前不要启动 P11 原第四阶段。

### 4.3 后续开发优先级建议

1. 完成 P5 剩余：真实对话框/中文冲突输入验证、逐词条个人词典编辑删除（如需要）和真实 20 万级词典后台压力验收。
2. 完善 P6 真实对话框、桌面进程查询权限/按应用暂停策略和 TSF 输入隐私验收。
3. 补 P3 传统独立末尾区域、布局/字体/DPI/主题截图和 P4 英文规则/逐键透传。
4. 等用户提供合法真实的行业数据后再实现 P7；P8 多语言扩展暂缓，初期只做英语，禁止用合成或机器编造数据冒充。
5. 最后接 P9 生成流程，完成 P10 真机矩阵后再评估 P11。

## 5. 安全与操作约束

- 不联网抓取 CC-CEDICT 或行业词库；不修改相邻 `../llama.cpp`、`../qingjian` 仓库。
- 不把模型、微软衍生词库、`data/wubi.yaml`、`.lex`、`target/`、`.rscode/` 提交。
- 不在未授权情况下执行安装、卸载、重启、停止服务、加载真实模型、真实桌面截图或剪贴板读取。
- AI 选区只读取用户明确请求的元数据/复制内容；密码框与敏感域 fail-closed，不记录上下文。
- 路线图功能 checkbox 只有附真实验收记录才改为 `[x]`；当前全部保持未勾选。
