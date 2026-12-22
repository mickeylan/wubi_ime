# macOS 版五笔输入法（WubiInput）

用 InputMethodKit 外壳 + Rust 核心（`wubi-lex` / `wubi-ime-core`）实现的基础 macOS 输入法。
组字、候选、翻页、选词、全角标点等逻辑与 Windows 版共用 `wubi-ime-core` 的 `Session`，
通过 `crates/wubi-ime-ffi` 的 C ABI 供 Swift 调用。

## 组成

| 路径 | 说明 |
| --- | --- |
| `crates/wubi-ime-ffi` | 把 `Session` + 模式状态包装成 C ABI 的静态库（`libwubi_ime_ffi.a`） |
| `platform/macos/WubiInput/Sources/main.swift` | 预热码表、创建 `IMKServer`、状态栏，启动事件循环 |
| `platform/macos/WubiInput/Sources/InputController.swift` | `IMKInputController`：按键分发、marked text、`IMKCandidates` 候选窗、Shift 切换 |
| `platform/macos/WubiInput/Sources/StatusBarController.swift` | 菜单栏状态图标（中/英、标点、全角、候选数、自动上屏、回车行为、设置窗口、字根表、重载码表） |
| `platform/macos/WubiInput/Sources/SettingsWindowController.swift` | 独立设置窗口（混输、自动上屏、编码提示、标点、全角、候选数、回车行为、排序等） |
| `platform/macos/WubiInput/Sources/RootsWindowController.swift` | 五笔字型字根表窗口（显示 `assets/wubi-roots.jpg`） |
| `platform/macos/WubiInput/Sources/ConfigStore.swift` | 用 `UserDefaults` 保存基础选项，并同步给 Rust 引擎 |
| `platform/macos/WubiInput/Sources/LexiconStore.swift` | 进程级码表加载与重载 |
| `platform/macos/WubiInput/include/wubi_ffi.h` | Swift 导入的 C 头文件 |
| `platform/macos/WubiInput/Resources/Info.plist` | 输入法 bundle 声明（mode id `com.mulong.inputmethod.WubiInput.Wubi`） |
| `platform/macos/build.sh` | 构建 `target/macos/WubiInput.app` 并 ad-hoc 签名 |
| `platform/macos/install.sh` | 安装到 `~/Library/Input Methods`，码表放到 `~/Library/Application Support/WubiInput` |

## 码表

项目沿用 YAML 维护格式（`code: 候选…`），不提交码表文件。把 Windows 版生成的
`data/wubi.yaml` 放到以下任一位置：

1. 环境变量 `WUBI_YAML` 指向的文件；
2. `~/Library/Application Support/WubiInput/wubi.yaml`（或 `wubi.yml`）；
3. `WubiInput.app/Contents/Resources/wubi.yaml`。

`build.sh` 会在 `data/wubi.yaml` 存在时自动打进 bundle；`install.sh` 也会复制一份到
Application Support（已存在则不覆盖）。启动时会在主线程一次性解析码表；状态栏菜单的
「重新加载码表」会重新读取并替换到所有会话（正在组字的会话等组字结束后再切换）。

### 拼音混输词库（可选）

「五笔拼音混输」需要额外的拼音词库，放在与码表相同的查找位置（环境变量 `WUBI_PINYIN`
优先，其次 `~/Library/Application Support/WubiInput/`，最后 app 的 `Resources`）：

- `pinyin.lex`：Windows 的 `ChsPinyin.lex`（`IMED` 格式，直接从 Windows 复制即可）；
- 或 `pinyin.tsv` / `pinyin.txt`：UTF-8 文本，每行 `拼音<制表符>词`（也接受空格分隔），
  例如 `gongzuo	工作`，按行顺序作为候选频率。

没找到拼音词库时「五笔拼音混输」自动不生效，其余功能不受影响。混输候选的提示来自
`wubi-lex` 的编码互查索引（由当前码表生成）。

