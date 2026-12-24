# Enterprise Internal Deployment

English | [简体中文](../../zh-CN/deploy/enterprise.md)

This page covers **deploying the whole set together**: the control plane plus the client (or the server).

Enterprise internal deployment is not "install one program". It is making three things recognise each other — the control plane owns accounts, permissions, model/skill distribution, usage billing and releases, the client is what people use daily, and the server (optional) shares a model gateway across the team. Skip any one of them and you get a half-working state: you can log in but updates never arrive, or you can chat but the balance link goes nowhere.

To build a single artifact, see [Packaging and Deployment](README.md). This page is about wiring them together.

---

## 1. The three roles

```
                    ┌──────────────────────┐
                    │  control plane       │  accounts / permissions /
                    │  pointer-admin       │  quotas / releases
                    │  :8788               │
                    └───────┬──────────────┘
                            │ HTTPS
              ┌─────────────┴─────────────┐
              │                           │
    ┌─────────▼─────────┐       ┌─────────▼──────────┐
    │ client (desktop)  │       │ server             │  optional: shared
    │ managed flavour   │       │ pointer-server     │  model gateway
    └───────────────────┘       └────────────────────┘
```

| Role | What it does | Who runs it |
|---|---|---|
| **Control plane** | Login, permissions, model/skill/plugin distribution, usage quotas, billing, audit, releases, download page | IT / ops |
| **Client** | What employees use; takes identity and models from the control plane | IT builds once and distributes |
| **Server** | Shared model gateway for the team (optional) | IT / ops |

**The control plane is required; the server is optional.** The control plane alone is usable — each employee brings their own model API key, or you configure a unified model catalog in the console (see §7).

---

## 2. Step one: deploy the control plane

<a id="control-plane"></a>

### 2.1 Prerequisites

- One Linux host (2 cores / 2 GB is plenty to start)
- A domain with a valid certificate (cookie auth and the OAuth callback both require it)
- A database: SQLite by default, PostgreSQL recommended in production; MySQL is also supported

### 2.2 Environment variables

| Variable | Default | Notes |
|---|---|---|
| `POINTER_ADMIN_ADDR` | `127.0.0.1:8788` | Listen address. Keep it on loopback behind a reverse proxy; do not expose it directly |
| `POINTER_ADMIN_DB_URL` | `sqlite:pointer-admin.db` | Database connection string; SQLite / PostgreSQL / MySQL |
| `POINTER_ADMIN_STATIC_DIR` | none | Frontend build output; must point at `admin/web/dist` |
| `POINTER_ADMIN_DATA_DIR` | none | Runtime data (skill/plugin packages, conversation snapshots, uploaded installers) |
| `POINTER_ADMIN_PUBLIC_BASE` | none | Public URL, e.g. `https://admin.example.com`; used to build download links in the update manifest |
| `POINTER_ADMIN_OAUTH_SECRET` | none | OAuth client secret, **required**, see §2.4 |
| `POINTER_ADMIN_SERVER_REDIRECT` | `http://127.0.0.1:8787/auth/callback` | Server callbacks; **multiple allowed** (comma or newline separated) |
| `POINTER_ADMIN_TENANT` | default tenant | For multi-tenant deployments |
| `POINTER_ADMIN_MASTER_KEY` | none | Master key for encrypting model-provider keys. **Required for multi-instance / migration**; without it keys are bound to this machine |
| `POINTER_ADMIN_COOKIE_NAME` | `pointer_admin_session` | Admin session cookie name |
| `POINTER_ADMIN_COOKIE_SECURE` | `false` | Must be true when serving over HTTPS |
| `POINTER_ADMIN_CAPTCHA` | `true` | Can be disabled on an intranet; keep it on for public exposure |

Session lifetimes: `POINTER_ADMIN_SESSION_TTL`, `POINTER_ADMIN_ACCESS_TTL`, `POINTER_ADMIN_REFRESH_TTL` (defaults 12h / 1h / 30d, in seconds).

