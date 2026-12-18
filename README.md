# 牧龙五笔

基于对 Windows 10 自带五笔（`ChsWubiDS.dll` / `ChsIME.exe` / `ChsWubi.lex` / `ChsWubiNew.lex`）的逆向分析，
用 Rust 独立复刻的五笔码表工具 + 最小 TSF（Text Services Framework）输入法。

分析资料见本机 `D:\temp\wubi\ANALYSIS.md`（不在本仓库内）。

## 品牌与图标

对外唯一名称为 **牧龙五笔**，用于 Windows 输入法选择器、设置窗口和安装卸载提示。
内部 crate、`wubi_tsf.dll`、`wubi-settings.exe`、`wubi-lexd.exe`、CLI `wubi`、CLSID/Profile GUID、注册表设置键及
`%ProgramFiles%\WubiIME` / `%APPDATA%\WubiIME` 路径保持不变；换名不迁移或重置已有用户数据。

图标为原创朱红印章、白色“龙”字几何笔画，不依赖字体或第三方图片。可编辑原稿为
[`assets/mulong.svg`](assets/mulong.svg)，分发文件为 [`assets/mulong.ico`](assets/mulong.ico)，
包含 16、20、24、32、40、48、64、128、256 px 九种 32 位透明通道尺寸。
安装脚本将 ICO 复制到安装目录并通过 TSF profile 的 `IconFile` / `IconIndex=0` 注册；
设置窗口内嵌同一 ICO，直接运行 release EXE 也不依赖安装目录或当前工作目录。

使用仓库现有 Rust 工具链离线再生成图标（无额外依赖）：

```powershell
cargo run -p wubi-settings --example generate_icon --offline
cargo test -p wubi-settings --example generate_icon --offline
```

生成器同时输出 `target/mulong-preview.png` 供预览；该文件不随仓库分发。

## 组成

| Crate | 类型 | 说明 |
| --- | --- | --- |
| `crates/wubi-lex` | lib | 码表读取：YAML 码表（维护格式）+ 只读 `imscwubi`（`.lex`）导入/对照；候选查询与排序 |
| `crates/wubi-ime-core` | lib | 与平台无关的输入会话状态机：组字、候选、翻页、数字选词、空格/回车/ESC/退格、四码自动上屏 |
| `crates/wubi-cli` | bin `wubi` | 码表统计、查询、转 YAML、交互模拟 |
| `crates/wubi-tsf` | cdylib `wubi_tsf.dll` | 最小 TSF TIP：按键捕获、组字编辑会话、候选窗（键盘/鼠标选择） |
| `crates/wubi-lexd` | bin `wubi-lexd.exe` | 每用户词库服务：命名管道提供英文 IPA/中文释义、中文→英文反查，以及 1b 五笔/拼音/联想查询会话 |
| `crates/wubi-settings` | bin `wubi-settings.exe` | 牧龙五笔设置、用户码表管理 |

## 码表（YAML）

维护格式为 YAML，不再使用微软的二进制 `.lex`（`imscwubi`）作为保存格式；
`.lex` 只作为只读导入源和对照测试数据。

```yaml
# 码表：code: 候选1 候选2 ...（顺序即优先级，第一个是默认候选）
a: 工
aa: 式
aawt: [工作, 工伤, 芸芸众生]
wq:
  - 你
  - 您
```

支持的形式：

- `code: word1 word2 ...`（空白分隔）
- `code: [word1, word2, ...]`（行内列表）
- `code:` 下一行开始的块列表（`- word`）
- 单引号/双引号字符串（含转义）
- `#` 注释、空行、可选的 `---` / `...`、文件头 BOM

规则：

- 码长为 1～4，只允许小写 `a`～`y`；`z` 在输入时作为通配符使用，不能在码表中作为码位。
- 同一 code 只能出现一次；空候选列表、没有候选的 key、未知 `-` 项都会报错。
- 候选顺序 = 文档中的出现顺序。内部权重按全文档顺序递增赋值，因此**同一 code 内的先后顺序就是优先级**。
- 通配/前缀查询会跨 code 汇总候选；跨 code 的优先级取决于 YAML 中 code 行的排列顺序（生成的 `data/wubi.yaml` 按 code 字典序排列）。
- 当前 YAML 解析器是零依赖子集解析器，不支持锚点、标签、多文档、流式映射 `{}` 等完整 YAML 特性。

