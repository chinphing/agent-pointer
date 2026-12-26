#!/usr/bin/env python3
"""publish_package.py 的打包校验、multipart 与 dry-run 用例（unittest，零依赖）。

    python3 -m unittest scripts/test_publish_package.py
"""
from __future__ import annotations

import io
import json
import os
import sys
import tempfile
import unittest
import urllib.error
import zipfile
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import publish_package as pub  # noqa: E402


def write(path: Path, text: str = "x") -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def make_skill_dir(root: Path) -> Path:
    directory = root / "my-skill"
    write(directory / "SKILL.md", "---\nname: my-skill\n---\n")
    write(directory / "scripts" / "run.py", "print('ok')\n")
    return directory


def make_plugin_dir(root: Path) -> Path:
    directory = root / "my-plugin"
    write(directory / "pointer-plugin.toml", 'id = "my-plugin"\n')
    write(directory / "bin" / "tool.txt", "payload\n")
    return directory


def make_connector_dir(root: Path, manifest: str = "mcp.json") -> Path:
    directory = root / "my-connector"
    write(directory / manifest, '{"mcpServers":{}}\n')
    write(directory / "skills" / "helper" / "SKILL.md", "---\nname: helper\n---\n")
    return directory


def make_connector_dir_with_meta(
    root: Path,
    meta: dict | str | None = None,
    *,
    manifest: str = "mcp.json",
) -> Path:
    directory = make_connector_dir(root, manifest)
    if meta is not None:
        text = meta if isinstance(meta, str) else json.dumps(meta, ensure_ascii=False)
        write(directory / "connector.json", text)
    return directory


def zip_names(data: bytes) -> list[str]:
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        return sorted(info.filename for info in archive.infolist() if not info.is_dir())


