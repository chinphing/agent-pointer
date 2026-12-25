#!/usr/bin/env python3
"""Pointer 管理端（admin）客户端：设备授权、登录态存储与管理端 HTTP 请求。

只依赖 Python 3 标准库（3.9+）。供 `server.py` 的 `auth` / `status` / `unAuth`
子命令与 MCP 工具 `admin_api` / `admin_publish_package` 共用。

环境变量：
- `POINTER_API_BASE`：控制面地址（优先，末尾 `/` 会被去掉）；
- `POINTER_ADMIN_URL`：控制面地址（兼容旧的手动发布脚本）；
- `POINTER_ADMIN_TOKEN_FILE`：登录态文件绝对路径，缺省
  `~/.pointer/connectors/pointer-admin/auth.json`。
"""
from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

#: 设备授权用的公共客户端（控制面只给这个 client_id 开设备授权）。
CLIENT_ID = "pointer-admin-connector"
#: 管理端接口前缀：`admin_api` 只允许调这一组路径。
ADMIN_API_PREFIX = "/api/admin/"
DEFAULT_SCOPE = "admin"
DEVICE_CODE_PATH = "/oauth/device/code"
DEVICE_TOKEN_PATH = "/oauth/device/token"
LOGOUT_PATH = "/auth/app/logout"
ME_PATH = "/api/admin/me"
HTTP_TIMEOUT_SECS = 60.0
PUBLISH_TIMEOUT_SECS = 120.0
LOGOUT_TIMEOUT_SECS = 15.0
#: access token 到期前多少秒就提前刷新，避免请求卡在过期边界上。
EXPIRY_SKEW_SECS = 60.0
ALLOWED_METHODS = ("GET", "POST", "PUT", "PATCH", "DELETE")


class AdminError(RuntimeError):
    """管理端调用失败（网络 / 参数校验 / 登录态）；消息可直接给用户看。"""


class AuthError(AdminError):
    """设备授权或登录态刷新失败。"""


class OAuthError(AuthError):
    """OAuth 端点返回的 `{ "error": ..., "error_description": ... }`。"""

    def __init__(self, code: str, description: str = "") -> None:
        self.code = code
        self.description = description
        message = f"{code}：{description}" if description else code
        super().__init__(message)


@dataclass
class HttpResponse:
    status: int
    body: Any
    raw: str

    @property
    def ok(self) -> bool:
        return 200 <= self.status < 300


@dataclass
class Token:
    admin_base: str
    access_token: str
    refresh_token: str
    expires_at: float
    user: Any = None
    scope: str = ""

    def to_json(self) -> dict:
        return {
            "admin_base": self.admin_base.rstrip("/"),
            "access_token": self.access_token,
            "refresh_token": self.refresh_token,
            "expires_at": self.expires_at,
            "user": self.user,
            "scope": self.scope,
            "updated_at": time.time(),
        }


# ---------------------------------------------------------------------------
# 环境与登录态文件
# ---------------------------------------------------------------------------


def api_base_from_env() -> str:
    """从环境变量取控制面地址（去尾斜杠）；都没有返回空串。"""
    for key in ("POINTER_API_BASE", "POINTER_ADMIN_URL"):
        value = os.environ.get(key, "").strip()
        if value:
            return value.rstrip("/")
    return ""


def token_file_path() -> Path:
    """登录态文件路径：优先 `POINTER_ADMIN_TOKEN_FILE`，缺省用户目录下的固定位置。"""
    override = os.environ.get("POINTER_ADMIN_TOKEN_FILE", "").strip()
    if override:
        return Path(os.path.expanduser(override))
    return Path(os.path.expanduser("~")) / ".pointer" / "connectors" / "pointer-admin" / "auth.json"