### 生成 / 重新导入

`data/wubi.yaml` 由本机安装的微软码表转换而来（不随仓库分发，见 `.gitignore`）：

```powershell
cargo build --release -p wubi-cli --offline
.\target\release\wubi.exe import-lex "C:\Windows\InputMethod\CHS\ChsWubiNew.lex" --out data\wubi.yaml
```

`ChsWubiNew.lex`（534,113 条记录 / 199,405 个码）转换后 `data/wubi.yaml` 约 7.0 MB（6,999,104 字节）；
生成耗时约 1.8 秒；1c release 基准中首次读取解析约 264 ms（`scripts/bench-lexd.ps1`）。

## CLI

```powershell
wubi stats [--yaml FILE | --lex FILE] [--bucket N]
wubi query aawt [--yaml FILE | --lex FILE] [--exact] [--limit N]
wubi dump <bucket>
wubi import-lex <file.lex> [--out FILE]
wubi sim [--max-candidates N] [--no-auto-finalize] [--enter raw|top] <steps...>
```

- 码表解析顺序：`--yaml/--table` 或 `--lex` 显式指定 → 环境变量 `WUBI_YAML`/`WUBI_TABLE` →
  `data/wubi.yaml` / `data/wubi.yml` / `wubi.yaml` / `wubi.yml` → 本机已安装的 `C:\Windows\InputMethod\CHS\ChsWubi.lex`（只读回退）。
- `sim` 步骤：单字母、`1`～`9`、`type:<letters>`、`space`、`enter`、`esc`、`bs`、`up`、`down`、`pgup`、`pgdn`。
  例：`wubi sim a a w t` 在第 4 码自动上屏 `工作`；加 `--no-auto-finalize` 后 `wubi sim --no-auto-finalize a a w t 2` 上屏 `工伤`。

## TSF 输入法（`wubi_tsf.dll`）

实现要点：

- 标准 TSF 接口（`ITfTextInputProcessor`、`ITfKeyEventSink`、`ITfCompositionSink`、`ITfEditSession`、
  `ITfContextComposition`、`IClassFactory`），不依赖微软私有 CLSID/接口。
- 自有 GUID：
  - CLSID：`{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}`
  - LanguageProfile：`{c3a7e5d1-4b92-4e68-9a1f-7d2c6e8b0f34}`（简体中文 `0x00000804`）
- 码表定位（DLL 进程内只加载一次）：环境变量 `WUBI_YAML`/`WUBI_TABLE` → DLL 所在目录的 `wubi.yaml`/`wubi.yml`
  → exe 所在目录 → 当前目录 `data/` → 当前目录。TSF 不做 `.lex` 回退。
- 候选窗为不抢焦点的 Win32 弹出窗口（`WS_EX_NOACTIVATE`，`WM_MOUSEACTIVATE` 返回 `MA_NOACTIVATE`），
  定位在光标/选区附近；默认横向单行、白底细灰边、灰序号黑字，选中与悬停使用浅蓝高亮。
  文字按实际字体测宽，长文本在工作区宽度不足时省略；窗口在屏幕边缘左移、上翻或限制到显示器工作区。
  右侧固定 `‹` / `›` 翻页、`☺` 打开 Windows 系统表情、`▾` / `▴` 展开/收起。
  展开后从当前键盘页起最多取 36 个候选，按可用空间多行显示（最多六行候选），剩余候选仍可翻页访问。
  鼠标点击复用数字选词语义（拼音/组词暂存，独立五笔直接提交），滚轮上下翻页；过期点击不会选中新查询。
  键盘 `1`～`9` 仍只选当前设置页内候选，展开不改变每页数量；上/下、PgUp/PgDn、空格、回车、ESC、退格保持原行为。
- 五笔单独组字时保留四码自动上屏、第五码顶屏与数字选词直接上屏的设置行为。
- 首字母 `z` 在能够匹配拼音或用户词首字母时参与混输，否则交给应用；组字后仍可按设置作为五笔通配符。
- 发布配置：`opt-level="z"`、LTO、`codegen-units=1`、`panic="abort"`、`strip="symbols"`；
  当前 `wubi_tsf.dll` 1b 工作区 release 构建实测 **6,648,832 字节（约 6.3 MiB）**，其中嵌入了约 5.7 MB 的英语词表/释义/IPA 数据作为服务不可用时的本地回退。

