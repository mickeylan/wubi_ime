# 牧龙五笔 Windows 版优化计划

本计划记录当前 Windows 版的问题、目标架构和分阶段实施顺序。**1a** 已完成并记录在提交 `66a1ab5`；**1b** 已实现于未提交工作区，已完成本地 release 构建、基础包重建、覆盖安装/卸载/重装，以及安装服务 v2 命名管道端到端和 `ensure_started` 验证；**1c** 已完成 release 基准、加载/延迟与内存实测（工作区未提交；未引入缓存格式）。**2** 热路径缓存/延迟分页/单双字母 top-N 和强制 release 基准门槛已实现并完成本机 release 测量（工作区未提交，未做真机验收）；**3** 候选窗字体/字号/主题/布局/IPA 开关已配置化并接入设置页，完成离线合成测试、release 构建与 smoke（工作区未提交）；高 DPI/多屏/多宿主真机验收尚未完成，不能用合成测试替代。

## 1. 现状与问题

- TSF 文本服务 DLL（`wubi_tsf.dll`）被每个使用输入法的宿主进程加载。每个宿主都各自持有 `Lexicon`、`Mix`、英文词库及其反查索引和候选窗/UI 状态，私有内存随宿主数量线性增长。
- 英文词库（94,568 词、约 44,924 条中文释义、117,470 条 IPA）以及中文→英文反查索引在宿主进程内解析和构建，首次双语查询会带来约 0.2 秒的构造开销；反查索引首次懒建约 70 毫秒。
- 按键热路径上的候选刷新、排序和分页目前都在宿主内完成；当缓存多个宿主时，重复构造和重复驻留更明显。
- 个人/行业/基础 `.mldict` 层是用户可配置、可热更新的本地映射，仍应贴近 TSF 本地管理；候选窗、按键路由、文档编辑、状态栏和设置界面也必须继续由 TSF/设置程序持有。
- 现有 AI 服务已经验证了每用户命名管道、当前用户 SID 命名、私有 SDDL、连接后 owner SID 校验、版本/长度受限帧和超时调用模式，可以作为新词库服务的工程样板。

## 2. 目标架构

新增独立每用户常驻进程 **`wubi-lexd.exe`**，只负责词库查询，不接管输入法逻辑：

```text
┌─────────────────────────────┐
│ 应用进程（每个宿主一份）      │
│  wubi_tsf.dll               │
│  - TSF 按键路由 / 会话 / UI  │
│  - `.mldict` 三层词库（本地） │
│  - 候选窗 / 状态栏 / 设置     │
└──────────────┬──────────────┘
               │ 每用户命名管道
               │ \\.\pipe\WubiIME.Lex.<当前用户 SID>
               ▼
┌─────────────────────────────┐
│ wubi-lexd.exe（每用户一份）   │
│  - 协议/版本握手/健康检查     │
│  - 按配置懒加载/释放数据       │
│  - 英文 IPA/中文释义查询       │
│  - 中文→英文精确反查           │
│  - 五笔/拼音/联想查询会话（1b）│
└─────────────────────────────┘
```

### 2.1 进程与数据边界

- **1a 迁移到服务**：内置 `EnglishLexicon` 的英文 IPA、中文释义以及中文→英文反查（返回拼写、词性、IPA）。
- **仍留在 TSF 本地**：`.mldict` 个人/行业/基础三层词典、`Glossary` 的打开/排序/开关和提交逻辑；键位、组合、候选排序分页、候选窗、文档操作、状态栏、学习记录和设置界面。
- **1b 迁移（已实现、工作区未提交）**：服务端持有完整 `Session` 作为查询引擎，提供五笔/拼音/联想查询会话、有界候选分页和 probe 元数据；TSF 只发送配置/查询意图/页码并保留键位路由、组合状态、候选窗与 UI。服务按配置懒加载 `Lexicon`/用户码表/`Mix`/`AssociationIndex`/英文数据，并轮询用户码表快照递增 generation。不能简单把 `Lexicon::lookup` 包一层 IPC，因为 `Session::mixed` 会全量遍历拼音匹配并在本地排序。
- **安全与隐私**：服务只监听当前用户 SID 的本地命名管道，不监听网络、不注册 SYSTEM 服务、不持久化或记录用户输入内容、不写日志正文。

### 2.2 命名管道与权限

