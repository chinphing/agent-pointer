#!/usr/bin/env python3
"""Build `ask_user` payloads that the Pointer runtime accepts.

The card protocol is one shape — a `questions[]` array — and this module is the
only place that has to know its rules. Skills build a card here instead of
hand-writing JSON, so a malformed card fails in Python with a field path rather
than at call time in the app.

    from ask import Ask

    card = (
        Ask(title="发布前有 3 项待确认")
        .enum("Q1", "目标环境", options=[("预发", "staging"), ("生产", "prod")], default=1)
        .boolean("Q2", "是否包含附件", default=False)
        .date("Q3", "生效日期", detail="填 YYYY-MM-DD；跨月发布才需要改")
    )

    card.args()      # dict — pass straight to the tool
    card.fence()     # "```ask\\n{...}\\n```" — paste into the reply body
    card.write("out/ask.json")   # -> {"file": "out/ask.json"}

CLI (for skills that do not import Python):

    ask.py build spec.json -o out.json     # validate + normalize
    ask.py fence spec.json                 # print the fence block
    ask.py validate spec.json              # exit 0 / 1
"""
from __future__ import annotations

import json
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable, Mapping, Sequence

KINDS = ("enum", "string", "number", "boolean", "date")
#: 有自由输入框的控件：只有这几类会画 placeholder。boolean 没有输入框，
#: 原生 date 控件会丢掉 placeholder，所以这两处设了也没用。
PLACEHOLDER_KINDS = ("enum", "string", "number")
MAX_QUESTIONS = 50
#: 选项是界面上的按钮，不是可答集合的白名单——`allow_other` 的题本来就有输入框
#: 这条路，所以「一个选项 + 输入框」是完整的一题，下限只挡「一项都没有」。
MIN_OPTIONS = 1
MAX_OPTIONS = 6
#: 选项附带属性（fields）的数量上限。
MAX_OPTION_FIELDS = 6
DEFAULT_ID_PREFIX = "Q"
FIELD_ID_PREFIX = "F"


class AskError(ValueError):
    """A card the runtime would reject, raised with the offending field path."""


def _fail(path: str, message: str) -> None:
    raise AskError(f"{path}: {message}")


@dataclass
class Option:
    label: str
    value: str | None = None
    #: Picking this option opens the file picker — the option *is* the upload
    #: action ("上传材料"), so the card draws no separate paperclip for it.
    opens_upload: bool = False
    #: Extra controls shown after picking this option ("附带属性"): same shape
    #: as a question, one level only. Submitted as `<questionId>.<fieldId>=值`.
    fields: list["Question"] = field(default_factory=list)

    @property
    def answer(self) -> str:
        return self.value if self.value not in (None, "") else self.label

    def to_dict(self) -> dict[str, Any]:
        data: dict[str, Any] = {"label": self.label}
        if self.value not in (None, ""):
            data["value"] = self.value
        if self.opens_upload:
            data["opens_upload"] = True
        if self.fields:
            data["fields"] = [
                item.to_dict(index, id_prefix=FIELD_ID_PREFIX, allow_fields=False)
                for index, item in enumerate(self.fields)
            ]
        return data


@dataclass
class Question:
    title: str
    id: str | None = None
    kind: str = "enum"
    options: list[Option] = field(default_factory=list)
    multi_select: bool = False
    allow_other: bool | None = None
    # Any: enum takes value/label/1-based index (or a list when multi), number a
    # number, boolean a bool. The runtime resolves it; see `normalize_default`.
    default: Any = None
    detail: str | None = None
    unit: str | None = None
    #: 自由输入框的灰色提示：string / number，以及 enum 的「其他」框。
    #: boolean 没有输入框、date 控件会丢 placeholder，所以那两类不接受。
    placeholder: str | None = None
    #: Let the user attach files. The card shows a paperclip only when no
    #: option already sets `opens_upload` — one entry per question.
    allow_upload: bool = False

    def to_dict(self, index: int, *, id_prefix: str = DEFAULT_ID_PREFIX, allow_fields: bool = True) -> dict[str, Any]:
        question_id = self.id or f"{id_prefix}{index + 1}"
        kind = self.kind
        is_enum = kind == "enum"
        data: dict[str, Any] = {"id": question_id, "title": self.title, "kind": kind}
        if is_enum:
            data["options"] = [option.to_dict() for option in self.options]
            data["multi_select"] = bool(self.multi_select)
            data["allow_other"] = True if self.allow_other is None else bool(self.allow_other)
        default = normalize_default(kind, self.default)
        if default is not None:
            data["default"] = default
        detail = (self.detail or "").strip()
        if detail:
            data["detail"] = detail
        if kind == "number" and self.unit:
            data["unit"] = self.unit
        placeholder = (self.placeholder or "").strip()
        if placeholder and kind in PLACEHOLDER_KINDS:
            data["placeholder"] = placeholder
        # 属性是嵌套题，不带附件入口（运行时同样会清掉）。
        if self.allow_upload and allow_fields:
            data["allow_upload"] = True
        return data