Runtime tuning (rarely changed): `POINTER_ADMIN_WORKERS` (16), `POINTER_ADMIN_BLOCKING_THREADS` (64), `POINTER_ADMIN_REQUEST_TIMEOUT_SECS` (30), `POINTER_ADMIN_SLOW_REQUEST_MS` (150), `POINTER_ADMIN_AUTH_CACHE_SECS` (30, `0` disables), `POINTER_ADMIN_POOL_TEST_BEFORE_ACQUIRE` (off by default).

Environment variables can also live in `.env` (in the working directory, or via `POINTER_ADMIN_ENV_FILE`); **OS environment wins, the file only fills gaps**.

### 2.3 The bootstrap account

**The first start needs an account that can log in, or the service comes up and nobody can get in.** The startup log says so explicitly:

```
库里还没有任何账号。请设置 POINTER_ADMIN_BOOTSTRAP_USER 与
POINTER_ADMIN_BOOTSTRAP_PASSWORD 后重启，否则没人能登录。
```

```bash
POINTER_ADMIN_BOOTSTRAP_USER=admin \
POINTER_ADMIN_BOOTSTRAP_PASSWORD='use-a-strong-one' \
./pointer-admin
```

The first start creates the schema and seeds the default tenant automatically; there is no SQL to run by hand. Once the account exists you can drop both variables.

### 2.4 OAuth clients are registered automatically

When `POINTER_ADMIN_OAUTH_SECRET` is set, the control plane registers two clients on startup:

| Client | Kind | Redirect |
|---|---|---|
| Server | confidential | `POINTER_ADMIN_SERVER_REDIRECT` |
| Desktop | public (loopback) | none; uses a `127.0.0.1` loopback |

**Nothing to insert into the database by hand.** This secret must match the one baked into the client build, or the token exchange fails.

### 2.5 Reverse proxy and TLS

```nginx
location / {
    proxy_pass http://127.0.0.1:8788;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
}
```

`X-Forwarded-Proto` is required — the control plane uses it to decide whether the request is HTTPS, which decides whether the cookie gets `Secure`.

### 2.6 Build and package

The control plane does not build the frontend; it only serves whatever is in `POINTER_ADMIN_STATIC_DIR`. That means it ships as **two halves** — the binary and the frontend output — and the two must come from the same source.

One command does both:

```bash
npm run admin:build
# artifacts:
#   target/release/pointer-admin-bundle/pointer-admin-{os}-{arch}/
#   target/release/pointer-admin-bundle/pointer-admin-{os}-{arch}.tar.gz
```

The bundle contains `pointer-admin`, `web/`, `build-info.json` and `README.txt`. `build-info.json` records the commit and sha256 of each half — check it first when the binary looks new but the UI looks old.

Run it:

```bash
cd pointer-admin-{os}-{arch}
POINTER_ADMIN_STATIC_DIR=./web ./pointer-admin
```

To re-package without recompiling, use `npm run admin:package`. If either half is missing the script fails outright instead of producing a partial bundle — a control plane that starts but serves a blank page is far harder to diagnose than a build that refuses to finish.

### 2.7 Start, stop and maintain

**Production uses the shell script shipped inside the bundle** — no node, no npm:

```bash
cd pointer-admin-{os}-{arch}
./pointer-admin.sh start      # background start; writes a PID file
./pointer-admin.sh status     # exit 0 when running, 1 when stopped
./pointer-admin.sh restart
./pointer-admin.sh stop       # TERM first, KILL after 10s
```

The PID file and log live in the unpacked directory: `pointer-admin.pid`, `pointer-admin.log`.

The script points `POINTER_ADMIN_STATIC_DIR` at the sibling `web/` automatically, so you do not set it by hand. The database and data directory still come from environment variables — the script does not guess those, because they point at real state and a wrong guess is worse than a failed start.

**On a dev machine** use the npm scripts; equivalent, one node layer heavier:

```bash
npm run admin:start / admin:status / admin:stop / admin:restart
```

For boot-time start and crash restarts, hand it to systemd (`pointer-admin.sh` works as `ExecStart` with `Type=forking` + `PIDFile`, or point `ExecStart` at the binary with `Type=simple`).

### 2.8 What you do in the console

After signing in you land in the console. The admin panel has 9 pages; the personal centre has 4:

| Page | What it does |
|---|---|
| Overview | Member, resource and usage summary |
| Members | Create accounts, CSV import, enable/disable, reset password, assign roles, view wallet |
| Roles | 4 built-in roles (`super_admin` / `admin` / `viewer` / `member`) + custom roles, 28 permissions |
| Resources | Providers, models, skills, plugins, MCP (reserved), tier profiles; grant to everyone / role / member; upload and publish skill/plugin versions |
| App updates | Upload installers and updater packages, publish a release (see §6) |
| Usage | Usage by user/model/day, monthly quotas (`warn` / `block`) |
| Billing | Model unit prices and base price, wallet grant/top-up/charge ledger |
| Conversations | View conversation snapshots reported by clients (needs `conversation:read`) |
| Audit | Admin operation log |

Personal centre: My account, Billing, Usage details, Settings (change password).

**To let employees sign in without entering their own key**: add a provider (with API key) and a model under Resources, and set a price for the model — **models without a price are not delivered**; then grant it to everyone, a role, or a member. The four model capabilities (vision / audio / image generation / video generation) are required when creating a model. Clients pull 15 seconds after launch and then every 6 hours, so changes take effect on the next pull.

---

<a id="client"></a>
## 3. Step two: build the client

The client is built from the open-source repo with the control-plane address baked into the binary.

### 3.1 Build

```bash
POINTER_EDITION=managed \
POINTER_API_BASE=https://admin.example.com \
npm run tauri:build
```

With `POINTER_EDITION=managed` but no control-plane address, `crates/pointer-core/build.rs` **panics** and the build fails. That is deliberate — it prevents shipping a half-bound artifact that looks like an enterprise build but talks to nobody.

### 3.2 Signing key pair

Automatic updates need a signing key pair:

```bash
# generate (keep the private key safe; never commit it)
npm run tauri signer generate -w ~/.tauri/pointer-updater.key
```

A `.pub` file is written next to the private key (`~/.tauri/pointer-updater.key.pub`). **When a `.pub` sits beside the private key at build time, the build embeds that public key** — no edit to `src-tauri/tauri.conf.json` needed.

> Without the `.pub`, the build falls back to the repository's public key. Your signed packages then fail verification and **updates silently stop working** — no error, it just always says "up to date".

---

## 4. Step three: deploy the server

<a id="server"></a>

When you need this section: employees use a browser instead of the desktop client, or the team shares one model gateway. If neither applies, skip it — each employee enters their own model API key in the client.

> **Browser requirement:** the server UI needs **Chrome 63.0.3239** (stable) or newer. The bundle uses async iteration (from the terminal component), which is on by default from 63.0.3239; earlier 63 developer builds (e.g. 63.0.3205) fail at parse time with `Unexpected reserved word` and render a blank page.

Its artifact differs from the client:

```bash
npm run server:build
# target/release/pointer-server-bundle/pointer-server-{platform}-{arch}.zip
```

The server callback must line up with the control plane's `POINTER_ADMIN_SERVER_REDIRECT`, or the OAuth token exchange fails.

To actually run commands, read/write files and open a browser, the server also needs a **sandbox runtime**: enable Docker container isolation (one container per conversation), or envd + Cube (a separate kernel per user) when users are mutually untrusted. Backend choice, images and Cube installation: [Sandbox runtime deployment](sandbox-backend.md).

---

## 5. Step four: verify the wiring

Check these four things after deploying. **Actually observe each result**; do not infer from "the service started".

| # | What | How | Expected |
|---|---|---|---|
| 1 | Control plane is up | Open `https://admin.example.com/` | A login page, not a 404 or blank screen |
| 2 | Login works | Sign in with the §2.3 account | You land in the console with a full nav |
| 3 | Client knows the control plane | Open the built client → sign in | The login goes to `admin.example.com`, not some other domain |
| 4 | Links point at the right place | Click "Balance" in the client | It opens the billing page under `admin.example.com` |

Steps 3 and 4 matter most — they prove the baked address took effect. If you land on the vendor domain, `POINTER_API_BASE` did not apply at build time.

---

## 6. Automatic updates

The control plane serves `GET /api/updates/latest?target=…&arch=…&current_version=…`, and the client reads its update manifest from there.

Artifacts come in two kinds — do not mix them up:

- **Updater packages** (Tauri updater artifacts, e.g. `.tar.gz`): go into the update manifest and **must carry the full `.sig`** or the upload is rejected; the manifest also skips unsigned artifacts.
- **Installers** (`.dmg` / `.msi` / `.nsis` / `.deb` / `.AppImage`): appear on the public `/download` page and rely on the OS's own signing, so `.sig` is not required.

Two prerequisites:

1. **The public key must match.** The key embedded in the client must pair with the private key that signed the updater package.
2. **`POINTER_ADMIN_PUBLIC_BASE` must be set.** Both the update manifest and download links are built from it; without it the URLs are not downloadable.

Upload from the "App updates" page in the console; it requires `release:write`. After publishing, clients see the new version within 6 hours (or after a restart).

---

## 7. Model catalog and unified keys

The control plane supports a **unified model catalog**: admins add providers (with API keys) and models under Resources in the console, and employees receive those models after signing in — **no key to enter themselves**.

- Grants are scoped to everyone / role / member; a model inherits the visibility of its provider.
- **A model must have a price configured to be delivered** (set on the Billing page, per model or via the base price); unpriced models are invisible to employees.
- The four model capabilities (vision / audio / image generation / video generation) are required when creating a model.
- Tier profiles (`tier_profile`) decide the default tier per role, resolved as "direct user grant > role > everyone".

If no models are configured in the console, employees see an empty catalog and enter their own provider API keys. The open-source build ships no vendor credentials — bring your own API key and configure it in the console.

---

## 8. Go-live checklist

- [ ] Domain and certificate ready, `X-Forwarded-Proto` forwarded
- [ ] `POINTER_ADMIN_OAUTH_SECRET` set and identical to the client build's value
- [ ] `POINTER_ADMIN_BOOTSTRAP_USER` / `PASSWORD` set, account can log in
- [ ] `POINTER_ADMIN_STATIC_DIR` points at the frontend output, home page renders
- [ ] `POINTER_ADMIN_DATA_DIR` writable (skill/plugin packages, conversation snapshots, installer uploads)
- [ ] `POINTER_ADMIN_PUBLIC_BASE` set (update manifest and download links need it)
- [ ] `POINTER_ADMIN_MASTER_KEY` set and identical across instances when running multiple instances or planning a migration
- [ ] Backup strategy for the database (single SQLite file / regular PG or MySQL backups)
- [ ] Client build log shows `POINTER_EDITION=managed` with the domain baked
- [ ] A `.pub` sits next to the signing key, so the build embeds your own public key
- [ ] At least one **signed (`.sig`) updater package** and one installer uploaded
- [ ] Client login redirects to your control-plane domain
- [ ] Client "Balance" link points at your control plane
- [ ] If using the unified catalog: providers/models granted, and models priced
- [ ] If the server needs isolation: a sandbox runtime is configured (Docker container isolation, or envd + Cube for a separate kernel per user)
- [ ] Unneeded features disabled (captcha can be off on an intranet)

---

## 9. Troubleshooting

| Symptom | Check first |
|---|---|
| Blank home page / 404 | Is `POINTER_ADMIN_STATIC_DIR` correct, and did the frontend build run |
| Service is up but nobody can log in | Was the bootstrap account set; does the log contain the warning |
| Logged in, then immediately dropped | `POINTER_ADMIN_COOKIE_SECURE` versus HTTPS; is the proxy forwarding `X-Forwarded-Proto` |
| Client login goes to the vendor domain | `POINTER_API_BASE` did not apply at build time; check the build log |
| Always says "up to date" | Signing public key mismatch, or the updater package has no `.sig` |
| Client reports a token-exchange failure | The control plane's `OAUTH_SECRET` does not match the client's |
| Employees cannot see enterprise models | Are the provider/model granted, is the model priced, is it enabled |
| Model keys fail to decrypt after migration or a new instance | Is `POINTER_ADMIN_MASTER_KEY` identical; without it keys only decrypt on the original machine |

---

## Related

- [Packaging and Deployment](README.md) — flavour and runtime form overview
- [Build artifacts and flavours](editions.md) — how to build each artifact
- [Platform packaging](platforms.md) — differences across the three platforms
- [Desktop OAuth integration](../developer/desktop-oauth-web-integration.md) — token exchange details
