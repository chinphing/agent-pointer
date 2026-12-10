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
    .enum("Q1", "目标环境", options=[("预发", "staging"), ("生产", "prod")])
    .boolean("Q2", "是否包含附件")
    .date("Q3", "生效日期")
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
| `questions[].options` | 仅 enum，2–6 个 |
| `options[].label` | 用户看到的文字 |
| `options[].value` | 回传的机器值，缺省等于 label |
| `multi_select` | 仅 enum，默认 false |
| `allow_other` | 仅 enum，默认 true，允许用户自己填 |
| `default` | 预选值，按 value 再按 label 匹配 |
| `unit` | 仅 number，如 `元/天` |
| `timeout_secs` | 见下 |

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

多选返回数组。部分作答是正常的：跳过的问题不要编值，`unanswered` 里列着。

## 校验清单

`ask.py` 会拦住这些，手写 JSON 时自己对照：

- 问题 1–50 个（够装一整张待办清单）
- id 唯一；缺省自动编号
- enum 选项 2–6 个，答案值同题内不重复
- 非 enum 不能带 `options` / `multi_select`
- `default` 必须在选项里（enum）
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
    "Q1", "章节", multi=True,
    options=["概览", "明细", "附录"],
)
```

### 落文件再传指针

```python
pointer = Ask(title="发布前有 3 项待确认").boolean("Q1", "是否包含附件").write("out/ask.json")
# 工具参数: {"file": "out/ask.json"}
```
