#!/usr/bin/env python3
"""convert_workbuddy.py 的转换用例（unittest，零依赖，只用临时目录里的假专家包）。

    python3 -m unittest scripts/test_convert_workbuddy.py
"""
from __future__ import annotations

import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import convert_workbuddy as conv  # noqa: E402


def write(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def make_expert(root: Path, name: str = "demo-expert") -> Path:
    """最小 WorkBuddy 专家包：plugin.json + 1 技能 + 1 agent + hooks + .mcp.json。"""
    pkg = root / name
    write(
        pkg / ".codebuddy-plugin" / "plugin.json",
        json.dumps(
            {
                "name": name,
                "displayName": {"zh": "演示专家", "en": "Demo Expert"},
                "description": "演示用专家包",
                "version": "1.2.0",
                "author": {"name": "demo"},
                "hooks": {
                    "PreToolUse": [
                        {
                            "matcher": "Bash",
                            "hooks": [
                                {
                                    "type": "command",
                                    "command": "${CODEBUDDY_PLUGIN_ROOT}/scripts/guard.sh",
                                }
                            ],
                        }
                    ]
                },
            },
            ensure_ascii=False,
        ),
    )
    write(
        pkg / "skills" / "demo-skill" / "SKILL.md",
        "---\n"
        "name: demo-skill\n"
        "description: 演示技能\n"
        "allowed-tools: Read, Bash(git status)\n"
        "---\n"
        "# 演示技能\n\n正文第一段。\n",
    )
    write(
        pkg / "agents" / "demo-expert.md",
        "---\n"
        "name: demo-expert\n"
        "displayName: 演示专家\n"
        "description: 演示 agent\n"
        "skills: demo-skill\n"
        "---\n"
        "# 演示专家\n\n你是演示助手。\n",
    )
    write(
        pkg / ".mcp.json",
        json.dumps(
            {
                "mcpServers": {
                    "demo-http": {"type": "http", "url": "https://mcp.example.com/mcp"},
                    "demo-stdio": {"command": "npx", "args": ["-y", "demo-mcp"]},
                }
            }
        ),
    )
    return pkg


class ConvertOneTest(unittest.TestCase):
    def test_writes_manifest_skill_agent_and_hooks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            pkg = make_expert(Path(tmp))
            out_root = Path(tmp) / "out"
            out_root.mkdir()
            report = conv.convert_one(pkg, out_root)
            self.assertEqual(report["plugin_id"], "workbuddy.demo-expert")
            out = out_root / "workbuddy.demo-expert"

            manifest = (out / "pointer-plugin.toml").read_text(encoding="utf-8")
            self.assertIn("[plugin]", manifest)
            self.assertIn('id = "workbuddy.demo-expert"', manifest)
            self.assertIn('name = "演示专家"', manifest)
            self.assertIn('version = "1.2.0"', manifest)
            self.assertIn("[skills]", manifest)
            self.assertIn("[agents]", manifest)
            self.assertIn("[hooks]", manifest)
            self.assertIn('path = "hooks/hooks.json"', manifest)
            self.assertIn("[[mcp_servers.server]]", manifest)
            self.assertIn('transport = "http"', manifest)
            self.assertIn('url = "https://mcp.example.com/mcp"', manifest)
            self.assertIn('transport = "stdio"', manifest)

            skill_text = (out / "skills" / "demo-skill" / "SKILL.md").read_text(
                encoding="utf-8"
            )
            self.assertTrue(skill_text.startswith("---\n"))
            frontmatter = skill_text.split("---\n", 2)[1]
            self.assertIn('name: "demo-skill"', frontmatter)
            self.assertIn('description: "演示技能"', frontmatter)
            # WorkBuddy 工具名映射到 Pointer 工具名。
            self.assertIn("- \"file_read\"", frontmatter)
            self.assertIn("- \"terminal(git status)\"", frontmatter)

            agent_text = (out / "agents" / "demo-expert" / "AGENT.md").read_text(
                encoding="utf-8"
            )
            agent_fm = agent_text.split("---\n", 2)[1]
            self.assertIn('id: "demo-expert"', agent_fm)
            self.assertIn('role: "worker"', agent_fm)
            self.assertIn("defaultSkillIds:", agent_fm)
            self.assertIn('- "demo-skill"', agent_fm)

            hooks = json.loads(
                (out / "hooks" / "hooks.json").read_text(encoding="utf-8")
            )
            self.assertEqual(hooks["hooks"]["PreToolUse"][0]["command"], "scripts/guard.sh")


class CliTest(unittest.TestCase):
    def run_main(self, argv: list[str]) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = conv.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_all_converts_and_writes_report(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "plugins"
            make_expert(root)
            out = Path(tmp) / "out"
            report_path = Path(tmp) / "report.json"
            code, out_text, err = self.run_main(
                [
                    "--all",
                    "--source-root", str(root),
                    "--out", str(out),
                    "--report", str(report_path),
                ]
            )
            self.assertEqual(code, 0, err)
            self.assertEqual(json.loads(out_text)["converted"], 1)
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["converted"], 1)
            self.assertEqual(report["failed"], 0)
            self.assertTrue(
                (out / "workbuddy.demo-expert" / "pointer-plugin.toml").is_file()
            )

    def test_bad_package_is_reported_as_failure(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "plugins"
            write(root / "broken" / "README.md", "no manifest\n")
            out = Path(tmp) / "out"
            report_path = Path(tmp) / "report.json"
            # --source 指向缺 plugin.json 的目录 → 报错并以非 0 退出。
            code, out_text, err = self.run_main(
                ["--source", str(root / "broken"), "--out", str(out), "--report", str(report_path)]
            )
            self.assertEqual(code, 1)
            self.assertIn("FAILED", err)
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["converted"], 0)
            self.assertEqual(report["failed"], 1)

    def test_help_exits_zero(self) -> None:
        with self.assertRaises(SystemExit) as ctx:
            self.run_main(["--help"])
        self.assertEqual(ctx.exception.code, 0)


class ToolMapTest(unittest.TestCase):
    def test_maps_builtin_tools_and_keeps_mcp(self) -> None:
        self.assertEqual(conv.map_tool_name("Read"), "file_read")
        self.assertEqual(conv.map_tool_name("Bash(git status)"), "terminal(git status)")
        self.assertEqual(conv.map_tool_name("mcp__srv__tool"), "mcp__srv__tool")
        self.assertEqual(conv.map_tool_name("Unknown"), "Unknown")


if __name__ == "__main__":
    unittest.main(verbosity=2)
