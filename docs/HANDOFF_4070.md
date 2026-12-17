# 牧龙五笔交接与 4070 测试指南

更新时间：2026-12-17（Asia/Singapore）

本文件用于把工作区交接回 RTX 4070 机器继续开发与真机测试。它记录当前代码基线、已验证范围、未完成工作与阻塞项。路线图 checkbox 继续保持未勾选；合成测试、构建成功和安装包校验都不等于真机验收。

## 1. 当前基线

- 分支：`main`
- 远端：`git@github.com:mickeylan/wubi_ime.git`
- 上一提交：`42b777d1b4ad479228fa6585d6e411d7ca8d3370`（`Fix screenshot sessions, expand annotation and add mldict tools`）
- 工作区基线：本轮改动提交后以 `git log -1` 为准。
- 已验证测试：

```powershell
cargo test --workspace --offline -- --test-threads=1
```

最近结果：`609 passed, 0 failed, 1 ignored`（最后加入的是 P5/P6 设置页测试：`wubi-settings` 66 单元 + 3 品牌 + 8 安装脚本；`wubi-tsf` 86；`wubi-ime-core` 55 + 2；其余词典/CLI/学习记录测试均通过）。`git diff --check` 无输出。

最近构建的基础安装包（未安装、未写注册表）：

```text
target\nsis\out\mulong-wubi-0.1.0-setup.exe
4,095,322 字节
SHA-256: a0d7c576ec59d360e95558b01179a4399e1c53a6898097aeec9eac464c44708d
```

7-Zip 测试：`Everything is Ok`，25 个文件。安装包未签名，且没有真实安装、卸载、覆盖升级或多账号提权验收。

### 工作区代码结构（本轮新增/修改）

- `crates/wubi-lex/src/mldict.rs`、`mldict_store.rs`、`mldict_layered.rs`、`mldict_import.rs`
  - `.mldict` v1、TSV/CSV/TXT/Rime/CC-CEDICT 解析、只读映射三层、原子更新/备份/恢复、后台导入和取消。
- `crates/wubi-lex/src/learning.rs`
  - 本地学习记录、TSV 导出、收藏/掌握状态、`.bak` 恢复、20,000 词上限。
- `crates/wubi-tsf/src/glossary.rs`、`learn_sink.rs`、`engine.rs`、`settings_store.rs`、`state.rs`
  - 双语释义查询与显示模式、Ctrl+数字/Ctrl+Shift+数字选择译词、点击译词、默认关闭的学习记录异步写入。
- `crates/wubi-settings/src/main.rs`
  - 外观页双语开关/路径/模式/选择方式；新增“语言学习”页和“词典管理”页。
- `crates/wubi-cli/src/main.rs` 与 `crates/wubi-cli/tests/*`
  - `wubi mldict build/import/verify/query/layered-query/export/inspect/restore`
  - `wubi learning --store PATH record/list/favorite/master/export/clear/stats`
- `docs/MLDICT.md`：词典格式、CC-CEDICT 离线转换与许可说明。
- `docs/BILINGUAL_ROADMAP.md`：P0–P11 路线图与已完成增量记录。

## 2. 已实现但仍需真机确认的部分

### P2 词典工具

- 可离线读取用户自行提供的本地 CC-CEDICT 文本（`--format cedict`）；不联网、不自动填许可证、不伪造词性/音标/例句/五笔码。
- 支持 TSV、CSV、TXT、Rime 显式子集和 `.mldict` 导入导出；格式错误包含行号，防覆盖、坏哈希和截断。
- **没有**可发行的 1,000/1 万/5 万/20 万+ 真实词库，未经真实 CC-CEDICT 文件验证，也没有许可质量台账。

### P3 双语候选

- 默认关闭的 `BiGlossEnable`、可选本机 `BiGlossPath`、四种显示样式（简洁/标准/详细/编码学习）已实现并有合成测试。
- 关闭或缺词典时不影响候选顺序、选词、翻页、四码上屏和联想页。
- 详细模式最长 160 字符，可能拉宽候选窗口。
- **未完成**：传统“独立末尾区域”、横向/纵向布局选择、字体/字号控件、高 DPI（100–200%）和浅/深主题真实截图；还需在真实桌面回归精确五笔顺序。