### 每用户词库服务（`wubi-lexd.exe`）

- 独立常驻进程只服务当前用户的命名管道 `\\.\pipe\WubiIME.Lex.<当前用户 SID>`；管道使用当前用户/SYSTEM 私有 SDDL、拒绝远程客户端，客户端连接后校验 owner SID，不注册 SYSTEM 服务。
- 服务提供内置英文词库的 IPA、中文释义和中文→英文精确反查；1b 进一步把五笔/拼音/联想查询、分页/probe 实现为服务端有界查询会话，服务按配置懒加载并在关闭混输/联想时释放数据，每秒轮询用户码表并递增 generation。个人/行业/基础 `.mldict` 层、候选窗、按键路由和设置仍留在 TSF/本地。协议带版本握手、能力位、`Ping`、批量/查询请求、长度/数量上限和错误码；每次候选窗刷新用一次批量请求取回全部可见英文/反查注解，服务不记录用户输入内容。
- TSF 在 `Activate` 时后台按需启动 DLL 同目录的 `wubi-lexd.exe`；查询使用 50 ms 短超时，服务未运行、二进制缺失、超时、版本不匹配、会话失效或异常时自动重配（一次）并回退本地数据，保持既有显示格式不变；失败后打开 1 秒熔断避免按键持续等待。协议 v2 与当前 1b 本地构建/安装验证完成、尚未提交/发布且真实桌面待验收状态见 [`docs/LEXICON_SERVICE_PLAN.md`](docs/LEXICON_SERVICE_PLAN.md)。
- 1c release 基准（工作区新增 `crates/wubi-lexd/examples/bench.rs`、`scripts/bench-lexd.ps1`，不进入安装包；未提交、未发布）：4 宿主私有内存代理约 1,001.2 MiB（本地）降至 325.0 MiB（服务模式含服务进程，约 -67.5%，单宿主多约 18.7 MiB）；本地 `y` 首键 22.1/24.8 ms（P50/P95），服务管道 `y` 首键 38.2/40.7 ms、翻页约 10.7 ms，接近 50 ms 预算。阶段 2 将优先缓存候选/注解并延迟分页；1c 未引入紧凑二进制缓存或 mmap，完整测量和结论见 [`docs/LEXICON_SERVICE_PLAN.md`](docs/LEXICON_SERVICE_PLAN.md)。

### 拼音组词与用户词

- 开启拼音混输后，无需切换模式即可输入五笔、全拼、简拼、全简混拼。内置拼音词库按实际音节建立共享前缀索引，
  每个音节可输入全拼或一个首字母；末尾音节也支持未输入完的前缀，不展开全部混拼组合。
  例如 `sh` / `shanghai` → “上海”，`zg` / `zhongguo` / `zhongg` / `zguo` → “中国”；
  候选按精确五笔 → 精确用户词首字母 → 完整拼音匹配（含简拼、混拼）→ 五笔前缀 → 用户词前缀 → 拼音前缀排序并去重。
- 数字键或鼠标选中拼音候选后，文字暂存在候选窗编码区，不立即提交文档；可以继续输入拼音并选字。
  空格一次提交暂存文字与当前候选，也可在选字后直接按空格提交暂存整词。
- 例如：`ni` → 数字选“你” → `zai` → 空格，提交“你在”；之后可用 `nz` 召回。
  首字母取自所选读音的每个音节（`zhong guo` → `zg`，不是 `zhg`），支持 2～32 音节的用户词组。
- 退格先删除当前编码；当前编码为空时，退格撤回最后一个暂选并恢复其编码及编码输入模式，包含从英文内联模式撤回的情况。
  Esc 或外部组字终止取消整段，不学习。标点沿用现有行为，提交整段选词后输出标点；回车仍遵循原设置。
- 候选数设置是每页数量（1～9），不是总候选上限。PgUp/PgDn 翻页，上/下跨页移动；数字对应当前页编号，空格提交高亮候选。
  精确五笔占满首页时，用户词和内置拼音仍可在后续页选择。
