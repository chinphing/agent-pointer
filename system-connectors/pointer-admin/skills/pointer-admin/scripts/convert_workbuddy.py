#!/usr/bin/env python3
"""把 WorkBuddy 专家包（`.codebuddy-plugin/plugin.json`）或连接器包（`mcp.json` /
`cli.json`）转换成 Pointer 原生资源。

用法：

    # 单个专家包
    python3 scripts/convert_workbuddy.py --source <专家包目录> --out <输出根目录> [--slug <slug>]

    # 批量：source-root 下每个含 .codebuddy-plugin/plugin.json 的子目录都转
    python3 scripts/convert_workbuddy.py --all --source-root <专家包父目录> \
      --out <输出根目录> --report <报告.json>

    # 单个连接器包（图标在 source.parent()/icons/<id>.<ext> 或再上一级 icons/）
    python3 scripts/convert_workbuddy.py --connectors --source <连接器目录> --out <输出根目录>

    # 批量连接器：source-root 可以是 connectors-marketplace 根目录或 connectors 目录
    python3 scripts/convert_workbuddy.py --connectors --all --source-root <connectors-marketplace> \
      --out <输出根目录> --report <报告.json>

每个专家包输出到 `<out>/workbuddy.<slug>/`：

- `pointer-plugin.toml`（`[plugin] id = "workbuddy.<slug>"`，按实际内容写 `[skills]` /
  `[agents]`（含 `lead`） / `[rules]` / `[hooks]` / `[[mcp_servers.server]]` / `[metadata]`）
- `skills/<dir>/SKILL.md`（frontmatter 规范化为 Pointer 口径，`allowed-tools` 工具名映射）
- `agents/<id>/AGENT.md`（`role = "worker"`、`baseAgent = "general"`，`skills` 映射到
  `defaultSkillIds`；agent 未声明技能时回落到 `plugin.json.skills` / 包内全部技能）
- `hooks/hooks.json`（复杂命令包一层 `hooks/hook_*.sh`）
- `settings.json`（`{"agent": "<lead>"}`，Pointer 读取口径）
- 其余文件原样拷贝（`.mcp.json` 会转成 `[[mcp_servers.server]]`）

Lead / 头像 / 展示名规则：

- `expertType = "team"`：lead 取 `teamInfo.leadAgent`（缺省 `agentName`），保留 lead +
  `teamInfo.memberAgents` / `agents` 列表中的成员；`expertType = "agent"`：只转
  `agentName` 指向的那个 agent（同目录本地化副本跳过并记进报告的 `skipped_agents`）。
- 头像取 `plugin.json.avatar` 声明的文件，另存为 `avatars/000-avatar.<ext>` 保证
  Pointer 字典序取首张时命中；agent 头像优先 `members[].avatar`，否则用插件头像。
- 专家卡片展示名与 WorkBuddy 一致，优先 `profession.zh/en`（职业名，如「独立创业教练」）；
  `profession` 缺失或与 `displayName` 写反时，用本机 WorkBuddy 元数据补齐，再回退
  `displayName.zh/en` → agent 标题（括号内职业名或中文 H1）→ `name`。
- agent 展示名（人格名）优先本机 WorkBuddy 元数据 `name`（如「创迪」），否则
  `displayName`；再依次回退 agent `displayName` → `members[].name` → 插件名 → `name`。

每个连接器包（`--connectors`）输出到 `<out>/<id>/`：

- 连接器目录整体原样拷贝（`mcp.json` / `cli.json` / `skills/` 等）
- 包内没有头像时，把 `icons/<id>.<ext>`（png/jpg/jpeg/webp/svg）复制到
  `avatars/<id>.<ext>`；找不到图标不报错
- 同级 `.codebuddy-connector/connectors.json` 有该连接器条目时写 `connector.json`
  （`id` / `name` / `description` / `version` / `authMode`），保留 WorkBuddy 中文名

只依赖标准库；装了 PyYAML 就用它解析 frontmatter，否则用内置的宽松解析器兜底。
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
import sys
from functools import lru_cache
from pathlib import Path
from typing import Any, Callable

try:
    import yaml  # type: ignore
except Exception:  # pragma: no cover
    yaml = None

FRONT_RE = re.compile(r"^---\r?\n(.*?)\r?\n---\r?\n?", re.S)
SLUG_RE = re.compile(r"[^a-z0-9-]+")
COPY_IGNORE = shutil.ignore_patterns(".DS_Store", "Thumbs.db")


def slugify(value: str, fallback: str = "expert") -> str:
    s = SLUG_RE.sub("-", value.strip().lower()).strip("-")
    s = re.sub(r"-{2,}", "-", s)
    if s:
        return s
    fb = SLUG_RE.sub("-", fallback.strip().lower()).strip("-")
    return re.sub(r"-{2,}", "-", fb) or "expert"


def split_frontmatter(text: str) -> tuple[str | None, str]:
    if not text.startswith("---"):
        return None, text
    m = FRONT_RE.match(text)
    if not m:
        return None, text
    return m.group(1), text[m.end() :]


def localized(value: Any) -> str:
    """把 WorkBuddy 的 `{zh, en}` 或普通字符串统一成展示文本（优先中文）。"""
    if value is None:
        return ""
    if isinstance(value, dict):
        for key in ("zh", "en"):
            item = value.get(key)
            if isinstance(item, str) and item.strip():
                return item.strip()
        return ""
    return str(value).strip()


def has_cjk(value: str) -> bool:
    return bool(re.search(r"[\u3400-\u9fff]", value or ""))


@lru_cache(maxsize=1)
def workbuddy_expert_meta_index() -> dict[str, dict[str, Any]]:
    """读取本机 WorkBuddy 专家元数据（存在时），按 plugin/agent 名索引。

    WorkBuddy 的专家中心元数据（storage/*/global/expert.json 与
    app/cache/experts/manifest.json）里有比安装包 `plugin.json` 更完整的
    `profession` / `name`。包内缺失或字段写反时用它补齐；找不到文件时
    返回空表，转换仍可离线完成。
    """
    index: dict[str, dict[str, Any]] = {}
    home = Path.home() / ".workbuddy"

    def add(entry: dict[str, Any]) -> None:
        if not isinstance(entry, dict):
            return
        for key in (entry.get("pluginName"), entry.get("plugin"), entry.get("agentName")):
            if isinstance(key, str) and key.strip():
                existing = index.setdefault(key.strip(), {})
                for field, value in entry.items():
                    if value and not existing.get(field):
                        existing[field] = value

    # 最近使用记录来自服务端，通常比本地 manifest 新，先放。
    storage = home / "storage"
    if storage.is_dir():
        for path in sorted(storage.glob("*/global/expert.json")):
            try:
                data = json.loads(path.read_text(encoding="utf-8"))
            except Exception:
                continue
            for entry in data.get("recents") or []:
                add(entry)

    manifest_path = home / "app" / "cache" / "experts" / "manifest.json"
    if manifest_path.is_file():
        try:
            data = json.loads(manifest_path.read_text(encoding="utf-8"))
        except Exception:
            data = {}
        for entry in data.get("experts") or []:
            add(entry)
    return index