- 管道名：`\\.\pipe\WubiIME.Lex.<当前用户 SID>`。
- SDDL：`O:<SID>D:P(A;;GA;;;<SID>)(A;;GA;;;SY)`，仅当前用户和 SYSTEM 可完全访问，`P` 阻止继承 ACE。
- 创建标志：`PIPE_REJECT_REMOTE_CLIENTS`、`PIPE_TYPE_BYTE`、`PIPE_READMODE_BYTE`、`PIPE_WAIT`；首个实例带 `FILE_FLAG_FIRST_PIPE_INSTANCE` 防止同名服务抢占。
- 客户端打开管道使用 `SECURITY_IDENTIFICATION`，连接后校验管道内核对象 owner SID 必须等于当前用户 SID；不匹配立即拒绝。
- 服务端有界实例数（8）和固定缓冲区；连接逐请求处理并关闭，坏请求返回明确错误而不崩溃、不泄露输入。

### 2.3 协议与错误处理

- 帧格式：小端 `u32` 负载长度 + 负载；负载前缀为 magic `WL`、协议版本、消息类型。所有长度/数量/字符串都有上限，负载超过帧上限直接拒绝。
- 协议版本：1a 为版本 1；1b 升至版本 **2**，能力位 `CAP_ENGLISH/Batch`、`CAP_QUERY`、`CAP_ASSOCIATION`，旧服务/旧客户端版本不匹配时客户端回退本地。
- 请求：
  - `Hello { version }`：协议版本协商，返回服务协议版本和能力位。
  - `Ping`：健康检查。
  - `Batch { english: [String], reverse: [String], reverse_limit }`：一次候选窗刷新批量查出英文 IPA/释义和中文→英文反查命中，避免每候选一次管道往返。
  - `QueryConfigure`：绑定一个客户端查询会话并下发设置、英文配置、learning 与 personal words。
  - `QueryRefresh`：提交 buffer、staged、页码与客户端缓存键，返回有界候选页、总页数/元数据、generation；服务端按缓存键复用 `query_build` 结果。
  - `QueryProbe`：探测前缀是否为拼音/英文/五笔候选，用于键路由与提前判断。
  - `Associate`：按前缀、单字开关和数量上限查询联想词。
  - `QueryClose`：释放服务端查询会话。
- 响应：`Hello`、`Pong`、`Batch`、`QueryConfigured`、`QueryPage`、`QueryProbed`、`Associations`、`Closed`、`Error(ErrorCode)`；`ErrorCode` 覆盖版本不匹配、坏请求、过大、内部错误及 `SessionUnknown`（服务重启/会话过期后客户端自动重配并重试一次）。
- 关键上限：帧最多 64 KiB；批量每次最多 64 个词、单输入词最多 256 UTF-8 字节、反查 limit 最多 8；查询窗口最多 36 个候选、buffer 最多 256 字节、personal words 最多 10,000 词、联想 limit 最多 16、learning 最多 48 KiB；`max_candidates` 1..=9、`candidate_order<=2`、`english.mode<=2`。服务拒绝越界请求而不是截断。
- 协议层独立于 Win32 管道，可在 CPU 侧单测编解码、截断帧、错误帧和长度上限。

### 2.4 客户端启动、回退与超时

- TSF 在 `Activate` 时后台调用 `ensure_started(dll_dir)`：
  - 若服务已可用（`Hello` 成功且协议版本一致）直接返回；
  - 否则查找 DLL 同目录（兼容当前 exe 目录）的 `wubi-lexd.exe`，以无窗口方式后台启动；
  - 启动有冷却时间，避免服务缺失或启动失败时反复拉起；
  - 不在按键线程等待服务加载词库。
