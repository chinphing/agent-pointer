#!/usr/bin/env python3
"""server.py 单测：MCP stdio 协议（initialize / tools/list / tools/call）与 auth/status/unAuth 子命令。"""
from __future__ import annotations

import contextlib
import io
import json
import os
import re
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

import server  # noqa: E402
from admin_client import AdminClient  # noqa: E402
from stub_admin import StubAdmin  # noqa: E402

URL_RE = re.compile(r"https?://[^\s\"'<>`]+")


def rpc(req_id, method, params=None):
    message = {"jsonrpc": "2.0", "id": req_id, "method": method}
    if params is not None:
        message["params"] = params
    return message


class McpProtocolTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.token_path = Path(tmp.name) / "auth.json"

    def _client(self, base="http://127.0.0.1:9"):
        return AdminClient(base=base, token_path=self.token_path)

    def _run(self, messages, client=None):
        lines = [
            message if isinstance(message, str) else json.dumps(message, ensure_ascii=False)
            for message in messages
        ]
        stdin = io.StringIO("\n".join(lines) + "\n")
        stdout = io.StringIO()
        code = server.serve_mcp(stdin, stdout, client or self._client())
        self.assertEqual(code, 0)
        return [json.loads(line) for line in stdout.getvalue().splitlines() if line.strip()]

    def _call(self, name, arguments, client=None, req_id=1):
        responses = self._run(
            [rpc(req_id, "tools/call", {"name": name, "arguments": arguments})], client
        )
        self.assertEqual(len(responses), 1)
        return responses[0]

    # ---- 握手 ----

    def test_initialize_notification_then_ping(self):
        responses = self._run(
            [
                rpc(
                    1,
                    "initialize",
                    {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "clientInfo": {"name": "host", "version": "1"},
                    },
                ),
                {"jsonrpc": "2.0", "method": "notifications/initialized"},
                rpc(2, "ping"),
            ]
        )
        self.assertEqual([item["id"] for item in responses], [1, 2])
        init = responses[0]["result"]
        self.assertEqual(init["protocolVersion"], "2024-11-05")
        self.assertEqual(init["serverInfo"], {"name": "pointer-admin", "version": "1.0.0"})
        self.assertIn("tools", init["capabilities"])
        self.assertEqual(responses[1]["result"], {})

    def test_initialize_defaults_protocol_version(self):
        responses = self._run([rpc(1, "initialize", {})])
        self.assertEqual(responses[0]["result"]["protocolVersion"], "2024-11-05")

    def test_tools_list_exposes_three_tools(self):
        responses = self._run([rpc(7, "tools/list", {})])
        tools = responses[0]["result"]["tools"]
        self.assertEqual(
            [tool["name"] for tool in tools],
            ["admin_help", "admin_api", "admin_publish_package"],
        )
        by_name = {tool["name"]: tool for tool in tools}
        api_schema = by_name["admin_api"]["inputSchema"]
        self.assertEqual(api_schema["required"], ["method", "path"])
        self.assertEqual(
            api_schema["properties"]["method"]["enum"],
            ["GET", "POST", "PUT", "PATCH", "DELETE"],
        )
        publish_schema = by_name["admin_publish_package"]["inputSchema"]
        self.assertEqual(publish_schema["required"], ["kind", "path", "slug"])
        self.assertEqual(
            publish_schema["properties"]["kind"]["enum"], ["skill", "plugin", "connector"]
        )
        self.assertEqual(
            publish_schema["properties"]["library"]["enum"], ["org", "user"]
        )
        self.assertEqual(by_name["admin_help"]["inputSchema"]["properties"], {})

    # ---- tools/call: admin_help ----

    def test_admin_help_returns_endpoint_catalog(self):
        response = self._call("admin_help", {})
        result = response["result"]
        self.assertFalse(result["isError"])
        payload = json.loads(result["content"][0]["text"])
        self.assertEqual(payload["connector"], "pointer-admin")
        self.assertEqual(
            sorted(payload["tools"]), ["admin_api", "admin_publish_package"]
        )
        paths = {entry["path"] for entry in payload["endpoints"]}
        self.assertIn("/api/admin/me", paths)
        self.assertIn("/api/admin/market/publish", paths)
        self.assertIn("/api/admin/users", paths)
        self.assertGreaterEqual(len(payload["endpoints"]), 40)
        self.assertTrue(payload["notes"])

    # ---- tools/call: admin_api ----

    def test_admin_api_success_against_stub(self):
        with StubAdmin() as stub:
            stub.on(
                "GET",
                "/api/admin/users",
                lambda req: (200, {"items": [{"id": "u1"}], "total": 1}),
            )
            self.token_path.write_text(
                json.dumps(
                    {
                        "admin_base": stub.base,
                        "access_token": "at-1",
                        "refresh_token": "rt-1",
                        "expires_at": time.time() + 3600,
                    }
                ),
                encoding="utf-8",
            )
            response = self._call(
                "admin_api",
                {"method": "GET", "path": "/api/admin/users", "query": {"page": 1, "q": "张"}},
                client=AdminClient(token_path=self.token_path),
            )
            record = stub.requests[0]
        result = response["result"]
        self.assertFalse(result["isError"])
        payload = json.loads(result["content"][0]["text"])
        self.assertEqual(payload, {"ok": True, "status": 200, "body": {"items": [{"id": "u1"}], "total": 1}})
        self.assertEqual(record["headers"]["authorization"], "Bearer at-1")
        self.assertEqual(record["query"], "page=1&q=%E5%BC%A0")

    def test_admin_api_http_error_is_payload_not_tool_error(self):
        with StubAdmin() as stub:
            stub.on("GET", "/api/admin/audit", lambda req: (403, {"message": "缺少 audit:read"}))
            self.token_path.write_text(
                json.dumps(
                    {
                        "admin_base": stub.base,
                        "access_token": "at-1",
                        "refresh_token": "rt-1",
                        "expires_at": time.time() + 3600,
                    }
                ),
                encoding="utf-8",
            )
            response = self._call(
                "admin_api",
                {"method": "GET", "path": "/api/admin/audit"},
                client=AdminClient(token_path=self.token_path),
            )
        result = response["result"]
        self.assertFalse(result["isError"])
        payload = json.loads(result["content"][0]["text"])
        self.assertEqual(payload, {"ok": False, "status": 403, "body": {"message": "缺少 audit:read"}})

    def test_admin_api_rejects_bad_path(self):
        response = self._call("admin_api", {"method": "GET", "path": "/api/users"})
        result = response["result"]
        self.assertTrue(result["isError"])
        self.assertIn("必须以 /api/admin/ 开头", result["content"][0]["text"])

    def test_admin_api_rejects_path_traversal_and_query_in_path(self):
        for path in ("/api/admin/../users", "/api/admin/users?page=1", "/api/admin/%2e%2e"):
            response = self._call("admin_api", {"method": "GET", "path": path})
            result = response["result"]
            self.assertTrue(result["isError"], msg=path)
            self.assertIn("非法字符", result["content"][0]["text"])

    def test_admin_api_rejects_bad_method_and_missing_fields(self):
        response = self._call("admin_api", {"method": "TRACE", "path": "/api/admin/me"})
        self.assertTrue(response["result"]["isError"])
        self.assertIn("method 只支持", response["result"]["content"][0]["text"])

        response = self._call("admin_api", {"path": "/api/admin/me"})
        self.assertTrue(response["result"]["isError"])
        self.assertIn("缺少 method", response["result"]["content"][0]["text"])

        response = self._call("admin_api", {"method": "GET"})
        self.assertTrue(response["result"]["isError"])
        self.assertIn("缺少 path", response["result"]["content"][0]["text"])

    def test_admin_api_rejects_bad_query_shape(self):
        response = self._call(
            "admin_api",
            {"method": "GET", "path": "/api/admin/users", "query": {"page": {"nested": 1}}},
        )
        self.assertTrue(response["result"]["isError"])
        self.assertIn("query.page", response["result"]["content"][0]["text"])

    def test_admin_api_without_token_reports_auth_error(self):
        response = self._call(
            "admin_api",
            {"method": "GET", "path": "/api/admin/me"},
            client=self._client("http://127.0.0.1:9"),
        )
        result = response["result"]
        self.assertTrue(result["isError"])
        self.assertIn("尚未连接 Pointer 管理端", result["content"][0]["text"])

    # ---- 协议错误 ----

    def test_unknown_tool_returns_invalid_params(self):
        responses = self._run([rpc(3, "tools/call", {"name": "nope", "arguments": {}})])
        self.assertEqual(responses[0]["error"]["code"], -32602)
        self.assertIn("nope", responses[0]["error"]["message"])

    def test_unknown_method_returns_method_not_found(self):
        responses = self._run([rpc(4, "resources/list", {})])
        self.assertEqual(responses[0]["error"]["code"], -32601)

    def test_malformed_json_line_returns_parse_error(self):
        responses = self._run(["{not json", rpc(5, "ping")])
        self.assertEqual(responses[0]["error"]["code"], -32700)
        self.assertIsNone(responses[0]["id"])
        self.assertEqual(responses[1]["id"], 5)

    def test_non_object_message_returns_invalid_request(self):
        responses = self._run([[1, 2, 3]])
        self.assertEqual(responses[0]["error"]["code"], -32600)

    def test_tools_call_requires_object_arguments(self):
        responses = self._run(
            [rpc(6, "tools/call", {"name": "admin_help", "arguments": ["bad"]})]
        )
        self.assertEqual(responses[0]["error"]["code"], -32602)

    def test_blank_lines_and_unknown_notifications_are_ignored(self):
        responses = self._run(
            [
                "",
                "   ",
                {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {}},
                rpc(9, "ping"),
            ]
        )
        self.assertEqual(len(responses), 1)
        self.assertEqual(responses[0]["id"], 9)

    # ---- tools/call: admin_publish_package（dryRun） ----

    def test_publish_dry_run_over_mcp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        skill_dir = Path(tmp.name) / "demo-skill"
        skill_dir.mkdir()
        (skill_dir / "SKILL.md").write_text(
            "---\nname: demo-skill\ndescription: 演示\n---\n\n# demo\n", encoding="utf-8"
        )
        response = self._call(
            "admin_publish_package",
            {"kind": "skill", "path": str(skill_dir), "slug": "demo-skill", "dryRun": True},
        )
        result = response["result"]
        self.assertFalse(result["isError"], msg=result)
        payload = json.loads(result["content"][0]["text"])
        self.assertTrue(payload["ok"])
        self.assertTrue(payload["dryRun"])
        self.assertEqual(payload["fields"], {"kind": "skill", "slug": "demo-skill"})
        self.assertEqual(payload["entries"], 1)
        self.assertGreater(payload["bytes"], 0)


class CliSubcommandTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.token_path = self.tmp / "auth.json"
        self.env = {
            "POINTER_API_BASE": "",
            "POINTER_ADMIN_URL": "",
            "POINTER_ADMIN_TOKEN_FILE": str(self.token_path),
        }

    def _run_main(self, argv, env=None):
        stdout = io.StringIO()
        stderr = io.StringIO()
        merged = dict(self.env)
        merged.update(env or {})
        with mock.patch.dict(os.environ, merged), contextlib.redirect_stdout(
            stdout
        ), contextlib.redirect_stderr(stderr):
            code = server.main(argv)
        return code, stdout.getvalue(), stderr.getvalue()

    def _write_token(self, base, **overrides):
        data = {
            "admin_base": base,
            "access_token": "at-1",
            "refresh_token": "rt-1",
            "expires_at": time.time() + 3600,
            "user": {"id": "u1"},
        }
        data.update(overrides)
        self.token_path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")

    def test_status_connected_prints_exact_word(self):
        with StubAdmin() as stub:
            stub.on("GET", "/api/admin/me", lambda req: (200, {"id": "u1"}))
            self._write_token(stub.base)
            code, out, _err = self._run_main(
                ["status"], {"POINTER_API_BASE": stub.base, "POINTER_ADMIN_TOKEN_FILE": str(self.token_path)}
            )
        self.assertEqual(code, 0)
        self.assertEqual(out, "connected")
        self.assertRegex(out, "^connected$", "statusMatch 正则需要精确匹配")

    def test_status_disconnected_without_token(self):
        with StubAdmin() as stub:
            code, out, _err = self._run_main(
                ["status"], {"POINTER_API_BASE": stub.base, "POINTER_ADMIN_TOKEN_FILE": str(self.token_path)}
            )
        self.assertEqual(code, 0)
        self.assertEqual(out, "disconnected")

    def test_status_refreshes_expired_token(self):
        with StubAdmin() as stub:
            stub.on("POST", "/oauth/device/token", lambda req: (200, {"access_token": "at-2", "expires_in": 3600}))
            stub.on("GET", "/api/admin/me", lambda req: (200, {"id": "u1"}))
            self._write_token(stub.base, expires_at=time.time() - 10)
            code, out, _err = self._run_main(
                ["status"], {"POINTER_API_BASE": stub.base, "POINTER_ADMIN_TOKEN_FILE": str(self.token_path)}
            )
        self.assertEqual(code, 0)
        self.assertEqual(out, "connected")

    def test_status_disconnected_when_token_rejected(self):
        with StubAdmin() as stub:
            stub.on("GET", "/api/admin/me", lambda req: (401, {"message": "invalid"}))
            stub.on("POST", "/oauth/device/token", lambda req: (400, {"error": "invalid_grant"}))
            self._write_token(stub.base)
            code, out, _err = self._run_main(
                ["status"], {"POINTER_API_BASE": stub.base, "POINTER_ADMIN_TOKEN_FILE": str(self.token_path)}
            )
        self.assertEqual(code, 0)
        self.assertEqual(out, "disconnected")

    def test_auth_prints_verification_link_and_saves_token(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/oauth/device/code",
                lambda req: (
                    200,
                    {
                        "device_code": "dc-1",
                        "user_code": "ABCD-EFGH",
                        "verification_uri": stub.base + "/device",
                        "verification_uri_complete": stub.base + "/device?user_code=ABCD-EFGH",
                        "expires_in": 60,
                        "interval": 0.01,
                    },
                ),
            )
            state = {"calls": 0}

            def token(req):
                state["calls"] += 1
                if state["calls"] == 1:
                    return 400, {"error": "authorization_pending"}
                return 200, {
                    "access_token": "at-1",
                    "refresh_token": "rt-1",
                    "expires_in": 3600,
                    "user": {"id": "u1", "displayName": "张三"},
                }

            stub.on("POST", "/oauth/device/token", token)
            code, out, err = self._run_main(
                ["auth", "--interval", "0.01"],
                {"POINTER_API_BASE": stub.base, "POINTER_ADMIN_TOKEN_FILE": str(self.token_path)},
            )
            device_code_body = json.loads(stub.requests[0]["body"])

        self.assertEqual(code, 0, msg=err)
        self.assertEqual(device_code_body["client_id"], "pointer-admin-connector")
        # 宿主用 https?://[^\s"'<>`]+ 从输出里提取第一个 URL
        urls = URL_RE.findall(out)
        self.assertTrue(urls, msg=out)
        self.assertEqual(urls[0], stub.base + "/device?user_code=ABCD-EFGH")
        self.assertIn("授权成功", out)
        self.assertIn("张三", out)
        saved = json.loads(self.token_path.read_text(encoding="utf-8"))
        self.assertEqual(saved["access_token"], "at-1")
        self.assertEqual(saved["refresh_token"], "rt-1")
        self.assertEqual(saved["admin_base"], stub.base)
        self.assertEqual(saved["user"], {"id": "u1", "displayName": "张三"})
        self.assertGreater(saved["expires_at"], time.time())

    def test_auth_without_base_url_fails_with_hint(self):
        code, out, err = self._run_main(["auth"])
        self.assertEqual(code, 1)
        self.assertEqual(out, "")
        self.assertIn("POINTER_API_BASE", err)

    def test_auth_access_denied_exits_non_zero(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/oauth/device/code",
                lambda req: (
                    200,
                    {
                        "device_code": "dc-1",
                        "user_code": "ABCD",
                        "verification_uri": stub.base + "/device",
                        "verification_uri_complete": stub.base + "/device?user_code=ABCD",
                        "expires_in": 60,
                        "interval": 0.01,
                    },
                ),
            )
            stub.on(
                "POST",
                "/oauth/device/token",
                lambda req: (400, {"error": "access_denied", "error_description": "denied"}),
            )
            code, out, err = self._run_main(
                ["auth", "--interval", "0.01"],
                {"POINTER_API_BASE": stub.base, "POINTER_ADMIN_TOKEN_FILE": str(self.token_path)},
            )
        self.assertEqual(code, 1)
        self.assertIn("拒绝", err)
        self.assertFalse(self.token_path.exists())

    def test_unauth_revokes_and_removes_token(self):
        with StubAdmin() as stub:
            stub.on("POST", "/auth/app/logout", lambda req: (200, {"ok": True}))
            self._write_token(stub.base)
            code, out, _err = self._run_main(
                ["unAuth"], {"POINTER_API_BASE": stub.base, "POINTER_ADMIN_TOKEN_FILE": str(self.token_path)}
            )
            body = json.loads(stub.requests[0]["body"])
        self.assertEqual(code, 0)
        self.assertEqual(body, {"refresh_token": "rt-1"})
        self.assertIn("已断开", out)
        self.assertFalse(self.token_path.exists())

    def test_unauth_is_idempotent_without_token(self):
        code, out, _err = self._run_main(["unAuth"])
        self.assertEqual(code, 0)
        self.assertIn("已断开", out)

    def test_unauth_removes_token_even_if_revoke_fails(self):
        with StubAdmin() as stub:
            stub.on("POST", "/auth/app/logout", lambda req: (500, {"message": "boom"}))
            self._write_token(stub.base)
            code, _out, _err = self._run_main(
                ["unAuth"], {"POINTER_API_BASE": stub.base, "POINTER_ADMIN_TOKEN_FILE": str(self.token_path)}
            )
        self.assertEqual(code, 0)
        self.assertFalse(self.token_path.exists())

    def test_main_usage_and_unknown_subcommand(self):
        with mock.patch.dict(os.environ, self.env), contextlib.redirect_stdout(
            io.StringIO()
        ), contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(server.main([]), 2)
            self.assertEqual(server.main(["bogus"]), 2)
        self.assertIn("未知子命令", err.getvalue())

    def test_version_flag(self):
        code, out, _err = self._run_main(["--version"])
        self.assertEqual(code, 0)
        self.assertEqual(out.strip(), server.VERSION)


if __name__ == "__main__":
    unittest.main()
