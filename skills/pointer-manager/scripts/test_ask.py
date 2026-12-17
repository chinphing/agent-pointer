#!/usr/bin/env python3
"""ask.py 的校验与输出用例（unittest，零依赖）。

    python3 scripts/test_ask.py
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from ask import Ask, AskError, Option, from_dict, normalize_options  # noqa: E402


def sample() -> Ask:
    return (
        Ask(title="发布前有 3 项待确认", timeout_secs=0)
        .enum("Q1", "目标环境", options=[("预发", "staging"), ("生产", "prod")])
        .boolean("Q2", "是否包含附件")
        .date("Q3", "生效日期")
    )


class BuildTest(unittest.TestCase):
    def test_emits_the_runtime_shape(self) -> None:
        data = sample().args()
        self.assertEqual(data["title"], "发布前有 3 项待确认")
        self.assertEqual(data["timeout_secs"], 0)
        self.assertEqual([q["id"] for q in data["questions"]], ["Q1", "Q2", "Q3"])

        first = data["questions"][0]
        self.assertEqual(first["kind"], "enum")
        self.assertEqual(first["options"], [{"label": "预发", "value": "staging"}, {"label": "生产", "value": "prod"}])
        self.assertTrue(first["allow_other"])

        second = data["questions"][1]
        self.assertEqual(second["kind"], "boolean")
        self.assertNotIn("options", second)

    def test_omitted_timeout_emits_no_field(self) -> None:
        # Omitting means "the runtime default" (600s), not "wait forever".
        self.assertNotIn("timeout_secs", Ask().text(None, "备注").args())

    def test_description_is_never_emitted(self) -> None:
        # The protocol dropped `questions[].description`; emitting it is dead
        # weight the runtime silently discards.
        for question in sample().args()["questions"]:
            self.assertNotIn("description", question)

    def test_missing_id_is_numbered(self) -> None:
        card = Ask().text(None, "备注").text(None, "补充")
        self.assertEqual([q["id"] for q in card.args()["questions"]], ["Q1", "Q2"])

    def test_explicit_id_is_kept(self) -> None:
        # `Q1`/`Q2` is only the default: a caller that has to follow a format the
        # user asked for can still set its own key.
        card = Ask().text("budget", "经费项目").text("Q2", "备注")
        self.assertEqual([q["id"] for q in card.args()["questions"]], ["budget", "Q2"])

    def test_value_defaults_to_label(self) -> None:
        self.assertEqual(Option(label="生产").answer, "生产")
        self.assertEqual(Option(label="生产", value="").answer, "生产")
        self.assertEqual(Option(label="生产", value="prod").answer, "prod")

    def test_option_shorthands(self) -> None:
        self.assertEqual(len(normalize_options(["甲", "乙"])), 2)
        self.assertEqual(normalize_options([("甲", "a")])[0].answer, "a")
        self.assertEqual(normalize_options([{"label": "甲"}])[0].answer, "甲")

    def test_non_enum_fields_are_dropped(self) -> None:
        data = Ask().text("Q1", "备注", default="无").args()["questions"][0]
        self.assertNotIn("options", data)
        self.assertNotIn("allow_other", data)
        self.assertEqual(data["default"], "无")

    def test_unit_only_on_number(self) -> None:
        card = Ask().number("Q1", "每日标准", unit="元/天").text("Q2", "备注")
        questions = card.args()["questions"]
        self.assertEqual(questions[0]["unit"], "元/天")
        self.assertNotIn("unit", questions[1])

    def test_detail_is_emitted_and_trimmed(self) -> None:
        data = Ask().text("Q1", "备注", detail="  分两行写：\n1. 甲\n2. 乙  ").args()["questions"][0]
        self.assertEqual(data["detail"], "分两行写：\n1. 甲\n2. 乙")

    def test_blank_detail_is_dropped(self) -> None:
        for detail in (None, "", "   \n "):
            data = Ask().text("Q1", "备注", detail=detail).args()["questions"][0]
            self.assertNotIn("detail", data)

    def test_enum_default_accepts_index_value_and_label(self) -> None:
        options = [("预发", "staging"), ("生产", "prod")]
        for default in (1, "2", "staging", "生产"):
            data = Ask().enum("Q1", "环境", options=options, default=default).args()["questions"][0]
            self.assertEqual(data["default"], default, default)

    def test_multi_select_default_emits_a_list(self) -> None:
        card = Ask().enum(
            "Q1", "章节", options=["概览", "明细", "附录"], multi=True, default=[1, "附录"]
        )
        self.assertEqual(card.args()["questions"][0]["default"], [1, "附录"])

    def test_boolean_and_date_defaults(self) -> None:
        card = Ask().boolean("Q1", "是否包含附件", default=True).date("Q2", "生效日期", default="2026-01-05")
        first, second = card.args()["questions"]
        self.assertIs(first["default"], True)
        self.assertEqual(second["default"], "2026-01-05")

    def test_number_default_keeps_numeric_type(self) -> None:
        data = Ask().number("Q1", "每日标准", default=350).args()["questions"][0]
        self.assertEqual(data["default"], 350)
        self.assertIsInstance(data["default"], int)

    def test_placeholder_lands_on_free_form_controls(self) -> None:
        card = (
            Ask()
            .text("Q1", "经费项目编号", placeholder="  如：BZ2026001  ")
            .number("Q2", "每日标准", unit="元/天", placeholder="如 350")
            .enum("Q3", "经费项目", options=[("甲", "a"), ("乙", "b")], placeholder="如：BZ2026003")
        )
        first, second, third = card.args()["questions"]
        self.assertEqual(first["placeholder"], "如：BZ2026001")
        self.assertEqual(second["placeholder"], "如 350")
        self.assertEqual(third["placeholder"], "如：BZ2026003")

    def test_blank_placeholder_is_dropped(self) -> None:
        data = Ask().text("Q1", "备注", placeholder="   ").args()["questions"][0]
        self.assertNotIn("placeholder", data)


class RejectTest(unittest.TestCase):
    def assert_rejects(self, card: Ask, fragment: str) -> None:
        with self.assertRaises(AskError) as ctx:
            card.validate()
        self.assertIn(fragment, str(ctx.exception))

    def test_empty_card(self) -> None:
        self.assert_rejects(Ask(title="空"), "questions")

    def test_a_long_pending_list_is_allowed(self) -> None:
        card = Ask()
        for index in range(50):
            card.text(f"M{index}", "备注")
        self.assertEqual(len(card.args()["questions"]), 50)

    def test_too_many_questions(self) -> None:
        card = Ask()
        for index in range(51):
            card.text(f"M{index}", "备注")
        self.assert_rejects(card, "最多 50 个问题")

    def test_duplicate_ids(self) -> None:
        self.assert_rejects(Ask().text("Q1", "甲").text("Q1", "乙"), "重复的 id")

    def test_enum_needs_one_to_six_options(self) -> None:
        # 一项是合法的：另一条路是输入框（allow_other）或 opens_upload 选项。
        single = Ask().enum("Q1", "环境", options=["只有一个"])
        self.assertEqual(len(single.args()["questions"][0]["options"]), 1)
        self.assert_rejects(Ask().enum("Q1", "环境", options=[]), "需要 1–6 个选项")
        self.assert_rejects(Ask().enum("Q1", "环境", options=[str(i) for i in range(7)]), "需要 1–6 个选项")

    def test_duplicate_answer_values(self) -> None:
        card = Ask().enum("Q1", "环境", options=[("预发", "prod"), ("生产", "prod")])
        self.assert_rejects(card, "与同题其它选项重复")

    def test_default_must_match_an_option(self) -> None:
        card = Ask().enum("Q1", "环境", options=["预发", "生产"], default="灰度")
        self.assert_rejects(card, "既不是选项值/标签")

    def test_default_index_out_of_range(self) -> None:
        card = Ask().enum("Q1", "环境", options=["预发", "生产"], default=3)
        self.assert_rejects(card, "1–2 的序号")

    def test_single_select_rejects_two_defaults(self) -> None:
        card = Ask().enum("Q1", "环境", options=["预发", "生产"], default=["预发", "生产"])
        self.assert_rejects(card, "单选只能预选 1 个")

    def test_unknown_kind(self) -> None:
        card = Ask().add(__import__("ask").Question(title="甲", kind="radio"))
        self.assert_rejects(card, "kind")

    def test_negative_timeout(self) -> None:
        card = sample()
        card.timeout_secs = -1
        self.assert_rejects(card, "timeout_secs")

    def test_empty_title(self) -> None:
        self.assert_rejects(Ask().text("Q1", "   "), "title")

    def test_placeholder_on_a_boxless_kind_is_rejected(self) -> None:
        # Spec files bypass the builders, so the check has to live in validate():
        # `boolean` has no box and a native date input drops placeholders.
        for kind in ("boolean", "date"):
            spec = {"questions": [{"title": "生效日期", "kind": kind, "placeholder": "2026-01-01"}]}
            self.assert_rejects(from_dict(spec), "placeholder")


class OutputTest(unittest.TestCase):
    def test_fence_wraps_the_payload(self) -> None:
        fence = sample().fence()
        self.assertTrue(fence.startswith("```ask\n"))
        self.assertTrue(fence.endswith("\n```"))
        self.assertEqual(json.loads(fence.split("\n", 1)[1].rsplit("\n", 1)[0])["title"], "发布前有 3 项待确认")

    def test_write_returns_a_file_pointer(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            pointer = sample().write(Path(tmp) / "nested" / "ask.json")
            self.assertEqual(pointer, {"file": str(Path(tmp) / "nested" / "ask.json")})
            self.assertEqual(json.loads(Path(pointer["file"]).read_text())["questions"][0]["id"], "Q1")

    def test_round_trip(self) -> None:
        original = sample()
        rebuilt = from_dict(json.loads(original.json()))
        self.assertEqual(rebuilt.args(), original.args())

    def test_round_trip_keeps_placeholder(self) -> None:
        original = Ask().text("Q1", "经费项目编号", placeholder="如：BZ2026001")
        rebuilt = from_dict(json.loads(original.json()))
        self.assertEqual(
            rebuilt.args()["questions"][0]["placeholder"],
            "如：BZ2026001",
            "从 spec 文件重建后不能把输入提示丢掉",
        )

    def test_round_trip_keeps_detail_and_default(self) -> None:
        # Spec files go through `from_dict`; a dropped field would silently
        # un-prefill the card the CLI just validated.
        original = (
            Ask(title="确认")
            .enum("Q1", "环境", options=["预发", "生产"], default=2, detail="只在生产发布时改")
            .boolean("Q2", "含附件", default=False)
        )
        rebuilt = from_dict(json.loads(original.json()))
        self.assertEqual(rebuilt.args(), original.args())

    def test_cli_validate_and_build(self) -> None:
        import ask as ask_module

        with tempfile.TemporaryDirectory() as tmp:
            spec = Path(tmp) / "spec.json"
            spec.write_text(sample().json(), encoding="utf-8")
            self.assertEqual(ask_module.main(["validate", str(spec)]), 0)

            out = Path(tmp) / "out.json"
            self.assertEqual(ask_module.main(["build", str(spec), "-o", str(out)]), 0)
            self.assertTrue(out.exists())

            bad = Path(tmp) / "bad.json"
            bad.write_text(json.dumps({"questions": []}), encoding="utf-8")
            self.assertEqual(ask_module.main(["validate", str(bad)]), 1)


class UploadTest(unittest.TestCase):
    """附件入口：要么由选项自己打开选择器，要么给题目挂回形针，二选一。"""

    def test_option_can_be_the_upload_action(self) -> None:
        data = (
            Ask()
            .enum(
                "Q1",
                "差旅费 · 缺高铁票",
                options=[
                    {"label": "上传材料", "value": "upload", "opens_upload": True},
                    {"label": "已知晓", "value": "ack"},
                ],
            )
            .args()
        )
        options = data["questions"][0]["options"]
        self.assertTrue(options[0]["opens_upload"])
        self.assertNotIn("opens_upload", options[1], "没声明就不该出现在载荷里")
        self.assertNotIn("allow_upload", data["questions"][0])

    def test_question_level_upload_flag_survives_a_round_trip(self) -> None:
        data = (
            Ask()
            .enum(
                "Q1",
                "发票 · 抬头与公司不符",
                options=[("已重开", "reissued"), ("已知晓", "ack")],
                allow_upload=True,
            )
            .args()
        )
        self.assertTrue(data["questions"][0]["allow_upload"])
        rebuilt = from_dict(data).args()
        self.assertTrue(
            rebuilt["questions"][0]["allow_upload"],
            "从 spec 文件重建后不能把附件能力丢掉",
        )

    def test_two_upload_entries_on_one_question_is_rejected(self) -> None:
        with self.assertRaises(AskError) as ctx:
            Ask().enum(
                "Q1",
                "差旅费",
                options=[
                    {"label": "上传材料", "value": "upload", "opens_upload": True},
                    {"label": "已知晓", "value": "ack"},
                ],
                allow_upload=True,
            ).args()
        self.assertIn("opens_upload", str(ctx.exception))

    def test_allow_upload_alone_is_fine(self) -> None:
        data = Ask().enum(
            "Q1", "发票", options=[("已重开", "reissued"), ("已知晓", "ack")], allow_upload=True
        ).args()
        self.assertTrue(data["questions"][0]["allow_upload"])


class OptionFieldsTest(unittest.TestCase):
    def _card(self, **option_extra: object) -> Ask:
        return Ask().enum(
            "Q1",
            "导出方式",
            options=[
                {
                    "label": "导出全部",
                    "value": "all",
                    "fields": [
                        {"title": "导出条数", "kind": "number", "unit": "条", "default": 100},
                        {"title": "是否压缩打包", "kind": "boolean", "default": False},
                    ],
                    **option_extra,
                },
                {"label": "只预览", "value": "preview"},
            ],
        )

    def test_fields_serialize_under_their_option(self) -> None:
        data = self._card().args()
        option = data["questions"][0]["options"][0]
        self.assertEqual([f["id"] for f in option["fields"]], ["F1", "F2"])
        self.assertEqual(option["fields"][0]["title"], "导出条数")
        self.assertEqual(option["fields"][0]["unit"], "条")
        self.assertEqual(option["fields"][0]["default"], 100)
        self.assertEqual(option["fields"][1]["kind"], "boolean")
        self.assertIs(option["fields"][1]["default"], False)
        self.assertNotIn("fields", data["questions"][0]["options"][1])
        rebuilt = from_dict(data).args()
        self.assertEqual(rebuilt, data)

    def test_multi_select_options_cannot_carry_fields(self) -> None:
        with self.assertRaises(AskError) as ctx:
            Ask().enum(
                "Q1",
                "章节",
                options=[{"label": "概览", "fields": [{"title": "页数", "kind": "number"}]}],
                multi=True,
            ).args()
        self.assertIn("多选题", str(ctx.exception))

    def test_upload_option_cannot_carry_fields(self) -> None:
        with self.assertRaises(AskError) as ctx:
            self._card(opens_upload=True).args()
        self.assertIn("上传选项", str(ctx.exception))

    def test_nested_fields_are_rejected(self) -> None:
        with self.assertRaises(AskError) as ctx:
            Ask().enum(
                "Q1",
                "导出方式",
                options=[
                    {
                        "label": "导出全部",
                        "fields": [
                            {
                                "title": "格式",
                                "kind": "enum",
                                "options": [
                                    {"label": "CSV", "fields": [{"title": "分隔符", "kind": "string"}]}
                                ],
                            }
                        ],
                    }
                ],
            ).args()
        self.assertIn("嵌套", str(ctx.exception))

    def test_duplicate_field_ids_are_rejected(self) -> None:
        with self.assertRaises(AskError) as ctx:
            Ask().enum(
                "Q1",
                "导出方式",
                options=[
                    {
                        "label": "导出全部",
                        "fields": [
                            {"id": "F1", "title": "条数", "kind": "number"},
                            {"id": "F1", "title": "格式", "kind": "string"},
                        ],
                    }
                ],
            ).args()
        self.assertIn("重复", str(ctx.exception))

    def test_more_than_six_fields_are_rejected(self) -> None:
        with self.assertRaises(AskError):
            Ask().enum(
                "Q1",
                "导出方式",
                options=[
                    {
                        "label": "导出全部",
                        "fields": [
                            {"title": f"属性{index}", "kind": "string"} for index in range(7)
                        ],
                    }
                ],
            ).args()


if __name__ == "__main__":
    unittest.main(verbosity=2)