- TSF 双语查询优先走服务批量接口，使用短超时（本地管道查询预算 50 ms）；超时、未启动、权限拒绝、协议/版本不匹配、二进制缺失或服务异常时，立即回退到本地 `EnglishLexicon::builtin()`，保证输入和提交可用。
- 服务词库在首次 `Batch` 或 `QueryConfigure`/`QueryRefresh` 请求时按需懒加载；`Hello`/`Ping` 不触发加载。
- 1b 客户端使用每宿主独立的查询 session（pid + 计数器）；每键/翻页调用 50 ms 超时命名管道，`SessionUnknown` 自动重新 `QueryConfigure` 并重试一次。服务端最多保留 64 个查询会话，空闲 600 秒淘汰，每次修剪保留当前会话。
- 1b 失败策略：连续失败后打开 1 秒熔断（期间直接返回无结果，不再每键等待 50 ms），由核心回退本地 `Lexicon`/`Mix`/英文/联想数据；服务恢复成功后关闭熔断。TSF 在服务健康且配置允许时释放本地 `Mix`（后台 worker 以 `suppress_mix` 阻止并发加载结果重新发布）；服务失败时按配置后台 `warm_mix` 并恢复本地联想索引。关闭拼音混输/联想配置时立即释放 session 与服务/本地缓存。
- 英文数据：客户端把设置、learning 与 personal words 内容变化作为配置键下发；`EnglishRuntime` 在绑定远端后释放本地解析数据，服务成功刷新后再次释放，远端失败时懒加载本地英文回退，`probe` 与成功刷新语义保持与本地一致。
- 用户码表：服务每秒轮询用户码表，检测到变化时清空 `Mix`/联想索引并递增 generation；响应携带 generation，客户端缓存键失效并触发重新查询。
- 服务异常/重启/升级：客户端版本握手与 `SessionUnknown` 重配重试；服务缺失、二进制缺失、崩溃、超时、版本不匹配或坏帧均落到本地回退；安装卸载先停止进程，不阻塞按键线程。
- TSF 保持现有显示格式和样式截断：
  - 英文候选：`IPA · 中文释义`；
  - 中文反查：`词性. English · IPA`；
  - 缺失字段跳过，`GlossStyle` 上限不变；本地与服务返回必须保持相同输出。

### 2.5 安装、启动与卸载

- `wubi-lexd.exe` 加入 base payload、NSIS 文件清单、`build-installer.ps1` 的 Release 来源与清单校验、`install.ps1` 复制、`uninstall.ps1` 停止并清理。
- 安装脚本注册当前用户启动项 `HKCU\...\Run\WubiIME.Lex`，以普通用户权限启动（沿用 `explorer.exe` 方式避免提升权限启动）；NSIS 升级前停止旧服务、安装后按启动项启动；卸载移除启动项并停止进程。
- 即使启动项缺失或服务未运行，TSF 仍按需后台拉起，并在失败时回退本地。
- 不新增第三方数据、不联网下载；继续保留 `qingjian-dicts-NOTICE.txt` 和依赖许可文件。

### 2.6 可编辑码表约束（后续 1c/2 必须遵守）

- 用户需要能够自行修改码表，不能用不可编辑的压缩/二进制格式取代可编辑源。任何紧凑码表缓存、mmap 或二进制快照都只能是由可编辑源（YAML、用户码表、导入词库）生成的派生缓存，不是唯一数据源，也不得采用不可逆压缩。
- 1c/2 若引入缓存，必须继续保留现有文本码表和用户词表格式，并通过时间戳/哈希/格式版本自动失效重建；损坏或缺失缓存可随时从源重建。
- 必须同时提供并验收码表导出/重建/校验工具及入口（CLI 和设置页）：把当前系统实际使用的码表导出为可编辑文本、修改后重建缓存并校验一致性；用户无需先停止输入法即可知道源文件在哪里、如何修改和如何恢复。
- 任何缓存优化都要有“无缓存/缓存损坏仍可从源启动”的测试，确保码表压缩不会造成用户数据锁死或只能依赖专有工具才能读取。

## 3. 分阶段实施

### 1a：服务骨架与英文/反查迁移（已完成，提交 `66a1ab5`）

1. 新增 `crates/wubi-lexd` crate（协议、Windows 管道服务端、客户端、二进制入口），加入 workspace，`wubi-tsf` 增加依赖。
2. 实现协议编解码、版本协商、`Ping`、批量英文信息/中文反查请求响应及所有长度上限；补齐协议单测。
3. 实现每用户管道服务端：SDDL、first-instance、owner/权限校验、有界并发、坏请求不崩溃、懒加载 `EnglishLexicon`、无输入日志。
4. 实现客户端：当前用户 SID 缓存、owner SID 校验、短超时调用、版本检查、后台 `ensure_started` 和失败分类。
5. 迁移 `crates/wubi-tsf/src/glossary.rs` 的英文/中文反查注解为批量服务优先、本地回退，保留单条公开 API 及全部现有显示测试；迁移 `engine.rs` 的 `glossary_translation` 为服务优先、本地回退。
6. 在 `Activate` 后台确保服务启动；不阻塞按键线程。
7. 接入 NSIS/`install.ps1`/`uninstall.ps1`/`build-installer.ps1` 和每用户 Run 启动项。
8. 增加测试：协议往返/坏帧/上限、管道权限与 owner 校验、服务 ping/Hello/Batch、缺失服务快速失败、超时/重启回退、英文/反查输出与本地一致。
9. 验证：`cargo test --workspace --offline -- --test-threads=1`、`cargo build --release -p wubi-tsf -p wubi-lexd --offline`、`scripts/smoke.ps1`、`git diff --check`；更新 README/HANDOFF/发布说明中服务与安装包说明。

