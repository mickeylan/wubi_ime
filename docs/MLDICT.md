# `.mldict` v1 与 TSV / CSV / TXT / Rime 转换

状态：P1 的格式闭环，已支持 TSV、CSV、TXT、Rime `*.dict.yaml`、本地
CC-CEDICT（头部 version 1/2）→ `.mldict` 以及 `.mldict` → TSV / CSV / TXT /
Rime / 标准五笔码表 YAML；新增 Windows 只读 `.mldict` v1 内存映射、
个人 > 行业 > 基础的分层精确查询，以及 CLI 后台导入与临时文件/备份/原子更新。
CC-CEDICT 只解析用户本地已有文件，不联网下载或抓取。
仍不含授权人工核验、GUI 词典管理和 Windows 真机大规模导入验收；
未测项不写成已通过。

二进制容器仍为 v1，布局与旧版完全一致。不带 `--format` 的 `mldict build` /
`mldict export` 仍按 TSV 工作，旧命令、旧 `.mldict` 文件和旧测试期望不变。

## 1. 输入格式

### 1.1 TSV（默认）

UTF-8，可有 BOM；第一非空行必须是固定表头，一行代表一个义项：

```text
zh	en	pos	pinyin	wubi	frequency	ipa	example
词典	dictionary	n	ci dian	ynma	1200	ˈdɪkʃənəri	A dictionary lists words.
词典	lexicon	n	ci dian	ynma	80	ˈleksɪkən	We compiled a bilingual lexicon.
学习	study	v	xue xi	ipnu	900	ˈstʌdi	We study offline.
学习	learn	v	xue xi	ipnu	800	ˈlɜːn	Learn one word a day.
```

字段规则：

| 列 | 必填 | 规则 |
| --- | --- | --- |
| `zh` | 是 | 中文词头，UTF-8，≤ 256 字节 |
| `en` | 是 | 英文义项，UTF-8，≤ 1024 字节 |
| `pos` | 否 | 词性，≤ 64 字节 |
| `pinyin` | 否 | 拼音，≤ 256 字节；是否带声调由数据自己标明 |
| `wubi` | 否 | 五笔编码，1–4 个 ASCII 字母 a–y（大小写均可） |
| `frequency` | 否 | 0–4294967294 的整数；空表示无词频（4294967295 保留） |
| `ipa` | 否 | 音标，≤ 512 字节；英式/美式可在数据中自行标记 |
| `example` | 否 | 例句，≤ 4096 字节 |

- 同一 `zh` 的多行会归为一个词头，义项顺序按输入顺序保留。
- 空行跳过；字段内不允许制表符、换行或其他控制字符，也不允许 U+FFFD 替换字符。
- 整个文件必须是合法 UTF-8；乱码、缺列、多列、非法词频、非法五笔编码都会带行号拒绝。
- TSV 不做引号/转义展开：字段就是原文字。

### 1.2 CSV

`--format csv`。固定 8 列且表头与 TSV 相同：

```text
zh,en,pos,pinyin,wubi,frequency,ipa,example
词典,"dictionary, abridged",n,ci dian,ynma,1200,,"A ""dictionary"" lists words."
学习,study,v,xue xi,ipnu,900,,We study offline.
```

- 按 RFC 4180 风格处理：字段可用一对 `"` 包住；字段内的 `,` 必须包住；
  字段内的 `"` 写成 `""`。引号必须出现在字段开头，闭合引号后只允许分隔符或换行，
  否则按行号报错。
- 支持 UTF-8 BOM、LF 与 CRLF；空行跳过。
- 引号内允许出现换行（解析后按记录起始行报告），但该换行的字段随后会作为
  控制字符被拒绝：一个义项不能跨行，避免把一条记录拆成两行。
- 错误按记录起始行报告，例如 `CSV line 2: expected 8 columns, found 2`、
  `CSV line 2: unterminated quoted field`。
- 表头也按 CSV 规则解析，允许加引号；缺列、多列、错表头都拒绝。

### 1.3 TXT

`--format txt`。无表头，便于手写和做双语对照表：

```text
# 以 # 开头的整行是注释
词典	dictionary
学习	study	xue xi	ipnu	900
```

- 每行 2–5 个制表符分隔字段，顺序固定为
  `zh`、`en`、`pinyin`、`wubi`、`frequency`。