## 构建与安装

```bash
CARGO_OFFLINE=1 platform/macos/build.sh      # 产物：target/macos/WubiInput.app
platform/macos/install.sh                    # 复制到 ~/Library/Input Methods
```

安装后在「系统设置 → 键盘 → 输入法」里添加「五笔」。输入法列表的注册通常在注销并重新
登录后生效；之后可以用 Ctrl+Space 或输入法菜单切换到五笔。

## 按键行为

| 按键 | 行为 |
| --- | --- |
| a–z（Shift+字母也按编码处理） | 输入五笔编码（组字） |
| 1–9 | 组字时选词；非组字时按普通数字处理 |
| Space | 组字时上屏当前候选；非组字且全角时上屏全角空格 |
| Shift+Space | 开启对应选项后切换全角/半角 |
| Enter | 组字时按「回车键行为」选项处理（默认提交首个候选） |
| Esc | 取消组字 |
| Backspace | 退格；删空后取消组字 |
| ←/→/↑/↓ | 组字时移动候选选择 |
| PageUp / PageDown | 翻页 |
| 短按 Shift | 中/英文切换；组字时左 Shift 转临时英文，右 Shift 提交当前候选并切英文 |
| Ctrl+. | 中/英文标点切换（选项开启时） |
| Caps Lock + 字母 | 非组字时作为英文大写透传 |
| 中文标点 | 词组选中后标点先提交已选词，再输出全角标点；数字后的 `.` `:` 保持 ASCII |
| Command / Control / Option 组合键 | 除 Ctrl+. 外不拦截，交给应用 |

候选窗使用 `IMKCandidates` 单行面板，候选后显示 `Session::hint` 的提示（编码互查），
支持鼠标点选；方向键选择会同步高亮。

## 状态栏菜单

菜单栏图标显示「中」/「英」（全角时带「·全」），菜单可以切换：

- 中/英文（无活动会话时修改默认模式）
- 中文标点、全角字符（作用于当前活动会话）
- 每页候选数 3–9
- 四码自动上屏
- 回车键行为（上屏首选候选 / 上屏原始编码 / 清除编码）
- 设置…（打开独立设置窗口）
- 五笔字型字根表（打开 `wubi-roots.jpg` 查看窗口）
- 重新加载码表、打开码表文件夹、退出

基础选项保存在 `UserDefaults`（`~/Library/Preferences/com.mulong.inputmethod.WubiInput.plist`
的 `config` 键），通过 `wubi_ime_core::config::Config` 的选项名生效。

## 设置窗口与字根表

- 菜单栏「设置…」打开独立窗口，可调整：五笔拼音混输、四码自动上屏、混输时四码自动上屏、
  拼音候选显示五笔编码、五笔候选显示拼音、数字后 `.` `:` 保持半角、Shift+Space 切换全角、
  Ctrl+. 切换中英文标点、候选分组、候选去重、默认英文模式、每页候选数、回车键行为、候选排序。
  改动立即写入 `UserDefaults` 并同步到当前及新会话。
- 菜单栏「五笔字型字根表」打开缩放显示 `assets/wubi-roots.jpg` 的窗口（图片由 `build.sh`
  打进 app 的 `Resources`；也可通过 `WUBI_ROOTS` 或 Application Support 目录覆盖）。

## 尚未实现 / 未验证

- 未移植：用户词典、自学习、英汉互查/双语注释、AI 功能。
- 全角大写字母（Caps Lock）尚未转换，仍按选项透传；标点按实际字符判断（依赖当前键盘布局
  产生的 ASCII 字符）。
- 候选窗点击选词、Shift 切换、标点/全角等逻辑经过 FFI 单元测试和编译验证，
  **系统级真实输入链路需要在安装后由用户在桌面会话中验证**。
- 码表首次加载是同步解析 YAML，每个进程只加载一次；大码表会有一次启动延迟。