### 1b：五笔/拼音/联想查询迁移与按配置懒加载（已实现，未提交；本地构建/安装/服务管道已验证，真实桌面待验收）

- 设计服务侧查询/会话边界：服务端持有 `Lexicon`/`Mix`/用户码表快照，客户端发送按键/查询意图和配置，服务返回有界候选和分页信息；不在单键传输数千条拼音全集。
- 服务化候选生成/排序所需的数据查询，保留 TSF 的键位路由、组合和 UI。
- 按配置懒加载并在关闭双语/混合输入等条件下释放 `Mix` 和英文本地数据；实现用户码表快照更新和版本失效通知。
- 定义服务重启/升级/崩溃后的恢复与回退策略，确认单实例和安装升级流程。

**1b 当前实现（工作区未提交，本地验证见下）**

- `wubi-ime-core`：新增平台无关 `QueryBackend` trait 与 `QueryRequest/QueryCandidate/QueryPage/QueryProbe/QueryEnglishConfig`；`Session` 支持远端查询/分页/probe 与远端失败回退本地；`EnglishRuntime` 支持本地懒加载/释放，远端成功后释放本地解析数据，失败后懒加载回退。新增远端分页与一致性和失败回退测试。
- `wubi-lexd`：协议升至 v2，增加 `QueryConfigure/QueryRefresh/QueryProbe/Associate/QueryClose` 与对应响应及全部边界校验；服务新增 `LexiconEngine` 按需加载基础 `Lexicon`/用户码表/`Mix`/`AssociationIndex`，每秒轮询用户码表递增 generation，`Service` 管理最多 64 个有界查询会话与 600 秒空闲淘汰；服务不记录输入。
- `wubi-tsf`：新增 `service_query::ServiceBackend`（每宿主 session、配置变化键、`SessionUnknown` 重配重试、1 秒失败熔断、后台关闭会话）并接入 `engine.rs` 候选刷新、联想与配置路径；`lexicon.rs` 增加 `release_mix()` 与后台 worker 的 `suppress_mix` 防止释放后并发加载重新发布。`Activate` 不再无条件 `warm_mix`。
- 验证（离线合成测试）：`cargo test --workspace --offline -- --test-threads=1` 为 **673 passed, 0 failed, 1 ignored**（`wubi-lexd` 24 项含协议/服务查询/会话边界/generation；`wubi-tsf` 104 项含 `service_query` 与 `release_mix`；`wubi-ime-core` 62 + 2 项含远端分页/回退）。
- 本地构建与安装包验证（未提交/未推送）：`cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai -p wubi-lexd --offline` 成功（`wubi_tsf.dll` 6,648,832 字节 SHA-256 `13bd5c67...`，`wubi-lexd.exe` 6,308,352 字节 SHA-256 `427bfa94...`）；`scripts/smoke.ps1 -DllPath target/release/wubi_tsf.dll` 输出 `SMOKE TEST PASSED`（激活检查仍因 `AdviseKeyEventSink` 为 SKIP）；基础包 `target/nsis/out/mulong-wubi-0.1.0-setup.exe` 为 5,729,449 字节 SHA-256 `f435fa86...`（GPU 包未重建）。覆盖安装退出码 0，安装文件哈希匹配 release，`wubi.yaml` 哈希 `3c4254d2...` 保留，`WubiIME.Lex` Run 值写入并启动安装目录 v2 服务。
- 真实服务管道验证：对安装服务发送原始 v2 帧，`Hello` 返回 version=2/capabilities=0xF，`Ping` 成功；`QueryConfigure` 返回 generation=1，`QueryRefresh` 的 `y`/`sh` 分页与 `QueryProbe` 均返回有界结果；`Associate` 返回联想结果；加入 personal `computer` 后 `com` 返回英文候选；`QueryClose` 后再次刷新返回 `SessionUnknown(5)`。停止服务后 `--ping` 退出 1，安装目录 `ensure_started` 返回 true（26 ms），服务恢复 ping 且 v2 管道复测通过。静默卸载/重装退出码 0，服务文件、Run 值、卸载键清理/恢复，`%APPDATA%\WubiIME` 保留，历史 `wubi_tsf.dll.old-*` 残留导致目录未完全删除。
- 尚未完成/待验收：真实桌面 TSF 宿主逐键五笔/拼音/联想、双语候选显示与提交、服务停止/升级/崩溃时的实际按键回退与恢复（当前由单元测试覆盖）；TSF 激活 smoke 仍为 SKIP；GPU 包未重建。当前工作区改动尚未提交或推送。
- 已知限制：
  - `QueryConfigure` 单帧 64 KiB 同时承载 learning（上限 48 KiB）与 personal words（上限 10,000 词、每词最多 256 字节），组合超过帧上限时客户端得到 `TooLarge` 并回退本地；尚未实现分块协议。
  - 每个服务端 `EngineSession` 持有独立查询 `Session` 与 personal `EnglishLexicon`，多宿主/大 personal 列表会增加服务内存；内置英文词库的底层只读数据由进程级共享。
  - 活动组合期间服务失败：核心立即回退本地五笔/英文；本地 `Mix` 通过后台 `warm_mix` 异步加载，活动组合内拼音混输可能要等到下一次组合才恢复（`attach_tables` 在 `is_composing` 时直接返回）。
  - 服务联想查询的 limit 被协议上限钳制为 16（本地原 `association_size*10` 可能更大），服务返回结果有界。
  - TSF 仍保留基础 YAML `Lexicon` 快照用于键路由/回退；进程级 `EnglishLexicon::builtin()` `OnceLock` 仅在本地回退或 1a glossary 本地失败回退时触发，未彻底卸载。
  - 关闭配置后本地 `Mix` 释放依赖 `apply_config`/`attach_tables`/`note_service_state` 路径；持续组合中释放可能延后到组合结束或下一次按键。

