#!/usr/bin/env python3
"""admin_client 单测：路径/参数校验、设备授权、登录态文件、刷新与 401 重试、登出。"""
from __future__ import annotations

import json
import os
import stat
import sys
import tempfile
import time
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

import admin_client  # noqa: E402
from admin_client import (  # noqa: E402
    AdminClient,
    AdminError,
    AuthError,
    OAuthError,
    Token,
    device_login,
    load_token,
    query_pairs,
    save_token,
    token_file_path,
    validate_admin_path,
    validate_method,
)
from stub_admin import StubAdmin  # noqa: E402


def device_code_payload(base: str, **overrides) -> dict:
    payload = {
        "device_code": "dc-1",
        "user_code": "ABCD-EFGH",
        "verification_uri": base + "/device",
        "verification_uri_complete": base + "/device?user_code=ABCD-EFGH",
        "expires_in": 60,
        "interval": 0.01,
    }
    payload.update(overrides)
    return payload


class ValidationTests(unittest.TestCase):
    def test_validate_admin_path_accepts_admin_paths(self):
        self.assertEqual(validate_admin_path("  /api/admin/users  "), "/api/admin/users")
        self.assertEqual(
            validate_admin_path("/api/admin/resources/res_1/versions"),
            "/api/admin/resources/res_1/versions",
        )

    def test_validate_admin_path_rejects_bad_paths(self):
        bad = [
            None,
            123,
            "",
            "   ",
            "/api/users",
            "api/admin/users",
            "http://evil.example.com/api/admin/users",
            "/api/admin/../users",
            "/api/admin//users",
            "/api/admin/users\\x",
            "/api/admin/users?page=1",
            "/api/admin/users#frag",
            "/api/admin/%2e%2e",
            "/api/admin/us ers",
            "/api/admin/us\ters",
            "/api/admin/us\ners",
        ]
        for raw in bad:
            with self.assertRaises(AdminError, msg=repr(raw)):
                validate_admin_path(raw)

    def test_validate_method_normalizes_and_rejects(self):
        self.assertEqual(validate_method("get"), "GET")
        self.assertEqual(validate_method("  Patch "), "PATCH")
        for raw in (None, "", "TRACE", "HEAD", "OPTIONS", "GET POST"):
            with self.assertRaises(AdminError, msg=repr(raw)):
                validate_method(raw)

    def test_query_pairs_expands_values(self):
        pairs = query_pairs(
            {
                "page": 1,
                "q": "张 三",
                "active": True,
                "skip": None,
                "ids": ["a", 2, False],
                "rate": 1.5,
            }
        )
        self.assertEqual(
            pairs,
            [
                ("page", "1"),
                ("q", "张 三"),
                ("active", "true"),
                ("ids", "a"),
                ("ids", "2"),
                ("ids", "false"),
                ("rate", "1.5"),
            ],
        )
        self.assertEqual(query_pairs(None), [])

    def test_query_pairs_rejects_bad_shapes(self):
        for bad in (["x"], "x", {"a": {"b": 1}}, {"a": [None]}, {"a": [{"b": 1}]}):
            with self.assertRaises(AdminError, msg=repr(bad)):
                query_pairs(bad)