def workbuddy_meta_for(plugin_json: dict[str, Any]) -> dict[str, Any]:
    index = workbuddy_expert_meta_index()
    for key in (plugin_json.get("name"), plugin_json.get("agentName")):
        if isinstance(key, str) and key in index:
            return index[key]
    return {}


def derive_title_from_agents(source: Path, lead_id: str | None) -> str:
    """从 agent markdown 标题兜底取专家职业名。

    旧版专家包没有 `profession` / `displayName`：
    `# 记账账（财务会计专家）` 取括号里的职业名；没有括号时取中文 H1
    （如本地化副本的 `# 腾讯安全专家`）。
    """
    agents_dir = source / "agents"
    if not agents_dir.is_dir():
        return ""
    files = sorted(
        agents_dir.glob("*.md"),
        key=lambda p: (0 if lead_id and p.stem == lead_id else 1, p.name),
    )
    for path in files:
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except Exception:
            continue
        h1 = ""
        for line in text.splitlines():
            if line.startswith("# "):
                h1 = line[2:].strip()
                break
        if not h1:
            continue
        m = re.match(r"^.+?[（(]([^（）()]+)[）)]\s*$", h1)
        if m and has_cjk(m.group(1)):
            return m.group(1).strip()
        if has_cjk(h1) and len(h1) <= 40:
            return h1
    return ""


def resolve_expert_identity(
    plugin_json: dict[str, Any], source: Path, lead_id: str | None
) -> tuple[str, str]:
    """返回 (专家展示名, 来源)。

    与 WorkBuddy 专家卡片一致：优先 `profession`（职业名，如「独立创业教练」），
    而不是 `displayName`（人格名，如「创迪」）。包内字段缺失或写反时用本机
    WorkBuddy 元数据补齐，最后才从 agent 标题兜底。
    """
    profession = localized(plugin_json.get("profession"))
    display = localized(plugin_json.get("displayName"))
    # profession 是纯英文而 displayName 是中文，说明两个字段写反了
    # （如 well-arch-expert: profession=ArchQ / displayName=卓越架构专家）。
    if profession and (has_cjk(profession) or not has_cjk(display)):
        return profession, "profession"

    meta = workbuddy_meta_for(plugin_json)
    meta_profession = localized(meta.get("profession")) or localized(
        meta.get("assistantProfession")
    )
    if meta_profession:
        return meta_profession, "workbuddy-catalog"
    if display:
        return display, "displayName"
    derived = derive_title_from_agents(source, lead_id)
    if derived:
        return derived, "agent-title"
    return str(plugin_json.get("name") or "expert"), "name"


def path_basename(value: Any) -> str:
    text = str(value or "").strip().replace("\\", "/").rstrip("/")
    return text.rsplit("/", 1)[-1] if text else ""


def relative_asset(path: str, out_dir: Path) -> str | None:
    """校验源包里声明的相对资源路径（如 `avatars/team.png`）确实存在。"""
    rel = path.strip()
    if rel.startswith("./"):
        rel = rel[2:]
    if not rel:
        return None
    cand = (out_dir / rel).resolve()
    try:
        cand.relative_to(out_dir.resolve())
    except ValueError:
        return None
    if not cand.is_file():
        return None
    return cand.relative_to(out_dir.resolve()).as_posix()


def _unquote_scalar(raw: str) -> Any:
    raw = raw.strip()
    if not raw:
        return ""
    if raw[0] in "\"'" and raw[-1:] == raw[0] and len(raw) >= 2:
        body = raw[1:-1]
        try:
            return json.loads(raw) if raw[0] == '"' else body.replace("''", "'")
        except Exception:
            return body.replace('\\"', '"')
    low = raw.lower()
    if low in ("true", "false"):
        return low == "true"
    if low in ("null", "~"):
        return None
    if re.fullmatch(r"-?\d+", raw):
        try:
            return int(raw)
        except Exception:
            pass
    return raw


def _parse_block(lines: list[str]) -> Any:
    items = [ln.strip() for ln in lines if ln.strip() and not ln.strip().startswith("#")]
    if not items:
        return ""
    if all(x.startswith("- ") or x == "-" for x in items):
        return [_unquote_scalar(x[1:].strip()) for x in items]
    if all(":" in x for x in items):
        out: dict[str, Any] = {}
        for x in items:
            k, v = x.split(":", 1)
            out[k.strip()] = _unquote_scalar(v)
        return out
    return " ".join(_unquote_scalar(x) for x in items)