### 1c：内存与性能实测（已完成 release 基准与实测，工作区未提交；未引入缓存格式）

- 工具（均在工作区未跟踪，不进入安装包）：`crates/wubi-lexd/examples/bench.rs`（release 本地/管道基准及 `--hold local|service` 进程内存代理）与 `scripts/bench-lexd.ps1`（构建/运行基准、4 宿主私有内存测量、服务进程内存读取）。运行命令：`powershell -NoProfile -ExecutionPolicy Bypass -File scripts/bench-lexd.ps1 -NoBuild -Iterations 20 -Hosts 4`；本次结果日志 `target/bench-lexd-1c.log`（忽略产物）。release bench 构建 exit 0 无警告。
- 数据与加载（release，`--iterations 20`，4 宿主）：基础 YAML 534,113 条 / 拼音 528,262 词 / 反查 529,883 码 / 英文 94,578 词；加载 yaml 264.16 ms、pinyin 824.44 ms、reverse 128.21 ms、english 154.52 ms，联想索引 692,583 项 540.58 ms。服务冷启动首个 `QueryConfigure`（基础码表 + 用户码表 + Mix + 英文）1,462.12 ms，首次 `Associate` 553.86 ms；预热后 configure 589 µs、associate 645 µs。
- 按键/管道延迟（P50 / P95）：
  - 本地完整宿主（`Lexicon`+`Mix`+英文）：`y` 首键 22.11 / 24.81 ms；`y` 翻页 5 / 6 µs；`shanghai` 序列总耗时 33.02 / 35.42 ms、逐键 0.77 / 20.63 ms、退格 0.72 / 20.78 ms。
  - 安装服务命名管道（`QueryProbe` + `QueryRefresh`，窗口 36）：`y` 首键 38.16 / 40.69 ms（其中 refresh 37.64 / 40.06 ms，probe 0.58 / 0.71 ms）；`y` 翻页 refresh 10.65 / 11.89 ms；`shanghai` 序列总耗时 90.99 / 96.94 ms、逐键 9.13 / 34.96 ms、退格 9.45 / 34.54 ms。另一次满载基线中 `y` 首键 p95 45–50.4 ms，max 50.69–76.28 ms，接近/偶超客户端 50 ms 预算。
