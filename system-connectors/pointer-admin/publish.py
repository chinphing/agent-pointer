#!/usr/bin/env python3
"""`admin_publish_package` 工具实现：复用 pointer-admin 技能里的 publish_package.py。

打包、校验、multipart 与 `connector.json` 元数据回填规则都在技能脚本里
（`skills/pointer-admin/scripts/publish_package.py`），这里只负责把工具参数翻译成
脚本调用、带上当前管理端登录态发请求，并整理成 `{ok, status, body}` 结果。
"""
from __future__ import annotations

import importlib.util
import json
import urllib.parse
from pathlib import Path
from typing import Any

from admin_client import AdminClient, AdminError, PUBLISH_TIMEOUT_SECS

PUBLISH_PATH = "/api/admin/market/publish"
RESOURCES_PATH = "/api/admin/resources"

_PUBLISH_MODULE = None


def publish_script_path() -> Path:
    """定位技能脚本 `publish_package.py`（包内 `skills/pointer-admin/scripts/`）。"""
    root = Path(__file__).resolve().parent
    candidates = (
        root / "skills" / "pointer-admin" / "scripts" / "publish_package.py",
        root / "scripts" / "publish_package.py",
    )
    for path in candidates:
        if path.is_file():
            return path
    raise AdminError(f"找不到 publish_package.py（期望位于 {candidates[0]}）")


def load_publish_module():
    """按文件路径加载 `publish_package.py`（模块名固定，只加载一次）。"""
    global _PUBLISH_MODULE
    if _PUBLISH_MODULE is None:
        path = publish_script_path()
        spec = importlib.util.spec_from_file_location("pointer_admin_publish_package", str(path))
        if spec is None or spec.loader is None:
            raise AdminError(f"无法加载 {path}")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        _PUBLISH_MODULE = module
    return _PUBLISH_MODULE


def _required_string(args: dict, key: str) -> str:
    value = args.get(key)
    if value is None:
        raise AdminError(f"缺少 {key}")
    if not isinstance(value, str):
        raise AdminError(f"{key} 必须是字符串")
    return value


def _opt_string(args: dict, key: str) -> str | None:
    value = args.get(key)
    if value is None:
        return None
    if not isinstance(value, str):
        raise AdminError(f"{key} 必须是字符串")
    value = value.strip()
    return value or None


def _dry_run(args: dict) -> bool:
    value = args.get("dryRun")
    return value if isinstance(value, bool) else False


def _short_error(resp) -> str:
    """从失败响应里取可读消息（优先服务端 `message` / `error`）。"""
    body = resp.body
    if isinstance(body, dict):
        message = body.get("message") or body.get("error")
        if isinstance(message, str) and message.strip():
            return message.strip()[:500]
    text = (resp.raw or "").strip()[:500]
    return text or f"HTTP {resp.status}"


def run_publish_package(client: AdminClient, args: dict) -> str:
    """执行 `admin_publish_package` 工具，返回给模型的 JSON 文本。

    `dryRun: true` 只打包校验并返回 `{ok, dryRun, fields, entries, bytes}`；
    否则 `POST /api/admin/market/publish`，返回 `{ok, status, body}`（插件额外
    回写 `payload.pluginId`，结果里带 `pluginId`）。
    """
    pub = load_publish_module()
    kind = _required_string(args, "kind").strip()
    try:
        pub.manifest_names(kind)
    except pub.PublishError as exc:
        raise AdminError(str(exc)) from exc
    slug_raw = _required_string(args, "slug")
    path_raw = _required_string(args, "path").strip()
    if not path_raw:
        raise AdminError("缺少 path")
    try:
        slug = pub.validate_slug(slug_raw)
        version_raw = _opt_string(args, "version")
        version = pub.validate_version(version_raw) if version_raw else None
    except pub.PublishError as exc:
        raise AdminError(str(exc)) from exc
    library = _opt_string(args, "library")
    if library and kind != "skill":
        raise AdminError("只有技能支持 library")
    name = _opt_string(args, "name")
    description = _opt_string(args, "description")
    activation = _opt_string(args, "activation")
    visibility = _opt_string(args, "visibility")

    source = Path(path_raw).expanduser()
    try:
        data, entries = pub.pack_package(kind, source, slug)
        # 连接器包内已有 connector.json（含 name/description）：参数缺省时自动回填。
        if kind == "connector" and (not name or not description):
            meta_name, meta_desc = pub.connector_meta_from_zip(data)
            if not name and meta_name:
                name = meta_name
            if not description and meta_desc:
                description = meta_desc
        # 插件必须把 [plugin].id 写进资源 payload.pluginId，缺失在发布前就拦下。
        plugin_id = pub.plugin_id_for_source(kind, source)
    except pub.PublishError as exc:
        raise AdminError(str(exc)) from exc

    fields = pub.build_fields(
        kind,
        slug,
        version,
        name=name,
        description=description,
        activation=activation,
        library=library,
        visibility=visibility,
    )
    if _dry_run(args):
        return json.dumps(
            {
                "ok": True,
                "dryRun": True,
                "fields": fields,
                "entries": entries,
                "bytes": len(data),
            },
            ensure_ascii=False,
        )

    content_type, body = pub.build_multipart(fields, "package", f"{slug}.zip", data)
    resp = client.request(
        "POST",
        PUBLISH_PATH,
        raw_body=body,
        content_type=content_type,
        timeout=PUBLISH_TIMEOUT_SECS,
    )
    result = {"ok": resp.ok, "status": resp.status, "body": resp.body}
    if not resp.ok:
        return json.dumps(result, ensure_ascii=False)
    if plugin_id:
        resource = resp.body.get("resource") if isinstance(resp.body, dict) else None
        resource_id = ""
        if isinstance(resource, dict):
            resource_id = str(resource.get("id") or "").strip()
        if not resource_id:
            raise AdminError("发布响应缺少 resource.id，无法写入插件资源 payload.pluginId")
        existing = resource.get("payload") if isinstance(resource, dict) else None
        payload = dict(existing) if isinstance(existing, dict) else {}
        payload["pluginId"] = plugin_id
        updated = client.request(
            "PUT",
            f"{RESOURCES_PATH}/{urllib.parse.quote(resource_id, safe='')}",
            json_body={"payload": payload},
            timeout=PUBLISH_TIMEOUT_SECS,
        )
        if not updated.ok:
            raise AdminError(
                f"更新插件 payload 失败（HTTP {updated.status}）：{_short_error(updated)}"
            )
        applied = updated.body.get("payload") if isinstance(updated.body, dict) else None
        if isinstance(applied, dict) and applied.get("pluginId") != plugin_id:
            raise AdminError(
                f"资源 payload.pluginId 未生效（期望 {plugin_id}，服务端返回 {applied.get('pluginId')!r}）"
            )
        result["pluginId"] = plugin_id
    return json.dumps(result, ensure_ascii=False)


def parse_args(args: Any) -> dict:
    """工具参数归一化：`None` → `{}`，非对象报错。"""
    if args is None:
        return {}
    if not isinstance(args, dict):
        raise AdminError("arguments 必须是对象")
    return args