def parse_frontmatter_lenient(raw: str | None) -> dict[str, Any]:
    if not raw:
        return {}
    if yaml is not None:
        try:
            data = yaml.safe_load(raw)
            if isinstance(data, dict):
                return data
        except Exception:
            pass
    out: dict[str, Any] = {}
    current_key: str | None = None
    block: list[str] = []

    def flush() -> None:
        nonlocal current_key, block
        if current_key is not None:
            out[current_key] = _parse_block(block)
        current_key = None
        block = []

    for line in raw.replace("\r\n", "\n").split("\n"):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if not line[0].isspace():
            if ":" not in line:
                continue
            flush()
            key, val = line.split(":", 1)
            key = key.strip()
            val = val.strip()
            if val:
                out[key] = _unquote_scalar(val)
            else:
                current_key = key
                block = []
        else:
            if current_key is not None:
                block.append(line)
    flush()
    return out


def yaml_value(value: Any) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return str(value)
    return json.dumps(str(value), ensure_ascii=False)


def emit_yaml(mapping: dict[str, Any], indent: int = 0) -> str:
    lines: list[str] = []
    pad = " " * indent
    for key, value in mapping.items():
        if value is None:
            continue
        if isinstance(value, dict):
            if not value:
                continue
            lines.append(f"{pad}{key}:")
            lines.append(emit_yaml(value, indent + 2).rstrip("\n"))
        elif isinstance(value, list):
            if not value:
                lines.append(f"{pad}{key}: []")
                continue
            lines.append(f"{pad}{key}:")
            for item in value:
                if isinstance(item, dict):
                    lines.append(f"{pad}  -")
                    lines.append(emit_yaml(item, indent + 4).rstrip("\n"))
                else:
                    lines.append(f"{pad}  - {yaml_value(item)}")
        else:
            lines.append(f"{pad}{key}: {yaml_value(value)}")
    return "\n".join(lines) + ("\n" if lines else "")


def truncate(text: str, limit: int = 1024) -> str:
    text = " ".join(str(text).split())
    if len(text) <= limit:
        return text
    return text[: limit - 3].rstrip() + "..."


def first_paragraph(body: str) -> str:
    for line in body.splitlines():
        line = line.strip()
        if line and not line.startswith("#") and not line.startswith("<!--"):
            return line.lstrip("-* ").strip()
    return ""


TOOL_MAP = {
    "Read": "file_read",
    "Write": "file_write",
    "Edit": "file_edit",
    "Glob": "file_glob",
    "Grep": "file_grep",
    "Bash": "terminal",
    "WebSearch": "web_search",
    "WebFetch": "web_fetch",
    "Agent": "run_subagent",
    "Task": "run_subagent",
    "Skill": "skill_read",
    "ImageGen": "image_generate",
    "VideoGen": "video_generate",
    "AskUserQuestion": "ask_user",
}


def map_tool_name(name: str) -> str:
    name = name.strip()
    if not name:
        return name
    if name.startswith("mcp__"):
        return name
    m = re.match(r"^([A-Za-z][A-Za-z0-9_]*)\((.*)\)$", name)
    if m:
        base, inner = m.group(1), m.group(2)
        return f"{TOOL_MAP.get(base, base)}({inner})"
    return TOOL_MAP.get(name, name)


def normalize_allowed_tools(value: Any) -> list[str]:
    if value is None:
        return []
    if isinstance(value, str):
        raw = [x.strip() for x in value.split(",")]
    elif isinstance(value, list):
        raw = [str(x).strip() for x in value]
    else:
        raw = [str(value).strip()]
    out: list[str] = []
    for item in raw:
        if not item:
            continue
        mapped = map_tool_name(item)
        if mapped not in out:
            out.append(mapped)
    return out


def normalize_skill(skill_dir: Path, out_dir: Path, report: dict[str, Any]) -> str:
    src = skill_dir / "SKILL.md"
    text = src.read_text(encoding="utf-8", errors="replace")
    raw_fm, body = split_frontmatter(text)
    fm = parse_frontmatter_lenient(raw_fm)

    name = fm.get("name") or skill_dir.name
    name = str(name).strip().replace("/", "-").replace("\\", "-")
    description = localized(fm.get("description")) or localized(fm.get("summary")) or localized(fm.get("title"))
    if not description:
        description = first_paragraph(body)
    if not description:
        description = name
    description = truncate(str(description), 1024)

    out_fm: dict[str, Any] = {"name": name, "description": description}
    allowed = normalize_allowed_tools(fm.get("allowed-tools") or fm.get("allowed_tools"))
    if allowed:
        out_fm["allowed-tools"] = allowed
    for key in ("user-invocable", "disable-model-invocation", "license", "compatibility"):
        if key in fm and fm[key] is not None:
            out_fm[key] = fm[key]
    if fm.get("tags"):
        out_fm["tags"] = fm["tags"] if isinstance(fm["tags"], list) else [str(fm["tags"])]
    if fm.get("requires"):
        out_fm["requires"] = fm["requires"]
    if fm.get("primaryEnv"):
        out_fm["primaryEnv"] = fm["primaryEnv"]
    if fm.get("metadata"):
        out_fm["metadata"] = fm["metadata"]

    dst = out_dir / "skills" / skill_dir.name
    if dst.exists():
        shutil.rmtree(dst)
    shutil.copytree(skill_dir, dst, ignore=COPY_IGNORE)
    (dst / "SKILL.md").write_text(
        "---\n" + emit_yaml(out_fm) + "---\n" + body.lstrip("\r\n"),
        encoding="utf-8",
    )
    report["skills"].append(
        {
            "id": name,
            "dir": skill_dir.name,
            "description_len": len(description),
            "allowed_tools": len(allowed),
            "had_frontmatter": raw_fm is not None,
            "fallback_description": not bool(fm.get("description") or fm.get("summary") or fm.get("title")),
        }
    )
    return name


AVATAR_EXTS = ("png", "jpg", "jpeg", "webp", "svg")


def image_files(directory: Path) -> list[Path]:
    if not directory.is_dir():
        return []
    return sorted(
        p
        for p in directory.iterdir()
        if p.is_file() and p.suffix.lower().lstrip(".") in AVATAR_EXTS
    )


