Manage **scheduled agent runs** (cron jobs). Each job fires on a timer and runs
your **prompt_text**. A job created from a chat conversation is bound to that
origin conversation and continues there (keeping its transcript/context); a
job without an origin uses a dedicated `cron:{id}` session.

WHEN TO USE

- The user asks to **remind**, **run once later** (in N minutes / at a time),
  **run regularly**, **every day at …**, or **schedule a recurring task**.
- Confirm the **prompt** (what the agent should do) and the **schedule**
  before calling create.

CREATE (minimal)

  cron_job(
    action="create",
    prompt_text="Check weather and post a one-line summary",
    schedule="daily@9:30"
  )

One-shot reminder (fires once, then soft-completes — row kept disabled for
history / session viewing):

  cron_job(
    action="create",
    prompt_text="Remind the user to stretch",
    schedule="30m"
  )

Only **prompt_text** and **schedule** are required. Optional **label** overrides
the auto-generated short name.

DELIVER (optional)

Pass **deliver** to choose delivery targets for the run's final reply.
Omit / empty = no IM push (an origin-bound job still continues in its origin
conversation and records the transcript there).

`origin` means "continue in the origin conversation". Jobs created from a chat
are bound to that chat automatically, and `origin` is kept in `deliver`; you
can combine it with IM channels, e.g. `origin,feishu` or `origin,all`. `origin`
alone is valid and does not require an IM binding. A job created inside a cron
run inherits the parent job's origin instead of pointing at the transient
`cron:` session.

Use **channel names only** for IM targets (one binding per channel — the last
person who privately messaged Pointer on that channel):

- `origin` — continue in the origin conversation (automatic from a chat)
- `feishu` / `dingtalk` / `wecom` / `weixin`
- comma-separated for several, e.g. `origin,feishu,dingtalk`
- `all` — every channel that already has a binding

If an IM channel is not bound yet, create fails — tell the user to send Pointer
a private message on that channel first, then retry.

If the run reply is just `[SILENT]`, no message is pushed.

PERFORMANCE MODE (optional)

Pass **performance_mode** to pick the model tier used for every firing of this
job: `fast` (cheapest / quickest), `standard` (default balance), `expert`
(strongest reasoning, slowest / most expensive).

  cron_job(
    action="create",
    prompt_text="Deep-dive competitor pricing every Monday",
    schedule="weekly@1@9:30",
    performance_mode="expert"
  )

Omit it to follow the agent's default tier (the same chain sub-agents use).
Any other value is rejected.

EXPERT / SKILLS (optional)

Pass **expert_id** to run every firing with a specific expert plugin, and
**skill_ids** to summon extra skills for the job's turns:

  cron_job(
    action="create",
    prompt_text="Review the weekly metrics and flag anomalies",
    schedule="weekly@1@9:30",
    expert_id="com.example.analyst",
    skill_ids=["weekly-report"]
  )

When a job is created from a chat, **expert_id** defaults to the expert
currently summoned in that chat (snapshotted at creation). Pass an explicit id
to override it, or `expert_id=""` to run without an expert. **skill_ids** are
not inherited; omit / empty = no extra skills for the run. The job's own
config is the only source for its turns: it overrides whatever expert / skills
the conversation itself has summoned for the duration of the run, and never
changes the conversation's own summons. The user can edit or clear the job's
expert / skills later under **Settings → Automation**.

SCHEDULE FORMAT

One-shot (local timezone; fires once then soft-completes):

- Relative: `30m`, `2h`, `1d`
- Absolute: `2026-07-22T09:00:00` (no offset = local)

Recurring presets (local timezone):

- `every_minute` or `每分钟`
- `every_5_minutes` or `每10分钟`
- `every_2_hours` or `每2小时`
- `daily@9:30` or `每天 09:30`
- `weekly@1@9:30` (0=Sunday … 6=Saturday) or `每周一 9:30`
- `monthly@1@9:00` or `每月1日 9:00`
- Raw 6-field cron: `0 30 9 * * *` (sec min hour dom mon dow)

Scheduler ticks about every 60 seconds — one-shot times may be up to ~1 minute late.

LIST

  cron_job(action="list")

ENABLE / DISABLE / DELETE

  cron_job(action="disable", job_id="cron-abc123def456")
  cron_job(action="enable", job_id="cron-abc123def456")
  cron_job(action="delete", job_id="cron-abc123def456")

Completed one-shot jobs cannot be re-enabled — create a new job instead.
Users can still open the cron session under **Settings → Automation**.

After create, tell the user the **schedule**, **next run time**, and that they
can also manage jobs under **Settings → Automation**.
