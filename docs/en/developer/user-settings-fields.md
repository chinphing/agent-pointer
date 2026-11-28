# Adding a user settings field

English | [简体中文](../../zh-CN/developer/user-settings-fields.md)

For a settings toggle to **persist across reopen**, update all of the following. Vue / `types/chat.ts` alone is not enough — Rust drops unknown JSON keys on deserialize.

## Checklist

1. **`UserSettings` (Rust)** in `crates/pointer-core/src/models/settings.rs`: field, `serde` rename, `Default`, default fn.
2. **Layer (`share_settings`)**  
   - **Share** (admin Agents / Models / System): `apply_share_onto_user`  
   - **Personal** (prefs, skills, MCP): `copy_personal_fields`  
   - **Privileged personal** (debug, terminal env): `copy_privileged_fields`  
   Missing registration resets to defaults or never writes.
3. **Frontend**: `src/types/chat.ts`, settings form, default semantics (e.g. `!== false`).
4. **Consumer**: the UI / runtime that actually honors the flag.

## Counterexample

“Show turn file changes” was frontend-only at first; the backend had no field, so saves were ignored and reopen always showed the default (on).