@dataclass
class Ask:
    title: str | None = None
    intro: str | None = None
    outro: str | None = None
    timeout_secs: int | None = None
    questions: list[Question] = field(default_factory=list)

    # ---- building -------------------------------------------------------

    def add(self, question: Question) -> "Ask":
        self.questions.append(question)
        return self

    def enum(
        self,
        id: str | None,
        title: str,
        options: Sequence[Any],
        *,
        multi: bool = False,
        allow_other: bool | None = None,
        default: Any = None,
        detail: str | None = None,
        placeholder: str | None = None,
        allow_upload: bool = False,
    ) -> "Ask":
        return self.add(
            Question(
                id=id,
                title=title,
                kind="enum",
                options=normalize_options(options),
                multi_select=multi,
                allow_other=allow_other,
                default=default,
                detail=detail,
                placeholder=placeholder,
                allow_upload=allow_upload,
            )
        )

    def text(
        self,
        id: str | None,
        title: str,
        *,
        default: str | None = None,
        detail: str | None = None,
        placeholder: str | None = None,
    ) -> "Ask":
        return self.add(
            Question(
                id=id,
                title=title,
                kind="string",
                default=default,
                detail=detail,
                placeholder=placeholder,
            )
        )

    def number(
        self,
        id: str | None,
        title: str,
        *,
        unit: str | None = None,
        default: int | float | str | None = None,
        detail: str | None = None,
        placeholder: str | None = None,
    ) -> "Ask":
        return self.add(
            Question(
                id=id,
                title=title,
                kind="number",
                unit=unit,
                default=default,
                detail=detail,
                placeholder=placeholder,
            )
        )

    def boolean(
        self,
        id: str | None,
        title: str,
        *,
        default: bool | str | None = None,
        detail: str | None = None,
    ) -> "Ask":
        return self.add(
            Question(id=id, title=title, kind="boolean", default=default, detail=detail)
        )

    def date(
        self,
        id: str | None,
        title: str,
        *,
        default: str | None = None,
        detail: str | None = None,
    ) -> "Ask":
        return self.add(
            Question(id=id, title=title, kind="date", default=default, detail=detail)
        )

    # ---- validating -----------------------------------------------------

    def validate(self) -> None:
        if not self.questions:
            _fail("questions", "至少需要 1 个问题")
        if len(self.questions) > MAX_QUESTIONS:
            _fail("questions", f"最多 {MAX_QUESTIONS} 个问题，收到 {len(self.questions)}")
        if self.timeout_secs is not None and self.timeout_secs < 0:
            _fail("timeout_secs", "不能为负数（0 表示不阻塞）")

        seen: set[str] = set()
        for index, question in enumerate(self.questions):
            path = f"questions[{index}]"
            question_id = question.id or f"{DEFAULT_ID_PREFIX}{index + 1}"
            if not question.title.strip():
                _fail(f"{path}.title", "不能为空")
            if question_id in seen:
                _fail(f"{path}.id", f"重复的 id {question_id!r}")
            seen.add(question_id)
            self._validate_question(question, path, allow_fields=True)

    def _validate_question(self, question: Question, path: str, *, allow_fields: bool) -> None:
        if question.kind not in KINDS:
            _fail(f"{path}.kind", f"只能是 {'/'.join(KINDS)}")

        if question.kind == "enum":
            if not MIN_OPTIONS <= len(question.options) <= MAX_OPTIONS:
                _fail(
                    f"{path}.options",
                    f"需要 {MIN_OPTIONS}–{MAX_OPTIONS} 个选项，收到 {len(question.options)}",
                )
            answers: set[str] = set()
            for option_index, option in enumerate(question.options):
                if not option.label.strip():
                    _fail(f"{path}.options[{option_index}].label", "不能为空")
                if option.answer in answers:
                    _fail(
                        f"{path}.options[{option_index}]",
                        f"答案 {option.answer!r} 与同题其它选项重复",
                    )
                answers.add(option.answer)
            self._check_enum_default(path, question)
            self._validate_option_fields(question, path, allow_fields=allow_fields)
        elif question.options or question.multi_select:
            _fail(path, "只有 enum 能带 options / multi_select")

        if (question.placeholder or "").strip() and question.kind not in PLACEHOLDER_KINDS:
            _fail(
                f"{path}.placeholder",
                "只有 enum / string / number 有自由输入框；"
                "boolean 没有输入框、date 控件会丢 placeholder",
            )

        # 两个入口都开着，卡片上会同时出现回形针和「上传材料」——同一件事
        # 两个按钮，用户不知道该点哪个。留一个。
        if question.allow_upload and any(o.opens_upload for o in question.options):
            _fail(
                f"{path}.allow_upload",
                "这题已有 opens_upload 选项，不要再设 allow_upload（入口二选一）",
            )

    def _validate_option_fields(self, question: Question, path: str, *, allow_fields: bool) -> None:
        """选项附带属性（fields）：只有单选、非上传选项能带，且不能再嵌套。"""
        for option_index, option in enumerate(question.options):
            if not option.fields:
                continue
            option_path = f"{path}.options[{option_index}].fields"
            if not allow_fields:
                _fail(option_path, "属性不支持再嵌套属性")
            if question.multi_select:
                _fail(option_path, "多选题的选项不能带 fields")
            if option.opens_upload:
                _fail(option_path, "上传选项不能带 fields")
            if len(option.fields) > MAX_OPTION_FIELDS:
                _fail(
                    option_path,
                    f"最多 {MAX_OPTION_FIELDS} 个属性，收到 {len(option.fields)}",
                )
            field_ids: set[str] = set()
            for field_index, field in enumerate(option.fields):
                field_path = f"{option_path}[{field_index}]"
                field_id = field.id or f"{FIELD_ID_PREFIX}{field_index + 1}"
                if not field.title.strip():
                    _fail(f"{field_path}.title", "不能为空")
                if field_id in field_ids:
                    _fail(f"{field_path}.id", f"重复的 id {field_id!r}")
                field_ids.add(field_id)
                self._validate_question(field, field_path, allow_fields=False)

    def _check_enum_default(self, path: str, question: Question) -> None:
        """`default` must name a real option, by value/label or 1-based index."""
        if _is_blank_default(question.default):
            return
        raw = question.default
        items = list(raw) if isinstance(raw, (list, tuple)) else [raw]
        if not question.multi_select and len(items) > 1:
            _fail(
                f"{path}.default",
                "单选只能预选 1 个；要预选多个请设 multi=True 并传列表",
            )
        for item in items:
            if not _enum_default_ok(question, item):
                _fail(
                    f"{path}.default",
                    f"{item!r} 既不是选项值/标签，也不是 1–{len(question.options)} 的序号",
                )

    # ---- emitting -------------------------------------------------------

    def args(self) -> dict[str, Any]:
        self.validate()
        data: dict[str, Any] = {}
        if self.title:
            data["title"] = self.title
        if self.intro:
            data["intro"] = self.intro
        if self.outro:
            data["outro"] = self.outro
        data["questions"] = [question.to_dict(index) for index, question in enumerate(self.questions)]
        if self.timeout_secs is not None:
            data["timeout_secs"] = self.timeout_secs
        return data

    def json(self, *, indent: int = 2) -> str:
        return json.dumps(self.args(), ensure_ascii=False, indent=indent)

    def compact(self) -> str:
        return json.dumps(self.args(), ensure_ascii=False, separators=(",", ":"))

    def fence(self) -> str:
        """The card as it goes into a reply body (```ask block)."""
        return "```ask\n" + self.json() + "\n```"

    def write(self, path: str | Path) -> dict[str, str]:
        """Write the payload and return the `file` pointer for the tool call."""
        target = Path(path)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(self.json() + "\n", encoding="utf-8")
        return {"file": str(path)}