- 仅在最终提交时学习。用户词与旧调频记录共存于 `%APPDATA%\WubiIME\pinyin_learning.txt`，沿用失焦/停用时保存，
  不改基础五笔 YAML 码表。读音首字母随候选保留，多音字不按默认读音反推编码；只有读音完整已知的拼音选词才生成用户词组。
  缩写候选不抢占精确五笔候选，五笔候选之间的顺序不因学习改变；关闭拼音混输后不召回。
  新读取器兼容旧调频行；回退旧版本前请备份学习文件，旧版重新保存可能丢弃新增用户词记录。
- 若完整拼音在第四键与五笔精确码冲突，可关闭混输四码自动上屏（`WubiAutoFinalizeForMixEnable`），原默认设置不变。
  本功能已覆盖索引、核心状态机与 TSF 文档操作测试；真实拼音词库测试无需本地五笔 YAML，但真实五笔混输集成测试仍需要该文件。
  真实应用中的候选窗、空组字区及磁盘保存时机仍需桌面实测。

### 中英文混输（默认五笔优先）

- `wubi-lex::english::EnglishLexicon::builtin()` 在编译时嵌入经项目所有者明确授权（仅限英语）采用的 `qingjian-dicts` 英语数据（commit `cabc206567880290f949da7164de9f09f872a352`）：94,568 条词表（v1.0.2，词频与惯用大小写）、44,924 条中文释义（v1.0.1，LLM 生成、约 170 条人工改写）和 117,470 条 IPA（v1.0.0，CMUdict 规则转换），另保留原手选清单中缺失的 10 个技术词（无词频/释义/音标）。数据来源、哈希、独立许可（`MIT AND CC-BY-SA-4.0 AND GPL-3.0-or-later`、`CC-BY-SA-4.0`、`BSD-2-Clause`）及修改记录见 [`crates/wubi-lex/data/english/README.md`](crates/wubi-lex/data/english/README.md) 和 [`licenses/qingjian-dicts-NOTICE.txt`](licenses/qingjian-dicts-NOTICE.txt)；运行时不下载或读取第三方词典，也不访问个人数据。
- `has_prefix` / `exact` / `lookup` / `gloss` / `ipa` / `reverse_lookup` 提供大小写不敏感的前缀、完整词、限量候选、内置中文释义/音标查询，以及由同一份 `glossary-zh.tsv` 懒构建的中文→英文精确反查。前缀补全先给精确词，再按词频（wordfreq Zipf×1000）降序、匹配键升序，单次最多 8 条；个人词库无词频，保持字典序。反查以存储的中文释义精确匹配，英文词同样按词频降序、键升序取首词。小写匹配键与惯用拼写（如 `ChatGPT`、`OpenAI`）分别保留；查询本身不改变用户输入大小写，也不决定中英文优先级。`an` 是英语完整词，默认仍先选中文。
- 词库快照按小写键排序、去重；非法词条整批拒绝，支持 1～64 字节英文单词，可含撇号和连字符，以字母部分匹配，个人词库最多 10000 条。错误信息不回显词条；索引不记录输入、不学习、不写磁盘。
- 五笔优先模式下，无中文候选且没有暂选拼音时按空格提交原文，不自动补全；候选窗仍提供按词频排序的英文前缀补全供数字或鼠标显式选择。智能优先/英语优先模式下前缀补全会排在原文前（原文仍在末尾可选）。有效五笔四码仍按原规则处理，英文前缀不延迟上屏或第五码顶屏；冲突时可用临时英文模式。
- 开启设置中的双语释义（`BiGlossEnable`，默认关闭）后，英文候选在所有显示模式下都以 `IPA · 中文释义` 显示内置 IPA 与中文释义（如 `/kəmˈpjutɚ/ · n. 电脑`），中文候选在 `.mldict` 未命中时按内置反查显示 `词性. English · IPA`（如 `n. computer · /kəmˈpjutɚ/`）；缺少 IPA 或释义时跳过该字段，仍受样式字符上限截断；关闭时不显示注解，不影响候选和输入。`.mldict` 命中的词条及其义项仍优先覆盖内置结果。原有的 Ctrl+数字/点击译词开关在无 `.mldict` 时也可提交内置反查显示的首词，未显示出的第二候选不会作为隐藏义项提交。该机器生成/规则转换数据不构成人工审校词典，路线图 P2 仍未验收。
- 在常规页选择五笔优先、智能优先或英语优先；仅后两种可启用英文前缀保护。惯用大小写、追加空格与学习默认关闭。个人词库 `%APPDATA%\WubiIME\english.txt` 为 UTF-8 每行一词，导入替换原表。学习仅针对明确用数字或鼠标选中、成功写入且通过输入范围检查的英文词，不记录普通空格兜底。
- 定向回归（纯内存，无桌面或配置操作）：`cargo test -p wubi-lex --offline english::tests`、`cargo test -p wubi-ime-core --offline english_`、`cargo test -p wubi-tsf --offline english_candidate`、`cargo test -p wubi-tsf --offline chinese_candidates_use_embedded_reverse`。

