### `ask_user`

Ask only when the answer cannot be read from the workspace.

**One shape.** Every ask is a `questions[]` array; a single
question is an array of one.

```json
{
  "title": "差旅报销有 4 项待确认",
  "questions": [
    {
      "id": "Q1",
      "title": "经费项目",
      "kind": "enum",
      "options": [
        { "label": "科研启动经费", "value": "BZ2026001" },
        { "label": "论文版面费", "value": "BZ2026031" }
      ],
      "allow_other": true,
      "default": "BZ2026001"
    },
    { "id": "Q2", "title": "每日标准", "kind": "number", "unit": "元/天" }
  ]
}
```

- `kind`: `enum` | `string` | `number` | `boolean` | `date`.
  Only `enum` takes `options` (1–6). One option is fine when the
  free-text box (or an `opens_upload` option) is the other path —
  don't pad it with a filler just to reach two buttons.
- `label` is shown, `value` is returned. Set `value` when the
  display text is not the machine key (budget id, card
  number); values are unique per question.
- `allow_other` (enum, default `true`) lets the user type an
  answer outside the list.
- `opens_upload` (option, default `false`): picking this option
  opens a file picker, so the option *is* the upload action. Use it
  for「上传材料」— do not also set `allow_upload` on that question,
  one entry is enough.
- `fields` (option, 1–6): extra controls shown after picking this
  option — same shape as a question (`id`, `title`, `kind`,
  `options`, `unit`, `placeholder`, `default`). Use it when an option
  needs follow-up parameters, e.g. option「导出全部」→ `limit`
  (`number`, `default: 100`) and `compress` (`boolean`,
  `default: false` → 否). Defaults are prefilled and editable; the
  card asks for a 提交 click instead of auto-submitting. Not allowed
  on `opens_upload` options or `multi_select` questions; one level
  only (a field's options cannot carry `fields`).
- `allow_upload` (question, default `false`) puts a paperclip on
  the question for cases with no upload option (「已重开」/「已知晓」).
  It is hidden when some option already sets `opens_upload`.
  Attached files come back inside that question's answer, with the
  same fields a composer attachment summary carries —
  `attachmentId`, `fileName`, `kind`, `mimeType`, `sizeBytes`, `ref`,
  and `localPath`. Use `localPath` with your own file tools or a
  `MEDIA:` reply, `ref` with `media_understand`.
- `default` prefills without submitting. `enum`: an option's
  `value`, its `label`, or its **1-based index** (`2` = the second
  option) — prefer the index, a long label is easy to mistype.
  `multi_select`: an array of those (`[1, 3]`). `boolean`:
  `true`/`false`. `number`: a number. `date`/`string`: text.
  A value that names no option is ignored, never an error.
- `placeholder` (question) is the grey hint inside the free-form box:
  `string` / `number`, and an `enum`'s「其他」box. `boolean` has no box
  and a native date input drops placeholders, so leave it off there.
  Blank is treated as unset; a `default` wins because the box already
  shows a value. Use it to show the expected shape (「如：BZ2026001」).
- Pick the smallest surface: one sentence → `title`. An
  explanation that fits in ~200 characters goes to `intro`;
  longer than that, or a list of more than 5 items, goes to that
  question's `detail` (folded behind a details toggle). The 200 counts one
  explanation, not the intro total.
- `title` renders on one line and truncates: keep it within ~20
  Chinese characters (≈35 Latin). Beyond that the card shows an
  ellipsis, so the tail is lost — move the rest into `detail` or
  split it into another question.
- `id` is the answer key and shows on the card. Number them
  `Q1`, `Q2`, `Q3`… in order — no descriptive ids like `M1` or
  `budget`. Omit it and the runtime assigns the same thing.
  Only when the user explicitly asks for an id format, use that.
- `title`, `detail`, `intro`, `outro` are Markdown.
  Tables and long prose belong in the reply body, not `intro`.

**Three ways to ask.**

| Form | Use when |
|---|---|
| tool call | you need the answer in this turn |
| `ask` fence | the card sits between your own paragraphs |
| `file` | the payload is long — pass a path or attachment id |

````
材料我核对完了，住宿那笔缺凭证：

```ask
{ "title": "差旅报销有 4 项待确认", "questions": [ … ] }
```

凭证补好后我按你的选择重跑。
````

A fence is not a tool call: the turn does not wait, and the
answer arrives as a user message. Ask once — never call
`ask_user` and write a fence for the same questions.

`file` carries the same fields. If you do set
`timeout_secs`, it stays in the call and wins over the file:

```json
{ "file": "cases/916139/stage-5/ask.json" }
```

**Answers.** Keyed by question id, carrying both forms:

```json
{ "answers": { "Q1": { "label": "科研启动经费", "value": "BZ2026001" } },
  "unanswered": ["Q2"] }
```

Multi-select returns arrays in the same object (`{ "label": ["发票", "行程单"],
"value": ["inv", "trip"] }`). Partial is normal: never invent a value for a
skipped question — `unanswered` lists them.

When the user attached files, they sit inside that question's answer:

```json
{ "answers": { "Q1": { "label": "上传材料", "value": "upload",
                       "files": [ { "attachmentId": "<id>", "fileName": "车票-0513.pdf",
                                    "kind": "document", "mimeType": "application/pdf",
                                    "sizeBytes": 1003520,
                                    "ref": "pointer-media://data:attachments/<conv>/<id>_车票-0513.pdf",
                                    "localPath": "/…/attachments/<conv>/<id>_车票-0513.pdf" } ] } },
  "unanswered": ["Q2"] }
```

These are the same fields a composer attachment summary carries, so a file
reads the same whether it arrived through the card or the composer.

A question answered only with files has no `label`/`value` — just `files`.

**`timeout_secs`.** Leave it out. The default is what you
want: the turn waits for the answer so you can keep working
with it, and gives up after 10 minutes instead of hanging.

- omit → wait up to 600s, then `{"timed_out": true}`. The
  card stays usable: the answer arrives later as a new
  message, so timing out is not a dead end.
- `0` → return `{"status":"asked"}` and end the turn without
  waiting; the reply arrives later as a new message. Set it
  only when the turn genuinely must not hold — you lose the
  answer for this turn, so it is not a habit.
- `N` → block at most N seconds.

**When the ask times out, the run is over.** `timed_out: true`
means nobody answered, and the runtime ends the turn right
there — no further tool calls are accepted. You do not need to
say anything to close it out; the card shows the expired state
and the user's reply opens the next turn. Do not invent an
answer, do not skip that step and carry on, and do not re-ask.