def load_token(path: Path | None = None) -> Token | None:
    """读取登录态文件；不存在、损坏或缺少 access_token 时返回 `None`。"""
    path = path or token_file_path()
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError:
        return None
    try:
        data = json.loads(raw)
    except json.JSONDecodeError:
        return None
    if not isinstance(data, dict):
        return None
    access = data.get("access_token")
    if not isinstance(access, str) or not access.strip():
        return None
    try:
        expires_at = float(data.get("expires_at") or 0)
    except (TypeError, ValueError):
        expires_at = 0.0
    return Token(
        admin_base=str(data.get("admin_base") or "").rstrip("/"),
        access_token=access.strip(),
        refresh_token=str(data.get("refresh_token") or ""),
        expires_at=expires_at,
        user=data.get("user"),
        scope=str(data.get("scope") or ""),
    )


def save_token(token: Token, path: Path | None = None) -> Path:
    """原子写入登录态文件（目录 0700、文件 0600）。"""
    path = path or token_file_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    _chmod_quiet(path.parent, 0o700)
    tmp = path.with_name(f"{path.name}.tmp{os.getpid()}")
    fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(token.to_json(), handle, ensure_ascii=False, indent=2)
            handle.write("\n")
    except BaseException:
        _unlink_quiet(tmp)
        raise
    os.replace(str(tmp), str(path))
    _chmod_quiet(path, 0o600)
    return path


def clear_token(path: Path | None = None) -> bool:
    """删除登录态文件；返回是否真的删掉了一个文件。"""
    path = path or token_file_path()
    try:
        path.unlink()
        return True
    except FileNotFoundError:
        return False
    except OSError:
        return False


def _chmod_quiet(path: Path, mode: int) -> None:
    try:
        os.chmod(str(path), mode)
    except OSError:
        pass


def _unlink_quiet(path: Path) -> None:
    try:
        path.unlink()
    except OSError:
        pass


# ---------------------------------------------------------------------------
# 参数校验（与 Rust 内置连接器 `connectors/admin.rs` 同口径）
# ---------------------------------------------------------------------------


def validate_admin_path(raw: Any) -> str:
    """校验并规范化 `/api/admin/*` 路径：禁止 `..`、绝对 URL、查询串与编码。"""
    if not isinstance(raw, str):
        raise AdminError("path 必须是字符串")
    path = raw.strip()
    if not path:
        raise AdminError("path 不能为空")
    if not path.startswith(ADMIN_API_PREFIX):
        raise AdminError(f"path 必须以 {ADMIN_API_PREFIX} 开头")
    if (
        ".." in path
        or "//" in path
        or "\\" in path
        or "?" in path
        or "#" in path
        or "%" in path
        or any(ch.isspace() or ord(ch) < 0x20 or ord(ch) == 0x7F for ch in path)
    ):
        raise AdminError("path 含非法字符（禁止 .. / 编码 / 查询串 / 空白）")
    return path


def validate_method(raw: Any) -> str:
    """校验 HTTP 方法；只接受 GET / POST / PUT / PATCH / DELETE（大小写不敏感）。"""
    if not isinstance(raw, str):
        raise AdminError("缺少 method")
    method = raw.strip().upper()
    if method not in ALLOWED_METHODS:
        raise AdminError("method 只支持 GET / POST / PUT / PATCH / DELETE")
    return method


def query_pairs(query: Any) -> list:
    """把 `query` 对象展开成 `[(key, value)]`；值支持字符串/数字/布尔及其数组。"""
    if query is None:
        return []
    if not isinstance(query, dict):
        raise AdminError("query 必须是对象")
    pairs = []
    for key, value in query.items():
        name = str(key)
        if value is None:
            continue
        if isinstance(value, bool):
            pairs.append((name, "true" if value else "false"))
        elif isinstance(value, (str, int, float)):
            pairs.append((name, str(value)))
        elif isinstance(value, list):
            for item in value:
                if isinstance(item, bool):
                    pairs.append((name, "true" if item else "false"))
                elif isinstance(item, (str, int, float)):
                    pairs.append((name, str(item)))
                else:
                    raise AdminError(f"query.{name} 的数组元素只支持字符串/数字/布尔")
        else:
            raise AdminError(f"query.{name} 只支持字符串/数字/布尔/数组")
    return pairs


# ---------------------------------------------------------------------------
# HTTP
# ---------------------------------------------------------------------------


def parse_body(raw: str) -> Any:
    """响应体：能解析成 JSON 就用 JSON，否则保留原始文本。"""
    text = raw.strip()
    if not text:
        return ""
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        return raw