### 本地词语联想

- `wubi-lex::AssociationIndex` 从有效五笔快照（含用户覆盖层）与可选本地拼音词库构建独立文字前缀索引，不修改编码候选排序、不联网、无新增依赖。
- `suggest("中国", true, 5)` 仅返回“人”“人民”等后续文字，不重复已输入的“中国”；按 rank、文字排序并去重。
  各源的 rank 数值直接比较（用户覆盖层可能从 0 开始），仅作确定性基线，不代表跨库词频或编码输入优先级。
  第二个参数允许单字触发；关闭后“中”不触发，但“中国”仍可返回单字后续“人”。非纯中文词条及触发文字不参与。
- 索引每词只保存一份，查询用二分定位前缀范围，再选取指定数量的结果；不展开所有前缀组合。词库变更后须重建并随快照一起切换。
- 中文上屏后，按数字或点击选择后续文字，多页时用 `+` / `-` 或滚轮翻页。继续打字母开始新编码，空格或 Esc 关闭联想，不追加文字。
- 设置 → 词语联想：默认开启联想、连续联想和单字触发，默认每页 5 项。学习联想默认关闭；开启后将相邻词对及次数保存在本地，可单独清除。新版备份包含这些记录，恢复旧版纯码表备份不改动学习记录。请妥善保管备份。
- 定向回归：`cargo test -p wubi-lex --offline association::tests`；使用内存词库覆盖后续文字、单字触发、去重、数量限制、Unicode、合并词库和覆盖层快照更新。

### 构建与测试

```powershell
cargo test --offline
cargo test -p wubi-settings --example generate_icon --offline
cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai --offline
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke.ps1 -DllPath target\release\wubi_tsf.dll
```

### 统一截图与全局快捷键

- 常驻 `wubi-ai.exe` 服务通过 Windows `RegisterHotKey` 注册截图快捷键（默认 **Ctrl+Shift+F2**，在“截图识别”页修改，支持 F1–F24，重启常驻服务生效），使用防连发标志及会话防重入，避免重复框选；不使用全局键盘钩子。
  旧版本保存的默认 Alt+A 会按旧默认迁移到 Ctrl+Shift+F2，其他自定义组合保留。注册失败时托盘提示所选快捷键不可用，右键仍可选择“统一截图”，不抢占其他程序的快捷键。
- 框选后在选区旁显示浅色高对比工具栏，按显示器 DPI 缩放、在工作区内换行／上翻，支持多屏负坐标。
  同一次内存截图可选择识字、翻译、表格、文字问答、视觉问答、原位翻译、复制图片、另存图片或取消；处理结果仍需明确点击“复制”才写入剪贴板。