def resolve_plugin_avatar(plugin_json: dict[str, Any], out_dir: Path) -> str | None:
    """返回插件头像相对路径。

    Pointer 的插件头像取 `avatars/` 下字典序第一张图；源包 `plugin.json.avatar`
    声明了正确头像时，复制一份为 `avatars/000-avatar.<ext>` 保证排第一（保留原文件）。
    """
    declared = plugin_json.get("avatar")
    if isinstance(declared, str):
        rel = relative_asset(declared, out_dir)
        if rel:
            src = out_dir / rel
            avatars = out_dir / "avatars"
            avatars.mkdir(parents=True, exist_ok=True)
            target = avatars / f"000-avatar{src.suffix.lower()}"
            if src.resolve() != target.resolve():
                shutil.copy2(src, target)
            return target.relative_to(out_dir).as_posix()
    images = image_files(out_dir / "avatars")
    if images:
        return images[0].relative_to(out_dir).as_posix()
    return None


def normalize_agent(
    agent_file: Path,
    out_dir: Path,
    plugin_meta: dict[str, Any],
    skill_map: dict[str, str],
    report: dict[str, Any],
    *,
    plugin_avatar: str | None = None,
    fallback_name: str | None = None,
    fallback_skills: list[str] | None = None,
    member: dict[str, Any] | None = None,
) -> None:
    text = agent_file.read_text(encoding="utf-8", errors="replace")
    raw_fm, body = split_frontmatter(text)
    fm = parse_frontmatter_lenient(raw_fm)
    raw_name = str(fm.get("name") or agent_file.stem)
    agent_id = slugify(raw_name, agent_file.stem)

    display_name = localized(fm.get("displayName")) or localized(fm.get("display_name"))
    if not display_name and isinstance(member, dict):
        display_name = localized(member.get("name"))
    if not display_name:
        display_name = fallback_name or raw_name
    description = (
        localized(fm.get("description"))
        or localized(plugin_meta.get("displayDescription"))
        or localized(plugin_meta.get("description"))
        or display_name
    )

    skills_raw = fm.get("skills") or []
    if isinstance(skills_raw, str):
        skills_raw = [x.strip() for x in skills_raw.split(",") if x.strip()]
    skill_ids: list[str] = []
    for s in skills_raw:
        mapped = skill_map.get(str(s), str(s))
        if mapped not in skill_ids:
            skill_ids.append(mapped)
    skills_source = "agent"
    if not skill_ids and fallback_skills:
        skill_ids = list(fallback_skills)
        skills_source = "plugin"
    if not skill_ids:
        skills_source = "none"

    out_fm: dict[str, Any] = {
        "id": agent_id,
        "name": str(display_name),
        "description": truncate(str(description), 1024),
        "role": "worker",
        "baseAgent": "general",
    }
    if skill_ids:
        out_fm["defaultSkillIds"] = skill_ids
    avatar = None
    if isinstance(member, dict) and isinstance(member.get("avatar"), str):
        avatar = relative_asset(member["avatar"], out_dir)
    avatar = avatar or plugin_avatar
    out_fm["ui"] = {"userSelectable": True, "composerLabel": str(display_name)}
    if avatar:
        out_fm["ui"]["avatar"] = avatar

    dst = out_dir / "agents" / agent_id / "AGENT.md"
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_text("---\n" + emit_yaml(out_fm) + "---\n" + body.lstrip("\r\n"), encoding="utf-8")
    report["agents"].append(
        {
            "id": agent_id,
            "source": agent_file.name,
            "display_name": str(display_name),
            "skills": skill_ids,
            "skills_source": skills_source,
            "base_agent": "general",
            "avatar": avatar,
            "body_len": len(body.strip()),
        }
    )