- 第 3–5 列可省略或留空；省略后的列视为空。
- 空行跳过；只有行首 `#` 是注释，字段内的 `#` 是普通文字。
- 不做去空白、引号或转义处理；字段内不能有制表符或换行。
- 支持 UTF-8 BOM 和 CRLF；错误按物理行号报告，例如
  `TXT line 3: expected 2 to 5 columns, found 6`。
- `mldict export --format txt` 固定写 5 列：
  `zh	en	pinyin	wubi	frequency`。`pos`、`ipa`、`example` 不在 TXT 中。

### 1.4 Rime `*.dict.yaml`

`--format rime`。只识别常见的 `text` / `code` / `weight` 数据：

```yaml
---
name: wubi86
version: "0.1"
sort: by_weight
columns:
  - text
  - code
  - weight
...
词典	ynma	1200
学习	ipnu	900
```

规则：

- 只读取本地文件的 YAML 头（直到 `...` 行）和其后的制表符数据行。
  **不执行 YAML、不解析锚点/别名、不联网。**
- **不读取 `import_tables`**。出现该键时只在报告里注明“已忽略”，不会打开其中
  列出的文件；导出时也不会生成 `import_tables`。
- `columns:` 必须是块列表或 `[text, code, weight]` 内联列表；只接受
  `text`、`code`、`weight`，必须包含 `text` 和 `code`，重复列或未知列按行号拒绝。
- 数据行字段数必须与 `columns:` 完全一致；空行跳过；`text`、`code` 不能为空。
  字段原样保留，不做去空白或转义处理。
- `weight` 必须是 0–4294967294 的整数，空表示无权重。
- `--rime-code wubi|pinyin` 必须显式给出：`code` 填入 `Sense::wubi` 还是
  `Sense::pinyin`。不会根据内容猜。
- 同一 `text` 出现多行时只保留第一行，后续行计入“重复行”报告；不会把不同读音
  硬拼成新的英文义项。
- Rime 数据本身通常没有英文，不能直接变成 `.mldict`（`en` 是必填）。必须提供
  `--bilingual <file>`：按**中文精确匹配**取英文义项，再用 Rime 的 `code` 补空着的
  五笔/拼音字段、用 `weight` 补缺失的 `frequency`。双语表已有的值优先，不覆盖。
- 双语表支持 TSV/CSV/TXT；默认按扩展名 `.csv`/`.txt` 推断，其余按 TSV，
  可用 `--bilingual-format tsv|csv|txt` 指定。
- **不伪造翻译，也不把编码当英文**：双语表里没有的词头直接跳过，并在 stderr
  报告匹配数、未命中数和最多 8 个样例。一个都没匹配上时退出码为 1，不写输出文件。
- 没有任何“允许空英文”或“用编码代替英文”的开关。

示例报告：

```text
rime: 2 matched, 1 without English, 0 duplicate rows (of 3)
rime: note: `import_tables` was ignored (never opened)
rime: unmatched/duplicate sample: 未收录
```

### 1.5 CC-CEDICT（仅本地文件）

`--format cedict` 只解析用户本地已有的 UTF-8 CC-CEDICT 导出；**不联网、不下载、
不抓取、不读取相邻数据**。

```text
# CC-CEDICT
#! version=1
#! subversion=0
#! entries=3
#! date=2024-01-01
詞 词 [ci2] /word; term/vocabulary/
詞 词 [ci2] /phrase/
詞典 词典 [[ci2 dian3]] /dictionary/
```

- `#` 开头的整行是注释；`#! key=value` 里只读取 `version`、`subversion`、`entries`、
  `date`，仅用于 stderr 报告，不写进 `.mldict` 元数据。`version` 接受 1 和 2；
  缺失时报 `unknown`，不编造；其他版本按行号拒绝。
- 行格式为 `TRAD SIMP [pinyin] /sense/sense/`，也接受单汉字列 `词 [ci2] /.../`
  （视为 TRAD = SIMP）和 `[[pinyin]]` 写法。拼音去掉括号，保留数字声调，
  **不转写成 IPA**。
- 每个 `/.../` 义项成为独立的 `Sense::en`；义项内的 `;` **不拆分**，原样留在同一个
  `en` 中：`/word; term/vocabulary/` 是两条义项，第一条是 `word; term`。
