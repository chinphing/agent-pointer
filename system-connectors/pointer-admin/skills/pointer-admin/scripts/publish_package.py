#!/usr/bin/env python3
"""把本地技能 / 插件 / 连接器目录（或 zip）发布到 Pointer 官网控制面。

只依赖 Python 3 标准库。流程：本地校验 → 打包（目录会加 `<slug>/` 顶层目录）
→ multipart/form-data 上传到 `POST {base_url}/api/admin/market/publish`。

    python3 scripts/publish_package.py \
      --kind skill --path skills/pointer-manager --slug pointer-manager \
      --name "Pointer 管理助手"

不传 `--version` 时由服务端自动取下一个 patch 版本（新资源为 1.0.0）；
也可以显式传 `--version 1.2.0`。

发布插件（`--kind plugin`）时，脚本还会从包内 `pointer-plugin.toml` 读 `[plugin].id`，
发布成功后 `PUT /api/admin/resources/{id}` 把 `pluginId` 写进资源 `payload`——
控制面下发插件目录时靠它定位安装目录，缺了会被拒绝。

发布连接器（`--kind connector`）时，未显式传 `--name` / `--description` 会从包内根目录
`connector.json` 自动回填（显式参数优先；缺失或非法时忽略，不阻断发布）。

先加 `--dry-run` 只校验并打印将要上传的字段与包大小，不发请求。
令牌默认读环境变量 `POINTER_ADMIN_TOKEN`（写在 `~/.pointer/.env`），
地址默认读 `POINTER_ADMIN_URL`；任何输出都不会打印令牌。
"""
from __future__ import annotations

import argparse
import io
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
import uuid
import zipfile
from pathlib import Path