- 进程私有内存（`PrivateMemorySize64`，4 进程平均）：本地完整宿主 250.3 MiB（总 1,001.2 MiB，工作集 218.6 MiB），服务模式宿主（仅基础 YAML 供路由/回退）18.7 MiB（总 74.7 MiB，工作集 23.8 MiB）；服务常驻进程空闲 0.9 MiB、首次 `QueryConfigure` 后 182.5 MiB、加载联想索引后 250.2–250.3 MiB（工作集 220.1 MiB）。4 宿主本地总计 1,001.2 MiB，对服务模式 74.7 + 250.3 = 325.0 MiB（约 -67.5%）；单宿主本地 250.3 MiB 对服务模式 18.7 + 250.3 = 269.0 MiB（多约 18.7 MiB，服务收益从 2 宿主起显现）。以上为库级 release 代理测量，未加载真实 TSF DLL 宿主，不等同真机验收。
- 结论与阶段 2 优化项：管道首键/翻页仍明显慢于本地（`y` 首键约 38 ms，翻页约 10.7 ms），主要耗时在每次 refresh 为 36 个候选计算/返回 hint 以及每个新 buffer 重建查询池，且 `y` 首键接近 50 ms 预算，存在偶发熔断回退风险；阶段 2 应优先做按快照/候选缓存 hint、首键 top-N、延迟分页及候选注解批量/缓存。1c 未引入紧凑二进制缓存、mmap 或共享内存：服务化已取得多宿主内存收益，现有可编辑 YAML/`.lex`/用户码表与 2.6 约束保持不变；若阶段 2 后仍需降低基础 YAML 每宿主 18.7 MiB 重复或冷加载 1.37 s，再评估可重建派生缓存，并同步提供 CLI/设置页导出/重建/校验入口与无缓存/坏缓存启动测试。
- 服务未运行回退：TSF 回退使用与本地基准相同的 `Session`/`Mix`/英文路径；本地热路径延迟见上，唯一额外开销是服务失败后后台 `warm_mix` 首次加载（yaml 264 ms + pinyin 824 ms + reverse 128 ms + english 155 ms，后台 worker，不阻塞按键线程）。尚未在本机真实 TSF 宿主验证。
- 回归验证：`cargo test --workspace --offline -- --test-threads=1` exit 0，**673 passed, 0 failed, 1 ignored**；`git diff --check` exit 0。

### 2：按键热路径缓存与延迟分页（已实现，工作区未提交；本机 release 基准通过，未做真机验收）

- 代码实现：
  - `wubi-lex`：`PinyinLexicon::entry_initials` 支持按输入/首字母快速判定；`Lexicon::lookup_exact_compact` 供紧凑精确查询使用，`lookup_exact` 与既有排序/去重语义保持。
  - `wubi-ime-core`：`Session` 增加查询窗口分页与 `query_total_override/query_partial`、hint 缓存（按 buffer/mix/settings 失效）、`mixed_window` 单集合精确计算 union total 和 WubiFirst 去重优先；单/双字母 top-N 仅在 `WubiFirst + dedup + 拼音混输 active mix + 学习计数为空 + buffer 长度 <= 2 的 ASCII + English mode != 2` 条件成立时启用，其他情况回退完整构建；窗口查询补全/缓存结果与 full query 一致，并新增 `window_query_matches_full_query_without_counts` 与真实数据 `y`/`sh` partial parity 断言。
  - `wubi-lexd`：查询会话为 refresh 缓存按 cache key 的元数据和已构建查询窗口（内部窗口 72，即 `MAX_QUERY_WINDOW * 2`；请求范围超过已构建前缀时在 refresh 内补全 full pool），返回有界候选页但仍保持精确 total/分页语义；不保存输入历史。
  - 基准工具/脚本：`crates/wubi-lexd/examples/bench.rs` 与 `scripts/bench-lexd.ps1` 增加 `--enforce`（脚本默认启用，`-NoEnforce` 可关闭）p95 门槛，覆盖 local/window/cached/pipe 批量、连续输入、翻页、退格和双语注解批量查询。
