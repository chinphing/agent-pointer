#!/usr/bin/env python3
"""pointer-admin 连接器进程（只依赖 Python 3 标准库）。

子命令：
  mcp      MCP stdio 服务（每行一个 JSON-RPC 2.0 消息，协议版本 2024-11-05）
  auth     设备授权：打印授权链接，轮询到用户批准后保存登录态
  status   检查登录态：stdout 只输出 connected / disconnected
  unAuth   尽力撤销 refresh token，再删除本地登录态

环境变量（宿主注入）：
  POINTER_API_BASE          控制面地址（去尾斜杠）
  POINTER_ADMIN_TOKEN_FILE  登录态文件绝对路径（缺省 ~/.pointer/connectors/pointer-admin/auth.json）
  CONNECTOR_DIR             包目录（cli.json 的命令用）
"""
from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from admin_client import (  # noqa: E402
    AdminClient,
    AdminError,
    DEFAULT_SCOPE,
    device_login,
    query_pairs,
    save_token,
    token_from_payload,
    validate_admin_path,
    validate_method,
)
from publish import parse_args as parse_tool_args, run_publish_package  # noqa: E402

CONNECTOR_ID = "pointer-admin"
SERVER_NAME = "pointer-admin"
VERSION = "1.0.0"
MCP_PROTOCOL_VERSION = "2024-11-05"

USAGE = """用法：server.py <mcp|auth|status|unAuth>

  mcp     MCP stdio 服务（宿主自动启动）
  auth    设备授权连接 Pointer 管理端
  status  检查登录态（输出 connected / disconnected）
  unAuth  退出登录并删除本地登录态
"""


# ---------------------------------------------------------------------------
# 工具定义
# ---------------------------------------------------------------------------

ADMIN_HELP_SCHEMA = {
    "type": "object",
    "properties": {},
    "additionalProperties": False,
}

ADMIN_API_SCHEMA = {
    "type": "object",
    "properties": {
        "method": {
            "type": "string",
            "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"],
            "description": "HTTP 方法",
        },
        "path": {
            "type": "string",
            "description": "以 /api/admin/ 开头的管理端接口路径，如 /api/admin/me",
        },
        "query": {
            "type": "object",
            "description": "可选查询参数（键值对）",
            "additionalProperties": True,
        },
        "body": {"description": "可选 JSON 请求体"},
    },
    "required": ["method", "path"],
    "additionalProperties": False,
}

ADMIN_PUBLISH_SCHEMA = {
    "type": "object",
    "properties": {
        "kind": {
            "type": "string",
            "enum": ["skill", "plugin", "connector"],
            "description": "发布类型",
        },
        "path": {
            "type": "string",
            "description": "本地目录或已打好的 .zip 文件路径",
        },
        "slug": {
            "type": "string",
            "description": "资源标识（同 slug 再次发布即更新）",
        },
        "version": {
            "type": "string",
            "description": "可选版本号；不传由服务端自动递增 patch",
        },
        "name": {"type": "string", "description": "显示名"},
        "description": {"type": "string", "description": "描述"},
        "activation": {
            "type": "string",
            "enum": ["optional", "default_on"],
            "description": "启用方式（optional 由员工自行启用，default_on 默认启用）",
        },
        "library": {
            "type": "string",
            "enum": ["org", "user"],
            "description": "仅技能：落盘库（默认 user）",
        },
        "visibility": {
            "type": "string",
            "enum": ["all", "none", "keep"],
            "description": "授权范围",
        },
        "dryRun": {
            "type": "boolean",
            "description": "只校验并打包，不上传",
        },
    },
    "required": ["kind", "path", "slug"],
    "additionalProperties": False,
}

TOOLS = [
    {
        "name": "admin_help",
        "description": "查看 Pointer 管理端接口清单与参数提示",
        "inputSchema": ADMIN_HELP_SCHEMA,
    },
    {
        "name": "admin_api",
        "description": "使用当前 Pointer 平台登录态调用管理端 /api/admin/* 接口",
        "inputSchema": ADMIN_API_SCHEMA,
    },
    {
        "name": "admin_publish_package",
        "description": "打包并发布本地技能/插件/连接器到 Pointer 控制面",
        "inputSchema": ADMIN_PUBLISH_SCHEMA,
    },
]
TOOL_NAMES = tuple(tool["name"] for tool in TOOLS)