def http_request(
    method: str,
    url: str,
    *,
    json_body: Any = None,
    raw_body: bytes | None = None,
    content_type: str | None = None,
    token: str | None = None,
    timeout: float = HTTP_TIMEOUT_SECS,
) -> HttpResponse:
    """发一次 HTTP 请求；HTTP 非 2xx 也返回 `HttpResponse`，只有网络错误抛 `AdminError`。"""
    headers = {"Accept": "application/json"}
    data = None
    if json_body is not None:
        data = json.dumps(json_body, ensure_ascii=False).encode("utf-8")
        headers["Content-Type"] = "application/json"
    elif raw_body is not None:
        data = raw_body
        if content_type:
            headers["Content-Type"] = content_type
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(url, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            raw = response.read().decode("utf-8", "replace")
            status = int(response.status)
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", "replace") if exc.fp is not None else ""
        status = int(exc.code)
    except TimeoutError as exc:
        raise AdminError(f"请求超时（{timeout:g}s）：{url}") from exc
    except urllib.error.URLError as exc:
        raise AdminError(f"无法连接 {url}：{exc.reason}") from exc
    except OSError as exc:
        raise AdminError(f"无法连接 {url}：{exc}") from exc
    return HttpResponse(status=status, body=parse_body(raw), raw=raw)


def oauth_error_parts(resp: HttpResponse) -> tuple:
    """从 OAuth 错误响应里取 `(error, error_description)`；没有就退回文本摘要。"""
    body = resp.body
    if isinstance(body, dict):
        code = body.get("error")
        desc = body.get("error_description") or body.get("message") or ""
        if isinstance(code, str) and code.strip():
            return code.strip(), str(desc).strip()
        if isinstance(desc, str) and desc.strip():
            return "", desc.strip()
    return "", (resp.raw or "").strip()[:300]


# ---------------------------------------------------------------------------
# 设备授权（RFC 8628）
# ---------------------------------------------------------------------------


def request_device_code(base: str, scope: str = DEFAULT_SCOPE, timeout: float = HTTP_TIMEOUT_SECS) -> dict:
    """`POST /oauth/device/code`：拿 `device_code` / `user_code` / 授权链接。"""
    url = base.rstrip("/") + DEVICE_CODE_PATH
    resp = http_request(
        "POST",
        url,
        json_body={"client_id": CLIENT_ID, "scope": scope},
        timeout=timeout,
    )
    if not resp.ok or not isinstance(resp.body, dict) or not resp.body.get("device_code"):
        code, desc = oauth_error_parts(resp)
        raise OAuthError(code or f"http_{resp.status}", desc or "发起设备授权失败")
    return resp.body


def request_device_token(base: str, device_code: str, timeout: float = HTTP_TIMEOUT_SECS) -> dict:
    """`POST /oauth/device/token` 轮询一次；未批准时抛带 `error` 的 `OAuthError`。"""
    url = base.rstrip("/") + DEVICE_TOKEN_PATH
    resp = http_request(
        "POST",
        url,
        json_body={"client_id": CLIENT_ID, "device_code": device_code},
        timeout=timeout,
    )
    if resp.ok and isinstance(resp.body, dict) and resp.body.get("access_token"):
        return resp.body
    code, desc = oauth_error_parts(resp)
    raise OAuthError(code or f"http_{resp.status}", desc or "设备授权换取 token 失败")


def refresh_access_token(base: str, refresh_token: str, timeout: float = HTTP_TIMEOUT_SECS) -> dict:
    """`POST /oauth/device/token` 的 `grant_type=refresh_token` 分支换新 access token。"""
    url = base.rstrip("/") + DEVICE_TOKEN_PATH
    resp = http_request(
        "POST",
        url,
        json_body={"grant_type": "refresh_token", "refresh_token": refresh_token},
        timeout=timeout,
    )
    if resp.ok and isinstance(resp.body, dict) and resp.body.get("access_token"):
        return resp.body
    code, desc = oauth_error_parts(resp)
    raise OAuthError(code or f"http_{resp.status}", desc or "刷新登录态失败")


def revoke_refresh_token(base: str, refresh_token: str, timeout: float = LOGOUT_TIMEOUT_SECS) -> bool:
    """`POST /auth/app/logout` 撤销 refresh token；尽力而为，失败返回 `False`。"""
    url = base.rstrip("/") + LOGOUT_PATH
    try:
        resp = http_request("POST", url, json_body={"refresh_token": refresh_token}, timeout=timeout)
    except AdminError:
        return False
    return resp.ok


def device_login(
    base: str,
    *,
    scope: str = DEFAULT_SCOPE,
    on_prompt: Callable[[dict], None] | None = None,
    sleep: Callable[[float], None] = time.sleep,
    clock: Callable[[], float] = time.time,
    interval: float | None = None,
) -> dict:
    """完整设备授权流程：发码 → 打印授权链接（`on_prompt`）→ 按间隔轮询到批准。

    返回 token 响应体（含 `access_token` / `refresh_token` / `expires_in` / `user`）。
    `interval` 仅用于测试覆盖服务端建议的轮询间隔。
    """
    start = request_device_code(base, scope)
    if on_prompt is not None:
        on_prompt(start)
    step = float(start.get("interval") or 5)
    if interval is not None and interval > 0:
        step = float(interval)
    expires_in = float(start.get("expires_in") or 600)
    deadline = clock() + expires_in
    device_code = str(start["device_code"])
    while True:
        try:
            return request_device_token(base, device_code)
        except OAuthError as exc:
            if exc.code == "authorization_pending":
                pass
            elif exc.code == "slow_down":
                step += 5.0
            elif exc.code == "access_denied":
                raise AuthError("用户拒绝了授权请求") from exc
            elif exc.code == "expired_token":
                raise AuthError("设备码已过期，请重新发起授权") from exc
            else:
                detail = exc.description or exc.code
                raise AuthError(f"设备授权失败：{detail}") from exc
        if clock() + step > deadline:
            raise AuthError("等待授权超时：设备码已过期，请重新执行 auth")
        sleep(step)


def token_from_payload(payload: dict, base: str, *, now: float | None = None, scope: str = "") -> Token:
    """把 token 响应体转成 `Token`（`expires_at` = now + `expires_in`）。"""
    try:
        ttl = float(payload.get("expires_in") or 0)
    except (TypeError, ValueError):
        ttl = 0.0
    if ttl <= 0:
        ttl = 3600.0
    stamp = time.time() if now is None else float(now)
    return Token(
        admin_base=base.rstrip("/"),
        access_token=str(payload.get("access_token") or ""),
        refresh_token=str(payload.get("refresh_token") or ""),
        expires_at=stamp + ttl,
        user=payload.get("user"),
        scope=str(payload.get("scope") or scope or ""),
    )


# ---------------------------------------------------------------------------
# 客户端（登录态 + 管理端请求）
# ---------------------------------------------------------------------------


class AdminClient:
    """持有登录态文件的管理端客户端；过期自动 refresh，401 时强制刷新重试一次。"""

    def __init__(
        self,
        *,
        base: str = "",
        token_path: Path | None = None,
        clock: Callable[[], float] = time.time,
    ) -> None:
        self._base = (base or "").strip().rstrip("/")
        self._token_path = token_path
        self._clock = clock
        self._token: Token | None = None
        self._loaded = False

    # ---- 路径 / 地址 ----

    @property
    def token_path(self) -> Path:
        return self._token_path or token_file_path()

    def resolve_base(self, token: Token | None = None) -> str:
        """控制面地址：显式 base → 环境变量 → 登录态里的 `admin_base`。"""
        if self._base:
            return self._base
        env_base = api_base_from_env()
        if env_base:
            return env_base
        if token is None:
            token = self.load()
        if token is not None and token.admin_base:
            return token.admin_base
        raise AdminError("缺少控制面地址：请设置环境变量 POINTER_API_BASE（或在 auth 时传入 --base-url）")

    # ---- 登录态 ----

    def load(self, *, refresh_cache: bool = False) -> Token | None:
        # 没有登录态时每次都重读文件：连接器进程可能先于 auth 启动，授权完成后应能直接生效。
        if refresh_cache or not self._loaded or self._token is None:
            self._token = load_token(self.token_path)
            self._loaded = True
        return self._token

    def save(self, token: Token) -> None:
        save_token(token, self.token_path)
        self._token = token
        self._loaded = True

    def access_token(self, *, force_refresh: bool = False) -> tuple:
        """返回 `(base, access_token)`；过期或 `force_refresh` 时先刷新并落盘。"""
        token = self.load()
        if token is None:
            raise AuthError("尚未连接 Pointer 管理端：请先在连接器里完成授权（运行 auth）")
        base = self.resolve_base(token)
        if force_refresh or token.expires_at <= self._clock() + EXPIRY_SKEW_SECS:
            token = self._refresh(token, base)
        return base, token.access_token

    def _refresh(self, token: Token, base: str) -> Token:
        if not token.refresh_token:
            raise AuthError("登录态已过期且没有 refresh_token，请重新授权")
        try:
            payload = refresh_access_token(base, token.refresh_token)
        except OAuthError as exc:
            detail = exc.description or exc.code
            raise AuthError(f"刷新登录态失败（{detail}），请重新授权") from exc
        fresh = token_from_payload(payload, base, now=self._clock())
        if not fresh.refresh_token:
            fresh.refresh_token = token.refresh_token
        if fresh.user is None:
            fresh.user = token.user
        if not fresh.scope:
            fresh.scope = token.scope
        self.save(fresh)
        return fresh

    def logout(self) -> bool:
        """撤销 refresh token 并删除本地登录态；返回是否真的调用到了撤销接口。"""
        token = self.load(refresh_cache=True)
        if token is None:
            return False
        revoked = False
        base = token.admin_base
        try:
            base = self.resolve_base(token)
        except AdminError:
            pass
        if base and token.refresh_token:
            revoked = revoke_refresh_token(base, token.refresh_token)
        clear_token(self.token_path)
        self._token = None
        self._loaded = True
        return revoked

    # ---- 管理端请求 ----

    def _build_url(self, base: str, path: str, query: Any) -> str:
        url = base.rstrip("/") + path
        pairs = query_pairs(query)
        if pairs:
            url += "?" + urllib.parse.urlencode(pairs)
        return url

    def request(
        self,
        method: str,
        path: str,
        *,
        query: Any = None,
        json_body: Any = None,
        raw_body: bytes | None = None,
        content_type: str | None = None,
        timeout: float = HTTP_TIMEOUT_SECS,
        retry_on_401: bool = True,
    ) -> HttpResponse:
        """带登录态的管理端请求；401 时强制刷新一次再重试。"""
        base, token = self.access_token()
        url = self._build_url(base, path, query)
        resp = http_request(
            method,
            url,
            json_body=json_body,
            raw_body=raw_body,
            content_type=content_type,
            token=token,
            timeout=timeout,
        )
        if resp.status == 401 and retry_on_401:
            try:
                base, token = self.access_token(force_refresh=True)
            except AuthError:
                return resp
            url = self._build_url(base, path, query)
            resp = http_request(
                method,
                url,
                json_body=json_body,
                raw_body=raw_body,
                content_type=content_type,
                token=token,
                timeout=timeout,
            )
        return resp

    def admin_api(
        self,
        method_raw: Any,
        path_raw: Any,
        *,
        query: Any = None,
        body: Any = None,
        timeout: float = HTTP_TIMEOUT_SECS,
    ) -> dict:
        """`admin_api` 工具核心：校验参数 → 请求 → `{ok, status, body}`。"""
        method = validate_method(method_raw)
        path = validate_admin_path(path_raw)
        query_pairs(query)  # 提前校验，避免带着坏 query 发请求
        resp = self.request(method, path, query=query, json_body=body, timeout=timeout)
        return {"ok": resp.ok, "status": resp.status, "body": resp.body}

    def check_connected(self) -> bool:
        """登录态是否可用：能取到（或刷新出）access token 且 `GET /api/admin/me` 成功。"""
        try:
            resp = self.request("GET", ME_PATH)
        except AdminError:
            return False
        return resp.ok