- 标注编辑器把背景、图片、拖拽预览和提示离屏合成后单次呈现，拖动时只刷新新旧预览覆盖区，不再整窗擦除重画；工具栏、文字输入、撤销和确认导出行为不变。
- 托盘的剪贴板图片入口或 `--screen clipboard` 仅在主动调用时读取 24/32 位 RGB DIB，不监视剪贴板。小图 OCR 按短边自动放大，最高 4 倍，不改变复制或另存的原图。
- **原位翻译**：启用 AI 助手，配置 PaddleOCR-VL 模型与投影和翻译模型。使用 Spotting 定位后逐行翻译，以近似背景色和文字色绘回矩形区域；可切换原图／译图、置顶、复制或保存当前图片。斜排、纹理背景与过长译文可能出现偏差或省略。
- 先编辑问题框再选择问答方式。**文字问答**只把 OCR 文本及问题传给本地 AI 服务。**视觉问答**直接把图像交给本地 mtmd，不依赖 OCR。启用 AI 助手，在 AI 指令中选择 Qwen3.5-9B GGUF，在截图识别中另选配套的 Qwen 视觉投影 mmproj（不是 Paddle 的投影）。可提问“概括图表趋势”“解释这个报错”或“生成绘画提示词”。
- 热键和托盘复用独立截图进程，按需加载 OCR 权重及投影，每次新建推理上下文，空闲约 60 秒释放缓存。视觉问答切换前释放 OCR，问答结束释放视觉模型。根据当前空闲显存选择 GPU 或 CPU；显存不足时 CPU 可能较慢。命令行单次模式退出时释放资源。
- 图片默认只在内存中，不自动保存、不上传、不写日志。只有明确点击“复制图片”或在“另存图片…”对话框确认后才输出；另存默认使用 PNG，也可输入 `.bmp` 扩展名导出 BMP，覆盖已有文件需确认。
  PNG 为无损 RGB，使用无压缩 DEFLATE 块（文件可能较大），不附带路径、时间或识别文字等元数据；编码限制为单边最多 16384 像素、总计最多 4000 万像素，不引入新依赖。
  复制／另存不依赖 AI 模型；取消另存仍保留当前快照。Esc 关闭会话，推理期间会请求取消并等待工作线程收尾。
- 可独立运行 `wubi-ai.exe --screen unified`；保留原有 `--screen ocr`、`--screen translate`、`--screen table` 直接模式与托盘入口。
  更新二进制后需重新启动常驻服务才能使用新增的 OCR 文字问答请求；旧服务收到该请求会安全拒绝，界面提示重新启动。

仅使用合成数据且不操作真实桌面焦点／剪贴板／系统配置的离线回归，可在上述 `cargo test --offline` 后附加以下过滤参数（不修改测试预期）：

```powershell
cargo test --offline -- `
  --skip old_lexicon_counts_and_samples --skip new_lexicon_counts_and_samples `
  --skip yaml_roundtrip_preserves_every_code_and_order --skip chs_pinyin_counts_and_samples `
  --skip real_pinyin_sessions_without_local_yaml --skip real_mixed_input `
  --skip multiline_edit_selection_shows_translation_button `
  --skip keyboard_switches_categories_and_never_leaves_focus_on_a_hidden_control `
  --skip native_drag_preserves_position_focus_and_cancels_without_clicks
```

PNG 定向回归（合成像素、独立校验 CRC／Adler、存储块边界及 RGB 行序，无文件输出）：

```powershell
cargo test -p wubi-ai --offline screen_png::tests
cargo test -p wubi-ai --offline screenshot::tests
```

默认忽略的真实 OCR 模型推理测试不应在此回归中启用。新增截图回归只使用合成 RGB、内存编码、纯布局、模拟会话和协议数据；不会实际注册快捷键或调用截图、复制、保存对话框。
真实桌面的快捷键冲突、混合 DPI 显示、文件对话框及模型效果仍需人工验收；测试／构建通过不代表已安装、部署或发布。

### 安装 / 卸载（需要管理员权限）

```powershell
powershell -ExecutionPolicy Bypass -File install\install.ps1
# 可选参数: -DllPath <dll> -TablePath <yaml> -SettingsPath <exe> -LexdPath <exe> -InstallDir <安装目录>
powershell -ExecutionPolicy Bypass -File install\uninstall.ps1
```

`install.ps1` 的改动（仅此机器，幂等）：

