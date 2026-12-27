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

    def test_prefers_profession_over_display_name(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            pkg = make_expert(Path(tmp), "indie-coach")
            manifest_path = pkg / ".codebuddy-plugin" / "plugin.json"
            data = json.loads(manifest_path.read_text(encoding="utf-8"))
            data["displayName"] = {"zh": "创迪", "en": "Indy"}
            data["profession"] = {"zh": "独立创业教练", "en": "Indie Founder Coach"}
            manifest_path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")

            out_root = Path(tmp) / "out"
            out_root.mkdir()
            report = conv.convert_one(pkg, out_root)
            manifest = (out_root / "workbuddy.indie-coach" / "pointer-plugin.toml").read_text(
                encoding="utf-8"
            )
            self.assertIn('name = "独立创业教练"', manifest)
            self.assertNotIn('name = "创迪"', manifest)
            self.assertEqual(report["name_source"], "profession")
            # 人格名不影响 agent 自己的展示名。
            agent = (out_root / "workbuddy.indie-coach" / "agents" / "demo-expert" / "AGENT.md").read_text(
                encoding="utf-8"
            )
            self.assertIn('name: "演示专家"', agent)

    def test_missing_profession_falls_back_to_agent_title(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            pkg = make_expert(Path(tmp), "legacy-finance")
            manifest_path = pkg / ".codebuddy-plugin" / "plugin.json"
            data = json.loads(manifest_path.read_text(encoding="utf-8"))
            data.pop("displayName", None)
            manifest_path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
            write(
                pkg / "agents" / "demo-expert.md",
                "---\nname: demo-expert\ndescription: 旧版专家\n---\n# 记账账（财务会计专家）\n\n正文。\n",
            )

            out_root = Path(tmp) / "out"
            out_root.mkdir()
            report = conv.convert_one(pkg, out_root)
            manifest = (out_root / "workbuddy.legacy-finance" / "pointer-plugin.toml").read_text(
                encoding="utf-8"
            )
            self.assertIn('name = "财务会计专家"', manifest)
            self.assertEqual(report["name_source"], "agent-title")

    def test_team_lead_display_name_avatar_and_skill_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "team-expert"
            write(
                pkg / ".codebuddy-plugin" / "plugin.json",
                json.dumps(
                    {
                        "name": "team-expert",
                        "displayName": {"zh": "演示专家团", "en": "Demo Team"},
                        "description": "团队专家",
                        "version": "2.0.0",
                        "expertType": "team",
                        "agentName": "team-lead",
                        "teamInfo": {
                            "leadAgent": "team-lead",
                            "memberAgents": ["team-pm"],
                        },
                        "agents": ["./agents/team-lead.md", "./agents/team-pm.md"],
                        "skills": ["./skills/shared-skill"],
                        "avatar": "avatars/team.png",
                        "members": [
                            {
                                "id": "team-lead",
                                "name": {"zh": "团长"},
                                "avatar": "avatars/lead.png",
                            },
                            {
                                "id": "team-pm",
                                "name": {"zh": "产品"},
                                "avatar": "avatars/pm.png",
                            },
                        ],
                    },
                    ensure_ascii=False,
                ),
            )
            write(
                pkg / "skills" / "shared-skill" / "SKILL.md",
                "---\nname: shared-skill\ndescription: 共享技能\n---\n# 共享技能\n",
            )
            write(pkg / "agents" / "team-lead.md", "---\nname: team-lead\n---\n# 团长\n")
            write(pkg / "agents" / "team-pm.md", "---\nname: team-pm\n---\n# 产品\n")
            (pkg / "avatars").mkdir(parents=True)
            (pkg / "avatars" / "team.png").write_bytes(b"team")
            (pkg / "avatars" / "lead.png").write_bytes(b"lead")
            (pkg / "avatars" / "pm.png").write_bytes(b"pm")

            out_root = root / "out"
            out_root.mkdir()
            report = conv.convert_one(pkg, out_root)
            out = out_root / "workbuddy.team-expert"

            manifest = (out / "pointer-plugin.toml").read_text(encoding="utf-8")
            self.assertIn('name = "演示专家团"', manifest)
            self.assertIn('lead = "team-lead"', manifest)
            self.assertIn('teamInfo = ', manifest)
            self.assertEqual(report["lead"], "team-lead")
            self.assertEqual(report["avatar"], "avatars/000-avatar.png")
            # plugin.json.avatar 声明的 team.png 必须排到 avatars/ 第一张。
            self.assertEqual((out / "avatars" / "000-avatar.png").read_bytes(), b"team")

            lead_text = (out / "agents" / "team-lead" / "AGENT.md").read_text(
                encoding="utf-8"
            )
            self.assertIn('name: "团长"', lead_text)
            self.assertIn('baseAgent: "general"', lead_text)
            self.assertIn('avatar: "avatars/lead.png"', lead_text)
            self.assertIn('  - "shared-skill"', lead_text)

            pm_text = (out / "agents" / "team-pm" / "AGENT.md").read_text(
                encoding="utf-8"
            )
            self.assertIn('name: "产品"', pm_text)
            self.assertIn('avatar: "avatars/pm.png"', pm_text)
            # agent 未写 skills → 用 plugin.json.skills 清单兜底。
            self.assertIn('  - "shared-skill"', pm_text)
            self.assertEqual(report["agents"][1]["skills_source"], "plugin")

    def test_agent_name_selects_lead_and_skips_localized_copy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "sec-expert"
            write(
                pkg / ".codebuddy-plugin" / "plugin.json",
                json.dumps(
                    {
                        "name": "sec-expert",
                        "description": "安全专家",
                        "version": "1.0.0",
                        "expertType": "agent",
                        "agentName": "sec-expert",
                        "agents": "./agents/",
                    },
                    ensure_ascii=False,
                ),
            )
            write(pkg / "agents" / "sec-expert.md", "---\nname: sec-expert\n---\n# EN\n")
            write(
                pkg / "agents" / "SecExpert_zh.md",
                "---\nname: 腾讯安全专家\n---\n# 中文\n",
            )
            out_root = root / "out"
            out_root.mkdir()
            report = conv.convert_one(pkg, out_root)
            out = out_root / "workbuddy.sec-expert"

            manifest = (out / "pointer-plugin.toml").read_text(encoding="utf-8")
            self.assertIn('lead = "sec-expert"', manifest)
            self.assertEqual(report["lead"], "sec-expert")
            self.assertEqual(report["skipped_agents"], ["SecExpert_zh.md"])
            self.assertEqual(
                [a["id"] for a in report["agents"]], ["sec-expert"]
            )
            self.assertFalse((out / "agents" / "腾讯安全专家").exists())
            settings = json.loads((out / "settings.json").read_text(encoding="utf-8"))
            self.assertEqual(settings["agent"], "sec-expert")

    def test_agent_without_skills_falls_back_to_all_converted_skills(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "no-skill-list"
            write(
                pkg / ".codebuddy-plugin" / "plugin.json",
                json.dumps(
                    {
                        "name": "no-skill-list",
                        "displayName": {"zh": "无清单专家"},
                        "description": "演示",
                        "version": "1.0.0",
                        "expertType": "agent",
                        "agentName": "no-skill-list",
                    },
                    ensure_ascii=False,
                ),
            )
            write(
                pkg / "skills" / "auto-skill" / "SKILL.md",
                "---\nname: auto-skill\ndescription: 自动兜底\n---\n# x\n",
            )
            write(
                pkg / "agents" / "no-skill-list.md",
                "---\nname: no-skill-list\n---\n# x\n",
            )
            out_root = root / "out"
            out_root.mkdir()
            report = conv.convert_one(pkg, out_root)
            agent = report["agents"][0]
            self.assertEqual(agent["skills"], ["auto-skill"])
            self.assertEqual(agent["skills_source"], "plugin")

    def test_lenient_frontmatter_handles_duplicate_keys_and_colons(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "messy-yaml"
            write(
                pkg / ".codebuddy-plugin" / "plugin.json",
                json.dumps(
                    {
                        "name": "messy-yaml",
                        "description": "演示",
                        "version": "1.0.0",
                        "expertType": "agent",
                        "agentName": "messy-yaml",
                    },
                    ensure_ascii=False,
                ),
            )
            write(
                pkg / "agents" / "messy-yaml.md",
                "---\n"
                "name: messy-yaml\n"
                "displayName: 凌乱专家\n"
                "displayName: 凌乱专家\n"
                "description: Messy YAML: routes requests to experts\n"
                "---\n"
                "# x\n",
            )
            out_root = root / "out"
            out_root.mkdir()
            report = conv.convert_one(pkg, out_root)
            self.assertEqual(report["agents"][0]["display_name"], "凌乱专家")
            agent_text = (
                out_root / "workbuddy.messy-yaml" / "agents" / "messy-yaml" / "AGENT.md"
            ).read_text(encoding="utf-8")
            self.assertIn(
                'description: "Messy YAML: routes requests to experts"',
                agent_text,
            )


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


def make_connector_market(root: Path) -> Path:
    """root 即 connectors-marketplace 根：connectors/<id>/ + icons/<id>.<ext> + 元数据。"""
    (root / "connectors").mkdir(parents=True, exist_ok=True)
    (root / "icons").mkdir(parents=True, exist_ok=True)
    return root


def make_connector(
    market: Path,
    name: str,
    *,
    icon_ext: str | None = "png",
    manifest: str = "mcp.json",
) -> Path:
    pkg = market / "connectors" / name
    if manifest == "mcp.json":
        write(
            pkg / "mcp.json",
            json.dumps(
                {
                    "mcpServers": {
                        name: {"type": "streamableHttp", "url": f"https://{name}.example.com/mcp"}
                    }
                },
                ensure_ascii=False,
            ),
        )
    else:
        write(pkg / "cli.json", json.dumps({"init": {"darwin": [name, "--version"]}}))
    write(
        pkg / "skills" / f"{name}-skill" / "SKILL.md",
        "---\nname: x\n---\n# 连接器技能\n",
    )
    if icon_ext:
        (market / "icons" / f"{name}.{icon_ext}").write_bytes(b"icon-bytes")
    return pkg


def write_market_meta(market: Path, entries: list[dict]) -> None:
    write(
        market / ".codebuddy-connector" / "connectors.json",
        json.dumps({"connectors": entries}, ensure_ascii=False),
    )


class ConvertConnectorTest(unittest.TestCase):
    def test_copies_package_icon_and_meta(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            market = make_connector_market(Path(tmp) / "market")
            pkg = make_connector(market, "demo-connector", icon_ext="png")
            write_market_meta(
                market,
                [
                    {
                        "id": "demo-connector",
                        "name": "演示连接器",
                        "description_zh": "演示用连接器",
                        "version": "2.0.0",
                        "auth_mode": "server-side",
                    }
                ],
            )
            out_root = Path(tmp) / "out"
            out_root.mkdir()
            meta = conv.load_connector_market_meta([market])
            report = conv.convert_connector(
                pkg, out_root, icons_dir=conv.find_icons_dir(pkg), market_meta=meta
            )
            self.assertEqual(report["connector_id"], "demo-connector")
            self.assertEqual(report["avatar"], "avatars/demo-connector.png")
            self.assertTrue(report["meta"])

            out = out_root / "demo-connector"
            self.assertTrue((out / "mcp.json").is_file())
            self.assertTrue((out / "skills" / "demo-connector-skill" / "SKILL.md").is_file())
            self.assertEqual((out / "avatars" / "demo-connector.png").read_bytes(), b"icon-bytes")

            saved = json.loads((out / "connector.json").read_text(encoding="utf-8"))
            self.assertEqual(saved["id"], "demo-connector")
            self.assertEqual(saved["name"], "演示连接器")
            self.assertEqual(saved["description"], "演示用连接器")
            self.assertEqual(saved["version"], "2.0.0")
            self.assertEqual(saved["authMode"], "server-side")

    def test_connector_without_icon_is_fine(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            market = make_connector_market(Path(tmp) / "market")
            pkg = make_connector(market, "no-icon", icon_ext=None)
            out_root = Path(tmp) / "out"
            out_root.mkdir()
            report = conv.convert_connector(
                pkg, out_root, icons_dir=conv.find_icons_dir(pkg), market_meta={}
            )
            self.assertIsNone(report["avatar"])
            self.assertFalse(report["meta"])
            out = out_root / "no-icon"
            self.assertTrue((out / "mcp.json").is_file())
            self.assertFalse((out / "avatars").exists())
            self.assertFalse((out / "connector.json").exists())

    def test_existing_package_avatar_is_not_overwritten(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            market = make_connector_market(Path(tmp) / "market")
            pkg = make_connector(market, "own-avatar", icon_ext="png")
            (pkg / "avatars").mkdir(parents=True)
            (pkg / "avatars" / "own.png").write_bytes(b"own-bytes")
            out_root = Path(tmp) / "out"
            out_root.mkdir()
            report = conv.convert_connector(
                pkg, out_root, icons_dir=conv.find_icons_dir(pkg), market_meta={}
            )
            self.assertIsNone(report["avatar"])
            out = out_root / "own-avatar"
            self.assertEqual((out / "avatars" / "own.png").read_bytes(), b"own-bytes")
            self.assertFalse((out / "avatars" / "own-avatar.png").exists())


class ConnectorCliTest(unittest.TestCase):
    def run_main(self, argv: list[str]) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = conv.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_all_from_marketplace_root_copies_icons(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            market = make_connector_market(Path(tmp) / "connectors-marketplace")
            make_connector(market, "alpha", icon_ext="png")
            make_connector(market, "beta", icon_ext="svg")
            make_connector(market, "gamma", icon_ext=None, manifest="cli.json")
            write_market_meta(
                market,
                [
                    {"id": "alpha", "name": "阿尔法"},
                    {"id": "beta", "name": "贝塔"},
                    {"id": "gamma", "name": "伽马"},
                ],
            )
            out = Path(tmp) / "out"
            report_path = Path(tmp) / "report.json"
            code, out_text, err = self.run_main(
                [
                    "--connectors",
                    "--all",
                    "--source-root",
                    str(market),
                    "--out",
                    str(out),
                    "--report",
                    str(report_path),
                ]
            )
            self.assertEqual(code, 0, err)
            self.assertEqual(json.loads(out_text)["converted"], 3)
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["converted"], 3)
            self.assertEqual(report["failed"], 0)

            self.assertEqual((out / "alpha" / "avatars" / "alpha.png").read_bytes(), b"icon-bytes")
            self.assertEqual((out / "beta" / "avatars" / "beta.svg").read_bytes(), b"icon-bytes")
            self.assertTrue((out / "gamma" / "cli.json").is_file())
            self.assertFalse((out / "gamma" / "avatars").exists())
            for name, display in (("alpha", "阿尔法"), ("beta", "贝塔"), ("gamma", "伽马")):
                saved = json.loads((out / name / "connector.json").read_text(encoding="utf-8"))
                self.assertEqual(saved["name"], display)

    def test_all_from_connectors_dir_finds_parent_icons(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            market = make_connector_market(Path(tmp) / "connectors-marketplace")
            make_connector(market, "alpha", icon_ext="png")
            out = Path(tmp) / "out"
            code, out_text, err = self.run_main(
                [
                    "--connectors",
                    "--all",
                    "--source-root",
                    str(market / "connectors"),
                    "--out",
                    str(out),
                ]
            )
            self.assertEqual(code, 0, err)
            self.assertEqual(json.loads(out_text)["converted"], 1)
            self.assertEqual((out / "alpha" / "avatars" / "alpha.png").read_bytes(), b"icon-bytes")

    def test_single_source_with_slug_renames_package_and_avatar(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            market = make_connector_market(Path(tmp) / "connectors-marketplace")
            pkg = make_connector(market, "alpha", icon_ext="webp")
            out = Path(tmp) / "out"
            code, out_text, err = self.run_main(
                [
                    "--connectors",
                    "--source",
                    str(pkg),
                    "--slug",
                    "alpha-v2",
                    "--out",
                    str(out),
                ]
            )
            self.assertEqual(code, 0, err)
            self.assertEqual(json.loads(out_text)["converted"], 1)
            self.assertEqual((out / "alpha-v2" / "avatars" / "alpha-v2.webp").read_bytes(), b"icon-bytes")
            self.assertFalse((out / "alpha").exists())

    def test_bad_connector_is_reported_as_failure(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            market = make_connector_market(Path(tmp) / "market")
            write(market / "connectors" / "broken" / "README.md", "no manifest\n")
            out = Path(tmp) / "out"
            report_path = Path(tmp) / "report.json"
            code, out_text, err = self.run_main(
                [
                    "--connectors",
                    "--source",
                    str(market / "connectors" / "broken"),
                    "--out",
                    str(out),
                    "--report",
                    str(report_path),
                ]
            )
            self.assertEqual(code, 1)
            self.assertIn("FAILED", err)
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["converted"], 0)
            self.assertEqual(report["failed"], 1)


class ToolMapTest(unittest.TestCase):
    def test_maps_builtin_tools_and_keeps_mcp(self) -> None:
        self.assertEqual(conv.map_tool_name("Read"), "file_read")
        self.assertEqual(conv.map_tool_name("Bash(git status)"), "terminal(git status)")
        self.assertEqual(conv.map_tool_name("mcp__srv__tool"), "mcp__srv__tool")
        self.assertEqual(conv.map_tool_name("Unknown"), "Unknown")


if __name__ == "__main__":
    unittest.main(verbosity=2)
