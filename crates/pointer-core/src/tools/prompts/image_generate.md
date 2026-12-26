---
schema:
  type: object
  properties:
    prompt:
      type: string
      description: What to generate
    size:
      type: string
      description: "1K, 2K, 4K or provider-specific (Seedream: 2K)"
    image:
      type: string
      description: "Reference — http(s) URL, data URL, or local path (~/…, absolute, cwd-relative)"
    count:
      type: integer
      description: "Number of images (1–4, default 1)"
  required:
    - prompt
  additionalProperties: false
---

Generate images from text (and optional reference image). **Provider and model come from user settings** (`mediaModelOverrides.imageGeneration`) — do not pass `model`.

## When to use

- User asks to create, draw, or edit an image.
- You need a visual asset to deliver in chat — or a concept / reference image that a later step builds on.

## Providers (configure in settings)

| Provider | Example model | Notes |
|----------|---------------|-------|
| Qwen (DashScope) | `wan2.7-image-pro` | Unified gen/edit; 2K/4K |
| Doubao (Volcengine Ark) | `doubao-seedream-5-0-lite-260128` | Seedream 5.0 Lite |

Change provider/model in the app's image-generation settings, not in tool args.

## Parameters

- `prompt` (required): What to generate.
- `size` (optional): `1K`, `2K`, `4K`, or provider-specific (Seedream: `2K`).
- `image` (optional): Reference for edit / image-to-image — `http(s)`, `data:`, or **local path** (`~/…`, absolute, cwd-relative).
- `count` (optional): Number of images (1–4, default 1).

## Output

Returns `MEDIA:<local-path>` lines (one per generated image). This is a **normal** tool — the run continues after it, and the tool result alone is **not** delivered to the user. You must carry those `MEDIA:` lines into your **final reply** (one per line, at the end of the message) so the host attaches the images. You may generate several candidates, pick the best, and finish other work before replying.

## Billing

DashScope Wan 2.7 reports `usage.total_tokens` (token-based). Seedream is billed per image; usage is recorded for platform reporting.
