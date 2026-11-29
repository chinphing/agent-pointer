#!/usr/bin/env python3
"""PostUserLogin：SSO 登录 CWPT，把会话 cookie 写成技能同款 token.txt。

输入（环境变量，由 Pointer 注入）：
  POINTER_USER_ID     原始会话用户 id，可能带身份源前缀（如 portal:fanwei1）
  POINTER_WORKSPACE   该用户默认工作区绝对路径

输出：
  {workspace}/token.txt   0600，单行 JSON，与技能 `_persist_session_cookie` 同格式
"""
import json
import os
import sys
import time
import urllib.parse
import urllib.request
from http.cookiejar import CookieJar

BASE_URL = os.environ.get("CWPT_BASE_URL", "https://cwpt.whuh.com").rstrip("/")
APP_ID = os.environ.get("CWPT_SSO_APPID", "32b88cd9-83fe-4352-a73f-652f415faca1")
UA = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36"


def login_id_from(raw: str) -> str:
    """去掉身份源前缀：`portal:fanwei1` → `fanwei1`（只切第一个冒号）。"""
    text = (raw or "").strip()
    return text.partition(":")[2].strip() if ":" in text else text


def opener() -> urllib.request.OpenerDirector:
    jar = CookieJar()
    return urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar)), jar


def fetch(op, url: str) -> str:
    req = urllib.request.Request(url, headers={"User-Agent": UA})
    with op.open(req, timeout=30) as resp:
        return resp.read().decode("utf-8", "replace")


def cookies_of(jar: CookieJar) -> dict:
    out = {}
    for c in jar:
        if c.value:
            out[c.name] = c.value
    return out


def main() -> int:
    raw_uid = os.environ.get("POINTER_USER_ID", "")
    workspace = os.environ.get("POINTER_WORKSPACE", "")
    login_id = login_id_from(raw_uid)
    if not login_id or not workspace:
        print(f"cwpt-login: missing input uid={raw_uid!r} ws={workspace!r}", file=sys.stderr)
        return 2

    # 1) getToken：拿一次性 ssoToken 与 ecology_JSessionid
    op1, jar1 = opener()
    token_url = f"{BASE_URL}/ssologin/getToken?" + urllib.parse.urlencode(
        {"appid": APP_ID, "loginid": login_id}
    )
    sso_token = fetch(op1, token_url).strip()
    if not sso_token or "失败" in sso_token:
        print(f"cwpt-login: getToken failed for {login_id}: {sso_token[:120]}", file=sys.stderr)
        return 3

    # 2) 激活页面：用 ssoToken 换取系统会话 cookie
    op2, jar2 = opener()
    jsession = cookies_of(jar1).get("ecology_JSessionid")
    if jsession:
        from http.cookiejar import Cookie
        jar2.set_cookie(Cookie(0, "ecology_JSessionid", jsession, None, False,
                               urllib.parse.urlsplit(BASE_URL).hostname, True, False,
                               "/", True, False, None, False, None, None, {}))
    fetch(op2, f"{BASE_URL}/spa/workflow/static4form/index.html?ssoToken={urllib.parse.quote(sso_token)}")

    jar = jar2 if cookies_of(jar2) else jar1
    got = cookies_of(jar)
    loginidweaver = got.get("loginidweaver", "")
    if not loginidweaver:
        print(f"cwpt-login: no loginidweaver after activation (login_id={login_id})", file=sys.stderr)
        return 4

    # 与技能侧 `_persist_session_cookie` 完全一致的格式与文件名：
    # {workspace}/token.txt，单行 JSON，字段 ecology_JSessionid / loginidweaver /
    # languageidweaver / base_url。技能读它即认为已登录，不会再自己 SSO。
    payload = {"ecology_JSessionid": got.get("ecology_JSessionid", ""),
               "loginidweaver": loginidweaver}
    languageid = got.get("languageidweaver", "")
    if languageid:
        payload["languageidweaver"] = languageid
    payload["base_url"] = BASE_URL

    out_path = os.path.join(workspace, "token.txt")
    tmp_path = out_path + ".tmp"
    with open(tmp_path, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False)
    os.chmod(tmp_path, 0o600)
    os.replace(tmp_path, out_path)
    print(f"cwpt-login: ok loginidweaver={loginidweaver} -> {out_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