- 复制 `wubi_tsf.dll`、`wubi-settings.exe`、`wubi-lexd.exe`、`wubi.yaml`、`assets/wubi-roots.jpg` 与 `assets/mulong.ico` 到 `%ProgramFiles%\WubiIME\`（可用 `-InstallDir` 自定义）。
  信息栏的字根表按钮按实际加载的 DLL 目录打开 `wubi-roots.jpg`，不依赖原始图片路径或当前工作目录。
- 注册每用户启动项 `HKCU\...\Run\WubiIME.Lex`（以普通用户权限启动 `wubi-lexd.exe`）；TSF 仍可在启动项缺失时按需后台拉起并回退本地。
- 写入注册表：
  - `HKLM\SOFTWARE\Classes\CLSID\{CLSID}\InprocServer32`（`ThreadingModel=Apartment`）
  - `HKLM\SOFTWARE\Microsoft\CTF\TIP\{CLSID}` 及 `LanguageProfile\0x00000804\{Profile}`（`Description=牧龙五笔`, `Enable=1`，`IconFile` 为安装目录的 `mulong.ico` 绝对路径，`IconIndex=0`）
  - `Category\Category\{cat}\{CLSID}` 与 `Category\Item\{CLSID}` 下的 TSF 类别子键
- 安装后到 **设置 → 时间和语言 → 语言 → 中文 → 选项 → 键盘** 添加“牧龙五笔”，用 `Win+Space` 切换；
  若未立即出现，注销/重新登录或重启 `ctfmon.exe`。

`uninstall.ps1` 在删除上述注册表键前停止 `wubi-ai`/`wubi-lexd` 进程、移除 `WubiIME.AI`/`WubiIME.Lex` 启动项，并读取已注册的 DLL 目录，清理其中的安装文件（包括 `wubi-lexd.exe`、品牌 ICO、字根图与旧二进制备份），仅在目录为空时删除目录，保留无关文件。
也可用 `-InstallDir <安装目录>` 显式指定；无注册信息时默认 `%ProgramFiles%\WubiIME\`。

## 已知限制与未验证项

- **TSF 激活路径未能在本机运行环境中验证**：本会话中 `ITfKeystrokeMgr::AdviseKeyEventSink`
  对任何 `ITfKeyEventSink` 都返回 `E_INVALIDARG (0x80070057)`（包括用 C# CCW 实现的标准 sink，
  以及 ThreadMgr 正常 `Activate` 返回有效 tid 的情况），因此 `TextService::Activate` 在此环境无法成功。
  `scripts\smoke.ps1` 会做 COM 对象级检查并在激活处输出 `SKIP`；真实桌面会话下的按键接收、组字、候选窗需安装后实测。
- 候选窗已覆盖布局、命中、原生鼠标消息及核心选词回归；真实应用中的编辑区焦点、系统表情插入、滚轮投递和多显示器显示效果仍需桌面实测。
  当前未执行安装、部署或发布；自动测试及构建通过不代表这些桌面路径已验收。
- 未实现微软私有扩展（云候选、EUDP/私有接口、微软用户词典格式）及 TSF 候选 UI 集成。
- 品牌图标已覆盖 Windows 原生 ICO 解码测试；选择器名称/图标、设置窗口标题栏在真实桌面中的最终显示仍需安装后人工验证。
  仅构建与测试不代表已安装，本次品牌更新不执行安装或发布。
- 候选排序按“权重/文档顺序 + 精确长度优先 + 按词去重”实现，**未声明与微软最终排序完全一致**。
- 首次按键需解析 YAML（534k 条约 0.65 秒）。
- `DllCanUnloadNow` 恒返回 `S_FALSE`（进程内保留窗口类与已加载码表）。
- 未提供 MSI/EXE 安装包，仅提供 PowerShell 安装脚本。

## 许可与数据

- 代码许可证见 `Cargo.toml`（MIT）。
- 英语词表、英→中释义和 IPA 数据来自 `qingjian-dicts`，按各自独立许可随 `wubi_tsf.dll` 和 `wubi-lexd.exe` 嵌入，并随安装包 `licenses\` 目录附带 NOTICE 与许可原文（见 [`licenses/qingjian-dicts-NOTICE.txt`](licenses/qingjian-dicts-NOTICE.txt)）；这些数据不属于 MIT 代码许可，再分发须保留署名、许可与对应源数据。
- 由微软 `ChsWubiNew.lex` 生成的 `data/wubi.yaml` 属于转换自系统自带数据的本地产物，
  **不要提交或再分发**（已在 `.gitignore` 中排除）。