# ---- helpers -----------------------------------------------------------


def _is_blank_default(value: Any) -> bool:
    if value is None:
        return True
    if isinstance(value, str):
        return value.strip() == ""
    if isinstance(value, (list, tuple)):
        return len(value) == 0
    return False


def _enum_default_ok(question: Question, item: Any) -> bool:
    """Mirror the runtime pick: option value, then label (case-insensitive), then 1-based index."""
    if isinstance(item, bool):
        return False
    if isinstance(item, int):
        return 1 <= item <= len(question.options)
    text = str(item).strip()
    if not text:
        return False
    if any(option.answer == text for option in question.options):
        return True
    if any(option.label.lower() == text.lower() for option in question.options):
        return True
    return text.isdigit() and 1 <= int(text) <= len(question.options)


def normalize_default(kind: str, value: Any) -> Any:
    """Shape `default` the way the runtime reads it. `None` means "omit"."""
    if _is_blank_default(value):
        return None
    if isinstance(value, (list, tuple)):
        items = [normalize_default(kind, item) for item in value]
        return [item for item in items if item is not None]
    if isinstance(value, bool):
        # Only boolean questions take a real bool; elsewhere the runtime reads text.
        return value if kind == "boolean" else str(value).lower()
    if kind == "enum":
        # An int is a 1-based index; keep it numeric so the runtime does not have
        # to guess between an index and an option that happens to be "2".
        return value if isinstance(value, int) else str(value).strip()
    if kind == "number" and isinstance(value, (int, float)):
        return value
    return str(value).strip()