- `pos`、`wubi`、`frequency`、`ipa`、`example` 一律为空。CC-CEDICT 没有这些字段，
  本工具不从英文猜词性，也不伪造音标或例句；这是 P2 的已知缺口。
- 同一 `SIMP` 的多行（可来自不同 `TRAD` 行）按首次出现顺序聚合成一个词头，
  义项按文件顺序追加；`TRAD` 不单独建词头。
- 缺失 `[pinyin]`/`]`、缺少 `/sense/`、空拼音、空义项、非 UTF-8、未知版本、
  非法 `#! entries` 都按物理行号拒绝；输入上限沿用 64 MiB。
- 元数据只来自你显式给出的 `--source` 和 `--license`（`--license-version` 缺省为
  `unspecified`）。程序不会自动填 `CC-BY-SA`，也不会代替你同意任何许可证。
- 若你自行取得官方 CC-CEDICT 数据，请按 CC BY-SA 4.0 要求保留署名和许可证链接、
  注明修改，并以官方说明为准：<https://cc-cedict.org/wiki/>。本仓库不附带该数据。

## 2. 公共限制

| 限制 | 值 |
| --- | --- |
| 任一文本输入（TSV/CSV/TXT/Rime/CC-CEDICT） | 64 MiB |
| `.mldict` 文件 | 256 MiB |
| 正文 | 256 MiB |
| 元数据 | 64 KiB |
| 元数据单值 | 2048 字节 |
| 词头 | 1,000,000 |
| 义项 | 2,000,000 |

所有文本输入都接受 UTF-8 BOM；非 UTF-8、U+FFFD、控制字符和超限值都会被拒绝。
读取文件前先检查磁盘长度，再最多读取“上限 + 1”字节，避免异常长度直接引发大分配。
`build` 和 `export --out` 都使用 `create_new`，目标已存在时退出码 1，原文件不变。

## 3. 二进制 v1 布局

全部小端序。文件 = 固定头 160 字节 + 元数据 UTF-8 文本 + 正文。

| 偏移 | 类型 | 内容 |
| --- | --- | --- |
| 0x00 | 8 字节 | magic `MLDICT\0\0` |
| 0x08 | u32 | 主版本，必须为 1 |
| 0x0c | u32 | 次版本，必须为 0 |
| 0x10 | u32 | 头长度，必须为 160 |
| 0x14 | u32 | flags，必须为 0 |
| 0x18 | u64 | 实际文件长度 |
| 0x20 | u64 | 词头数 |
| 0x28 | u64 | 义项总数 |
| 0x30 | u64 | 元数据字节数 |
| 0x38 | u64 | 正文字节数 |
| 0x40 | u64 | 正文偏移（必须等于 160 + 元数据长度） |
| 0x48 | u64 | 元数据 FNV-1a 64 |
| 0x50 | u64 | 正文 FNV-1a 64 |
| 0x58 | u64 | 有 `wubi` 的词头数 |
| 0x60 | u64 | 有 `pinyin` 的词头数 |
| 0x68 | u64 | 有 `frequency` 的词头数 |
| 0x70 | u64 | 有 `pos` 的词头数 |
| 0x78 | u64 | 有 `ipa` 的词头数 |
| 0x80 | u64 | 有 `example` 的词头数 |
| 0x88–0x9f | 24 字节 | 保留，必须为 0 |

元数据是每行 `key=value` 的 UTF-8 文本。必需键：`format=mldict`、`format_version=1`、
`language`、`source`、`license`、`license_version`。可选键：`source_url`、`generated`。
键重复、缺键、未知键、空值或控制字符都会被拒绝。默认不写生成时间，保证相同输入产生相同字节；
需要记录时用 `--generated TEXT` 显式写入。

正文按词头顺序编码：

```text
u32 zh_len, zh UTF-8
u32 sense_count                    (>= 1)
每个义项:
  u32 en_len, en UTF-8
  u32 pos_len, pos UTF-8
  u32 pinyin_len, pinyin UTF-8
  u32 wubi_len, wubi UTF-8
  u32 frequency                    (0xffff_ffff = 无)
  u32 ipa_len, ipa UTF-8
  u32 example_len, example UTF-8
```