def normalize_hooks(plugin_json: dict[str, Any], out_dir: Path, report: dict[str, Any]) -> bool:
    hooks_decl = plugin_json.get("hooks")
    if not isinstance(hooks_decl, dict) or not hooks_decl:
        return False
    supported = {"PreToolUse", "PostToolUse", "SessionStart", "SessionEnd", "PostUserLogin"}
    out: dict[str, list[dict[str, Any]]] = {}
    hooks_dir = out_dir / "hooks"
    idx = 0
    for event, entries in hooks_decl.items():
        if event not in supported:
            report["warnings"].append(f"hooks.{event} 未映射（Pointer 不支持）")
            continue
        if not isinstance(entries, list):
            continue
        converted: list[dict[str, Any]] = []
        for entry in entries:
            if not isinstance(entry, dict):
                continue
            matcher = entry.get("matcher") or "*"
            nested = entry.get("hooks")
            items = nested if isinstance(nested, list) else [entry]
            for item in items:
                if not isinstance(item, dict):
                    continue
                typ = item.get("type") or "command"
                command = str(item.get("command") or "").strip()
                if not command:
                    continue
                if typ != "command":
                    report["warnings"].append(f"hooks.{event} type={typ} 未映射")
                    continue
                timeout = item.get("timeout")
                timeout_ms = int(float(timeout) * 1000) if isinstance(timeout, (int, float)) else None
                # Pointer resolves hook command as a path relative to plugin root.
                # Wrap shell-style commands in a tiny script so args / sh stay intact.
                simple = (
                    not re.search(r"[\s\"'|&;<>]", command)
                    and command.startswith("${CODEBUDDY_PLUGIN_ROOT}/")
                )
                if simple:
                    cmd = command.replace("${CODEBUDDY_PLUGIN_ROOT}/", "", 1)
                else:
                    hooks_dir.mkdir(parents=True, exist_ok=True)
                    wrapper = hooks_dir / f"hook_{event}_{idx}.sh"
                    idx += 1
                    inner = command.replace("${CODEBUDDY_PLUGIN_ROOT}", '"$(cd "$(dirname "$0")/.." && pwd)"')
                    wrapper.write_text("#!/bin/sh\n" + inner + "\n", encoding="utf-8")
                    wrapper.chmod(0o755)
                    cmd = f"hooks/{wrapper.name}"
                item_out: dict[str, Any] = {"matcher": str(matcher), "command": cmd}
                if timeout_ms:
                    item_out["timeout_ms"] = timeout_ms
                converted.append(item_out)
        if converted:
            out[event] = converted
    if not out:
        return False
    hooks_dir.mkdir(parents=True, exist_ok=True)
    (hooks_dir / "hooks.json").write_text(
        json.dumps({"hooks": out}, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    report["hooks"] = sorted(out.keys())
    return True


def normalize_mcp(plugin_root: Path, out_dir: Path, report: dict[str, Any]) -> list[dict[str, Any]]:
    path = plugin_root / ".mcp.json"
    if not path.is_file():
        return []
    data = json.loads(path.read_text(encoding="utf-8"))
    servers = data.get("mcpServers") or data.get("mcp_servers") or {}
    out: list[dict[str, Any]] = []
    for name, cfg in servers.items():
        if not isinstance(cfg, dict):
            continue
        typ = str(cfg.get("type") or cfg.get("transport") or "").lower()
        url = cfg.get("url") or cfg.get("endpoint") or ""
        is_http = typ in ("http", "streamablehttp", "streamable-http", "sse") or bool(url)
        item: dict[str, Any] = {"name": name}
        if is_http:
            item["transport"] = "http"
            item["url"] = str(url)
            if cfg.get("headers"):
                item["headers"] = cfg["headers"]
            if cfg.get("timeout"):
                item["timeout_ms"] = int(cfg["timeout"])
        else:
            item["transport"] = "stdio"
            item["command"] = str(cfg.get("command") or "")
            if cfg.get("args"):
                item["args"] = [str(x) for x in cfg["args"]]
            if cfg.get("env"):
                item["env"] = {str(k): str(v) for k, v in cfg["env"].items()}
        if cfg.get("disabledTools"):
            item["disabled_tools"] = cfg["disabledTools"]
        if cfg.get("enabledTools"):
            item["enabled_tools"] = cfg["enabledTools"]
        out.append(item)
    report["mcp_servers"] = [x["name"] for x in out]
    return out


def toml_string(value: Any) -> str:
    return json.dumps(str(value), ensure_ascii=False)


def build_manifest(
    plugin_json: dict[str, Any],
    plugin_id: str,
    out_dir: Path,
    mcp_servers: list[dict[str, Any]],
    report: dict[str, Any],
    *,
    lead_id: str | None = None,
) -> str:
    source = Path(report.get("source") or ".")
    name, name_source = resolve_expert_identity(plugin_json, source, lead_id)
    report["name"] = name
    report["name_source"] = name_source
    desc = (
        localized(plugin_json.get("displayDescription"))
        or localized(plugin_json.get("description_zh"))
        or localized(plugin_json.get("description"))
        or ""
    )
    meta = workbuddy_meta_for(plugin_json)
    if not has_cjk(desc):
        meta_desc = localized(meta.get("description"))
        if has_cjk(meta_desc):
            desc = meta_desc
    author = plugin_json.get("author")
    if isinstance(author, dict):
        author = author.get("name") or author.get("zh") or author.get("en")
    license_value = plugin_json.get("license")
    if isinstance(license_value, dict):
        license_value = license_value.get("type") or license_value.get("name")

    lines = [
        "[plugin]",
        f"id = {toml_string(plugin_id)}",
        f"name = {toml_string(name)}",
        f"version = {toml_string(plugin_json.get('version') or '1.0.0')}",
        'api_version = "v1"',
    ]
    if desc:
        lines.append(f"description = {toml_string(truncate(str(desc), 1024))}")
    if author:
        lines.append(f"author = {toml_string(author)}")
    if license_value:
        lines.append(f"license = {toml_string(license_value)}")
    lines.append("")
    if (out_dir / "skills").is_dir() and any((out_dir / "skills").glob("*/SKILL.md")):
        lines += ["[skills]", 'path = "skills/"', ""]
    if (out_dir / "agents").is_dir() and any((out_dir / "agents").glob("*/AGENT.md")):
        lines += ["[agents]", 'path = "agents/"']
        if lead_id:
            lines.append(f"lead = {toml_string(lead_id)}")
        lines.append("")
    if (out_dir / "rules").is_dir() and any((out_dir / "rules").glob("*.md")):
        lines += ["[rules]", 'path = "rules/"', ""]
    if report.get("hooks"):
        lines += ["[hooks]", 'path = "hooks/hooks.json"', ""]
    for srv in mcp_servers:
        lines.append("[[mcp_servers.server]]")
        lines.append(f"name = {toml_string(srv['name'])}")
        lines.append(f"transport = {toml_string(srv['transport'])}")
        if srv.get("transport") == "http":
            lines.append(f"url = {toml_string(srv.get('url', ''))}")
            # Pointer manifest validation currently requires command even for http;
            # activation ignores it for http transport.
            lines.append(f"command = {toml_string('http')}")
            if srv.get("headers"):
                lines.append("headers = " + json.dumps(srv["headers"], ensure_ascii=False))
            if srv.get("timeout_ms"):
                lines.append(f"timeout_ms = {int(srv['timeout_ms'])}")
        else:
            lines.append(f"command = {toml_string(srv.get('command', ''))}")
            if srv.get("args"):
                lines.append("args = " + json.dumps(srv["args"], ensure_ascii=False))
            if srv.get("env"):
                lines.append("env = " + json.dumps(srv["env"], ensure_ascii=False))
        lines.append("")
    # Metadata: keep source fields that Pointer has no first-class slot for.
    meta: dict[str, Any] = {
        "source": "workbuddy-expert",
        "workbuddyName": plugin_json.get("name"),
        "categoryId": plugin_json.get("categoryId"),
        "tags": plugin_json.get("tags"),
        "defaultInitPrompt": plugin_json.get("defaultInitPrompt"),
        "quickPrompts": plugin_json.get("quickPrompts"),
        "expertType": plugin_json.get("expertType"),
        "agentName": plugin_json.get("agentName"),
        "teamInfo": plugin_json.get("teamInfo"),
    }
    if name_source == "name":
        report["warnings"].append("缺少 profession/displayName，插件名回退为 name")
    deps = plugin_json.get("dependencies")
    if deps:
        meta["dependencies"] = deps
        report["warnings"].append(f"dependencies 未映射到运行时: {json.dumps(deps, ensure_ascii=False)}")
    if plugin_json.get("connectors"):
        meta["connectors"] = plugin_json.get("connectors")
    meta = {k: v for k, v in meta.items() if v not in (None, "", [], {})}
    if meta:
        lines.append("[metadata]")
        for k, v in meta.items():
            if isinstance(v, (dict, list)):
                lines.append(f"{k} = {toml_string(json.dumps(v, ensure_ascii=False))}")
            elif isinstance(v, bool):
                lines.append(f"{k} = {'true' if v else 'false'}")
            elif isinstance(v, (int, float)):
                lines.append(f"{k} = {v}")
            else:
                lines.append(f"{k} = {toml_string(v)}")
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def convert_one(source: Path, out_root: Path, slug: str | None = None) -> dict[str, Any]:
    manifest_path = source / ".codebuddy-plugin" / "plugin.json"
    if not manifest_path.is_file():
        raise FileNotFoundError(f"缺少 .codebuddy-plugin/plugin.json: {source}")
    plugin_json = json.loads(manifest_path.read_text(encoding="utf-8"))
    base_slug = slug or slugify(source.name)
    plugin_id = f"workbuddy.{base_slug}"
    out_dir = out_root / plugin_id
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True)

    report: dict[str, Any] = {
        "source": str(source),
        "plugin_id": plugin_id,
        "out": str(out_dir),
        "lead": None,
        "avatar": None,
        "skipped_agents": [],
        "skills": [],
        "agents": [],
        "warnings": [],
        "hooks": [],
        "mcp_servers": [],
        "copied": [],
    }

    # Copy everything except manifest and the capability dirs we normalize.
    skip_top = {".codebuddy-plugin", ".downloaded_at", ".mcp.json", "agents", "skills", ".DS_Store"}
    for child in source.iterdir():
        if child.name in skip_top:
            continue
        dst = out_dir / child.name
        if child.is_dir():
            shutil.copytree(child, dst, ignore=COPY_IGNORE)
            report["copied"].append(child.name + "/")
        elif child.is_file():
            shutil.copy2(child, dst)
            report["copied"].append(child.name)

    skill_map: dict[str, str] = {}
    skills_root = source / "skills"
    if skills_root.is_dir():
        for skill_dir in sorted(x for x in skills_root.iterdir() if x.is_dir() and (x / "SKILL.md").is_file()):
            skill_id = normalize_skill(skill_dir, out_dir, report)
            skill_map[skill_dir.name] = skill_id
            skill_map[skill_id] = skill_id

    # 专家 agent 未写 `skills` 时：先用 plugin.json.skills（插件级技能清单），
    # 清单也缺失（部分包靠 skills/ 目录）则回落到本包全部已转换技能。
    all_skill_ids = [s["id"] for s in report["skills"]]
    plugin_skills_raw = plugin_json.get("skills")
    if isinstance(plugin_skills_raw, str):
        plugin_skills_raw = [plugin_skills_raw]
    fallback_skills: list[str] = []
    if isinstance(plugin_skills_raw, list):
        for item in plugin_skills_raw:
            mapped = skill_map.get(path_basename(item))
            if mapped and mapped not in fallback_skills:
                fallback_skills.append(mapped)
    if not fallback_skills:
        fallback_skills = list(all_skill_ids)

    # 识别 agents/*.md 与声明的 lead。WorkBuddy 单专家 expertType=agent 只认
    # agentName（同目录里可能还有本地化副本，如 TencentSecurityExpert_zh.md）；
    # 专家团 expertType=team 保留 lead + teamInfo.memberAgents / agents 列表。
    agents_root = source / "agents"
    agent_files = sorted(agents_root.glob("*.md")) if agents_root.is_dir() else []
    parsed_agents: list[tuple[Path, str]] = []
    for agent_file in agent_files:
        text = agent_file.read_text(encoding="utf-8", errors="replace")
        raw_fm, _ = split_frontmatter(text)
        fm = parse_frontmatter_lenient(raw_fm)
        raw_name = str(fm.get("name") or agent_file.stem)
        parsed_agents.append((agent_file, slugify(raw_name, agent_file.stem)))

    lead_raw = ""
    team = plugin_json.get("teamInfo")
    if isinstance(team, dict):
        lead_raw = localized(team.get("leadAgent"))
    if not lead_raw:
        lead_raw = localized(plugin_json.get("agentName"))
    if not lead_raw:
        for settings_name in ("settings.json", "setting.json"):
            path = source / settings_name
            if not path.is_file():
                continue
            try:
                data = json.loads(path.read_text(encoding="utf-8"))
            except Exception:
                continue
            if isinstance(data, dict) and isinstance(data.get("agent"), str):
                lead_raw = data["agent"].strip()
                if lead_raw:
                    break

    lead_id: str | None = None
    if lead_raw:
        wanted = slugify(lead_raw)
        for _, aid in parsed_agents:
            if aid == wanted or aid == lead_raw:
                lead_id = aid
                break
        if not lead_id:
            report["warnings"].append(f"声明的 lead `{lead_raw}` 不在 agents/*.md 中")

    expert_type = str(plugin_json.get("expertType") or "agent").strip().lower()
    selected = list(parsed_agents)
    skipped: list[str] = []
    if expert_type == "team":
        if lead_id:
            allowed_ids: set[str] = {lead_id}
            if isinstance(team, dict) and isinstance(team.get("memberAgents"), list):
                allowed_ids.update(
                    slugify(str(x)) for x in team["memberAgents"] if str(x).strip()
                )
            declared_agents = plugin_json.get("agents")
            if isinstance(declared_agents, list):
                for item in declared_agents:
                    base = path_basename(item)
                    if base.lower().endswith(".md"):
                        base = base[:-3]
                    if base:
                        allowed_ids.add(slugify(base))
            selected = [(f, aid) for f, aid in parsed_agents if aid in allowed_ids]
            skipped = [f.name for f, aid in parsed_agents if aid not in allowed_ids]
    elif lead_id:
        selected = [(f, aid) for f, aid in parsed_agents if aid == lead_id]
        skipped = [f.name for f, aid in parsed_agents if aid != lead_id]
    elif len(parsed_agents) == 1:
        lead_id = parsed_agents[0][1]
    elif parsed_agents:
        report["warnings"].append(
            f"未声明可用 lead，{len(parsed_agents)} 个 agent 全部保留，由 Pointer 按唯一 worker 推断"
        )
    if not lead_id and len(selected) == 1:
        lead_id = selected[0][1]
    report["lead"] = lead_id
    report["skipped_agents"] = skipped

    plugin_avatar = resolve_plugin_avatar(plugin_json, out_dir)
    report["avatar"] = plugin_avatar

    members_by_id: dict[str, dict[str, Any]] = {}
    if isinstance(plugin_json.get("members"), list):
        for member in plugin_json["members"]:
            if isinstance(member, dict) and member.get("id"):
                members_by_id[slugify(str(member["id"]))] = member

    meta = workbuddy_meta_for(plugin_json)
    plugin_display = (
        localized(meta.get("name"))
        or localized(plugin_json.get("displayName"))
    )
    for agent_file, aid in selected:
        normalize_agent(
            agent_file,
            out_dir,
            plugin_json,
            skill_map,
            report,
            plugin_avatar=plugin_avatar,
            fallback_name=plugin_display if len(selected) == 1 else None,
            fallback_skills=fallback_skills,
            member=members_by_id.get(aid),
        )

    if lead_id:
        # Pointer 读 settings.json（WorkBuddy 源包是 setting.json）；[agents].lead 已是主路径。
        settings_path = out_dir / "settings.json"
        if not settings_path.exists():
            settings_path.write_text(
                json.dumps({"agent": lead_id}, ensure_ascii=False, indent=2) + "\n",
                encoding="utf-8",
            )

    normalize_hooks(plugin_json, out_dir, report)
    mcp_servers = normalize_mcp(source, out_dir, report)
    manifest = build_manifest(plugin_json, plugin_id, out_dir, mcp_servers, report, lead_id=lead_id)
    (out_dir / "pointer-plugin.toml").write_text(manifest, encoding="utf-8")
    return report


# ---------------------------------------------------------------------------
# 连接器包（mcp.json / cli.json）
# ---------------------------------------------------------------------------

ICON_EXTS = ("png", "jpg", "jpeg", "webp", "svg")
CONNECTOR_MARKET_META = Path(".codebuddy-connector") / "connectors.json"


def is_image_file(path: Path) -> bool:
    return path.suffix.lower().lstrip(".") in ICON_EXTS


def has_package_avatar(pkg_dir: Path) -> bool:
    """与 Pointer `connector_avatar_path` 同一规则：`avatars/*` 图片或 `assets/avatar.png`。"""
    avatars = pkg_dir / "avatars"
    if avatars.is_dir() and any(p.is_file() and is_image_file(p) for p in avatars.iterdir()):
        return True
    return (pkg_dir / "assets" / "avatar.png").is_file()


def find_icons_dir(source: Path) -> Path | None:
    """连接器包外的图标目录：`source.parent()/icons` 或再上一级的 `icons/`。

    WorkBuddy 市场布局是 `<root>/connectors/<id>/` + `<root>/icons/<id>.<ext>`，
    所以 `<id>` 的 `parent().parent()/icons` 命中；扁平布局 `<root>/<id>/` 则由
    `parent()/icons` 命中。
    """
    for cand in (source.parent / "icons", source.parent.parent / "icons"):
        if cand.is_dir():
            return cand
    return None


def find_connector_icon(icons_dir: Path | None, stem: str) -> Path | None:
    if icons_dir is None:
        return None
    for ext in ICON_EXTS:
        cand = icons_dir / f"{stem}.{ext}"
        if cand.is_file():
            return cand
    return None


def load_connector_market_meta(roots: list[Path]) -> dict[str, dict[str, Any]]:
    """读取 `.codebuddy-connector/connectors.json`，返回 `id -> 条目` 索引。"""
    seen: set[Path] = set()
    for root in roots:
        if root in seen:
            continue
        seen.add(root)
        path = root / CONNECTOR_MARKET_META
        if not path.is_file():
            continue
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except Exception:
            return {}
        items = data.get("connectors") if isinstance(data, dict) else data
        if not isinstance(items, list):
            return {}
        out: dict[str, dict[str, Any]] = {}
        for item in items:
            if isinstance(item, dict) and item.get("id"):
                out[str(item["id"])] = item
        return out
    return {}


def convert_connector(
    source: Path,
    out_root: Path,
    slug: str | None = None,
    icons_dir: Path | None = None,
    market_meta: dict[str, dict[str, Any]] | None = None,
) -> dict[str, Any]:
    """转换单个 WorkBuddy 连接器包到 `<out>/<id>/`（目录名即连接器 id）。"""
    if not (source / "mcp.json").is_file() and not (source / "cli.json").is_file():
        raise FileNotFoundError(f"缺少 mcp.json 或 cli.json: {source}")
    connector_id = slug or source.name
    if (
        not connector_id
        or connector_id in (".", "..")
        or connector_id.startswith(".")
        or "/" in connector_id
        or "\\" in connector_id
    ):
        raise ValueError(f"非法连接器 id: {connector_id}")
    out_dir = out_root / connector_id
    if out_dir.exists():
        shutil.rmtree(out_dir)
    shutil.copytree(source, out_dir, ignore=COPY_IGNORE)

    report: dict[str, Any] = {
        "source": str(source),
        "connector_id": connector_id,
        "out": str(out_dir),
        "avatar": None,
        "meta": False,
    }

    # 图标：包内已有头像（avatars/ 或 assets/avatar.png）就不覆盖。
    if not has_package_avatar(out_dir):
        resolved_icons = icons_dir or find_icons_dir(source)
        icon = find_connector_icon(resolved_icons, source.name)
        if icon is None and connector_id != source.name:
            icon = find_connector_icon(resolved_icons, connector_id)
        if icon is not None:
            avatars = out_dir / "avatars"
            avatars.mkdir(parents=True, exist_ok=True)
            dst = avatars / f"{connector_id}{icon.suffix.lower()}"
            shutil.copy2(icon, dst)
            report["avatar"] = f"avatars/{dst.name}"

    meta = (market_meta or {}).get(source.name) or (market_meta or {}).get(connector_id)
    if meta:
        payload: dict[str, Any] = {"id": connector_id}
        name = str(meta.get("name") or meta.get("name_zh") or "").strip()
        description = str(meta.get("description_zh") or meta.get("description") or "").strip()
        if name:
            payload["name"] = name
        if description:
            payload["description"] = description
        if meta.get("version"):
            payload["version"] = str(meta["version"])
        if meta.get("auth_mode"):
            payload["authMode"] = str(meta["auth_mode"])
        (out_dir / "connector.json").write_text(
            json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        report["meta"] = True
    return report


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description="把 WorkBuddy 专家包 / 连接器包转换为 Pointer 原生资源",
    )
    ap.add_argument("--source", type=Path, help="单个 WorkBuddy 专家包或连接器包目录")
    ap.add_argument("--all", action="store_true", help="批量转换 source-root 下的全部包")
    ap.add_argument("--source-root", type=Path, help="专家包 / 连接器包的父目录")
    ap.add_argument("--out", type=Path, required=True, help="输出根目录")
    ap.add_argument("--slug", help="覆盖插件 slug / 连接器 id（默认取源目录名）")
    ap.add_argument("--connectors", action="store_true", help="转换连接器包（mcp.json / cli.json）而不是专家包")
    ap.add_argument("--report", type=Path, help="写入 JSON 转换报告")
    args = ap.parse_args(argv)

    args.out.mkdir(parents=True, exist_ok=True)
    reports: list[dict[str, Any]] = []
    failures: list[dict[str, str]] = []
    skipped_duplicates: list[dict[str, str]] = []
    run_one: Callable[[Path], dict[str, Any]]
    if args.connectors:
        meta_roots: list[Path] = []
        if args.all:
            if not args.source_root:
                ap.error("--all 需要 --source-root")
            root = args.source_root
            # source-root 可以是 marketplace 根（含 connectors/）或 connectors 目录本身。
            if not (root / "mcp.json").is_file() and not (root / "cli.json").is_file() and (root / "connectors").is_dir():
                root = root / "connectors"
            sources = sorted(
                x
                for x in root.iterdir()
                if x.is_dir() and ((x / "mcp.json").is_file() or (x / "cli.json").is_file())
            )
            meta_roots += [root, root.parent]
        else:
            if not args.source:
                ap.error("需要 --source 或 --all")
            sources = [args.source]
        for source in sources:
            meta_roots += [source.parent.parent, source.parent]
        market_meta = load_connector_market_meta(meta_roots)

        def run_connector(source: Path) -> dict[str, Any]:
            return convert_connector(
                source,
                args.out,
                args.slug if len(sources) == 1 else None,
                find_icons_dir(source),
                market_meta,
            )

        run_one = run_connector
    else:
        if args.all:
            if not args.source_root:
                ap.error("--all 需要 --source-root")
            sources = sorted(x for x in args.source_root.iterdir() if x.is_dir() and (x / ".codebuddy-plugin" / "plugin.json").is_file())
            # WorkBuddy 本地缓存里会残留同一插件的多份安装目录（如带随机后缀的
            # 临时目录）。按 plugin.json.name 去重，优先保留目录名与插件名一致的。
            kept: dict[str, Path] = {}
            deduped: list[Path] = []
            for source in sources:
                try:
                    plugin_name = str(
                        json.loads(
                            (source / ".codebuddy-plugin" / "plugin.json").read_text(encoding="utf-8")
                        ).get("name")
                        or source.name
                    )
                except Exception:
                    plugin_name = source.name
                if plugin_name in kept:
                    prev = kept[plugin_name]
                    if source.name == plugin_name and prev.name != plugin_name:
                        skipped_duplicates.append(
                            {"source": str(prev), "kept": str(source), "plugin_name": plugin_name}
                        )
                        deduped[deduped.index(prev)] = source
                        kept[plugin_name] = source
                    else:
                        skipped_duplicates.append(
                            {"source": str(source), "kept": str(prev), "plugin_name": plugin_name}
                        )
                    continue
                kept[plugin_name] = source
                deduped.append(source)
            sources = deduped
        else:
            if not args.source:
                ap.error("需要 --source 或 --all")
            sources = [args.source]

        def run_expert(source: Path) -> dict[str, Any]:
            return convert_one(source, args.out, args.slug if len(sources) == 1 else None)

        run_one = run_expert

    for source in sources:
        try:
            reports.append(run_one(source))
        except Exception as exc:
            failures.append({"source": str(source), "error": str(exc)})
            print(f"FAILED {source.name}: {exc}", file=sys.stderr)

    payload = {
        "converted": len(reports),
        "failed": len(failures),
        "reports": reports,
        "failures": failures,
        "skipped_duplicates": skipped_duplicates,
    }
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({"converted": len(reports), "failed": len(failures), "out": str(args.out)}, ensure_ascii=False))
    for failure in failures:
        print(f"FAILED {failure['source']}: {failure['error']}", file=sys.stderr)
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