ADMIN_ENDPOINTS = [
    ("GET", "/api/admin/auth/captcha", "登录验证码（无需登录态）"),
    ("POST", "/api/admin/auth/login", "登录（无需登录态）"),
    ("POST", "/api/admin/auth/logout", "登出"),
    ("GET", "/api/admin/me", "当前管理员身份、角色与权限"),
    ("POST", "/api/admin/me/password", "修改当前用户密码"),
    ("GET|POST", "/api/admin/tokens", "API 令牌列表/创建（仅网页登录会话）"),
    ("DELETE", "/api/admin/tokens/:id", "吊销 API 令牌（仅网页登录会话）"),
    ("POST", "/api/admin/market/publish", "市场一键发布（优先用 admin_publish_package）"),
    ("GET|POST", "/api/admin/users", "用户列表（支持查询参数）/创建用户"),
    ("POST", "/api/admin/users/import", "批量导入用户"),
    ("POST", "/api/admin/users/:id/status", "启用/停用用户"),
    ("POST", "/api/admin/users/:id/phone", "修改手机号"),
    ("POST", "/api/admin/users/:id/password", "重置密码"),
    ("POST", "/api/admin/users/:id/roles", "设置用户角色"),
    ("GET", "/api/admin/users/:id/wallet", "查询用户钱包"),
    ("POST", "/api/admin/users/:id/wallet/grant", "给用户发放额度"),
    ("GET|POST", "/api/admin/model-prices", "模型价格列表/设置价格"),
    ("PUT", "/api/admin/model-prices/base", "设置基础价格"),
    ("DELETE", "/api/admin/model-prices/:model", "删除模型价格"),
    ("GET", "/api/admin/my-wallet", "我的钱包"),
    ("GET", "/api/admin/my-wallet/ledger", "我的钱包流水"),
    ("GET", "/api/admin/my-usage", "我的用量"),
    ("GET|POST", "/api/admin/roles", "角色列表/创建角色"),
    ("PUT|DELETE", "/api/admin/roles/:id", "更新/删除角色"),
    ("GET", "/api/admin/permissions", "权限清单"),
    ("GET|POST", "/api/admin/releases", "发布版本列表/创建发布"),
    ("DELETE", "/api/admin/releases/:id", "删除发布"),
    ("POST", "/api/admin/releases/:id/publish", "发布"),
    ("POST", "/api/admin/releases/:id/artifacts/reuse", "复用已有安装包"),
    ("POST", "/api/admin/releases/:id/artifacts", "上传安装包（multipart）"),
    ("DELETE", "/api/admin/releases/:id/artifacts/:kind", "删除安装包"),
    ("GET|POST", "/api/admin/resources", "资源列表/创建资源"),
    ("GET|PUT|DELETE", "/api/admin/resources/:id", "资源详情/更新/删除"),
    ("GET|PUT", "/api/admin/resources/:id/grants", "查询/替换资源授权"),
    ("POST", "/api/admin/providers/test", "测试模型供应商连通性"),
    ("POST", "/api/admin/resources/:id/reveal", "查看资源密钥明文"),
    ("GET|POST", "/api/admin/resources/:id/versions", "资源版本列表/上传版本"),
    ("POST", "/api/admin/resources/:id/versions/:vid/publish", "发布版本"),
    ("DELETE", "/api/admin/resources/:id/versions/:vid", "删除版本"),
    ("GET", "/api/admin/usage", "用量统计"),
    ("GET|PUT", "/api/admin/usage/quota/:id", "用户用量配额"),
    ("GET", "/api/admin/audit", "审计日志"),
    ("GET", "/api/admin/overview", "总览统计"),
    ("GET", "/api/admin/conversations", "会话列表"),
    ("GET", "/api/admin/conversations/:conversation_id/tabs", "会话标签页"),
    ("GET", "/api/admin/threads/:thread_id/turns", "会话回合列表"),
    ("GET", "/api/admin/turns/:turn_id", "回合详情"),
]


def admin_help_text() -> str:
    """`admin_help` 工具返回：接口清单、工具参数与使用注意。"""
    help_payload = {
        "connector": CONNECTOR_ID,
        "auth": "使用 Pointer 平台设备授权登录态（在连接器里完成 auth，登录态保存在本机）",
        "tools": {
            "admin_api": {
                "method": "GET|POST|PUT|PATCH|DELETE",
                "path": "必须以 /api/admin/ 开头",
                "query": "可选查询参数对象",
                "body": "可选 JSON 请求体",
            },
            "admin_publish_package": {
                "kind": "skill|plugin|connector",
                "path": "本地目录或 .zip",
                "slug": "资源标识",
                "optional": [
                    "version",
                    "name",
                    "description",
                    "activation",
                    "library",
                    "visibility",
                    "dryRun",
                ],
            },
        },
        "endpoints": [
            {"method": method, "path": path, "desc": desc}
            for method, path, desc in ADMIN_ENDPOINTS
        ],
        "notes": [
            "权限由管理端 RBAC 强制校验，缺少权限会返回 403。",
            "admin_api 只允许 /api/admin/ 前缀；不支持绝对 URL、.. 或查询串（用 query 对象）。",
            "发布本地包优先用 admin_publish_package，可先传 dryRun: true 校验。",
            "令牌管理（/api/admin/tokens）只接受网页 Cookie 登录会话：access token 等 Bearer 凭据调用会 403。",
            "以上为管理端公开路由清单；私有仓扩展路由可能另有一组 /api/admin/* 接口。",
        ],
    }
    return json.dumps(help_payload, ensure_ascii=False, indent=2)


