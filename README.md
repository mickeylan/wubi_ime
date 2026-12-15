# 五笔输入法复刻（Wubi IME Replica）

基于对 Windows 10 自带五笔（`ChsWubiDS.dll` / `ChsIME.exe` / `ChsWubi.lex` / `ChsWubiNew.lex`）的逆向分析，
用 Rust 独立复刻的五笔码表工具 + 最小 TSF（Text Services Framework）输入法。

分析资料见本机 `D:\temp\wubi\ANALYSIS.md`（不在本仓库内）。

## 组成

| Crate | 类型 | 说明 |
| --- | --- | --- |
| `crates/wubi-lex` | lib | 码表读取：YAML 码表（维护格式）+ 只读 `imscwubi`（`.lex`）导入/对照；候选查询与排序 |
| `crates/wubi-ime-core` | lib | 与平台无关的输入会话状态机：组字、候选、翻页、数字选词、空格/回车/ESC/退格、四码自动上屏 |
| `crates/wubi-cli` | bin `wubi` | 码表统计、查询、转 YAML、交互模拟 |
| `crates/wubi-tsf` | cdylib `wubi_tsf.dll` | 最小 TSF TIP：按键捕获、组字编辑会话、候选窗（键盘选择） |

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
生成耗时约 1.8 秒，首次读取解析约 0.65 秒。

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
  定位在光标/选区附近；键盘 `1`～`9`、上/下、PgUp/PgDn 选择，空格上屏首候选，回车按设置上屏，ESC 取消，退格删码。
- 四码且存在精确候选时自动上屏首候选；已满四码继续输入时提交当前首候选并以新字母重新组字。
- 首字母 `z` 不拦截（直接交给应用）；组字后 `z` 作为通配符。
- 发布配置：`opt-level="z"`、LTO、`codegen-units=1`、`panic="abort"`、`strip="symbols"`；
  当前 `wubi_tsf.dll` 实测 **165,888 字节（约 162 KB）**。

### 构建与测试

```powershell
cargo test -p wubi-lex -p wubi-ime-core -p wubi-tsf --offline
cargo build --release -p wubi-tsf --offline
cargo build --release -p wubi-cli --offline
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke.ps1 -DllPath target\release\wubi_tsf.dll
```

### 安装 / 卸载（需要管理员权限）

```powershell
powershell -ExecutionPolicy Bypass -File install\install.ps1
# 可选参数: -DllPath <dll> -TablePath <yaml>
powershell -ExecutionPolicy Bypass -File install\uninstall.ps1
```

`install.ps1` 的改动（仅此机器，幂等）：

- 复制 `wubi_tsf.dll` 与 `wubi.yaml` 到 `%ProgramFiles%\WubiIME\`
- 写入注册表：
  - `HKLM\SOFTWARE\Classes\CLSID\{CLSID}\InprocServer32`（`ThreadingModel=Apartment`）
  - `HKLM\SOFTWARE\Microsoft\CTF\TIP\{CLSID}` 及 `LanguageProfile\0x00000804\{Profile}`（`Description=五笔复刻`, `Enable=1`）
  - `Category\Category\{cat}\{CLSID}` 与 `Category\Item\{CLSID}` 下的 TSF 类别子键
- 安装后到 **设置 → 时间和语言 → 语言 → 中文 → 选项 → 键盘** 添加“五笔复刻”，用 `Win+Space` 切换；
  若未立即出现，注销/重新登录或重启 `ctfmon.exe`。

`uninstall.ps1` 删除上述注册表键和 `%ProgramFiles%\WubiIME\`。

## 已知限制与未验证项

- **TSF 激活路径未能在本机运行环境中验证**：本会话中 `ITfKeystrokeMgr::AdviseKeyEventSink`
  对任何 `ITfKeyEventSink` 都返回 `E_INVALIDARG (0x80070057)`（包括用 C# CCW 实现的标准 sink，
  以及 ThreadMgr 正常 `Activate` 返回有效 tid 的情况），因此 `TextService::Activate` 在此环境无法成功。
  `scripts\smoke.ps1` 会做 COM 对象级检查并在激活处输出 `SKIP`；真实桌面会话下的按键接收、组字、候选窗需安装后实测。
- 仅支持键盘选词；候选窗鼠标点击未实现。
- 未实现微软私有扩展（云候选、EUDP/私有接口、自学习/用户词典、TSF 候选 UI 集成、图标/设置界面）。
- 候选排序按“权重/文档顺序 + 精确长度优先 + 按词去重”实现，**未声明与微软最终排序完全一致**。
- 首次按键需解析 YAML（534k 条约 0.65 秒）。
- `DllCanUnloadNow` 恒返回 `S_FALSE`（进程内保留窗口类与已加载码表）。
- 未提供 MSI/EXE 安装包，仅提供 PowerShell 安装脚本。

## 许可与数据

- 代码许可证见 `Cargo.toml`（MIT）。
- 由微软 `ChsWubiNew.lex` 生成的 `data/wubi.yaml` 属于转换自系统自带数据的本地产物，
  **不要提交或再分发**（已在 `.gitignore` 中排除）。
