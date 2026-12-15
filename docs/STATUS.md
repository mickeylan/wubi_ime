# 开发进度（截至 2026-12-15）

整体：代码约 85–90%，端到端可用性未验证。

## 已完成

| 部分 | 说明 | 验证 |
| --- | --- | --- |
| `wubi-lex` | `imscwubi` 只读解析与严格校验；YAML 解析/导出；候选查询（精确优先、前缀、按词去重、`z` 通配） | 9 个单元测试 + 3 个真实码表集成测试（含 YAML 全量往返）通过 |
| `wubi-ime-core` | 组字、候选、翻页、数字选词、空格/回车/ESC/退格、四码自动上屏、第五码顶屏重启 | 8 个单元测试通过 |
| `wubi-cli` | `query` / `stats` / `dump` / `sim` / `import-lex` | 实测：`sim a a w t` 上屏“工作”；`--no-auto-finalize ... 2` 上屏“工伤” |
| `wubi-tsf` | COM 工厂、`ITfTextInputProcessor`、按键 sink、组字 sink、编辑会话、候选窗、码表加载 | 3 个 COM 对象测试通过；release DLL 165,888 B |
| 冒烟脚本 | `scripts\smoke.ps1` | exit 0，9 项 COM 检查通过，激活一项 SKIP |
| 安装脚本 | `install\install.ps1` / `uninstall.ps1` | 只做了 PowerShell 语法检查，**未执行** |
| 文档 | `README.md`、`.gitignore`、`docs/analysis/ANALYSIS.md`（621 行，12 节） | |

数据：`data\wubi.yaml`，由 `ChsWubiNew.lex` 生成，534,113 条 / 199,405 个码 / 6,999,104 B，生成约 1.8 s，解析约 0.65 s。

## 未完成 / 未验证

1. **TSF 真实运行链路未验证（最大风险）。** `AdviseKeyEventSink` 在之前的环境返回 `E_INVALIDARG`，所以按键接收、组字上屏、候选窗显示都没跑过。
2. **安装脚本没执行过。** 注册表布局参照微软五笔 TIP（10 个 Category），但没实际安装验证。
3. **功能缺口**
   - 候选窗不支持鼠标点击。
   - 没有用户词典 / 自学习 / 云候选 / 设置界面 / 图标。
   - 候选排序不保证与微软一致（ANALYSIS.md 的 U3 仍未解决）。
   - 首次按键要解析约 0.65 s 的 YAML（可考虑后台预加载或二进制缓存，注意不要把 `.lex` 当维护格式）。
   - 没有 MSI/EXE 安装包。
4. **代码清理项**
   - `wubi-tsf` 的 `compute_anchor` 的 fallback 路径未在真实应用里验证。
   - 本目录还不是 git 仓库，没有初始提交（等用户决定）。
5. README 措辞问题：见 `CLAUDE.md`“待用户确认的措辞偏好”。

## 建议的下一步

1. 用户确认后运行 `install\install.ps1`，在记事本里添加“五笔复刻”并实测输入；失败时先看 `Activate` 的 HRESULT 和 ctfmon。
2. 如果真实会话里 `AdviseKeyEventSink` 仍报 `E_INVALIDARG`，再针对性排查（见 `CLAUDE.md` 的“已踩过的坑”）。
3. 通过后补：鼠标点选、码表加载加速、候选窗外观、用户词典。
4. 决定是否 `git init` 并提交。

## 关键验证记录

- `cargo test -p wubi-lex -p wubi-ime-core -p wubi-tsf --offline`：8 + 9 + 3 + 3 = 23 passed，0 failed。
- `cargo build --release -p wubi-tsf -p wubi-cli --offline`：成功；`wubi_tsf.dll` 165,888 B，`wubi.exe` 189,440 B。
- `scripts\smoke.ps1`：exit 0。
  - 通过：`DllCanUnloadNow`=S_FALSE、`DllGetClassObject` 正常 / 未知 CLSID（0x80040111）/ 未知 IID（E_NOINTERFACE）、`CreateInstance`、QI 各接口、`ITfThreadMgr::Activate`（tid=32）。
  - SKIP：`ITfTextInputProcessor::Activate` 报 0x80070057（环境限制）。

## 分析资料位置

- `docs/analysis/ANALYSIS.md`：对 `ChsWubiDS.dll` 及整套 CHS 输入法流程的分析结论、GUID 表、地址、复现命令。
- `docs/analysis/tools/`：分析用脚本（`lexdump.mjs`、`lexstats.mjs`、`pe.mjs`、`peinfo.mjs`、`guidscan.mjs`、`strxref.mjs`、`run.bat`、`runany.bat`、`scripts/DumpWubi.java`）。bat 里写死了 `D:\Java\openjdk-23.0.2`、`D:\dev_tools\ghidra`、`D:\temp\wubi`，换机器要改路径。
- 未复制（体积大且为微软二进制，仍在 `D:\temp\wubi\`）：`ChsEM.dll`、`ChsIFEComp.dll`、`ChsIME.exe`、`ChsProxyDS.dll`、`ChsWubiDS.dll` 副本，以及约 7 MB 的 `*.decompiled.txt` 反编译输出和 Ghidra 工程目录 `proj*`。需要时用 `run.bat` / `runany.bat` 重新生成。