### P4 双语交互

- 默认关闭的 `BiGlossCtrlSelect`、`BiGlossMouseSelect`。
- `Ctrl+1..9` 提交第一义项英文，`Ctrl+Shift+1..9` 尝试第二义项；点击右侧译词槽才触发；关闭时对应按键/点击完全透传，鼠标关闭不回退为选择中文。
- 译文提交在编辑会话写锁内重新校验候选、词典、焦点、敏感域和上下文。
- **未完成**：英文连续空格/大小写的新规则（现有 `english_space`/`english_case` 是原英文输入功能，需确认是否统一）、代码/URL/邮箱保护、退格恢复、未命中逐键真机对照、恢复默认全项验证。

### P5 词典管理

- CLI 已有 `inspect`（只读映射元数据/覆盖率/哈希）和 `restore`（校验 `.bak` 后原子回滚）。
- 设置窗口新增第 10 页“词典管理”：查看当前词典、选择词典、选择本地更新源后确认更新（保留 `.bak`）、恢复上一版、导出 TSV（不覆盖）。拒绝 UNC/网络、坏源、同路径；不联网、不后台扫描、不删除词典。
- **未真实验收**：打开/保存/确认/错误对话框没有人工点击；大词典在设置窗口同步打开展示或导出时可能短暂卡顿；没有后台线程化。
- **未完成**：三层词典（个人/行业/基准）的启停、排序与优先级管理，冲突来源/覆盖关系显示，个人词典删除确认与备份，许可证/权限/磁盘满/版本不符的统一错误引导。

### P6 学习记录

- 学习库默认关闭 `BiLearnEnable`，路径 `BiLearnPath` 默认 `%APPDATA%\WubiIME\learning.json`；只保存词条、时间、来源类型、粗粒度应用类别、接触次数、收藏和显式掌握，不保存完整上下文、窗口标题和密码域内容。
- TSF 仅在上屏成功后且可证明非密码/敏感域时记录；后台有界队列写入，队列满或磁盘失败不影响上屏。
- 设置窗口新增第 9 页“语言学习”：开关、统计、导出 TSV（不覆盖）、确认清除 30 天前、确认清除全部。
- CLI 提供 record/list/favorite/master/export/clear/stats；主文件损坏可从 `.bak` 恢复，无有效备份时保持损坏文件不动；20,000 词上限明确报错。
- **未完成**：收藏/取消收藏、搜索、手动标记掌握的界面按钮；按应用暂停/排除；真实保存/确认对话框和 TSF 输入真机验收；当前设置页只显示默认学习路径（手动改 `BiLearnPath` 时需额外核对）。

### 其他已有改动

- 本提交前的截图会话修复、标注增强、AI 模型管理等已在原提交中；本轮检查仍以当前工作区为准。
- 尚未真机确认：截图悬浮窗多显示器/DPI、托盘、微信 4.2.1.11 手动复制翻译、截图自动保存和钉图。

## 3. 未完成路线图与硬阻塞