所有字符串在解码时重新校验 UTF-8、控制字符和长度；正文末尾多余字节会被拒绝。
哈希算法为 FNV-1a 64，分别覆盖元数据字节和正文字节。加载时依次检查：magic、
主/次版本、头长度、flags、保留字节、文件长度、分段长度、元数据/正文哈希、UTF-8、
词头/义项计数、覆盖计数、字段上限。任一失败整份拒绝，不返回部分词典。

## 4. 导出

`mldict export <file.mldict>` 默认写 TSV。`--format` 可选：

| `--format` | 保留 | 丢失 / 映射 |
| --- | --- | --- |
| `tsv`（默认） | 8 列全部字段 | 不丢失；无 BOM、LF |
| `csv` | 8 列全部字段 | 不丢失；含 `,` 或 `"` 的字段加引号，`"` 写成 `""` |
| `txt` | `zh`、`en`、`pinyin`、`wubi`、`frequency` | 丢失 `pos`、`ipa`、`example` |
| `rime` | `text`、选定的一个 `code`、`weight` | 丢失 `en`、`pos`、另一个编码、`ipa`、`example`、元数据 |
| `yaml` | 五笔 `code` + 中文词 | 丢失 `en`、`pos`、`pinyin`、`frequency`、`ipa`、`example`、元数据 |

### 4.1 Rime 投影

```powershell
wubi mldict export target/demo.mldict --format rime --rime-code wubi `
  --name demo --out target/demo.out.dict.yaml
```

- `--rime-code` 必填，决定导出 `wubi` 还是 `pinyin`。
- 输出自带 `columns: text, code, weight`，不生成 `import_tables`。
- `weight` 取 `frequency`；没有 `frequency` 时写 `0`（明示中性值，不是真实词频）。
- 没有选定编码的义项跳过；同一 `(text, code)` 只写一次。两者数量都在 stderr 报告。
- 导出的文件可以再次用 `--format rime` 导入；英文仍需另一份双语表按中文匹配补回。

### 4.2 标准五笔码表投影

```powershell
wubi mldict export target/demo.mldict --format yaml --out target/demo.yaml
wubi query ynma --yaml target/demo.yaml
```

- 输出 `code: [词1, 词2, ...]`，编码按字典序，同码候选保持 `.mldict` 中的义项顺序。
- 只保留“五笔编码 + 中文词”。没有 `wubi` 的义项跳过，重复的 `(code, 词)` 去重；
  两者数量都在 stderr 报告，并明确列出丢失的字段：
  `en`、`pos`、`pinyin`、`frequency`、`ipa`、`example`、来源/许可证等元数据。
- 需要保留英文、词频等字段时，应保留 `.mldict` 或用 `--format tsv|csv`，不要只留码表。
- 生成的 YAML 可被现有 `--yaml` 码表读取路径直接使用。

## 5. 后台导入与原子更新

`wubi mldict import` 把已有的 `wubi_lex::mldict_import` 后台任务接到 CLI。
worker 在自己的线程里读取、解析/序列化并提交；调用线程只接收进度事件，
必要时可请求取消。`build`、`verify`、`query`、`export`、`layered-query`
的行为和输出不变。

### 5.1 用法

```powershell
# 首次创建（默认 --mode create，目标必须不存在）
wubi mldict import target/demo.tsv --out target/demo.mldict `
  --source "hand-written example" --license "CC0-1.0" --license-version "1.0"

# 原子更新：目标必须存在且是有效 v1，旧字节写到 target/demo.mldict.bak
wubi mldict import target/demo-v2.tsv --out target/demo.mldict `
  --mode update --source "hand-written example" --license "CC0-1.0"

