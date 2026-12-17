# ask 卡片

给用户提问时用卡片，不要用纯文字列表。结构只有一种：`questions[]` 数组，
单问题就是长度 1 的数组。

生成用 `scripts/ask.py`，别手写 JSON——手写会漏 `allow_other`、把 `options`
塞给非 enum、或者在两个选项上用同一个答案值，这些后端会直接拒。

## 用法

```python
import sys, pathlib
sys.path.insert(0, str(pathlib.Path.home() / ".pointer/skills/system/pointer-manager/scripts"))
from ask import Ask

card = (
    Ask(title="发布前有 3 项待确认")
    .enum("Q1", "目标环境", options=[("预发", "staging"), ("生产", "prod")], default=1)
    .boolean("Q2", "是否包含附件", default=False)
    .date("Q3", "生效日期", detail="只在跨月发布时才改；格式 YYYY-MM-DD")
)

card.args()                    # dict，直接当工具参数
card.fence()                   # ```ask 块，贴进正文
card.write("out/ask.json")     # -> {"file": "out/ask.json"}
```

不写 Python 的技能用 CLI：

```bash
ask.py validate spec.json          # 退出码 0 / 1
ask.py build spec.json -o out.json # 校验并规范化
ask.py fence spec.json             # 打印围栏块
```

## 字段

| 字段 | 说明 |
|---|---|
| `title` | 卡片标题，一句话说清在确认什么 |
| `intro` / `outro` | 卡片上下方的 markdown。表格、长段落写正文，别塞这里 |
| `questions[].id` | 答案键，会显示在卡片上。按顺序写 `Q1`、`Q2`、`Q3`；不写也自动这么编。只有用户明确要求某种 id 格式时才跟着改 |
| `questions[].title` | 问题本身 |
| `questions[].kind` | `enum` / `string` / `number` / `boolean` / `date` |
| `questions[].options` | 仅 enum，1–6 个（只有一个真实动作时写 1 项即可） |
| `options[].label` | 用户看到的文字 |
| `options[].value` | 回传的机器值，缺省等于 label |
| `multi_select` | 仅 enum，默认 false |
| `allow_other` | 仅 enum，默认 true，允许用户自己填 |
| `options[].opens_upload` | 选中就打开文件选择器——选项本身就是上传动作（「上传材料」） |
| `options[].fields` | 选项附带属性：选中后在该选项下方展开的一组控件（见下节「选项附带属性」） |
| `allow_upload` | 题目级附件开关；已有 `opens_upload` 选项时不再画回形针 |
| `default` | 预选值，见下节「预填」 |
| `detail` | 长说明，默认折叠在「详情」后。`intro` 装不下的内容放这里 |
| `unit` | 仅 number，如 `元/天` |
| `questions[].placeholder` | 自由输入框的灰色提示：`string` / `number`，以及 enum 的「其他」框。`boolean` 没有输入框、原生 date 控件会丢 placeholder，这两处设了 `ask.py` 直接拒 |
| `timeout_secs` | 见下 |

## 让用户传文件

两种写法互斥，同一题只会有一个入口：

```python
# 选项自己就是上传动作：点「上传材料」直接开选择器
.enum("Q1", "差旅费 · 缺高铁票", options=[
    {"label": "上传材料", "value": "upload", "opens_upload": True},
    {"label": "已知晓", "value": "ack"},
])

# 题目没有上传选项（「已重开 / 已知晓」），挂一个回形针
.enum("Q1", "发票 · 抬头与公司不符",
      options=[("已重开", "reissued"), ("已知晓", "ack")], allow_upload=True)
