#!/usr/bin/env python3
"""admin_publish_package 工具单测：参数校验、dryRun、真实发布（stub）与插件 pluginId 回写。"""
from __future__ import annotations

import json
import sys
import tempfile
import time
import unittest
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

import publish  # noqa: E402
from admin_client import AdminClient, AdminError  # noqa: E402
from stub_admin import StubAdmin  # noqa: E402


class PublishToolTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.token_path = self.root / "auth.json"
        self._write_token()

        self.skill_dir = self.root / "demo-skill"
        (self.skill_dir / "references").mkdir(parents=True)
        (self.skill_dir / "SKILL.md").write_text(
            "---\nname: demo-skill\ndescription: 演示技能\n---\n\n# demo\n", encoding="utf-8"
        )
        (self.skill_dir / "references" / "guide.md").write_text("guide\n", encoding="utf-8")

        self.plugin_dir = self.root / "demo-plugin"
        self.plugin_dir.mkdir()
        (self.plugin_dir / "pointer-plugin.toml").write_text(
            '[plugin]\nid = "acme.demo"\nname = "演示插件"\n', encoding="utf-8"
        )

        self.connector_dir = self.root / "demo-connector"
        self.connector_dir.mkdir()
        (self.connector_dir / "mcp.json").write_text('{"mcpServers": {}}', encoding="utf-8")
        (self.connector_dir / "connector.json").write_text(
            json.dumps(
                {"id": "demo-connector", "name": "演示连接器", "description": "连接器描述"},
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )

    def _write_token(self, **overrides):
        data = {
            "admin_base": "",
            "access_token": "at-1",
            "refresh_token": "rt-1",
            "expires_at": time.time() + 3600,
        }
        data.update(overrides)
        self.token_path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")

    def _run(self, args, base="http://127.0.0.1:9"):
        client = AdminClient(base=base, token_path=self.token_path)
        return json.loads(publish.run_publish_package(client, args))

    def _multipart_fields(self, raw: bytes, content_type: str) -> tuple:
        """拆 multipart：返回 (字段字典, 文件名, zip 字节)。"""
        boundary = content_type.split("boundary=", 1)[1].encode()
        fields = {}
        filename = ""
        zip_bytes = b""
        for chunk in raw.split(b"--" + boundary):
            if not chunk or chunk in (b"--\r\n", b"--"):
                continue
            head, _, body = chunk.partition(b"\r\n\r\n")
            body = body[:-2] if body.endswith(b"\r\n") else body
            head_text = head.decode("utf-8")
            if 'name="package"' in head_text:
                filename = head_text.split('filename="', 1)[1].split('"', 1)[0]
                zip_bytes = body
            else:
                name = head_text.split('name="', 1)[1].split('"', 1)[0]
                fields[name] = body.decode("utf-8")
        return fields, filename, zip_bytes

    # ---- 参数校验 ----

    def test_missing_required_args(self):
        for args, expected in (
            ({"path": "/tmp/x", "slug": "x"}, "缺少 kind"),
            ({"kind": "skill", "slug": "x"}, "缺少 path"),
            ({"kind": "skill", "path": "/tmp/x"}, "缺少 slug"),
        ):
            with self.assertRaises(AdminError) as ctx:
                self._run(args)
            self.assertIn(expected, str(ctx.exception))

    def test_invalid_kind_slug_version(self):
        with self.assertRaises(AdminError) as ctx:
            self._run({"kind": "theme", "path": str(self.skill_dir), "slug": "x"})
        self.assertIn("kind", str(ctx.exception))

        with self.assertRaises(AdminError) as ctx:
            self._run({"kind": "skill", "path": str(self.skill_dir), "slug": "a/b"})
        self.assertIn("slug", str(ctx.exception))

        with self.assertRaises(AdminError) as ctx:
            self._run(
                {"kind": "skill", "path": str(self.skill_dir), "slug": "x", "version": "1.0 0"}
            )
        self.assertIn("版本号", str(ctx.exception))

    def test_library_only_for_skill(self):
        with self.assertRaises(AdminError) as ctx:
            self._run(
                {
                    "kind": "plugin",
                    "path": str(self.plugin_dir),
                    "slug": "demo-plugin",
                    "library": "user",
                    "dryRun": True,
                }
            )
        self.assertIn("library", str(ctx.exception))

    def test_missing_manifest_reports_actionable_error(self):
        empty = self.root / "empty"
        empty.mkdir()
        with self.assertRaises(AdminError) as ctx:
            self._run({"kind": "skill", "path": str(empty), "slug": "x", "dryRun": True})
        self.assertIn("SKILL.md", str(ctx.exception))

    def test_plugin_without_plugin_id_is_rejected_before_request(self):
        bad = self.root / "bad-plugin"
        bad.mkdir()
        (bad / "pointer-plugin.toml").write_text('[plugin]\nname = "无 id"\n', encoding="utf-8")
        with StubAdmin() as stub:
            with self.assertRaises(AdminError) as ctx:
                self._run(
                    {"kind": "plugin", "path": str(bad), "slug": "bad-plugin", "dryRun": True},
                    base=stub.base,
                )
            self.assertEqual(stub.requests, [])
        self.assertIn("[plugin].id", str(ctx.exception))

    # ---- dryRun ----

    def test_dry_run_skill_reports_fields_entries_bytes(self):
        payload = self._run(
            {
                "kind": "skill",
                "path": str(self.skill_dir),
                "slug": "demo-skill",
                "version": "1.2.3",
                "name": "演示技能",
                "description": "一句话说明",
                "activation": "default_on",
                "library": "org",
                "visibility": "all",
                "dryRun": True,
            }
        )
        self.assertEqual(
            payload["fields"],
            {
                "kind": "skill",
                "slug": "demo-skill",
                "version": "1.2.3",
                "name": "演示技能",
                "description": "一句话说明",
                "activation": "default_on",
                "library": "org",
                "visibility": "all",
            },
        )
        self.assertEqual(payload["entries"], 2)
        self.assertGreater(payload["bytes"], 0)
        self.assertTrue(payload["dryRun"])

    def test_dry_run_without_version_omits_version_field(self):
        payload = self._run(
            {"kind": "skill", "path": str(self.skill_dir), "slug": "demo-skill", "dryRun": True}
        )
        self.assertNotIn("version", payload["fields"])

    def test_dry_run_connector_backfills_name_and_description(self):
        payload = self._run(
            {"kind": "connector", "path": str(self.connector_dir), "slug": "demo-connector", "dryRun": True}
        )
        self.assertEqual(payload["fields"]["name"], "演示连接器")
        self.assertEqual(payload["fields"]["description"], "连接器描述")

    def test_dry_run_connector_explicit_name_wins(self):
        payload = self._run(
            {
                "kind": "connector",
                "path": str(self.connector_dir),
                "slug": "demo-connector",
                "name": "显式名字",
                "dryRun": True,
            }
        )
        self.assertEqual(payload["fields"]["name"], "显式名字")
        self.assertEqual(payload["fields"]["description"], "连接器描述")

    def test_dry_run_accepts_zip_path(self):
        zip_path = self.root / "demo-skill.zip"
        with zipfile.ZipFile(zip_path, "w") as archive:
            archive.write(self.skill_dir / "SKILL.md", "demo-skill/SKILL.md")
        payload = self._run(
            {"kind": "skill", "path": str(zip_path), "slug": "demo-skill", "dryRun": True}
        )
        self.assertEqual(payload["entries"], 1)
        self.assertTrue(payload["ok"])

    def test_dry_run_missing_path(self):
        with self.assertRaises(AdminError):
            self._run(
                {"kind": "skill", "path": str(self.root / "nope"), "slug": "x", "dryRun": True}
            )

    # ---- 真实发布（stub） ----

    def test_publish_skill_posts_multipart_with_fields(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/api/admin/market/publish",
                lambda req: (
                    200,
                    {
                        "ok": True,
                        "created": True,
                        "resource": {"id": "res_1", "kind": "skill", "slug": "demo-skill"},
                        "version": {"id": "ver_1", "version": "1.0.0"},
                    },
                ),
            )
            payload = self._run(
                {
                    "kind": "skill",
                    "path": str(self.skill_dir),
                    "slug": "demo-skill",
                    "name": "演示技能",
                    "activation": "optional",
                    "library": "user",
                },
                base=stub.base,
            )
            record = stub.requests[0]
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["status"], 200)
        self.assertTrue(payload["body"]["created"])
        self.assertNotIn("pluginId", payload)
        self.assertEqual(record["headers"]["authorization"], "Bearer at-1")
        content_type = record["headers"]["content-type"]
        self.assertTrue(content_type.startswith("multipart/form-data; boundary="))
        fields, filename, zip_bytes = self._multipart_fields(record["body"], content_type)
        self.assertEqual(
            fields,
            {
                "kind": "skill",
                "slug": "demo-skill",
                "name": "演示技能",
                "activation": "optional",
                "library": "user",
            },
        )
        self.assertEqual(filename, "demo-skill.zip")
        with zipfile.ZipFile(_BytesIO(zip_bytes)) as archive:
            names = sorted(archive.namelist())
        self.assertEqual(names, ["demo-skill/SKILL.md", "demo-skill/references/guide.md"])

    def test_publish_connector_uses_backfilled_fields(self):
        with StubAdmin() as stub:
            stub.json(
                "POST",
                "/api/admin/market/publish",
                200,
                {"ok": True, "resource": {"id": "res_c"}, "version": {"id": "ver_c"}},
            )
            payload = self._run(
                {"kind": "connector", "path": str(self.connector_dir), "slug": "demo-connector"},
                base=stub.base,
            )
            record = stub.requests[0]
        self.assertTrue(payload["ok"])
        content_type = record["headers"]["content-type"]
        fields, filename, zip_bytes = self._multipart_fields(record["body"], content_type)
        self.assertEqual(fields["name"], "演示连接器")
        self.assertEqual(fields["description"], "连接器描述")
        self.assertEqual(filename, "demo-connector.zip")
        with zipfile.ZipFile(_BytesIO(zip_bytes)) as archive:
            names = sorted(archive.namelist())
        self.assertEqual(names, ["connector.json", "mcp.json"])

    def test_publish_plugin_writes_payload_plugin_id(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/api/admin/market/publish",
                lambda req: (
                    200,
                    {
                        "ok": True,
                        "created": True,
                        "resource": {"id": "res_p", "payload": {"note": "keep-me"}},
                        "version": {"id": "ver_p", "version": "1.0.0"},
                    },
                ),
            )

            def put_resource(req):
                body = json.loads(req["body"])
                return 200, {"id": "res_p", "payload": body["payload"]}

            stub.on("PUT", "/api/admin/resources/res_p", put_resource)
            payload = self._run(
                {"kind": "plugin", "path": str(self.plugin_dir), "slug": "demo-plugin"},
                base=stub.base,
            )
            put_body = json.loads(stub.requests[1]["body"])
            put_auth = stub.requests[1]["headers"]["authorization"]
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["pluginId"], "acme.demo")
        self.assertEqual(put_body, {"payload": {"note": "keep-me", "pluginId": "acme.demo"}})
        self.assertEqual(put_auth, "Bearer at-1")

    def test_publish_failure_returns_payload_without_plugin_put(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/api/admin/market/publish",
                lambda req: (400, {"message": "版本 1.0.0 已存在"}),
            )
            payload = self._run(
                {"kind": "plugin", "path": str(self.plugin_dir), "slug": "demo-plugin"},
                base=stub.base,
            )
            paths = [record["path"] for record in stub.requests]
        self.assertEqual(
            payload, {"ok": False, "status": 400, "body": {"message": "版本 1.0.0 已存在"}}
        )
        self.assertEqual(paths, ["/api/admin/market/publish"])

    def test_publish_plugin_missing_resource_id_raises(self):
        with StubAdmin() as stub:
            stub.json("POST", "/api/admin/market/publish", 200, {"ok": True, "resource": {}})
            with self.assertRaises(AdminError) as ctx:
                self._run(
                    {"kind": "plugin", "path": str(self.plugin_dir), "slug": "demo-plugin"},
                    base=stub.base,
                )
        self.assertIn("resource.id", str(ctx.exception))

    def test_publish_plugin_put_failure_raises(self):
        with StubAdmin() as stub:
            stub.json(
                "POST",
                "/api/admin/market/publish",
                200,
                {"ok": True, "resource": {"id": "res_p"}},
            )
            stub.on(
                "PUT",
                "/api/admin/resources/res_p",
                lambda req: (403, {"message": "缺少 resource:write"}),
            )
            with self.assertRaises(AdminError) as ctx:
                self._run(
                    {"kind": "plugin", "path": str(self.plugin_dir), "slug": "demo-plugin"},
                    base=stub.base,
                )
        self.assertIn("更新插件 payload 失败", str(ctx.exception))
        self.assertIn("缺少 resource:write", str(ctx.exception))

    def test_publish_requires_token(self):
        self.token_path.unlink()
        with StubAdmin() as stub:
            with self.assertRaises(AdminError) as ctx:
                self._run(
                    {"kind": "skill", "path": str(self.skill_dir), "slug": "demo-skill"},
                    base=stub.base,
                )
            self.assertEqual(stub.requests, [])
        self.assertIn("尚未连接 Pointer 管理端", str(ctx.exception))

    def test_publish_script_is_located_in_package(self):
        script = publish.publish_script_path()
        self.assertTrue(script.is_file())
        self.assertEqual(script.name, "publish_package.py")
        self.assertEqual(script.parent.name, "scripts")
        self.assertEqual(script.parent.parent.name, "pointer-admin")
        self.assertEqual(script.parent.parent.parent.name, "skills")
        self.assertIs(publish.load_publish_module(), publish.load_publish_module())


class _BytesIO:
    """zipfile 需要文件对象；直接用 io.BytesIO，这里避免顶层再多一个导入。"""

    def __new__(cls, data: bytes):
        import io

        return io.BytesIO(data)


if __name__ == "__main__":
    unittest.main()