class DeviceFlowTests(unittest.TestCase):
    def test_device_login_polls_until_approved(self):
        calls = []

        def token_handler(req):
            calls.append(json.loads(req["body"]))
            if len(calls) == 1:
                return 400, {"error": "authorization_pending"}
            if len(calls) == 2:
                return 400, {"error": "slow_down"}
            return 200, {
                "access_token": "at-1",
                "refresh_token": "rt-1",
                "expires_in": 3600,
                "user": {"id": "u1", "displayName": "张三"},
            }

        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/oauth/device/code",
                lambda req: (200, device_code_payload(stub.base)),
            )
            stub.on("POST", "/oauth/device/token", token_handler)
            prompts = []
            sleeps = []
            payload = device_login(
                stub.base,
                scope="admin",
                on_prompt=prompts.append,
                sleep=sleeps.append,
            )
            code_request = json.loads(stub.requests[0]["body"])

        self.assertEqual(payload["access_token"], "at-1")
        self.assertEqual(code_request, {"client_id": "pointer-admin-connector", "scope": "admin"})
        self.assertEqual(len(prompts), 1)
        self.assertIn("/device?user_code=ABCD-EFGH", prompts[0]["verification_uri_complete"])
        self.assertEqual(
            calls,
            [
                {"client_id": "pointer-admin-connector", "device_code": "dc-1"},
                {"client_id": "pointer-admin-connector", "device_code": "dc-1"},
                {"client_id": "pointer-admin-connector", "device_code": "dc-1"},
            ],
        )
        # slow_down 后轮询间隔 +5 秒
        self.assertEqual(sleeps[0], 0.01)
        self.assertEqual(sleeps[1], 5.01)

    def test_device_login_access_denied(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/oauth/device/code",
                lambda req: (200, device_code_payload(stub.base)),
            )
            stub.on(
                "POST",
                "/oauth/device/token",
                lambda req: (400, {"error": "access_denied", "error_description": "user denied"}),
            )
            with self.assertRaises(AuthError) as ctx:
                device_login(stub.base, sleep=lambda _s: None)
        self.assertIn("拒绝", str(ctx.exception))

    def test_device_login_expired_token(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/oauth/device/code",
                lambda req: (200, device_code_payload(stub.base)),
            )
            stub.on(
                "POST",
                "/oauth/device/token",
                lambda req: (400, {"error": "expired_token", "error_description": "expired"}),
            )
            with self.assertRaises(AuthError) as ctx:
                device_login(stub.base, sleep=lambda _s: None)
        self.assertIn("过期", str(ctx.exception))

    def test_device_login_times_out_when_device_code_expires(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/oauth/device/code",
                lambda req: (200, device_code_payload(stub.base, expires_in=0.05, interval=0.02)),
            )
            stub.on(
                "POST",
                "/oauth/device/token",
                lambda req: (400, {"error": "authorization_pending"}),
            )
            with self.assertRaises(AuthError) as ctx:
                device_login(stub.base, sleep=lambda _s: None)
        self.assertIn("超时", str(ctx.exception))

    def test_device_login_unknown_oauth_error_is_reported(self):
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/oauth/device/code",
                lambda req: (400, {"error": "invalid_client", "error_description": "client 未注册"}),
            )
            with self.assertRaises(OAuthError) as ctx:
                device_login(stub.base, sleep=lambda _s: None)
        self.assertEqual(ctx.exception.code, "invalid_client")
        self.assertIn("client 未注册", str(ctx.exception))

    def test_device_login_surfaces_network_error(self):
        # 直接替换 urlopen 模拟网络不可达，避免受本机系统代理影响
        with mock.patch.object(
            admin_client.urllib.request,
            "urlopen",
            side_effect=urllib.error.URLError("Connection refused"),
        ):
            with self.assertRaises(AdminError) as ctx:
                device_login("http://127.0.0.1:1", sleep=lambda _s: None)
        self.assertIn("无法连接", str(ctx.exception))