- 回归测试（当前工作区通过）：`wubi-lex`（131+3+1）、`wubi-ime-core`（65+2，含窗口一致性测试及 hint 缓存复用/失效测试 `local_hint_cache_is_reused_and_invalidated_by_mix_and_settings`）、`wubi-lexd`（25，含 `query_cache_reuses_pages_and_invalidates_on_buffer_or_staged_change`）；全量测试见阶段 3 汇总。
- release 基准门槛（在阶段 3 外观改动前执行；release bench 与 `wubi-lexd.exe` 已构建，bench 脚本 `-NoBuild -Iterations 20 -Hosts 4` exit 0，所有 `--enforce` 门槛通过；临时替换/恢复本机安装服务的过程已还原，未重新安装或修改注册表）：
  - 本地完整宿主：`y` 首键 p50/p95/max 22.45/28.59/29.18 ms；窗口 refresh 110/125 µs；cached 4/6 µs；翻页 5/11 µs；`shanghai` 序列总 33.51/41.63 ms、逐键 0.785/21.04 ms；退格 0.738/20.28 ms；联想索引 692,583 项 536.18 ms。
  - 命名管道（目标新服务）：configure generation=1 631 µs；associate hits=8 553 µs；批量预热 english=31/32、reverse_hits=79 436 µs；`y` 首键（probe+refresh）p50/p95/max 19.27/20.73/21.97 ms；probe 558/637 µs；refresh-only 18.72/20.18/21.46 ms；翻页 566/752 µs/max 794 µs；`shanghai` 序列总 43.06/45.52/48.95 ms、逐键 2.15/20.89 ms；退格 1.68/20.14 ms；批量注解 589/668 µs/max 670 µs。
  - 对比 1c：管道 `y` 首键 p95 由 40.69 降到 20.73 ms，refresh p95 40.06→20.18 ms，翻页 p95 11.89→0.752 ms，`shanghai` 序列 p95 96.94→45.52 ms，退格 p95 34.54→20.14 ms；本地首键仍约 22–29 ms（本地完整 Session 仍走 full path）。
- 这些是本机离线/临时服务 release 测量，不是真实 TSF 宿主或桌面环境验收；阶段 3 后未重新执行需要替换本机运行服务的 bench（热路径代码未改），也尚未重新安装新构建。

### 3：候选窗外观配置化与真机验收（代码/离线测试已完成；真机验收未完成）

- 已实现（工作区未提交）：
  - `wubi-ime-core::config`：新增 `CandidateFont`、`CandidateFontSize`、`SettingsTheme`（复用 IME 弹窗主题值）、`CandidateLayout`、`CandidateExpandLayout`、`CandidateShowIpa` DWORD 配置；`Config` 新增 `candidate_font`（0 系统默认，1–4 微软雅黑/宋体/等线/黑体）、`candidate_font_size`（0 继承原系统缩放，其他 8–48 逻辑像素；设置页提供默认/12/14/16/18/20/24）、`candidate_theme`（0 跟随系统/1 浅色/2 深色）、`candidate_layout`（0 水平单行/1 垂直列表）、`candidate_expand`（0 自动换行网格/1 单列列表）、`candidate_show_ipa`（默认开）；`from_values` 校验范围，`values` 写回并存取 `SettingsTheme`。
  - `wubi-tsf::candidate_window`：`CandUi` 持有字体族索引/字号/横竖布局/展开单列；`layout_styled` 在垂直或单列模式把候选堆叠在编码与按钮行下方并保持 header/detail bar/hit rect；`font_logical_height`/`select_scaled_font` 按配置字体族和 DPI 缩放创建候选/注解字体；`CandidateWindow::set_style` 更新样式、失效动作缓存并在弹窗可见时立即 reflow；绘制与测量均使用配置样式；默认配置保持原有像素布局。
  - `wubi-tsf::glossary`/`state`/`engine`：`candidate_show_ipa` 独立关闭时仅移除英语音标、中文反查音标和 `.mldict` Detailed IPA 字段，释义/截断上限/批注路径不变；`apply_config` 应用 IPA 与候选窗样式，刷新窗口使用 IPA-aware 批注；主题继续读同一 `SettingsTheme` registry 值。
  - `wubi-settings`：外观卡片新增候选字体、字号、主题、布局、展开方式和 IPA 开关控件，回填/保存/恢复默认并与主题切换同步；新增 `appearance_controls_configure_font_size_theme_layout_and_ipa` 测试。
- 已执行验证（离线合成测试/构建，不是真机验收）：
  - 定向测试通过：`wubi-ime-core config` 14、`wubi-tsf glossary` 21、`wubi-tsf candidate_window` 19、`wubi-tsf` 全量 110、`wubi-settings` 72+3+8（新增主题 registry 名称一致性测试 `popup_theme_registry_name_matches_core_config`）；另对 release `wubi-settings.exe` 启动后的主窗口枚举子控件，确认新控件 ID 256–261 已创建（仅控件存在性，不是视觉/真机验收）；`cargo test --workspace --offline -- --test-threads=1` exit 0，**685 passed, 0 failed, 1 ignored**（汇总日志 `target/test-stage3.log`，忽略产物）。
  - `cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai -p wubi-lexd --offline` exit 0；`scripts/smoke.ps1 -DllPath target/release/wubi_tsf.dll` 输出 `SMOKE TEST PASSED`，其中 `AdviseKeyEventSink` 激活检查仍因 `0x80070057` 为 SKIP；`git diff --check` exit 0。