def normalize_options(raw: Sequence[Any]) -> list[Option]:
    """Accept ["label"], [("label", "value")] or [{"label": ..., "value": ...}]."""
    options: list[Option] = []
    for index, item in enumerate(raw):
        if isinstance(item, Option):
            options.append(item)
        elif isinstance(item, str):
            options.append(Option(label=item))
        elif isinstance(item, Mapping):
            label = item.get("label")
            if not isinstance(label, str):
                _fail(f"options[{index}]", "缺少 label")
            value = item.get("value")
            fields = [
                _question_from_raw(field, f"options[{index}].fields[{field_index}]")
                for field_index, field in enumerate(item.get("fields") or [])
            ]
            options.append(
                Option(
                    label=label,
                    value=None if value is None else str(value),
                    opens_upload=bool(item.get("opens_upload")),
                    fields=fields,
                )
            )
        elif isinstance(item, (tuple, list)) and len(item) == 2:
            label, value = item
            options.append(Option(label=str(label), value=None if value is None else str(value)))
        else:
            _fail(f"options[{index}]", "应为字符串、二元组或 {label, value} 字典")
    return options


def _question_from_raw(raw: Any, path: str) -> Question:
    """Build one `Question` from a spec dict (also used for option fields)."""
    if isinstance(raw, Question):
        return raw
    if not isinstance(raw, Mapping):
        _fail(path, "应为对象")
    kind = raw.get("kind") or "enum"
    return Question(
        id=raw.get("id"),
        title=str(raw.get("title") or ""),
        kind=str(kind),
        options=normalize_options(raw.get("options") or []),
        multi_select=bool(raw.get("multi_select")),
        allow_other=raw.get("allow_other"),
        default=raw.get("default"),
        detail=raw.get("detail"),
        unit=raw.get("unit"),
        placeholder=raw.get("placeholder"),
        allow_upload=bool(raw.get("allow_upload")),
    )


def from_dict(spec: Mapping[str, Any]) -> Ask:
    """Rebuild an `Ask` from a spec file so it can be re-validated."""
    questions: list[Question] = [
        _question_from_raw(raw, f"questions[{index}]")
        for index, raw in enumerate(spec.get("questions") or [])
    ]
    return Ask(
        title=spec.get("title"),
        intro=spec.get("intro"),
        outro=spec.get("outro"),
        timeout_secs=spec.get("timeout_secs"),
        questions=questions,
    )


def _load(path: str) -> Mapping[str, Any]:
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise AskError(f"{path}: 文件不存在") from None
    except json.JSONDecodeError as err:
        raise AskError(f"{path}: JSON 解析失败（{err.msg}，第 {err.lineno} 行）") from None


def main(argv: Iterable[str] | None = None) -> int:
    import argparse

    parser = argparse.ArgumentParser(description="构建 / 校验 ask 卡片")
    sub = parser.add_subparsers(dest="command", required=True)

    build = sub.add_parser("build", help="校验并输出规范化 JSON")
    build.add_argument("spec")
    build.add_argument("-o", "--out")

    fence = sub.add_parser("fence", help="输出可贴进正文的 ```ask 块")
    fence.add_argument("spec")

    check = sub.add_parser("validate", help="只校验")
    check.add_argument("spec")

    args = parser.parse_args(list(argv) if argv is not None else None)
    try:
        card = from_dict(_load(args.spec))
        card.validate()
    except AskError as err:
        print(f"无效卡片 — {err}", file=sys.stderr)
        return 1

    if args.command == "validate":
        print("ok")
        return 0
    if args.command == "fence":
        print(card.fence())
        return 0
    if args.out:
        card.write(args.out)
        print(args.out)
    else:
        print(card.json())
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