class TokenStorageTests(unittest.TestCase):
    def test_save_and_load_roundtrip(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "nested" / "auth.json"
            token = Token(
                admin_base="https://admin.example.com/",
                access_token="at-1",
                refresh_token="rt-1",
                expires_at=1234.5,
                user={"id": "u1", "displayName": "张三"},
                scope="admin",
            )
            save_token(token, path)
            loaded = load_token(path)
            raw = json.loads(path.read_text(encoding="utf-8"))
            mode = stat.S_IMODE(path.stat().st_mode)
            dir_mode = stat.S_IMODE(path.parent.stat().st_mode)
        self.assertIsNotNone(loaded)
        self.assertEqual(loaded.admin_base, "https://admin.example.com")
        self.assertEqual(loaded.access_token, "at-1")
        self.assertEqual(loaded.refresh_token, "rt-1")
        self.assertEqual(loaded.expires_at, 1234.5)
        self.assertEqual(loaded.user, {"id": "u1", "displayName": "张三"})
        self.assertEqual(loaded.scope, "admin")
        self.assertEqual(raw["admin_base"], "https://admin.example.com")
        if os.name != "nt":
            self.assertEqual(mode, 0o600)
            self.assertEqual(dir_mode, 0o700)

    def test_load_token_missing_or_corrupt_returns_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "auth.json"
            self.assertIsNone(load_token(path))
            for content in ("not json", "[]", "{}", '{"access_token": ""}', '{"access_token": "  "}'):
                path.write_text(content, encoding="utf-8")
                self.assertIsNone(load_token(path), msg=content)

    def test_token_file_path_env_override(self):
        with mock.patch.dict(os.environ, {"POINTER_ADMIN_TOKEN_FILE": "/tmp/x/auth.json"}):
            self.assertEqual(token_file_path(), Path("/tmp/x/auth.json"))
        with mock.patch.dict(os.environ, {"POINTER_ADMIN_TOKEN_FILE": ""}):
            path = token_file_path()
        self.assertEqual(path.name, "auth.json")
        self.assertEqual(path.parent.name, "pointer-admin")
        self.assertEqual(path.parent.parent.name, "connectors")


class AdminClientTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.token_path = Path(tmp.name) / "auth.json"

    def _write_token(self, **overrides):
        data = {
            "admin_base": "",
            "access_token": "at-1",
            "refresh_token": "rt-1",
            "expires_at": time.time() + 3600,
            "user": {"id": "u1"},
        }
        data.update(overrides)
        self.token_path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")

    def test_admin_api_sends_method_path_query_body_and_token(self):
        self._write_token()
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/api/admin/users",
                lambda req: (201, {"id": "u9", "username": "zhang"}),
            )
            client = AdminClient(base=stub.base, token_path=self.token_path)
            payload = client.admin_api(
                "post",
                "/api/admin/users",
                query={"dry": True, "tags": ["a", "b"], "skip": None},
                body={"username": "zhang"},
            )
            record = stub.requests[0]
        self.assertEqual(payload, {"ok": True, "status": 201, "body": {"id": "u9", "username": "zhang"}})
        self.assertEqual(record["method"], "POST")
        self.assertEqual(record["path"], "/api/admin/users")
        self.assertEqual(record["query"], "dry=true&tags=a&tags=b")
        self.assertEqual(record["headers"]["authorization"], "Bearer at-1")
        self.assertEqual(json.loads(record["body"]), {"username": "zhang"})

    def test_admin_api_returns_ok_false_payload_for_http_error(self):
        self._write_token()
        with StubAdmin() as stub:
            stub.on("GET", "/api/admin/users", lambda req: (403, {"message": "无权限"}))
            client = AdminClient(base=stub.base, token_path=self.token_path)
            payload = client.admin_api("GET", "/api/admin/users")
        self.assertEqual(payload, {"ok": False, "status": 403, "body": {"message": "无权限"}})

    def test_admin_api_keeps_plain_text_body(self):
        self._write_token()
        with StubAdmin() as stub:
            stub.on("GET", "/api/admin/overview", lambda req: (200, "plain-ok"))
            client = AdminClient(base=stub.base, token_path=self.token_path)
            payload = client.admin_api("GET", "/api/admin/overview")
        self.assertEqual(payload, {"ok": True, "status": 200, "body": "plain-ok"})

    def test_admin_api_rejects_bad_path_before_request(self):
        self._write_token()
        with StubAdmin() as stub:
            client = AdminClient(base=stub.base, token_path=self.token_path)
            with self.assertRaises(AdminError):
                client.admin_api("GET", "/api/users")
            self.assertEqual(stub.requests, [])

    def test_admin_api_without_token_raises_auth_error(self):
        with StubAdmin() as stub:
            client = AdminClient(base=stub.base, token_path=self.token_path)
            with self.assertRaises(AuthError) as ctx:
                client.admin_api("GET", "/api/admin/me")
            self.assertEqual(stub.requests, [])
        self.assertIn("尚未连接 Pointer 管理端", str(ctx.exception))

    def test_expired_token_is_refreshed_and_persisted(self):
        self._write_token(expires_at=time.time() - 10)
        with StubAdmin() as stub:
            stub.on(
                "POST",
                "/oauth/device/token",
                lambda req: (200, {"access_token": "at-2", "expires_in": 3600}),
            )
            stub.on("GET", "/api/admin/me", lambda req: (200, {"id": "u1"}))
            client = AdminClient(base=stub.base, token_path=self.token_path)
            payload = client.admin_api("GET", "/api/admin/me")
            refresh_request = json.loads(stub.requests[0]["body"])
            me_auth = stub.requests[1]["headers"]["authorization"]
        self.assertTrue(payload["ok"])
        self.assertEqual(refresh_request, {"grant_type": "refresh_token", "refresh_token": "rt-1"})
        self.assertEqual(me_auth, "Bearer at-2")
        saved = load_token(self.token_path)
        self.assertEqual(saved.access_token, "at-2")
        self.assertEqual(saved.refresh_token, "rt-1")  # 服务端未轮换时保留原 refresh token
        self.assertEqual(saved.user, {"id": "u1"})  # 刷新响应没带 user 时沿用旧值
        self.assertGreater(saved.expires_at, time.time())

    def test_401_triggers_force_refresh_and_retry(self):
        self._write_token()
        state = {"calls": 0}

        def me(req):
            state["calls"] += 1
            if state["calls"] == 1:
                return 401, {"message": "token 已失效"}
            return 200, {"id": "u1"}

        with StubAdmin() as stub:
            stub.on("GET", "/api/admin/me", me)
            stub.on(
                "POST",
                "/oauth/device/token",
                lambda req: (200, {"access_token": "at-2", "refresh_token": "rt-2", "expires_in": 3600}),
            )
            client = AdminClient(base=stub.base, token_path=self.token_path)
            payload = client.admin_api("GET", "/api/admin/me")
            paths = [record["path"] for record in stub.requests]
            retried_auth = stub.requests[2]["headers"]["authorization"]
        self.assertTrue(payload["ok"])
        self.assertEqual(paths, ["/api/admin/me", "/oauth/device/token", "/api/admin/me"])
        self.assertEqual(retried_auth, "Bearer at-2")
        self.assertEqual(load_token(self.token_path).refresh_token, "rt-2")

    def test_401_with_failed_refresh_returns_401_payload(self):
        self._write_token()
        with StubAdmin() as stub:
            stub.on("GET", "/api/admin/me", lambda req: (401, {"message": "未登录"}))
            stub.on(
                "POST",
                "/oauth/device/token",
                lambda req: (400, {"error": "invalid_grant", "error_description": "refresh 已吊销"}),
            )
            client = AdminClient(base=stub.base, token_path=self.token_path)
            payload = client.admin_api("GET", "/api/admin/me")
        self.assertEqual(payload, {"ok": False, "status": 401, "body": {"message": "未登录"}})

    def test_expired_token_without_refresh_token_raises(self):
        self._write_token(expires_at=time.time() - 10, refresh_token="")
        with StubAdmin() as stub:
            client = AdminClient(base=stub.base, token_path=self.token_path)
            with self.assertRaises(AuthError) as ctx:
                client.admin_api("GET", "/api/admin/me")
            self.assertEqual(stub.requests, [])
        self.assertIn("重新授权", str(ctx.exception))

    def test_check_connected_variants(self):
        with StubAdmin() as stub:
            client = AdminClient(base=stub.base, token_path=self.token_path)
            # 没有登录态：直接 False，不发请求
            self.assertFalse(client.check_connected())
            self.assertEqual(stub.requests, [])

            stub.on("GET", "/api/admin/me", lambda req: (200, {"id": "u1"}))
            self._write_token()
            self.assertTrue(client.check_connected())

            stub.on("GET", "/api/admin/me", lambda req: (403, {"message": "无权限"}))
            self.assertFalse(client.check_connected())

            stub.on(
                "POST",
                "/oauth/device/token",
                lambda req: (400, {"error": "invalid_grant"}),
            )
            self._write_token(expires_at=time.time() - 10)
            self.assertFalse(client.check_connected())

    def test_logout_revokes_refresh_and_deletes_token(self):
        self._write_token()
        with StubAdmin() as stub:
            stub.on("POST", "/auth/app/logout", lambda req: (200, {"ok": True}))
            client = AdminClient(base=stub.base, token_path=self.token_path)
            revoked = client.logout()
            body = json.loads(stub.requests[0]["body"])
        self.assertTrue(revoked)
        self.assertEqual(body, {"refresh_token": "rt-1"})
        self.assertFalse(self.token_path.exists())

    def test_logout_without_token_is_noop(self):
        with StubAdmin() as stub:
            client = AdminClient(base=stub.base, token_path=self.token_path)
            self.assertFalse(client.logout())
            self.assertEqual(stub.requests, [])

    def test_logout_when_revoke_fails_still_deletes_token(self):
        self._write_token()
        with StubAdmin() as stub:
            stub.on("POST", "/auth/app/logout", lambda req: (500, {"message": "boom"}))
            client = AdminClient(base=stub.base, token_path=self.token_path)
            self.assertFalse(client.logout())
        self.assertFalse(self.token_path.exists())

    def test_resolve_base_prefers_env_then_token(self):
        self._write_token(admin_base="https://from-token.example.com")
        client = AdminClient(token_path=self.token_path)
        with mock.patch.dict(
            os.environ,
            {"POINTER_API_BASE": "https://env.example.com/", "POINTER_ADMIN_URL": ""},
        ):
            self.assertEqual(client.resolve_base(), "https://env.example.com")
        with mock.patch.dict(os.environ, {"POINTER_API_BASE": "", "POINTER_ADMIN_URL": ""}):
            self.assertEqual(client.resolve_base(), "https://from-token.example.com")
            bare = AdminClient(token_path=self.token_path.parent / "missing.json")
            with self.assertRaises(AdminError) as ctx:
                bare.resolve_base()
        self.assertIn("POINTER_API_BASE", str(ctx.exception))

    def test_request_uses_token_admin_base_when_no_env(self):
        with StubAdmin() as stub:
            stub.on("GET", "/api/admin/me", lambda req: (200, {"id": "u1"}))
            self._write_token(admin_base=stub.base)
            client = AdminClient(token_path=self.token_path)
            with mock.patch.dict(
                os.environ, {"POINTER_API_BASE": "", "POINTER_ADMIN_URL": ""}
            ):
                self.assertTrue(client.check_connected())

    def test_admin_api_surfaces_network_failure(self):
        self._write_token(admin_base="http://127.0.0.1:1")
        client = AdminClient(token_path=self.token_path)
        with mock.patch.dict(os.environ, {"POINTER_API_BASE": "", "POINTER_ADMIN_URL": ""}), mock.patch.object(
            admin_client.urllib.request,
            "urlopen",
            side_effect=urllib.error.URLError("Connection refused"),
        ):
            with self.assertRaises(AdminError) as ctx:
                client.admin_api("GET", "/api/admin/me")
        self.assertIn("无法连接", str(ctx.exception))

    def test_token_from_payload_defaults_ttl(self):
        token = admin_client.token_from_payload(
            {"access_token": "at", "refresh_token": "rt"}, "https://a.example.com/", now=100.0
        )
        self.assertEqual(token.admin_base, "https://a.example.com")
        self.assertEqual(token.expires_at, 3700.0)
        self.assertEqual(token.scope, "")


if __name__ == "__main__":
    unittest.main()