```

模型拿到的是该题答案里的 `files`，见下面「答案」一节。

## 选项附带属性 `fields`

选项本身还能带一组附加控件：选中它后，属性紧贴在该选项下方展开（缩进在选项文字下），
等用户填完再提交。适合「导出全部」→ 还要问导出条数、是否压缩这类情形：

```python
.enum("Q1", "导出方式", options=[
    {
        "label": "导出全部", "value": "all",
        "fields": [
            {"title": "导出条数", "kind": "number", "unit": "条", "default": 100},
            {"title": "是否压缩打包", "kind": "boolean", "default": False},
        ],
    },
    {"label": "只预览不导出", "value": "preview"},
])
```

- `fields` 的每一项和 `questions[]` 同构（`title` / `kind` / `options` / `default` / `unit` / `placeholder` / `detail`），`id` 缺省 `F1`、`F2`…
- 只能挂在**单选** `enum` 的选项上；`multi_select` 的选项、`opens_upload` 的选项都不能带
- 一题选项最多 6 个属性，属性里不能再嵌套 `fields`，也没有附件入口（`allow_upload` 会被忽略）
- 选了带属性的选项不会立刻提交：填完属性（或直接用默认值）点提交，回传 `Q1.<属性id>=<值>`
- 属性漏传时按它的 `default` 补齐；没 `default` 的就不出现在答案里

## 预填 `default`

按控件给不同的值。写错不报错，只是不预填——`ask.py` 会先拦一遍：

| 控件 | 写法 | 例 |
|---|---|---|
| `enum` 单选 | 选项 `value`、`label`，或 1-based 序号 | `default=1`、`default="staging"` |
| `enum` 多选（`multi=True`） | 数组，逐项同上 | `default=[1, "附录"]` |
| `boolean` | `True` / `False` | `default=False` |
| `number` | 数字 | `default=350` |
| `date` / `string` | 文本 | `default="2026-01-05"` |

匹配顺序：先比 `value`，再比 `label`（忽略大小写），最后才当序号。所以某个选项的
值本身就是 `"2"` 时，写 `"2"` 选中的是那个选项，不是第 2 项。单选写数组时运行时只取
第一个，`ask.py` 会直接拒掉，避免静默丢值。

## 输入提示 `placeholder`

框里没值时显示的灰字，用来说清「该填什么形状」。只对 `string` / `number`
和 enum 的「其他」框生效：

```python
Ask(title="补两个字段").text(
    "Q1", "经费项目编号", placeholder="如：BZ2026001",
).number(
    "Q2", "每日标准", unit="元/天", placeholder="如 350",
)
```

有 `default` 时框里已经有值，placeholder 看不见——别拿它代替预填。

## 三种问法

| 形式 | 什么时候用 |
|---|---|
| 工具调用 | 这一轮就要答案 |
| `ask` 围栏 | 卡片要夹在自己的段落中间 |
| `file` 指针 | 内容长，落文件只传路径 |

围栏不是工具调用：这一轮不会等，答案作为下一条用户消息回来。**同一批问题
只能问一次**，别既调工具又写围栏。

## `timeout_secs`

| 值 | 行为 |
|---|---|
| 不写 | 等 600 秒（桌面和 IM 一样），超时返回 `{"timed_out": true}` |
| `0` | 立即返回 `{"status":"asked"}` 结束本轮，答案稍后作为用户消息回来 |
| `N` | 最多等 N 秒，超时返回 `{"timed_out": true}` |

默认就用「不写」。超时不等于卡死：卡片仍然可以点，答案作为新消息回来。

`0` 之后不要重问、不要替用户假设答案、不要继续往下做。

**超时就停。** `timed_out: true` 表示没人答。不要编答案、不要跳过这一项往下走、
也不要在同一轮里重问——说清你在等什么，本轮结束。用户答复开下一轮，从那里接着做。

## 答案

```json
{ "answers": { "Q1": { "label": "预发", "value": "staging" } },
  "unanswered": ["Q3"] }
```

多选在同一个对象里给数组：`{ "label": ["发票", "行程单"], "value": ["inv", "trip"] }`。
部分作答是正常的：跳过的问题不要编值，`unanswered` 里列着。

选了带属性的选项时，属性挂在所选答案的 `fields` 里（键是属性 id，值同答案结构；
number 带 `unit` 时 `label` 拼成「值 单位」并附 `unit`）：

```json
{ "answers": { "Q1": { "label": "导出全部", "value": "all",
                       "fields": { "F1": { "label": "100 条", "value": "100", "unit": "条" },
                                   "F2": { "label": "否", "value": "否" } } } },
  "unanswered": [] }
```

用户传了附件时，文件就挂在那道题的答案里，不再单独一个 `files` 键。只有附件、没选选项
的题只剩 `files`，也不算 `unanswered`：

```json
{ "answers": { "Q1": { "label": "上传材料", "value": "upload",
                       "files": [ { "attachmentId": "<id>", "fileName": "车票-0513.pdf",
                                    "kind": "document", "mimeType": "application/pdf",
                                    "sizeBytes": 1003520,
                                    "ref": "pointer-media://data:attachments/<会话>/<id>_车票-0513.pdf",
                                    "localPath": "/…/attachments/<会话>/<id>_车票-0513.pdf" } ] } },
  "unanswered": ["Q2"] }
```

字段和对话框附件摘要完全一致（`attachment_summary_json`），模型不用记两套名字。
`localPath` 直接读文件、或写 `MEDIA:<path>` 发回给用户；`ref` 传给 `media_understand` 的 `refs`；
`attachmentId` 与对话框附件同名同格式，也可以按 id 解析。文件是逐题的，别指望一个文件对应多题。

## 校验清单

`ask.py` 会拦住这些，手写 JSON 时自己对照：

- 问题 1–50 个（够装一整张待办清单）
- id 唯一；缺省自动编号
- enum 选项 1–6 个（1 项也行：输入框或 `opens_upload` 选项就是另一条路，别为了凑两个按钮补位），答案值同题内不重复
- 非 enum 不能带 `options` / `multi_select`
- `default` 必须是选项值/标签，或 1–选项数 的序号；单选只收 1 个
- 附件入口二选一：有了 `opens_upload` 选项就不要再设 `allow_upload`
- 选项的 `fields` 只限单选 enum 的非上传选项：1–6 个，不能再嵌套；属性 id 在选项内唯一（缺省 `F1`、`F2`…），`title` 不能为空
- `timeout_secs` 不能为负

## 示例

### 单选 + 机器值

```python
Ask(title="导出前确认").enum(
    "Q1", "目标环境",
    options=[("预发", "staging"), ("生产", "prod")],
)
```

### 多选

```python
Ask(title="选择要包含的章节").enum(
    "Q1", "章节", multi=True, default=[1, 3],
    options=["概览", "明细", "附录"],
)
```

### 预填 + 长说明

```python
Ask(title="发布前确认").enum(
    "Q1", "目标环境",
    options=[("预发", "staging"), ("生产", "prod")],
    default="staging",
    detail="预发验证 1 小时后才能上生产；\n回滚窗口 30 分钟，超时需重新走审批。",
)
```

### 落文件再传指针

```python
pointer = Ask(title="发布前有 3 项待确认").boolean("Q1", "是否包含附件").write("out/ask.json")
# 工具参数: {"file": "out/ask.json"}
```