# ---------------------------------------------------------------------------
# MCP 工具调用
# ---------------------------------------------------------------------------


class ToolError(Exception):
    """工具执行失败（返回 `isError: true` 的文本结果，而不是协议错误）。"""


class RpcError(Exception):
    """JSON-RPC 协议错误（`error.code` / `error.message`）。"""

    def __init__(self, code: int, message: str) -> None:
        self.code = code
        super().__init__(message)


def call_admin_api(args: dict, client: AdminClient) -> str:
    """`admin_api` 工具：校验 method / path / query 后请求管理端。"""
    method_raw = args.get("method")
    if not isinstance(method_raw, str) or not method_raw.strip():
        raise ToolError("缺少 method")
    path_raw = args.get("path")
    if not isinstance(path_raw, str) or not path_raw.strip():
        raise ToolError("缺少 path")
    query = args.get("query")
    try:
        method = validate_method(method_raw)
        path = validate_admin_path(path_raw)
        query_pairs(query)
    except AdminError as exc:
        raise ToolError(str(exc)) from exc
    try:
        payload = client.admin_api(method, path, query=query, body=args.get("body"))
    except AdminError as exc:
        raise ToolError(str(exc)) from exc
    return json.dumps(payload, ensure_ascii=False)


def call_tool(name: str, args: dict, client: AdminClient) -> str:
    """执行单个工具，返回文本结果；失败抛 `ToolError`。"""
    if name == "admin_help":
        return admin_help_text()
    if name == "admin_api":
        return call_admin_api(args, client)
    if name == "admin_publish_package":
        try:
            return run_publish_package(client, parse_tool_args(args))
        except AdminError as exc:
            raise ToolError(str(exc)) from exc
    raise ToolError(f"未知工具：{name}")


# ---------------------------------------------------------------------------
# MCP stdio 协议（每行一个 JSON-RPC 2.0 消息）
# ---------------------------------------------------------------------------


def _error_response(req_id: Any, code: int, message: str) -> dict:
    return {"jsonrpc": "2.0", "id": req_id, "error": {"code": code, "message": message}}


def _initialize_result(params: Any) -> dict:
    requested = params.get("protocolVersion") if isinstance(params, dict) else None
    version = requested.strip() if isinstance(requested, str) and requested.strip() else MCP_PROTOCOL_VERSION
    return {
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": False}},
        "serverInfo": {"name": SERVER_NAME, "version": VERSION},
    }


def _tools_call(params: Any, client: AdminClient) -> dict:
    if not isinstance(params, dict):
        raise RpcError(-32602, "tools/call 参数必须是对象")
    name = params.get("name")
    if not isinstance(name, str) or not name.strip():
        raise RpcError(-32602, "tools/call 缺少 name")
    args = params.get("arguments")
    if args is None:
        args = {}
    if not isinstance(args, dict):
        raise RpcError(-32602, "tools/call 的 arguments 必须是对象")
    if name not in TOOL_NAMES:
        raise RpcError(-32602, f"未知工具：{name}")
    try:
        text = call_tool(name, args, client)
    except ToolError as exc:
        return {"content": [{"type": "text", "text": f"错误：{exc}"}], "isError": True}
    return {"content": [{"type": "text", "text": text}], "isError": False}


def handle_message(message: Any, client: AdminClient) -> dict | None:
    """处理一条 JSON-RPC 消息；通知（无 id）返回 `None`。"""
    if not isinstance(message, dict):
        return _error_response(None, -32600, "无效的 JSON-RPC 请求")
    method = message.get("method")
    has_id = "id" in message and message.get("id") is not None
    req_id = message.get("id")
    if not isinstance(method, str) or not method.strip():
        return _error_response(req_id, -32600, "缺少 method") if has_id else None
    if not has_id:
        # notifications/initialized、notifications/cancelled 等通知不需要响应。
        return None
    try:
        if method == "initialize":
            result = _initialize_result(message.get("params"))
        elif method == "ping":
            result = {}
        elif method == "tools/list":
            result = {"tools": TOOLS}
        elif method == "tools/call":
            result = _tools_call(message.get("params"), client)
        else:
            raise RpcError(-32601, f"不支持的 MCP 方法：{method}")
    except RpcError as exc:
        return _error_response(req_id, exc.code, str(exc))
    except Exception as exc:  # noqa: BLE001 - 协议层兜底，别让一行异常打死进程
        return _error_response(req_id, -32603, f"内部错误：{exc}")
    return {"jsonrpc": "2.0", "id": req_id, "result": result}