def make_zip(entries: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, content in entries.items():
            archive.writestr(name, content)
    return buffer.getvalue()


class PackDirectoryTest(unittest.TestCase):
    def test_skill_directory_adds_slug_top_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            data, entries = pub.pack_package("skill", directory, "my-skill")
            self.assertEqual(entries, 2)
            self.assertEqual(
                zip_names(data), ["my-skill/SKILL.md", "my-skill/scripts/run.py"]
            )

    def test_directory_skips_cache_junk(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            write(directory / "scripts" / "__pycache__" / "run.cpython-312.pyc", "junk")
            write(directory / ".pytest_cache" / "README.md", "junk")
            data, entries = pub.pack_package("skill", directory, "my-skill")
            self.assertEqual(entries, 2)
            self.assertEqual(
                zip_names(data), ["my-skill/SKILL.md", "my-skill/scripts/run.py"]
            )

    def test_plugin_directory_adds_slug_top_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_plugin_dir(Path(tmp))
            data, entries = pub.pack_package("plugin", directory, "my-plugin")
            self.assertEqual(entries, 2)
            self.assertEqual(
                zip_names(data),
                ["my-plugin/bin/tool.txt", "my-plugin/pointer-plugin.toml"],
            )

    def test_plugin_directory_copies_avatar_to_zip_root(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_plugin_dir(Path(tmp))
            write(directory / "avatars" / "expert.png", "png-bytes")
            data, entries = pub.pack_package("plugin", directory, "my-plugin")
            # 原结构保留，同时在 zip 根多一份 avatars/expert.png。
            self.assertEqual(entries, 4)
            self.assertEqual(
                zip_names(data),
                [
                    "avatars/expert.png",
                    "my-plugin/avatars/expert.png",
                    "my-plugin/bin/tool.txt",
                    "my-plugin/pointer-plugin.toml",
                ],
            )

    def test_skill_directory_copies_avatar_fallback_to_zip_root(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            write(directory / "assets" / "avatar.png", "png-bytes")
            data, entries = pub.pack_package("skill", directory, "my-skill")
            self.assertEqual(entries, 4)
            self.assertEqual(
                zip_names(data),
                [
                    "assets/avatar.png",
                    "my-skill/SKILL.md",
                    "my-skill/assets/avatar.png",
                    "my-skill/scripts/run.py",
                ],
            )

    def test_avatar_copy_ignores_non_image_and_nested_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_plugin_dir(Path(tmp))
            write(directory / "avatars" / "readme.txt", "not an image")
            write(directory / "avatars" / "nested" / "deep.png", "nested")
            data, entries = pub.pack_package("plugin", directory, "my-plugin")
            self.assertEqual(entries, 4)
            names = zip_names(data)
            self.assertNotIn("avatars/readme.txt", names)
            self.assertNotIn("avatars/nested/deep.png", names)
            self.assertIn("my-plugin/avatars/readme.txt", names)

    def test_connector_directory_does_not_duplicate_avatar(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir(Path(tmp))
            write(directory / "avatars" / "icon.png", "png-bytes")
            data, entries = pub.pack_package("connector", directory, "my-connector")
            self.assertEqual(entries, 3)
            names = zip_names(data)
            self.assertEqual(names.count("avatars/icon.png"), 1)
            self.assertEqual(
                names, ["avatars/icon.png", "mcp.json", "skills/helper/SKILL.md"]
            )

    def test_connector_directory_keeps_root_layout(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir(Path(tmp))
            data, entries = pub.pack_package("connector", directory, "my-connector")
            self.assertEqual(entries, 2)
            self.assertEqual(
                zip_names(data),
                ["mcp.json", "skills/helper/SKILL.md"],
            )

    def test_connector_directory_accepts_cli_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir(Path(tmp), "cli.json")
            data, entries = pub.pack_package("connector", directory, "my-connector")
            self.assertEqual(entries, 2)
            self.assertIn("cli.json", zip_names(data))

    def test_connector_directory_requires_root_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "bad"
            write(directory / "sub" / "mcp.json", "{}\n")
            with self.assertRaises(pub.PublishError) as ctx:
                pub.pack_package("connector", directory, "bad")
            self.assertIn("mcp.json", str(ctx.exception))

    def test_connector_zip_single_top_dir_is_flattened(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            raw = make_zip(
                {
                    "my-connector/mcp.json": b"{}\n",
                    "my-connector/skills/helper/SKILL.md": b"---\nname: helper\n---\n",
                }
            )
            path = Path(tmp) / "pkg.zip"
            path.write_bytes(raw)
            data, entries = pub.pack_package("connector", path, "my-connector")
            self.assertEqual(entries, 2)
            self.assertEqual(zip_names(data), ["mcp.json", "skills/helper/SKILL.md"])

    def test_connector_zip_requires_root_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pkg.zip"
            path.write_bytes(make_zip({"a/b/mcp.json": b"{}\n"}))
            with self.assertRaises(pub.PublishError) as ctx:
                pub.pack_package("connector", path, "x")
            self.assertIn("mcp.json", str(ctx.exception))

    def test_skill_directory_requires_root_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "bad"
            # 只有子目录里有 SKILL.md，根目录没有 → 必须拒绝。
            write(directory / "sub" / "SKILL.md")
            with self.assertRaises(pub.PublishError) as ctx:
                pub.pack_package("skill", directory, "bad")
            self.assertIn("SKILL.md", str(ctx.exception))

    def test_plugin_directory_requires_root_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "bad"
            write(directory / "readme.md")
            with self.assertRaises(pub.PublishError) as ctx:
                pub.pack_package("plugin", directory, "bad")
            self.assertIn("pointer-plugin.toml", str(ctx.exception))

    def test_zip_input_is_uploaded_as_is(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            raw = make_zip({"SKILL.md": b"---\nname: x\n---\n"})
            path = Path(tmp) / "pkg.zip"
            path.write_bytes(raw)
            data, entries = pub.pack_package("skill", path, "x")
            self.assertEqual(data, raw)
            self.assertEqual(entries, 1)

    def test_zip_input_requires_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pkg.zip"
            path.write_bytes(make_zip({"README.md": b"hi"}))
            with self.assertRaises(pub.PublishError) as ctx:
                pub.pack_package("skill", path, "x")
            self.assertIn("SKILL.md", str(ctx.exception))

    def test_zip_rejects_path_traversal(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "evil.zip"
            path.write_bytes(make_zip({"../evil.txt": b"x", "SKILL.md": b"x"}))
            with self.assertRaises(pub.PublishError) as ctx:
                pub.pack_package("skill", path, "x")
            self.assertIn("非法路径", str(ctx.exception))

    def test_rejects_non_zip_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pkg.tar"
            path.write_bytes(b"not a zip")
            with self.assertRaises(pub.PublishError):
                pub.pack_package("skill", path, "x")


class LimitsTest(unittest.TestCase):
    def test_directory_entry_count_limit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            with mock.patch.object(pub, "MAX_ENTRIES", 1):
                with self.assertRaises(pub.PublishError) as ctx:
                    pub.pack_package("skill", directory, "my-skill")
                self.assertIn("条目数", str(ctx.exception))

    def test_skill_entry_size_limit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            with mock.patch.object(pub, "MAX_SKILL_ENTRY_BYTES", 4):
                with self.assertRaises(pub.PublishError) as ctx:
                    pub.pack_package("skill", directory, "my-skill")
                self.assertIn("超过", str(ctx.exception))

    def test_plugin_uses_plugin_entry_limit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_plugin_dir(Path(tmp))
            # 6 字节在技能上限下会超，但插件上限是 20 MiB，不应报错。
            with mock.patch.object(pub, "MAX_SKILL_ENTRY_BYTES", 4):
                data, entries = pub.pack_package("plugin", directory, "my-plugin")
            self.assertEqual(entries, 2)
            self.assertGreater(len(data), 0)

    def test_connector_uses_plugin_entry_limit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir(Path(tmp))
            with mock.patch.object(pub, "MAX_SKILL_ENTRY_BYTES", 4):
                data, entries = pub.pack_package("connector", directory, "my-connector")
            self.assertEqual(entries, 2)
            self.assertGreater(len(data), 0)

    def test_zip_size_limit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pkg.zip"
            path.write_bytes(make_zip({"SKILL.md": b"x"}))
            with mock.patch.object(pub, "MAX_ZIP_BYTES", 10):
                with self.assertRaises(pub.PublishError) as ctx:
                    pub.pack_package("skill", path, "x")
                self.assertIn("超过", str(ctx.exception))

    def test_zip_entry_count_limit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pkg.zip"
            path.write_bytes(
                make_zip({"SKILL.md": b"x", "a.txt": b"1", "b.txt": b"2"})
            )
            with mock.patch.object(pub, "MAX_ENTRIES", 2):
                with self.assertRaises(pub.PublishError) as ctx:
                    pub.pack_package("skill", path, "x")
                self.assertIn("条目数", str(ctx.exception))


class MultipartTest(unittest.TestCase):
    def test_builds_fields_and_binary_file_part(self) -> None:
        payload = b"PK\x03\x04\x00\xff\xferaw-bytes"
        content_type, body = pub.build_multipart(
            {"kind": "skill", "slug": "my-skill", "version": "1.0.0"},
            "package",
            "my-skill.zip",
            payload,
            boundary="----test",
        )
        self.assertEqual(content_type, "multipart/form-data; boundary=----test")
        self.assertIn(b'name="kind"\r\n\r\nskill\r\n', body)
        self.assertIn(b'name="slug"\r\n\r\nmy-skill\r\n', body)
        self.assertIn(
            b'Content-Disposition: form-data; name="package"; '
            b'filename="my-skill.zip"\r\n',
            body,
        )
        self.assertIn(b"Content-Type: application/zip\r\n\r\n", body)
        self.assertIn(payload, body)
        self.assertTrue(body.endswith(b"------test--\r\n"))

    def test_boundary_is_unique_when_omitted(self) -> None:
        one, _ = pub.build_multipart({"a": "1"}, "package", "x.zip", b"x")
        two, _ = pub.build_multipart({"a": "1"}, "package", "x.zip", b"x")
        self.assertTrue(one.startswith("multipart/form-data; boundary="))
        self.assertNotEqual(one, two)


class DryRunTest(unittest.TestCase):
    def run_main(self, argv: list[str]) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = pub.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_dry_run_prints_fields_and_size_without_request(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            argv = [
                "--kind", "skill",
                "--path", str(directory),
                "--slug", "my-skill",
                "--version", "1.0.0",
                "--name", "我的技能",
                "--description", "说明",
                "--activation", "default_on",
                "--library", "org",
                "--visibility", "all",
                "--dry-run",
            ]
            with mock.patch.dict(
                os.environ, {"POINTER_ADMIN_TOKEN": "ptr_admin_secret"}, clear=False
            ), mock.patch.object(pub, "publish") as publish:
                code, out, err = self.run_main(argv)

            self.assertEqual(code, 0, err)
            publish.assert_not_called()
            report = json.loads(out)
            self.assertTrue(report["dryRun"])
            self.assertEqual(report["fields"]["kind"], "skill")
            self.assertEqual(report["fields"]["slug"], "my-skill")
            self.assertEqual(report["fields"]["version"], "1.0.0")
            self.assertEqual(report["fields"]["name"], "我的技能")
            self.assertEqual(report["fields"]["description"], "说明")
            self.assertEqual(report["fields"]["activation"], "default_on")
            self.assertEqual(report["fields"]["library"], "org")
            self.assertEqual(report["fields"]["visibility"], "all")
            self.assertEqual(report["package"]["entries"], 2)
            self.assertGreater(report["package"]["bytes"], 0)
            self.assertNotIn("ptr_admin_secret", out + err)

    def test_dry_run_without_version_marks_auto(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            with mock.patch.object(pub, "publish") as publish:
                code, out, err = self.run_main(
                    [
                        "--kind", "skill",
                        "--path", str(directory),
                        "--slug", "my-skill",
                        "--dry-run",
                    ]
                )
            self.assertEqual(code, 0, err)
            publish.assert_not_called()
            report = json.loads(out)
            self.assertEqual(report["version"], "auto")
            self.assertNotIn("version", report["fields"])
            self.assertNotIn("library", report["fields"])
            self.assertEqual(report["fields"]["slug"], "my-skill")

    def test_dry_run_needs_no_credentials(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_plugin_dir(Path(tmp))
            with mock.patch.dict(os.environ, {}, clear=True):
                code, out, err = self.run_main(
                    [
                        "--kind", "plugin",
                        "--path", str(directory),
                        "--slug", "my-plugin",
                        "--version", "2.0.0",
                        "--dry-run",
                    ]
                )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertEqual(report["fields"]["kind"], "plugin")
            self.assertEqual(report["package"]["entries"], 2)

    def test_connector_dry_run_prints_fields_and_size(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir(Path(tmp))
            with mock.patch.dict(os.environ, {}, clear=True), mock.patch.object(
                pub, "publish"
            ) as publish:
                code, out, err = self.run_main(
                    [
                        "--kind", "connector",
                        "--path", str(directory),
                        "--slug", "my-connector",
                        "--version", "1.0.0",
                        "--dry-run",
                    ]
                )
            self.assertEqual(code, 0, err)
            publish.assert_not_called()
            report = json.loads(out)
            self.assertEqual(report["fields"]["kind"], "connector")
            self.assertEqual(report["fields"]["slug"], "my-connector")
            self.assertNotIn("library", report["fields"])
            self.assertEqual(report["package"]["entries"], 2)

    def test_connector_rejects_library(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir(Path(tmp))
            code, out, err = self.run_main(
                [
                    "--kind", "connector",
                    "--path", str(directory),
                    "--slug", "my-connector",
                    "--version", "1.0.0",
                    "--library", "org",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 1)
            self.assertIn("library", err)

    def test_dry_run_reports_missing_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "empty-skill"
            directory.mkdir()
            code, out, err = self.run_main(
                [
                    "--kind", "skill",
                    "--path", str(directory),
                    "--slug", "x",
                    "--version", "1.0.0",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 1)
            self.assertIn("SKILL.md", err)

    def test_plugin_rejects_library(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_plugin_dir(Path(tmp))
            code, out, err = self.run_main(
                [
                    "--kind", "plugin",
                    "--path", str(directory),
                    "--slug", "my-plugin",
                    "--version", "1.0.0",
                    "--library", "org",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 1)
            self.assertIn("library", err)


class ConnectorMetaBackfillTest(unittest.TestCase):
    def run_main(self, argv: list[str]) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = pub.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_connector_directory_backfills_name_and_description(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir_with_meta(
                Path(tmp),
                {"id": "my-connector", "name": " 演示连接器 ", "description": "一句话说明"},
            )
            code, out, err = self.run_main(
                [
                    "--kind", "connector",
                    "--path", str(directory),
                    "--slug", "my-connector",
                    "--version", "1.0.0",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertEqual(report["fields"]["name"], "演示连接器")
            self.assertEqual(report["fields"]["description"], "一句话说明")
            self.assertEqual(report["package"]["entries"], 3)

    def test_connector_zip_backfills_after_flattening(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "my-connector.zip"
            path.write_bytes(
                make_zip(
                    {
                        "my-connector/mcp.json": b"{}\n",
                        "my-connector/connector.json": json.dumps(
                            {"name": "压缩包连接器", "description": "zip 内元数据"},
                            ensure_ascii=False,
                        ).encode("utf-8"),
                    }
                )
            )
            code, out, err = self.run_main(
                [
                    "--kind", "connector",
                    "--path", str(path),
                    "--slug", "my-connector",
                    "--version", "1.0.0",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertEqual(report["fields"]["name"], "压缩包连接器")
            self.assertEqual(report["fields"]["description"], "zip 内元数据")

    def test_connector_explicit_args_override_connector_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir_with_meta(
                Path(tmp),
                {"name": "元数据名", "description": "元数据描述"},
            )
            code, out, err = self.run_main(
                [
                    "--kind", "connector",
                    "--path", str(directory),
                    "--slug", "my-connector",
                    "--version", "1.0.0",
                    "--name", "显式名",
                    "--description", "显式描述",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertEqual(report["fields"]["name"], "显式名")
            self.assertEqual(report["fields"]["description"], "显式描述")

    def test_connector_explicit_name_keeps_meta_description(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir_with_meta(
                Path(tmp),
                {"name": "元数据名", "description": "元数据描述"},
            )
            code, out, err = self.run_main(
                [
                    "--kind", "connector",
                    "--path", str(directory),
                    "--slug", "my-connector",
                    "--version", "1.0.0",
                    "--name", "显式名",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertEqual(report["fields"]["name"], "显式名")
            self.assertEqual(report["fields"]["description"], "元数据描述")

    def test_connector_without_connector_json_leaves_fields_empty(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir(Path(tmp))
            code, out, err = self.run_main(
                [
                    "--kind", "connector",
                    "--path", str(directory),
                    "--slug", "my-connector",
                    "--version", "1.0.0",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertNotIn("name", report["fields"])
            self.assertNotIn("description", report["fields"])

    def test_connector_invalid_connector_json_is_ignored(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir_with_meta(Path(tmp), "{not json")
            code, out, err = self.run_main(
                [
                    "--kind", "connector",
                    "--path", str(directory),
                    "--slug", "my-connector",
                    "--version", "1.0.0",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertNotIn("name", report["fields"])
            self.assertNotIn("description", report["fields"])

    def test_connector_non_string_meta_fields_are_ignored(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_connector_dir_with_meta(
                Path(tmp),
                {"name": 123, "description": "描述"},
            )
            code, out, err = self.run_main(
                [
                    "--kind", "connector",
                    "--path", str(directory),
                    "--slug", "my-connector",
                    "--version", "1.0.0",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertNotIn("name", report["fields"])
            self.assertNotIn("description", report["fields"])

    def test_skill_ignores_connector_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            write(
                directory / "connector.json",
                json.dumps({"name": "不该回填", "description": "不该回填"}, ensure_ascii=False),
            )
            code, out, err = self.run_main(
                [
                    "--kind", "skill",
                    "--path", str(directory),
                    "--slug", "my-skill",
                    "--version", "1.0.0",
                    "--dry-run",
                ]
            )
            self.assertEqual(code, 0, err)
            report = json.loads(out)
            self.assertNotIn("name", report["fields"])
            self.assertNotIn("description", report["fields"])

    def test_parse_connector_meta_handles_missing_fields(self) -> None:
        self.assertEqual(pub.parse_connector_meta('{"name":" A "}'), ("A", ""))
        self.assertEqual(pub.parse_connector_meta("[]"), ("", ""))
        self.assertEqual(pub.parse_connector_meta(b'{"description":null}'), ("", ""))


class FakeResponse:
    def __init__(self, body: bytes) -> None:
        self._body = body

    def __enter__(self) -> "FakeResponse":
        return self

    def __exit__(self, *args: object) -> None:
        return None

    def read(self) -> bytes:
        return self._body


class RequestTest(unittest.TestCase):
    def test_success_sends_bearer_and_prints_summary(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            response_body = json.dumps(
                {
                    "ok": True,
                    "created": True,
                    "resource": {"id": "r1", "kind": "skill", "slug": "my-skill"},
                    "version": {"id": "v1", "version": "1.0.0"},
                    "extra": "should-not-be-printed",
                }
            ).encode()
            captured = {}

            def fake_urlopen(request, timeout=0):
                captured["url"] = request.full_url
                captured["auth"] = request.get_header("Authorization")
                captured["content_type"] = request.get_header("Content-type")
                captured["body"] = request.data
                return FakeResponse(response_body)

            with mock.patch.object(pub.urllib.request, "urlopen", fake_urlopen):
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    code = pub.main(
                        [
                            "--kind", "skill",
                            "--path", str(directory),
                            "--slug", "my-skill",
                            "--version", "1.0.0",
                            "--base-url", "https://console.example.com/",
                            "--token", "ptr_admin_secret",
                        ]
                    )

            self.assertEqual(code, 0, err.getvalue())
            self.assertEqual(
                captured["url"],
                "https://console.example.com/api/admin/market/publish",
            )
            self.assertEqual(captured["auth"], "Bearer ptr_admin_secret")
            self.assertTrue(captured["content_type"].startswith("multipart/form-data; boundary="))
            self.assertIn(b'name="kind"\r\n\r\nskill\r\n', captured["body"])
            summary = json.loads(out.getvalue())
            self.assertTrue(summary["ok"])
            self.assertTrue(summary["created"])
            self.assertEqual(summary["resource"]["id"], "r1")
            self.assertNotIn("extra", summary)
            self.assertNotIn("ptr_admin_secret", out.getvalue() + err.getvalue())

    def test_omitted_version_is_not_sent_to_server(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            captured = {}

            def fake_urlopen(request, timeout=0):
                captured["body"] = request.data
                return FakeResponse(
                    json.dumps(
                        {
                            "ok": True,
                            "created": True,
                            "resource": {"id": "r1", "kind": "skill", "slug": "my-skill"},
                            "version": {"id": "v1", "version": "1.0.1"},
                        }
                    ).encode()
                )

            with mock.patch.object(pub.urllib.request, "urlopen", fake_urlopen):
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    code = pub.main(
                        [
                            "--kind", "skill",
                            "--path", str(directory),
                            "--slug", "my-skill",
                            "--base-url", "https://console.example.com",
                            "--token", "ptr_admin_secret",
                        ]
                    )

            self.assertEqual(code, 0, err.getvalue())
            self.assertNotIn(b'name="version"', captured["body"])
            self.assertIn(b'name="slug"\r\n\r\nmy-skill\r\n', captured["body"])
            summary = json.loads(out.getvalue())
            self.assertEqual(summary["version"]["version"], "1.0.1")

    def test_http_error_prints_server_message(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))

            def fake_urlopen(request, timeout=0):
                raise urllib.error.HTTPError(
                    request.full_url,
                    401,
                    "Unauthorized",
                    {},
                    io.BytesIO(json.dumps({"message": "令牌无效"}).encode()),
                )

            with mock.patch.object(pub.urllib.request, "urlopen", fake_urlopen):
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    code = pub.main(
                        [
                            "--kind", "skill",
                            "--path", str(directory),
                            "--slug", "my-skill",
                            "--version", "1.0.0",
                            "--base-url", "https://console.example.com",
                            "--token", "ptr_admin_secret",
                        ]
                    )

            self.assertEqual(code, 1)
            self.assertIn("401", err.getvalue())
            self.assertIn("令牌无效", err.getvalue())
            self.assertNotIn("ptr_admin_secret", out.getvalue() + err.getvalue())

    def test_missing_token_fails_before_request(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            with mock.patch.dict(os.environ, {}, clear=True), mock.patch.object(
                pub.urllib.request, "urlopen"
            ) as urlopen:
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    code = pub.main(
                        [
                            "--kind", "skill",
                            "--path", str(directory),
                            "--slug", "my-skill",
                            "--version", "1.0.0",
                            "--base-url", "https://console.example.com",
                        ]
                    )
            self.assertEqual(code, 1)
            urlopen.assert_not_called()
            self.assertIn("POINTER_ADMIN_TOKEN", err.getvalue())


class PluginIdParseTest(unittest.TestCase):
    def test_reads_plugin_section_id(self) -> None:
        text = '[plugin]\nid = "workbuddy.demo"\nname = "演示"\n'
        self.assertEqual(pub.parse_plugin_id(text), "workbuddy.demo")

    def test_ignores_other_sections_and_accepts_quotes(self) -> None:
        text = "[skills]\nid = \"not-this\"\n\n[plugin]\nid = 'workbuddy.demo' # 注释\n"
        self.assertEqual(pub.parse_plugin_id(text), "workbuddy.demo")

    def test_falls_back_to_top_level_id(self) -> None:
        self.assertEqual(pub.parse_plugin_id('id = "my-plugin"\n'), "my-plugin")

    def test_missing_id_returns_empty(self) -> None:
        self.assertEqual(pub.parse_plugin_id("[plugin]\nname = \"x\"\n"), "")

    def test_reads_id_from_zip_package(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pkg.zip"
            path.write_bytes(
                make_zip(
                    {
                        "my-plugin/pointer-plugin.toml": b'[plugin]\nid = "workbuddy.zip"\n',
                        "my-plugin/bin/tool.txt": b"x",
                    }
                )
            )
            self.assertEqual(pub.plugin_id_for_source("plugin", path), "workbuddy.zip")

    def test_non_plugin_kind_needs_no_id(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            self.assertEqual(pub.plugin_id_for_source("skill", directory), "")

    def test_plugin_without_id_raises(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "bad-plugin"
            write(directory / "pointer-plugin.toml", '[plugin]\nname = "x"\n')
            with self.assertRaises(pub.PublishError) as ctx:
                pub.plugin_id_for_source("plugin", directory)
            self.assertIn("[plugin].id", str(ctx.exception))


class PluginPayloadTest(unittest.TestCase):
    def plugin_dir(self, root: Path, payload: str = '[plugin]\nid = "workbuddy.my-plugin"\n') -> Path:
        directory = root / "my-plugin"
        write(directory / "pointer-plugin.toml", payload)
        write(directory / "bin" / "tool.txt", "payload\n")
        return directory

    def run_publish(
        self,
        directory: Path,
        responses: list[dict],
    ) -> tuple[int, str, str, list[dict]]:
        calls: list[dict] = []

        def fake_urlopen(request, timeout=0):
            body = json.dumps(responses[len(calls)]).encode()
            calls.append(
                {
                    "method": request.get_method(),
                    "url": request.full_url,
                    "auth": request.get_header("Authorization"),
                    "content_type": request.get_header("Content-type"),
                    "body": request.data,
                }
            )
            return FakeResponse(body)

        out, err = io.StringIO(), io.StringIO()
        with mock.patch.object(pub.urllib.request, "urlopen", fake_urlopen):
            with redirect_stdout(out), redirect_stderr(err):
                code = pub.main(
                    [
                        "--kind", "plugin",
                        "--path", str(directory),
                        "--slug", "my-plugin",
                        "--version", "1.0.0",
                        "--base-url", "https://console.example.com/",
                        "--token", "ptr_admin_secret",
                    ]
                )
        return code, out.getvalue(), err.getvalue(), calls

    def test_publish_plugin_puts_plugin_id_into_payload(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = self.plugin_dir(Path(tmp))
            code, out, err, calls = self.run_publish(
                directory,
                [
                    {
                        "ok": True,
                        "created": True,
                        "resource": {
                            "id": "r1",
                            "kind": "plugin",
                            "slug": "my-plugin",
                            "payload": {"note": "keep-me"},
                        },
                        "version": {"id": "v1", "version": "1.0.0"},
                    },
                    {"id": "r1", "payload": {"note": "keep-me", "pluginId": "workbuddy.my-plugin"}},
                ],
            )
            self.assertEqual(code, 0, err)
            self.assertEqual(len(calls), 2)
            self.assertEqual(calls[0]["method"], "POST")
            self.assertEqual(calls[0]["url"], "https://console.example.com/api/admin/market/publish")
            put = calls[1]
            self.assertEqual(put["method"], "PUT")
            self.assertEqual(put["url"], "https://console.example.com/api/admin/resources/r1")
            self.assertEqual(put["auth"], "Bearer ptr_admin_secret")
            self.assertEqual(put["content_type"], "application/json")
            # 已有 payload 字段要保留，只补 pluginId。
            self.assertEqual(
                json.loads(put["body"].decode("utf-8")),
                {"payload": {"note": "keep-me", "pluginId": "workbuddy.my-plugin"}},
            )
            summary = json.loads(out)
            self.assertEqual(summary["pluginId"], "workbuddy.my-plugin")
            self.assertEqual(summary["resource"]["id"], "r1")
            self.assertNotIn("ptr_admin_secret", out + err)

    def test_skill_publish_does_not_put_payload(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = make_skill_dir(Path(tmp))
            calls: list[str] = []

            def fake_urlopen(request, timeout=0):
                calls.append(request.get_method())
                return FakeResponse(
                    json.dumps(
                        {
                            "ok": True,
                            "created": True,
                            "resource": {"id": "r1", "kind": "skill", "slug": "my-skill"},
                            "version": {"id": "v1", "version": "1.0.0"},
                        }
                    ).encode()
                )

            with mock.patch.object(pub.urllib.request, "urlopen", fake_urlopen):
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    code = pub.main(
                        [
                            "--kind", "skill",
                            "--path", str(directory),
                            "--slug", "my-skill",
                            "--version", "1.0.0",
                            "--base-url", "https://console.example.com",
                            "--token", "ptr_admin_secret",
                        ]
                    )
            self.assertEqual(code, 0, err.getvalue())
            self.assertEqual(calls, ["POST"])
            self.assertNotIn("pluginId", json.loads(out.getvalue()))

    def test_missing_plugin_id_fails_before_upload(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = self.plugin_dir(Path(tmp), '[plugin]\nname = "x"\n')
            with mock.patch.object(pub.urllib.request, "urlopen") as urlopen:
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    code = pub.main(
                        [
                            "--kind", "plugin",
                            "--path", str(directory),
                            "--slug", "my-plugin",
                            "--version", "1.0.0",
                            "--base-url", "https://console.example.com",
                            "--token", "ptr_admin_secret",
                        ]
                    )
            self.assertEqual(code, 1)
            self.assertIn("[plugin].id", err.getvalue())
            urlopen.assert_not_called()

    def test_missing_resource_id_fails_after_publish(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = self.plugin_dir(Path(tmp))
            code, out, err, calls = self.run_publish(
                directory,
                [
                    {"ok": True, "created": True, "resource": {}, "version": {"id": "v1"}},
                ],
            )
            self.assertEqual(code, 1)
            self.assertIn("resource.id", err)
            self.assertEqual(len(calls), 1)

    def test_put_error_surfaces_server_message(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = self.plugin_dir(Path(tmp))
            calls: list[str] = []

            def fake_urlopen(request, timeout=0):
                calls.append(request.get_method())
                if request.get_method() == "POST":
                    return FakeResponse(
                        json.dumps(
                            {
                                "ok": True,
                                "created": True,
                                "resource": {"id": "r1", "kind": "plugin", "slug": "my-plugin"},
                                "version": {"id": "v1", "version": "1.0.0"},
                            }
                        ).encode()
                    )
                raise urllib.error.HTTPError(
                    request.full_url,
                    403,
                    "Forbidden",
                    {},
                    io.BytesIO(json.dumps({"message": "缺少 plugin:write"}).encode()),
                )

            with mock.patch.object(pub.urllib.request, "urlopen", fake_urlopen):
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    code = pub.main(
                        [
                            "--kind", "plugin",
                            "--path", str(directory),
                            "--slug", "my-plugin",
                            "--version", "1.0.0",
                            "--base-url", "https://console.example.com",
                            "--token", "ptr_admin_secret",
                        ]
                    )
            self.assertEqual(code, 1)
            self.assertEqual(calls, ["POST", "PUT"])
            self.assertIn("403", err.getvalue())
            self.assertIn("缺少 plugin:write", err.getvalue())

    def test_dry_run_prints_plugin_id_without_request(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = self.plugin_dir(Path(tmp))
            with mock.patch.object(pub, "publish") as publish:
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    code = pub.main(
                        [
                            "--kind", "plugin",
                            "--path", str(directory),
                            "--slug", "my-plugin",
                            "--dry-run",
                        ]
                    )
            self.assertEqual(code, 0, err.getvalue())
            publish.assert_not_called()
            report = json.loads(out.getvalue())
            self.assertEqual(report["pluginId"], "workbuddy.my-plugin")


if __name__ == "__main__":
    unittest.main(verbosity=2)