# 已编译镜像：元数据在容器内，可省略 --source/--license
wubi mldict import target/demo.mldict --out target/demo-copy.mldict --format mldict
```

- `<input>` 与 `--out <file.mldict>` 必填。`--format` 可选
  `tsv|csv|txt|mldict`；省略时按输入扩展名识别，未知扩展名退出码 1。
- `--mode create`（默认）要求目标不存在；`--mode update` 要求目标存在且是
  有效 `.mldict` v1。更新先写临时文件、读回校验，再备份旧字节到
  `<target>.bak`，最后原子重命名；目标本身从不原地改写。
- 文本输入必须同时给 `--source` 和 `--license`。`--license-version`、
  `--source-url`、`--generated`、`--language` 与 `build` 含义相同。
  `.mldict` 输入的元数据已在容器内，不要求这些参数；同时给出 `--source` 与
  `--license` 也不会覆盖容器里的来源/许可证。
- 没有“输出到 stdout”的导入模式。成功报告写 stdout；阶段进度、备份路径和
  失败原因写 stderr；失败退出码 1。
- 同一目标同时只允许一个写入者。第二个写入者得到并发锁错误，不等待、不覆盖；
  其他进程创建的锁文件不会被本进程删除。
- 已有 `<target>.bak` 只有在自身也是有效 `.mldict` 时才允许被这一版覆盖；
  否则更新失败并保持目标不变。`.bak` 只保留紧邻的上一版。

### 5.2 阶段与读取进度

读取按 256 KiB 分块。stderr 每个事件一行，例如：

```text
import: reading 0 B / 4.0 MiB (0%)
import: reading 256.0 KiB / 4.0 MiB (6%)
import: parsing 4.0 MiB / 4.0 MiB (100%)
import: writing 4.0 MiB / 4.0 MiB (100%)
import: committing 4.0 MiB / 4.0 MiB (100%)
```

- 文本输入阶段固定为 `reading → parsing → writing → committing`。
- 已编译 `.mldict` 输入由写入器在接触目标前校验镜像，因此只有
  `reading → committing`，没有 `parsing`/`writing`。
- 字节数只表示已读入的**源字节**，不是词条数。只有读取阶段是逐块增量；
  解析、序列化和镜像校验是单次调用，每个阶段开始时只报一次。
- 成功报告示例：

```text
created target/demo.mldict: 2 entries, 4 senses (tsv source, 132 B read)
updated target/demo.mldict: 3 entries, 3 senses (tsv source, 210 B read); previous 2 entries, 2 senses; backup target/demo.mldict.bak
```

### 5.3 失败、取消与残留

- 源不可读、尺寸超限、UTF-8/行列错误、目标不是有效词典、备份冲突、并发锁、
  磁盘写入或读回校验失败，都会在 stderr 报告失败阶段和原因。
- 提交前失败不改目标字节，并移除本次写入的临时文件和锁文件。读取失败、
  解析失败和取消都不会创建备份；只有进入提交阶段后失败才可能已经刷新
  `<target>.bak`，但目标本身仍未改。
- 取消是协作式、提交前检查：库层用 `ImportJob::cancel()`（或
  `ImportJob::spawn_with_cancel(Arc<AtomicBool>)`）请求停止。检查点包括启动前、
  每个读块前、读完后、解析后、序列化后，以及写临时文件前、临时文件校验后、
  原子重命名前。
- 取消若在原子重命名成功后到达，不能回滚，该任务仍报告完成。取消若在提交前
  被观察到，目标字节不变，临时文件和锁文件被清理；写入器可能已把旧目标复制
  到 `<target>.bak`，但目标未改。
- 解析和镜像校验不按行或按字节插桩，取消最坏要等一次完整解析或一次完整镜像
  校验，而不是 256 KiB。
- **CLI 当前没有安装 Ctrl+C 处理**，因此不把 Ctrl+C 宣称为协作取消。按 Ctrl+C
  由操作系统终止进程，可能留下未清理的临时/锁文件；协作取消由库 API 和测试
  直接调用 `ImportJob::cancel()` 验证。没有 `--cancel-test-at-stage` 之类
  测试专用生产开关。
- 仅验证了合成样例的 create/update、畸形 CSV 拒绝和取消后旧目标不变；
  20 万+ 真实词库、Windows 真机、GUI 更新和并发多进程压测仍未验收。

## 6. 只读映射与分层查询（Windows）

`wubi mldict layered-query` 是新增入口；`build` / `verify` / `query` / `export`
的默认行为和旧输出不变。

### 6.1 映射与安全边界

- Windows 下以只读句柄打开文件，共享模式为
  `FILE_SHARE_READ | FILE_SHARE_DELETE`，不包含 `FILE_SHARE_WRITE`：其他进程不能
  打开该文件写入，但仍可原子重命名/替换。句柄和视图由 RAII 持有，`Drop` 顺序为
  `UnmapViewOfFile` → `CloseHandle(mapping)` → 文件句柄。
- 映射前先检查磁盘长度：小于 160 字节按截断拒绝，大于 256 MiB 按超限拒绝；
  随后 `CreateFileMappingW(PAGE_READONLY)` + `MapViewOfFile(FILE_MAP_READ)`，
  视图长度固定为打开时的文件长度。
- 复用 v1 固定头校验（magic、主/次版本、头长度、flags、保留字节、文件长度、
  分段长度），再校验元数据/正文 FNV-1a 64、元数据键值、正文 UTF-8 与控制字符、
  字段上限、词头/义项计数和覆盖计数。
- 索引只保存每个词头在正文中的 `u32` 偏移，按词头排序后二分查找；命中时才从
  映射解码该条义项。不会复制整份词典、不会持久化第二份索引或词典。
- 非 Windows 主机使用同样 API 的有界只读回退（`memory_mapped=false`），
  便于跨平台构建和测试；Windows 测试断言 `memory_mapped=true`。

### 6.2 层与优先级

- 三层为个人、行业、基准，默认顺序 `personal > industry > base`；高优先级层没有该词头时继续查下一层。
  设置页“词典管理”可在六种顺序中选择，并单独启用或禁用每一层；CLI 仍使用默认顺序。
- 每层独立加载和校验。损坏层记为 `failed` 并隔离，其余层照常查询。
- `reload` 是全有或全无：任一已启用、已配置层打开或校验失败时保留旧快照（旧映射继续可查），
  并返回每个失败层的路径与原因；禁用层保持禁用，不因重载重新打开。
- `unload` 立即丢弃该层映射并回退到下一层；配置路径保留，之后 `reload` 可恢复。
- `set_enabled(layer, false)` 与 `unload` 一样立即停止查询并保留路径，`set_enabled(layer, true)` 重新校验并映射。
- `set_order` 只改变后续精确查询顺序，不重新打开文件；`matches(zh)` 按当前顺序返回全部命中，
  第一个是生效释义，其余可用于显示被覆盖来源。
- 只读：不创建、不修改、不更新任何词典文件，也不改 TSF 输入路径。
- TSF 侧对应设置：`BiGlossLayerOrder`（0–5，默认 0）、`BiGlossPersonalEnable`、`BiGlossIndustryEnable`、
  `BiGlossBaseEnable`（缺省为启用）；路径为 `BiGlossPersonalPath`、`BiGlossIndustryPath`、`BiGlossPath`，
  未设置时分别使用 `%APPDATA%\WubiIME\bilingual\{personal,industry,base}.mldict`。关闭 `BiGlossEnable`
  时不读取这些路径或文件。设置页“词典管理”只读取明确选择或默认路径，不扫描目录。
- 设置页的词典状态、冲突查询以及用户确认后的更新、恢复、导出和删除都在后台线程执行；结果通过
  generation、结果槽和存活性检查丢弃过期结果，窗口销毁后不投递。后台化只缩短界面阻塞时间，不代表
  20 万级真实词典性能已经验收。
- 删除仅允许个人层。`DictionaryFile::remove_with_backup()` 先加锁、校验目标是有效 `.mldict` 且未在
  检查后被替换，再移动到 `<target>.deleted.bak`；若该备份已存在则返回备份冲突并保持目标不动。
  该备份与更新/恢复使用的 `<target>.bak` 分离，互不覆盖。当前删除单位是整层个人词典文件，不是逐词条编辑。
- 冲突词头输入框使用焦点子类只在获得焦点时临时关联 IME 上下文、失焦解除，窗口销毁时释放；
  路径编辑框继续禁止输入法组字。真实中文输入法的关联效果尚未真机验收。

### 6.3 CLI

```powershell
wubi mldict layered-query 词典 `
  --personal target/personal.mldict `
  --industry target/industry.mldict `
  --base target/base.mldict
```