def serve_mcp(stdin: Any = None, stdout: Any = None, client: AdminClient | None = None) -> int:
    """stdio 主循环：逐行读请求，逐行回响应并 flush。"""
    stdin = stdin if stdin is not None else sys.stdin
    stdout = stdout if stdout is not None else sys.stdout
    client = client if client is not None else AdminClient()
    for raw_line in stdin:
        line = raw_line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError as exc:
            response = _error_response(None, -32700, f"JSON 解析失败：{exc}")
        else:
            response = handle_message(message, client)
        if response is None:
            continue
        stdout.write(json.dumps(response, ensure_ascii=False) + "\n")
        stdout.flush()
    return 0


# ---------------------------------------------------------------------------
# CLI 子命令
# ---------------------------------------------------------------------------


def _user_display(user: Any) -> str:
    """从 token 响应的 `user` 里取一个可展示的名字（取不到返回空串）。"""
    if not isinstance(user, dict):
        return ""
    for key in ("displayName", "display_name", "name", "nickname", "username", "email", "id"):
        value = user.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    return ""


def cmd_auth(argv: list) -> int:
    """设备授权：打印授权链接，轮询直到用户批准并保存登录态。"""
    parser = argparse.ArgumentParser(
        prog="server.py auth", description="设备授权连接 Pointer 管理端"
    )
    parser.add_argument("--base-url", default="", help="控制面地址（默认读 POINTER_API_BASE）")
    parser.add_argument("--scope", default=DEFAULT_SCOPE, help="授权范围（默认 admin）")
    parser.add_argument("--interval", type=float, default=0.0, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)

    base = (args.base_url or "").strip().rstrip("/")
    if not base:
        from admin_client import api_base_from_env

        base = api_base_from_env()
    if not base:
        print(
            "错误：缺少控制面地址，请设置环境变量 POINTER_API_BASE 或传 --base-url",
            file=sys.stderr,
        )
        return 1

    def on_prompt(info: dict) -> None:
        uri = str(info.get("verification_uri_complete") or info.get("verification_uri") or "")
        code = str(info.get("user_code") or "")
        print("请在浏览器打开下面的链接完成 Pointer 管理端授权：", flush=True)
        if uri:
            print(uri, flush=True)
        if code:
            print(f"设备码：{code}（若页面需要手动输入）", flush=True)
        print("等待授权中…（完成后会自动继续）", flush=True)

    scope = (args.scope or DEFAULT_SCOPE).strip() or DEFAULT_SCOPE
    try:
        payload = device_login(
            base,
            scope=scope,
            on_prompt=on_prompt,
            interval=(args.interval or None),
        )
    except AdminError as exc:
        print(f"错误：{exc}", file=sys.stderr)
        return 1

    token = token_from_payload(payload, base, scope=scope)
    save_token(token)
    who = _user_display(token.user)
    suffix = f"：{who}" if who else ""
    print(f"授权成功{suffix}，登录态已保存。", flush=True)
    return 0


def cmd_status(argv: list) -> int:
    """检查登录态：stdout 只输出 `connected` 或 `disconnected`（不带换行）。

    不输出结尾换行是为了让 cli.json 的 `statusMatch: "^connected$"` 在 Rust regex 里
    精确命中（Rust 的 `$` 只匹配文本末尾，不匹配结尾换行之前）。
    """
    client = AdminClient()
    connected = client.check_connected()
    sys.stdout.write("connected" if connected else "disconnected")
    sys.stdout.flush()
    return 0


def cmd_unauth(argv: list) -> int:
    """退出登录：尽力撤销 refresh token，再删除本地登录态。"""
    client = AdminClient()
    try:
        client.logout()
    except AdminError as exc:
        print(f"警告：撤销登录态失败：{exc}", file=sys.stderr)
    print("已断开 Pointer 管理端授权。", flush=True)
    return 0


def main(argv: list | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    if not argv:
        print(USAGE, file=sys.stderr)
        return 2
    command, rest = argv[0], argv[1:]
    if command in ("-h", "--help", "help"):
        print(USAGE)
        return 0
    if command in ("--version", "version"):
        print(VERSION)
        return 0
    if command == "mcp":
        return serve_mcp()
    if command == "auth":
        return cmd_auth(rest)
    if command == "status":
        return cmd_status(rest)
    if command.lower() in ("unauth", "unauthorize", "logout"):
        return cmd_unauth(rest)
    print(
        f"错误：未知子命令 `{command}`（支持 mcp / auth / status / unAuth）",
        file=sys.stderr,
    )
    return 2


if __name__ == "__main__":
    sys.exit(main())