MAX_ZIP_BYTES = 20 * 1024 * 1024
MAX_ENTRIES = 2_000
MAX_SKILL_ENTRY_BYTES = 5 * 1024 * 1024
MAX_PLUGIN_ENTRY_BYTES = 20 * 1024 * 1024
MANIFESTS = {
    "skill": ("SKILL.md",),
    "plugin": ("pointer-plugin.toml",),
    "connector": ("mcp.json", "cli.json"),
}
PUBLISH_PATH = "/api/admin/market/publish"
RESOURCES_PATH = "/api/admin/resources"
PLUGIN_MANIFEST = "pointer-plugin.toml"
CONNECTOR_META_FILE = "connector.json"
#: 本地运行产生的缓存目录，不打进包里。
SKIP_DIRS = {"__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".git"}
#: 包内头像规则（与控制面 `admin/src/versions.rs::avatar_candidate_rank` 一致）：
#: zip 根 `avatars/` 下第一层的图片，或根 `assets/avatar.png`。
AVATAR_DIR = "avatars"
AVATAR_FALLBACK = "assets/avatar.png"
AVATAR_EXTS = {"png", "jpg", "jpeg", "webp", "svg"}


class PublishError(ValueError):
    """本地校验或上传失败；消息可直接给用户看。"""


def manifest_names(kind: str) -> tuple[str, ...]:
    if kind not in MANIFESTS:
        raise PublishError(f"kind 只能是 skill、plugin 或 connector，收到 {kind!r}")
    return MANIFESTS[kind]


def manifest_label(kind: str) -> str:
    return " 或 ".join(manifest_names(kind))


def max_entry_bytes(kind: str) -> int:
    if kind in ("plugin", "connector"):
        return MAX_PLUGIN_ENTRY_BYTES
    return MAX_SKILL_ENTRY_BYTES


def validate_slug(raw: str) -> str:
    slug = (raw or "").strip()
    if not slug:
        raise PublishError("slug 不能为空")
    if "/" in slug or "\\" in slug or slug in (".", "..") or ".." in slug:
        raise PublishError(f"slug 不合法：{raw!r}")
    return slug


def validate_version(raw: str) -> str:
    version = (raw or "").strip()
    if not version:
        raise PublishError("版本号不能为空")
    if len(version) > 32:
        raise PublishError("版本号过长（最多 32 字符）")
    if any(c.isspace() or c in "/\\?#" for c in version):
        raise PublishError("版本号不能包含空白或 / \\ ? #")
    return version


def _check_zip_bytes(kind: str, data: bytes) -> int:
    """按服务端口径校验 zip 字节，返回文件条目数。"""
    manifests = manifest_names(kind)
    max_entry = max_entry_bytes(kind)

    if not data:
        raise PublishError("zip 为空")
    if len(data) > MAX_ZIP_BYTES:
        raise PublishError(f"zip 超过 {MAX_ZIP_BYTES // 1024 // 1024} MiB 上限")

    try:
        archive = zipfile.ZipFile(io.BytesIO(data))
    except zipfile.BadZipFile as exc:
        raise PublishError(f"不是合法的 zip：{exc}") from exc

    with archive:
        files = [info for info in archive.infolist() if not info.is_dir()]
        if len(files) > MAX_ENTRIES:
            raise PublishError(f"条目数超过 {MAX_ENTRIES} 上限")
        if not files:
            raise PublishError("zip 里没有文件")

        has_manifest = False
        for info in files:
            name = info.filename.replace("\\", "/")
            while name.startswith("./"):
                name = name[2:]
            if name.startswith("/") or any(part == ".." for part in name.split("/")):
                raise PublishError(f"zip 内含非法路径：{info.filename}")
            if info.file_size > max_entry:
                raise PublishError(
                    f"条目 {info.filename} 超过 {max_entry // 1024 // 1024} MiB 上限"
                )
            if kind == "connector":
                # 服务端要求连接器清单直接位于 zip 根目录。
                if name in manifests:
                    has_manifest = True
            elif name.rsplit("/", 1)[-1] in manifests:
                has_manifest = True

    if not has_manifest:
        raise PublishError(f"包内必须包含 {manifest_label(kind)}")
    return len(files)


def pack_directory(kind: str, directory: Path, slug: str) -> tuple[bytes, int]:
    """把目录打成 zip；技能/插件顶层加 `<slug>/`，连接器保持根目录结构。"""
    manifests = manifest_names(kind)
    max_entry = max_entry_bytes(kind)

    if not directory.is_dir():
        raise PublishError(f"目录不存在：{directory}")
    if not any((directory / name).is_file() for name in manifests):
        raise PublishError(
            f"{kind} 目录根必须包含 {manifest_label(kind)}：{directory}"
        )

    # 跳过本地运行产生的缓存垃圾，包保持干净。
    files = sorted(
        p
        for p in directory.rglob("*")
        if p.is_file()
        and not (SKIP_DIRS & set(p.parts))
        and p.name != ".DS_Store"
        and p.suffix != ".pyc"
    )
    if not files:
        raise PublishError("目录里没有文件")
    if len(files) > MAX_ENTRIES:
        raise PublishError(f"条目数超过 {MAX_ENTRIES} 上限")

    for path in files:
        size = path.stat().st_size
        if size > max_entry:
            raise PublishError(
                f"条目 {path.relative_to(directory)} 超过 {max_entry // 1024 // 1024} MiB 上限"
            )

    prefix = "" if kind == "connector" else f"{slug}/"
    # 技能/插件整体包在 `<slug>/` 下，控制面只认 zip 根的头像；把包内头像按同规则
    # 额外放一份到根（`avatars/<file>` / `assets/avatar.png`），原结构不动。
    root_avatars = (
        [] if kind == "connector" else _root_avatar_relpaths(directory, files)
    )
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
        for path in files:
            rel = path.relative_to(directory).as_posix()
            archive.write(path, arcname=f"{prefix}{rel}")
        for rel in root_avatars:
            archive.write(directory / rel, arcname=rel)
    return buffer.getvalue(), len(files) + len(root_avatars)


def _root_avatar_relpaths(directory: Path, files: list[Path]) -> list[str]:
    """包内头像在 zip 根要额外落一份的相对路径（控制面 `inspect_zip` 口径）。"""
    rels: list[str] = []
    for path in files:
        rel = path.relative_to(directory).as_posix()
        if rel == AVATAR_FALLBACK:
            rels.append(rel)
            continue
        parts = rel.split("/")
        if len(parts) != 2 or parts[0] != AVATAR_DIR:
            continue
        name = parts[1]
        if "." not in name:
            continue
        if name.rsplit(".", 1)[-1].lower() in AVATAR_EXTS:
            rels.append(rel)
    return rels


def _flatten_connector_zip(data: bytes) -> bytes:
    """连接器 zip 只有单个顶层目录时去掉该层，保证 mcp.json/cli.json 在根目录。"""
    try:
        archive = zipfile.ZipFile(io.BytesIO(data))
    except zipfile.BadZipFile:
        return data
    with archive:
        files = [info for info in archive.infolist() if not info.is_dir()]
        names = [info.filename.replace("\\", "/") for info in files]
        if any(name in MANIFESTS["connector"] for name in names):
            return data
        tops = {name.split("/", 1)[0] for name in names if "/" in name}
        if len(tops) != 1:
            return data
        top = next(iter(tops))
        if any(not name.startswith(top + "/") for name in names):
            return data
        if not any(
            name == f"{top}/{manifest}"
            for name in names
            for manifest in MANIFESTS["connector"]
        ):
            return data
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as out:
            for info, name in zip(files, names):
                stripped = name[len(top) + 1 :]
                out.writestr(stripped, archive.read(info))
        return buffer.getvalue()


def read_zip_package(kind: str, zip_path: Path) -> tuple[bytes, int]:
    if not zip_path.is_file():
        raise PublishError(f"文件不存在：{zip_path}")
    data = zip_path.read_bytes()
    if kind == "connector":
        data = _flatten_connector_zip(data)
    entries = _check_zip_bytes(kind, data)
    return data, entries


def pack_package(kind: str, source: Path, slug: str) -> tuple[bytes, int]:
    """返回 (zip 字节, 文件条目数)。source 可以是目录或 .zip。"""
    if source.is_dir():
        data, entries = pack_directory(kind, source, slug)
        # 目录打包后也要按 zip 口径再验一遍（大小上限等）。
        _check_zip_bytes(kind, data)
        return data, entries
    if source.is_file() and source.suffix.lower() == ".zip":
        return read_zip_package(kind, source)
    raise PublishError("--path 必须是目录或 .zip 文件")


def parse_plugin_id(text: str) -> str:
    """从 `pointer-plugin.toml` 文本读 `[plugin].id`（宽松解析，不引入 toml 库）。

    只认 `[plugin]` 段里的 `id`；为了让精简清单也能用，退而求其次接受顶层
    `id = ...`。都没有就返回空串，由调用方报错。
    """
    section = ""
    top_level_id = ""
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            section = line.strip("[]").strip()
            continue
        if section not in ("", "plugin"):
            continue
        match = re.match(r"^id\s*=\s*(.*)$", line)
        if not match:
            continue
        raw = match.group(1).strip()
        if raw[:1] in ("'", '"'):
            quote = raw[0]
            end = raw.find(quote, 1)
            value = raw[1:end] if end > 0 else raw[1:]
        else:
            value = raw.split("#", 1)[0]
        value = value.strip()
        if not value:
            continue
        if section == "plugin":
            return value
        top_level_id = top_level_id or value
    return top_level_id


def parse_connector_meta(raw: str | bytes) -> tuple[str, str]:
    """从 `connector.json` 文本读 (name, description)；缺失/非法返回空串。

    与 Rust 端 `ConnectorMeta` 口径一致：必须是 JSON 对象，字段缺省视为空，
    出现非字符串值则整份元数据视为无效。
    """
    if isinstance(raw, bytes):
        raw = raw.decode("utf-8", "replace")
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        return "", ""
    if not isinstance(parsed, dict):
        return "", ""
    values: dict[str, str] = {}
    for key in ("name", "description"):
        value = parsed.get(key, "")
        if not isinstance(value, str):
            return "", ""
        values[key] = value.strip()
    return values["name"], values["description"]


def connector_meta_from_zip(data: bytes) -> tuple[str, str]:
    """从打包后的连接器 zip 根目录读 `connector.json` 的 (name, description)。"""
    try:
        archive = zipfile.ZipFile(io.BytesIO(data))
    except zipfile.BadZipFile:
        return "", ""
    with archive:
        try:
            info = archive.getinfo(CONNECTOR_META_FILE)
        except KeyError:
            return "", ""
        if info.is_dir() or info.file_size > MAX_SKILL_ENTRY_BYTES:
            return "", ""
        try:
            raw = archive.read(info)
        except (KeyError, zipfile.BadZipFile, RuntimeError, OSError):
            return "", ""
    return parse_connector_meta(raw)


def read_plugin_id(source: Path) -> str:
    """从插件目录或 zip 里读 `pointer-plugin.toml` 的 `[plugin].id`。"""
    if source.is_dir():
        manifest = source / PLUGIN_MANIFEST
        if not manifest.is_file():
            raise PublishError(f"插件目录根必须包含 {PLUGIN_MANIFEST}：{source}")
        return parse_plugin_id(manifest.read_text(encoding="utf-8", errors="replace"))
    try:
        archive = zipfile.ZipFile(source)
    except zipfile.BadZipFile as exc:
        raise PublishError(f"不是合法的 zip：{exc}") from exc
    with archive:
        names = sorted(
            (
                name
                for name in archive.namelist()
                if name.rsplit("/", 1)[-1] == PLUGIN_MANIFEST
            ),
            key=lambda name: (name.count("/"), name),
        )
        for name in names:
            text = archive.read(name).decode("utf-8", "replace")
            plugin_id = parse_plugin_id(text)
            if plugin_id:
                return plugin_id
    return ""


def plugin_id_for_source(kind: str, source: Path) -> str:
    """插件发布前取 `[plugin].id`；非插件返回空串，插件缺 id 直接报错。"""
    if kind != "plugin":
        return ""
    plugin_id = read_plugin_id(source).strip()
    if not plugin_id:
        raise PublishError(
            f"插件清单 {PLUGIN_MANIFEST} 缺少 [plugin].id，无法写入资源 payload.pluginId"
        )
    return plugin_id


def build_fields(
    kind: str,
    slug: str,
    version: str | None = None,
    *,
    name: str | None = None,
    description: str | None = None,
    activation: str | None = None,
    library: str | None = None,
    visibility: str | None = None,
) -> dict[str, str]:
    fields: dict[str, str] = {"kind": kind, "slug": slug}
    # 不传版本号时不带 version 字段，交给服务端按现有版本自动 +1 patch。
    if version:
        fields["version"] = version
    if name:
        fields["name"] = name
    if description:
        fields["description"] = description
    if activation:
        fields["activation"] = activation
    if library:
        fields["library"] = library
    if visibility:
        fields["visibility"] = visibility
    return fields


def build_multipart(
    fields: dict[str, str],
    file_field: str,
    filename: str,
    data: bytes,
    *,
    boundary: str | None = None,
) -> tuple[str, bytes]:
    """手写 multipart/form-data；不引入第三方库，二进制原样拼进去。"""
    boundary = boundary or f"----pointer{uuid.uuid4().hex}"
    parts: list[bytes] = []

    for key, value in fields.items():
        parts.append(f"--{boundary}\r\n".encode("utf-8"))
        parts.append(
            f'Content-Disposition: form-data; name="{key}"\r\n\r\n'.encode("utf-8")
        )
        parts.append(str(value).encode("utf-8"))
        parts.append(b"\r\n")

    safe_name = filename.replace('"', "_").replace("\r", "").replace("\n", "")
    parts.append(f"--{boundary}\r\n".encode("utf-8"))
    parts.append(
        (
            f'Content-Disposition: form-data; name="{file_field}"; '
            f'filename="{safe_name}"\r\n'
        ).encode("utf-8")
    )
    parts.append(b"Content-Type: application/zip\r\n\r\n")
    parts.append(data)
    parts.append(b"\r\n")
    parts.append(f"--{boundary}--\r\n".encode("utf-8"))

    content_type = f"multipart/form-data; boundary={boundary}"
    return content_type, b"".join(parts)


def _server_message(status: int, raw: str, action: str = "发布") -> str:
    message = ""
    try:
        parsed = json.loads(raw)
        if isinstance(parsed, dict):
            message = str(parsed.get("message") or parsed.get("error") or "")
    except json.JSONDecodeError:
        pass
    if not message:
        message = raw.strip()[:500] or f"HTTP {status}"
    return f"{action}失败（HTTP {status}）：{message}"


def publish(base_url: str, token: str, content_type: str, body: bytes) -> dict:
    url = base_url.rstrip("/") + PUBLISH_PATH
    request = urllib.request.Request(
        url,
        data=body,
        method="POST",
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": content_type,
            "Accept": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            raw = response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", "replace")
        raise PublishError(_server_message(exc.code, raw)) from exc
    except urllib.error.URLError as exc:
        raise PublishError(f"无法连接 {url}：{exc.reason}") from exc

    if not raw.strip():
        return {}
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        return {"raw": raw}
    return parsed if isinstance(parsed, dict) else {"data": parsed}


def update_resource_payload(
    base_url: str, token: str, resource_id: str, payload: dict
) -> dict:
    """`PUT /api/admin/resources/{id}` 写资源 payload（插件补 pluginId 用）。"""
    quoted = urllib.parse.quote(resource_id, safe="")
    url = f"{base_url.rstrip('/')}{RESOURCES_PATH}/{quoted}"
    body = json.dumps({"payload": payload}, ensure_ascii=False).encode("utf-8")
    request = urllib.request.Request(
        url,
        data=body,
        method="PUT",
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
            "Accept": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            raw = response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as exc:
        raw = exc.read().decode("utf-8", "replace")
        raise PublishError(_server_message(exc.code, raw, "更新插件 payload")) from exc
    except urllib.error.URLError as exc:
        raise PublishError(f"无法连接 {url}：{exc.reason}") from exc

    if not raw.strip():
        return {}
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        return {"raw": raw}
    return parsed if isinstance(parsed, dict) else {"data": parsed}


def summarize(data: dict) -> dict:
    """成功响应只保留发布摘要字段，避免把整段原始体打到终端。"""
    if "ok" in data or "resource" in data:
        return {
            "ok": data.get("ok"),
            "created": data.get("created"),
            "resource": data.get("resource"),
            "version": data.get("version"),
        }
    return data


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="发布技能 / 插件 / 连接器到 Pointer 官网控制面（POST /api/admin/market/publish）"
    )
    parser.add_argument("--kind", required=True, choices=["skill", "plugin", "connector"])
    parser.add_argument("--path", required=True, help="技能 / 插件 / 连接器目录，或已打好的 zip")
    parser.add_argument("--slug", required=True, help="资源标识（同 slug 再次发布即更新）")
    parser.add_argument(
        "--version",
        help="版本号；不传则由服务端自动取下一个 patch 版本（新资源 1.0.0）",
    )
    parser.add_argument("--name", help="显示名（缺省用 slug）")
    parser.add_argument("--description", help="描述")
    parser.add_argument("--activation", choices=["optional", "default_on"])
    parser.add_argument("--library", choices=["org", "user"], help="仅技能：落盘库（默认 user）")
    parser.add_argument("--visibility", choices=["all", "none", "keep"])
    parser.add_argument(
        "--base-url",
        default=os.environ.get("POINTER_ADMIN_URL", ""),
        help="控制面地址，默认读 POINTER_ADMIN_URL",
    )
    parser.add_argument(
        "--token",
        default=os.environ.get("POINTER_ADMIN_TOKEN", ""),
        help="API 令牌，默认读 POINTER_ADMIN_TOKEN",
    )
    parser.add_argument(
        "--dry-run", action="store_true", help="只校验并打印字段与包大小，不发请求"
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        kind = args.kind
        slug = validate_slug(args.slug)
        version = (
            validate_version(args.version) if (args.version or "").strip() else None
        )
        if args.library and kind != "skill":
            raise PublishError("只有技能支持 --library")

        source = Path(args.path)
        data, entries = pack_package(kind, source, slug)
        name = args.name
        description = args.description
        # 连接器包内已有 connector.json（含 name/description）：显式参数缺省时回填。
        if kind == "connector" and (not name or not description):
            meta_name, meta_desc = connector_meta_from_zip(data)
            if not name and meta_name:
                name = meta_name
            if not description and meta_desc:
                description = meta_desc
        fields = build_fields(
            kind,
            slug,
            version,
            name=name,
            description=description,
            activation=args.activation,
            library=args.library,
            visibility=args.visibility,
        )
        # 插件必须把清单里的 [plugin].id 写进资源 payload.pluginId，
        # 控制面下发目录时靠它定安装目录；缺失在发布前就拦下。
        plugin_id = plugin_id_for_source(kind, source)

        if args.dry_run:
            report = {
                "dryRun": True,
                "fields": fields,
                "package": {
                    "source": str(source),
                    "filename": f"{slug}.zip",
                    "bytes": len(data),
                    "entries": entries,
                },
            }
            if plugin_id:
                report["pluginId"] = plugin_id
            if version is None:
                # 版本号由服务端自动递增（新资源 1.0.0，已有资源 patch +1）。
                report["version"] = "auto"
            print(json.dumps(report, ensure_ascii=False, indent=2))
            return 0

        base_url = (args.base_url or "").strip()
        token = (args.token or "").strip()
        if not base_url:
            raise PublishError("缺少 --base-url 或环境变量 POINTER_ADMIN_URL")
        if not token:
            raise PublishError("缺少 --token 或环境变量 POINTER_ADMIN_TOKEN")

        content_type, body = build_multipart(fields, "package", f"{slug}.zip", data)
        result = publish(base_url, token, content_type, body)

        summary = summarize(result)
        if plugin_id:
            resource = result.get("resource") if isinstance(result, dict) else None
            resource_id = ""
            if isinstance(resource, dict):
                resource_id = str(resource.get("id") or "").strip()
            if not resource_id:
                raise PublishError(
                    "发布响应缺少 resource.id，无法写入插件资源 payload.pluginId"
                )
            existing = resource.get("payload") if isinstance(resource, dict) else None
            payload = dict(existing) if isinstance(existing, dict) else {}
            payload["pluginId"] = plugin_id
            updated = update_resource_payload(base_url, token, resource_id, payload)
            applied = updated.get("payload")
            if isinstance(applied, dict) and applied.get("pluginId") != plugin_id:
                raise PublishError(
                    f"资源 payload.pluginId 未生效（期望 {plugin_id}，服务端返回 {applied.get('pluginId')!r}）"
                )
            summary = {**summary, "pluginId": plugin_id}

        print(json.dumps(summary, ensure_ascii=False, indent=2))
        return 0
    except PublishError as exc:
        print(f"错误：{exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"错误：{exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