| 阶段 | 状态 | 具体缺口 / 阻塞 |
| --- | --- | --- |
| P1 | 未验收 | 大文件后台导入已有库级/CLI 进度与取消；没有真实 GUI/TSF 导入进度、CLI Ctrl+C 处理、真实 20 万词 GUI 压力；`.mldict` revision 未持久化；Rime/CC-CEDICT 未进入 `ImportJob`。 |
| P2 | 未验收 | 缺真实 1000/1 万/5 万/20 万+ 词库、来源/版本/许可记录、音标英式/美式区分、难度分级、个人覆盖统计、质量抽检。CC-CEDICT 官方要求人工获取并确认署名/相同方式共享许可，不能用脚本自动抓取。 |
| P3 | 部分 | 五种模式中“传统独立末尾区域”未做；布局/字体/DPI/主题截图未验收；真实 1000 词库前置未满足。 |
| P4 | 部分 | 英文连续空格、句首/句号大写、专有名词、有意多空格、退格恢复、代码/URL/邮箱保护未统一；真实应用逐键对照和游戏聊天真机记录未完成。 |
| P5 | 部分 | 三层启停/排序/冲突、删除隔离、GUI 大文件后台化、真实对话框和错误引导未完成。 |
| P6 | 部分 | 界面收藏/搜索/掌握按钮、按应用暂停/排除、真实 TSF 输入和性能隐私验收未完成。 |
| P7 | 阻塞 | 八个行业每个 500+ 条真实可追溯许可词库、五种命名风格数据/规则、抽检记录均未提供；禁止伪造。 |
| P8 | 阻塞 | 日/德/法/西/越/韩语言包、字体、真实翻译与输入辅助数据未提供；单语言驻留设计未实现。 |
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
cargo build --release -p wubi-tsf -p wubi-cli -p wubi-settings -p wubi-ai --offline
powershell -NoProfile -ExecutionPolicy Bypass -File install\nsis\build-installer.ps1 -Product base
```

可选本地检查安装包：

```powershell
& "C:\Program Files\7-Zip\7z.exe" t target\nsis\out\mulong-wubi-0.1.0-setup.exe
Get-FileHash target\nsis\out\mulong-wubi-0.1.0-setup.exe -Algorithm SHA256
```

GPU 包/真实安装/卸载/服务或注册表操作需要按原项目流程另行确认；本交接没有执行这些操作。模型文件不在仓库内。

### 4.2 建议真机测试顺序

1. **安装与升级**：在 4070 机器管理员安装最新基础包（或先按既有流程覆盖安装），确认覆盖安装保留用户数据、卸载项和类型库注册；重启使用中的程序后再测输入法。
2. **合成词典冒烟**：用 `wubi mldict build` 或工作区已有合成 TSV 生成临时 `.mldict`（不要打包进安装器），在设置“外观 → 候选窗口”选择并开启双语释义；检查四种显示模式、候选顺序/翻页/数字上屏不变。
3. **双语交互**：用含两义项的词条测试 `Ctrl+1`、`Ctrl+Shift+1`、点击译词，然后关闭各子开关确认透传；在记事本、浏览器、代码编辑器、微信/游戏聊天逐键记录。
4. **词典管理**：设置“词典管理”选择、更新、恢复、导出；用损坏/缺失/同路径文件确认错误提示且不覆盖目标；观察大词典操作是否卡顿。
5. **学习记录**：保持默认关闭确认无文件写入；开启后正常输入、译词上屏，检查“语言学习”页统计、导出、清除 30 天前/全部；验证密码框不记录；测试 TSF/CLI 对同一路径的写入。
6. **P9/P10 前置**：补齐合法真实词库、行业/多语数据与本地模型后，再按 `docs/ROADMAP.md` 和 `docs/BILINGUAL_ROADMAP.md` 做 RTX 4070 实测；P10 通过前不要启动 P11 原第四阶段。

### 4.3 后续开发优先级建议

1. 先做 P5 三层词典启停/排序/冲突和后台化，确保 20 万级词典不阻塞真实输入。
2. 完善 P6 界面收藏/搜索/掌握、按应用排除及真实 TSF 隐私验收。
3. 补 P3 传统独立末尾区域、布局/字体/DPI/主题截图和 P4 英文规则/逐键透传。
4. 等用户提供合法真实的行业/语言数据后再实现 P7/P8，禁止用合成或机器编造数据冒充。
5. 最后接 P9 生成流程，完成 P10 真机矩阵后再评估 P11。

## 5. 安全与操作约束

- 不联网抓取 CC-CEDICT 或行业词库；不修改相邻 `../llama.cpp`、`../qingjian` 仓库。
- 不把模型、微软衍生词库、`data/wubi.yaml`、`.lex`、`target/`、`.rscode/` 提交。
- 不在未授权情况下执行安装、卸载、重启、停止服务、加载真实模型、真实桌面截图或剪贴板读取。
- AI 选区只读取用户明确请求的元数据/复制内容；密码框与敏感域 fail-closed，不记录上下文。
- 路线图功能 checkbox 只有附真实验收记录才改为 `[x]`；当前全部保持未勾选。