- 至少给出一个层路径；`<chinese>` 为精确匹配。
- stdout 只输出命中层里该词头的义项，列固定为：
  `layer	序号	zh	en	pos	pinyin	wubi	frequency	ipa	example`。
- stderr 输出每层状态，例如
  `layer personal: active (entries=2, senses=4, memory_mapped=true)`、
  `layer industry: failed: bad magic: ...` 或 `layer base: unloaded`；
  未配置的层不打印。损坏层不会阻止其他层返回结果。
- 未命中不写 stdout、退出码 0；参数错误退出码 1。

## 7. 可复现命令

以下样例和输出都只放在 `target/`。先写 `target/mldict-doc.tsv`（见 1.1）、
`target/mldict-doc.csv`（见 1.2）和 `target/mldict-doc.txt`：

```text
# hand-written TXT
词典	dictionary
学习	study	xue xi	ipnu	900
```

以及：

`target/bilingual.csv`：

```text
zh,en,pos,pinyin,wubi,frequency,ipa,example
词典,dictionary,n,ci dian,,,,
学习,study,v,xue xi,,,,
```

`target/cedict-demo.u8`（合成样例；真实数据需你自行取得）：

```text
# CC-CEDICT (synthetic few-line sample)
#! version=1
#! subversion=0
#! entries=2
#! date=2024-01-01
詞 词 [ci2] /word; term/vocabulary/
詞典 词典 [ci2 dian3] /dictionary/
```

