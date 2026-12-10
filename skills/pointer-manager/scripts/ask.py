#!/usr/bin/env python3
"""Build `ask_user` payloads that the Pointer runtime accepts.

The card protocol is one shape — a `questions[]` array — and this module is the
only place that has to know its rules. Skills build a card here instead of
hand-writing JSON, so a malformed card fails in Python with a field path rather
than at call time in the app.

    from ask import Ask

    card = (
        Ask(title="发布前有 3 项待确认")
        .enum("Q1", "目标环境", options=[("预发", "staging"), ("生产", "prod")])
        .boolean("Q2", "是否包含附件")
        .date("Q3", "生效日期")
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
MAX_QUESTIONS = 50
MIN_OPTIONS = 2
MAX_OPTIONS = 6
DEFAULT_ID_PREFIX = "Q"


class AskError(ValueError):
    """A card the runtime would reject, raised with the offending field path."""


def _fail(path: str, message: str) -> None:
    raise AskError(f"{path}: {message}")


@dataclass
class Option:
    label: str
    value: str | None = None

    @property
    def answer(self) -> str:
        return self.value if self.value not in (None, "") else self.label

    def to_dict(self) -> dict[str, str]:
        data = {"label": self.label}
        if self.value not in (None, ""):
            data["value"] = self.value
        return data


@dataclass
class Question:
    title: str
    id: str | None = None
    kind: str = "enum"
    options: list[Option] = field(default_factory=list)
    multi_select: bool = False
    allow_other: bool | None = None
    default: str | None = None
    unit: str | None = None

    def to_dict(self, index: int) -> dict[str, Any]:
        question_id = self.id or f"{DEFAULT_ID_PREFIX}{index + 1}"
        kind = self.kind
        is_enum = kind == "enum"
        data: dict[str, Any] = {"id": question_id, "title": self.title, "kind": kind}
        if is_enum:
            data["options"] = [option.to_dict() for option in self.options]
            data["multi_select"] = bool(self.multi_select)
            data["allow_other"] = True if self.allow_other is None else bool(self.allow_other)
        if self.default not in (None, ""):
            data["default"] = self.default
        if kind == "number" and self.unit:
            data["unit"] = self.unit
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
        default: str | None = None,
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
            )
        )

    def text(self, id: str | None, title: str, *, default: str | None = None) -> "Ask":
        return self.add(Question(id=id, title=title, kind="string", default=default))

    def number(
        self,
        id: str | None,
        title: str,
        *,
        unit: str | None = None,
        default: str | None = None,
    ) -> "Ask":
        return self.add(Question(id=id, title=title, kind="number", unit=unit, default=default))

    def boolean(self, id: str | None, title: str) -> "Ask":
        return self.add(Question(id=id, title=title, kind="boolean"))

    def date(self, id: str | None, title: str) -> "Ask":
        return self.add(Question(id=id, title=title, kind="date"))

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
                if question.default not in (None, "") and not any(
                    question.default in (option.answer, option.label) for option in question.options
                ):
                    _fail(f"{path}.default", f"{question.default!r} 不在选项中")
            elif question.options or question.multi_select:
                _fail(path, "只有 enum 能带 options / multi_select")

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
            options.append(Option(label=label, value=None if value is None else str(value)))
        elif isinstance(item, (tuple, list)) and len(item) == 2:
            label, value = item
            options.append(Option(label=str(label), value=None if value is None else str(value)))
        else:
            _fail(f"options[{index}]", "应为字符串、二元组或 {label, value} 字典")
    return options


def from_dict(spec: Mapping[str, Any]) -> Ask:
    """Rebuild an `Ask` from a spec file so it can be re-validated."""
    questions: list[Question] = []
    for index, raw in enumerate(spec.get("questions") or []):
        if not isinstance(raw, Mapping):
            _fail(f"questions[{index}]", "应为对象")
        kind = raw.get("kind") or "enum"
        questions.append(
            Question(
                id=raw.get("id"),
                title=str(raw.get("title") or ""),
                kind=str(kind),
                options=normalize_options(raw.get("options") or []),
                multi_select=bool(raw.get("multi_select")),
                allow_other=raw.get("allow_other"),
                default=raw.get("default"),
                unit=raw.get("unit"),
            )
        )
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
