---
schema:
  type: object
  properties:
    plugin:
      type: string
      description: Server-scope plugin id or directory name
  required:
    - plugin
  additionalProperties: false
---

### `trigger_plugin_hooks`

Trigger an on-demand `PostUserLogin` hook declared by a server-scope plugin.

Call this tool **only when the user explicitly asks to trigger a plugin hook and specifies the plugin id**. Do not call it proactively, infer the request from setup or configuration steps, or choose a plugin on the user's behalf.

- `plugin`: the plugin's manifest id (`[plugin].id`) or its server plugin directory name
- Returns one result per executed hook: `command`, `ok`, `exit_code`, `timed_out`, `duration_ms`, `stdout`, `stderr`, and `error`