- **真机验收未完成**：本机当前仅检测到 1 个可见 screen（`\\.\DISPLAY1` primary，2048×1152；适配器列表含 OrayIddDriver/GameViewer 虚拟显示与 NVIDIA GeForce GTX 960，运行中的安装目录旧服务 pid 298900），TSF 激活 smoke 为 SKIP，因此无法在当前会话完成下列真机矩阵；阶段 3 的路线图项不应标记为完成。
- 待执行真机验收步骤/指标（需在真实交互桌面逐项记录环境、步骤、预期、实际、结论）：
  1. 分别在 100%/125%/150%/200% DPI 下打开候选窗，检查字体族（系统默认/微软雅黑/宋体/等线/黑体）与字号（默认/12/14/16/18/20/24）无裁切、候选/注解字号比例合理、点击命中与候选窗位置随 DPI 缩放。
  2. 单屏/多屏（含负坐标、不同缩放、任务栏边缘）检查候选窗始终在可见工作区，跨屏移动后重新布局，浅色/深色/跟随系统主题即时生效。
  3. 水平单行/垂直列表、自动换行网格/单列列表及展开翻页检查候选行、选中详情条、按钮、窄屏省略和点击提交行为。
  4. 打开/关闭 IPA 开关检查英语候选、中文反查、`.mldict` Detailed 仅 IPA 字段变化，释义/样式截断/服务批量路径不回归。
  5. 在记事本、浏览器、代码编辑器、微信/游戏聊天等真实 TSF 宿主逐键输入五笔/拼音/混输、翻页、退格、候选窗刷新并记录延迟与截图；当前 smokes 的激活 SKIP 不能替代该验收。
- 未提交、未推送、未重建/安装新安装包、未重建 GPU 包；安装目录仍为阶段 1 本机构建。

## 4. 风险与对策

| 风险 | 对策 |
| --- | --- |
| 服务未运行/崩溃/升级占用二进制 | 客户端短超时 + 本地回退；安装卸载先停进程；后台确保启动并带冷却 |
| 服务首次加载词库造成按键卡顿 | 服务懒加载发生在 `Batch`；客户端的短超时保护按键线程，超时走本地并让服务继续完成加载 |
| 管道被其他用户抢占或伪造 | 当前用户 SID 命名、私有 SDDL、owner SID 校验、拒绝远程客户端、first-instance |
| 协议版本不一致或坏帧导致崩溃 | 帧/字符串/数量硬上限；错误响应；服务不 panic；客户端落到本地回退 |
| 双语刷新每候选一个 IPC 往返 | 一次 `Batch` 批量查询当前候选窗全部英文/反查词 |
| 服务与本地输出不一致 | 共享 `EnglishLexicon` 数据语义；保留并扩展逐样式输出一致性测试 |
| 服务日志泄露输入 | 服务不记录请求词或用户文本；错误日志只含通用错误类别 |
| 安装包变大/许可遗漏 | 仅新增本项目服务二进制；继续打包并校验既有许可文件，更新构建清单测试 |

## 5. 1a 验收标准（已按 1a 记录验证）

- 新 crate 构建和全部协议/管道/客户端测试通过；既有 641 项测试不因迁移失败。
- 服务能完成版本握手、`Ping` 和批量英文/中文反查查询，返回数据与本地 `EnglishLexicon` 一致。
- 服务缺失、二进制缺失、超时、版本不匹配和异常响应时，TSF 英文/反查注解及翻译提交自动回退且输出不变。
- 管道拒绝非当前用户 owner、远程客户端和超长/坏帧；坏请求不使服务退出。
- `wubi-lexd.exe` 纳入 base payload、NSIS、PowerShell 安装/卸载脚本和清单检查；安装后注册 `WubiIME.Lex` 启动项，卸载停止并清理。
- `cargo test --workspace --offline -- --test-threads=1`、release 构建、`scripts/smoke.ps1` 和 `git diff --check` 均有明确结果记录。
- 未经明确授权不提交、不推送、不重新打包安装器。
