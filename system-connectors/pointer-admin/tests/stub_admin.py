#!/usr/bin/env python3
"""本地 stub 控制面（标准库 http.server），给单测当假的管理端。

用法：

    with StubAdmin() as stub:
        stub.on("GET", "/api/admin/me", lambda req: (200, {"id": "u1"}))
        ...  # 把 stub.base 当 POINTER_API_BASE / base 用
    stub.requests  # 所有收到的请求（method / path / query / headers / body）
"""
from __future__ import annotations

import http.server
import json
import threading
from urllib.parse import urlsplit


class StubAdmin:
    """可编程的本地管理端 stub；`on(method, path, handler)` 注册路由。"""

    def __init__(self) -> None:
        self.requests: list = []
        self.handlers: dict = {}
        self._server = None
        self._thread = None

    # ---- 路由 ----

    def on(self, method: str, path: str, handler):
        """注册路由：`handler(record) -> (status, payload)`；payload 可为 dict/list/str/bytes。"""
        self.handlers[(method.upper(), path)] = handler
        return self

    def json(self, method: str, path: str, status: int, payload):
        """快捷注册：固定返回 `(status, payload)`。"""
        return self.on(method, path, lambda _req: (status, payload))

    # ---- 生命周期 ----

    def __enter__(self):
        stub = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):  # 静默，别污染测试输出
                pass

            def _dispatch(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b""
                parts = urlsplit(self.path)
                record = {
                    "method": self.command,
                    "path": parts.path,
                    "query": parts.query,
                    "headers": {key.lower(): value for key, value in self.headers.items()},
                    "body": raw,
                }
                stub.requests.append(record)
                handler = stub.handlers.get((self.command, parts.path))
                if handler is None:
                    status, payload = 404, {
                        "message": f"stub 未配置路由 {self.command} {parts.path}"
                    }
                else:
                    result = handler(record)
                    if result is None:
                        # handler 返回 None = 模拟连接被直接断开（不发响应）
                        self.close_connection = True
                        return
                    status, payload = result
                if isinstance(payload, (dict, list)):
                    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
                    content_type = "application/json; charset=utf-8"
                elif isinstance(payload, str):
                    body = payload.encode("utf-8")
                    content_type = "text/plain; charset=utf-8"
                else:
                    body = payload
                    content_type = "application/octet-stream"
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            do_GET = _dispatch
            do_POST = _dispatch
            do_PUT = _dispatch
            do_PATCH = _dispatch
            do_DELETE = _dispatch

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return self

    def __exit__(self, *exc):
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
        if self._thread is not None:
            self._thread.join(timeout=5)
        return False

    @property
    def base(self) -> str:
        host, port = self._server.server_address[:2]
        return f"http://{host}:{port}"

    # ---- 查询辅助 ----

    def paths(self) -> list:
        return [(record["method"], record["path"]) for record in self.requests]

    def bodies(self, path: str) -> list:
        """某个路径收到的 JSON 请求体（解析失败的按原文返回）。"""
        out = []
        for record in self.requests:
            if record["path"] != path:
                continue
            raw = record["body"]
            try:
                out.append(json.loads(raw.decode("utf-8")))
            except (UnicodeDecodeError, json.JSONDecodeError):
                out.append(raw)
        return out