`target/rime-demo.dict.yaml`：

```yaml
---
name: demo
version: "0.1"
sort: by_weight
columns:
  - text
  - code
  - weight
...
词典	ynma	1200
学习	ipnu	900
```

```powershell
cargo build -p wubi-cli --offline

# TSV（旧命令不变）
cargo run -q -p wubi-cli --offline -- mldict build target/mldict-doc.tsv `
  --out target/mldict-doc.mldict `
  --source "hand-written example" --license "CC0-1.0" --license-version "1.0"

# CSV
cargo run -q -p wubi-cli --offline -- mldict build target/mldict-doc.csv `
  --format csv --out target/mldict-doc-csv.mldict `
  --source "hand-written example" --license "CC0-1.0" --license-version "1.0"

# TXT
cargo run -q -p wubi-cli --offline -- mldict build target/mldict-doc.txt `
  --format txt --out target/mldict-doc-txt.mldict `
  --source "hand-written example" --license "CC0-1.0" --license-version "1.0"

# Rime：无英文，必须给双语表；显式选 code 含义
cargo run -q -p wubi-cli --offline -- mldict build target/rime-demo.dict.yaml `
  --format rime --rime-code wubi --bilingual target/bilingual.csv `
  --out target/rime-demo.mldict `
  --source "Rime demo" --license "CC0-1.0" --license-version "1.0"

cargo run -q -p wubi-cli --offline -- mldict verify target/rime-demo.mldict
cargo run -q -p wubi-cli --offline -- mldict query target/rime-demo.mldict 词典

# CC-CEDICT：只读本地文件；--source/--license 必须与你的实际数据一致。
# 工具不会自动添加 CC-BY-SA；发布含该数据的产物时需署名并注明修改。
cargo run -q -p wubi-cli --offline -- mldict build target/cedict-demo.u8 `
  --format cedict --out target/cedict-demo.mldict `
  --source "CC-CEDICT (MDBG)" --license "CC-BY-SA-4.0" --license-version "4.0" `
  --source-url "https://cc-cedict.org/"
cargo run -q -p wubi-cli --offline -- mldict verify target/cedict-demo.mldict
cargo run -q -p wubi-cli --offline -- mldict query target/cedict-demo.mldict 词

# 后台导入：默认 create，目标必须不存在；进度写 stderr
cargo run -q -p wubi-cli --offline -- mldict import target/mldict-doc.tsv `
  --out target/mldict-import.mldict `
  --source "hand-written example" --license "CC0-1.0" --license-version "1.0"

# 原子更新：生成 target/mldict-import.mldict.bak
cargo run -q -p wubi-cli --offline -- mldict import target/mldict-doc.tsv `
  --out target/mldict-import.mldict --mode update `
  --source "hand-written example" --license "CC0-1.0" --license-version "1.0"

# 已编译镜像复制：不要求 --source/--license
cargo run -q -p wubi-cli --offline -- mldict import target/mldict-import.mldict `
  --out target/mldict-copy.mldict --format mldict

# 导出
cargo run -q -p wubi-cli --offline -- mldict export target/rime-demo.mldict `
  --out target/rime-demo.tsv
cargo run -q -p wubi-cli --offline -- mldict export target/rime-demo.mldict `
  --format csv --out target/rime-demo.csv
cargo run -q -p wubi-cli --offline -- mldict export target/rime-demo.mldict `
  --format txt --out target/rime-demo.txt
cargo run -q -p wubi-cli --offline -- mldict export target/rime-demo.mldict `
  --format rime --rime-code wubi --name demo --out target/rime-demo.out.dict.yaml
cargo run -q -p wubi-cli --offline -- mldict export target/rime-demo.mldict `
  --format yaml --out target/rime-demo.yaml
cargo run -q -p wubi-cli --offline -- query ynma --yaml target/rime-demo.yaml
```

- `verify` 输出条目数、义项数、来源、许可证、两个哈希和覆盖计数；失败时打印原因并以 1 退出。
- `query` 只做中文词头精确匹配，按义项顺序输出固定九列；未命中不输出内容，退出码 0。
- `export` 不写 `--out` 时输出到 stdout，报告和丢失字段说明写 stderr。
- `import` 默认 `--mode create`，目标已存在时失败；要替换先显式加 `--mode update`。
  进度写 stderr，成功报告写 stdout；失败或取消不改变旧目标。
- 重复执行 `build`/`export --out` 前需换新路径或删除旧输出，否则会被拒绝覆盖。

## 8. 测试

```powershell
cargo test -p wubi-lex -p wubi-cli --offline -- --test-threads=1
```

单元测试覆盖 TSV/CSV/TXT/Rime/CC-CEDICT 的正常样例与畸形样例、CSV 引号/BOM/CRLF、
CC-CEDICT V1/V2、多行合词、多义项与 `;` 不拆分、双括号、坏行行号和超限拒绝、
TXT 注释与列数、Rime 的 `columns` 校验、`import_tables` 不被读取、权重行号、
双语匹配与未命中报告、三种投影导出及往返；还覆盖实际只读映射查询、
个人 > 行业 > 基础优先级、损坏层隔离、只读句柄拒绝写入、原子替换后
reload 失败保留旧快照与 reload 成功切换。分层管理测试还覆盖六种优先级、逐层启停回退、管理目标隔离、
个人词典删除到 `.deleted.bak`、已有备份冲突不覆盖、后台状态/操作 generation 与错误引导；全部为合成文件，
不证明真实大词典、真实对话框或中文输入法已通过真机验收。后台导入测试覆盖读取/解析/写临时
文件/提交阶段、create 与 update 备份、畸形 CSV 在解析阶段拒绝、
`ImportJob::cancel()` 后旧目标字节不变且无临时/锁文件残留；取消测试在
`target/wubi-cli-import-tests/` 下运行。
CLI 集成测试在 `target/mldict-cli-tests/` 下跑完整构建、校验、查询、导出和
拒绝覆盖，在 `target/mldict-cedict-cli-tests/` 下跑 CC-CEDICT 构建、查询、
导出、输入不变、坏行/缺元数据/超限拒绝和拒绝覆盖，
在 `target/mldict-import-cli-tests/` 下跑 import 的 create/update、
已编译镜像复制、进度输出、畸形引号拒绝与失败后无目标残留，在
`target/mldict-layered-cli-tests/` 下跑分层查询入口。
所有输入都是合成的，不读取外部词库。

## 9. 明确不在本步内

- 不联网、不下载、不抓取词库（包括 CC-CEDICT）、不读取相邻仓库或个人词表。
- 不内置 CC-BY-SA 同意，不自动编造来源、许可证或 CC-CEDICT 版本信息。
- 不执行 Rime YAML，不展开锚点/别名，不跟随 `import_tables`。
- 不提供机器翻译；Rime 的英文只能来自用户提供的双语词表。
- 不实现 GUI 词典管理、TSF 输入路径改动、常驻后台轮询或 Ctrl+C 信号处理；
  导入是一次显式 CLI 命令，协作取消只由库 API（`ImportJob::cancel`）提供。
  并发写入只做锁冲突拒绝，不提供排队、合并或跨进程事务。
- 元数据只检查字段存在与格式；来源和许可证的真实性仍需人工核验，内容校验不证明授权。
